//! Responses requests, output items and tool aliases.
use super::*;

/// Chat-completions messages → a Responses request (instructions + input items).
/// OpenCode Go reserves `web_search` and `search_files` on its Responses endpoints.
/// Alias them on the wire and map the model's calls back to Mercury's tool names.
const RESPONSES_RESERVED_TOOLS: [(&str, &str); 2] = [
    ("web_search", "mercury_web_search"),
    ("search_files", "mercury_search_files"),
];

fn responses_tool_alias(name: &str) -> Option<&'static str> {
    RESPONSES_RESERVED_TOOLS
        .iter()
        .find(|(local, _)| *local == name)
        .map(|(_, wire)| *wire)
}

fn responses_tool_local(name: &str) -> Option<&'static str> {
    RESPONSES_RESERVED_TOOLS
        .iter()
        .find(|(_, wire)| *wire == name)
        .map(|(local, _)| *local)
}

pub(super) fn responses_body_aliased(
    model: &str,
    messages: Vec<Value>,
    tools: &[Value],
    aliases: bool,
) -> Value {
    let mut instructions = String::new();
    let mut input = vec![];
    for message in messages {
        match message["role"].as_str().unwrap_or_default() {
            "system" => {
                if !instructions.is_empty() {
                    instructions.push_str("\n\n");
                }
                instructions.push_str(message["content"].as_str().unwrap_or_default());
            }
            "user" => {
                let content = match &message["content"] {
                    Value::String(text) => vec![json!({"type":"input_text","text":text})],
                    Value::Array(parts) => parts.iter().filter_map(|part| match part["type"].as_str() {
                        Some("text") => Some(json!({"type":"input_text","text":part["text"]})),
                        Some("image_url") => Some(json!({"type":"input_image","image_url":part["image_url"]["url"]})),
                        Some("input_audio") => {
                            let media = if part["input_audio"]["format"] == "wav" { "audio/wav" } else { "audio/mpeg" };
                            let data = part["input_audio"]["data"].as_str().unwrap_or_default();
                            Some(json!({"type":"input_audio","audio_url":format!("data:{media};base64,{data}")}))
                        }
                        _ => None,
                    }).collect(),
                    _ => vec![],
                };
                input.push(json!({"type":"message","role":"user","content":content}));
            }
            "assistant" => responses_reasoning::append_assistant(&mut input, &message),
            "tool" => {
                let output = if message["tool_media"].is_object() {
                    json!(media::provider_parts(
                        &message["tool_media"],
                        Protocol::Responses
                    ))
                } else {
                    message["content"].clone()
                };
                input.push(json!({"type":"function_call_output","call_id":message["tool_call_id"],"output":output}));
            }
            _ => {}
        }
    }
    if aliases {
        for item in &mut input {
            if item["type"] == "function_call"
                && let Some(wire) = item["name"].as_str().and_then(responses_tool_alias)
            {
                item["name"] = json!(wire);
            }
        }
    }
    let tools: Vec<Value> = tools.iter().map(|t| {
        let name = t["function"]["name"].as_str().unwrap_or_default();
        let name = if aliases {
            responses_tool_alias(name).unwrap_or(name)
        } else {
            name
        };
        json!({"type":"function","name":name,"description":t["function"]["description"],"parameters":t["function"]["parameters"]})
    }).collect();
    let mut body = json!({"model":model,"instructions":instructions,"input":input,"stream":true,"store":false,"parallel_tool_calls":true});
    if !tools.is_empty() {
        body["tools"] = json!(tools);
        body["tool_choice"] = json!("auto");
    }
    body
}

#[derive(Default)]
pub(super) struct ResponsesStream {
    has_output: bool,
    pub(super) calls: Vec<ToolCall>,
    content_bytes: usize,
    pub(super) done: bool,
    pub(super) reasoning_summary: String,
    keep_items: bool,
    aliases: bool,
    /// The request asked only for a checkpoint, so no answer is expected.
    sealing: bool,
    pub(super) items: Vec<Value>,
    // Track each output item independently when one arrives as deltas and another as a whole item.
    shown: BTreeMap<(u64, usize), usize>,
    next_item: u64,
    pub(super) usage: Option<crate::usage::Usage>,
}

fn completed_output(event: &Value) -> Option<&Vec<Value>> {
    event
        .pointer("/response/output")
        .and_then(Value::as_array)
        .filter(|items| !items.is_empty())
}

pub(super) fn response_text(block: &Value) -> Option<&str> {
    match block["type"].as_str() {
        Some("output_text") => block["text"].as_str(),
        Some("refusal") => block["refusal"].as_str(),
        _ => None,
    }
}

impl ResponsesStream {
    pub(super) fn new(keep_items: bool, aliases: bool, sealing: bool) -> Self {
        Self {
            keep_items,
            aliases,
            sealing,
            ..Self::default()
        }
    }

    pub(super) fn committed(&self) -> bool {
        self.has_output || self.content_bytes > 0 || !self.calls.is_empty()
    }

    fn record_call(&mut self, item: &Value) -> Result<()> {
        ensure!(
            self.calls.len() < MAX_TOOL_CALLS,
            "Too many tool calls in one response"
        );
        let name = item["name"].as_str().unwrap_or_default();
        let name = if self.aliases {
            responses_tool_local(name).unwrap_or(name)
        } else {
            name
        };
        self.calls.push(ToolCall {
            id: item["call_id"].as_str().unwrap_or_default().to_owned(),
            name: name.to_owned(),
            arguments: item["arguments"].as_str().unwrap_or("{}").to_owned(),
        });
        Ok(())
    }

    fn complete_message(
        &mut self,
        index: u64,
        item: &Value,
        emit: &mut impl FnMut(&str) -> Result<()>,
    ) -> Result<()> {
        for (part, block) in item["content"].as_array().into_iter().flatten().enumerate() {
            let text = response_text(block).unwrap_or_default();
            if text.is_empty() {
                continue;
            }
            let shown = self.shown.entry((index, part)).or_default();
            if *shown < text.len() {
                let remaining = text
                    .get(*shown..)
                    .context("Inconsistent provider text boundary")?;
                emit_text(&mut self.content_bytes, remaining, emit)?;
                *shown = text.len();
            }
        }
        Ok(())
    }

    fn complete_output(
        &mut self,
        event: &Value,
        emit: &mut impl FnMut(&str) -> Result<()>,
    ) -> Result<()> {
        if let Some(usage) = event
            .pointer("/response/usage")
            .and_then(crate::usage::Usage::responses)
        {
            self.usage = Some(usage);
        }
        if let Some(items) = completed_output(event) {
            let mut final_ids = HashSet::new();
            for (index, item) in items.iter().enumerate() {
                match item["type"].as_str() {
                    Some("message") => self.complete_message(index as u64, item, emit)?,
                    Some("function_call") => {
                        let id = item["call_id"].as_str().unwrap_or_default();
                        ensure!(
                            final_ids.insert(id),
                            "Duplicate tool-call ID in final output"
                        );
                        if !self.calls.iter().any(|call| call.id == id) {
                            self.record_call(item)?;
                        }
                    }
                    _ => {}
                }
            }
        }
        Ok(())
    }

    fn retain_items(&mut self, event: &Value) {
        if self.keep_items {
            match event["type"].as_str() {
                Some("response.output_item.done") => {
                    if let Some(item) = event.get("item") {
                        self.items.push(item.clone());
                    }
                }
                Some("response.completed" | "response.done") => {
                    // Some providers end the stream with an empty output list: the items already
                    // streamed are then the response.
                    if let Some(items) = completed_output(event) {
                        self.items.clone_from(items);
                    }
                }
                _ => {}
            }
        }
    }

    pub(super) fn accept(
        &mut self,
        data: &str,
        emit: &mut impl FnMut(&str) -> Result<()>,
    ) -> Result<bool> {
        let event: Value =
            serde_json::from_str(data).map_err(|_| anyhow!("Invalid provider stream event"))?;
        let kind = event["type"].as_str().unwrap_or_default();
        responses_reasoning::check_deadline(&event)?;
        self.has_output |= kind.starts_with("response.output_")
            || kind.starts_with("response.reasoning")
            || kind.starts_with("response.function_call_arguments")
            || kind.starts_with("response.refusal")
            || kind.starts_with("response.content_part");
        self.retain_items(&event);
        let index = event["output_index"].as_u64().unwrap_or(self.next_item);
        if event["type"] == "response.output_item.done" {
            self.next_item = index.saturating_add(1);
        }
        match event["type"].as_str().unwrap_or_default() {
            // A refusal is the provider's answer: shown, not reported as an empty response.
            "response.output_text.delta" | "response.refusal.delta" => {
                if let Some(delta) = event["delta"].as_str().filter(|delta| !delta.is_empty()) {
                    let part = event["content_index"].as_u64().unwrap_or(0) as usize;
                    emit_text(&mut self.content_bytes, delta, emit)?;
                    *self.shown.entry((index, part)).or_default() += delta.len();
                }
            }
            "response.reasoning_summary_text.delta" => {
                if let Some(delta) = event["delta"].as_str() {
                    let available = (8 * 1024usize).saturating_sub(self.reasoning_summary.len());
                    self.reasoning_summary
                        .push_str(&delta[..delta.floor_char_boundary(available.min(delta.len()))]);
                }
            }
            "response.output_item.done" if event["item"]["type"] == "function_call" => {
                self.record_call(&event["item"])?;
            }
            "response.output_item.done" if event["item"]["type"] == "message" => {
                self.complete_message(index, &event["item"], emit)?;
            }
            "response.completed" | "response.done" => {
                self.complete_output(&event, emit)?;
                self.done = true;
                return Ok(true);
            }
            "response.failed" | "error" | "response.error" => {
                return Err(provider_error(
                    event.pointer("/response/error").unwrap_or(&event),
                ));
            }
            "response.incomplete" => bail!(
                "The provider stopped this response early ({})",
                event
                    .pointer("/response/incomplete_details/reason")
                    .and_then(Value::as_str)
                    .unwrap_or("incomplete")
            ),
            _ => {}
        }
        Ok(false)
    }
    pub(super) fn finish(self) -> Result<Vec<ToolCall>> {
        if !self.done {
            return Err(transient(
                "Provider stream ended before the response completed",
            ));
        }
        // The same contract as the other protocols: a usable answer, and well-formed calls.
        ensure!(
            self.sealing || !self.calls.is_empty() || self.content_bytes > 0,
            "Provider completed without returning a usable answer"
        );
        valid_calls(self.calls)
    }
}
