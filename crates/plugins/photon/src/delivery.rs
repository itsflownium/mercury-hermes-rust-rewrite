use super::{ApiError, Connection, MAX_TEXT, lock, storage};
use base64::Engine;
use mercury_gateway_core::messaging::{
    DeliveryBody, DeliveryIntent, DeliveryPart, DeliveryResult, Effect, GatewayError, Ingress,
    Message, ModelMenuButton, PreparationFailure, Prompt, Response, RetryScope, SendAttempt,
};
use serde_json::json;
use std::time::Duration;
use tokio_util::sync::CancellationToken;

const MAX_PARTS: usize = 128;
const MAX_ATTACHMENT_BYTES: usize = 20 * 1024 * 1024;
const PROMPT_LIFETIME: Duration = Duration::from_secs(15 * 60);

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
            if parts.is_empty() || parts.len() > MAX_PARTS {
                return Err(PreparationFailure::Rejected);
            }
            Ok(parts)
        }
        DeliveryBody::Prompt { .. }
        | DeliveryBody::ModelMenu { .. }
        | DeliveryBody::Progress { .. } => Ok(vec![make(intent.body.clone())]),
        DeliveryBody::Retire { .. } => Ok(vec![make(intent.body.clone())]),
    }
}

pub(super) fn prompt_poll(prompt: &Prompt) -> Option<(String, Vec<storage::PromptOption>)> {
    match prompt {
        Prompt::Approval {
            text,
            allow_session,
            allow_persistent,
            deny_only,
        } => {
            if *deny_only {
                return None;
            }
            let mut options = vec![storage::PromptOption {
                label: "Approve".into(),
                response: Response::Approve,
            }];
            if *allow_session {
                options.push(storage::PromptOption {
                    label: "Approve for session".into(),
                    response: Response::ApproveForSession,
                });
            }
            if *allow_persistent {
                options.push(storage::PromptOption {
                    label: "Approve persistently".into(),
                    response: Response::ApprovePersistently,
                });
            }
            options.push(storage::PromptOption {
                label: "Deny".into(),
                response: Response::Deny,
            });
            Some((format!("Approval required: {text}"), options))
        }
        Prompt::Clarification { question, choices } => {
            if choices.is_empty() {
                return None;
            }
            let options = choices
                .iter()
                .map(|choice| storage::PromptOption {
                    label: choice.clone(),
                    response: Response::Clarify(choice.clone()),
                })
                .collect();
            Some((question.clone(), options))
        }
    }
}

pub(super) fn render_prompt(prompt: &Prompt) -> String {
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

enum Operation {
    Text(String),
    Attachment {
        name: String,
        bytes: Vec<u8>,
    },
    Poll {
        title: String,
        options: Vec<storage::PromptOption>,
    },
}

impl Operation {
    fn kind(&self) -> &'static str {
        match self {
            Self::Text(_) => "text",
            Self::Attachment { .. } => "attachment",
            Self::Poll { .. } => "poll",
        }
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
    if lock(&connection.status)["revoked"] == true {
        return DeliveryResult::Rejected;
    }
    if let Err(error) = ingress.recheck_send(&attempt).await {
        return match error {
            GatewayError::TemporarilyUnavailable => DeliveryResult::Retryable {
                after: Duration::from_secs(1),
                scope: RetryScope::Part,
            },
            _ => DeliveryResult::Rejected,
        };
    }
    let operation = match operation(attempt.clone(), ingress).await {
        Ok(operation) => operation,
        Err(result) => return result,
    };
    let operation_key = match storage::operation_key(&attempt) {
        Ok(key) => key,
        Err(_) => return DeliveryResult::Rejected,
    };
    let reservation = match storage::reserve(ingress, &attempt, &operation_key, operation.kind()) {
        Ok(reservation) => reservation,
        Err(error) => return gateway_failure(error),
    };
    if reservation.account != connection.account
        || reservation.space_id != attempt.payload.room.chat
    {
        return DeliveryResult::Uncertain;
    }
    match reservation.state.as_str() {
        "reserved" => {}
        "accepted" | "confirmed" => {
            return match reservation.receipt {
                Some(receipt) => DeliveryResult::Confirmed {
                    receipt,
                    editable_message: None,
                },
                None => DeliveryResult::Uncertain,
            };
        }
        _ => return DeliveryResult::Uncertain,
    }
    if let Operation::Poll { options, .. } = &operation
        && let DeliveryBody::Prompt { action_id, .. } = &attempt.payload.body
        && let Err(error) = storage::stage_prompt(
            ingress,
            &operation_key,
            action_id,
            &attempt.payload.room.chat,
            &attempt.payload.room,
            options,
            PROMPT_LIFETIME,
        )
    {
        let _ = storage::record_result(ingress, &attempt, "retryable", None);
        return gateway_failure(error);
    }
    if cancel.is_cancelled() {
        let _ = storage::record_result(ingress, &attempt, "uncertain", None);
        return DeliveryResult::Uncertain;
    }
    let _ = connection
        .api
        .typing(&attempt.payload.room.chat, "start", cancel)
        .await;
    let result = match &operation {
        Operation::Text(text) => {
            connection
                .api
                .send_text(
                    &attempt.payload.room.chat,
                    text,
                    "text",
                    &operation_key,
                    cancel,
                )
                .await
        }
        Operation::Attachment { name, bytes } => {
            let data = base64::engine::general_purpose::STANDARD.encode(bytes);
            connection
                .api
                .send_attachment(
                    &attempt.payload.room.chat,
                    name,
                    mime_type(name),
                    &data,
                    "attachment",
                    None,
                    &operation_key,
                    cancel,
                )
                .await
        }
        Operation::Poll { title, options } => {
            let labels: Vec<String> = options.iter().map(|option| option.label.clone()).collect();
            connection
                .api
                .send_poll(
                    &attempt.payload.room.chat,
                    title,
                    &labels,
                    &operation_key,
                    cancel,
                )
                .await
        }
    };
    let _ = connection
        .api
        .typing(&attempt.payload.room.chat, "stop", cancel)
        .await;
    match result {
        Ok(receipt) => {
            if storage::record_outbound(
                ingress,
                &receipt,
                &attempt.payload.room,
                &operation_key,
                operation.kind(),
            )
            .is_err()
                || storage::record_result(ingress, &attempt, "accepted", Some(&receipt)).is_err()
            {
                return DeliveryResult::Uncertain;
            }
            DeliveryResult::Confirmed {
                receipt,
                editable_message: None,
            }
        }
        Err(error) => delivery_failure(connection, ingress, &attempt, error),
    }
}

async fn operation(attempt: SendAttempt, ingress: &Ingress) -> Result<Operation, DeliveryResult> {
    match &attempt.payload.body {
        DeliveryBody::Reply(message) if !message.text.trim().is_empty() => {
            Ok(Operation::Text(message.text.clone()))
        }
        DeliveryBody::Reply(message) => {
            let Some(file) = message.attachments.first() else {
                return Err(DeliveryResult::Rejected);
            };
            if message.attachments.len() != 1 {
                return Err(DeliveryResult::Rejected);
            }
            let bytes =
                ingress
                    .reply_artifact(&attempt, file)
                    .await
                    .map_err(|error| match error {
                        GatewayError::TemporarilyUnavailable => DeliveryResult::Retryable {
                            after: Duration::from_secs(1),
                            scope: RetryScope::Part,
                        },
                        _ => DeliveryResult::Rejected,
                    })?;
            if bytes.is_empty() || bytes.len() > MAX_ATTACHMENT_BYTES {
                return Err(DeliveryResult::Rejected);
            }
            Ok(Operation::Attachment {
                name: file.name().to_owned(),
                bytes,
            })
        }
        DeliveryBody::Prompt { prompt, .. } => {
            if let Some((title, options)) = prompt_poll(prompt) {
                Ok(Operation::Poll { title, options })
            } else {
                Ok(Operation::Text(render_prompt(prompt)))
            }
        }
        DeliveryBody::ModelMenu { text, buttons } => {
            Ok(Operation::Text(render_model_menu(text, buttons)))
        }
        DeliveryBody::Progress { text, .. } => Ok(Operation::Text(text.clone())),
        DeliveryBody::Retire { .. } => Err(DeliveryResult::Confirmed {
            receipt: "retired".into(),
            editable_message: None,
        }),
    }
}

fn delivery_failure(
    connection: &Connection,
    ingress: &Ingress,
    attempt: &SendAttempt,
    error: ApiError,
) -> DeliveryResult {
    match error {
        ApiError::Cancelled | ApiError::Uncertain => {
            let _ = storage::record_result(ingress, attempt, "uncertain", None);
            DeliveryResult::Uncertain
        }
        ApiError::Network => {
            let _ = storage::record_result(ingress, attempt, "retryable", None);
            DeliveryResult::Retryable {
                after: Duration::from_secs(1),
                scope: RetryScope::Part,
            }
        }
        ApiError::RateLimited { retry_after } => {
            let _ = storage::record_result(ingress, attempt, "retryable", None);
            DeliveryResult::Retryable {
                after: retry_after,
                scope: RetryScope::Account,
            }
        }
        ApiError::Retryable => {
            let _ = storage::record_result(ingress, attempt, "retryable", None);
            DeliveryResult::Retryable {
                after: Duration::from_secs(1),
                scope: RetryScope::Part,
            }
        }
        ApiError::Credentials => {
            let _ = storage::record_result(ingress, attempt, "rejected", None);
            if let Some(status) = lock(&connection.status).as_object_mut() {
                status.insert("revoked".into(), json!(true));
                status.insert("ready".into(), json!(false));
            }
            let _ = ingress.report_transport_ready(false);
            DeliveryResult::Rejected
        }
        ApiError::Configuration | ApiError::Gone | ApiError::Rejected { .. } => {
            let _ = storage::record_result(ingress, attempt, "rejected", None);
            DeliveryResult::Rejected
        }
    }
}

fn gateway_failure(error: GatewayError) -> DeliveryResult {
    match error {
        GatewayError::TemporarilyUnavailable => DeliveryResult::Retryable {
            after: Duration::from_secs(1),
            scope: RetryScope::Part,
        },
        _ => DeliveryResult::Rejected,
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

fn mime_type(name: &str) -> &'static str {
    match name
        .rsplit('.')
        .next()
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("txt") => "text/plain",
        Some("md") => "text/markdown",
        Some("csv") => "text/csv",
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("gif") => "image/gif",
        Some("pdf") => "application/pdf",
        Some("wav") => "audio/wav",
        Some("ogg") => "audio/ogg",
        Some("mp4") => "video/mp4",
        _ => "application/octet-stream",
    }
}

#[test]
fn replies_allow_exactly_128_text_parts_and_reject_empty_or_oversized_messages() {
    use mercury_gateway_core::messaging::{Room, RoomKind};
    let intent = |text: String| DeliveryIntent {
        id: "id".into(),
        room: Room {
            kind: RoomKind::Direct,
            chat: "space".into(),
            thread: None,
        },
        reply_anchor: None,
        edit_target: None,
        body: DeliveryBody::Reply(Message::text(text)),
    };
    assert!(prepare(&intent(" ".into())).is_err());
    assert_eq!(
        prepare(&intent("x".repeat(MAX_TEXT * 128))).unwrap().len(),
        128
    );
    assert!(prepare(&intent("x".repeat(MAX_TEXT * 128 + 1))).is_err());
}

#[test]
fn prompt_polls_bind_native_options_and_fall_back_to_text() {
    let approval = Prompt::Approval {
        text: "Run the command".into(),
        allow_session: true,
        allow_persistent: false,
        deny_only: false,
    };
    let (title, options) = prompt_poll(&approval).unwrap();
    assert!(title.contains("Run the command"));
    assert_eq!(options.len(), 3);
    assert_eq!(options[0].label, "Approve");
    assert_eq!(options[1].response, Response::ApproveForSession);
    assert_eq!(options[2].response, Response::Deny);

    let deny_only = Prompt::Approval {
        text: "Run the command".into(),
        allow_session: false,
        allow_persistent: false,
        deny_only: true,
    };
    assert!(prompt_poll(&deny_only).is_none());
    assert!(render_prompt(&deny_only).ends_with("Reply with /deny"));

    let empty = Prompt::Clarification {
        question: "Which city?".into(),
        choices: vec![],
    };
    assert!(prompt_poll(&empty).is_none());
    assert_eq!(render_prompt(&empty), "Which city?");
}

#[test]
fn model_menus_show_only_button_labels() {
    let buttons = ["One", "Two"].map(|label| ModelMenuButton {
        label: label.into(),
        args: "secret".into(),
    });
    assert_eq!(
        render_model_menu("Pick", &buttons),
        "Pick\nModels: One, Two"
    );
}
