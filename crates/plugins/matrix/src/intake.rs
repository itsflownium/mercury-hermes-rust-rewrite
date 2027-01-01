use crate::{Connection, crypto, state};
use mercury_gateway_core::messaging::{
    AttachmentManifest, AttachmentRef, GatewayError, InboundBody, InboundEvent, Ingress,
    MediaPurpose, MediaSource, Message, Room, RoomKind, Sender, media::MAX_FILE,
};
use mercury_matrix_protocol::{
    crypto::{hex, sha256},
    events,
    ids::{self, valid_event_id, valid_user_id},
};
use serde_json::Value;
use std::{
    collections::BTreeMap,
    pin::Pin,
    task::{Context, Poll},
    time::Duration,
};
use tokio::io::{AsyncRead, ReadBuf};
use tokio_util::sync::CancellationToken;

pub(crate) const PROTECTION_CLASS: &str = "matrix_e2ee";
const MEDIA_GRANT: Duration = Duration::from_secs(120);

pub(crate) struct BytesReader {
    bytes: Vec<u8>,
    position: usize,
}

impl BytesReader {
    fn new(bytes: Vec<u8>) -> Self {
        Self { bytes, position: 0 }
    }
}

impl AsyncRead for BytesReader {
    fn poll_read(
        mut self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        let remaining = &self.bytes[self.position..];
        let count = remaining.len().min(buf.remaining());
        buf.put_slice(&remaining[..count]);
        self.position += count;
        Poll::Ready(Ok(()))
    }
}

pub(crate) struct RoomRuntime {
    pub room_id: String,
    pub row: state::RoomRow,
    pub members: BTreeMap<String, String>,
    pub power: Option<events::PowerLevels>,
}

impl RoomRuntime {
    pub fn load(
        ingress: &Ingress,
        room_id: &str,
        settings: &crate::Settings,
    ) -> anyhow::Result<Self> {
        let mut row = state::room(ingress, room_id)?.unwrap_or(state::RoomRow {
            room_id: room_id.to_owned(),
            ..Default::default()
        });
        if settings.direct_room(room_id) {
            row.is_direct = true;
        }
        let power = row.power.as_ref().and_then(events::PowerLevels::from_event);
        let members = state::members(ingress, room_id)?;
        Ok(Self {
            room_id: room_id.to_owned(),
            row,
            members,
            power,
        })
    }

    pub fn apply_state(
        &mut self,
        ingress: &Ingress,
        event: &Value,
        bot_user_id: &str,
    ) -> anyhow::Result<()> {
        match events::event_type(event) {
            Some("m.room.member") => {
                let Some(user) = events::member_user_id(event) else {
                    return Ok(());
                };
                let Some(membership) = events::member_membership(event) else {
                    return Ok(());
                };
                if user == bot_user_id {
                    self.row.joined = membership == "join";
                }
                if events::member_is_direct(event) && user == bot_user_id {
                    self.row.is_direct = true;
                }
                self.members.insert(user.to_owned(), membership.to_owned());
                state::set_member(ingress, &self.room_id, user, membership)?;
            }
            Some("m.room.encryption") => {
                self.row.encrypted = true;
                self.row.algorithm = events::encryption_algorithm(event).map(str::to_owned);
            }
            Some("m.room.power_levels") => {
                self.power = events::PowerLevels::from_event(event);
                self.row.power = Some(event.clone());
            }
            _ => {}
        }
        Ok(())
    }

    pub fn bot_joined(&self, bot_user_id: &str) -> bool {
        self.members
            .get(bot_user_id)
            .is_some_and(|membership| membership == "join")
    }

    pub fn sender_joined(&self, sender: &str) -> bool {
        self.members
            .get(sender)
            .is_some_and(|membership| membership == "join")
    }

    fn effective_direct(&self, settings: &crate::Settings) -> bool {
        if self.row.is_direct || settings.direct_room(&self.room_id) {
            return true;
        }
        if !settings.two_member_dm {
            return false;
        }
        let joined: Vec<&String> = self
            .members
            .iter()
            .filter(|(_, membership)| membership.as_str() == "join")
            .map(|(user, _)| user)
            .collect();
        joined.len() == 2
            && joined.contains(&&settings.user_id)
            && joined.iter().any(|user| {
                settings.access.users.contains(*user) || settings.access.operators.contains(*user)
            })
    }
}

pub(crate) struct PreparedInput {
    pub event: InboundEvent,
    pub completion: Option<Message>,
    pub token: Option<String>,
    pub protection: Option<String>,
}

pub(crate) enum Prepared {
    Ready(Box<PreparedInput>),
    Pending(&'static str),
    Refused(&'static str),
    Ignored(&'static str),
}

fn media_error(error: GatewayError) -> &'static str {
    match error {
        GatewayError::Forbidden => "media_forbidden",
        GatewayError::ProtectionUnavailable => "media_protection_unavailable",
        GatewayError::Invalid | GatewayError::CheckpointChanged | GatewayError::Conflict => {
            "invalid_media"
        }
        other => unavailable_media_error(other),
    }
}

// These variants need engine conditions the fixture cannot express: disabled
// attachment capability or a generation change mid-staging.
#[cfg_attr(test, mutants::skip)]
fn unavailable_media_error(error: GatewayError) -> &'static str {
    match error {
        GatewayError::Unsupported => "media_unsupported",
        GatewayError::StaleConnection => "stale_connection",
        _ => "media_unavailable",
    }
}

fn download_error(error: crate::api::ApiError) -> GatewayError {
    use crate::api::ApiError;
    match error {
        ApiError::Forbidden | ApiError::NotFound => GatewayError::Forbidden,
        ApiError::Invalid => GatewayError::Invalid,
        _ => GatewayError::TemporarilyUnavailable,
    }
}

async fn stage_media(
    connection: &Connection,
    ingress: &Ingress,
    source: MediaSource,
    name: &str,
    media: &events::MediaDescriptor,
    cancel: &CancellationToken,
) -> Result<AttachmentRef, &'static str> {
    let (server, media_id) = ids::parse_mxc_uri(&media.mxc).ok_or("invalid_media_uri")?;
    let max = connection.settings.max_media_bytes();
    let name = crypto::sanitize_name(name);
    if let Some(file) = &media.encrypted {
        let manifest = AttachmentManifest {
            name,
            size: media.size,
            sha256: None,
        };
        let grant = if media.size.is_some() {
            ingress
                .authorize_adapter_media(
                    source.clone(),
                    manifest,
                    MediaPurpose::Attachment,
                    MEDIA_GRANT,
                    max,
                )
                .await
                .map_err(media_error)?
        } else {
            ingress
                .authorize_media(
                    source.clone(),
                    manifest,
                    MediaPurpose::Attachment,
                    MEDIA_GRANT,
                )
                .await
                .map_err(media_error)?
        };
        let expected = media.size;
        let limit = expected.map_or(MAX_FILE, |size| size.saturating_add(16).min(max));
        let file = file.clone();
        let api = &connection.api;
        let cancel = cancel.clone();
        ingress
            .stage_attachment(grant, move || async move {
                let (_, ciphertext) = api
                    .download(server, media_id, limit, &cancel)
                    .await
                    .map_err(download_error)?;
                let plaintext = crypto::decrypt_attachment(&file, &ciphertext)
                    .map_err(|_| GatewayError::Invalid)?;
                if expected.is_some_and(|size| size != plaintext.len()) {
                    return Err(GatewayError::Invalid);
                }
                Ok(BytesReader::new(plaintext))
            })
            .await
            .map_err(media_error)
    } else {
        let manifest = AttachmentManifest {
            name,
            size: media.size,
            sha256: None,
        };
        let grant = if media.size.is_some() {
            ingress
                .authorize_adapter_media(
                    source.clone(),
                    manifest,
                    MediaPurpose::Attachment,
                    MEDIA_GRANT,
                    max,
                )
                .await
                .map_err(media_error)?
        } else {
            ingress
                .authorize_media(
                    source.clone(),
                    manifest,
                    MediaPurpose::Attachment,
                    MEDIA_GRANT,
                )
                .await
                .map_err(media_error)?
        };
        let limit = media.size.map_or(MAX_FILE, |size| size.min(max));
        let api = &connection.api;
        let cancel = cancel.clone();
        ingress
            .stage_attachment(grant, move || async move {
                let (_, bytes) = api
                    .download(server, media_id, limit, &cancel)
                    .await
                    .map_err(download_error)?;
                Ok(BytesReader::new(bytes))
            })
            .await
            .map_err(media_error)
    }
}

fn body_mentions_bot(body: &str, bot: &str) -> bool {
    body.split(|ch: char| {
        ch.is_whitespace()
            || matches!(
                ch,
                ',' | ';' | '(' | ')' | '[' | ']' | '<' | '>' | '"' | '\''
            )
    })
    .any(|token| token.trim_end_matches(['.', '!', '?', ',', ';', ')', ']']) == bot)
}

fn validate_event_id<'a>(runtime: &RoomRuntime, event: &'a Value) -> Result<&'a str, Prepared> {
    let Some(event_id) = events::event_id(event) else {
        return Err(Prepared::Refused("invalid_event"));
    };
    if !valid_event_id(event_id) {
        return Err(Prepared::Refused("invalid_event"));
    }
    if let Some(room_id) = events::event_room_id(event)
        && room_id != runtime.room_id
    {
        return Err(Prepared::Refused("room_mismatch"));
    }
    Ok(event_id)
}

fn validate_sender<'a>(
    connection: &Connection,
    runtime: &RoomRuntime,
    event: &'a Value,
) -> Result<&'a str, Prepared> {
    let Some(sender) = events::sender(event) else {
        return Err(Prepared::Refused("invalid_sender"));
    };
    if !valid_user_id(sender) {
        return Err(Prepared::Refused("invalid_sender"));
    }
    if sender == connection.settings.user_id {
        return Err(Prepared::Ignored("self"));
    }
    if connection.settings.ignored_users.contains(sender) {
        return Err(Prepared::Ignored("ignored_actor"));
    }
    if !runtime.bot_joined(&connection.settings.user_id) {
        return Err(Prepared::Refused("bot_not_joined"));
    }
    if !runtime.sender_joined(sender) {
        return Err(Prepared::Refused("sender_not_joined"));
    }
    Ok(sender)
}

fn validate_event_type<'a>(
    connection: &Connection,
    runtime: &RoomRuntime,
    event: &'a Value,
    sender: &str,
) -> Result<&'a str, Prepared> {
    if events::is_redacted(event) {
        return Err(Prepared::Ignored("redacted"));
    }
    let event_type = events::event_type(event).unwrap_or_default();
    if !matches!(event_type, "m.room.message" | "m.room.encrypted") {
        return Err(Prepared::Ignored("event_type"));
    }
    if let Some(power) = &runtime.power {
        if !power.can_send(sender, event_type) {
            return Err(Prepared::Refused("sender_power_insufficient"));
        }
        let outgoing = if runtime.row.encrypted {
            "m.room.encrypted"
        } else {
            "m.room.message"
        };
        if !power.can_send(&connection.settings.user_id, outgoing) {
            return Err(Prepared::Refused("bot_power_insufficient"));
        }
    }
    Ok(event_type)
}

async fn event_content(
    connection: &Connection,
    ingress: &Ingress,
    runtime: &RoomRuntime,
    event: &Value,
    sender: &str,
    event_type: &str,
    cancel: &CancellationToken,
) -> Result<(Value, bool), Prepared> {
    if event_type != "m.room.encrypted" {
        if runtime.row.encrypted {
            return Err(Prepared::Refused("plaintext_in_encrypted_room"));
        }
        return Ok((events::content(event).clone(), false));
    }
    if !runtime.row.encrypted {
        return Err(Prepared::Refused("unexpected_encryption"));
    }
    if connection.settings.encryption == crate::EncryptionMode::Off {
        return Err(Prepared::Refused("encryption_disabled"));
    }
    if !connection.crypto_ready {
        return Err(Prepared::Refused("crypto_unavailable"));
    }
    let (key, session_id) = match crypto::resolve_event_key(
        connection,
        ingress,
        &runtime.room_id,
        sender,
        events::content(event),
        cancel,
    )
    .await
    {
        crypto::EventKey::Key(key, session_id) => (key, session_id),
        crypto::EventKey::Missing => return Err(Prepared::Pending("missing_key")),
        crypto::EventKey::UntrustedDevice(reason) => return Err(Prepared::Refused(reason)),
    };
    let decrypted = match crypto::decrypt_content(&key, &session_id, events::content(event)) {
        Ok(content) if content.is_object() => content,
        Ok(_) => return Err(Prepared::Refused("invalid_ciphertext")),
        Err(_) => return Err(Prepared::Refused("corrupt_ciphertext")),
    };
    Ok((decrypted, true))
}

fn parse_message(
    connection: &Connection,
    content: &Value,
    relation: Option<&events::Relation>,
) -> Result<events::ParsedMessage, Prepared> {
    if relation
        .and_then(|relation| relation.rel_type.as_deref())
        .is_some_and(|kind| matches!(kind, "m.replace" | "m.annotation"))
    {
        return Err(Prepared::Ignored("relation"));
    }
    let Some(parsed) = events::message_content(content) else {
        return Err(Prepared::Ignored("unsupported_message"));
    };
    if parsed.msgtype == "m.notice" && !connection.settings.allow_notices {
        return Err(Prepared::Ignored("notice"));
    }
    Ok(parsed)
}

fn room_kind(runtime: &RoomRuntime, settings: &crate::Settings) -> (bool, RoomKind) {
    let is_direct = runtime.effective_direct(settings);
    let kind = if is_direct {
        RoomKind::Direct
    } else {
        RoomKind::Group
    };
    (is_direct, kind)
}

fn resolve_thread(
    connection: &Connection,
    event_id: &str,
    room_id: &str,
    kind: RoomKind,
    relation: Option<&events::Relation>,
) -> Result<Option<String>, Prepared> {
    let mut thread = None;
    if let Some(relation) = relation
        && relation.rel_type.as_deref() == Some("m.thread")
    {
        let Some(root) = relation.event_id.as_deref() else {
            return Err(Prepared::Refused("invalid_thread"));
        };
        if !valid_event_id(root) {
            return Err(Prepared::Refused("invalid_thread"));
        }
        thread = Some(root.to_owned());
    }
    if thread.is_none() && connection.settings.auto_thread(room_id, kind) {
        thread = Some(event_id.to_owned());
    }
    Ok(thread)
}

fn mentions(
    connection: &Connection,
    ingress: &Ingress,
    room_id: &str,
    content: &Value,
    parsed: &events::ParsedMessage,
    is_direct: bool,
    thread: Option<&str>,
) -> bool {
    let mut mentioned = is_direct
        || events::mentions_bot(content, &connection.settings.user_id)
        || body_mentions_bot(&parsed.body, &connection.settings.user_id);
    if !mentioned
        && !connection.settings.thread_mention_required
        && let Some(root) = thread
        && state::bot_participated(ingress, room_id, root).unwrap_or(false)
    {
        mentioned = true;
    }
    mentioned
}

async fn stage_attachments(
    connection: &Connection,
    ingress: &Ingress,
    event_id: &str,
    room: &Room,
    sender: &Sender,
    mentioned: bool,
    parsed: &events::ParsedMessage,
    cancel: &CancellationToken,
) -> Result<Vec<AttachmentRef>, Prepared> {
    let mut attachments = Vec::new();
    if let Some(media) = &parsed.media {
        let name = parsed
            .filename
            .as_deref()
            .unwrap_or(if parsed.body.trim().is_empty() {
                "attachment"
            } else {
                parsed.body.as_str()
            });
        let source = MediaSource {
            event_id: event_id.to_owned(),
            room: room.clone(),
            sender: sender.clone(),
            mentioned,
        };
        match stage_media(connection, ingress, source, name, media, cancel).await {
            Ok(attachment) => attachments.push(attachment),
            Err(reason) => return Err(Prepared::Refused(reason)),
        }
    }
    Ok(attachments)
}

pub(crate) async fn prepare_event(
    connection: &Connection,
    ingress: &Ingress,
    runtime: &RoomRuntime,
    event: &Value,
    cancel: &CancellationToken,
) -> Prepared {
    let event_id = match validate_event_id(runtime, event) {
        Ok(event_id) => event_id,
        Err(prepared) => return prepared,
    };
    let sender = match validate_sender(connection, runtime, event) {
        Ok(sender) => sender,
        Err(prepared) => return prepared,
    };
    let event_type = match validate_event_type(connection, runtime, event, sender) {
        Ok(event_type) => event_type,
        Err(prepared) => return prepared,
    };
    let (content, encrypted) = match event_content(
        connection, ingress, runtime, event, sender, event_type, cancel,
    )
    .await
    {
        Ok(content) => content,
        Err(prepared) => return prepared,
    };
    let relation = events::relation(&content);
    let parsed = match parse_message(connection, &content, relation.as_ref()) {
        Ok(parsed) => parsed,
        Err(prepared) => return prepared,
    };
    let (is_direct, kind) = room_kind(runtime, &connection.settings);
    let thread = match resolve_thread(
        connection,
        event_id,
        &runtime.room_id,
        kind,
        relation.as_ref(),
    ) {
        Ok(thread) => thread,
        Err(prepared) => return prepared,
    };
    let mentioned = mentions(
        connection,
        ingress,
        &runtime.room_id,
        &content,
        &parsed,
        is_direct,
        thread.as_deref(),
    );
    let room = Room {
        kind,
        chat: runtime.room_id.clone(),
        thread,
    };
    let sender_ref = Sender {
        id: sender.to_owned(),
        roles: Default::default(),
    };
    let attachments = match stage_attachments(
        connection,
        ingress,
        event_id,
        &room,
        &sender_ref,
        mentioned,
        &parsed,
        cancel,
    )
    .await
    {
        Ok(attachments) => attachments,
        Err(prepared) => return prepared,
    };
    let message = Message {
        text: parsed.text,
        attachments,
    };
    if message.text.trim().is_empty() && message.attachments.is_empty() {
        return Prepared::Ignored("empty");
    }
    if message.text.len() > mercury_gateway_core::messaging::runtime::MAX_TEXT {
        return Prepared::Refused("text_too_large");
    }
    let reply_anchor = Some(event_id.to_owned());
    let (event_body, completion, token, protection) = if encrypted {
        let token = format!(
            "matrix-protected-{}",
            hex(&sha256(format!("{}|{event_id}", runtime.room_id).as_bytes())[..8])
        );
        (
            InboundBody::Message(Message::text("")),
            Some(message),
            Some(token),
            Some(PROTECTION_CLASS.to_owned()),
        )
    } else {
        (InboundBody::Message(message), None, None, None)
    };
    Prepared::Ready(Box::new(PreparedInput {
        event: InboundEvent {
            id: event_id.to_owned(),
            room,
            sender: sender_ref,
            reply_anchor,
            mentioned,
            body: event_body,
        },
        completion,
        token,
        protection,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn body_mentions_only_the_full_matrix_id() {
        assert!(body_mentions_bot(
            "hello @bot:example.org!",
            "@bot:example.org"
        ));
        assert!(!body_mentions_bot("hello @bot", "@bot:example.org"));
        assert!(!body_mentions_bot(
            "hello @bot:example.org.evil",
            "@bot:example.org"
        ));
    }

    #[test]
    fn media_names_are_bounded_and_path_free() {
        assert_eq!(crypto::sanitize_name("../../etc/passwd"), "_etc_passwd");
        assert_eq!(crypto::sanitize_name("photo.png"), "photo.png");
        assert_eq!(crypto::sanitize_name(".."), "attachment");
    }

    #[test]
    fn bytes_reader_releases_bytes_in_order() {
        use tokio::io::AsyncReadExt;
        let runtime = tokio::runtime::Runtime::new().unwrap();
        runtime.block_on(async {
            let mut reader = BytesReader::new(b"hello".to_vec());
            let mut out = Vec::new();
            reader.read_to_end(&mut out).await.unwrap();
            assert_eq!(out, b"hello");
        });
    }

    #[test]
    fn bot_joined_and_effective_direct_follow_the_membership_table() {
        let settings: crate::Settings = serde_json::from_value(serde_json::json!({
            "homeserver": "http://127.0.0.1:8448/",
            "user_id": "@bot:example.org",
            "device_id": "BOTDEV",
            "two_member_dm": true,
            "access": {"users": ["@alice:example.org"]},
        }))
        .unwrap();
        let runtime = |members: &[(&str, &str)]| RoomRuntime {
            room_id: "!room:example.org".into(),
            row: Default::default(),
            members: members
                .iter()
                .map(|(user, membership)| ((*user).to_owned(), (*membership).to_owned()))
                .collect(),
            power: None,
        };
        assert!(!runtime(&[("@bot:example.org", "invite")]).bot_joined("@bot:example.org"));
        assert!(runtime(&[("@bot:example.org", "join")]).bot_joined("@bot:example.org"));

        // A two-member room counts as a DM only when the bot and an
        // authorized user are the two joined members.
        let dm = runtime(&[("@bot:example.org", "join"), ("@alice:example.org", "join")]);
        assert!(dm.effective_direct(&settings));
        let without_bot = runtime(&[("@alice:example.org", "join"), ("@bob:example.org", "join")]);
        assert!(!without_bot.effective_direct(&settings));
        let without_access =
            runtime(&[("@bot:example.org", "join"), ("@carol:example.org", "join")]);
        assert!(!without_access.effective_direct(&settings));
        let crowded = runtime(&[
            ("@bot:example.org", "join"),
            ("@alice:example.org", "join"),
            ("@carol:example.org", "join"),
        ]);
        assert!(!crowded.effective_direct(&settings));
    }

    #[test]
    fn resolve_thread_prefers_the_relation_root_over_auto_thread() {
        let mut connection = crate::unit::test_connection();
        connection
            .settings
            .auto_thread_rooms
            .insert("!room:example.org".into());
        let relation = events::Relation {
            rel_type: Some("m.thread".into()),
            event_id: Some("$root".into()),
            in_reply_to: None,
        };
        let thread = resolve_thread(
            &connection,
            "$event",
            "!room:example.org",
            RoomKind::Group,
            Some(&relation),
        );
        assert!(matches!(thread, Ok(Some(root)) if root == "$root"));
        let thread = resolve_thread(
            &connection,
            "$event",
            "!room:example.org",
            RoomKind::Group,
            None,
        );
        assert!(matches!(thread, Ok(Some(root)) if root == "$event"));
    }

    #[test]
    fn event_validation_rejects_bad_ids_and_room_mismatches() {
        let runtime = RoomRuntime {
            room_id: "!room:example.org".into(),
            row: Default::default(),
            members: Default::default(),
            power: None,
        };
        let event = |id: &str, room: &str| serde_json::json!({"event_id": id, "room_id": room});
        assert!(matches!(
            validate_event_id(&runtime, &event("$event", "!room:example.org")),
            Ok("$event")
        ));
        assert!(matches!(
            validate_event_id(&runtime, &event("event", "!room:example.org")),
            Err(Prepared::Refused("invalid_event"))
        ));
        assert!(matches!(
            validate_event_id(&runtime, &event("$event", "!other:example.org")),
            Err(Prepared::Refused("room_mismatch"))
        ));
        assert!(matches!(
            validate_event_id(
                &runtime,
                &serde_json::json!({"room_id": "!room:example.org"})
            ),
            Err(Prepared::Refused("invalid_event"))
        ));
    }
}
