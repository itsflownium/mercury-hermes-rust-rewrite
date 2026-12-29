use super::{ApiError, Connection, MAX_TEXT, media, poll};
use mercury_gateway_core::messaging::{
    DeliveryBody, DeliveryIntent, DeliveryPart, DeliveryResult, Effect, Ingress, Message,
    ModelMenuButton, PreparationFailure, Prompt, RetryScope, SendAttempt,
};
use rand::RngCore;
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
            let mut parts = Vec::new();
            for text in split_text(&message.text, MAX_TEXT) {
                parts.push(make(DeliveryBody::Reply(Message::text(text))));
            }
            for file in &message.attachments {
                parts.push(make(DeliveryBody::Reply(Message {
                    text: String::new(),
                    attachments: vec![file.clone()],
                })));
            }
            if parts.is_empty() || parts.len() > 128 {
                return Err(PreparationFailure::Rejected);
            }
            Ok(parts)
        }
        DeliveryBody::Prompt { prompt, .. } => Ok(vec![make(DeliveryBody::Reply(Message::text(
            render_prompt(prompt),
        )))]),
        DeliveryBody::ModelMenu { text, buttons } => Ok(vec![make(DeliveryBody::Reply(
            Message::text(render_model_menu(text, buttons)),
        ))]),
        DeliveryBody::Progress { text, .. } => {
            Ok(vec![make(DeliveryBody::Reply(Message::text(text.clone())))])
        }
        DeliveryBody::Retire { .. } => Ok(vec![make(intent.body.clone())]),
    }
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
    let context_token = match poll::read_context(ingress, &peer) {
        Ok(context) => match context.and_then(usable_context) {
            Some(token) => token,
            None => return DeliveryResult::Rejected,
        },
        Err(_) => return DeliveryResult::Uncertain,
    };
    let client_id = format!("wx-{}-{}", attempt.delivery_id, attempt.part);
    let item_list = match &attempt.payload.body {
        DeliveryBody::Reply(message) if !message.attachments.is_empty() => {
            let Some(artifact) = message.attachments.first() else {
                return DeliveryResult::Rejected;
            };
            let bytes = match ingress.reply_artifact(&attempt, artifact).await {
                Ok(bytes) => bytes,
                Err(_) => return DeliveryResult::Rejected,
            };
            match upload_item(connection, &peer, artifact.name(), &bytes, cancel).await {
                Ok(item) => vec![item],
                Err(error) => return delivery_failure(error),
            }
        }
        DeliveryBody::Reply(message) => {
            let text = message.text.clone();
            if text.trim().is_empty() {
                return DeliveryResult::Rejected;
            }
            vec![json!({"type": 1, "text_item": {"text": text}})]
        }
        DeliveryBody::Prompt { prompt, .. } => {
            vec![json!({"type": 1, "text_item": {"text": render_prompt(prompt)}})]
        }
        DeliveryBody::ModelMenu { text, buttons } => vec![json!({
            "type": 1,
            "text_item": {"text": render_model_menu(text, buttons)},
        })],
        DeliveryBody::Progress { text, .. } => {
            vec![json!({"type": 1, "text_item": {"text": text}})]
        }
        DeliveryBody::Retire { .. } => unreachable!(),
    };
    match connection
        .api
        .send_message(&peer, &context_token, &client_id, item_list, cancel)
        .await
    {
        Ok(()) => DeliveryResult::Confirmed {
            receipt: client_id,
            editable_message: None,
        },
        Err(error) => delivery_failure(error),
    }
}

async fn upload_item(
    connection: &Connection,
    peer: &str,
    name: &str,
    bytes: &[u8],
    cancel: &CancellationToken,
) -> Result<serde_json::Value, ApiError> {
    let media_type = media::media_type_for_name(name);
    let mut key = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut key);
    let ciphertext = media::encrypt(bytes, &key);
    let mut filekey_bytes = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut filekey_bytes);
    let filekey = hex::encode(filekey_bytes);
    let target = connection
        .api
        .get_upload_url(
            &filekey,
            media_type,
            peer,
            bytes.len(),
            &media::md5_hex(bytes),
            ciphertext.len(),
            &hex::encode(key),
            cancel,
        )
        .await?;
    let url = media::upload_url(
        connection.api.cdn_origin(),
        target.full_url.as_deref(),
        target.upload_param.as_deref(),
        &filekey,
    )
    .ok_or(ApiError::Configuration)?;
    let param = connection
        .api
        .upload_media(&url, &ciphertext, cancel)
        .await?;
    Ok(media::media_item(
        media_type,
        name,
        bytes.len(),
        ciphertext.len(),
        &param,
        &key,
    ))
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

#[test]
fn menu_exposes_only_button_labels() {
    assert_eq!(render_model_menu("Pick", &[]), "Pick");
    let buttons = ["One", "Two"].map(|label| ModelMenuButton {
        label: label.into(),
        args: "secret".into(),
    });
    assert_eq!(
        render_model_menu("Pick", &buttons),
        "Pick\nModels: One, Two"
    );
}

#[test]
fn replies_allow_exactly_128_parts_but_reject_empty_and_oversized_messages() {
    use mercury_gateway_core::messaging::{Room, RoomKind};
    let reply = |text: String| {
        prepare(&DeliveryIntent {
            id: "id".into(),
            room: Room {
                kind: RoomKind::Direct,
                chat: "user".into(),
                thread: None,
            },
            reply_anchor: None,
            edit_target: None,
            body: DeliveryBody::Reply(Message::text(text)),
        })
    };
    assert!(reply(" ".into()).is_err());
    assert_eq!(reply("x".repeat(MAX_TEXT * 128)).unwrap().len(), 128);
    assert!(reply("x".repeat(MAX_TEXT * 128 + 1)).is_err());
}

fn usable_context(token: String) -> Option<String> {
    (!token.trim().is_empty()).then_some(token)
}

#[test]
fn delivery_requires_a_nonblank_context_token() {
    assert!(usable_context(String::new()).is_none());
    assert!(usable_context("  ".into()).is_none());
    assert_eq!(usable_context("token".into()).as_deref(), Some("token"));
}
