use crate::cli::{CliError, valid_id};
use crate::transport;
use crate::{Connection, MAX_TEXT, lock};
use mercury_gateway_core::messaging::{
    DeliveryBody, DeliveryIntent, DeliveryPart, DeliveryResult, Effect, Ingress, Message,
    ModelMenuButton, PreparationFailure, Prompt, RetryScope, Room, RoomKind, SendAttempt,
};
use std::time::Duration;
use tokio_util::sync::CancellationToken;

const MAX_PARTS: usize = 128;

pub(crate) fn prepare(intent: &DeliveryIntent) -> Result<Vec<DeliveryPart>, PreparationFailure> {
    if !valid_id(&intent.room.chat) {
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
            for attachment in &message.attachments {
                parts.push(make(DeliveryBody::Reply(Message {
                    text: String::new(),
                    attachments: vec![attachment.clone()],
                })));
            }
            if parts.is_empty() || parts.len() > MAX_PARTS {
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

pub(crate) async fn send(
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
    if !eligible(connection, &attempt.payload.room) {
        return DeliveryResult::Rejected;
    }
    if let Err(result) = verify_membership(connection, &attempt.payload.room, cancel).await {
        return result;
    }
    let reply_to = if connection.settings.reply_in_thread {
        match attempt.reply_anchor.as_deref() {
            Some(anchor) if !valid_id(anchor) => return DeliveryResult::Rejected,
            Some(anchor) if !anchor.is_empty() => Some(anchor),
            _ => None,
        }
    } else {
        None
    };
    let (text, attachment) = match &attempt.payload.body {
        DeliveryBody::Reply(message) => {
            if message.attachments.len() > 1 {
                return DeliveryResult::Rejected;
            }
            (message.text.clone(), message.attachments.first().cloned())
        }
        DeliveryBody::Prompt { prompt, .. } => (render_prompt(prompt), None),
        DeliveryBody::ModelMenu { text, buttons } => (render_model_menu(text, buttons), None),
        DeliveryBody::Progress { text, .. } => (text.clone(), None),
        DeliveryBody::Retire { .. } => unreachable!(),
    };
    let room = attempt.payload.room.clone();
    let result = if let Some(attachment) = attachment {
        let bytes = match ingress.reply_artifact(&attempt, &attachment).await {
            Ok(bytes) => bytes,
            Err(_) => return DeliveryResult::AttachmentNotPublished,
        };
        let Ok(directory) = tempfile::tempdir() else {
            return DeliveryResult::AttachmentNotPublished;
        };
        let name = safe_filename(attachment.name());
        let path = directory.path().join(name);
        if tokio::fs::write(&path, &bytes).await.is_err() {
            return DeliveryResult::AttachmentNotPublished;
        }
        connection
            .cli
            .send(&room.chat, &text, reply_to, Some(&path), cancel)
            .await
    } else {
        connection
            .cli
            .send(&room.chat, &text, reply_to, None, cancel)
            .await
    };
    match result {
        Ok(event_id) => {
            transport::remember_sent(ingress, connection, &room, &event_id);
            DeliveryResult::Confirmed {
                receipt: event_id,
                editable_message: None,
            }
        }
        Err(error) => delivery_failure(connection, &room, error),
    }
}

async fn verify_membership(
    connection: &Connection,
    room: &Room,
    cancel: &CancellationToken,
) -> Result<(), DeliveryResult> {
    let present = match room.kind {
        RoomKind::Group => match connection.cli.channels_members(&room.chat, cancel).await {
            Ok(members) => members
                .iter()
                .any(|member| member.pubkey == connection.pubkey),
            Err(error) if error.restricted() => {
                mark_revoked(connection, &room.chat);
                return Err(DeliveryResult::Rejected);
            }
            Err(CliError::Cancelled) => return Err(DeliveryResult::Uncertain),
            Err(_) => {
                return Err(DeliveryResult::Retryable {
                    after: Duration::from_secs(1),
                    scope: RetryScope::Destination,
                });
            }
        },
        RoomKind::Direct => match connection.cli.dms_list(cancel).await {
            Ok(dms) => dms.iter().any(|dm| dm.dm_id == room.chat),
            Err(error) if error.restricted() => {
                mark_revoked(connection, &room.chat);
                return Err(DeliveryResult::Rejected);
            }
            Err(CliError::Cancelled) => return Err(DeliveryResult::Uncertain),
            Err(_) => {
                return Err(DeliveryResult::Retryable {
                    after: Duration::from_secs(1),
                    scope: RetryScope::Destination,
                });
            }
        },
    };
    if present {
        Ok(())
    } else {
        mark_revoked(connection, &room.chat);
        Err(DeliveryResult::Rejected)
    }
}

fn eligible(connection: &Connection, room: &Room) -> bool {
    let membership = lock(&connection.membership);
    if membership.revoked.contains(&room.chat) {
        return false;
    }
    match room.kind {
        RoomKind::Direct => membership.dms.contains(&room.chat),
        RoomKind::Group => membership.channels.contains(&room.chat),
    }
}

fn mark_revoked(connection: &Connection, chat: &str) {
    let mut membership = lock(&connection.membership);
    membership.revoked.insert(chat.to_owned());
    drop(membership);
    transport::update_status_conversations(connection);
}

fn delivery_failure(connection: &Connection, room: &Room, error: CliError) -> DeliveryResult {
    if error.restricted() {
        mark_revoked(connection, &room.chat);
        return DeliveryResult::Rejected;
    }
    if error.rate_limited() {
        return DeliveryResult::Retryable {
            after: Duration::from_secs(1),
            scope: RetryScope::Account,
        };
    }
    match error {
        CliError::Cancelled
        | CliError::Timeout
        | CliError::OutputTooLarge
        | CliError::InvalidReceipt => DeliveryResult::Uncertain,
        CliError::Unavailable => DeliveryResult::Retryable {
            after: Duration::from_secs(1),
            scope: RetryScope::Destination,
        },
        CliError::Rejected(_) => DeliveryResult::Rejected,
        CliError::Failed { code: Some(2), .. } => DeliveryResult::Retryable {
            after: Duration::from_secs(1),
            scope: RetryScope::Destination,
        },
        CliError::Failed {
            category, message, ..
        } => {
            let text = format!("{category} {message}").to_ascii_lowercase();
            if ["invalid", "rejected", "blocked", "denied"]
                .iter()
                .any(|needle| text.contains(needle))
            {
                DeliveryResult::Rejected
            } else {
                DeliveryResult::Uncertain
            }
        }
    }
}

fn safe_filename(value: &str) -> String {
    let name = value.replace('\\', "/");
    let name = name.rsplit('/').next().unwrap_or_default();
    let name: String = name
        .chars()
        .filter(|character| !character.is_control() && *character != '\u{7f}')
        .collect();
    let name = name.trim().trim_start_matches('.');
    if name.is_empty() {
        return "attachment.bin".into();
    }
    if name.len() <= 120 {
        return name.to_owned();
    }
    let mut end = 120;
    while !name.is_char_boundary(end) {
        end -= 1;
    }
    name[..end].to_owned()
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

#[cfg(test)]
mod tests {
    use super::*;
    use mercury_gateway_core::messaging::{Room, RoomKind};

    fn room() -> Room {
        Room {
            kind: RoomKind::Group,
            chat: "chan-1".into(),
            thread: Some("root".into()),
        }
    }

    #[test]
    fn replies_split_by_character_limit_and_keep_order() {
        let intent = |text: String| DeliveryIntent {
            id: "delivery".into(),
            room: room(),
            reply_anchor: Some("root".into()),
            edit_target: None,
            body: DeliveryBody::Reply(Message::text(text)),
        };
        assert!(prepare(&intent(" ".into())).is_err());
        let parts = prepare(&intent("界".repeat(MAX_TEXT + 1))).unwrap();
        assert_eq!(parts.len(), 2);
        assert_eq!(parts[0].room, room());
        assert!(prepare(&intent("x".repeat(MAX_TEXT * 128 + 1))).is_err());
    }

    #[test]
    fn prompt_rendering_offers_only_supported_responses() {
        let text = render_prompt(&Prompt::Approval {
            text: "Command shortened".into(),
            allow_session: false,
            allow_persistent: false,
            deny_only: true,
        });
        assert!(text.ends_with("Reply with /deny"));
        assert!(!text.contains("/approve"));
        let menu = render_model_menu(
            "Pick",
            &[ModelMenuButton {
                label: "One".into(),
                args: "secret".into(),
            }],
        );
        assert_eq!(menu, "Pick\nModels: One");
    }
}
