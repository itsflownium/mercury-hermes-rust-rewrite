//! Reduce a request to a single native user turn. Supplied roles are context
//! from the client and must never become profile instructions or approvals.
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;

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
    #[serde(flatten)]
    extra: BTreeMap<String, Value>,
}

#[derive(Deserialize)]
struct Message {
    role: String,
    content: Value,
    #[serde(rename = "type")]
    kind: Option<String>,
    #[serde(flatten)]
    extra: BTreeMap<String, Value>,
}

#[derive(Deserialize)]
struct Text {
    #[serde(rename = "type")]
    kind: String,
    text: String,
    #[serde(flatten)]
    extra: BTreeMap<String, Value>,
}

pub(super) struct Turn {
    pub prompt: String,
    pub model: Option<String>,
    pub session: Option<String>,
    pub previous: Option<String>,
    pub stream: bool,
    pub background: bool,
}

#[derive(Debug)]
pub(super) enum Error {
    Invalid(&'static str),
    Unsupported(String, &'static str),
}

impl From<&'static str> for Error {
    fn from(message: &'static str) -> Self {
        Self::Invalid(message)
    }
}

// SDK serializers may include unset options as null. Reject the first actual
// option in stable order, without reflecting arbitrary values into errors.
fn check_extra(extra: &BTreeMap<String, Value>, prefix: &str) -> Result<(), Error> {
    if let Some((key, _)) = extra.iter().find(|(_, value)| !value.is_null()) {
        if key.is_empty() || key.len() > 128 || key.chars().any(char::is_control) {
            return Err(Error::Invalid("Unsupported parameter name"));
        }
        return Err(Error::Unsupported(
            format!("{prefix}{key}"),
            "Omit this option or set it to null",
        ));
    }
    Ok(())
}

fn content(value: Value, extra: &BTreeMap<String, Value>, path: &str) -> Result<String, Error> {
    check_extra(extra, &format!("{path}."))?;
    if let Value::String(text) = value {
        return Ok(text);
    }
    let parts: Vec<Text> =
        serde_json::from_value(value).map_err(|_| "Only text content is supported")?;
    let mut text = String::new();
    for (index, part) in parts.into_iter().enumerate() {
        check_extra(&part.extra, &format!("{path}.content[{index}]."))?;
        if !matches!(part.kind.as_str(), "text" | "input_text" | "output_text") {
            return Err("Only text content is supported".into());
        }
        text.push_str(&part.text);
    }
    Ok(text)
}

fn prompt(
    mut messages: Vec<Message>,
    field: &str,
    instructions: Option<String>,
    continuing: bool,
) -> Result<String, Error> {
    let last = messages.pop().ok_or("Provide at least one user message")?;
    if last.role != "user" || last.kind.as_deref().is_some_and(|kind| kind != "message") {
        return Err("End the request with a user message".into());
    }
    let text = content(
        last.content,
        &last.extra,
        &format!("{field}[{}]", messages.len()),
    )?;
    if text.trim().is_empty() {
        return Err("Provide a non-empty user message".into());
    }
    if continuing && !messages.is_empty() {
        return Err("Send only the next user message when continuing a saved session".into());
    }
    let mut context = Vec::new();
    if let Some(instructions) = instructions {
        context.push(json!({"role":"instructions","content":instructions}));
    }
    for (index, message) in messages.into_iter().enumerate() {
        if !matches!(
            message.role.as_str(),
            "user" | "assistant" | "system" | "developer"
        ) || message
            .kind
            .as_deref()
            .is_some_and(|kind| kind != "message")
        {
            return Err("Only text messages are supported".into());
        }
        let text = content(
            message.content,
            &message.extra,
            &format!("{field}[{index}]"),
        )?;
        context.push(json!({"role":message.role,"content":text}));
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
    fn options(&self) -> Result<(), Error> {
        check_extra(&self.extra, "")?;
        let (param, reason) = if self.store == Some(false) {
            ("store", "This profile stores native session receipts")
        } else if self.tools.as_ref().is_some_and(|items| !items.is_empty()) {
            ("tools", "The profile controls server-side tools")
        } else if self
            .tool_choice
            .as_ref()
            .is_some_and(|choice| choice != "auto")
        {
            ("tool_choice", "Client tool selection is unsupported")
        } else if self.n.is_some_and(|n| n != 1) {
            ("n", "Only one completion is supported")
        } else {
            return Ok(());
        };
        Err(Error::Unsupported(param.into(), reason))
    }

    fn validate(&self, protocol: Protocol) -> Result<(), &'static str> {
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
        self.options()?;
        self.validate(protocol)?;
        if let (Some(id), Some(other)) = (&self.session_id, header)
            && id != other
        {
            return Err("Conflicting session identifiers".into());
        }
        let session = self.session_id.or_else(|| header.map(str::to_owned));
        if session
            .as_ref()
            .is_some_and(|id| id.is_empty() || id.len() > 256)
        {
            return Err("Invalid session identifier".into());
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
                    extra: BTreeMap::new(),
                }],
                items => serde_json::from_value(items)
                    .map_err(|_| "Use a string or text message array for input")?,
            },
        };
        let prompt = prompt(
            messages,
            if protocol == Protocol::Chat {
                "messages"
            } else {
                "input"
            },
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
    fn property_generated_unicode_turns_round_trip_through_both_protocols() {
        for token in ["界", "🦀", "e\u{301}", "\ntext\t", "\"}\\", "a\u{0000}b"] {
            for len in [1, 2, 7, 128, 1024] {
                let text = format!("start{}end", token.repeat(len));
                for (protocol, data) in [
                    (
                        Protocol::Chat,
                        json!({"model":"mercury","messages":[{"role":"user","content":text}]}),
                    ),
                    (Protocol::Responses, json!({"input":text})),
                ] {
                    let request: Request = serde_json::from_value(data).unwrap();
                    let turn = request.turn(protocol, None).unwrap();
                    assert_eq!(turn.prompt, text);
                    assert!(turn.session.is_none() && turn.previous.is_none());
                }
            }
        }
    }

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
    }

    #[test]
    fn only_unset_options_are_ignored() {
        let request: Request = serde_json::from_value(json!({
            "input":[{"role":"user","name":null,"content":[{"type":"text","text":"ok","detail":null}]}],
            "temperature":null,"max_tokens":null
        })).unwrap();
        assert_eq!(
            request.turn(Protocol::Responses, None).unwrap().prompt,
            "ok"
        );
        for value in [json!(false), json!(0), json!(""), json!([]), json!({})] {
            let request: Request =
                serde_json::from_value(json!({"input":"x","unknown":value})).unwrap();
            assert!(
                matches!(request.turn(Protocol::Responses,None),Err(Error::Unsupported(param, _)) if param == "unknown")
            );
        }
    }

    #[test]
    fn errors_bound_untrusted_parameter_names() {
        for key in ["".to_owned(), "unsafe\nkey".to_owned(), "x".repeat(129)] {
            let request: Request = serde_json::from_value(json!({"input":"x",(key):true})).unwrap();
            assert!(matches!(
                request.turn(Protocol::Responses, None),
                Err(Error::Invalid(_))
            ));
        }
    }
}
