use super::{Connection, hex, update_status};
use axum::{
    Router,
    body::{Body, to_bytes},
    extract::State,
    http::{HeaderMap, StatusCode},
    routing::post,
};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use mercury_gateway_core::messaging::{
    ConnectionFailure, Disposition, GatewayError, InboundBody, InboundEvent, Ingress, InputAlias,
    Message, ReceiverLease, Room, RoomKind, Sender,
    runtime::{db, now, valid_id},
};
use ring::{digest, hmac};
use rusqlite::{OptionalExtension, Transaction, params};
use serde_json::{Value, json};
use std::{future::IntoFuture, sync::Arc, time::Duration};
use subtle::ConstantTimeEq;
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;

pub(super) const TABLES: &str = "
CREATE TABLE IF NOT EXISTS messaging_line_events (
    connection TEXT NOT NULL,
    webhook_event TEXT NOT NULL,
    fingerprint TEXT NOT NULL,
    event TEXT NOT NULL,
    message_id TEXT,
    state TEXT NOT NULL,
    disposition TEXT,
    input TEXT,
    created_at INTEGER NOT NULL,
    PRIMARY KEY(connection, webhook_event)
);
CREATE TABLE IF NOT EXISTS messaging_line_messages (
    connection TEXT NOT NULL,
    message_id TEXT NOT NULL,
    event TEXT NOT NULL,
    fingerprint TEXT NOT NULL,
    PRIMARY KEY(connection, message_id)
);
CREATE TABLE IF NOT EXISTS messaging_line_reply_tokens (
    connection TEXT NOT NULL,
    event TEXT NOT NULL,
    webhook_event TEXT NOT NULL,
    channel TEXT NOT NULL,
    actor TEXT NOT NULL,
    room TEXT NOT NULL,
    token TEXT NOT NULL,
    received_at INTEGER NOT NULL,
    event_time INTEGER NOT NULL,
    expires_at INTEGER NOT NULL,
    state TEXT NOT NULL,
    reserved_delivery TEXT,
    reserved_part INTEGER,
    reserved_attempt INTEGER,
    reserved_at INTEGER,
    PRIMARY KEY(connection, event)
);
CREATE TABLE IF NOT EXISTS messaging_line_conflicts (
    connection TEXT NOT NULL,
    webhook_event TEXT NOT NULL,
    fingerprint TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    PRIMARY KEY(connection, webhook_event, fingerprint)
);
";

const MAX_BODY: usize = 1024 * 1024;
const MAX_EVENTS: usize = 100;
const PROVIDER_TOKEN_LIMIT_MS: i64 = 60_000;

struct ReceiverState {
    connection: Arc<Connection>,
    ingress: Ingress,
    lease: Arc<ReceiverLease>,
}

struct ReadyGuard {
    connection: Arc<Connection>,
    ingress: Ingress,
}

impl Drop for ReadyGuard {
    fn drop(&mut self) {
        update_status(&self.connection, |status| {
            status["ready"] = json!(false);
            status["receiver_ready"] = json!(false);
        });
        let _ = self.ingress.report_transport_ready(false);
    }
}

pub(super) async fn serve(
    connection: Arc<Connection>,
    ingress: Ingress,
    cancel: CancellationToken,
) -> ConnectionFailure {
    let lease = match ingress.claim_receiver() {
        Ok(lease) => Arc::new(lease),
        Err(GatewayError::Conflict) => {
            set_receiver_status(&connection, "receiver_in_use");
            return ConnectionFailure::Retryable;
        }
        Err(GatewayError::StaleConnection) => return ConnectionFailure::Stopped,
        Err(_) => return ConnectionFailure::Configuration,
    };
    if let Err(error) = resume(&ingress).await {
        set_receiver_status(&connection, "resume_failed");
        return match error {
            GatewayError::StaleConnection => ConnectionFailure::Stopped,
            _ => ConnectionFailure::Retryable,
        };
    }
    let bind = match connection.settings.receiver_bind() {
        Ok(bind) => bind,
        Err(_) => return ConnectionFailure::Configuration,
    };
    let listener = match TcpListener::bind(bind).await {
        Ok(listener) => listener,
        Err(_) => {
            set_receiver_status(&connection, "receiver_unavailable");
            return ConnectionFailure::Retryable;
        }
    };
    let addr = match listener.local_addr() {
        Ok(addr) => addr,
        Err(_) => return ConnectionFailure::Configuration,
    };
    let path = match connection.settings.receiver_path() {
        Ok(path) => path,
        Err(_) => return ConnectionFailure::Configuration,
    };
    let address = connection.settings.receiver_address(addr, &path);
    let state = Arc::new(ReceiverState {
        connection: connection.clone(),
        ingress: ingress.clone(),
        lease: lease.clone(),
    });
    let router = Router::new().route(&path, post(receive)).with_state(state);
    let _guard = ReadyGuard {
        connection: connection.clone(),
        ingress: ingress.clone(),
    };
    set_receiver_ready(&connection, &address);
    if ingress.report_transport_ready(true).is_err() {
        return ConnectionFailure::Stopped;
    }
    let shutdown = CancellationToken::new();
    let server = axum::serve(listener, router)
        .with_graceful_shutdown(shutdown.clone().cancelled_owned())
        .into_future();
    tokio::pin!(server);
    tokio::select! {
        biased;
        _ = cancel.cancelled() => {
            shutdown.cancel();
            let _ = server.await;
            ConnectionFailure::Stopped
        }
        _ = ingress.intake_paused() => {
            shutdown.cancel();
            let _ = server.await;
            ConnectionFailure::Stopped
        }
        result = &mut server => {
            let _ = result;
            ConnectionFailure::Retryable
        }
    }
}

fn set_receiver_status(connection: &Connection, value: &str) {
    update_status(connection, |status| {
        status["receiver"] = json!(value);
        status["receiver_ready"] = json!(false);
        status["ready"] = json!(false);
    });
}

fn set_receiver_ready(connection: &Connection, address: &str) {
    update_status(connection, |status| {
        status["receiver"] = json!("ready");
        status["receiver_address"] = json!(address);
        status["receiver_ready"] = json!(true);
        status["ready"] = json!(true);
    });
}

async fn receive(
    State(state): State<Arc<ReceiverState>>,
    headers: HeaderMap,
    body: Body,
) -> StatusCode {
    if state.lease.check().is_err() || state.ingress.checked(true, |_| Ok(())).is_err() {
        return StatusCode::SERVICE_UNAVAILABLE;
    }
    let Some(signature) = single_header(&headers, "x-line-signature") else {
        return StatusCode::UNAUTHORIZED;
    };
    let bytes = match tokio::time::timeout(Duration::from_secs(10), to_bytes(body, MAX_BODY)).await
    {
        Ok(Ok(bytes)) => bytes,
        Ok(Err(_)) => return StatusCode::PAYLOAD_TOO_LARGE,
        Err(_) => return StatusCode::REQUEST_TIMEOUT,
    };
    if !verify_signature(state.connection.api.channel_secret(), &bytes, signature) {
        return StatusCode::UNAUTHORIZED;
    }
    if bytes.is_empty() {
        return StatusCode::OK;
    }
    let payload: Value = match serde_json::from_slice(&bytes) {
        Ok(value) => value,
        Err(_) => return StatusCode::BAD_REQUEST,
    };
    if let Some(destination) = payload.get("destination").and_then(Value::as_str)
        && destination != state.connection.settings.bot_id
    {
        return StatusCode::FORBIDDEN;
    }
    let Some(events) = payload.get("events").and_then(Value::as_array) else {
        return StatusCode::BAD_REQUEST;
    };
    if events.len() > MAX_EVENTS {
        return StatusCode::BAD_REQUEST;
    }
    for event in events {
        match process_event(&state.connection, &state.ingress, event).await {
            Ok(()) => {}
            Err(GatewayError::Invalid | GatewayError::Unsupported) => {
                return StatusCode::BAD_REQUEST;
            }
            Err(_) => return StatusCode::SERVICE_UNAVAILABLE,
        }
    }
    StatusCode::OK
}

fn single_header<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a [u8]> {
    let mut values = headers.get_all(name).iter();
    let value = values.next()?;
    values.next().is_none().then(|| value.as_bytes())
}

fn verify_signature(secret: &str, body: &[u8], signature: &[u8]) -> bool {
    if secret.is_empty() || signature.is_empty() {
        return false;
    }
    let key = hmac::Key::new(hmac::HMAC_SHA256, secret.as_bytes());
    let tag = hmac::sign(&key, body);
    let expected = STANDARD.encode(tag.as_ref());
    bool::from(signature.ct_eq(expected.as_bytes()))
}

struct Source {
    room: Room,
    actor: Option<String>,
}

struct Parsed {
    raw: String,
    webhook_event: String,
    fingerprint: String,
    canonical_event: String,
    message_id: Option<String>,
    provider_time: i64,
    reply_token: Option<String>,
    source_actor: Option<String>,
    source_room: Option<Room>,
    event: Option<InboundEvent>,
    refusal: Option<String>,
}

fn parse_event(raw: &Value) -> Result<Parsed, GatewayError> {
    let webhook_event = raw["webhookEventId"]
        .as_str()
        .filter(|id| valid_id(id))
        .ok_or(GatewayError::Invalid)?
        .to_owned();
    let fingerprint = fingerprint(raw)?;
    let raw_text = serde_json::to_string(raw).map_err(|_| GatewayError::Invalid)?;
    let provider_time = raw["timestamp"].as_i64().unwrap_or(0);
    let reply_token = raw["replyToken"]
        .as_str()
        .filter(|token| {
            !token.is_empty() && token.len() <= 4096 && !token.chars().any(char::is_control)
        })
        .map(str::to_owned);
    let source = parse_source(&raw["source"]);
    let event_type = raw["type"].as_str().unwrap_or_default();
    let mut parsed = Parsed {
        raw: raw_text,
        webhook_event: webhook_event.clone(),
        fingerprint,
        canonical_event: webhook_event,
        message_id: None,
        provider_time,
        reply_token,
        source_actor: source.as_ref().and_then(|source| source.actor.clone()),
        source_room: source.as_ref().map(|source| source.room.clone()),
        event: None,
        refusal: None,
    };
    match event_type {
        "message" => parse_message(raw, source, &mut parsed),
        "postback" => parsed.refusal = Some("unsupported_postback".into()),
        "follow" | "unfollow" | "join" | "leave" | "unsend" | "memberJoined" | "memberLeft" => {
            parsed.refusal = Some(format!("lifecycle:{event_type}"));
        }
        other => parsed.refusal = Some(format!("unsupported_event:{other}")),
    }
    Ok(parsed)
}

fn parse_source(value: &Value) -> Option<Source> {
    let kind = value["type"].as_str()?;
    let user = value["userId"]
        .as_str()
        .filter(|id| valid_id(id))
        .map(str::to_owned);
    match kind {
        "user" => {
            let user = user?;
            Some(Source {
                room: Room {
                    kind: RoomKind::Direct,
                    chat: user.clone(),
                    thread: None,
                },
                actor: Some(user),
            })
        }
        "group" => {
            let group = value["groupId"].as_str().filter(|id| valid_id(id))?;
            Some(Source {
                room: Room {
                    kind: RoomKind::Group,
                    chat: group.to_owned(),
                    thread: None,
                },
                actor: user,
            })
        }
        "room" => {
            let room = value["roomId"].as_str().filter(|id| valid_id(id))?;
            Some(Source {
                room: Room {
                    kind: RoomKind::Group,
                    chat: room.to_owned(),
                    thread: None,
                },
                actor: user,
            })
        }
        _ => None,
    }
}

fn parse_message(raw: &Value, source: Option<Source>, parsed: &mut Parsed) {
    let Some(message) = raw.get("message") else {
        parsed.refusal = Some("invalid_message".into());
        return;
    };
    let Some(message_id) = message["id"].as_str().filter(|id| valid_id(id)) else {
        parsed.refusal = Some("invalid_message_id".into());
        return;
    };
    parsed.message_id = Some(message_id.to_owned());
    let kind = message["type"].as_str().unwrap_or_default();
    if kind != "text" {
        parsed.refusal = Some(format!("unsupported_message_type:{kind}"));
        return;
    }
    let Some(text) = message["text"]
        .as_str()
        .filter(|text| !text.trim().is_empty() && text.len() <= super::MAX_TEXT)
    else {
        parsed.refusal = Some("invalid_text".into());
        return;
    };
    let Some(source) = source else {
        parsed.refusal = Some("invalid_source".into());
        return;
    };
    let Some(actor) = source.actor else {
        parsed.refusal = Some("unknown_actor".into());
        return;
    };
    parsed.source_actor = Some(actor.clone());
    parsed.source_room = Some(source.room.clone());
    parsed.event = Some(InboundEvent {
        id: parsed.canonical_event.clone(),
        room: source.room,
        sender: Sender {
            id: actor,
            roles: Default::default(),
        },
        reply_anchor: Some(parsed.canonical_event.clone()),
        mentioned: true,
        body: InboundBody::Message(Message::text(text.to_owned())),
    });
}

fn fingerprint(raw: &Value) -> Result<String, GatewayError> {
    let canonical = json!({
        "type": raw.get("type"),
        "webhookEventId": raw.get("webhookEventId"),
        "source": raw.get("source"),
        "message": raw.get("message"),
        "postback": raw.get("postback"),
        "unsend": raw.get("unsend"),
        "follow": raw.get("follow"),
        "join": raw.get("join"),
        "leave": raw.get("leave"),
        "memberJoined": raw.get("memberJoined"),
        "memberLeft": raw.get("memberLeft"),
    });
    let bytes = serde_json::to_vec(&canonical).map_err(|_| GatewayError::Invalid)?;
    let digest = digest::digest(&digest::SHA256, &bytes);
    Ok(hex(digest.as_ref()))
}

#[derive(Clone)]
struct EventRow {
    webhook_event: String,
    fingerprint: String,
    event: String,
    message_id: Option<String>,
    state: String,
    input: Option<String>,
}

#[derive(Clone)]
struct MessageRow {
    event: String,
    fingerprint: String,
}

fn event_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<EventRow> {
    Ok(EventRow {
        webhook_event: row.get(0)?,
        fingerprint: row.get(1)?,
        event: row.get(2)?,
        message_id: row.get(3)?,
        state: row.get(4)?,
        input: row.get(5)?,
    })
}

fn read_event(ingress: &Ingress, webhook_event: &str) -> Result<Option<EventRow>, GatewayError> {
    ingress.checked(true, |_| {
        db(ingress.storage().read(|db| {
            Ok(db
                .query_row(
                    "SELECT webhook_event,fingerprint,event,message_id,state,input
                     FROM messaging_line_events WHERE connection=?1 AND webhook_event=?2",
                    params![ingress.connection_name(), webhook_event],
                    event_from_row,
                )
                .optional()?)
        }))
    })
}

fn read_message(ingress: &Ingress, message_id: &str) -> Result<Option<MessageRow>, GatewayError> {
    ingress.checked(true, |_| {
        db(ingress.storage().read(|db| {
            Ok(db
                .query_row(
                    "SELECT event,fingerprint FROM messaging_line_messages
                     WHERE connection=?1 AND message_id=?2",
                    params![ingress.connection_name(), message_id],
                    |row| {
                        Ok(MessageRow {
                            event: row.get(0)?,
                            fingerprint: row.get(1)?,
                        })
                    },
                )
                .optional()?)
        }))
    })
}

async fn process_event(
    connection: &Connection,
    ingress: &Ingress,
    raw: &Value,
) -> Result<(), GatewayError> {
    let mut parsed = parse_event(raw)?;
    if let Some(existing) = read_event(ingress, &parsed.webhook_event)? {
        if existing.fingerprint != parsed.fingerprint {
            record_conflict(ingress, &parsed)?;
            return Ok(());
        }
        if existing.state == "staged" {
            return submit_staged(ingress, &existing).await;
        }
        if existing.state == "submitted" {
            maybe_renew_reply_token(connection, ingress, &parsed, &existing.event)?;
        }
        return Ok(());
    }
    if let Some(message_id) = &parsed.message_id
        && let Some(existing) = read_message(ingress, message_id)?
    {
        if existing.fingerprint != parsed.fingerprint {
            record_conflict(ingress, &parsed)?;
            return Ok(());
        }
        parsed.canonical_event = existing.event.clone();
        if let Some(event) = &mut parsed.event {
            event.id = existing.event.clone();
            event.reply_anchor = Some(existing.event.clone());
        }
    }
    if let Some(refusal) = &parsed.refusal {
        record_refusal(ingress, &parsed, refusal)?;
        return Ok(());
    }
    let staged = ingress.checked(true, |_| {
        db(ingress.storage().write(|tx| {
            stage(
                tx,
                ingress.connection_name(),
                &parsed,
                &connection.settings.bot_id,
                connection.settings.reply_token_ttl_ms(),
                now(),
            )
        }))
    })?;
    if !staged {
        record_conflict(ingress, &parsed)?;
        return Ok(());
    }
    let row =
        read_event(ingress, &parsed.webhook_event)?.ok_or(GatewayError::TemporarilyUnavailable)?;
    submit_staged(ingress, &row).await
}

fn stage(
    tx: &Transaction<'_>,
    connection: &str,
    parsed: &Parsed,
    bot_id: &str,
    ttl_ms: i64,
    received_at: i64,
) -> anyhow::Result<bool> {
    if let Some(message_id) = &parsed.message_id {
        let existing: Option<(String, String)> = tx
            .query_row(
                "SELECT event,fingerprint FROM messaging_line_messages
                 WHERE connection=?1 AND message_id=?2",
                params![connection, message_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        if let Some((event, fingerprint)) = existing {
            if event != parsed.canonical_event || fingerprint != parsed.fingerprint {
                return Ok(false);
            }
        } else {
            tx.execute(
                "INSERT INTO messaging_line_messages (connection,message_id,event,fingerprint)
                 VALUES (?1,?2,?3,?4)",
                params![
                    connection,
                    message_id,
                    parsed.canonical_event,
                    parsed.fingerprint
                ],
            )?;
        }
    }
    let Some(event) = &parsed.event else {
        return Ok(false);
    };
    let input = serde_json::to_string(event)?;
    let inserted = tx.execute(
        "INSERT OR IGNORE INTO messaging_line_events
         (connection,webhook_event,fingerprint,event,message_id,state,input,created_at)
         VALUES (?1,?2,?3,?4,?5,'staged',?6,?7)",
        params![
            connection,
            parsed.webhook_event,
            parsed.fingerprint,
            parsed.canonical_event,
            parsed.message_id,
            input,
            received_at
        ],
    )?;
    if inserted == 0 {
        let existing: (String, String) = tx.query_row(
            "SELECT fingerprint,state FROM messaging_line_events
             WHERE connection=?1 AND webhook_event=?2",
            params![connection, parsed.webhook_event],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        if existing.0 != parsed.fingerprint {
            return Ok(false);
        }
        if existing.1 != "staged" {
            return Ok(true);
        }
    }
    if let (Some(token), Some(actor), Some(room)) = (
        &parsed.reply_token,
        &parsed.source_actor,
        &parsed.source_room,
    ) {
        upsert_reply_token(
            tx,
            connection,
            parsed,
            bot_id,
            actor,
            room,
            token,
            ttl_ms,
            received_at,
        )?;
    }
    Ok(true)
}

#[allow(clippy::too_many_arguments)]
fn upsert_reply_token(
    tx: &Transaction<'_>,
    connection: &str,
    parsed: &Parsed,
    bot_id: &str,
    actor: &str,
    room: &Room,
    token: &str,
    ttl_ms: i64,
    received_at: i64,
) -> anyhow::Result<()> {
    let event_time = if parsed.provider_time > 0 {
        parsed.provider_time
    } else {
        received_at
    };
    let expires_at = reply_expiry(ttl_ms, received_at, event_time);
    let room = serde_json::to_string(room)?;
    let existing: Option<String> = tx
        .query_row(
            "SELECT state FROM messaging_line_reply_tokens WHERE connection=?1 AND event=?2",
            params![connection, parsed.canonical_event],
            |row| row.get(0),
        )
        .optional()?;
    match existing.as_deref() {
        None => {
            tx.execute(
                "INSERT INTO messaging_line_reply_tokens
                 (connection,event,webhook_event,channel,actor,room,token,received_at,event_time,expires_at,state)
                 VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,'unused')",
                params![
                    connection,
                    parsed.canonical_event,
                    parsed.webhook_event,
                    bot_id,
                    actor,
                    room,
                    token,
                    received_at,
                    event_time,
                    expires_at
                ],
            )?;
        }
        Some("unused" | "expired") => {
            if expires_at > received_at {
                tx.execute(
                    "UPDATE messaging_line_reply_tokens SET webhook_event=?3,channel=?4,actor=?5,
                     room=?6,token=?7,received_at=?8,event_time=?9,expires_at=?10,state='unused'
                     WHERE connection=?1 AND event=?2",
                    params![
                        connection,
                        parsed.canonical_event,
                        parsed.webhook_event,
                        bot_id,
                        actor,
                        room,
                        token,
                        received_at,
                        event_time,
                        expires_at
                    ],
                )?;
            } else if existing.as_deref() == Some("unused") {
                tx.execute(
                    "UPDATE messaging_line_reply_tokens SET state='expired'
                     WHERE connection=?1 AND event=?2",
                    params![connection, parsed.canonical_event],
                )?;
            }
        }
        Some(_) => {}
    }
    Ok(())
}

fn reply_expiry(ttl_ms: i64, received_at: i64, event_time: i64) -> i64 {
    let local = received_at.saturating_add(ttl_ms);
    if event_time > 0 {
        local.min(event_time.saturating_add(PROVIDER_TOKEN_LIMIT_MS))
    } else {
        local
    }
}

fn maybe_renew_reply_token(
    connection: &Connection,
    ingress: &Ingress,
    parsed: &Parsed,
    event_id: &str,
) -> Result<(), GatewayError> {
    let (Some(token), Some(actor), Some(room)) = (
        &parsed.reply_token,
        &parsed.source_actor,
        &parsed.source_room,
    ) else {
        return Ok(());
    };
    let received_at = now();
    let event_time = if parsed.provider_time > 0 {
        parsed.provider_time
    } else {
        received_at
    };
    let expires_at = reply_expiry(
        connection.settings.reply_token_ttl_ms(),
        received_at,
        event_time,
    );
    let room = serde_json::to_string(room).map_err(|_| GatewayError::Invalid)?;
    let bot_id = connection.settings.bot_id.clone();
    ingress.checked(true, |_| {
        db(ingress.storage().write(|tx| {
            let existing: Option<String> = tx
                .query_row(
                    "SELECT state FROM messaging_line_reply_tokens WHERE connection=?1 AND event=?2",
                    params![ingress.connection_name(), event_id],
                    |row| row.get(0),
                )
                .optional()?;
            if matches!(existing.as_deref(), Some("unused" | "expired")) && expires_at > received_at {
                tx.execute(
                    "UPDATE messaging_line_reply_tokens SET webhook_event=?3,channel=?4,actor=?5,
                     room=?6,token=?7,received_at=?8,event_time=?9,expires_at=?10,state='unused'
                     WHERE connection=?1 AND event=?2",
                    params![
                        ingress.connection_name(),
                        event_id,
                        parsed.webhook_event,
                        bot_id,
                        actor,
                        room,
                        token,
                        received_at,
                        event_time,
                        expires_at
                    ],
                )?;
            }
            Ok(())
        }))
    })
}

fn record_refusal(
    ingress: &Ingress,
    parsed: &Parsed,
    disposition: &str,
) -> Result<(), GatewayError> {
    ingress.checked(true, |_| {
        db(ingress.storage().write(|tx| {
            if let Some(message_id) = &parsed.message_id {
                let existing: Option<(String, String)> = tx
                    .query_row(
                        "SELECT event,fingerprint FROM messaging_line_messages
                         WHERE connection=?1 AND message_id=?2",
                        params![ingress.connection_name(), message_id],
                        |row| Ok((row.get(0)?, row.get(1)?)),
                    )
                    .optional()?;
                if existing.is_none() {
                    tx.execute(
                        "INSERT OR IGNORE INTO messaging_line_messages
                         (connection,message_id,event,fingerprint) VALUES (?1,?2,?3,?4)",
                        params![
                            ingress.connection_name(),
                            message_id,
                            parsed.canonical_event,
                            parsed.fingerprint
                        ],
                    )?;
                }
            }
            tx.execute(
                "INSERT INTO messaging_line_events
                 (connection,webhook_event,fingerprint,event,message_id,state,disposition,input,created_at)
                 VALUES (?1,?2,?3,?4,?5,'refused',?6,?7,?8)
                 ON CONFLICT(connection,webhook_event) DO UPDATE SET
                 state='refused',disposition=excluded.disposition,input=excluded.input
                 WHERE messaging_line_events.fingerprint = excluded.fingerprint",
                params![
                    ingress.connection_name(),
                    parsed.webhook_event,
                    parsed.fingerprint,
                    parsed.canonical_event,
                    parsed.message_id,
                    disposition,
                    parsed.raw,
                    now()
                ],
            )?;
            Ok(())
        }))
    })
}

fn record_conflict(ingress: &Ingress, parsed: &Parsed) -> Result<(), GatewayError> {
    ingress.checked(true, |_| {
        db(ingress.storage().write(|tx| {
            tx.execute(
                "INSERT OR IGNORE INTO messaging_line_conflicts
                 (connection,webhook_event,fingerprint,created_at) VALUES (?1,?2,?3,?4)",
                params![
                    ingress.connection_name(),
                    parsed.webhook_event,
                    parsed.fingerprint,
                    now()
                ],
            )?;
            Ok(())
        }))
    })
}

async fn submit_staged(ingress: &Ingress, row: &EventRow) -> Result<(), GatewayError> {
    let Some(input) = &row.input else {
        return mark_refused(ingress, row, "invalid_staged_input");
    };
    let event: InboundEvent = match serde_json::from_str(input) {
        Ok(event) => event,
        Err(_) => return mark_refused(ingress, row, "invalid_staged_input"),
    };
    let result = if let Some(message_id) = &row.message_id {
        let aliases = vec![
            InputAlias {
                namespace: "line_message".into(),
                id: message_id.clone(),
            },
            InputAlias {
                namespace: "line_webhook_event".into(),
                id: row.webhook_event.clone(),
            },
        ];
        ingress.submit_aliased(event, aliases, None).await
    } else {
        ingress.submit(vec![event], None).await
    };
    match result {
        Ok(result) => {
            let Some(receipt) = result.receipts.into_iter().next() else {
                return mark_refused(ingress, row, "missing_receipt");
            };
            let accepted = matches!(
                receipt.disposition,
                Disposition::Accepted
                    | Disposition::Deferred
                    | Disposition::Coalesced
                    | Disposition::Historical
                    | Disposition::Muted
            );
            let state = if accepted { "submitted" } else { "refused" };
            let disposition = serde_json::to_value(receipt.disposition)
                .ok()
                .and_then(|value| value.as_str().map(str::to_owned))
                .unwrap_or_else(|| "unknown".into());
            finish_staged(ingress, row, &receipt.id, state, &disposition)?;
            Ok(())
        }
        Err(GatewayError::Invalid | GatewayError::Unsupported | GatewayError::Conflict) => {
            mark_refused(ingress, row, "invalid")
        }
        Err(error) => Err(error),
    }
}

fn mark_refused(ingress: &Ingress, row: &EventRow, disposition: &str) -> Result<(), GatewayError> {
    ingress.checked(true, |_| {
        db(ingress.storage().write(|tx| {
            tx.execute(
                "UPDATE messaging_line_events SET state='refused',disposition=?3
                 WHERE connection=?1 AND webhook_event=?2",
                params![ingress.connection_name(), row.webhook_event, disposition],
            )?;
            Ok(())
        }))
    })
}

fn finish_staged(
    ingress: &Ingress,
    row: &EventRow,
    event_id: &str,
    state: &str,
    disposition: &str,
) -> Result<(), GatewayError> {
    ingress.checked(true, |_| {
        db(ingress.storage().write(|tx| {
            tx.execute(
                "UPDATE messaging_line_events SET state=?3,disposition=?4,event=?5
                 WHERE connection=?1 AND webhook_event=?2",
                params![
                    ingress.connection_name(),
                    row.webhook_event,
                    state,
                    disposition,
                    event_id
                ],
            )?;
            if row.event != event_id {
                let existing: Option<String> = tx
                    .query_row(
                        "SELECT state FROM messaging_line_reply_tokens WHERE connection=?1 AND event=?2",
                        params![ingress.connection_name(), event_id],
                        |row| row.get(0),
                    )
                    .optional()?;
                if existing.is_none() {
                    tx.execute(
                        "UPDATE messaging_line_reply_tokens SET event=?3
                         WHERE connection=?1 AND event=?2",
                        params![ingress.connection_name(), row.event, event_id],
                    )?;
                }
                if let Some(message_id) = &row.message_id {
                    tx.execute(
                        "UPDATE messaging_line_messages SET event=?3
                         WHERE connection=?1 AND message_id=?2",
                        params![ingress.connection_name(), message_id, event_id],
                    )?;
                }
            }
            Ok(())
        }))
    })
}

async fn resume(ingress: &Ingress) -> Result<(), GatewayError> {
    let rows = ingress.checked(true, |_| {
        db(ingress.storage().read(|db| {
            let mut query = db.prepare(
                "SELECT webhook_event,fingerprint,event,message_id,state,input
                 FROM messaging_line_events WHERE connection=?1 AND state='staged'
                 ORDER BY created_at,rowid LIMIT 1000",
            )?;
            let rows = query.query_map([ingress.connection_name()], event_from_row)?;
            Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
        }))
    })?;
    for row in rows {
        submit_staged(ingress, &row).await?;
    }
    Ok(())
}
