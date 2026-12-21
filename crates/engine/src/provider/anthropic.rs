//! Anthropic Messages requests, cache marks and indexed content blocks.
use super::*;

/// Anthropic reuses a prompt prefix it was asked to cache: the tools and system prompt, then the
/// conversation up to each of the last two user messages (the previous round's end and this one's).
pub(super) fn cache_anthropic_prefix(body: &mut Value, tier: crate::prompt_cache::Tier) {
    let mark = tier.mark();
    if let Some(text) = body["system"].as_str().filter(|text| !text.is_empty()) {
        body["system"] = json!([{"type":"text","text":text,"cache_control":mark}]);
    }
    if let Some(tool) = body["tools"]
        .as_array_mut()
        .and_then(|tools| tools.last_mut())
    {
        tool["cache_control"] = mark.clone();
    }
    let users = body["messages"]
        .as_array_mut()
        .into_iter()
        .flatten()
        .rev()
        .filter(|message| message["role"] == "user");
    for message in users.take(2) {
        if let Some(block) = message["content"]
            .as_array_mut()
            .and_then(|content| content.last_mut())
        {
            block["cache_control"] = mark.clone();
        }
    }
}

/// Whether OpenRouter takes cache marks for this model: its Anthropic models do.
pub(super) fn anthropic_body(model: &str, messages: Vec<Value>, tools: &[Value]) -> Result<Value> {
    let mut system = Vec::new();
    let mut native: Vec<Value> = Vec::new();
    for message in messages {
        let role = message["role"]
            .as_str()
            .ok_or_else(|| anyhow!("Invalid conversation role"))?;
        let text = message["content"].as_str().unwrap_or("");
        let (role, mut content) = match role {
            "system" | "developer" => {
                if !text.is_empty() {
                    system.push(text.to_owned());
                }
                continue;
            }
            "user" => (
                "user",
                crate::attachment::anthropic_user_content(&message["content"])?,
            ),
            "assistant" => {
                let mut content = Vec::new();
                if !text.is_empty() {
                    content.push(json!({"type":"text","text":text}));
                }
                for call in message["tool_calls"].as_array().into_iter().flatten() {
                    let arguments = call["function"]["arguments"].as_str().unwrap_or("{}");
                    let input: Value = serde_json::from_str(arguments)
                        .map_err(|_| anyhow!("Saved tool arguments are invalid JSON"))?;
                    ensure!(input.is_object(), "Saved tool arguments must be an object");
                    content.push(json!({"type":"tool_use","id":call["id"],"name":call["function"]["name"],"input":input}));
                }
                if content.is_empty() {
                    continue;
                }
                ("assistant", content)
            }
            "tool" => {
                let is_error = message["tool_media"]["is_error"] == true
                    || serde_json::from_str::<Value>(text)
                        .ok()
                        .is_some_and(|result| result.get("error").is_some());
                let content = if message["tool_media"].is_object() {
                    json!(media::provider_parts(
                        &message["tool_media"],
                        Protocol::Anthropic
                    ))
                } else {
                    json!(text)
                };
                (
                    "user",
                    vec![
                        json!({"type":"tool_result","tool_use_id":message["tool_call_id"],"content":content,"is_error":is_error}),
                    ],
                )
            }
            _ => bail!("Unsupported conversation role"),
        };
        if let Some(previous) = native
            .last_mut()
            .filter(|previous| previous["role"] == role)
        {
            // Parallel results belong in one user message, before following text.
            previous["content"]
                .as_array_mut()
                .expect("native content array")
                .append(&mut content);
        } else {
            native.push(json!({"role":role,"content":content}));
        }
    }
    let mut native_tools = Vec::with_capacity(tools.len());
    for tool in tools {
        let function = &tool["function"];
        ensure!(
            tool["type"] == "function"
                && function["name"].is_string()
                && function["parameters"].is_object(),
            "Invalid registered tool schema"
        );
        native_tools.push(json!({"name":function["name"],"description":function["description"],"input_schema":function["parameters"]}));
    }
    let mut body = json!({"model":model,"system":system.join("\n\n"),"messages":native,"max_tokens":8192,"stream":true});
    if !native_tools.is_empty() {
        body["tools"] = json!(native_tools);
    }
    Ok(body)
}

enum Block {
    Text,
    Tool {
        call: ToolCall,
        initial_input: Value,
        streamed_input: bool,
    },
    Other,
}

#[derive(Default)]
pub(super) struct AnthropicStream {
    cache_refresh: bool,
    blocks: BTreeMap<usize, (Block, bool)>,
    started: bool,
    stopped: bool,
    finish: Option<String>,
    content_bytes: usize,
    tool_count: usize,
    pub(super) usage: Option<crate::usage::Usage>,
}

impl AnthropicStream {
    pub(super) fn new(cache_refresh: bool) -> Self {
        Self {
            cache_refresh,
            ..Self::default()
        }
    }

    pub(super) fn committed(&self) -> bool {
        !self.blocks.is_empty()
    }

    fn start_block(
        &mut self,
        value: &Value,
        emit: &mut impl FnMut(&str) -> Result<()>,
    ) -> Result<()> {
        ensure!(
            self.started && self.finish.is_none(),
            "Unexpected Anthropic content block"
        );
        let index = block_index(value)?;
        ensure!(
            self.blocks.len() < 256 && !self.blocks.contains_key(&index),
            "Invalid Anthropic content block index"
        );
        let content = &value["content_block"];
        let block = match content["type"].as_str() {
            Some("text") => {
                emit_text(
                    &mut self.content_bytes,
                    content["text"].as_str().unwrap_or(""),
                    emit,
                )?;
                Block::Text
            }
            Some("tool_use") => {
                self.tool_count += 1;
                ensure!(
                    self.tool_count <= MAX_TOOL_CALLS,
                    "Too many tool calls in one response"
                );
                let call = ToolCall {
                    id: content["id"].as_str().unwrap_or("").to_owned(),
                    name: content["name"].as_str().unwrap_or("").to_owned(),
                    arguments: String::new(),
                };
                check_call_size(&call)?;
                let initial_input = content.get("input").cloned().unwrap_or_else(|| json!({}));
                ensure!(
                    initial_input.is_object(),
                    "Anthropic tool input must be an object"
                );
                Block::Tool {
                    call,
                    initial_input,
                    streamed_input: false,
                }
            }
            _ => Block::Other,
        };
        self.blocks.insert(index, (block, false));
        Ok(())
    }

    fn append_block(
        &mut self,
        value: &Value,
        emit: &mut impl FnMut(&str) -> Result<()>,
    ) -> Result<()> {
        let index = block_index(value)?;
        let (block, closed) = self
            .blocks
            .get_mut(&index)
            .ok_or_else(|| anyhow!("Anthropic sent a delta without a content block"))?;
        ensure!(
            !*closed,
            "Anthropic sent a delta after closing a content block"
        );
        let delta = &value["delta"];
        match delta["type"].as_str() {
            Some("text_delta") => {
                ensure!(
                    matches!(block, Block::Text),
                    "Anthropic text delta does not match its content block"
                );
                let text = delta["text"]
                    .as_str()
                    .ok_or_else(|| anyhow!("Invalid Anthropic text delta"))?;
                emit_text(&mut self.content_bytes, text, emit)?;
            }
            Some("input_json_delta") => {
                let Block::Tool {
                    call,
                    streamed_input,
                    ..
                } = block
                else {
                    bail!("Anthropic input delta does not match its tool block");
                };
                let partial = delta["partial_json"]
                    .as_str()
                    .ok_or_else(|| anyhow!("Invalid Anthropic tool input delta"))?;
                *streamed_input = true;
                call.arguments.push_str(partial);
                check_call_size(call)?;
            }
            _ => {} // Thinking/signature and future deltas are not user-facing text.
        }
        Ok(())
    }

    pub(super) fn accept(
        &mut self,
        data: &str,
        emit: &mut impl FnMut(&str) -> Result<()>,
    ) -> Result<bool> {
        let value: Value =
            serde_json::from_str(data).map_err(|_| anyhow!("Invalid Anthropic stream event"))?;
        let kind = value["type"]
            .as_str()
            .ok_or_else(|| anyhow!("Missing Anthropic event type"))?;
        match kind {
            "error" => return Err(provider_error(&value)),
            "ping" => {}
            "message_start" => {
                ensure!(!self.started, "Anthropic started the same message twice");
                ensure!(
                    value["message"]["role"] == "assistant",
                    "Invalid Anthropic message role"
                );
                self.started = true;
                if let Some(usage) = value["message"].get("usage") {
                    self.usage.get_or_insert_default().update_anthropic(usage);
                }
            }
            "content_block_start" => self.start_block(&value, emit)?,
            "content_block_delta" => self.append_block(&value, emit)?,
            "content_block_stop" => {
                let index = block_index(&value)?;
                let (_, closed) = self
                    .blocks
                    .get_mut(&index)
                    .ok_or_else(|| anyhow!("Anthropic closed an unknown content block"))?;
                ensure!(!*closed, "Anthropic closed the same content block twice");
                *closed = true;
            }
            "message_delta" => {
                ensure!(
                    self.started,
                    "Anthropic sent a message delta without a message"
                );
                if let Some(reason) = value["delta"]["stop_reason"].as_str() {
                    ensure!(
                        self.finish.is_none(),
                        "Anthropic sent multiple stop reasons"
                    );
                    self.finish = Some(reason.to_owned());
                }
                if let Some(usage) = value.get("usage") {
                    self.usage.get_or_insert_default().update_anthropic(usage);
                }
            }
            "message_stop" => {
                ensure!(
                    self.started,
                    "Anthropic stopped a message that was not started"
                );
                self.stopped = true;
                return Ok(true);
            }
            _ => {} // Anthropic's versioning contract permits new SSE event types.
        }
        Ok(false)
    }

    pub(super) fn finish(self) -> Result<Vec<ToolCall>> {
        if !self.stopped {
            return Err(transient(
                "Anthropic disconnected before completing its response",
            ));
        }
        ensure!(
            self.blocks.values().all(|(_, closed)| *closed),
            "Anthropic disconnected before closing its content blocks"
        );
        match self.finish.as_deref() {
            Some("end_turn" | "stop_sequence" | "refusal")
                if self.tool_count == 0 && self.content_bytes > 0 =>
            {
                Ok(Vec::new())
            }
            Some("tool_use") if self.tool_count > 0 => {
                let mut calls = Vec::with_capacity(self.tool_count);
                for (block, _) in self.blocks.into_values() {
                    if let Block::Tool {
                        mut call,
                        initial_input,
                        streamed_input,
                    } = block
                    {
                        if !streamed_input {
                            call.arguments = initial_input.to_string();
                        }
                        calls.push(call);
                    }
                }
                valid_calls(calls)
            }
            Some("max_tokens") if self.cache_refresh => Ok(Vec::new()),
            Some("max_tokens") => {
                bail!("Anthropic reached its output token limit; the response is incomplete")
            }
            Some("refusal") => bail!("Anthropic declined this request"),
            Some("model_context_window_exceeded") => Err(ProviderFailure::new(
                FailureKind::Overflow,
                "Anthropic reached the model context window limit",
            )
            .into()),
            Some(reason) => bail!(
                "Anthropic ended with {} before returning a usable answer",
                safe_label(reason)
            ),
            None => bail!("Anthropic returned no stop reason"),
        }
    }
}

fn block_index(value: &Value) -> Result<usize> {
    value["index"]
        .as_u64()
        .filter(|index| *index < 256)
        .map(|index| index as usize)
        .ok_or_else(|| anyhow!("Invalid Anthropic content block index"))
}
