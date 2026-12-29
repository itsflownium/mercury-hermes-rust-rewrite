use super::{ApiError, Connection, intake, lock, store};
use mercury_gateway_core::messaging::{
    DeliveryBody, DeliveryIntent, DeliveryPart, DeliveryResult, Effect, Ingress, Message,
    ModelMenuButton, PreparationFailure, Prompt, RetryScope, SendAttempt,
};
use std::time::Duration;
use tokio_util::sync::CancellationToken;

pub(super) fn prepare(intent: &DeliveryIntent) -> Result<Vec<DeliveryPart>, PreparationFailure> {
    if intent.room.chat.trim().is_empty() {
        return Err(PreparationFailure::Rejected);
    }
    let make = |body| DeliveryPart {
        room: intent.room.clone(),
        body,
        effect: Effect::default(),
        edit_target: None,
    };
    match &intent.body {
        DeliveryBody::Reply(message) => {
            if !message.attachments.is_empty() {
                return Err(PreparationFailure::Unsupported);
            }
            let parts = split_segments(&message.text);
            if parts.is_empty() || parts.len() > 128 {
                return Err(PreparationFailure::Rejected);
            }
            Ok(parts
                .into_iter()
                .map(|text| make(DeliveryBody::Reply(Message::text(text))))
                .collect())
        }
        DeliveryBody::Prompt { prompt, .. } => text_parts(&make, render_prompt(prompt)),
        DeliveryBody::ModelMenu { text, buttons } => {
            text_parts(&make, render_model_menu(text, buttons))
        }
        DeliveryBody::Progress { text, .. } => text_parts(&make, text.clone()),
        DeliveryBody::Retire { .. } => Ok(vec![make(intent.body.clone())]),
    }
}

fn text_parts(
    make: &impl Fn(DeliveryBody) -> DeliveryPart,
    text: String,
) -> Result<Vec<DeliveryPart>, PreparationFailure> {
    let parts = split_segments(&text);
    if parts.is_empty() || parts.len() > 128 {
        return Err(PreparationFailure::Rejected);
    }
    Ok(parts
        .into_iter()
        .map(|text| make(DeliveryBody::Reply(Message::text(text))))
        .collect())
}

pub(super) async fn send(
    connection: &Connection,
    attempt: SendAttempt,
    ingress: &Ingress,
    cancel: &CancellationToken,
) -> DeliveryResult {
    if matches!(attempt.payload.body, DeliveryBody::Retire { .. }) {
        return DeliveryResult::Confirmed {
            receipt: "retired".into(),
            editable_message: None,
        };
    }
    let peer = attempt.payload.room.chat.clone();
    if peer.trim().is_empty() {
        return DeliveryResult::Rejected;
    }
    let text = match &attempt.payload.body {
        DeliveryBody::Reply(message) => {
            if !message.attachments.is_empty() {
                return DeliveryResult::Rejected;
            }
            message.text.clone()
        }
        DeliveryBody::Prompt { prompt, .. } => render_prompt(prompt),
        DeliveryBody::ModelMenu { text, buttons } => render_model_menu(text, buttons),
        DeliveryBody::Progress { text, .. } => text.clone(),
        DeliveryBody::Retire { .. } => unreachable!(),
    };
    if text.trim().is_empty() {
        return DeliveryResult::Rejected;
    }
    match store::read_opted_out(ingress, &peer) {
        Ok(true) => return DeliveryResult::Rejected,
        Ok(false) => {}
        Err(_) => return DeliveryResult::Uncertain,
    }
    let port = lock(&connection.status)["webhook_port"]
        .as_u64()
        .and_then(|port| u16::try_from(port).ok())
        .unwrap_or(connection.settings.webhook_port);
    let status_callback = intake::status_url(&connection.settings, port);
    match connection
        .api
        .send_message(
            &connection.settings.from_number,
            &peer,
            &text,
            &status_callback,
            cancel,
        )
        .await
    {
        Ok(message) => {
            let _ = store::record_message(
                ingress,
                &message.sid,
                &peer,
                &attempt.delivery_id,
                attempt.part,
                attempt.attempt,
                &message.status,
            );
            DeliveryResult::Confirmed {
                receipt: message.sid,
                editable_message: None,
            }
        }
        Err(error) => delivery_failure(error),
    }
}

fn delivery_failure(error: ApiError) -> DeliveryResult {
    match error {
        ApiError::Cancelled | ApiError::Network | ApiError::Uncertain => DeliveryResult::Uncertain,
        ApiError::Credentials | ApiError::Configuration | ApiError::Rejected { .. } => {
            DeliveryResult::Rejected
        }
        ApiError::RateLimited { retry_after } => DeliveryResult::Retryable {
            after: retry_after,
            scope: RetryScope::Account,
        },
        ApiError::Retryable => DeliveryResult::Retryable {
            after: Duration::from_secs(1),
            scope: RetryScope::Part,
        },
    }
}

fn split_segments(text: &str) -> Vec<String> {
    if text.trim().is_empty() {
        return Vec::new();
    }
    let gsm = text.chars().all(|c| gsm7_len(c).is_some());
    if gsm {
        let total: usize = text.chars().filter_map(gsm7_len).sum();
        if total <= 160 {
            return vec![text.to_owned()];
        }
        let mut parts = Vec::new();
        let mut current = String::new();
        let mut used = 0;
        for c in text.chars() {
            let len = gsm7_len(c).unwrap_or(1);
            if used + len > 153 && !current.is_empty() {
                parts.push(std::mem::take(&mut current));
                used = 0;
            }
            current.push(c);
            used += len;
        }
        if !current.is_empty() {
            parts.push(current);
        }
        return parts;
    }
    let chars: Vec<char> = text.chars().collect();
    if chars.len() <= 70 {
        return vec![text.to_owned()];
    }
    chars
        .chunks(67)
        .map(|chunk| chunk.iter().collect())
        .collect()
}

fn gsm7_len(c: char) -> Option<usize> {
    if c.is_ascii() {
        if matches!(c, '^' | '{' | '}' | '\\' | '[' | ']' | '~' | '|') {
            Some(2)
        } else if c.is_ascii_control() && !matches!(c, '\n' | '\r' | '\t') {
            None
        } else {
            Some(1)
        }
    } else {
        None
    }
}

#[test]
fn incomplete_commands_offer_only_denial() {
    let text = render_prompt(&Prompt::Approval {
        text: "Command shortened".into(),
        allow_session: false,
        allow_persistent: false,
        deny_only: true,
    });
    assert!(text.ends_with("Reply with /deny"));
    assert!(!text.contains("/approve"));
}

fn render_prompt(prompt: &Prompt) -> String {
    match prompt {
        Prompt::Approval {
            text,
            allow_session,
            allow_persistent,
            deny_only,
        } => {
            let mut reply = String::from("Approval required:\n");
            reply.push_str(text);
            if *deny_only {
                reply.push_str("\nReply with /deny");
                return reply;
            }
            reply.push_str("\nReply with /approve");
            if *allow_session {
                reply.push_str(", /approve-session");
            }
            if *allow_persistent {
                reply.push_str(", /approve-always");
            }
            reply.push_str(" or /deny");
            reply
        }
        Prompt::Clarification { question, choices } => {
            if choices.is_empty() {
                question.clone()
            } else {
                format!("{question}\nChoices: {}", choices.join(", "))
            }
        }
    }
}

fn render_model_menu(text: &str, buttons: &[ModelMenuButton]) -> String {
    if buttons.is_empty() {
        return text.to_owned();
    }
    let labels = buttons
        .iter()
        .map(|button| button.label.as_str())
        .collect::<Vec<_>>()
        .join(", ");
    format!("{text}\nModels: {labels}")
}
