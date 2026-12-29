use super::{ApiError, Connection, lock, storage};
use base64::Engine;
use futures_util::StreamExt;
use mercury_gateway_core::messaging::{
    Advance, AttachmentManifest, ConnectionFailure, Control, DeliveryResult, EffectIdentity,
    EffectObservation, GatewayError, InboundBody, InboundEvent, Ingress, MediaPurpose, MediaSource,
    Message, ProviderDeliveryState, RetryScope, Room, RoomKind, Sender, media::valid_name,
    runtime::now, voice_codec,
};
use serde_json::{Value, json};
use std::time::Duration;
use tokio_util::sync::CancellationToken;

const STREAM: &str = "photon-inbound";
const MAX_LINE_BYTES: usize = 32 * 1024 * 1024;
const MAX_INLINE_BYTES: usize = 4 * 1024 * 1024;
const MAX_INLINE_BUDGET: usize = 16 * 1024 * 1024;
const MAX_ATTACHMENTS: usize = 8;
const MAX_INBOUND_TEXT: usize = 200_000;
const MEDIA_GRANT: Duration = Duration::from_secs(60);

pub(super) async fn serve(
    connection: std::sync::Arc<Connection>,
    ingress: Ingress,
    cancel: CancellationToken,
) -> ConnectionFailure {
    let mut delay = Duration::from_millis(250);
    loop {
        let failure = connect_and_stream(&connection, &ingress, &cancel).await;
        set_status(&connection, "ready", json!(false));
        if failure != ConnectionFailure::Retryable {
            return failure;
        }
        tokio::select! {
            _ = cancel.cancelled() => return ConnectionFailure::Stopped,
            _ = ingress.intake_paused() => return ConnectionFailure::Stopped,
            _ = tokio::time::sleep(delay) => {}
        }
        delay = (delay * 2).min(Duration::from_secs(5));
    }
}

async fn connect_and_stream(
    connection: &Connection,
    ingress: &Ingress,
    cancel: &CancellationToken,
) -> ConnectionFailure {
    let checkpoint = match ingress.checkpoint(STREAM.into()).await {
        Ok(checkpoint) => checkpoint,
        Err(GatewayError::StaleConnection) => return ConnectionFailure::Stopped,
        Err(_) => return ConnectionFailure::Retryable,
    };
    if let Some(cursor) = &checkpoint {
        set_status(connection, "stream_offset", json!(cursor));
        let _ = storage::record_stream_offset(ingress, cursor);
    }
    if let Err(failure) = recover(connection, ingress, cancel).await {
        return failure;
    }
    let mut after = checkpoint;
    let response = loop {
        match connection.api.inbound(after.as_deref(), cancel).await {
            Ok(response) => break response,
            Err(ApiError::Gone) => {
                if after.is_none() {
                    return ConnectionFailure::Retryable;
                }
                let _ = ingress.report_gap();
                set_status(connection, "gap", json!(true));
                after = None;
            }
            Err(ApiError::Cancelled) => return ConnectionFailure::Stopped,
            Err(ApiError::Credentials) => {
                mark_revoked(connection, ingress);
                return ConnectionFailure::Credentials;
            }
            Err(ApiError::Configuration | ApiError::Rejected { .. }) => {
                return ConnectionFailure::Configuration;
            }
            Err(
                ApiError::RateLimited { .. }
                | ApiError::Retryable
                | ApiError::Network
                | ApiError::Uncertain,
            ) => {
                return ConnectionFailure::Retryable;
            }
        }
    };
    let mut stream = response.bytes_stream();
    let mut buffer: Vec<u8> = Vec::new();
    let mut committed = after;
    loop {
        let chunk = tokio::select! {
            biased;
            _ = cancel.cancelled() => return ConnectionFailure::Stopped,
            _ = ingress.intake_paused() => return ConnectionFailure::Stopped,
            chunk = stream.next() => chunk,
        };
        let Some(chunk) = chunk else {
            return ConnectionFailure::Retryable;
        };
        let chunk = match chunk {
            Ok(chunk) => chunk,
            Err(_) => return ConnectionFailure::Retryable,
        };
        buffer.extend_from_slice(&chunk);
        if buffer.len() > MAX_LINE_BYTES && !buffer.contains(&b'\n') {
            return ConnectionFailure::Retryable;
        }
        while let Some(position) = buffer.iter().position(|byte| *byte == b'\n') {
            let mut line: Vec<u8> = buffer.drain(..=position).collect();
            line.pop();
            if line.iter().all(u8::is_ascii_whitespace) {
                continue;
            }
            if line.len() > MAX_LINE_BYTES {
                return ConnectionFailure::Retryable;
            }
            let Ok(value) = serde_json::from_slice::<Value>(&line) else {
                continue;
            };
            if let Err(failure) =
                handle_event(connection, ingress, &mut committed, value, cancel).await
            {
                return failure;
            }
        }
    }
}

async fn handle_event(
    connection: &Connection,
    ingress: &Ingress,
    committed: &mut Option<String>,
    value: Value,
    cancel: &CancellationToken,
) -> Result<(), ConnectionFailure> {
    let event_type = value["type"].as_str().unwrap_or_default().to_owned();
    let cursor = value["cursor"].as_str().map(str::to_owned).or_else(|| {
        value["sequence"]
            .as_u64()
            .map(|sequence| sequence.to_string())
    });
    let advance = next_advance(committed, cursor.as_deref());
    match event_type.as_str() {
        "ready" => {
            if value["projectId"]
                .as_str()
                .is_some_and(|id| id != connection.project_id)
                || value["line"]
                    .as_str()
                    .is_some_and(|line| line != connection.line)
            {
                return Err(ConnectionFailure::Credentials);
            }
            if !report_ready(connection, ingress, true) {
                return Err(ConnectionFailure::Stopped);
            }
            if committed.is_none() && advance.is_some() {
                commit(connection, ingress, committed, Vec::new(), advance).await?;
            }
            Ok(())
        }
        "gap" => {
            let _ = ingress.report_gap();
            set_status(connection, "gap", json!(true));
            commit(connection, ingress, committed, Vec::new(), advance).await?;
            Ok(())
        }
        "line_revoked" => {
            mark_revoked(connection, ingress);
            Err(ConnectionFailure::Credentials)
        }
        "error" => {
            let error = value["errorClass"].as_str().unwrap_or_default();
            if matches!(error, "unauthorized" | "forbidden" | "line_revoked") {
                mark_revoked(connection, ingress);
                return Err(ConnectionFailure::Credentials);
            }
            if value["fatal"].as_bool() == Some(true) {
                return Err(ConnectionFailure::Configuration);
            }
            Err(ConnectionFailure::Retryable)
        }
        "message" => {
            match normalize_message(ingress, &value).await? {
                Some(normalized) => {
                    let space = normalized.space_id.clone();
                    let message_id = normalized.message_id.clone();
                    commit(
                        connection,
                        ingress,
                        committed,
                        vec![normalized.event],
                        advance,
                    )
                    .await?;
                    if connection.settings.read_receipts {
                        let _ = connection.api.read(&space, &message_id, cancel).await;
                    }
                }
                None => commit(connection, ingress, committed, Vec::new(), advance).await?,
            }
            Ok(())
        }
        "poll_option" => {
            match normalize_poll_vote(ingress, &value)? {
                Some(event) => commit(connection, ingress, committed, vec![event], advance).await?,
                None => commit(connection, ingress, committed, Vec::new(), advance).await?,
            }
            Ok(())
        }
        "receipt" => {
            observe_receipt(ingress, &value).await?;
            commit(connection, ingress, committed, Vec::new(), advance).await?;
            Ok(())
        }
        "reaction" | "typing" | "heartbeat" => {
            commit(connection, ingress, committed, Vec::new(), advance).await?;
            Ok(())
        }
        _ => {
            commit(connection, ingress, committed, Vec::new(), advance).await?;
            Ok(())
        }
    }
}

async fn commit(
    connection: &Connection,
    ingress: &Ingress,
    committed: &mut Option<String>,
    events: Vec<InboundEvent>,
    advance: Option<Advance>,
) -> Result<(), ConnectionFailure> {
    if events.is_empty() && advance.is_none() {
        return Ok(());
    }
    let next = advance.as_ref().map(|advance| advance.checkpoint.clone());
    let result = ingress
        .submit(events, advance)
        .await
        .map_err(intake_failure)?;
    let checkpoint = result.checkpoint.or(next);
    if let Some(cursor) = checkpoint {
        *committed = Some(cursor.clone());
        set_status(connection, "stream_offset", json!(cursor));
        let _ = storage::record_stream_offset(ingress, &cursor);
    }
    Ok(())
}

fn intake_failure(error: GatewayError) -> ConnectionFailure {
    match error {
        GatewayError::StaleConnection => ConnectionFailure::Stopped,
        _ => ConnectionFailure::Retryable,
    }
}

fn next_advance(committed: &Option<String>, cursor: Option<&str>) -> Option<Advance> {
    let previous = committed.clone();
    let cursor = cursor.filter(|cursor| !cursor.is_empty() && cursor.len() <= 64 * 1024);
    let next = match (previous.as_deref(), cursor) {
        (Some(previous), Some(cursor)) if !cursor_after(cursor, previous) => previous.to_owned(),
        (_, Some(cursor)) => cursor.to_owned(),
        (Some(previous), None) => previous.to_owned(),
        (None, None) => return None,
    };
    Some(Advance {
        stream: STREAM.into(),
        previous,
        checkpoint: next,
    })
}

fn cursor_after(candidate: &str, committed: &str) -> bool {
    match (candidate.parse::<u64>(), committed.parse::<u64>()) {
        (Ok(candidate), Ok(committed)) => candidate > committed,
        _ => candidate != committed,
    }
}

struct Normalized {
    event: InboundEvent,
    space_id: String,
    message_id: String,
}

fn parse_space(value: &Value) -> Option<(RoomKind, String)> {
    let space = value.get("space")?;
    let kind = match space.get("type")?.as_str()? {
        "dm" => RoomKind::Direct,
        "group" => RoomKind::Group,
        _ => return None,
    };
    let id = space.get("id")?.as_str().filter(|id| {
        !id.trim().is_empty() && id.len() <= 512 && !id.chars().any(char::is_control)
    })?;
    Some((kind, id.to_owned()))
}

fn parse_sender(value: &Value) -> Option<Sender> {
    let sender = value.get("sender")?;
    let id = sender
        .get("phone")
        .and_then(Value::as_str)
        .or_else(|| sender.get("handle").and_then(Value::as_str))
        .or_else(|| sender.get("id").and_then(Value::as_str))?;
    if id.trim().is_empty() || id.len() > 512 || id.chars().any(char::is_control) {
        return None;
    }
    Some(Sender {
        id: id.to_owned(),
        roles: Default::default(),
    })
}

struct RawAttachment {
    name: String,
    kind: String,
    size: Option<usize>,
    data: Option<String>,
}

fn parse_attachments(value: &Value) -> Vec<RawAttachment> {
    let Some(items) = value["message"]["attachments"].as_array() else {
        return Vec::new();
    };
    items
        .iter()
        .take(MAX_ATTACHMENTS)
        .enumerate()
        .map(|(index, item)| {
            let name = item["name"]
                .as_str()
                .filter(|name| valid_name(name) && name.len() <= 200)
                .map(str::to_owned)
                .unwrap_or_else(|| format!("attachment-{}", index + 1));
            let kind = if item["kind"].as_str() == Some("voice") {
                "voice"
            } else {
                "attachment"
            };
            RawAttachment {
                name,
                kind: kind.to_owned(),
                size: item["size"]
                    .as_u64()
                    .and_then(|size| usize::try_from(size).ok()),
                data: item["data"].as_str().map(str::to_owned),
            }
        })
        .collect()
}

fn decoded_size(data: &str) -> Option<usize> {
    if data.is_empty() || !data.len().is_multiple_of(4) {
        return None;
    }
    let padding = data.bytes().rev().take_while(|byte| *byte == b'=').count();
    Some((data.len() / 4) * 3 - padding.min(2))
}

async fn normalize_message(
    ingress: &Ingress,
    value: &Value,
) -> Result<Option<Normalized>, ConnectionFailure> {
    let (kind, chat) = match parse_space(value) {
        Some(space) => space,
        None => return Ok(None),
    };
    let Some(message) = value.get("message").filter(|message| message.is_object()) else {
        return Ok(None);
    };
    let Some(message_id) = message
        .get("id")
        .and_then(Value::as_str)
        .filter(|id| !id.trim().is_empty() && id.len() <= 512 && !id.chars().any(char::is_control))
    else {
        return Ok(None);
    };
    let Some(sender) = parse_sender(message) else {
        return Ok(None);
    };
    let room = Room {
        kind,
        chat: chat.clone(),
        thread: None,
    };
    let mentioned = message["mentioned"]
        .as_bool()
        .unwrap_or(kind == RoomKind::Direct);
    let mut text = message["text"].as_str().unwrap_or_default().to_owned();
    truncate_text(&mut text);
    let reply_anchor = message["quote"]["id"]
        .as_str()
        .filter(|id| !id.is_empty() && id.len() <= 512 && !id.chars().any(char::is_control))
        .or(Some(message_id))
        .map(str::to_owned);
    let mut attachments = Vec::new();
    let raw_attachments = parse_attachments(value);
    if !raw_attachments.is_empty() {
        let allowed = ingress
            .checked(true, |state| {
                ingress.authorize_sender(&state.policy, &room, &sender)
            })
            .map_err(intake_failure)?;
        if allowed {
            let source = MediaSource {
                event_id: message_id.to_owned(),
                room: room.clone(),
                sender: sender.clone(),
                mentioned,
            };
            let mut budget = MAX_INLINE_BUDGET;
            for raw in raw_attachments {
                let Some(data) = raw.data.as_deref() else {
                    append_line(
                        &mut text,
                        &format!("Photon attachment unavailable: {}", raw.name),
                    );
                    continue;
                };
                let Some(size) = raw.size.or_else(|| decoded_size(data)) else {
                    append_line(
                        &mut text,
                        &format!("Photon attachment unavailable: {}", raw.name),
                    );
                    continue;
                };
                if size == 0 || size > MAX_INLINE_BYTES || size > budget {
                    append_line(
                        &mut text,
                        &format!("Photon attachment unavailable: {}", raw.name),
                    );
                    continue;
                }
                let voice = raw.kind == "voice";
                let purpose = if voice {
                    MediaPurpose::VoiceNote
                } else {
                    MediaPurpose::Attachment
                };
                let manifest = AttachmentManifest {
                    name: raw.name.clone(),
                    size: Some(size),
                    sha256: None,
                };
                let grant = match ingress
                    .authorize_adapter_media(
                        source.clone(),
                        manifest,
                        purpose,
                        MEDIA_GRANT,
                        MAX_INLINE_BYTES,
                    )
                    .await
                {
                    Ok(grant) => grant,
                    Err(GatewayError::Forbidden) => {
                        append_line(
                            &mut text,
                            &format!("Photon attachment unavailable: {}", raw.name),
                        );
                        continue;
                    }
                    Err(GatewayError::Invalid | GatewayError::Unsupported) => {
                        append_line(
                            &mut text,
                            &format!("Photon attachment unavailable: {}", raw.name),
                        );
                        continue;
                    }
                    Err(error) => return Err(intake_failure(error)),
                };
                let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(data) else {
                    append_line(
                        &mut text,
                        &format!("Photon attachment unavailable: {}", raw.name),
                    );
                    continue;
                };
                if bytes.len() != size {
                    append_line(
                        &mut text,
                        &format!("Photon attachment unavailable: {}", raw.name),
                    );
                    continue;
                }
                budget = budget.saturating_sub(size);
                if voice {
                    match ingress
                        .prepare_adapter_audio(
                            grant,
                            None,
                            || async { Ok(&bytes[..]) },
                            voice_codec::decode_voice_note,
                        )
                        .await
                    {
                        Ok(mercury_gateway_core::messaging::media::PreparedAudio::Transcript(
                            transcript,
                        )) => {
                            append_line(&mut text, &format!("Photon voice note: {transcript}"));
                        }
                        Ok(mercury_gateway_core::messaging::media::PreparedAudio::Attachment(
                            file,
                        )) => {
                            attachments.push(file);
                        }
                        Err(GatewayError::Invalid | GatewayError::Unsupported) => {
                            append_line(
                                &mut text,
                                &format!("Photon attachment unavailable: {}", raw.name),
                            );
                        }
                        Err(error) => return Err(intake_failure(error)),
                    }
                } else {
                    match ingress
                        .stage_attachment(grant, || async { Ok(&bytes[..]) })
                        .await
                    {
                        Ok(file) => attachments.push(file),
                        Err(
                            GatewayError::Invalid
                            | GatewayError::Unsupported
                            | GatewayError::Forbidden,
                        ) => {
                            append_line(
                                &mut text,
                                &format!("Photon attachment unavailable: {}", raw.name),
                            );
                        }
                        Err(error) => return Err(intake_failure(error)),
                    }
                }
            }
        } else {
            for raw in &raw_attachments {
                append_line(
                    &mut text,
                    &format!("Photon attachment unavailable: {}", raw.name),
                );
            }
        }
    }
    if text.trim().is_empty() && attachments.is_empty() {
        return Ok(None);
    }
    let event = InboundEvent {
        id: message_id.to_owned(),
        room,
        sender,
        reply_anchor,
        mentioned,
        body: InboundBody::Message(Message { text, attachments }),
    };
    Ok(Some(Normalized {
        event,
        space_id: chat,
        message_id: message_id.to_owned(),
    }))
}

fn normalize_poll_vote(
    ingress: &Ingress,
    value: &Value,
) -> Result<Option<InboundEvent>, ConnectionFailure> {
    let Some((kind, chat)) = parse_space(value) else {
        return Ok(None);
    };
    let Some(sender) = parse_sender(value) else {
        return Ok(None);
    };
    let Some(vote_id) = value["id"]
        .as_str()
        .filter(|id| !id.trim().is_empty() && id.len() <= 512 && !id.chars().any(char::is_control))
    else {
        return Ok(None);
    };
    let poll_id = value["pollMessageId"]
        .as_str()
        .or_else(|| value["messageId"].as_str())
        .unwrap_or_default();
    let selected = value["option"]
        .as_str()
        .or_else(|| value["title"].as_str())
        .or_else(|| value["selected"].as_str());
    if let Some(selected) = selected
        && let Some(binding) = storage::prompt(ingress, poll_id).map_err(intake_failure)?
        && binding.space_id == chat
        && binding.room.kind == kind
        && binding.room.chat == chat
        && binding.expires_ms > now()
        && let Some(option) = binding
            .options
            .iter()
            .find(|option| option.label == selected)
    {
        return Ok(Some(InboundEvent {
            id: vote_id.to_owned(),
            room: binding.room,
            sender,
            reply_anchor: Some(poll_id.to_owned()),
            mentioned: true,
            body: InboundBody::Control(Control::Respond {
                action_id: binding.action_id,
                response: option.response.clone(),
            }),
        }));
    }
    let Some(text) = value["text"]
        .as_str()
        .filter(|text| !text.trim().is_empty())
    else {
        return Ok(None);
    };
    let mut text = text.to_owned();
    truncate_text(&mut text);
    Ok(Some(InboundEvent {
        id: vote_id.to_owned(),
        room: Room {
            kind,
            chat,
            thread: None,
        },
        sender,
        reply_anchor: Some(vote_id.to_owned()),
        mentioned: true,
        body: InboundBody::Message(Message::text(text)),
    }))
}

async fn observe_receipt(ingress: &Ingress, value: &Value) -> Result<(), ConnectionFailure> {
    let Some((kind, chat)) = parse_space(value) else {
        return Ok(());
    };
    let Some(message_id) = value["messageId"]
        .as_str()
        .filter(|id| !id.trim().is_empty() && id.len() <= 512 && !id.chars().any(char::is_control))
    else {
        return Ok(());
    };
    let state = match value["state"].as_str().unwrap_or_default() {
        "accepted" | "sent" => ProviderDeliveryState::Accepted,
        "delivered" => ProviderDeliveryState::Delivered,
        "read" => ProviderDeliveryState::Read,
        "played" => ProviderDeliveryState::Played,
        "failed" => ProviderDeliveryState::Failed,
        _ => return Ok(()),
    };
    let Some(outbound) = storage::outbound(ingress, message_id).map_err(intake_failure)? else {
        return Ok(());
    };
    if outbound.room.kind != kind || outbound.room.chat != chat {
        return Ok(());
    }
    let Some(event) = value["id"]
        .as_str()
        .filter(|id| !id.trim().is_empty() && id.len() <= 512 && !id.chars().any(char::is_control))
    else {
        return Ok(());
    };
    let observed_at_ms = value["observedAtMs"].as_i64().unwrap_or_else(now);
    let recipient = value["recipient"]
        .as_str()
        .filter(|id| !id.is_empty() && id.len() <= 512 && !id.chars().any(char::is_control))
        .map(str::to_owned);
    let update = EffectObservation {
        event: event.to_owned(),
        room: outbound.room,
        identity: EffectIdentity::ProviderId(message_id.to_owned()),
        recipient,
        observed_at_ms,
        state,
        receipt: Some(message_id.to_owned()),
    };
    match ingress.observe_delivery(update).await {
        Ok(_) => Ok(()),
        Err(GatewayError::StaleConnection) => Err(ConnectionFailure::Stopped),
        Err(_) => Ok(()),
    }
}

async fn recover(
    connection: &Connection,
    ingress: &Ingress,
    cancel: &CancellationToken,
) -> Result<(), ConnectionFailure> {
    let mut cursor = None;
    loop {
        let page = ingress
            .uncertain_page(cursor)
            .await
            .map_err(intake_failure)?;
        for attempt in page.attempts {
            if cancel.is_cancelled() {
                return Err(ConnectionFailure::Stopped);
            }
            let Some(reservation) =
                storage::reservation(ingress, &attempt.delivery_id, attempt.part, attempt.attempt)
                    .map_err(intake_failure)?
            else {
                continue;
            };
            if matches!(reservation.state.as_str(), "accepted" | "confirmed") {
                if let Some(receipt) = reservation.receipt {
                    let evidence = DeliveryResult::Confirmed {
                        receipt,
                        editable_message: None,
                    };
                    let _ = ingress.reconcile_delivery(attempt, evidence).await;
                }
                continue;
            }
            if reservation.account != connection.account
                || reservation.space_id != attempt.room.chat
            {
                continue;
            }
            let history = match connection
                .api
                .history(&attempt.room.chat, &reservation.operation_key, cancel)
                .await
            {
                Ok(history) => history,
                Err(ApiError::Cancelled) => return Err(ConnectionFailure::Stopped),
                Err(_) => continue,
            };
            let exact: Vec<_> = history
                .messages
                .iter()
                .filter(|message| {
                    message.project_id == connection.project_id
                        && message.line == connection.line
                        && message.space_id == attempt.room.chat
                        && message.operation_key == reservation.operation_key
                })
                .collect();
            if exact.len() == 1 {
                let receipt = exact[0].message_id.clone();
                let evidence = DeliveryResult::Confirmed {
                    receipt: receipt.clone(),
                    editable_message: None,
                };
                if ingress
                    .reconcile_delivery(attempt.clone(), evidence)
                    .await
                    .unwrap_or(false)
                {
                    let _ = storage::confirm(
                        ingress,
                        &attempt.delivery_id,
                        attempt.part,
                        attempt.attempt,
                        &receipt,
                    );
                    let _ = storage::record_outbound(
                        ingress,
                        &receipt,
                        &attempt.room,
                        &reservation.operation_key,
                        &reservation.kind,
                    );
                }
                continue;
            }
            let not_accepted = history.rejected.iter().any(|rejected| {
                rejected.project_id == connection.project_id
                    && rejected.line == connection.line
                    && rejected.space_id == attempt.room.chat
                    && rejected.operation_key == reservation.operation_key
                    && rejected.reason == "not_accepted"
            });
            if exact.is_empty() && not_accepted {
                let evidence = DeliveryResult::Retryable {
                    after: Duration::from_secs(1),
                    scope: RetryScope::Part,
                };
                if ingress
                    .reconcile_delivery(attempt.clone(), evidence)
                    .await
                    .unwrap_or(false)
                {
                    let _ = storage::retry(
                        ingress,
                        &attempt.delivery_id,
                        attempt.part,
                        attempt.attempt,
                    );
                }
            }
        }
        cursor = page.next;
        if cursor.is_none() {
            return Ok(());
        }
    }
}

fn set_status(connection: &Connection, key: &str, value: Value) {
    if let Some(status) = lock(&connection.status).as_object_mut() {
        status.insert(key.to_owned(), value);
    }
}

fn report_ready(connection: &Connection, ingress: &Ingress, ready: bool) -> bool {
    set_status(connection, "ready", json!(ready));
    ingress.report_transport_ready(ready).is_ok()
}

fn mark_revoked(connection: &Connection, ingress: &Ingress) {
    set_status(connection, "revoked", json!(true));
    set_status(connection, "ready", json!(false));
    let _ = ingress.report_transport_ready(false);
}

fn truncate_text(text: &mut String) {
    if text.len() <= MAX_INBOUND_TEXT {
        return;
    }
    let mut end = MAX_INBOUND_TEXT;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text.truncate(end);
}

fn append_line(text: &mut String, line: &str) {
    if text.len() + line.len() + 1 > MAX_INBOUND_TEXT {
        return;
    }
    if !text.is_empty() {
        text.push('\n');
    }
    text.push_str(line);
}

#[test]
fn missing_space_types_are_not_inferred_as_direct_messages() {
    assert!(parse_space(&json!({"space": {"id": "space"}})).is_none());
    assert!(parse_space(&json!({"space": {"type": "unknown", "id": "space"}})).is_none());
    assert_eq!(
        parse_space(&json!({"space": {"type": "group", "id": "space"}})),
        Some((RoomKind::Group, "space".into()))
    );
}

#[test]
fn cursors_advance_only_forward_and_keep_the_durable_checkpoint() {
    let mut committed = None;
    let advance = next_advance(&committed, Some("4")).unwrap();
    assert_eq!(advance.previous, None);
    assert_eq!(advance.checkpoint, "4");
    committed = Some("4".into());
    let duplicate = next_advance(&committed, Some("4")).unwrap();
    assert_eq!(duplicate.previous.as_deref(), Some("4"));
    assert_eq!(duplicate.checkpoint, "4");
    let older = next_advance(&committed, Some("2")).unwrap();
    assert_eq!(older.checkpoint, "4");
    let newer = next_advance(&committed, Some("5")).unwrap();
    assert_eq!(newer.previous.as_deref(), Some("4"));
    assert_eq!(newer.checkpoint, "5");
}

#[test]
fn inline_attachment_size_is_derived_without_decoding_before_authorization() {
    assert_eq!(decoded_size("aGVsbG8="), Some(5));
    assert_eq!(decoded_size("YQ=="), Some(1));
    assert_eq!(decoded_size("not base64"), None);
}
