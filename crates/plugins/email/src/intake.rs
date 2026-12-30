use crate::{
    Connection,
    error::MailError,
    imap::{ImapClient, MailboxInfo},
    mime::{self, MimeError, MimeLimits},
    set_status,
    state::{self, MailboxState, MessageRecord, ThreadState},
};
use mercury_gateway_core::messaging::{
    AttachmentManifest, Command, ConnectionFailure, Control, GatewayError, InboundBody,
    InboundEvent, Ingress, MediaPurpose, MediaSource, Message, MuteChange, Response, Room,
    RoomKind, Sender, SpokenReplyChange, SpokenReplyMode,
};
use serde_json::json;
use std::{sync::Arc, time::Duration};
use tokio_util::sync::CancellationToken;

const MAX_PER_POLL: usize = 25;
const MAX_ATTACHMENTS: usize = 8;
const MEDIA_LIFETIME: Duration = Duration::from_secs(60);

pub(crate) fn event_id(mailbox: &str, correlation_id: &str) -> String {
    let digest = mime::sha256_hex(&[mailbox.as_bytes(), b"\0", correlation_id.as_bytes()]);
    format!("email-{}", &digest[..32])
}

pub(crate) fn thread_key(mailbox: &str, sender: &str, root_message_id: &str) -> String {
    let digest = mime::sha256_hex(&[
        mailbox.as_bytes(),
        b"\0",
        sender.as_bytes(),
        b"\0",
        root_message_id.as_bytes(),
    ]);
    format!("mail-{}", &digest[..32])
}

pub(crate) async fn serve(
    connection: Arc<Connection>,
    ingress: Ingress,
    cancel: CancellationToken,
) -> ConnectionFailure {
    let mut delay = Duration::from_millis(250);
    loop {
        set_ready(&connection, false);
        let failure = match open_session(&connection, &cancel).await {
            Ok((mut imap, info)) => {
                delay = Duration::from_millis(250);
                let mut state = match prepare_mailbox(&connection, &ingress, &info) {
                    Ok(state) => state,
                    Err(_) => {
                        imap.logout().await;
                        set_ready(&connection, false);
                        if cancel.is_cancelled() {
                            return ConnectionFailure::Stopped;
                        }
                        tokio::time::sleep(delay).await;
                        delay = (delay * 2).min(Duration::from_secs(5));
                        continue;
                    }
                };
                publish_state(&connection, &state, "idle");
                let _ = crate::delivery::reconcile_uncertain(&connection, &ingress, &cancel).await;
                if ingress.report_transport_ready(true).is_err() {
                    imap.logout().await;
                    return ConnectionFailure::Stopped;
                }
                set_status(&connection, |status| {
                    status.insert("ready".into(), json!(true));
                    status.insert("inbound_ready".into(), json!(true));
                });
                let outcome =
                    poll_loop(&connection, &ingress, &mut imap, &mut state, &cancel).await;
                imap.logout().await;
                set_ready(&connection, false);
                outcome
            }
            Err(error) => {
                let message = error.status_message("IMAP");
                set_status(&connection, |status| {
                    status.insert("inbound_error".into(), json!(message));
                    status.insert("last_error".into(), json!(message));
                });
                error.connection_failure()
            }
        };
        if cancel.is_cancelled() || matches!(failure, ConnectionFailure::Stopped) {
            return ConnectionFailure::Stopped;
        }
        if !matches!(failure, ConnectionFailure::Retryable) {
            return failure;
        }
        tokio::select! {
            _ = cancel.cancelled() => return ConnectionFailure::Stopped,
            _ = tokio::time::sleep(delay) => {}
        }
        delay = (delay * 2).min(Duration::from_secs(5));
    }
}

fn set_ready(connection: &Connection, ready: bool) {
    set_status(connection, |status| {
        status.insert("ready".into(), json!(ready));
        if !ready {
            status.insert("inbound_ready".into(), json!(false));
        }
    });
}

async fn open_session(
    connection: &Connection,
    cancel: &CancellationToken,
) -> Result<(ImapClient, MailboxInfo), MailError> {
    let mut imap = ImapClient::connect(
        &connection.settings,
        &connection.credential,
        &connection.tls,
        cancel,
    )
    .await?;
    let info = imap.select(&connection.settings.mailbox).await?;
    Ok((imap, info))
}

fn prepare_mailbox(
    connection: &Connection,
    ingress: &Ingress,
    info: &MailboxInfo,
) -> anyhow::Result<MailboxState> {
    let address = connection.settings.address.clone();
    let mailbox = connection.settings.mailbox.clone();
    let existing = state::load_mailbox(ingress)?;
    let mut state = match existing {
        Some(state)
            if state.address == address && state.mailbox == mailbox && state.baseline_done =>
        {
            state
        }
        _ => MailboxState {
            address,
            mailbox,
            uidvalidity: info.uidvalidity,
            last_uid: info.uidnext.saturating_sub(1),
            baseline_done: true,
            epoch_resets: 0,
            pending_reconcile: false,
        },
    };
    if state.uidvalidity != info.uidvalidity {
        if state.last_uid > 0 || state.epoch_resets > 0 {
            state.epoch_resets += 1;
        }
        state.uidvalidity = info.uidvalidity;
        state.last_uid = 0;
        state.pending_reconcile = true;
    }
    state::save_mailbox(ingress, &state)?;
    Ok(state)
}

fn publish_state(connection: &Connection, state: &MailboxState, reconciliation: &str) {
    set_status(connection, |status| {
        status.insert("uidvalidity".into(), json!(state.uidvalidity));
        status.insert("last_uid".into(), json!(state.last_uid));
        status.insert("epoch_resets".into(), json!(state.epoch_resets));
        status.insert("reconciliation".into(), json!(reconciliation));
    });
}

enum PollError {
    Retry(MailError),
    Stopped,
    Transient,
}

impl From<MailError> for PollError {
    fn from(error: MailError) -> Self {
        match error {
            MailError::Cancelled => Self::Stopped,
            other => Self::Retry(other),
        }
    }
}

async fn poll_loop(
    connection: &Connection,
    ingress: &Ingress,
    imap: &mut ImapClient,
    state: &mut MailboxState,
    cancel: &CancellationToken,
) -> ConnectionFailure {
    let interval = connection.settings.poll_interval();
    let mut processed = 0u64;
    let mut denied = 0u64;
    let mut filtered = 0u64;
    loop {
        tokio::select! {
            biased;
            _ = cancel.cancelled() => return ConnectionFailure::Stopped,
            _ = ingress.intake_paused() => return ConnectionFailure::Stopped,
            _ = tokio::time::sleep(interval) => {}
        }
        match poll_once(
            connection,
            ingress,
            imap,
            state,
            &mut processed,
            &mut denied,
            &mut filtered,
        )
        .await
        {
            Ok(()) => {
                let reconciliation = if state.pending_reconcile {
                    "pending"
                } else {
                    "complete"
                };
                publish_state(connection, state, reconciliation);
                set_status(connection, |status| {
                    status.insert("processed".into(), json!(processed));
                    status.insert("denied".into(), json!(denied));
                    status.insert("filtered".into(), json!(filtered));
                    status.insert("last_error".into(), serde_json::Value::Null);
                });
            }
            Err(PollError::Stopped) => return ConnectionFailure::Stopped,
            Err(PollError::Transient) => {
                set_status(connection, |status| {
                    status.insert(
                        "last_error".into(),
                        json!("gateway store temporarily unavailable"),
                    );
                });
                return ConnectionFailure::Retryable;
            }
            Err(PollError::Retry(error)) => {
                let message = error.status_message("IMAP");
                set_status(connection, |status| {
                    status.insert("inbound_error".into(), json!(message));
                    status.insert("last_error".into(), json!(message));
                });
                return error.connection_failure();
            }
        }
    }
}

async fn poll_once(
    connection: &Connection,
    ingress: &Ingress,
    imap: &mut ImapClient,
    state: &mut MailboxState,
    processed: &mut u64,
    denied: &mut u64,
    filtered: &mut u64,
) -> Result<(), PollError> {
    let unseen = imap.search_unseen().await?;
    let mut eligible: Vec<i64> = unseen
        .into_iter()
        .filter(|uid| *uid > state.last_uid)
        .collect();
    eligible.sort_unstable();
    eligible.dedup();
    let total = eligible.len();
    for uid in eligible.into_iter().take(MAX_PER_POLL) {
        match process_uid(connection, ingress, imap, state, uid).await? {
            Outcome::Processed => *processed += 1,
            Outcome::Denied => {
                *processed += 1;
                *denied += 1;
            }
            Outcome::Filtered => {
                *processed += 1;
                *filtered += 1;
            }
        }
    }
    if state.pending_reconcile && total <= MAX_PER_POLL {
        state.pending_reconcile = false;
        state::save_mailbox(ingress, state).map_err(|_| PollError::Transient)?;
    }
    Ok(())
}

enum Outcome {
    Processed,
    Denied,
    Filtered,
}

async fn process_uid(
    connection: &Connection,
    ingress: &Ingress,
    imap: &mut ImapClient,
    state: &mut MailboxState,
    uid: i64,
) -> Result<Outcome, PollError> {
    let Some(header_bytes) = imap.fetch_header(uid).await? else {
        if state.pending_reconcile {
            let _ = ingress.report_gap();
        }
        advance(connection, ingress, imap, state, uid).await?;
        return Ok(Outcome::Denied);
    };
    let outcome = handle_message(connection, ingress, imap, state, uid, &header_bytes).await?;
    advance(connection, ingress, imap, state, uid).await?;
    Ok(outcome)
}

async fn advance(
    connection: &Connection,
    ingress: &Ingress,
    imap: &mut ImapClient,
    state: &mut MailboxState,
    uid: i64,
) -> Result<(), PollError> {
    if uid > state.last_uid {
        state.last_uid = uid;
        state::save_mailbox(ingress, state).map_err(|_| PollError::Transient)?;
    }
    if connection.settings.mark_seen
        && let Err(error) = imap.store_seen(uid).await
    {
        if matches!(error, MailError::Cancelled) {
            return Err(PollError::Stopped);
        }
        let message = error.status_message("IMAP");
        set_status(connection, |status| {
            status.insert("last_error".into(), json!(message));
        });
    }
    publish_state(
        connection,
        state,
        if state.pending_reconcile {
            "pending"
        } else {
            "complete"
        },
    );
    Ok(())
}

fn fallback_id(mailbox: &str, header: &[u8]) -> String {
    let digest = mime::sha256_hex(&[mailbox.as_bytes(), b"\0", header]);
    format!("local-{}", &digest[..32])
}

fn mime_reason(error: &MimeError) -> &'static str {
    match error {
        MimeError::Malformed(_) => "malformed_mime",
        MimeError::Unsupported(_) => "unsupported_mime",
        MimeError::TooLarge(_) => "mime_too_large",
    }
}

#[allow(clippy::too_many_arguments)]
fn record_local(
    ingress: &Ingress,
    state: &MailboxState,
    event_id: &str,
    message_id: &str,
    sender: &str,
    subject: &str,
    references: &[String],
    record_state: &str,
    reason: &str,
    uidvalidity: i64,
    uid: i64,
) -> Result<(), PollError> {
    let record = MessageRecord {
        event_id,
        message_id,
        thread_key: "",
        sender,
        recipient: &state.address,
        direction: "inbound",
        subject,
        references,
        state: record_state,
        reason: Some(reason),
        uidvalidity: Some(uidvalidity),
        uid: Some(uid),
    };
    state::record_message(ingress, &record).map_err(|_| PollError::Transient)
}

async fn handle_message(
    connection: &Connection,
    ingress: &Ingress,
    imap: &mut ImapClient,
    state: &mut MailboxState,
    uid: i64,
    header_bytes: &[u8],
) -> Result<Outcome, PollError> {
    let settings = &connection.settings;
    let fallback = fallback_id(&state.mailbox, header_bytes);
    let headers = match mime::Headers::parse(header_bytes) {
        Ok(headers) => headers,
        Err(_) => {
            record_local(
                ingress,
                state,
                &event_id(&state.mailbox, &fallback),
                &fallback,
                "",
                "",
                &[],
                "denied",
                "malformed_header",
                state.uidvalidity,
                uid,
            )?;
            return Ok(Outcome::Denied);
        }
    };
    let Some(sender) = headers.first("from").and_then(mime::parse_single_mailbox) else {
        record_local(
            ingress,
            state,
            &event_id(&state.mailbox, &fallback),
            &fallback,
            "",
            headers.first("subject").unwrap_or_default(),
            &[],
            "denied",
            "invalid_from",
            state.uidvalidity,
            uid,
        )?;
        return Ok(Outcome::Denied);
    };
    let subject = headers
        .first("subject")
        .map(sanitize_subject)
        .unwrap_or_default();
    if let Some(reason) = mime::filter_reason(&headers, &state.address) {
        record_local(
            ingress,
            state,
            &event_id(&state.mailbox, &fallback),
            &fallback,
            &sender,
            &subject,
            &[],
            "filtered",
            reason,
            state.uidvalidity,
            uid,
        )?;
        return Ok(Outcome::Filtered);
    }
    if !mime::authenticate(
        &headers,
        &sender,
        settings.authserv_id.as_deref(),
        settings.trust_authserv,
    ) {
        record_local(
            ingress,
            state,
            &event_id(&state.mailbox, &fallback),
            &fallback,
            &sender,
            &subject,
            &[],
            "denied",
            "unauthenticated_sender",
            state.uidvalidity,
            uid,
        )?;
        return Ok(Outcome::Denied);
    }
    let header_message_id = headers
        .first("message-id")
        .and_then(mime::normalize_message_id)
        .unwrap_or_else(|| fallback.clone());
    let header_lookup = lookup_candidates(&headers);
    let header_refs = reference_chain(&headers);
    if !settings.access.users.contains(&sender) {
        let related = state::find_related_thread(ingress, &sender, &header_lookup)
            .map_err(|_| PollError::Transient)?;
        let (thread_key_value, _root_id) = match &related {
            Some(thread) => (thread.thread_key.clone(), thread.root_message_id.clone()),
            None => (
                thread_key(&state.mailbox, &sender, &header_message_id),
                header_message_id.clone(),
            ),
        };
        let id = event_id(&state.mailbox, &header_message_id);
        let room = Room {
            kind: RoomKind::Direct,
            chat: sender.clone(),
            thread: Some(thread_key_value.clone()),
        };
        let event = InboundEvent {
            id: id.clone(),
            room,
            sender: Sender {
                id: sender.clone(),
                roles: Default::default(),
            },
            reply_anchor: Some(header_message_id.clone()),
            mentioned: true,
            body: InboundBody::Message(Message::text("")),
        };
        let result = ingress.submit(vec![event], None).await;
        let receipt = match result {
            Ok(result) => result.receipts.into_iter().next(),
            Err(GatewayError::StaleConnection) => return Err(PollError::Stopped),
            Err(_) => return Err(PollError::Transient),
        };
        let state_name = match receipt.as_ref().map(|receipt| receipt.disposition) {
            Some(mercury_gateway_core::messaging::Disposition::Forbidden) => "forbidden",
            Some(mercury_gateway_core::messaging::Disposition::Invalid) => "invalid",
            _ => "refused",
        };
        let record = MessageRecord {
            event_id: &id,
            message_id: &header_message_id,
            thread_key: &thread_key_value,
            sender: &sender,
            recipient: &state.address,
            direction: "inbound",
            subject: &subject,
            references: &header_refs,
            state: state_name,
            reason: Some("unauthorized_sender"),
            uidvalidity: Some(state.uidvalidity),
            uid: Some(uid),
        };
        state::record_message(ingress, &record).map_err(|_| PollError::Transient)?;
        return Ok(Outcome::Denied);
    }

    let Some(raw) = imap.fetch_body(uid).await? else {
        if state.pending_reconcile {
            let _ = ingress.report_gap();
        }
        record_local(
            ingress,
            state,
            &event_id(&state.mailbox, &header_message_id),
            &header_message_id,
            &sender,
            &subject,
            &header_refs,
            "denied",
            "expunged",
            state.uidvalidity,
            uid,
        )?;
        return Ok(Outcome::Denied);
    };
    let (full_headers, parsed) =
        match verified_mail(settings, &state.address, &headers, &sender, &raw) {
            Ok(mail) => mail,
            Err(reason) => {
                record_local(
                    ingress,
                    state,
                    &event_id(&state.mailbox, &header_message_id),
                    &header_message_id,
                    &sender,
                    &subject,
                    &header_refs,
                    "denied",
                    reason,
                    state.uidvalidity,
                    uid,
                )?;
                return Ok(Outcome::Denied);
            }
        };
    submit_mail(
        ingress,
        state,
        uid,
        sender,
        subject,
        full_headers,
        raw,
        parsed,
        settings.max_attachment_bytes,
    )
    .await
}

fn verified_mail(
    settings: &crate::Settings,
    address: &str,
    headers: &mime::Headers,
    sender: &str,
    raw: &[u8],
) -> Result<(mime::Headers, mime::ParsedMail), &'static str> {
    if raw.len() > settings.max_message_bytes {
        return Err("message_too_large");
    }
    let (section, _) = mime::split_message(raw).map_err(|_| "malformed_header")?;
    let full_headers = mime::Headers::parse(section).map_err(|_| "malformed_header")?;
    if !mime::authenticate(
        &full_headers,
        sender,
        settings.authserv_id.as_deref(),
        settings.trust_authserv,
    ) || mime::filter_reason(&full_headers, address).is_some()
        || full_headers
            .first("from")
            .and_then(mime::parse_single_mailbox)
            .as_deref()
            != Some(sender)
        || full_headers
            .first("message-id")
            .and_then(mime::normalize_message_id)
            .as_deref()
            != headers
                .first("message-id")
                .and_then(mime::normalize_message_id)
                .as_deref()
    {
        return Err("header_mismatch");
    }
    let limits = MimeLimits {
        max_message_bytes: settings.max_message_bytes,
        max_attachment_bytes: settings.max_attachment_bytes,
        max_parts: 32,
        max_depth: 8,
        skip_attachments: settings.skip_attachments,
    };
    let parsed = mime::parse_mail(raw, &limits).map_err(|error| mime_reason(&error))?;
    Ok((full_headers, parsed))
}

async fn stage_files(
    ingress: &Ingress,
    source: MediaSource,
    attachments: Vec<mime::ParsedAttachment>,
    max_attachment_bytes: usize,
) -> Result<Vec<mercury_gateway_core::messaging::AttachmentRef>, GatewayError> {
    let mut refs_out = Vec::new();
    for attachment in attachments.into_iter().take(MAX_ATTACHMENTS) {
        let digest = ring::digest::digest(&ring::digest::SHA256, &attachment.bytes);
        let mut sha256 = [0u8; 32];
        sha256.copy_from_slice(digest.as_ref());
        let grant = ingress
            .authorize_adapter_media(
                source.clone(),
                AttachmentManifest {
                    name: attachment.name.clone(),
                    size: Some(attachment.bytes.len()),
                    sha256: Some(sha256),
                },
                MediaPurpose::Attachment,
                MEDIA_LIFETIME,
                max_attachment_bytes,
            )
            .await?;
        let data = attachment.bytes;
        refs_out.push(
            ingress
                .stage_attachment(grant, || async move { Ok(std::io::Cursor::new(data)) })
                .await?,
        );
    }
    Ok(refs_out)
}

async fn submit_event(
    ingress: &Ingress,
    event: InboundEvent,
) -> Result<(bool, &'static str), PollError> {
    let result = ingress.submit(vec![event], None).await;
    let receipt = match result {
        Ok(result) => result.receipts.into_iter().next(),
        Err(GatewayError::StaleConnection) => return Err(PollError::Stopped),
        Err(_) => return Err(PollError::Transient),
    };
    let disposition = receipt
        .as_ref()
        .map(|receipt| receipt.disposition)
        .unwrap_or(mercury_gateway_core::messaging::Disposition::Invalid);
    let accepted = matches!(
        disposition,
        mercury_gateway_core::messaging::Disposition::Accepted
    );
    let state_name = match disposition {
        mercury_gateway_core::messaging::Disposition::Accepted => "accepted",
        mercury_gateway_core::messaging::Disposition::Forbidden => "forbidden",
        mercury_gateway_core::messaging::Disposition::Invalid => "invalid",
        _ => "refused",
    };
    Ok((accepted, state_name))
}

fn append_reference(chain: &mut Vec<String>, id: &str) {
    if !chain.iter().any(|item| item == id) {
        chain.push(id.to_owned());
    }
    let skip = chain.len().saturating_sub(24);
    chain.drain(..skip);
}

async fn submit_mail(
    ingress: &Ingress,
    state: &mut MailboxState,
    uid: i64,
    sender: String,
    subject: String,
    full_headers: mime::Headers,
    raw: Vec<u8>,
    parsed: mime::ParsedMail,
    max_attachment_bytes: usize,
) -> Result<Outcome, PollError> {
    let correlation_id = full_headers
        .first("message-id")
        .and_then(mime::normalize_message_id)
        .unwrap_or_else(|| {
            let digest = mime::sha256_hex(&[state.mailbox.as_bytes(), b"\0", &raw]);
            format!("local-{}", &digest[..32])
        });
    let id = event_id(&state.mailbox, &correlation_id);
    let lookup = lookup_candidates(&full_headers);
    let refs = reference_chain(&full_headers);
    let related =
        state::find_related_thread(ingress, &sender, &lookup).map_err(|_| PollError::Transient)?;
    let (thread_key_value, root_message_id, thread_subject, thread_references) = match &related {
        Some(thread) => (
            thread.thread_key.clone(),
            thread.root_message_id.clone(),
            if thread.subject.trim().is_empty() {
                subject.clone()
            } else {
                thread.subject.clone()
            },
            thread.references.clone(),
        ),
        None => (
            thread_key(&state.mailbox, &sender, &correlation_id),
            correlation_id.clone(),
            subject.clone(),
            Vec::new(),
        ),
    };
    let room = Room {
        kind: RoomKind::Direct,
        chat: sender.clone(),
        thread: Some(thread_key_value.clone()),
    };
    let sender_identity = Sender {
        id: sender.clone(),
        roles: Default::default(),
    };
    let trimmed = parsed.text.trim();
    let (body, is_message) = build_body(
        ingress,
        &room,
        &sender_identity,
        &sender,
        &thread_key_value,
        &correlation_id,
        &subject,
        &lookup,
        &refs,
        trimmed,
    )
    .await?;
    let text_len = match &body {
        InboundBody::Message(message) => message.text.len(),
        _ => 0,
    };
    if text_len > mime::MAX_TEXT
        || (trimmed.is_empty() && parsed.attachments.is_empty() && is_message)
    {
        record_local(
            ingress,
            state,
            &id,
            &correlation_id,
            &sender,
            &subject,
            &refs,
            "denied",
            if text_len > mime::MAX_TEXT {
                "message_too_large"
            } else {
                "empty_message"
            },
            state.uidvalidity,
            uid,
        )?;
        return Ok(Outcome::Denied);
    }
    let mut event = InboundEvent {
        id: id.clone(),
        room: room.clone(),
        sender: sender_identity,
        reply_anchor: Some(correlation_id.clone()),
        mentioned: true,
        body,
    };
    if is_message && !parsed.attachments.is_empty() {
        let refs_out = match stage_files(
            ingress,
            MediaSource::from(&event),
            parsed.attachments,
            max_attachment_bytes,
        )
        .await
        {
            Ok(files) => files,
            Err(GatewayError::StaleConnection) => return Err(PollError::Stopped),
            Err(GatewayError::TemporarilyUnavailable) => return Err(PollError::Transient),
            Err(_) => {
                record_local(
                    ingress,
                    state,
                    &id,
                    &correlation_id,
                    &sender,
                    &subject,
                    &refs,
                    "denied",
                    "attachment_rejected",
                    state.uidvalidity,
                    uid,
                )?;
                return Ok(Outcome::Denied);
            }
        };
        if let InboundBody::Message(message) = &mut event.body {
            message.attachments = refs_out;
        }
    }
    let is_control_response = matches!(event.body, InboundBody::Control(Control::Respond { .. }));
    let (accepted, state_name) = submit_event(ingress, event).await?;
    let mut chain = thread_references;
    if accepted {
        append_reference(&mut chain, &correlation_id);
        let thread = ThreadState {
            thread_key: thread_key_value.clone(),
            sender: sender.clone(),
            root_message_id,
            last_message_id: correlation_id.clone(),
            subject: thread_subject.clone(),
            references: chain.clone(),
        };
        state::save_thread(ingress, &thread).map_err(|_| PollError::Transient)?;
        if is_control_response {
            let _ = state::clear_prompt(ingress, &sender, &thread_key_value);
        }
    }
    let record = MessageRecord {
        event_id: &id,
        message_id: &correlation_id,
        thread_key: &thread_key_value,
        sender: &sender,
        recipient: &state.address,
        direction: "inbound",
        subject: &thread_subject,
        references: &chain,
        state: state_name,
        reason: None,
        uidvalidity: Some(state.uidvalidity),
        uid: Some(uid),
    };
    state::record_message(ingress, &record).map_err(|_| PollError::Transient)?;
    if accepted {
        Ok(Outcome::Processed)
    } else {
        Ok(Outcome::Denied)
    }
}

fn sanitize_subject(value: &str) -> String {
    let cleaned: String = value
        .chars()
        .map(|ch| if ch.is_control() { ' ' } else { ch })
        .collect();
    let trimmed = cleaned.trim();
    if trimmed.chars().count() > 200 {
        let mut out: String = trimmed.chars().take(199).collect();
        out.push('…');
        out
    } else {
        trimmed.to_owned()
    }
}

fn message_id_tokens(value: &str) -> Vec<String> {
    value
        .split(|ch: char| ch.is_whitespace() || ch == ',')
        .filter_map(mime::normalize_message_id)
        .collect()
}

fn lookup_candidates(headers: &mime::Headers) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(value) = headers.first("in-reply-to") {
        for id in message_id_tokens(value) {
            if !out.contains(&id) {
                out.push(id);
            }
        }
    }
    if let Some(value) = headers.first("references") {
        let mut tokens = message_id_tokens(value);
        tokens.reverse();
        for id in tokens {
            if !out.contains(&id) {
                out.push(id);
            }
        }
    }
    out
}

fn reference_chain(headers: &mime::Headers) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(value) = headers.first("references") {
        for id in message_id_tokens(value) {
            if !out.contains(&id) {
                out.push(id);
            }
        }
    }
    if let Some(value) = headers.first("in-reply-to") {
        for id in message_id_tokens(value) {
            if !out.contains(&id) {
                out.push(id);
            }
        }
    }
    if out.len() > 24 {
        let skip = out.len() - 24;
        out.drain(..skip);
    }
    out
}

#[allow(clippy::too_many_arguments)]
async fn build_body(
    ingress: &Ingress,
    room: &Room,
    sender_identity: &Sender,
    sender: &str,
    thread_key_value: &str,
    correlation_id: &str,
    subject: &str,
    lookup: &[String],
    refs: &[String],
    trimmed: &str,
) -> Result<(InboundBody, bool), PollError> {
    if trimmed.eq_ignore_ascii_case("/stop") {
        let execution = ingress
            .active_execution(room, sender_identity)
            .await
            .map_err(|_| PollError::Transient)?;
        if let Some(execution_generation) = execution {
            return Ok((
                InboundBody::Control(Control::Interrupt {
                    execution_generation,
                }),
                false,
            ));
        }
    }
    if let Some((action_id, kind)) =
        state::load_prompt(ingress, sender, thread_key_value).map_err(|_| PollError::Transient)?
        && let Some(response) = prompt_response(&kind, trimmed)
    {
        return Ok((
            InboundBody::Control(Control::Respond {
                action_id,
                response,
            }),
            false,
        ));
    }
    if let Some(command) = parse_command(trimmed) {
        return Ok((command, false));
    }
    let context = !subject.is_empty() || !lookup.is_empty() || !refs.is_empty();
    let mut text = String::new();
    if context {
        text.push_str("[Email]\n");
        if !subject.is_empty() {
            text.push_str(&format!("Subject: {subject}\n"));
        }
        text.push_str(&format!("From: {sender}\nMessage-ID: {correlation_id}\n"));
        if !refs.is_empty() {
            text.push_str(&format!("References: {}\n", refs.join(" ")));
        }
        if !lookup.is_empty() {
            text.push_str(&format!("In-Reply-To: {}\n", lookup.join(" ")));
        }
        text.push('\n');
    }
    text.push_str(trimmed);
    Ok((InboundBody::Message(Message::text(text)), true))
}

fn prompt_response(kind: &str, text: &str) -> Option<Response> {
    let lower = text.trim().to_ascii_lowercase();
    match lower.as_str() {
        "approve" | "approve once" | "once" | "yes" => return Some(Response::Approve),
        "approve session" | "approve for session" => return Some(Response::ApproveForSession),
        "approve persistent" | "approve persistently" => {
            return Some(Response::ApprovePersistently);
        }
        "deny" | "no" | "reject" => return Some(Response::Deny),
        _ => {}
    }
    if lower.starts_with("clarify ") {
        let answer = text
            .trim()
            .get("clarify ".len()..)
            .unwrap_or_default()
            .trim();
        if !answer.is_empty() {
            return Some(Response::Clarify(answer.to_owned()));
        }
    }
    if kind == "clarification" && !text.trim().is_empty() && !text.trim().starts_with('/') {
        return Some(Response::Clarify(text.trim().to_owned()));
    }
    None
}

fn parse_command(text: &str) -> Option<InboundBody> {
    let mut words = text.strip_prefix('/')?.splitn(2, char::is_whitespace);
    let name = words.next()?.to_ascii_lowercase();
    let argument = words.next().unwrap_or_default().trim();
    let command = match name.as_str() {
        "status" => Command::Status,
        "queue" => Command::Queue,
        "history" => Command::History,
        "cpa" => Command::Cpa {
            args: argument.into(),
            private: false,
        },
        "new" | "reset" => Command::Reset,
        "model" => Command::ChannelModel {
            args: argument.to_owned(),
        },
        "sethome" => Command::SetHome,
        "bg" if !argument.is_empty() => Command::Background {
            text: argument.to_owned(),
        },
        "skill" => {
            let (skill, input) = argument.split_once(char::is_whitespace)?;
            Command::UseSkill {
                skill: skill.to_owned(),
                input: input.trim().to_owned(),
            }
        }
        "mute" => Command::Mute {
            change: MuteChange::parse(argument),
        },
        "voice" => Command::SpokenReplies {
            change: match argument {
                "on" => SpokenReplyChange::Set(SpokenReplyMode::Always),
                "off" => SpokenReplyChange::Set(SpokenReplyMode::Off),
                "notes" => SpokenReplyChange::Set(SpokenReplyMode::VoiceNotes),
                "toggle" => SpokenReplyChange::Toggle,
                _ => SpokenReplyChange::Status,
            },
        },
        _ => return None,
    };
    Some(InboundBody::Command(command))
}
