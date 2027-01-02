//! Build the chat request envelope from messages already normalized for the wire.
use serde_json::{Value, json};

pub(super) fn chat(model: &str, messages: Vec<Value>) -> Value {
    let mut body = json!({"model":model,"messages":null,"stream":true});
    // Serializing the owned vector through json! would copy every message and media byte.
    body["messages"] = Value::Array(messages);
    body
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chat_envelope_preserves_wire_bytes_and_all_message_fields() {
        let messages = vec![
            json!({"role":"system","content":"Instructions\nλ"}),
            json!({"role":"user","content":[
                {"type":"text","text":"quote: \" and newline: \n"},
                {"type":"image_url","image_url":{"url":"data:image/png;base64,AAAA"}},
                {"type":"input_audio","input_audio":{"data":"AAAA","format":"wav"}},
                {"type":"file","file":{"filename":"note.pdf","file_data":"data:application/pdf;base64,AAAA"}}
            ]}),
            json!({"role":"assistant","content":null,"reasoning_content":"saved reasoning",
                "tool_calls":[{"id":"call-1","type":"function","function":{
                    "name":"example","arguments":"{\"nested\":[1,true,null]}"
                },"extra_content":{"signature":"opaque"}}],
                "future_field":{"nested":[false,0,1.5,{"keep":"everything"}]}}),
            json!({"role":"tool","tool_call_id":"call-1","content":"tool output"}),
        ];
        let expected = json!({"model":"fixture-model","messages":messages,"stream":true});
        let actual = chat("fixture-model", messages);
        assert_eq!(
            serde_json::to_vec(&actual).unwrap(),
            serde_json::to_vec(&expected).unwrap()
        );
    }

    #[test]
    fn chat_envelope_moves_message_and_media_allocations() {
        let messages = vec![json!({"role":"user","content":"A".repeat(4 * 1024 * 1024)})];
        let array = messages.as_ptr();
        let media = messages[0]["content"].as_str().unwrap().as_ptr();
        let body = chat("fixture-model", messages);
        assert_eq!(body["messages"].as_array().unwrap().as_ptr(), array);
        assert_eq!(
            body["messages"][0]["content"].as_str().unwrap().as_ptr(),
            media
        );
        assert_eq!(
            body["messages"][0]["content"].as_str().unwrap().len(),
            4 * 1024 * 1024
        );
    }

    #[test]
    fn chat_envelope_keeps_empty_messages_as_an_array() {
        assert_eq!(
            chat("fixture-model", Vec::new()),
            json!({
                "model":"fixture-model","messages":[],"stream":true
            })
        );
    }
}
