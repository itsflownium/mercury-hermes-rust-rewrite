//! One decoder per request. A parsed delta or tool call fences provider fallback
//! even when the frame itself or a later frame fails validation.
use super::*;

pub(super) enum Decoder {
    Chat(OpenAiStream),
    Anthropic(AnthropicStream),
    Responses(ResponsesStream),
}

impl Decoder {
    pub(super) fn new(provider: &Provider, cache_refresh: bool, keep_items: bool) -> Self {
        match provider.protocol {
            Protocol::OpenAi => Self::Chat(OpenAiStream::new(
                cache_refresh,
                provider.options.reasoning_field.clone().unwrap_or_default(),
            )),
            Protocol::Anthropic => Self::Anthropic(AnthropicStream::new(cache_refresh)),
            Protocol::Responses => Self::Responses(ResponsesStream::new(
                keep_items,
                provider.aliases_reserved_tools(),
                provider.compaction.triggers(),
            )),
        }
    }

    pub(super) fn accept(
        &mut self,
        event: &str,
        data: &str,
        emit: &mut impl FnMut(&str) -> Result<()>,
    ) -> Result<bool> {
        match self {
            Self::Chat(_) if event == "error" => {
                let error: Value = serde_json::from_str(data).unwrap_or(Value::Null);
                Err(provider_error(&error))
            }
            Self::Chat(stream) => stream.accept(data, emit),
            Self::Anthropic(stream) => stream.accept(data, emit),
            Self::Responses(stream) => stream.accept(data, emit),
        }
    }

    pub(super) fn committed(&self) -> bool {
        match self {
            Self::Chat(stream) => stream.committed(),
            Self::Anthropic(stream) => stream.committed(),
            Self::Responses(stream) => stream.committed(),
        }
    }

    pub(super) fn finish(self, scope: &str, cache_refresh: bool) -> Result<ProviderOutput> {
        let mut continuation = None;
        let mut truncated = false;
        let mut response_items = Vec::new();
        let mut reasoning_summary = String::new();
        let (usage, calls) = match self {
            Self::Chat(mut stream) => {
                truncated = stream.truncated();
                continuation = stream.reasoning_content.take().map(|reasoning_content| {
                    crate::history::ProviderContinuation {
                        route: scope.to_owned(),
                        reasoning_content,
                        parts: Vec::new(),
                    }
                });
                (stream.usage, stream.finish())
            }
            Self::Anthropic(stream) => (stream.usage, stream.finish()),
            Self::Responses(mut stream) => {
                reasoning_summary = std::mem::take(&mut stream.reasoning_summary);
                response_items = std::mem::take(&mut stream.items);
                (stream.usage, stream.finish())
            }
        };
        // Paid maintenance must meter truncated replies. Ordinary turns
        // still reject incomplete answers, including ones with usage.
        let (calls, maintenance_error) = match (calls, cache_refresh, usage) {
            (Err(error), true, Some(_)) => (Vec::new(), Some(error)),
            (result, _, _) => (result?, None),
        };
        Ok(ProviderOutput {
            usage,
            truncated,
            calls,
            maintenance_error,
            reasoning_summary,
            response_items,
            continuation,
            rejected_reasoning: false,
            replay_route: None,
            cache_body: None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn accept(decoder: &mut Decoder, event: Value) -> Result<bool> {
        decoder.accept("message", &event.to_string(), &mut |_| Ok(()))
    }

    #[test]
    fn every_truncated_json_prefix_of_a_chat_frame_fails_without_committing_output() {
        let data = json!({"choices":[{"index":0,"delta":{"content":"a雪b"},"finish_reason":null}]})
            .to_string();
        for (i, _) in data.char_indices() {
            let mut parser = Decoder::Chat(OpenAiStream::default());
            let mut emitted = false;
            let result = parser.accept("message", &data[..i], &mut |_| {
                emitted = true;
                Ok(())
            });
            assert!(!emitted && !parser.committed());
            if i > 0 {
                assert!(result.is_err(), "accepted incomplete prefix at {i}");
            }
        }
    }

    #[test]
    fn incomplete_anthropic_deltas_do_not_commit_content() {
        let data=json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"a雪b"}}).to_string();
        for (i, _) in data.char_indices().skip(1) {
            let mut parser = Decoder::Anthropic(AnthropicStream::default());
            let result = parser.accept("content_block_delta", &data[..i], &mut |_| {
                panic!("incomplete delta emitted text")
            });
            assert!(result.is_err() && !parser.committed());
        }
    }

    #[test]
    fn a_bad_tool_delta_cannot_undo_output_from_the_same_frame() {
        let mut decoder = Decoder::Chat(OpenAiStream::default());
        let mut text = String::new();
        let event = json!({"choices":[{"index":0,"delta":{
            "content":"visible", "tool_calls":[{"index":MAX_TOOL_CALLS}]
        }}]});
        let result = decoder.accept("message", &event.to_string(), &mut |part| {
            text.push_str(part);
            Ok(())
        });
        assert!(result.is_err());
        assert_eq!(text, "visible");
        assert!(decoder.committed());
    }

    #[test]
    fn protocol_specific_output_before_text_fences_a_retry() {
        let mut chat = Decoder::Chat(OpenAiStream::default());
        accept(
            &mut chat,
            json!({"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"call"}]}}]}),
        )
        .unwrap();
        assert!(chat.committed());

        let mut messages = Decoder::Anthropic(AnthropicStream::default());
        accept(
            &mut messages,
            json!({"type":"message_start","message":{"role":"assistant"}}),
        )
        .unwrap();
        assert!(!messages.committed());
        accept(&mut messages, json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}})).unwrap();
        assert!(messages.committed());

        let mut responses = Decoder::Responses(ResponsesStream::default());
        accept(&mut responses, json!({"type":"response.created"})).unwrap();
        assert!(!responses.committed());
        accept(
            &mut responses,
            json!({"type":"response.reasoning_summary_text.delta","delta":"step"}),
        )
        .unwrap();
        assert!(responses.committed());
    }
}
