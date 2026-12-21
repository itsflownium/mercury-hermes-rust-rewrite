//! Chat Completions frames, reasoning deltas and OpenRouter prefix caching.
use super::*;

pub(super) fn openrouter_marks(endpoint: &Url, model: &str) -> bool {
    model.contains("claude") && endpoint.host_str() == Some("openrouter.ai")
}

/// The same models behind OpenRouter take the marks on OpenAI-style text parts.
pub(super) fn cache_openrouter_prefix(
    endpoint: &Url,
    body: &mut Value,
    tier: crate::prompt_cache::Tier,
) {
    if !openrouter_marks(endpoint, body["model"].as_str().unwrap_or_default()) {
        return;
    }
    let mark = tier.mark();
    let messages = body["messages"]
        .as_array_mut()
        .map(Vec::as_mut_slice)
        .unwrap_or_default();
    let last_user = messages
        .iter()
        .rposition(|message| message["role"] == "user");
    for (index, message) in messages.iter_mut().enumerate() {
        if (index == 0 || Some(index) == last_user)
            && let Some(text) = message["content"].as_str().filter(|text| !text.is_empty())
        {
            message["content"] = json!([{"type":"text","text":text,"cache_control":mark.clone()}]);
        }
    }
}

#[derive(Deserialize)]
struct Chunk {
    #[serde(default)]
    choices: Vec<Choice>,
    error: Option<Value>,
    usage: Option<Value>,
}
#[derive(Deserialize)]
struct Choice {
    index: usize,
    #[serde(default)]
    delta: Delta,
    finish_reason: Option<String>,
}
#[derive(Default, Deserialize)]
struct Delta {
    reasoning_content: Option<String>,
    content: Option<String>,
    refusal: Option<String>,
    tool_calls: Option<Vec<CallDelta>>,
    #[serde(flatten)]
    other: BTreeMap<String, Value>,
}
#[derive(Deserialize)]
struct CallDelta {
    index: usize,
    id: Option<String>,
    function: Option<FunctionDelta>,
}
#[derive(Deserialize)]
struct FunctionDelta {
    name: Option<String>,
    arguments: Option<String>,
}

fn delta_reasoning<'a>(delta: &'a Delta, field: &str) -> Option<&'a str> {
    if field == "reasoning_content" {
        delta.reasoning_content.as_deref()
    } else {
        delta.other.get(field).and_then(Value::as_str)
    }
}

#[derive(Default)]
pub(super) struct OpenAiStream {
    cache_refresh: bool,
    pub(super) reasoning_content: Option<String>,
    reasoning_field: String,
    calls: BTreeMap<usize, ToolCall>,
    finish: Option<String>,
    content_bytes: usize,
    pub(super) usage: Option<crate::usage::Usage>,
}

impl OpenAiStream {
    pub(super) fn new(cache_refresh: bool, reasoning_field: String) -> Self {
        Self {
            cache_refresh,
            reasoning_field,
            ..Self::default()
        }
    }

    pub(super) fn committed(&self) -> bool {
        self.content_bytes > 0
            || !self.calls.is_empty()
            || self
                .reasoning_content
                .as_ref()
                .is_some_and(|text| !text.is_empty())
    }

    pub(super) fn truncated(&self) -> bool {
        self.finish.as_deref() == Some("length")
    }

    fn append_call(calls: &mut BTreeMap<usize, ToolCall>, part: CallDelta) -> Result<()> {
        ensure!(
            part.index < MAX_TOOL_CALLS,
            "Too many tool calls in one response"
        );
        let call = calls.entry(part.index).or_insert_with(empty_call);
        if let Some(id) = part.id {
            call.id.push_str(&id);
        }
        if let Some(function) = part.function {
            if let Some(name) = function.name {
                call.name.push_str(&name);
            }
            if let Some(arguments) = function.arguments {
                call.arguments.push_str(&arguments);
            }
        }
        check_call_size(call)?;
        Ok(())
    }

    pub(super) fn accept(
        &mut self,
        data: &str,
        emit: &mut impl FnMut(&str) -> Result<()>,
    ) -> Result<bool> {
        if data.trim() == "[DONE]" {
            return Ok(true);
        }
        let chunk: Chunk =
            serde_json::from_str(data).map_err(|_| anyhow!("Invalid provider stream event"))?;
        if chunk.error.is_some() {
            let event: Value =
                serde_json::from_str(data).map_err(|_| anyhow!("Invalid provider stream event"))?;
            return Err(provider_error(&event));
        }
        if let Some(usage) = chunk.usage.as_ref().and_then(crate::usage::Usage::chat) {
            self.usage = Some(usage);
        }
        let field = if self.reasoning_field.is_empty() {
            "reasoning_content"
        } else {
            self.reasoning_field.as_str()
        };
        for choice in chunk.choices.into_iter().filter(|choice| choice.index == 0) {
            if let Some(finish) = self.finish.as_ref() {
                // Routers can send a usage/metadata frame with choice 0 after
                // the final delta, before [DONE]. It must not change the reply.
                let empty = choice
                    .delta
                    .reasoning_content
                    .as_deref()
                    .unwrap_or_default()
                    .is_empty()
                    && delta_reasoning(&choice.delta, field)
                        .unwrap_or_default()
                        .is_empty()
                    && choice
                        .delta
                        .content
                        .as_deref()
                        .unwrap_or_default()
                        .is_empty()
                    && choice
                        .delta
                        .refusal
                        .as_deref()
                        .unwrap_or_default()
                        .is_empty()
                    && choice.delta.tool_calls.as_ref().is_none_or(Vec::is_empty);
                ensure!(
                    empty
                        && choice
                            .finish_reason
                            .as_ref()
                            .is_none_or(|next| next == finish),
                    "Provider sent conflicting response data after its finish reason"
                );
                continue;
            }
            if let Some(part) = delta_reasoning(&choice.delta, field) {
                let saved = self.reasoning_content.get_or_insert_with(String::new);
                ensure!(
                    saved.len() + part.len() <= MAX_REPLY_BYTES,
                    "Provider continuation exceeded the maximum size"
                );
                saved.push_str(part);
            }
            for text in [choice.delta.content, choice.delta.refusal]
                .into_iter()
                .flatten()
            {
                emit_text(&mut self.content_bytes, &text, emit)?;
            }
            for part in choice.delta.tool_calls.unwrap_or_default() {
                Self::append_call(&mut self.calls, part)?;
            }
            if choice.finish_reason.is_some() {
                self.finish = choice.finish_reason;
            }
        }
        Ok(false)
    }

    pub(super) fn finish(self) -> Result<Vec<ToolCall>> {
        match self.finish.as_deref() {
            Some("stop") if self.calls.is_empty() && self.content_bytes > 0 => Ok(Vec::new()),
            Some("tool_calls") if !self.calls.is_empty() => {
                valid_calls(self.calls.into_values().collect())
            }
            Some("length") if self.cache_refresh => Ok(Vec::new()),
            Some("length") => {
                bail!("Provider reached its output token limit; the response is incomplete")
            }
            Some("content_filter") => {
                bail!("Provider stopped the response because of its content filter")
            }
            // Command Code answers HTTP 200 with `finish_reason: "error"` when an upstream
            // fails mid-stream. Treat it as retryable (partial text is already kept), not as a
            // permanent failure that would disable fallback.
            Some("error") => Err(transient(
                "The provider failed mid-response; retrying is safe",
            )),
            Some(reason) => bail!(
                "Provider ended with {} before returning a usable answer",
                safe_label(reason)
            ),
            None => Err(transient(
                "Provider disconnected before completing its response",
            )),
        }
    }
}
