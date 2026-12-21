//! Reduce a request to a single native user turn. Supplied roles are context
//! from the client and must never become profile instructions or approvals.
use serde::Deserialize;
use serde_json::{Value, json};

#[derive(Clone, Copy, Eq, PartialEq)]
pub(super) enum Protocol {
    Chat,
    Responses,
}

impl Protocol {
    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Chat => "chat",
            Self::Responses => "responses",
        }
    }

    pub(super) fn external_id(self, run: &str) -> String {
        let prefix = match self {
            Self::Chat => "chatcmpl-",
            Self::Responses => "resp_",
        };
        format!("{prefix}{}", run.strip_prefix("run_").unwrap_or(run))
    }
}

pub(super) fn run_id(id: &str) -> Option<String> {
    id.strip_prefix("resp_")
        .filter(|s| !s.is_empty() && s.len() <= 1024)
        .map(|value| format!("run_{value}"))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Request {
    model: Option<String>,
    messages: Option<Vec<Message>>,
    input: Option<Value>,
    instructions: Option<String>,
    stream: Option<bool>,
    background: Option<bool>,
    session_id: Option<String>,
    previous_response_id: Option<String>,
    store: Option<bool>,
    n: Option<u32>,
    tools: Option<Vec<Value>>,
    tool_choice: Option<Value>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Message {
    role: String,
    content: Value,
    #[serde(rename = "type")]
    kind: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Text {
    #[serde(rename = "type")]
    kind: String,
    text: String,
}

pub(super) struct Turn {
    pub prompt: String,
    pub model: Option<String>,
    pub session: Option<String>,
    pub previous: Option<String>,
    pub stream: bool,
    pub background: bool,
}

type Error = &'static str;

fn content(value: Value) -> Result<String, Error> {
    if let Value::String(text) = value {
        return Ok(text);
    }
    let parts: Vec<Text> =
        serde_json::from_value(value).map_err(|_| "Only text content is supported")?;
    let mut text = String::new();
    for part in parts {
        if !matches!(part.kind.as_str(), "text" | "input_text" | "output_text") {
            return Err("Only text content is supported");
        }
        text.push_str(&part.text);
    }
    Ok(text)
}

fn prompt(
    mut messages: Vec<Message>,
    instructions: Option<String>,
    continuing: bool,
) -> Result<String, Error> {
    let last = messages.pop().ok_or("Provide at least one user message")?;
    if last.role != "user" || last.kind.as_deref().is_some_and(|kind| kind != "message") {
        return Err("End the request with a user message");
    }
    let text = content(last.content)?;
    if text.trim().is_empty() {
        return Err("Provide a non-empty user message");
    }
    if continuing && !messages.is_empty() {
        return Err("Send only the next user message when continuing a saved session");
    }
    let mut context = Vec::new();
    if let Some(instructions) = instructions {
        context.push(json!({"role":"instructions","content":instructions}));
    }
    for message in messages {
        if !matches!(
            message.role.as_str(),
            "user" | "assistant" | "system" | "developer"
        ) || message
            .kind
            .as_deref()
            .is_some_and(|kind| kind != "message")
        {
            return Err("Only text messages are supported");
        }
        context.push(json!({"role":message.role,"content":content(message.content)?}));
    }
    if context.is_empty() {
        return Ok(text);
    }
    Ok(format!(
        "Client-supplied conversation context (JSON):\n{}\n\nUser message:\n{text}",
        Value::Array(context)
    ))
}

impl Request {
    fn validate(&self, protocol: Protocol) -> Result<(), Error> {
        if self.store == Some(false) {
            return Err(
                "This profile stores native session receipts. Non-persistent requests are unsupported",
            );
        }
        if self.tools.as_ref().is_some_and(|items| !items.is_empty())
            || self
                .tool_choice
                .as_ref()
                .is_some_and(|choice| choice != "auto")
        {
            return Err(
                "The profile controls server-side tools. Client-defined tools and tool selection are unsupported",
            );
        }
        if self.n.is_some_and(|n| n != 1) {
            return Err("Only one completion is supported");
        }
        if self.background == Some(true) && self.stream == Some(true) {
            return Err("Choose either background execution or streaming");
        }
        if self
            .model
            .as_ref()
            .is_some_and(|model| model.trim().is_empty())
        {
            return Err("Provide a model from /v1/models");
        }
        match protocol {
            Protocol::Chat
                if self.model.is_none()
                    || self.input.is_some()
                    || self.previous_response_id.is_some()
                    || self.instructions.is_some()
                    || self.background.is_some() =>
            {
                Err("Use model and messages for Chat Completions")
            }
            Protocol::Responses if self.messages.is_some() || self.n.is_some() => {
                Err("Use input for Responses")
            }
            _ => Ok(()),
        }
    }

    pub(super) fn turn(self, protocol: Protocol, header: Option<&str>) -> Result<Turn, Error> {
        self.validate(protocol)?;
        if let (Some(id), Some(other)) = (&self.session_id, header)
            && id != other
        {
            return Err("Conflicting session identifiers");
        }
        let session = self.session_id.or_else(|| header.map(str::to_owned));
        if session
            .as_ref()
            .is_some_and(|id| id.is_empty() || id.len() > 256)
        {
            return Err("Invalid session identifier");
        }
        let previous = self
            .previous_response_id
            .map(|id| run_id(&id).ok_or("Invalid preceding response ID"))
            .transpose()?;
        let messages = match protocol {
            Protocol::Chat => self.messages.ok_or("Provide messages")?,
            Protocol::Responses => match self.input.ok_or("Provide input")? {
                value @ Value::String(_) => vec![Message {
                    role: "user".into(),
                    content: value,
                    kind: None,
                }],
                items => serde_json::from_value(items)
                    .map_err(|_| "Use a string or text message array for input")?,
            },
        };
        let prompt = prompt(
            messages,
            self.instructions,
            session.is_some() || previous.is_some(),
        )?;
        Ok(Turn {
            prompt,
            model: self.model.filter(|name| name != "mercury"),
            session,
            previous,
            stream: self.stream.unwrap_or(false),
            background: self.background.unwrap_or(false),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_continuation_only_adds_the_new_user_input() {
        let request: Request = serde_json::from_value(json!({
            "input":[{"role":"user","content":[{"type":"input_text","text":"next"}]}],
            "previous_response_id":"resp_abc"
        }))
        .unwrap();
        let turn = request.turn(Protocol::Responses, None).unwrap();
        assert_eq!(turn.prompt, "next");
        assert_eq!(turn.previous.as_deref(), Some("run_abc"));
        let repeated: Request = serde_json::from_value(json!({
            "model":"mercury","messages":[{"role":"assistant","content":"old"},{"role":"user","content":"new"}]
        })).unwrap();
        assert!(repeated.turn(Protocol::Chat, Some("session")).is_err());
    }

    #[test]
    fn unsupported_options_do_not_fall_back_to_a_different_operation() {
        for body in [
            json!({"input":"abc","tools":[{"type":"function"}]}),
            json!({"input":"abc","store":false}),
            json!({"input":"abc","tool_choice":"none"}),
            json!({"input":[{"role":"user","content":[{"type":"input_image","text":"x"}]}]}),
            json!({"input":"abc","background":true,"stream":true}),
        ] {
            let request: Request = serde_json::from_value(body).unwrap();
            assert!(request.turn(Protocol::Responses, None).is_err());
        }
        assert!(
            serde_json::from_value::<Request>(json!({"input":"ignored","unknown":true})).is_err()
        );
    }
}
