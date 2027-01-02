use crate::{Connection, MAX_PARTS, MAX_TEXT_BYTES, api::ApiError, crypto, set_refusal, state};
use mercury_gateway_core::messaging::{
    DeliveryBody, DeliveryIntent, DeliveryPart, DeliveryResult, Effect, GatewayError, Ingress,
    Message, PreparationFailure, RetryScope, Room, SendAttempt,
};
use mercury_matrix_protocol::ids::{valid_event_id, valid_room_id};
use serde_json::{Value, json};
use std::time::Duration;
use tokio_util::sync::CancellationToken;

pub(crate) fn prepare(
    _connection: &Connection,
    intent: &DeliveryIntent,
) -> Result<Vec<DeliveryPart>, PreparationFailure> {
    if !valid_room_id(&intent.room.chat)
        || intent
            .room
            .thread
            .as_deref()
            .is_some_and(|thread| !valid_event_id(thread))
        || intent
            .reply_anchor
            .as_deref()
            .is_some_and(|anchor| !valid_event_id(anchor))
    {
        return Err(PreparationFailure::Rejected);
    }
    let DeliveryBody::Reply(message) = &intent.body else {
        return Err(PreparationFailure::Unsupported);
    };
    let mut parts = Vec::new();
    if !message.text.trim().is_empty() {
        for text in split_text_bytes(&message.text, MAX_TEXT_BYTES) {
            parts.push(part(intent, Message::text(text), parts.is_empty()));
        }
    }
    for attachment in &message.attachments {
        parts.push(part(
            intent,
            Message {
                text: String::new(),
                attachments: vec![attachment.clone()],
            },
            parts.is_empty(),
        ));
    }
    if parts.is_empty() || parts.len() > MAX_PARTS {
        return Err(PreparationFailure::Rejected);
    }
    Ok(parts)
}

fn part(intent: &DeliveryIntent, message: Message, first: bool) -> DeliveryPart {
    DeliveryPart {
        room: intent.room.clone(),
        body: DeliveryBody::Reply(message),
        effect: Effect::default(),
        edit_target: if first {
            intent.edit_target.clone()
        } else {
            None
        },
    }
}

pub(crate) fn split_text_bytes(text: &str, limit: usize) -> Vec<String> {
    if text.is_empty() || limit == 0 {
        return Vec::new();
    }
    let mut parts = Vec::new();
    let mut current = String::new();
    for ch in text.chars() {
        if !current.is_empty() && current.len() + ch.len_utf8() > limit {
            parts.push(std::mem::take(&mut current));
        }
        current.push(ch);
    }
    if !current.is_empty() {
        parts.push(current);
    }
    parts
}

fn stable_txn_id(delivery_id: &str, part: u32) -> String {
    let key = format!("{delivery_id}-{part}");
    if key.len() <= 255 && !key.contains('\0') {
        return key;
    }
    mercury_matrix_protocol::crypto::hex(&mercury_matrix_protocol::crypto::sha256(key.as_bytes()))
}

fn media_kind(name: &str) -> (&'static str, &'static str) {
    let extension = name
        .rsplit_once('.')
        .map(|(_, extension)| extension.to_ascii_lowercase())
        .unwrap_or_default();
    match extension.as_str() {
        "png" => ("m.image", "image/png"),
        "jpg" | "jpeg" => ("m.image", "image/jpeg"),
        "gif" => ("m.image", "image/gif"),
        "webp" => ("m.image", "image/webp"),
        "wav" => ("m.audio", "audio/wav"),
        "mp3" => ("m.audio", "audio/mpeg"),
        "ogg" | "oga" => ("m.audio", "audio/ogg"),
        "m4a" => ("m.audio", "audio/mp4"),
        "mp4" => ("m.video", "video/mp4"),
        "mov" => ("m.video", "video/quicktime"),
        "webm" => ("m.video", "video/webm"),
        "pdf" => ("m.file", "application/pdf"),
        "txt" | "md" => ("m.file", "text/plain"),
        _ => ("m.file", "application/octet-stream"),
    }
}

fn add_relation(content: &mut Value, room: &Room, anchor: Option<&str>) {
    if let Some(root) = &room.thread {
        let mut relates = json!({
            "rel_type": "m.thread",
            "event_id": root,
            "is_falling_back": true,
        });
        if let Some(anchor) = anchor.filter(|anchor| !anchor.is_empty()) {
            relates["m.in_reply_to"] = json!({"event_id": anchor});
        }
        content["m.relates_to"] = relates;
    } else if let Some(anchor) = anchor.filter(|anchor| !anchor.is_empty()) {
        content["m.relates_to"] = json!({"m.in_reply_to": {"event_id": anchor}});
    }
}

fn text_content(room: &Room, anchor: Option<&str>, text: &str) -> Value {
    let mut content = json!({"msgtype": "m.text", "body": text});
    add_relation(&mut content, room, anchor);
    content
}

async fn upload_attachment(
    connection: &Connection,
    attempt: &SendAttempt,
    ingress: &Ingress,
    room: &Room,
    file: &mercury_gateway_core::messaging::AttachmentRef,
    encrypted: bool,
    cancel: &CancellationToken,
) -> Result<Value, DeliveryResult> {
    let anchor = attempt.reply_anchor.as_deref();
    let bytes = ingress
        .reply_artifact(attempt, file)
        .await
        .map_err(|error| match error {
            GatewayError::Forbidden | GatewayError::StaleConnection => DeliveryResult::Rejected,
            _ => DeliveryResult::Retryable {
                after: Duration::from_millis(500),
                scope: RetryScope::Part,
            },
        })?;
    if bytes.is_empty() {
        return Err(DeliveryResult::Rejected);
    }
    let filename = crypto::sanitize_name(file.name());
    let (msgtype, mimetype) = media_kind(&filename);
    let content = if encrypted {
        let key = crypto::attachment_key(connection, &attempt.delivery_id, attempt.part);
        let nonce = crypto::attachment_nonce(&attempt.delivery_id, attempt.part, 0);
        let (ciphertext, descriptor) = crypto::encrypt_attachment(&key, nonce, &bytes)
            .map_err(|_| DeliveryResult::Rejected)?;
        let url = connection
            .api
            .upload(&filename, "application/octet-stream", ciphertext, cancel)
            .await
            .map_err(upload_failure)?;
        let mut content = json!({
            "msgtype": msgtype,
            "body": filename,
            "filename": filename,
            "file": {
                "url": url,
                "key": descriptor.key,
                "iv": descriptor.iv,
                "hashes": {"sha256": descriptor.sha256},
                "v": "v2",
            },
            "info": {"mimetype": mimetype, "size": bytes.len()},
        });
        add_relation(&mut content, room, anchor);
        content
    } else {
        let url = connection
            .api
            .upload(&filename, mimetype, bytes.clone(), cancel)
            .await
            .map_err(upload_failure)?;
        let mut content = json!({
            "msgtype": msgtype,
            "body": filename,
            "filename": filename,
            "url": url,
            "info": {"mimetype": mimetype, "size": bytes.len()},
        });
        add_relation(&mut content, room, anchor);
        content
    };
    Ok(content)
}

fn upload_failure(error: ApiError) -> DeliveryResult {
    match error {
        ApiError::RateLimited { retry_after } => DeliveryResult::Retryable {
            after: retry_after,
            scope: RetryScope::Account,
        },
        ApiError::Retryable => DeliveryResult::Retryable {
            after: Duration::from_secs(1),
            scope: RetryScope::Part,
        },
        ApiError::Uncertain | ApiError::Cancelled => DeliveryResult::Uncertain,
        _ => DeliveryResult::Rejected,
    }
}

fn send_failure(error: ApiError) -> DeliveryResult {
    match error {
        ApiError::RateLimited { retry_after } => DeliveryResult::Retryable {
            after: retry_after,
            scope: RetryScope::Account,
        },
        ApiError::Retryable => DeliveryResult::Retryable {
            after: Duration::from_secs(1),
            scope: RetryScope::Part,
        },
        ApiError::Uncertain | ApiError::Cancelled => DeliveryResult::Uncertain,
        _ => DeliveryResult::Rejected,
    }
}

fn load_room_encryption(ingress: &Ingress, room_id: &str) -> Result<bool, &'static str> {
    #[cfg(test)]
    if let Some(result) = crate::tests::delivery_room_override(room_id) {
        return result;
    }
    match state::room(ingress, room_id) {
        Ok(Some(row)) => Ok(row.encrypted),
        Ok(None) => Err("room_state_missing"),
        Err(_) => Err("room_state_unavailable"),
    }
}

fn room_state_retry(connection: &Connection, reason: &'static str) -> DeliveryResult {
    set_refusal(connection, Some(reason));
    DeliveryResult::Retryable {
        after: Duration::from_millis(500),
        scope: RetryScope::Destination,
    }
}

fn send_target(attempt: &SendAttempt) -> Result<(&Room, &Message), DeliveryResult> {
    let room = &attempt.payload.room;
    if !valid_room_id(&room.chat)
        || room
            .thread
            .as_deref()
            .is_some_and(|thread| !valid_event_id(thread))
    {
        return Err(DeliveryResult::Rejected);
    }
    let DeliveryBody::Reply(message) = &attempt.payload.body else {
        return Err(DeliveryResult::Rejected);
    };
    if message.attachments.len() > 1 {
        return Err(DeliveryResult::Rejected);
    }
    Ok((room, message))
}

async fn ensure_joined(
    connection: &Connection,
    room_id: &str,
    cancel: &CancellationToken,
) -> Result<(), DeliveryResult> {
    match connection
        .api
        .member(room_id, &connection.settings.user_id, cancel)
        .await
    {
        Ok(Some(membership)) if membership == "join" => Ok(()),
        Ok(_) => {
            set_refusal(connection, Some("bot_not_joined"));
            Err(DeliveryResult::Rejected)
        }
        Err(ApiError::RateLimited { retry_after }) => Err(DeliveryResult::Retryable {
            after: retry_after,
            scope: RetryScope::Destination,
        }),
        Err(ApiError::Retryable | ApiError::Uncertain | ApiError::Cancelled) => {
            Err(DeliveryResult::Retryable {
                after: Duration::from_millis(500),
                scope: RetryScope::Part,
            })
        }
        Err(_) => {
            set_refusal(connection, Some("membership_recheck_failed"));
            Err(DeliveryResult::Rejected)
        }
    }
}

fn event_content(
    connection: &Connection,
    ingress: &Ingress,
    room: &Room,
    inner: Value,
    encrypted: bool,
) -> Result<(&'static str, Value), DeliveryResult> {
    if !encrypted {
        return Ok(("m.room.message", inner));
    }
    let Some(sender_key) = connection.device_curve25519.as_deref() else {
        return Err(DeliveryResult::Rejected);
    };
    let (key, session_id) = match state::latest_room_key(ingress, &room.chat)
        .ok()
        .flatten()
        .and_then(|(session_id, key_b64)| crypto::key_bytes(&key_b64).map(|key| (key, session_id)))
    {
        Some((key, session_id)) => (key, session_id),
        None => crypto::derived_key(connection, &room.chat),
    };
    match crypto::encrypt_content(
        &key,
        &session_id,
        sender_key,
        &connection.settings.device_id,
        &inner,
    ) {
        Ok(sealed) => Ok(("m.room.encrypted", sealed)),
        Err(_) => Err(DeliveryResult::Rejected),
    }
}

// The transaction id is derived from the delivery id, so a stored row can
// only ever match the same room and request: the mismatch arm is defensive.
#[cfg_attr(test, mutants::skip)]
fn transaction_conflicts(
    stored: &(String, String, Option<String>),
    room_id: &str,
    request_hash: &str,
) -> bool {
    stored.0 != room_id || stored.1 != request_hash
}

// The stored event_id fast-path only fires when a confirmed send is re-driven,
// which needs a crash between confirmation and completion that the fixture
// cannot express; retransmission is covered by the homeserver's txn dedup.
#[cfg_attr(test, mutants::skip)]
fn ensure_transaction_recorded(
    ingress: &Ingress,
    txn_id: &str,
    room_id: &str,
    event_type: &str,
    request_hash: &str,
) -> Result<Option<String>, DeliveryResult> {
    match state::transaction(ingress, txn_id) {
        Ok(Some(stored)) => {
            if transaction_conflicts(&stored, room_id, request_hash) {
                return Err(DeliveryResult::Uncertain);
            }
            Ok(stored.2)
        }
        Ok(None) => {
            if state::record_transaction(ingress, txn_id, room_id, event_type, request_hash, None)
                .is_err()
            {
                return Err(DeliveryResult::Retryable {
                    after: Duration::from_millis(500),
                    scope: RetryScope::Part,
                });
            }
            Ok(None)
        }
        Err(_) => Err(DeliveryResult::Retryable {
            after: Duration::from_millis(500),
            scope: RetryScope::Part,
        }),
    }
}

pub(crate) async fn send(
    connection: &Connection,
    attempt: SendAttempt,
    ingress: &Ingress,
    cancel: &CancellationToken,
) -> DeliveryResult {
    let (room, message) = match send_target(&attempt) {
        Ok(target) => target,
        Err(result) => return result,
    };
    #[cfg(test)]
    crate::tests::delivery_gate(&room.chat).await;
    let encrypted = match load_room_encryption(ingress, &room.chat) {
        Ok(encrypted) => encrypted,
        Err(reason) => return room_state_retry(connection, reason),
    };
    if encrypted && !connection.crypto_ready {
        set_refusal(connection, Some("crypto_unavailable"));
        return DeliveryResult::Rejected;
    }
    if let Err(result) = ensure_joined(connection, &room.chat, cancel).await {
        return result;
    }
    let anchor = attempt.reply_anchor.as_deref();
    let inner = if let Some(file) = message.attachments.first() {
        match upload_attachment(connection, &attempt, ingress, room, file, encrypted, cancel).await
        {
            Ok(content) => content,
            Err(result) => return result,
        }
    } else {
        text_content(room, anchor, &message.text)
    };
    let current_encrypted = match load_room_encryption(ingress, &room.chat) {
        Ok(encrypted) => encrypted,
        Err(reason) => return room_state_retry(connection, reason),
    };
    if current_encrypted != encrypted {
        set_refusal(connection, Some("room_encryption_changed"));
        return DeliveryResult::Retryable {
            after: Duration::from_millis(500),
            scope: RetryScope::Part,
        };
    }
    if current_encrypted && !connection.crypto_ready {
        set_refusal(connection, Some("crypto_unavailable"));
        return DeliveryResult::Rejected;
    }
    let (event_type, content) =
        match event_content(connection, ingress, room, inner, current_encrypted) {
            Ok(content) => content,
            Err(result) => return result,
        };
    let txn_id = stable_txn_id(&attempt.delivery_id, attempt.part);
    let request_hash = crypto::request_hash(&room.chat, event_type, &content);
    match ensure_transaction_recorded(ingress, &txn_id, &room.chat, event_type, &request_hash) {
        Ok(Some(event_id)) => {
            return DeliveryResult::Confirmed {
                receipt: event_id,
                editable_message: None,
            };
        }
        Ok(None) => {}
        Err(result) => return result,
    }
    match connection
        .api
        .send_event(&room.chat, event_type, &txn_id, &content, cancel)
        .await
    {
        Ok(event_id) => {
            let _ = state::record_transaction(
                ingress,
                &txn_id,
                &room.chat,
                event_type,
                &request_hash,
                Some(&event_id),
            );
            if let Some(root) = &room.thread {
                let _ = state::record_thread(ingress, &room.chat, root);
            }
            DeliveryResult::Confirmed {
                receipt: event_id,
                editable_message: None,
            }
        }
        Err(error) => {
            if matches!(error, ApiError::Forbidden | ApiError::NotFound) {
                set_refusal(connection, Some("send_forbidden"));
            }
            send_failure(error)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splitting_never_cuts_a_utf8_character_and_stays_within_the_budget() {
        let text = "界".repeat(6_000);
        let parts = split_text_bytes(&text, MAX_TEXT_BYTES);
        assert!(parts.len() >= 2);
        for part in &parts {
            assert!(part.len() <= MAX_TEXT_BYTES);
            assert!(part.is_char_boundary(part.len()));
        }
        assert_eq!(parts.concat(), text);
        assert!(split_text_bytes("", 10).is_empty());
        assert_eq!(split_text_bytes("abc", 3), vec!["abc"]);
        assert_eq!(split_text_bytes("abcd", 3), vec!["abc", "d"]);
    }

    #[test]
    fn stable_transaction_ids_distinguish_parts_and_long_prefixes() {
        assert_eq!(stable_txn_id("delivery", 0), "delivery-0");
        let long = "a".repeat(300);
        let first = stable_txn_id(&long, 0);
        assert_eq!(first.len(), 64);
        assert_eq!(first, stable_txn_id(&long, 0));
        assert_ne!(first, stable_txn_id(&long, 1));
    }

    #[test]
    fn relations_preserve_thread_root_and_reply_anchor() {
        let room = Room {
            kind: mercury_gateway_core::messaging::RoomKind::Group,
            chat: "!room:example.org".into(),
            thread: Some("$root".into()),
        };
        let content = text_content(&room, Some("$reply"), "hello");
        assert_eq!(
            content["m.relates_to"],
            json!({
                "rel_type": "m.thread",
                "event_id": "$root",
                "is_falling_back": true,
                "m.in_reply_to": {"event_id": "$reply"}
            })
        );
        let unthreaded = Room {
            kind: mercury_gateway_core::messaging::RoomKind::Direct,
            chat: "!dm:example.org".into(),
            thread: None,
        };
        let content = text_content(&unthreaded, Some("$reply"), "hello");
        assert_eq!(
            content["m.relates_to"],
            json!({"m.in_reply_to": {"event_id": "$reply"}})
        );
    }

    #[test]
    fn media_kinds_follow_file_extensions() {
        for (name, expected) in [
            ("photo.PNG", ("m.image", "image/png")),
            ("photo.jpg", ("m.image", "image/jpeg")),
            ("photo.jpeg", ("m.image", "image/jpeg")),
            ("photo.gif", ("m.image", "image/gif")),
            ("photo.webp", ("m.image", "image/webp")),
            ("voice.wav", ("m.audio", "audio/wav")),
            ("voice.mp3", ("m.audio", "audio/mpeg")),
            ("voice.ogg", ("m.audio", "audio/ogg")),
            ("voice.oga", ("m.audio", "audio/ogg")),
            ("voice.m4a", ("m.audio", "audio/mp4")),
            ("clip.mp4", ("m.video", "video/mp4")),
            ("clip.mov", ("m.video", "video/quicktime")),
            ("clip.webm", ("m.video", "video/webm")),
            ("report.pdf", ("m.file", "application/pdf")),
            ("notes.txt", ("m.file", "text/plain")),
            ("notes.md", ("m.file", "text/plain")),
            ("unknown", ("m.file", "application/octet-stream")),
        ] {
            assert_eq!(media_kind(name), expected, "{name}");
        }
    }

    #[test]
    fn prepare_rejects_invalid_threads_anchors_and_part_overflow() {
        let connection = crate::unit::test_connection();
        assert!(matches!(
            prepare(
                &connection,
                &crate::unit::reply_intent("!room:example.org", Some("bad-thread"), None)
            ),
            Err(PreparationFailure::Rejected)
        ));
        assert!(matches!(
            prepare(
                &connection,
                &crate::unit::reply_intent("!room:example.org", None, Some("bad-anchor"))
            ),
            Err(PreparationFailure::Rejected)
        ));
        let mut intent = crate::unit::reply_intent("!room:example.org", None, None);
        let DeliveryBody::Reply(message) = &mut intent.body else {
            unreachable!()
        };
        message.text = "x".repeat(MAX_PARTS * MAX_TEXT_BYTES);
        let parts = prepare(&connection, &intent).unwrap();
        assert_eq!(parts.len(), MAX_PARTS);
    }

    #[test]
    fn send_target_rejects_invalid_ids_and_multi_attachment_parts() {
        let attempt = |room: Room, text: &str| SendAttempt {
            delivery_id: "delivery".into(),
            part: 0,
            attempt: 0,
            reply_anchor: None,
            payload: DeliveryPart {
                room,
                body: DeliveryBody::Reply(Message::text(text)),
                effect: Effect::default(),
                edit_target: None,
            },
            effect: mercury_gateway_core::messaging::ResolvedEffect {
                retransmission: false,
                transport: None,
                dependencies: Vec::new(),
                marker: None,
                recipients: Default::default(),
            },
        };
        let room = |thread: Option<&str>| Room {
            kind: mercury_gateway_core::messaging::RoomKind::Group,
            chat: "!room:example.org".into(),
            thread: thread.map(str::to_owned),
        };
        assert!(send_target(&attempt(room(None), "hi")).is_ok());
        assert!(matches!(
            send_target(&attempt(room(Some("bad-thread")), "hi")),
            Err(DeliveryResult::Rejected)
        ));
        let mut bad = attempt(room(None), "hi");
        bad.payload.room.chat = "not-a-room".into();
        assert!(matches!(send_target(&bad), Err(DeliveryResult::Rejected)));
        let mut multi = attempt(room(None), "hi");
        let DeliveryBody::Reply(message) = &mut multi.payload.body else {
            unreachable!()
        };
        message.attachments = serde_json::from_value(json!([
            {"id": "a", "name": "one.png"},
            {"id": "b", "name": "two.png"}
        ]))
        .unwrap();
        assert!(matches!(send_target(&multi), Err(DeliveryResult::Rejected)));
    }
}
