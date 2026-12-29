use crate::cli::{CliError, valid_id};
use crate::media;
use crate::nostr::{self, Event};
use crate::{Connection, TransportMode, connection_failure, lock};
use futures_util::{SinkExt, StreamExt};
use mercury_gateway_core::messaging::runtime::now;
use mercury_gateway_core::messaging::{
    Advance, ConnectionFailure, GatewayError, InboundBody, InboundEvent, Ingress, MediaSource,
    Message, Room, RoomKind, Sender,
};
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;
use std::time::Duration;
use tokio::net::TcpStream;
use tokio::time::timeout;
use tokio_tungstenite::{
    MaybeTlsStream, WebSocketStream, connect_async_with_config,
    tungstenite::{Message as Frame, protocol::WebSocketConfig},
};
use tokio_util::sync::CancellationToken;

type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;

const FRAME_LIMIT: usize = 2_000_000;
const MAX_BOUNDARY_IDS: usize = 500;
const RECONNECT_MIN: Duration = Duration::from_millis(250);
const RECONNECT_MAX: Duration = Duration::from_secs(5);
const AUTH_TIMEOUT: Duration = Duration::from_secs(10);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_CHALLENGE: usize = 1024;

pub(crate) const TABLE: &str = "
CREATE TABLE IF NOT EXISTS messaging_buzz_events (
    connection TEXT NOT NULL,
    event TEXT NOT NULL,
    channel TEXT NOT NULL,
    author TEXT NOT NULL,
    thread TEXT,
    created_at INTEGER NOT NULL,
    PRIMARY KEY(connection, event)
);
CREATE INDEX IF NOT EXISTS messaging_buzz_events_channel
    ON messaging_buzz_events(connection, channel, created_at);
";

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct Cursor {
    ts: i64,
    #[serde(default)]
    ids: Vec<String>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct Conversation {
    id: String,
    kind: RoomKind,
}

struct Session {
    socket: Socket,
    subscriptions: HashMap<String, String>,
    membership_sub: String,
    next_sub: usize,
    membership_since: i64,
}

struct Topology {
    root: Option<String>,
    parent: Option<String>,
    conflicted: bool,
}

pub(crate) fn now_seconds() -> i64 {
    now() / 1000
}

fn stream_name(id: &str) -> String {
    format!("buzz:{id}")
}

fn gateway_failure(error: GatewayError) -> ConnectionFailure {
    match error {
        GatewayError::StaleConnection => ConnectionFailure::Stopped,
        GatewayError::TemporarilyUnavailable | GatewayError::CheckpointChanged => {
            ConnectionFailure::Retryable
        }
        _ => ConnectionFailure::Configuration,
    }
}

fn parse_cursor(raw: &str) -> Result<Cursor, ConnectionFailure> {
    let cursor: Cursor = serde_json::from_str(raw).map_err(|_| ConnectionFailure::Configuration)?;
    if cursor.ts < 0
        || cursor.ids.len() > MAX_BOUNDARY_IDS
        || cursor.ids.iter().any(|id| !nostr::valid_hex(id, 64))
    {
        return Err(ConnectionFailure::Configuration);
    }
    Ok(cursor)
}

fn serialize_cursor(cursor: &Cursor) -> Result<String, ConnectionFailure> {
    let raw = serde_json::to_string(cursor).map_err(|_| ConnectionFailure::Configuration)?;
    if raw.len() > 60_000 {
        return Err(ConnectionFailure::Configuration);
    }
    Ok(raw)
}

impl Cursor {
    fn contains(&self, event: &Event) -> bool {
        event.created_at < self.ts || (event.created_at == self.ts && self.ids.contains(&event.id))
    }
}

#[test]
fn cursor_accepts_unseen_ids_in_the_same_second() {
    let cursor = Cursor {
        ts: 9,
        ids: vec!["a".repeat(64)],
    };
    let event = |id: &str, created_at| Event {
        id: id.repeat(64),
        created_at,
        pubkey: String::new(),
        kind: nostr::CHAT_KIND,
        tags: Vec::new(),
        content: String::new(),
        sig: String::new(),
    };
    assert!(cursor.contains(&event("c", 8)));
    assert!(cursor.contains(&event("a", 9)));
    assert!(!cursor.contains(&event("b", 9)));
    assert!(!cursor.contains(&event("d", 10)));
    let (updated, raw) = advance_cursor(&cursor, &event("b", 9));
    assert!(updated.contains(&event("a", 9)));
    assert!(parse_cursor(&raw).unwrap().contains(&event("b", 9)));
}

fn advance_cursor(previous: &Cursor, event: &Event) -> (Cursor, String) {
    let mut next = previous.clone();
    if event.created_at > next.ts {
        next.ts = event.created_at;
        next.ids.clear();
        next.ids.push(event.id.clone());
    } else if event.created_at == next.ts && !next.ids.contains(&event.id) {
        next.ids.push(event.id.clone());
        if next.ids.len() > MAX_BOUNDARY_IDS {
            let remove = next.ids.len() - MAX_BOUNDARY_IDS;
            next.ids.drain(..remove);
        }
    }
    let raw = serde_json::to_string(&next).unwrap_or_else(|_| "{}".into());
    (next, raw)
}

fn update_status_fields(connection: &Connection, ready: Option<bool>, transport: Option<&str>) {
    let membership = lock(&connection.membership);
    let channels: Vec<String> = membership
        .channels
        .difference(&membership.revoked)
        .cloned()
        .collect();
    let dms: Vec<String> = membership
        .dms
        .difference(&membership.revoked)
        .cloned()
        .collect();
    drop(membership);
    if let Some(status) = lock(&connection.status).as_object_mut() {
        if let Some(ready) = ready {
            status.insert("ready".into(), json!(ready));
        }
        if let Some(transport) = transport {
            status.insert("transport".into(), json!(transport));
        }
        status.insert("channels".into(), json!(channels));
        status.insert("dms".into(), json!(dms));
    }
}

pub(crate) fn update_status_conversations(connection: &Connection) {
    update_status_fields(connection, None, None);
}

fn set_ready(connection: &Connection, ready: bool, transport: &str) {
    update_status_fields(connection, Some(ready), Some(transport));
}

fn report_ready(connection: &Connection, ingress: &Ingress, ready: bool, transport: &str) -> bool {
    set_ready(connection, ready, transport);
    ingress.report_transport_ready(ready).is_ok()
}

fn revoke(connection: &Connection, chat: &str) {
    let mut membership = lock(&connection.membership);
    membership.revoked.insert(chat.to_owned());
    drop(membership);
    update_status_conversations(connection);
}

fn eligible_conversations(connection: &Connection) -> Vec<Conversation> {
    let membership = lock(&connection.membership);
    let mut conversations = Vec::new();
    for channel in &membership.channels {
        if !membership.dms.contains(channel) && !membership.revoked.contains(channel) {
            conversations.push(Conversation {
                id: channel.clone(),
                kind: RoomKind::Group,
            });
        }
    }
    for dm in &membership.dms {
        if !membership.revoked.contains(dm) {
            conversations.push(Conversation {
                id: dm.clone(),
                kind: RoomKind::Direct,
            });
        }
    }
    conversations
        .sort_by(|left, right| (&left.id, left.kind as u8).cmp(&(&right.id, right.kind as u8)));
    conversations
}

async fn refresh(
    connection: &Connection,
    ingress: &Ingress,
    cancel: &CancellationToken,
    seed: bool,
) -> Result<Vec<Conversation>, ConnectionFailure> {
    let channels = connection
        .cli
        .channels_list(cancel)
        .await
        .map_err(connection_failure)?;
    let dms = connection
        .cli
        .dms_list(cancel)
        .await
        .map_err(connection_failure)?;
    let joined: BTreeSet<String> = channels
        .into_iter()
        .filter(|channel| !channel.archived && valid_id(&channel.channel_id))
        .map(|channel| channel.channel_id)
        .collect();
    let watched: BTreeSet<String> = if connection.settings.channels.is_empty() {
        joined
    } else {
        connection
            .settings
            .channels
            .iter()
            .filter(|channel| joined.contains(*channel))
            .cloned()
            .collect()
    };
    let direct: BTreeSet<String> = dms
        .into_iter()
        .map(|dm| dm.dm_id)
        .filter(|dm| valid_id(dm))
        .collect();
    {
        let mut membership = lock(&connection.membership);
        let old_channels = membership.channels.clone();
        let old_dms = membership.dms.clone();
        let removed: BTreeSet<String> = old_channels
            .difference(&watched)
            .chain(old_dms.difference(&direct))
            .cloned()
            .collect();
        let added: BTreeSet<String> = watched
            .difference(&old_channels)
            .chain(direct.difference(&old_dms))
            .cloned()
            .collect();
        for id in &removed {
            membership.revoked.insert(id.clone());
        }
        for id in &added {
            membership.revoked.remove(id);
        }
        membership.channels = watched;
        membership.dms = direct;
    }
    update_status_conversations(connection);
    let conversations = eligible_conversations(connection);
    if seed {
        for conversation in &conversations {
            ensure_cursor(connection, ingress, conversation, cancel).await?;
        }
    }
    Ok(conversations)
}

// Filter before computing the high-water mark, including on initial attachment.
pub(crate) fn verified_events(values: Vec<Value>, conversation: &str) -> Vec<Event> {
    values
        .iter()
        .filter_map(Event::parse)
        .filter(|event| event.tag("h") == Some(conversation) && event.verify().is_ok())
        .collect()
}

async fn ensure_cursor(
    connection: &Connection,
    ingress: &Ingress,
    conversation: &Conversation,
    cancel: &CancellationToken,
) -> Result<(Cursor, String), ConnectionFailure> {
    let stream = stream_name(&conversation.id);
    if let Some(raw) = ingress
        .checkpoint(stream.clone())
        .await
        .map_err(gateway_failure)?
    {
        return Ok((parse_cursor(&raw)?, raw));
    }
    let values = connection
        .cli
        .messages_get(
            &conversation.id,
            connection.settings.fetch_limit,
            None,
            cancel,
        )
        .await
        .map_err(connection_failure)?;
    let events = verified_events(values, &conversation.id);
    for event in &events {
        let _ = remember_event_row(
            ingress,
            &event.id,
            &conversation.id,
            &event.pubkey,
            None,
            event.created_at,
        );
    }
    let ts = events
        .iter()
        .map(|event| event.created_at)
        .max()
        .unwrap_or_else(now_seconds);
    let ids: Vec<String> = events
        .iter()
        .filter(|event| event.created_at == ts)
        .map(|event| event.id.clone())
        .take(MAX_BOUNDARY_IDS)
        .collect();
    let cursor = Cursor { ts, ids };
    let raw = serialize_cursor(&cursor)?;
    ingress
        .submit(
            Vec::new(),
            Some(Advance {
                stream,
                previous: None,
                checkpoint: raw.clone(),
            }),
        )
        .await
        .map_err(gateway_failure)?;
    Ok((cursor, raw))
}

fn remember_event_row(
    ingress: &Ingress,
    event: &str,
    channel: &str,
    author: &str,
    thread: Option<&str>,
    created_at: i64,
) -> anyhow::Result<()> {
    let connection = ingress.connection_name().to_owned();
    ingress.storage().write(|tx| {
        tx.execute(
            "INSERT INTO messaging_buzz_events (connection,event,channel,author,thread,created_at)
             VALUES (?1,?2,?3,?4,?5,?6)
             ON CONFLICT(connection,event) DO UPDATE SET
                channel=excluded.channel, author=excluded.author,
                thread=excluded.thread, created_at=excluded.created_at",
            params![connection, event, channel, author, thread, created_at],
        )?;
        tx.execute(
            "DELETE FROM messaging_buzz_events
             WHERE connection = ?1 AND event NOT IN (
                SELECT event FROM messaging_buzz_events
                WHERE connection = ?1 ORDER BY created_at DESC, event DESC LIMIT 2000
             )",
            params![connection],
        )?;
        Ok(())
    })
}

fn remember_event(
    ingress: &Ingress,
    event: &Event,
    channel: &str,
    thread: Option<&str>,
) -> Result<(), ConnectionFailure> {
    remember_event_row(
        ingress,
        &event.id,
        channel,
        &event.pubkey,
        thread,
        event.created_at,
    )
    .map_err(|_| ConnectionFailure::Retryable)
}

pub(crate) fn remember_sent(
    ingress: &Ingress,
    connection: &Connection,
    room: &Room,
    event_id: &str,
) {
    let _ = remember_event_row(
        ingress,
        event_id,
        &room.chat,
        &connection.pubkey,
        room.thread.as_deref(),
        now_seconds(),
    );
}

fn event_author(ingress: &Ingress, connection: &Connection, event_id: &str) -> Option<String> {
    let connection_id = ingress.connection_name().to_owned();
    let event_id = event_id.to_owned();
    let _ = connection;
    ingress
        .storage()
        .read(|db| {
            Ok(db
                .query_row(
                    "SELECT author FROM messaging_buzz_events WHERE connection = ?1 AND event = ?2",
                    params![connection_id, event_id],
                    |row| row.get::<_, String>(0),
                )
                .optional()?)
        })
        .ok()
        .flatten()
}

fn extract_topology(event: &Event) -> Topology {
    let mut roots = BTreeSet::new();
    let mut replies = BTreeSet::new();
    let mut positional = Vec::new();
    for tag in event.tags_named("e") {
        let Some(target) = tag
            .get(1)
            .map(String::as_str)
            .filter(|target| nostr::valid_hex(target, 64))
        else {
            continue;
        };
        let target = target.to_ascii_lowercase();
        let marker = tag
            .get(3)
            .map(|marker| marker.to_ascii_lowercase())
            .unwrap_or_default();
        match marker.as_str() {
            "root" => {
                roots.insert(target);
            }
            "reply" => {
                replies.insert(target);
            }
            "" => positional.push(target),
            _ => {}
        }
    }
    let conflicted = roots.len() > 1 || replies.len() > 1;
    let parent = if replies.len() == 1 {
        replies.iter().next().cloned()
    } else {
        positional.last().cloned()
    };
    let root = if roots.len() == 1 {
        roots.iter().next().cloned()
    } else if replies.len() == 1 {
        replies.iter().next().cloned()
    } else {
        positional.last().cloned()
    };
    Topology {
        root,
        parent,
        conflicted,
    }
}

fn build_room(
    conversation: &Conversation,
    event: &Event,
    topology: &Topology,
) -> (Room, Option<String>) {
    if conversation.kind == RoomKind::Direct {
        return (
            Room {
                kind: RoomKind::Direct,
                chat: conversation.id.clone(),
                thread: None,
            },
            None,
        );
    }
    let thread = if topology.conflicted || event.kind == nostr::FORUM_POST_KIND {
        Some(event.id.clone())
    } else if event.kind == nostr::FORUM_COMMENT_KIND {
        Some(
            topology
                .root
                .clone()
                .or_else(|| topology.parent.clone())
                .unwrap_or_else(|| event.id.clone()),
        )
    } else {
        topology.root.clone().or_else(|| topology.parent.clone())
    };
    (
        Room {
            kind: RoomKind::Group,
            chat: conversation.id.clone(),
            thread: thread.clone(),
        },
        thread,
    )
}

fn contains_pubkey(text: &str, pubkey: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    let pubkey = pubkey.to_ascii_lowercase();
    let mut start = 0;
    while let Some(index) = lower[start..].find(&pubkey) {
        let at = start + index;
        let before = lower[..at].chars().next_back();
        let after = lower[at + pubkey.len()..].chars().next();
        let boundary = |character: Option<char>| {
            character.is_none_or(|character| !character.is_ascii_alphanumeric())
        };
        if boundary(before) && boundary(after) {
            return true;
        }
        start = at + 1;
    }
    false
}

fn contains_mention_name(text: &str, display_name: &str) -> bool {
    let display_name = display_name.trim();
    if display_name.is_empty() {
        return false;
    }
    let lower = text.to_ascii_lowercase();
    let needle = format!("@{}", display_name.to_ascii_lowercase());
    let mut start = 0;
    while let Some(index) = lower[start..].find(&needle) {
        let at = start + index;
        let before = lower[..at].chars().next_back();
        let after = lower[at + needle.len()..].chars().next();
        let before_ok = before.is_none_or(|character| {
            !character.is_alphanumeric() && character != '_' && character != '@'
        });
        let after_ok = after.is_none_or(|character| {
            character.is_whitespace()
                || matches!(
                    character,
                    ',' | ';' | '.' | '!' | '?' | ':' | ')' | ']' | '}'
                )
        });
        if before_ok && after_ok {
            return true;
        }
        start = at + 1;
    }
    false
}

fn addressed(
    connection: &Connection,
    ingress: &Ingress,
    event: &Event,
    parent: Option<&str>,
    root: Option<&str>,
) -> bool {
    let pubkey = connection.pubkey.as_str();
    if event.tags_named("p").any(|tag| {
        tag.get(1)
            .is_some_and(|value| value.eq_ignore_ascii_case(pubkey))
    }) {
        return true;
    }
    if contains_pubkey(&event.content, pubkey) {
        return true;
    }
    if let Some(npub) = nostr::npub(pubkey)
        && contains_pubkey(&event.content, &npub)
    {
        return true;
    }
    if contains_mention_name(&event.content, &connection.display_name) {
        return true;
    }
    for candidate in [parent, root].into_iter().flatten() {
        if event_author(ingress, connection, candidate).as_deref() == Some(pubkey) {
            return true;
        }
    }
    false
}

fn strip_leading_mention(content: &str, connection: &Connection) -> String {
    let text = content.trim();
    let mut candidates = vec![format!("@{}", connection.display_name)];
    candidates.push(connection.pubkey.clone());
    if let Some(npub) = nostr::npub(&connection.pubkey) {
        candidates.push(format!("@{npub}"));
        candidates.push(npub);
    }
    for candidate in candidates {
        if candidate.is_empty() || text.len() < candidate.len() {
            continue;
        }
        if text[..candidate.len()].eq_ignore_ascii_case(&candidate) {
            let rest = &text[candidate.len()..];
            if rest.chars().next().is_none_or(|character| {
                !character.is_alphanumeric() && character != '_' && character != '-'
            }) {
                return rest
                    .trim_start_matches(|character: char| {
                        character.is_whitespace() || character == ':' || character == ','
                    })
                    .to_owned();
            }
        }
    }
    text.to_owned()
}

async fn advance_without(
    ingress: &Ingress,
    stream: &str,
    cursor: &mut Cursor,
    current_raw: &mut Option<String>,
    event: &Event,
) -> Result<(), ConnectionFailure> {
    let (next_cursor, next_raw) = advance_cursor(cursor, event);
    let advance = Advance {
        stream: stream.to_owned(),
        previous: current_raw.clone(),
        checkpoint: next_raw.clone(),
    };
    match ingress.submit(Vec::new(), Some(advance)).await {
        Ok(_) => {
            *cursor = next_cursor;
            *current_raw = Some(next_raw);
            Ok(())
        }
        Err(GatewayError::StaleConnection) => Err(ConnectionFailure::Stopped),
        Err(GatewayError::TemporarilyUnavailable | GatewayError::CheckpointChanged) => {
            Err(ConnectionFailure::Retryable)
        }
        Err(_) => Ok(()),
    }
}

fn mentions_bot(
    connection: &Connection,
    ingress: &Ingress,
    conversation: &Conversation,
    event: &Event,
    topology: &Topology,
) -> bool {
    conversation.kind == RoomKind::Direct
        || !connection.settings.require_mention
        || connection
            .settings
            .access
            .rooms
            .get(&conversation.id)
            .is_some_and(|policy| !policy.mention_required)
        || addressed(
            connection,
            ingress,
            event,
            topology.parent.as_deref(),
            topology.root.as_deref(),
        )
}

async fn process_events(
    connection: &Connection,
    ingress: &Ingress,
    conversation: &Conversation,
    values: Vec<Value>,
    cancel: &CancellationToken,
) -> Result<(), ConnectionFailure> {
    let stream = stream_name(&conversation.id);
    let (mut cursor, raw) = ensure_cursor(connection, ingress, conversation, cancel).await?;
    let mut current_raw = Some(raw);
    let allowed = connection
        .settings
        .attachment_origins()
        .map_err(|_| ConnectionFailure::Configuration)?;
    let relay = connection
        .settings
        .relay_origin()
        .map_err(|_| ConnectionFailure::Configuration)?;
    let loopback_fixture = relay.scheme == "http" && relay.loopback();
    let mut events = verified_events(values, &conversation.id);
    events.sort_by(|left, right| (left.created_at, &left.id).cmp(&(right.created_at, &right.id)));
    for event in events {
        if cursor.contains(&event) {
            continue;
        }
        let dispatch_kind = matches!(
            event.kind,
            nostr::CHAT_KIND | nostr::FORUM_POST_KIND | nostr::FORUM_COMMENT_KIND
        );
        if !dispatch_kind || event.pubkey == connection.pubkey {
            advance_without(ingress, &stream, &mut cursor, &mut current_raw, &event).await?;
            continue;
        }
        let topology = extract_topology(&event);
        let (room, thread) = build_room(conversation, &event, &topology);
        let mentioned = mentions_bot(connection, ingress, conversation, &event, &topology);
        if conversation.kind == RoomKind::Group && !mentioned {
            advance_without(ingress, &stream, &mut cursor, &mut current_raw, &event).await?;
            continue;
        }
        let text = strip_leading_mention(&event.content, connection);
        let (metas, _rejected) = media::parse_imeta(&event, &allowed, loopback_fixture);
        let attachments = if metas.is_empty() {
            Vec::new()
        } else {
            let source = MediaSource {
                event_id: event.id.clone(),
                room: room.clone(),
                sender: Sender {
                    id: event.pubkey.clone(),
                    roles: Default::default(),
                },
                mentioned,
            };
            media::stage_attachments(ingress, source, metas, cancel).await
        };
        if text.trim().is_empty() && attachments.is_empty() {
            advance_without(ingress, &stream, &mut cursor, &mut current_raw, &event).await?;
            continue;
        }
        remember_event(ingress, &event, &conversation.id, thread.as_deref())?;
        let reply_anchor = if conversation.kind == RoomKind::Direct {
            Some(event.id.clone())
        } else {
            thread.clone().or_else(|| Some(event.id.clone()))
        };
        let inbound = InboundEvent {
            id: event.id.clone(),
            room,
            sender: Sender {
                id: event.pubkey.clone(),
                roles: Default::default(),
            },
            reply_anchor,
            mentioned,
            body: InboundBody::Message(Message { text, attachments }),
        };
        let (next_cursor, next_raw) = advance_cursor(&cursor, &event);
        let advance = Advance {
            stream: stream.clone(),
            previous: current_raw.clone(),
            checkpoint: next_raw.clone(),
        };
        match ingress.submit(vec![inbound], Some(advance)).await {
            Ok(_) => {
                cursor = next_cursor;
                current_raw = Some(next_raw);
            }
            Err(GatewayError::StaleConnection) => return Err(ConnectionFailure::Stopped),
            Err(GatewayError::TemporarilyUnavailable | GatewayError::CheckpointChanged) => {
                return Err(ConnectionFailure::Retryable);
            }
            Err(_) => {
                advance_without(ingress, &stream, &mut cursor, &mut current_raw, &event).await?;
            }
        }
    }
    Ok(())
}

async fn send_ws(socket: &mut Socket, value: Value) -> Result<(), ConnectionFailure> {
    socket
        .send(Frame::Text(value.to_string().into()))
        .await
        .map_err(|_| ConnectionFailure::Retryable)
}

async fn read_auth_challenge(
    socket: &mut Socket,
    cancel: &CancellationToken,
) -> Result<String, ConnectionFailure> {
    let frame = tokio::select! {
        _ = cancel.cancelled() => return Err(ConnectionFailure::Stopped),
        frame = timeout(AUTH_TIMEOUT, socket.next()) => frame,
    };
    let frame = match frame {
        Ok(Some(Ok(frame))) => frame,
        Ok(Some(Err(_)) | None) | Err(_) => return Err(ConnectionFailure::Retryable),
    };
    let Frame::Text(text) = frame else {
        return Err(ConnectionFailure::Configuration);
    };
    let value: Value = serde_json::from_str(&text).map_err(|_| ConnectionFailure::Configuration)?;
    let array = value.as_array().ok_or(ConnectionFailure::Configuration)?;
    if array.first().and_then(Value::as_str) != Some("AUTH") {
        return Err(ConnectionFailure::Configuration);
    }
    let challenge = array
        .get(1)
        .and_then(Value::as_str)
        .filter(|challenge| {
            !challenge.is_empty()
                && challenge.len() <= MAX_CHALLENGE
                && !challenge.chars().any(char::is_control)
        })
        .ok_or(ConnectionFailure::Configuration)?;
    Ok(challenge.to_owned())
}

async fn wait_auth_ok(
    socket: &mut Socket,
    auth_id: &str,
    cancel: &CancellationToken,
) -> Result<(), ConnectionFailure> {
    let deadline = tokio::time::Instant::now() + AUTH_TIMEOUT;
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            return Err(ConnectionFailure::Retryable);
        }
        let frame = tokio::select! {
            _ = cancel.cancelled() => return Err(ConnectionFailure::Stopped),
            frame = timeout(remaining, socket.next()) => frame,
        };
        let frame = match frame {
            Ok(Some(Ok(frame))) => frame,
            Ok(Some(Err(_)) | None) | Err(_) => return Err(ConnectionFailure::Retryable),
        };
        let Frame::Text(text) = frame else {
            continue;
        };
        let Ok(value) = serde_json::from_str::<Value>(&text) else {
            continue;
        };
        let Some(array) = value.as_array() else {
            continue;
        };
        match array.first().and_then(Value::as_str) {
            Some("OK") if array.get(1).and_then(Value::as_str) == Some(auth_id) => {
                if array.get(2).and_then(Value::as_bool) == Some(true) {
                    return Ok(());
                }
                return Err(ConnectionFailure::Credentials);
            }
            Some("CLOSED" | "NOTICE") => return Err(ConnectionFailure::Credentials),
            _ => {}
        }
    }
}

async fn open_websocket(
    connection: &Connection,
    ingress: &Ingress,
    cancel: &CancellationToken,
) -> Result<Session, ConnectionFailure> {
    let ws_url = connection
        .settings
        .websocket_url()
        .map_err(|_| ConnectionFailure::Configuration)?;
    let mut config = WebSocketConfig::default();
    config.max_frame_size = Some(FRAME_LIMIT);
    config.max_message_size = Some(FRAME_LIMIT);
    let connected = tokio::select! {
        _ = cancel.cancelled() => return Err(ConnectionFailure::Stopped),
        result = timeout(
            CONNECT_TIMEOUT,
            connect_async_with_config(ws_url.as_str(), Some(config), true),
        ) => result,
    };
    let (mut socket, _) = connected
        .map_err(|_| ConnectionFailure::Retryable)?
        .map_err(|_| ConnectionFailure::Retryable)?;
    let challenge = read_auth_challenge(&mut socket, cancel).await?;
    let auth = connection
        .signer
        .auth_event(
            &challenge,
            &ws_url,
            connection.settings.auth_tag.as_deref(),
            now_seconds(),
        )
        .map_err(|_| ConnectionFailure::Configuration)?;
    let auth_value = serde_json::to_value(&auth).map_err(|_| ConnectionFailure::Configuration)?;
    send_ws(&mut socket, json!(["AUTH", auth_value])).await?;
    wait_auth_ok(&mut socket, &auth.id, cancel).await?;
    let conversations = eligible_conversations(connection);
    let mut subscriptions = HashMap::new();
    for (index, conversation) in conversations.iter().enumerate() {
        let (cursor, _) = ensure_cursor(connection, ingress, conversation, cancel).await?;
        let sub_id = format!("buzz-{index}");
        let filter = json!({
            "kinds": [nostr::CHAT_KIND, nostr::FORUM_POST_KIND, nostr::FORUM_COMMENT_KIND],
            "#h": [conversation.id],
            "since": cursor.ts.saturating_sub(1).max(0),
            "limit": connection.settings.fetch_limit,
        });
        send_ws(&mut socket, json!(["REQ", sub_id, filter])).await?;
        subscriptions.insert(sub_id, conversation.id.clone());
    }
    let membership_since = lock(&connection.membership).membership_since;
    let membership_sub = "buzz-membership".to_owned();
    let filter = json!({
        "kinds": nostr::MEMBERSHIP_KINDS,
        "#p": [connection.pubkey],
        "since": membership_since.saturating_sub(1).max(0),
    });
    send_ws(&mut socket, json!(["REQ", membership_sub, filter])).await?;
    Ok(Session {
        socket,
        subscriptions,
        membership_sub,
        next_sub: conversations.len(),
        membership_since,
    })
}

async fn refresh_and_resubscribe(
    connection: &Connection,
    ingress: &Ingress,
    socket: &mut Socket,
    subscriptions: &mut HashMap<String, String>,
    next_sub: &mut usize,
    cancel: &CancellationToken,
) -> Result<(), ConnectionFailure> {
    let conversations = refresh(connection, ingress, cancel, true).await?;
    let eligible: BTreeSet<String> = conversations
        .iter()
        .map(|conversation| conversation.id.clone())
        .collect();
    let stale: Vec<(String, String)> = subscriptions
        .iter()
        .filter(|(_, channel)| !eligible.contains(*channel))
        .map(|(sub, channel)| (sub.clone(), channel.clone()))
        .collect();
    for (sub_id, _) in stale {
        subscriptions.remove(&sub_id);
        send_ws(socket, json!(["CLOSE", sub_id])).await?;
    }
    let subscribed: BTreeSet<String> = subscriptions.values().cloned().collect();
    for conversation in conversations {
        if subscribed.contains(&conversation.id) {
            continue;
        }
        let (cursor, _) = ensure_cursor(connection, ingress, &conversation, cancel).await?;
        let sub_id = format!("buzz-{}", *next_sub);
        *next_sub += 1;
        let filter = json!({
            "kinds": [nostr::CHAT_KIND, nostr::FORUM_POST_KIND, nostr::FORUM_COMMENT_KIND],
            "#h": [conversation.id],
            "since": cursor.ts.saturating_sub(1).max(0),
            "limit": connection.settings.fetch_limit,
        });
        send_ws(socket, json!(["REQ", sub_id, filter])).await?;
        subscriptions.insert(sub_id, conversation.id);
    }
    Ok(())
}

fn subscription_closed(
    connection: &Connection,
    subscriptions: &mut HashMap<String, String>,
    membership_sub: &str,
    array: &[Value],
) -> Result<(), ConnectionFailure> {
    let Some(sub_id) = array.get(1).and_then(Value::as_str) else {
        return Ok(());
    };
    let detail = array
        .get(2)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_ascii_lowercase();
    if let Some(channel_id) = subscriptions.remove(sub_id) {
        if [
            "restricted",
            "not a channel member",
            "not channel member",
            "auth-required",
            "revoked",
        ]
        .iter()
        .any(|needle| detail.contains(needle))
        {
            revoke(connection, &channel_id);
        } else {
            return Err(ConnectionFailure::Retryable);
        }
    } else if sub_id == membership_sub {
        return Err(
            if detail.contains("restricted") || detail.contains("auth-required") {
                ConnectionFailure::Credentials
            } else {
                ConnectionFailure::Retryable
            },
        );
    }
    Ok(())
}

async fn drive_session(
    connection: &Connection,
    ingress: &Ingress,
    session: Session,
    cancel: &CancellationToken,
) -> ConnectionFailure {
    if !report_ready(connection, ingress, true, "websocket") {
        return ConnectionFailure::Stopped;
    }
    let Session {
        mut socket,
        mut subscriptions,
        membership_sub,
        mut next_sub,
        mut membership_since,
    } = session;
    let watchdog = Duration::from_millis(connection.settings.watchdog_ms);
    loop {
        let frame = tokio::select! {
            biased;
            _ = cancel.cancelled() => return ConnectionFailure::Stopped,
            _ = ingress.intake_paused() => return ConnectionFailure::Stopped,
            frame = timeout(watchdog, socket.next()) => frame,
        };
        let frame = match frame {
            Ok(Some(Ok(frame))) => frame,
            Ok(Some(Err(_)) | None) | Err(_) => return ConnectionFailure::Retryable,
        };
        match frame {
            Frame::Text(text) => {
                let Ok(value) = serde_json::from_str::<Value>(&text) else {
                    continue;
                };
                let Some(array) = value.as_array() else {
                    continue;
                };
                let Some(kind) = array.first().and_then(Value::as_str) else {
                    continue;
                };
                match kind {
                    "EVENT" => {
                        let Some(sub_id) = array.get(1).and_then(Value::as_str) else {
                            continue;
                        };
                        let Some(raw) = array.get(2) else {
                            continue;
                        };
                        if sub_id == membership_sub {
                            let Some(event) =
                                Event::parse(raw).filter(|event| event.verify().is_ok())
                            else {
                                continue;
                            };
                            if !nostr::MEMBERSHIP_KINDS.contains(&event.kind)
                                || !event.tags_named("p").any(|tag| {
                                    tag.get(1).is_some_and(|value| {
                                        value.eq_ignore_ascii_case(&connection.pubkey)
                                    })
                                })
                            {
                                continue;
                            }
                            if event.created_at < membership_since {
                                continue;
                            }
                            membership_since = membership_since.max(event.created_at);
                            lock(&connection.membership).membership_since = membership_since;
                            if let Err(failure) = refresh_and_resubscribe(
                                connection,
                                ingress,
                                &mut socket,
                                &mut subscriptions,
                                &mut next_sub,
                                cancel,
                            )
                            .await
                            {
                                return failure;
                            }
                        } else if let Some(channel_id) = subscriptions.get(sub_id).cloned() {
                            let kind = if lock(&connection.membership).dms.contains(&channel_id) {
                                RoomKind::Direct
                            } else {
                                RoomKind::Group
                            };
                            let conversation = Conversation {
                                id: channel_id,
                                kind,
                            };
                            if let Err(failure) = process_events(
                                connection,
                                ingress,
                                &conversation,
                                vec![raw.clone()],
                                cancel,
                            )
                            .await
                            {
                                return failure;
                            }
                        }
                    }
                    "CLOSED" => {
                        if let Err(error) = subscription_closed(
                            connection,
                            &mut subscriptions,
                            &membership_sub,
                            array,
                        ) {
                            return error;
                        }
                    }
                    _ => {}
                }
            }
            Frame::Ping(payload) => {
                if socket.send(Frame::Pong(payload)).await.is_err() {
                    return ConnectionFailure::Retryable;
                }
            }
            Frame::Close(_) => return ConnectionFailure::Retryable,
            _ => {}
        }
    }
}

async fn wait_or_cancel(delay: Duration, cancel: &CancellationToken) -> bool {
    tokio::select! {
        _ = cancel.cancelled() => true,
        _ = tokio::time::sleep(delay) => false,
    }
}

async fn websocket_loop(
    connection: Arc<Connection>,
    ingress: Ingress,
    cancel: CancellationToken,
) -> ConnectionFailure {
    let mut delay = RECONNECT_MIN;
    loop {
        if let Err(failure) = refresh(&connection, &ingress, &cancel, true).await {
            if failure != ConnectionFailure::Retryable {
                return failure;
            }
            set_ready(&connection, false, "websocket");
            if ingress.report_transport_ready(false).is_err() {
                return ConnectionFailure::Stopped;
            }
            if wait_or_cancel(delay, &cancel).await {
                return ConnectionFailure::Stopped;
            }
            delay = (delay * 2).min(RECONNECT_MAX);
            continue;
        }
        let result = match open_websocket(&connection, &ingress, &cancel).await {
            Ok(session) => {
                delay = RECONNECT_MIN;
                drive_session(&connection, &ingress, session, &cancel).await
            }
            Err(failure) => failure,
        };
        set_ready(&connection, false, "websocket");
        if ingress.report_transport_ready(false).is_err() {
            return ConnectionFailure::Stopped;
        }
        match result {
            ConnectionFailure::Stopped
            | ConnectionFailure::Credentials
            | ConnectionFailure::Configuration => return result,
            ConnectionFailure::Retryable => {
                if wait_or_cancel(delay, &cancel).await {
                    return ConnectionFailure::Stopped;
                }
                delay = (delay * 2).min(RECONNECT_MAX);
            }
        }
    }
}

async fn poll_loop(
    connection: &Connection,
    ingress: &Ingress,
    cancel: &CancellationToken,
) -> ConnectionFailure {
    loop {
        let mut sweep_ok = true;
        let conversations = match refresh(connection, ingress, cancel, true).await {
            Ok(conversations) => conversations,
            Err(failure) => {
                if failure != ConnectionFailure::Retryable {
                    return failure;
                }
                sweep_ok = false;
                Vec::new()
            }
        };
        for conversation in conversations {
            let (cursor, _) = match ensure_cursor(connection, ingress, &conversation, cancel).await
            {
                Ok(cursor) => cursor,
                Err(failure) => {
                    if failure != ConnectionFailure::Retryable {
                        return failure;
                    }
                    sweep_ok = false;
                    break;
                }
            };
            let values = match connection
                .cli
                .messages_get(
                    &conversation.id,
                    connection.settings.fetch_limit,
                    Some(cursor.ts),
                    cancel,
                )
                .await
            {
                Ok(values) => values,
                Err(CliError::Cancelled) => return ConnectionFailure::Stopped,
                Err(error) if error.restricted() => {
                    revoke(connection, &conversation.id);
                    continue;
                }
                Err(_) => {
                    sweep_ok = false;
                    break;
                }
            };
            if values.len() >= connection.settings.fetch_limit && cursor.ts > 0 {
                let first = values
                    .iter()
                    .filter_map(Event::parse)
                    .min_by(|left, right| {
                        (left.created_at, &left.id).cmp(&(right.created_at, &right.id))
                    });
                if first.is_some_and(|event| {
                    event.created_at >= cursor.ts && !cursor.ids.contains(&event.id)
                }) {
                    let _ = ingress.report_gap();
                }
            }
            if let Err(failure) =
                process_events(connection, ingress, &conversation, values, cancel).await
            {
                if failure != ConnectionFailure::Retryable {
                    return failure;
                }
                sweep_ok = false;
                break;
            }
        }
        if !report_ready(connection, ingress, sweep_ok, "poll") {
            return ConnectionFailure::Stopped;
        }
        let wait = Duration::from_millis(connection.settings.poll_interval_ms);
        tokio::select! {
            biased;
            _ = cancel.cancelled() => return ConnectionFailure::Stopped,
            _ = ingress.intake_paused() => return ConnectionFailure::Stopped,
            _ = tokio::time::sleep(wait) => {}
        }
    }
}

pub(crate) async fn serve(
    connection: Arc<Connection>,
    ingress: Ingress,
    cancel: CancellationToken,
) -> ConnectionFailure {
    if let Err(failure) = refresh(&connection, &ingress, &cancel, true).await {
        return failure;
    }
    match connection.settings.transport {
        TransportMode::Poll => {
            if !report_ready(&connection, &ingress, true, "poll") {
                return ConnectionFailure::Stopped;
            }
            poll_loop(&connection, &ingress, &cancel).await
        }
        TransportMode::Websocket => websocket_loop(connection, ingress, cancel).await,
        TransportMode::Auto => match open_websocket(&connection, &ingress, &cancel).await {
            Ok(session) => {
                let result = drive_session(&connection, &ingress, session, &cancel).await;
                if result == ConnectionFailure::Retryable {
                    websocket_loop(connection, ingress, cancel).await
                } else {
                    result
                }
            }
            Err(ConnectionFailure::Retryable) => {
                if !report_ready(&connection, &ingress, true, "poll") {
                    return ConnectionFailure::Stopped;
                }
                poll_loop(&connection, &ingress, &cancel).await
            }
            Err(other) => other,
        },
    }
}
