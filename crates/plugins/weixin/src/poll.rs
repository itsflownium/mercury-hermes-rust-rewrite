use super::{ApiError, Connection, lock, media};
use mercury_gateway_core::messaging::{
    Advance, AttachmentManifest, ConnectionFailure, GatewayError, InboundBody, InboundEvent,
    Ingress, MediaPurpose, MediaSource, Message, Room, RoomKind, Sender,
};
use rusqlite::{OptionalExtension, params};
use serde_json::{Value, json};
use std::{sync::Arc, time::Duration};
use tokio_util::sync::CancellationToken;

pub(super) const TABLE: &str = "
CREATE TABLE IF NOT EXISTS messaging_weixin_state (
    connection TEXT NOT NULL,
    peer TEXT NOT NULL,
    context_token TEXT NOT NULL,
    PRIMARY KEY (connection, peer)
);";

struct ParsedMessage {
    event_id: String,
    peer: String,
    context_token: String,
    text: String,
    media: Vec<media::InboundMedia>,
}

pub(super) fn read_context(ingress: &Ingress, peer: &str) -> anyhow::Result<Option<String>> {
    ingress.storage().read(|db| {
        Ok(db
            .query_row(
                "SELECT context_token FROM messaging_weixin_state WHERE connection = ?1 AND peer = ?2",
                params![ingress.connection_name(), peer],
                |row| row.get::<_, String>(0),
            )
            .optional()?)
    })
}

fn write_context(ingress: &Ingress, peer: &str, token: &str) -> anyhow::Result<()> {
    ingress.storage().write(|tx| {
        tx.execute(
            "INSERT INTO messaging_weixin_state (connection, peer, context_token) VALUES (?1,?2,?3)
             ON CONFLICT(connection, peer) DO UPDATE SET context_token = excluded.context_token",
            params![ingress.connection_name(), peer, token],
        )?;
        Ok(())
    })
}

fn set_ready(connection: &Connection, ready: bool) {
    if let Some(status) = lock(&connection.status).as_object_mut() {
        status.insert("ready".into(), json!(ready));
    }
}

fn report_ready(connection: &Connection, ingress: &Ingress, ready: bool) -> bool {
    set_ready(connection, ready);
    ingress.report_transport_ready(ready).is_ok()
}

async fn sleep_or_cancel(cancel: &CancellationToken, duration: Duration) -> bool {
    tokio::select! {
        _ = cancel.cancelled() => false,
        _ = tokio::time::sleep(duration) => true,
    }
}

pub(super) async fn serve(
    connection: Arc<Connection>,
    ingress: Ingress,
    cancel: CancellationToken,
) -> ConnectionFailure {
    let mut cursor = match ingress.checkpoint("inbox".into()).await {
        Ok(cursor) => cursor.unwrap_or_default(),
        Err(GatewayError::StaleConnection) => return ConnectionFailure::Stopped,
        Err(_) => return ConnectionFailure::Configuration,
    };
    let mut delay = Duration::from_millis(250);
    loop {
        if cancel.is_cancelled() {
            set_ready(&connection, false);
            return ConnectionFailure::Stopped;
        }
        match connection.api.get_updates(&cursor, &cancel).await {
            Ok(updates) => {
                delay = Duration::from_millis(250);
                if !report_ready(&connection, &ingress, true) {
                    return ConnectionFailure::Stopped;
                }
                let next_cursor = changed_cursor(&cursor, updates.cursor);
                let events =
                    match collect_events(&connection, &ingress, &updates.messages, &cancel).await {
                        Ok(events) => events,
                        Err(failure) => return failure,
                    };
                let Some(events) = events else {
                    set_ready(&connection, false);
                    delay = match retry_delay(ApiError::Retryable, delay, &cancel).await {
                        Ok(next) => next,
                        Err(failure) => return failure,
                    };
                    continue;
                };
                let advance = next_cursor.clone().map(|next| Advance {
                    stream: "inbox".into(),
                    previous: (!cursor.is_empty()).then(|| cursor.clone()),
                    checkpoint: next,
                });
                if needs_submit(events.len(), advance.is_some()) {
                    match ingress.submit(events, advance).await {
                        Ok(_) => {
                            if let Some(next) = next_cursor {
                                cursor = next;
                            }
                        }
                        Err(GatewayError::StaleConnection) => {
                            return ConnectionFailure::Stopped;
                        }
                        Err(GatewayError::CheckpointChanged) => {
                            cursor = match ingress.checkpoint("inbox".into()).await {
                                Ok(cursor) => cursor.unwrap_or_default(),
                                Err(GatewayError::StaleConnection) => {
                                    return ConnectionFailure::Stopped;
                                }
                                Err(_) => return ConnectionFailure::Configuration,
                            };
                        }
                        Err(_) => {
                            set_ready(&connection, false);
                            delay = match retry_delay(ApiError::Retryable, delay, &cancel).await {
                                Ok(next) => next,
                                Err(failure) => return failure,
                            };
                            continue;
                        }
                    }
                } else if !sleep_or_cancel(&cancel, Duration::from_millis(50)).await {
                    return ConnectionFailure::Stopped;
                }
            }
            Err(error) => {
                set_ready(&connection, false);
                match retry_delay(error, delay, &cancel).await {
                    Ok(next) => delay = next,
                    Err(failure) => return failure,
                }
            }
        }
    }
}

// A transient media error must retry the whole batch without advancing its cursor.
async fn collect_events(
    connection: &Connection,
    ingress: &Ingress,
    messages: &[Value],
    cancel: &CancellationToken,
) -> Result<Option<Vec<InboundEvent>>, ConnectionFailure> {
    let mut events = Vec::new();
    for value in messages {
        let Some(parsed) = parse_message(value) else {
            continue;
        };
        if !parsed.context_token.is_empty()
            && write_context(ingress, &parsed.peer, &parsed.context_token).is_err()
        {
            return Err(ConnectionFailure::Configuration);
        }
        match build_event(connection, ingress, parsed, cancel).await {
            Ok(event) => events.push(event),
            Err(GatewayError::StaleConnection) => {
                return Err(ConnectionFailure::Stopped);
            }
            Err(GatewayError::TemporarilyUnavailable) => {
                return Ok(None);
            }
            Err(_) => {}
        }
    }
    Ok(Some(events))
}

async fn retry_delay(
    error: ApiError,
    delay: Duration,
    cancel: &CancellationToken,
) -> Result<Duration, ConnectionFailure> {
    let (wait, next) = match error {
        ApiError::Cancelled => return Err(ConnectionFailure::Stopped),
        ApiError::Credentials => return Err(ConnectionFailure::Credentials),
        ApiError::Configuration | ApiError::Rejected { .. } => {
            return Err(ConnectionFailure::Configuration);
        }
        ApiError::RateLimited { retry_after } => (retry_after, delay),
        ApiError::Retryable | ApiError::Network | ApiError::Uncertain => (delay, backoff(delay)),
    };
    if sleep_or_cancel(cancel, wait).await {
        Ok(next)
    } else {
        Err(ConnectionFailure::Stopped)
    }
}

fn parse_message(value: &Value) -> Option<ParsedMessage> {
    if value["message_type"].as_i64() == Some(2) {
        return None;
    }
    let peer = value["from_user_id"].as_str()?.trim();
    if peer.is_empty() {
        return None;
    }
    if value["group_id"]
        .as_str()
        .is_some_and(|group| !group.trim().is_empty())
    {
        return None;
    }
    let id = value["message_id"]
        .as_i64()
        .map(|id| id.to_string())
        .or_else(|| {
            value["message_id"]
                .as_str()
                .filter(|id| !id.trim().is_empty())
                .map(str::to_owned)
        })
        .or_else(|| value["seq"].as_i64().map(|seq| format!("seq-{seq}")))
        .or_else(|| {
            value["client_id"]
                .as_str()
                .filter(|id| !id.trim().is_empty())
                .map(str::to_owned)
        })?;
    let event_id = format!("wx-{id}");
    let context_token = value["context_token"]
        .as_str()
        .unwrap_or_default()
        .trim()
        .to_owned();
    let items = value["item_list"].as_array()?;
    let mut text = String::new();
    let mut media = Vec::new();
    for (index, item) in items.iter().enumerate() {
        match item["type"].as_i64() {
            Some(1) => {
                if let Some(part) = item["text_item"]["text"].as_str()
                    && !part.is_empty()
                {
                    if !text.is_empty() {
                        text.push('\n');
                    }
                    text.push_str(part);
                }
            }
            Some(2..=5) => {
                if let Some(parsed) = media::parse_item(item, index) {
                    if let Some(transcript) = &parsed.transcript {
                        if !text.is_empty() {
                            text.push('\n');
                        }
                        text.push_str(transcript);
                    }
                    media.push(parsed);
                }
            }
            _ => {}
        }
    }
    if text.trim().is_empty() && media.is_empty() {
        return None;
    }
    Some(ParsedMessage {
        event_id,
        peer: peer.to_owned(),
        context_token,
        text,
        media,
    })
}

async fn build_event(
    connection: &Connection,
    ingress: &Ingress,
    parsed: ParsedMessage,
    cancel: &CancellationToken,
) -> Result<InboundEvent, GatewayError> {
    let ParsedMessage {
        event_id,
        peer,
        context_token: _,
        text,
        media: items,
    } = parsed;
    let mut event = InboundEvent {
        id: event_id.clone(),
        room: Room {
            kind: RoomKind::Direct,
            chat: peer.clone(),
            thread: None,
        },
        sender: Sender {
            id: peer,
            roles: Default::default(),
        },
        reply_anchor: Some(event_id),
        mentioned: true,
        body: InboundBody::Message(Message {
            text,
            attachments: Vec::new(),
        }),
    };
    for item in items {
        let name = item.name.clone();
        let grant = ingress
            .authorize_media(
                MediaSource::from(&event),
                AttachmentManifest {
                    name,
                    size: item.plaintext_size,
                    sha256: None,
                },
                MediaPurpose::Attachment,
                Duration::from_secs(60),
            )
            .await?;
        let url = item
            .resolve_url(connection.api.cdn_origin())
            .ok_or(GatewayError::Invalid)?;
        let key = item.key.clone();
        let api = &connection.api;
        let file = ingress
            .stage_attachment(grant, || async {
                let cipher = api
                    .download_media(&url, cancel)
                    .await
                    .map_err(download_failure)?;
                let plain = match key.as_deref() {
                    Some(key) => media::decrypt(&cipher, key).ok_or(GatewayError::Invalid)?,
                    None => cipher,
                };
                Ok(std::io::Cursor::new(plain))
            })
            .await?;
        if let InboundBody::Message(message) = &mut event.body {
            message.attachments.push(file);
        }
    }
    Ok(event)
}

fn download_failure(error: ApiError) -> GatewayError {
    match error {
        ApiError::Rejected { .. } | ApiError::Configuration => GatewayError::Invalid,
        ApiError::Cancelled => GatewayError::StaleConnection,
        ApiError::Credentials
        | ApiError::RateLimited { .. }
        | ApiError::Retryable
        | ApiError::Network
        | ApiError::Uncertain => GatewayError::TemporarilyUnavailable,
    }
}

#[tokio::test]
async fn network_retries_back_off_but_credential_errors_stop() {
    let cancel = CancellationToken::new();
    let delay = Duration::from_millis(10);
    assert_eq!(
        retry_delay(ApiError::Network, delay, &cancel).await,
        Ok(Duration::from_millis(20))
    );
    assert_eq!(
        retry_delay(ApiError::Credentials, delay, &cancel).await,
        Err(ConnectionFailure::Credentials)
    );
    cancel.cancel();
    assert_eq!(
        retry_delay(ApiError::Network, delay, &cancel).await,
        Err(ConnectionFailure::Stopped)
    );
}
#[test]
fn inbound_identity_and_direct_text_are_required() {
    let mut value = serde_json::json!({"from_user_id":"peer","message_id":"one","client_id":"fallback","item_list":[{"type":1,"text_item":{"text":"a"}},{"type":1,"text_item":{"text":"b"}}]});
    let message = parse_message(&value).unwrap();
    assert_eq!(message.event_id, "wx-one");
    assert_eq!(message.text, "a\nb");
    let mut spoken = value.clone();
    spoken["item_list"][1] = json!({"type":3,"voice_item":{"text":"transcript","media":{"full_url":"voice","aes_key":"test"}}});
    assert_eq!(parse_message(&spoken).unwrap().text, "a\ntranscript");
    spoken["item_list"][1]["voice_item"]["text"] = json!("");
    assert_eq!(parse_message(&spoken).unwrap().text, "a");
    value["message_id"] = Value::from(" ");
    assert_eq!(parse_message(&value).unwrap().event_id, "wx-fallback");
    value["group_id"] = Value::from("room");
    assert!(parse_message(&value).is_none());
    value["group_id"] = Value::Null;
    value["message_type"] = Value::from(2);
    assert!(parse_message(&value).is_none());
    value["message_type"] = Value::from(1);
    value["client_id"] = Value::from("");
    assert!(parse_message(&value).is_none());
    value["seq"] = Value::from(3);
    assert_eq!(parse_message(&value).unwrap().event_id, "wx-seq-3");
    value["item_list"] = Value::from(Vec::<Value>::new());
    assert!(parse_message(&value).is_none());
}

fn backoff(delay: Duration) -> Duration {
    (delay * 2).min(Duration::from_secs(5))
}

fn changed_cursor(current: &str, next: String) -> Option<String> {
    (!next.is_empty() && next != current).then_some(next)
}

fn needs_submit(events: usize, checkpoint: bool) -> bool {
    events != 0 || checkpoint
}

#[test]
fn polling_advances_on_empty_pages_and_accepts_events_without_a_new_cursor() {
    assert!(changed_cursor("a", String::new()).is_none());
    assert!(changed_cursor("a", "a".into()).is_none());
    assert_eq!(changed_cursor("a", "b".into()).as_deref(), Some("b"));
    assert!(needs_submit(0, true));
    assert!(needs_submit(1, false));
    assert!(!needs_submit(0, false));
    assert_eq!(backoff(Duration::from_secs(1)), Duration::from_secs(2));
    assert_eq!(backoff(Duration::from_secs(4)), Duration::from_secs(5));
}
