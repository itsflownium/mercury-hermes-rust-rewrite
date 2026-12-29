use super::{ApiError, Connection, MAX_TEXT, lock};
use mercury_gateway_core::messaging::{
    DeliveryBody, DeliveryIntent, DeliveryPart, DeliveryResult, Effect, Ingress, Message,
    ModelMenuButton, PreparationFailure, Prompt, RetryScope, SendAttempt,
};
use serde_json::json;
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
            let parts = split_text(&message.text, MAX_TEXT);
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
    let parts = split_text(&text, MAX_TEXT);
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
    _ingress: &Ingress,
    cancel: &CancellationToken,
) -> DeliveryResult {
    if matches!(attempt.payload.body, DeliveryBody::Retire { .. }) {
        return DeliveryResult::Confirmed {
            receipt: "retired".into(),
            editable_message: None,
        };
    }
    let space = attempt.payload.room.chat.clone();
    if space.trim().is_empty() {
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
    match connection
        .api
        .create_message(
            &space,
            attempt.payload.room.thread.as_deref(),
            &text,
            cancel,
        )
        .await
    {
        Ok(receipt) => {
            if let Some(status) = lock(&connection.status).as_object_mut() {
                status.insert("reauthorization_required".into(), json!(false));
            }
            DeliveryResult::Confirmed {
                receipt,
                editable_message: None,
            }
        }
        Err(error) => {
            if matches!(error, ApiError::Credentials) {
                if let Some(status) = lock(&connection.status).as_object_mut() {
                    status.insert("reauthorization_required".into(), json!(true));
                }
            }
            delivery_failure(error)
        }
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

fn split_text(text: &str, max_chars: usize) -> Vec<String> {
    if text.trim().is_empty() {
        return Vec::new();
    }
    let chars: Vec<char> = text.chars().collect();
    chars
        .chunks(max_chars)
        .map(|chunk| chunk.iter().collect())
        .collect()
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
