//! SimpleX preparation, structured `/_send` delivery and uncertain effect reconciliation.
use super::{Connection, MAX_PARTS, MAX_TEXT, state};
use mercury_gateway_core::messaging::{
    DeliveryBody, DeliveryIntent, DeliveryPart, DeliveryResult, Effect, GatewayError, Ingress,
    Message, ModelMenuButton, PreparationFailure, Prompt, RetryScope, Room, RoomKind, SendAttempt,
};
use serde_json::{Value, json};
use std::time::Duration;
use tokio_util::sync::CancellationToken;

use super::daemon::{self, ChatRef, Command, DaemonError};

pub(crate) fn prepare(intent: &DeliveryIntent) -> Result<Vec<DeliveryPart>, PreparationFailure> {
    if ChatRef::from_room(&intent.room).is_none() {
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
            let chunks = split_text(&message.text, MAX_TEXT);
            let mut parts = Vec::new();
            if message.attachments.is_empty() {
                for chunk in chunks {
                    parts.push(make(DeliveryBody::Reply(Message::text(chunk))));
                }
            } else {
                let total = message.attachments.len() + chunks.len().saturating_sub(1);
                if total > MAX_PARTS {
                    return Err(PreparationFailure::Rejected);
                }
                for (index, attachment) in message.attachments.iter().enumerate() {
                    let text = if index == 0 {
                        chunks.first().cloned().unwrap_or_default()
                    } else {
                        String::new()
                    };
                    parts.push(make(DeliveryBody::Reply(Message {
                        text,
                        attachments: vec![attachment.clone()],
                    })));
                }
                for chunk in chunks.into_iter().skip(1) {
                    parts.push(make(DeliveryBody::Reply(Message::text(chunk))));
                }
            }
            if parts.is_empty() || parts.len() > MAX_PARTS {
                return Err(PreparationFailure::Rejected);
            }
            Ok(parts)
        }
        DeliveryBody::Prompt { .. }
        | DeliveryBody::ModelMenu { .. }
        | DeliveryBody::Progress { .. }
        | DeliveryBody::Retire { .. } => Ok(vec![make(intent.body.clone())]),
    }
}

pub(crate) fn prepare_with_ingress(
    connection: &Connection,
    intent: &DeliveryIntent,
    ingress: &Ingress,
) -> Result<Vec<DeliveryPart>, PreparationFailure> {
    let parts = prepare(intent)?;
    if let DeliveryBody::Prompt { action_id, .. } = &intent.body {
        state::record_prompt(ingress, &connection.binding.tag, &intent.room, action_id)
            .map_err(|_| PreparationFailure::Rejected)?;
    }
    Ok(parts)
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
    let room = &attempt.payload.room;
    let Some(chat) = ChatRef::from_room(room) else {
        return DeliveryResult::Rejected;
    };
    if ingress.recheck_send(&attempt).await.is_err() {
        return DeliveryResult::Rejected;
    }
    if let Ok(Some(false)) = state::chat_joined(ingress, &connection.binding.tag, room) {
        return DeliveryResult::Rejected;
    }
    if cancel.is_cancelled() {
        return DeliveryResult::Uncertain;
    }
    let (text, attachment) = match &attempt.payload.body {
        DeliveryBody::Reply(message) => {
            (message.text.clone(), message.attachments.first().cloned())
        }
        DeliveryBody::Prompt { prompt, .. } => (render_prompt(prompt), None),
        DeliveryBody::ModelMenu { text, buttons } => (render_model_menu(text, buttons), None),
        DeliveryBody::Progress { text, .. } => (text.clone(), None),
        DeliveryBody::Retire { .. } => unreachable!(),
    };
    let max_file = connection.settings.max_file();
    let (kind, file_name, file_size, file_path, msg_content) = if let Some(artifact) = attachment {
        if artifact.name().trim().is_empty() {
            return DeliveryResult::AttachmentNotPublished;
        }
        let bytes = match ingress.reply_artifact(&attempt, &artifact).await {
            Ok(bytes) => bytes,
            Err(GatewayError::Forbidden | GatewayError::Invalid) => {
                return DeliveryResult::AttachmentNotPublished;
            }
            Err(GatewayError::StaleConnection) => return DeliveryResult::Rejected,
            Err(_) => {
                return DeliveryResult::Retryable {
                    after: Duration::from_secs(1),
                    scope: RetryScope::Part,
                };
            }
        };
        if bytes.is_empty() || bytes.len() > max_file {
            return DeliveryResult::AttachmentNotPublished;
        }
        let path =
            match stage_exchange(connection, ingress, &attempt, artifact.name(), &bytes).await {
                Ok(path) => path,
                Err(()) => {
                    return DeliveryResult::Retryable {
                        after: Duration::from_secs(1),
                        scope: RetryScope::Part,
                    };
                }
            };
        let name = artifact.name().to_owned();
        let size = bytes.len() as i64;
        let content = match media_kind(&name) {
            "image" => json!({"type": "image", "text": text, "image": ""}),
            "voice" => json!({"type": "voice", "text": text, "duration": 0}),
            _ => json!({"type": "file", "text": text}),
        };
        (
            media_kind(&name),
            Some(name),
            Some(size),
            Some(path),
            content,
        )
    } else {
        if text.trim().is_empty() {
            return DeliveryResult::Rejected;
        }
        (
            "text",
            None,
            None,
            None,
            json!({"type": "text", "text": text}),
        )
    };
    let anchor = state::read_anchor(ingress, &connection.binding.tag, room)
        .ok()
        .flatten()
        .unwrap_or(0);
    let effect = state::EffectRow {
        binding: connection.binding.tag.clone(),
        delivery: attempt.delivery_id.clone(),
        part: attempt.part,
        attempt: attempt.attempt,
        kind: if kind == "text" { "text" } else { "file" }.into(),
        room: room.clone(),
        text: text.clone(),
        file_name: file_name.clone(),
        file_size,
        anchor,
        state: "sending".into(),
        receipt: None,
        file_state: None,
        file_path: file_path
            .as_ref()
            .and_then(|path| path.to_str())
            .map(str::to_owned),
    };
    if state::put_effect(ingress, &effect).is_err() {
        return DeliveryResult::Retryable {
            after: Duration::from_secs(1),
            scope: RetryScope::Part,
        };
    }
    let mut composed = serde_json::Map::new();
    if let Some(path) = &file_path {
        let path = path.to_string_lossy().to_string();
        composed.insert("fileSource".into(), json!({"filePath": path}));
    }
    if attempt.part == 0
        && let Some(quoted) = attempt
            .reply_anchor
            .as_deref()
            .and_then(|anchor| anchor.parse::<i64>().ok())
            .filter(|id| *id > 0)
    {
        composed.insert("quotedItemId".into(), json!(quoted));
    }
    composed.insert("msgContent".into(), msg_content);
    composed.insert("mentions".into(), json!({}));
    let command = Command::Send {
        chat,
        messages: vec![Value::Object(composed)],
    };
    match connection.client.request(&command, cancel).await {
        Err(error) => send_error(ingress, &attempt, error),
        Ok(response) => {
            if let Some(error) = daemon::command_error(&response) {
                let transient = error.to_ascii_lowercase().contains("timeout")
                    || error.to_ascii_lowercase().contains("temporar")
                    || error.to_ascii_lowercase().contains("not connected");
                let _ = state::set_effect_state(
                    ingress,
                    &attempt.delivery_id,
                    attempt.part,
                    attempt.attempt,
                    if transient { "retryable" } else { "rejected" },
                    None,
                    None,
                );
                return if transient {
                    DeliveryResult::Retryable {
                        after: Duration::from_secs(1),
                        scope: RetryScope::Destination,
                    }
                } else {
                    DeliveryResult::Rejected
                };
            }
            let matched = if daemon::event_user_matches(&response, &connection.binding) {
                matching_sent_item(&response, room, kind, &text, file_name.as_deref())
            } else {
                Match::None
            };
            match matched {
                Match::One(item_id) => {
                    let receipt = item_id.to_string();
                    let _ = state::set_effect_state(
                        ingress,
                        &attempt.delivery_id,
                        attempt.part,
                        attempt.attempt,
                        "confirmed",
                        Some(&receipt),
                        None,
                    );
                    DeliveryResult::Confirmed {
                        receipt,
                        editable_message: None,
                    }
                }
                Match::None | Match::Many => {
                    let _ = state::set_effect_state(
                        ingress,
                        &attempt.delivery_id,
                        attempt.part,
                        attempt.attempt,
                        "uncertain",
                        None,
                        None,
                    );
                    DeliveryResult::Uncertain
                }
            }
        }
    }
}

fn send_error(ingress: &Ingress, attempt: &SendAttempt, error: DaemonError) -> DeliveryResult {
    match error {
        DaemonError::NotWritten => {
            let _ = state::set_effect_state(
                ingress,
                &attempt.delivery_id,
                attempt.part,
                attempt.attempt,
                "not_written",
                None,
                None,
            );
            DeliveryResult::Retryable {
                after: Duration::from_secs(1),
                scope: RetryScope::Destination,
            }
        }
        DaemonError::Disconnected | DaemonError::Timeout | DaemonError::Cancelled => {
            let _ = state::set_effect_state(
                ingress,
                &attempt.delivery_id,
                attempt.part,
                attempt.attempt,
                "uncertain",
                None,
                None,
            );
            DeliveryResult::Uncertain
        }
    }
}

async fn stage_exchange(
    connection: &Connection,
    ingress: &Ingress,
    attempt: &SendAttempt,
    name: &str,
    bytes: &[u8],
) -> Result<std::path::PathBuf, ()> {
    let stage = stage_name(&attempt.delivery_id, attempt.part, attempt.attempt);
    let directory = ingress
        .root()
        .join("simplex-exchange")
        .join(&connection.binding.tag)
        .join(stage);
    tokio::fs::create_dir_all(&directory)
        .await
        .map_err(|_| ())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        tokio::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o700))
            .await
            .map_err(|_| ())?;
    }
    let filename = safe_file_name(name);
    let path = directory.join(filename);
    tokio::fs::write(&path, bytes).await.map_err(|_| ())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        tokio::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))
            .await
            .map_err(|_| ())?;
    }
    Ok(path)
}

fn stage_name(delivery: &str, part: u32, attempt: u32) -> String {
    let delivery: String = delivery
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .take(64)
        .collect();
    format!("{delivery}-{part}-{attempt}")
}

fn safe_file_name(name: &str) -> String {
    let name: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .take(96)
        .collect();
    if name.is_empty() || name == "." || name == ".." {
        "attachment".into()
    } else {
        name
    }
}

fn media_kind(name: &str) -> &'static str {
    let extension = name
        .rsplit_once('.')
        .map(|(_, extension)| extension.to_ascii_lowercase())
        .unwrap_or_default();
    match extension.as_str() {
        "png" | "jpg" | "jpeg" | "gif" | "webp" => "image",
        "ogg" | "opus" | "mp3" | "m4a" | "wav" | "aac" | "oga" => "voice",
        _ => "file",
    }
}

enum Match {
    One(i64),
    None,
    Many,
}

fn matching_sent_item(
    response: &Value,
    room: &Room,
    kind: &str,
    text: &str,
    file_name: Option<&str>,
) -> Match {
    let body = daemon::response_body(response);
    let items: Vec<&Value> = match body.get("chatItems").and_then(Value::as_array) {
        Some(items) => items.iter().collect(),
        None => {
            if body.get("chatItem").is_some() {
                vec![body]
            } else {
                Vec::new()
            }
        }
    };
    let mut matches = Vec::new();
    for item in items {
        let Some(SentItem {
            destination,
            item_id,
            msg_type,
            text: item_text,
            file_name: item_file,
        }) = parse_sent_item(item)
        else {
            continue;
        };
        if destination != *room {
            continue;
        }
        let content_matches = if kind == "text" {
            msg_type == "text" && item_text.as_deref() == Some(text)
        } else {
            msg_type != "text"
                && file_name.is_some()
                && item_file.as_deref() == file_name
                && item_text.as_deref() == Some(text)
        };
        if content_matches {
            matches.push(item_id);
        }
    }
    match matches.len() {
        0 => Match::None,
        1 => Match::One(matches[0]),
        _ => Match::Many,
    }
}

pub(crate) struct SentItem {
    pub destination: Room,
    pub item_id: i64,
    pub msg_type: String,
    pub text: Option<String>,
    pub file_name: Option<String>,
}

pub(crate) fn parse_sent_item(item: &Value) -> Option<SentItem> {
    let chat_info = item.get("chatInfo")?;
    let destination = match chat_info.get("type")?.as_str()? {
        "direct" => {
            let id = chat_info.pointer("/contact/contactId")?.as_i64()?;
            if id <= 0 {
                return None;
            }
            Room {
                kind: RoomKind::Direct,
                chat: id.to_string(),
                thread: None,
            }
        }
        "group" => {
            let id = chat_info.pointer("/groupInfo/groupId")?.as_i64()?;
            if id <= 0 {
                return None;
            }
            Room {
                kind: RoomKind::Group,
                chat: id.to_string(),
                thread: None,
            }
        }
        _ => return None,
    };
    let chat_item = item.get("chatItem")?;
    let direction = chat_item.pointer("/chatDir/type")?.as_str()?;
    match direction {
        "directSnd" if destination.kind == RoomKind::Direct => {}
        "groupSnd" if destination.kind == RoomKind::Group => {}
        _ => return None,
    }
    let item_id = chat_item
        .pointer("/meta/itemId")?
        .as_i64()
        .filter(|id| *id > 0)?;
    let content = chat_item.get("content")?;
    if content.get("type").and_then(Value::as_str) != Some("sndMsgContent") {
        return None;
    }
    let msg = content.get("msgContent")?;
    let msg_type = msg.get("type")?.as_str()?.to_owned();
    let text = msg.get("text").and_then(Value::as_str).map(str::to_owned);
    let file = chat_item
        .get("file")
        .and_then(|file| file.get("fileName"))
        .and_then(Value::as_str)
        .map(str::to_owned);
    Some(SentItem {
        destination,
        item_id,
        msg_type,
        text,
        file_name: file,
    })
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

    #[test]
    fn prompt_rendering_only_offers_available_decisions() {
        let text = render_prompt(&Prompt::Approval {
            text: "Command shortened".into(),
            allow_session: false,
            allow_persistent: false,
            deny_only: true,
        });
        assert!(text.ends_with("Reply with /deny"));
        assert!(!text.contains("/approve"));
    }

    #[test]
    fn attachment_names_stay_inside_the_exchange_file() {
        assert_eq!(stage_name("delivery", 0, 1), "delivery-0-1");
        assert_eq!(safe_file_name("note.txt"), "note.txt");
        assert!(!stage_name("a/b", 0, 1).contains('/'));
        assert!(!safe_file_name("../x").contains('/'));
    }

    #[test]
    fn media_kinds_preserve_native_image_and_voice() {
        assert_eq!(media_kind("photo.PNG"), "image");
        assert_eq!(media_kind("note.ogg"), "voice");
        assert_eq!(media_kind("archive.zip"), "file");
    }
}
