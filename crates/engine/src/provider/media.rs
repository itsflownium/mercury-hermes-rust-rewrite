//! Encode captured tool content for each wire protocol. All media is already
//! loaded by the caller. These conversions perform no tool or file access.
use super::protocol::Protocol;
use serde_json::{Value, json};

pub(crate) fn provider_parts(content: &Value, protocol: Protocol) -> Vec<Value> {
    content["parts"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|part| {
            let text = |value: &str| match protocol {
                Protocol::Responses => json!({"type":"input_text","text":value}),
                _ => json!({"type":"text","text":value}),
            };
            if part["type"] == "text" {
                return text(part["text"].as_str().unwrap_or_default());
            }
            let mime = part["mime"].as_str().unwrap_or_default();
            let data = &part["data"];
            let url = || format!("data:{mime};base64,{}", data.as_str().unwrap_or_default());
            match (protocol, mime) {
                (Protocol::OpenAi, mime) if mime.starts_with("image/") => {
                    json!({"type":"image_url","image_url":{"url":url()}})
                }
                (Protocol::OpenAi, "audio/wav" | "audio/mpeg") => {
                    json!({"type":"input_audio","input_audio":{
                "format":if mime=="audio/wav" {"wav"} else {"mp3"},"data":data}})
                }
                (Protocol::OpenAi, "application/pdf") => {
                    json!({"type":"file","file":{"filename":part["name"],"file_data":url()}})
                }
                (Protocol::Responses, mime) if mime.starts_with("image/") => {
                    json!({"type":"input_image","image_url":url()})
                }
                (Protocol::Responses, "application/pdf") => {
                    json!({"type":"input_file","filename":part["name"],"file_data":url()})
                }
                (Protocol::Anthropic, mime)
                    if mime.starts_with("image/") || mime == "application/pdf" =>
                {
                    json!({
                        "type":if mime=="application/pdf" {"document"} else {"image"},
                        "source":{"type":"base64","media_type":mime,"data":data}
                    })
                }
                _ => text(&format!(
                    "The tool returned a {mime} attachment that this protocol cannot receive."
                )),
            }
        })
        .collect()
}

pub(crate) fn chat_messages(messages: Vec<Value>) -> Vec<Value> {
    let mut result = Vec::with_capacity(messages.len());
    let mut attachments = Vec::new();
    for mut message in messages {
        if message["role"] != "tool" {
            // Every outstanding call needs its tool response before a user media message.
            result.append(&mut attachments);
        } else if let Some(content) = message
            .as_object_mut()
            .and_then(|object| object.remove("tool_media"))
        {
            let id = message["tool_call_id"].as_str().unwrap_or_default();
            let mut parts =
                vec![json!({"type":"text","text":format!("Media returned by tool call {id}.")})];
            parts.extend(
                provider_parts(&content, Protocol::OpenAi)
                    .into_iter()
                    .filter(|part| part["type"] != "text"),
            );
            attachments.push(json!({"role":"user","content":parts}));
        }
        result.push(message);
    }
    result.append(&mut attachments);
    result
}
