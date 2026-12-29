use super::{
    Connection,
    api::{ApiError, retry_key},
};
use mercury_gateway_core::messaging::{
    DeliveryBlock, DeliveryBody, DeliveryIntent, DeliveryPart, DeliveryResult, Effect,
    GatewayError, Ingress, Message, PreparationFailure, RetryScope, SendAttempt,
    runtime::{db, now},
};
use regex::Regex;
use rusqlite::{OptionalExtension, params};
use serde_json::{Value, json};
use std::{sync::OnceLock, time::Duration};
use tokio_util::sync::CancellationToken;
use unicode_segmentation::UnicodeSegmentation;

pub(super) const TABLES: &str = "
CREATE TABLE IF NOT EXISTS messaging_line_push_retries (
    connection TEXT NOT NULL,
    delivery TEXT NOT NULL,
    part INTEGER NOT NULL,
    retry_key TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    PRIMARY KEY(connection, delivery, part)
);
";

const MAX_CHUNK_CHARS: usize = 4_500;
const MAX_BUBBLES: usize = 5;
const PUSH_RETRY_WINDOW_MS: i64 = 24 * 60 * 60 * 1_000;

pub(super) fn prepare(intent: &DeliveryIntent) -> Result<Vec<DeliveryPart>, PreparationFailure> {
    if intent.room.chat.trim().is_empty() {
        return Err(PreparationFailure::Rejected);
    }
    match &intent.body {
        DeliveryBody::Reply(message) => {
            if !message.attachments.is_empty() {
                return Err(PreparationFailure::Unsupported);
            }
            let rendered = render_text(&message.text);
            if rendered.is_empty() {
                return Err(PreparationFailure::Rejected);
            }
            Ok(vec![DeliveryPart {
                room: intent.room.clone(),
                body: DeliveryBody::Reply(Message::text(rendered)),
                effect: Effect::default(),
                edit_target: None,
            }])
        }
        _ => Err(PreparationFailure::Unsupported),
    }
}

pub(super) async fn send(
    connection: &Connection,
    attempt: SendAttempt,
    ingress: &Ingress,
    cancel: &CancellationToken,
) -> DeliveryResult {
    let body = match &attempt.payload.body {
        DeliveryBody::Reply(message) => {
            if !message.attachments.is_empty() {
                return DeliveryResult::Rejected;
            }
            message.text.clone()
        }
        DeliveryBody::Retire { .. } => {
            return DeliveryResult::Confirmed {
                receipt: "retired".into(),
                editable_message: None,
            };
        }
        _ => return DeliveryResult::Rejected,
    };
    let chunks = split_for_line(&render_text(&body));
    if chunks.is_empty() {
        return DeliveryResult::Rejected;
    }
    let messages: Vec<Value> = chunks
        .into_iter()
        .map(|text| json!({"type": "text", "text": text}))
        .collect();
    let Some(anchor) = attempt
        .reply_anchor
        .as_deref()
        .filter(|anchor| !anchor.is_empty())
    else {
        return if connection.settings.push_fallback {
            push(connection, &attempt, &messages, ingress, cancel).await
        } else {
            DeliveryResult::Rejected
        };
    };
    match reserve_reply_token(ingress, anchor, &attempt, &connection.settings.bot_id) {
        Ok(Reservation::Reserved(token)) => {
            send_reply(
                connection, &attempt, anchor, &token, &messages, ingress, cancel,
            )
            .await
        }
        Ok(Reservation::Expired | Reservation::Rejected) => {
            if connection.settings.push_fallback {
                push(connection, &attempt, &messages, ingress, cancel).await
            } else {
                DeliveryResult::Blocked(DeliveryBlock::ReplyWindowClosed)
            }
        }
        Ok(Reservation::Consumed | Reservation::Busy) => {
            DeliveryResult::Blocked(DeliveryBlock::ReplyWindowClosed)
        }
        Ok(Reservation::Uncertain) => DeliveryResult::Uncertain,
        Ok(Reservation::Missing) => {
            if connection.settings.push_fallback {
                push(connection, &attempt, &messages, ingress, cancel).await
            } else {
                DeliveryResult::Blocked(DeliveryBlock::ReplyWindowClosed)
            }
        }
        Ok(Reservation::Mismatch) => DeliveryResult::Rejected,
        Err(_) => DeliveryResult::Uncertain,
    }
}

enum Reservation {
    Reserved(String),
    Missing,
    Mismatch,
    Expired,
    Consumed,
    Busy,
    Uncertain,
    Rejected,
}

fn reserve_reply_token(
    ingress: &Ingress,
    event_id: &str,
    attempt: &SendAttempt,
    bot_id: &str,
) -> Result<Reservation, GatewayError> {
    let room = serde_json::to_string(&attempt.payload.room).map_err(|_| GatewayError::Invalid)?;
    let timestamp = now();
    ingress.checked(true, |_| {
        db(ingress.storage().write(|tx| {
            let row: Option<(
                String,
                String,
                String,
                i64,
                String,
                Option<String>,
                Option<i64>,
                Option<i64>,
            )> = tx
                .query_row(
                    "SELECT channel,room,token,expires_at,state,reserved_delivery,reserved_part,reserved_attempt
                     FROM messaging_line_reply_tokens WHERE connection=?1 AND event=?2",
                    params![ingress.connection_name(), event_id],
                    |row| {
                        Ok((
                            row.get(0)?,
                            row.get(1)?,
                            row.get(2)?,
                            row.get(3)?,
                            row.get(4)?,
                            row.get(5)?,
                            row.get(6)?,
                            row.get(7)?,
                        ))
                    },
                )
                .optional()?;
            let Some((
                channel,
                stored_room,
                token,
                expires_at,
                state,
                reserved_delivery,
                reserved_part,
                reserved_attempt,
            )) = row
            else {
                return Ok(Reservation::Missing);
            };
            if channel != bot_id || stored_room != room {
                return Ok(Reservation::Mismatch);
            }
            match state.as_str() {
                "unused" | "expired" => {
                    if timestamp >= expires_at {
                        tx.execute(
                            "UPDATE messaging_line_reply_tokens SET state='expired'
                             WHERE connection=?1 AND event=?2",
                            params![ingress.connection_name(), event_id],
                        )?;
                        return Ok(Reservation::Expired);
                    }
                    tx.execute(
                        "UPDATE messaging_line_reply_tokens SET state='reserved',
                         reserved_delivery=?3,reserved_part=?4,reserved_attempt=?5,reserved_at=?6
                         WHERE connection=?1 AND event=?2",
                        params![
                            ingress.connection_name(),
                            event_id,
                            attempt.delivery_id,
                            i64::from(attempt.part),
                            i64::from(attempt.attempt),
                            timestamp
                        ],
                    )?;
                    Ok(Reservation::Reserved(token))
                }
                "reserved" => {
                    if reserved_delivery.as_deref() == Some(attempt.delivery_id.as_str())
                        && reserved_part == Some(i64::from(attempt.part))
                        && reserved_attempt == Some(i64::from(attempt.attempt))
                    {
                        Ok(Reservation::Uncertain)
                    } else {
                        Ok(Reservation::Busy)
                    }
                }
                "consumed" => Ok(Reservation::Consumed),
                "uncertain" => Ok(Reservation::Uncertain),
                "rejected" => Ok(Reservation::Rejected),
                _ => Ok(Reservation::Rejected),
            }
        }))
    })
}

fn release_reservation(
    ingress: &Ingress,
    event_id: &str,
    attempt: &SendAttempt,
) -> Result<(), GatewayError> {
    let timestamp = now();
    ingress.checked(true, |_| {
        db(ingress.storage().write(|tx| {
            tx.execute(
                "UPDATE messaging_line_reply_tokens SET
                 state=CASE WHEN expires_at > ?6 THEN 'unused' ELSE 'expired' END,
                 reserved_delivery=NULL,reserved_part=NULL,reserved_attempt=NULL,reserved_at=NULL
                 WHERE connection=?1 AND event=?2 AND state='reserved'
                 AND reserved_delivery=?3 AND reserved_part=?4 AND reserved_attempt=?5",
                params![
                    ingress.connection_name(),
                    event_id,
                    attempt.delivery_id,
                    i64::from(attempt.part),
                    i64::from(attempt.attempt),
                    timestamp
                ],
            )?;
            Ok(())
        }))
    })
}

fn mark_token(
    ingress: &Ingress,
    event_id: &str,
    attempt: &SendAttempt,
    state: &str,
) -> Result<(), GatewayError> {
    ingress.checked(true, |_| {
        db(ingress.storage().write(|tx| {
            tx.execute(
                "UPDATE messaging_line_reply_tokens SET state=?6
                 WHERE connection=?1 AND event=?2 AND state='reserved'
                 AND reserved_delivery=?3 AND reserved_part=?4 AND reserved_attempt=?5",
                params![
                    ingress.connection_name(),
                    event_id,
                    attempt.delivery_id,
                    i64::from(attempt.part),
                    i64::from(attempt.attempt),
                    state
                ],
            )?;
            Ok(())
        }))
    })
}

async fn send_reply(
    connection: &Connection,
    attempt: &SendAttempt,
    anchor: &str,
    token: &str,
    messages: &[Value],
    ingress: &Ingress,
    cancel: &CancellationToken,
) -> DeliveryResult {
    match connection.api.reply(token, messages, cancel).await {
        Ok(receipt) => {
            let _ = mark_token(ingress, anchor, attempt, "consumed");
            DeliveryResult::Confirmed {
                receipt,
                editable_message: None,
            }
        }
        Err(ApiError::ReplyTokenInvalid) => {
            let _ = mark_token(ingress, anchor, attempt, "rejected");
            if connection.settings.push_fallback {
                push(connection, attempt, messages, ingress, cancel).await
            } else {
                DeliveryResult::Blocked(DeliveryBlock::ReplyWindowClosed)
            }
        }
        Err(ApiError::Rejected) => {
            let _ = mark_token(ingress, anchor, attempt, "rejected");
            DeliveryResult::Rejected
        }
        Err(ApiError::Credentials | ApiError::Configuration) => {
            let _ = release_reservation(ingress, anchor, attempt);
            DeliveryResult::Rejected
        }
        Err(ApiError::RateLimited { retry_after }) => {
            let _ = release_reservation(ingress, anchor, attempt);
            DeliveryResult::Retryable {
                after: retry_after,
                scope: RetryScope::Part,
            }
        }
        Err(
            ApiError::Retryable
            | ApiError::Network
            | ApiError::Uncertain
            | ApiError::Cancelled
            | ApiError::DuplicateRetryKey { .. },
        ) => {
            let _ = mark_token(ingress, anchor, attempt, "uncertain");
            DeliveryResult::Uncertain
        }
    }
}

async fn push(
    connection: &Connection,
    attempt: &SendAttempt,
    messages: &[Value],
    ingress: &Ingress,
    cancel: &CancellationToken,
) -> DeliveryResult {
    if !connection.settings.push_fallback {
        return DeliveryResult::Rejected;
    }
    let retry_key = match push_retry_key(ingress, attempt) {
        Ok(Some(key)) => key,
        Ok(None) | Err(_) => return DeliveryResult::Uncertain,
    };
    match connection.api.push_allowed(cancel).await {
        Ok(true) => {}
        Ok(false) => return DeliveryResult::Rejected,
        Err(ApiError::Credentials | ApiError::Configuration | ApiError::Rejected) => {
            return DeliveryResult::Rejected;
        }
        Err(ApiError::RateLimited { retry_after }) => {
            return DeliveryResult::Retryable {
                after: retry_after,
                scope: RetryScope::Account,
            };
        }
        Err(ApiError::Retryable | ApiError::Network | ApiError::Uncertain) => {
            return DeliveryResult::Retryable {
                after: Duration::from_secs(1),
                scope: RetryScope::Account,
            };
        }
        Err(ApiError::Cancelled) => return DeliveryResult::Uncertain,
        Err(ApiError::ReplyTokenInvalid | ApiError::DuplicateRetryKey { .. }) => {
            return DeliveryResult::Rejected;
        }
    }
    match connection
        .api
        .push(&attempt.payload.room.chat, messages, &retry_key, cancel)
        .await
    {
        Ok(receipt) | Err(ApiError::DuplicateRetryKey { receipt }) => DeliveryResult::Confirmed {
            receipt,
            editable_message: None,
        },
        Err(ApiError::RateLimited { retry_after }) => DeliveryResult::Retryable {
            after: retry_after,
            scope: RetryScope::Account,
        },
        Err(ApiError::Retryable | ApiError::Network | ApiError::Uncertain) => {
            DeliveryResult::Retryable {
                after: Duration::from_secs(1),
                scope: RetryScope::Part,
            }
        }
        Err(ApiError::Cancelled) => DeliveryResult::Uncertain,
        Err(
            ApiError::Credentials
            | ApiError::Configuration
            | ApiError::Rejected
            | ApiError::ReplyTokenInvalid,
        ) => DeliveryResult::Rejected,
    }
}

fn push_retry_key(
    ingress: &Ingress,
    attempt: &SendAttempt,
) -> Result<Option<String>, GatewayError> {
    let key = retry_key(&attempt.delivery_id, attempt.part);
    let timestamp = now();
    ingress.checked(true, |_| {
        db(ingress.storage().write(|tx| {
            let existing: Option<(String, i64)> = tx
                .query_row(
                    "SELECT retry_key,created_at FROM messaging_line_push_retries
                     WHERE connection=?1 AND delivery=?2 AND part=?3",
                    params![
                        ingress.connection_name(),
                        attempt.delivery_id,
                        i64::from(attempt.part)
                    ],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()?;
            if let Some((existing_key, created_at)) = existing {
                if timestamp.saturating_sub(created_at) <= PUSH_RETRY_WINDOW_MS {
                    return Ok(Some(existing_key));
                }
                return Ok(None);
            }
            tx.execute(
                "INSERT INTO messaging_line_push_retries
                 (connection,delivery,part,retry_key,created_at) VALUES (?1,?2,?3,?4,?5)",
                params![
                    ingress.connection_name(),
                    attempt.delivery_id,
                    i64::from(attempt.part),
                    key,
                    timestamp
                ],
            )?;
            Ok(Some(key))
        }))
    })
}

fn render_text(text: &str) -> String {
    strip_markdown(text).trim().to_owned()
}

fn strip_markdown(text: &str) -> String {
    static RULES: OnceLock<Vec<(Regex, &'static str)>> = OnceLock::new();
    let rules = RULES.get_or_init(|| {
        vec![
            (
                Regex::new(r"(?s)```[a-zA-Z0-9_+-]*\n?(.*?)```").expect("code fence pattern"),
                "$1",
            ),
            (Regex::new(r"`([^`]+)`").expect("inline code pattern"), "$1"),
            (
                Regex::new(r"\[([^\]]+)\]\((https?://[^\s)]+)\)").expect("link pattern"),
                "$1 ($2)",
            ),
            (Regex::new(r"\*\*(.+?)\*\*").expect("bold pattern"), "$1"),
            (
                Regex::new(r"\*([^*\s\n][^*\n]*?)\*").expect("italic pattern"),
                "$1",
            ),
            (Regex::new(r"(?m)^#{1,6}\s+").expect("heading pattern"), ""),
            (
                Regex::new(r"(?m)^[\s]*[-*+]\s+").expect("list pattern"),
                "• ",
            ),
        ]
    });
    let mut output = text.to_owned();
    for (pattern, replacement) in rules {
        output = pattern.replace_all(&output, *replacement).into_owned();
    }
    output
}

pub(super) fn split_for_line(text: &str) -> Vec<String> {
    if text.is_empty() {
        return Vec::new();
    }
    let graphemes: Vec<&str> = text.graphemes(true).collect();
    if graphemes.len() <= MAX_CHUNK_CHARS {
        return vec![text.to_owned()];
    }
    let mut chunks = Vec::new();
    let mut start = 0;
    while start < graphemes.len() && chunks.len() < MAX_BUBBLES {
        let remaining = graphemes.len() - start;
        if remaining <= MAX_CHUNK_CHARS {
            let chunk = graphemes[start..].concat().trim().to_owned();
            if !chunk.is_empty() {
                chunks.push(chunk);
            }
            start = graphemes.len();
            break;
        }
        let window: String = graphemes[start..start + MAX_CHUNK_CHARS].concat();
        let mut cut = find_cut(&window).unwrap_or(window.len());
        if cut == 0 {
            cut = window.len();
        }
        let chunk = window[..cut].trim_end().to_owned();
        if !chunk.is_empty() {
            chunks.push(chunk);
        }
        let consumed = window[..cut].graphemes(true).count();
        start += consumed;
        while start < graphemes.len() && graphemes[start].trim().is_empty() {
            start += 1;
        }
    }
    if start < graphemes.len() && !chunks.is_empty() {
        let last = chunks.last_mut().expect("nonempty chunks");
        let mut trimmed = last.clone();
        while trimmed.graphemes(true).count() >= MAX_CHUNK_CHARS {
            let count = trimmed.graphemes(true).count();
            let cut = trimmed
                .grapheme_indices(true)
                .nth(count - 1)
                .map(|(index, _)| index)
                .unwrap_or(0);
            trimmed.truncate(cut);
        }
        trimmed.push('…');
        *last = trimmed;
    }
    chunks
}

fn find_cut(window: &str) -> Option<usize> {
    let half = window.len() / 2;
    for separator in ["\n\n", "\n", " "] {
        if let Some(index) = window.rfind(separator)
            && index >= half
        {
            return Some(index);
        }
    }
    None
}
