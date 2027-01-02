//! Matrix event content helpers shared by the adapter and its loopback fixtures.

use crate::ids::{valid_event_id, valid_user_id};
use crate::sync::{DeviceKeys, KeysQueryResponse};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Relation {
    pub rel_type: Option<String>,
    pub event_id: Option<String>,
    pub in_reply_to: Option<String>,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct PowerLevels {
    pub users_default: i64,
    pub events_default: i64,
    pub state_default: i64,
    pub users: BTreeMap<String, i64>,
    pub events: BTreeMap<String, i64>,
}

impl PowerLevels {
    pub fn from_event(event: &Value) -> Option<Self> {
        if event_type(event)? != "m.room.power_levels" {
            return None;
        }
        let content = content(event);
        let number =
            |value: Option<&Value>, default: i64| value.and_then(Value::as_i64).unwrap_or(default);
        let map = |value: Option<&Value>| {
            value
                .and_then(Value::as_object)
                .map(|object| {
                    object
                        .iter()
                        .filter_map(|(key, value)| value.as_i64().map(|level| (key.clone(), level)))
                        .collect()
                })
                .unwrap_or_default()
        };
        Some(Self {
            users_default: number(content.get("users_default"), 0),
            events_default: number(content.get("events_default"), 0),
            state_default: number(content.get("state_default"), 50),
            users: map(content.get("users")),
            events: map(content.get("events")),
        })
    }

    pub fn can_send(&self, user_id: &str, event_type: &str) -> bool {
        let required = self
            .events
            .get(event_type)
            .copied()
            .unwrap_or(self.events_default);
        self.users
            .get(user_id)
            .copied()
            .unwrap_or(self.users_default)
            >= required
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EncryptedFile {
    pub url: String,
    pub key: String,
    pub iv: String,
    pub sha256: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MediaDescriptor {
    pub mxc: String,
    pub mimetype: Option<String>,
    pub size: Option<usize>,
    pub encrypted: Option<EncryptedFile>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ParsedMessage {
    pub msgtype: String,
    pub body: String,
    pub filename: Option<String>,
    pub text: String,
    pub media: Option<MediaDescriptor>,
}

pub fn event_id(event: &Value) -> Option<&str> {
    event
        .get("event_id")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())
}

pub fn event_type(event: &Value) -> Option<&str> {
    event.get("type").and_then(Value::as_str)
}

pub fn sender(event: &Value) -> Option<&str> {
    event
        .get("sender")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())
}

pub fn content(event: &Value) -> &Value {
    event.get("content").unwrap_or(&Value::Null)
}

pub fn origin_server_ts(event: &Value) -> Option<i64> {
    event.get("origin_server_ts").and_then(Value::as_i64)
}

pub fn event_room_id(event: &Value) -> Option<&str> {
    event.get("room_id").and_then(Value::as_str)
}

pub fn is_redacted(event: &Value) -> bool {
    event
        .get("unsigned")
        .and_then(|unsigned| unsigned.get("redacted_because"))
        .is_some_and(Value::is_object)
}

pub fn relation(content: &Value) -> Option<Relation> {
    let relates = content.get("m.relates_to")?.as_object()?;
    let in_reply_to = relates
        .get("m.in_reply_to")
        .and_then(|value| value.get("event_id"))
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())
        .map(str::to_owned);
    Some(Relation {
        rel_type: relates
            .get("rel_type")
            .and_then(Value::as_str)
            .map(str::to_owned),
        event_id: relates
            .get("event_id")
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty())
            .map(str::to_owned),
        in_reply_to,
    })
}

pub fn thread_root(event: &Value) -> Option<&str> {
    let relates = content(event).get("m.relates_to")?;
    if relates.get("rel_type").and_then(Value::as_str) != Some("m.thread") {
        return None;
    }
    relates
        .get("event_id")
        .and_then(Value::as_str)
        .filter(|id| valid_event_id(id))
}

pub fn is_replace(event: &Value) -> bool {
    relation(content(event))
        .and_then(|relation| relation.rel_type)
        .is_some_and(|kind| kind == "m.replace")
}

pub fn is_annotation(event: &Value) -> bool {
    relation(content(event))
        .and_then(|relation| relation.rel_type)
        .is_some_and(|kind| kind == "m.annotation")
}

pub fn mentions_bot(content: &Value, bot_user_id: &str) -> bool {
    content
        .get("m.mentions")
        .and_then(|mentions| mentions.get("user_ids"))
        .and_then(Value::as_array)
        .is_some_and(|ids| ids.iter().any(|id| id.as_str() == Some(bot_user_id)))
}

pub fn mentions_room(content: &Value) -> bool {
    content
        .get("m.mentions")
        .and_then(|mentions| mentions.get("room"))
        .and_then(Value::as_bool)
        .unwrap_or(false)
}

pub fn member_membership(event: &Value) -> Option<&str> {
    (event_type(event)? == "m.room.member")
        .then(|| content(event).get("membership").and_then(Value::as_str))
        .flatten()
}

pub fn member_is_direct(event: &Value) -> bool {
    content(event)
        .get("is_direct")
        .and_then(Value::as_bool)
        .unwrap_or(false)
}

pub fn member_user_id(event: &Value) -> Option<&str> {
    event
        .get("state_key")
        .and_then(Value::as_str)
        .filter(|id| valid_user_id(id))
}

pub fn encryption_algorithm(event: &Value) -> Option<&str> {
    (event_type(event)? == "m.room.encryption")
        .then(|| content(event).get("algorithm").and_then(Value::as_str))
        .flatten()
}

pub fn direct_rooms(content: &Value) -> BTreeMap<String, BTreeSet<String>> {
    let mut direct = BTreeMap::new();
    let Some(map) = content.as_object() else {
        return direct;
    };
    for (user, rooms) in map {
        if !valid_user_id(user) {
            continue;
        }
        let Some(rooms) = rooms.as_array() else {
            continue;
        };
        let rooms: BTreeSet<String> = rooms
            .iter()
            .filter_map(Value::as_str)
            .filter(|room| crate::ids::valid_room_id(room))
            .map(str::to_owned)
            .collect();
        if !rooms.is_empty() {
            direct.insert(user.clone(), rooms);
        }
    }
    direct
}

pub fn message_content(content: &Value) -> Option<ParsedMessage> {
    let msgtype = content.get("msgtype").and_then(Value::as_str)?;
    if !matches!(
        msgtype,
        "m.text" | "m.notice" | "m.emote" | "m.image" | "m.file" | "m.audio" | "m.video"
    ) {
        return None;
    }
    let body = content
        .get("body")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let filename = content
        .get("filename")
        .and_then(Value::as_str)
        .filter(|name| !name.is_empty())
        .map(str::to_owned);
    let media = if matches!(msgtype, "m.image" | "m.file" | "m.audio" | "m.video") {
        Some(parse_media(content)?)
    } else {
        None
    };
    let text = if media.is_some() {
        let name = filename.as_deref().or_else(|| {
            content
                .get("body")
                .and_then(Value::as_str)
                .filter(|body| !body.is_empty())
        });
        if body.trim().is_empty() || name == Some(body.as_str()) {
            String::new()
        } else {
            body.clone()
        }
    } else {
        body.clone()
    };
    Some(ParsedMessage {
        msgtype: msgtype.to_owned(),
        body,
        filename,
        text,
        media,
    })
}

pub fn parse_media(content: &Value) -> Option<MediaDescriptor> {
    let info = content.get("info");
    let mimetype = info
        .and_then(|info| info.get("mimetype"))
        .and_then(Value::as_str)
        .map(str::to_owned);
    let size = info
        .and_then(|info| info.get("size"))
        .and_then(Value::as_u64)
        .and_then(|size| usize::try_from(size).ok());
    if let Some(file) = content.get("file").filter(|file| file.is_object()) {
        let url = file.get("url").and_then(Value::as_str)?.to_owned();
        crate::ids::parse_mxc_uri(&url)?;
        let key = file.get("key").and_then(Value::as_str)?.to_owned();
        let iv = file.get("iv").and_then(Value::as_str)?.to_owned();
        let sha256 = file
            .get("hashes")
            .and_then(|hashes| hashes.get("sha256"))
            .and_then(Value::as_str)
            .map(str::to_owned);
        return Some(MediaDescriptor {
            mxc: url.clone(),
            mimetype,
            size,
            encrypted: Some(EncryptedFile {
                url,
                key,
                iv,
                sha256,
            }),
        });
    }
    let url = content.get("url").and_then(Value::as_str)?.to_owned();
    crate::ids::parse_mxc_uri(&url)?;
    Some(MediaDescriptor {
        mxc: url,
        mimetype,
        size,
        encrypted: None,
    })
}

pub fn parse_device_keys(
    response: &KeysQueryResponse,
    user_id: &str,
    device_id: &str,
) -> Option<DeviceKeys> {
    let device = response
        .device_keys
        .get(user_id)?
        .get(device_id)?
        .as_object()?;
    let keys = device.get("keys")?.as_object()?;
    let curve25519 = keys
        .get(&format!("curve25519:{device_id}"))
        .and_then(Value::as_str)?
        .to_owned();
    let ed25519 = keys
        .get(&format!("ed25519:{device_id}"))
        .and_then(Value::as_str)?
        .to_owned();
    let verified = device
        .get("verified")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    Some(DeviceKeys {
        user_id: user_id.to_owned(),
        device_id: device_id.to_owned(),
        curve25519,
        ed25519,
        verified,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn threads_mentions_and_replacements_are_distinct() {
        let event = json!({
            "event_id": "$e1",
            "type": "m.room.message",
            "sender": "@alice:example.org",
            "content": {
                "msgtype": "m.text",
                "body": "hello",
                "m.mentions": {"user_ids": ["@bot:example.org"]},
                "m.relates_to": {
                    "rel_type": "m.thread",
                    "event_id": "$root",
                    "m.in_reply_to": {"event_id": "$parent"}
                }
            }
        });
        assert_eq!(thread_root(&event), Some("$root"));
        assert!(mentions_bot(content(&event), "@bot:example.org"));
        assert!(!is_replace(&event));
        let edit = json!({
            "type": "m.room.message",
            "content": {
                "msgtype": "m.text",
                "body": "* edited",
                "m.relates_to": {"rel_type": "m.replace", "event_id": "$e1"}
            }
        });
        assert!(is_replace(&edit));
        assert_eq!(thread_root(&edit), None);
    }

    #[test]
    fn media_descriptors_require_mxc_and_parse_encrypted_files() {
        let plain = json!({
            "msgtype": "m.image",
            "body": "photo.png",
            "filename": "photo.png",
            "url": "mxc://example.org/media1",
            "info": {"mimetype": "image/png", "size": 12}
        });
        let parsed = message_content(&plain).unwrap();
        assert!(parsed.text.is_empty());
        let media = parsed.media.unwrap();
        assert_eq!(media.mxc, "mxc://example.org/media1");
        assert!(media.encrypted.is_none());

        let encrypted = json!({
            "msgtype": "m.file",
            "body": "report.pdf",
            "file": {
                "url": "mxc://example.org/media2",
                "key": "key",
                "iv": "iv",
                "hashes": {"sha256": "hash"}
            },
            "info": {"mimetype": "application/pdf", "size": 99}
        });
        let media = message_content(&encrypted).unwrap().media.unwrap();
        assert_eq!(media.encrypted.unwrap().sha256.as_deref(), Some("hash"));

        let bad = json!({"msgtype": "m.image", "body": "x", "url": "https://example.org/x"});
        assert!(message_content(&bad).is_none());
    }

    #[test]
    fn power_levels_require_the_event_level_or_default() {
        let event = json!({
            "type": "m.room.power_levels",
            "content": {
                "users_default": 0,
                "events_default": 0,
                "events": {"m.room.message": 0, "m.room.encrypted": 60},
                "users": {"@bot:example.org": 50}
            }
        });
        let levels = PowerLevels::from_event(&event).unwrap();
        assert!(levels.can_send("@bot:example.org", "m.room.message"));
        assert!(!levels.can_send("@bot:example.org", "m.room.encrypted"));
        assert!(!levels.can_send("@alice:example.org", "m.room.encrypted"));
    }

    #[test]
    fn event_accessors_report_only_present_and_valid_fields() {
        let bare = json!({"type": "m.room.message"});
        assert_eq!(event_id(&bare), None);
        assert_eq!(event_id(&json!({"event_id": ""})), None);
        assert_eq!(event_id(&json!({"event_id": "$e9"})), Some("$e9"));
        assert_eq!(sender(&bare), None);
        assert_eq!(sender(&json!({"sender": ""})), None);
        assert_eq!(sender(&json!({"sender": "@a:b"})), Some("@a:b"));
        assert_eq!(origin_server_ts(&bare), None);
        assert_eq!(origin_server_ts(&json!({"origin_server_ts": 42})), Some(42));
        assert_eq!(event_room_id(&bare), None);
        assert_eq!(event_room_id(&json!({"room_id": "!r:s"})), Some("!r:s"));
        assert!(!is_redacted(&bare));
        assert!(!is_redacted(
            &json!({"unsigned": {"redacted_because": "x"}})
        ));
        assert!(is_redacted(&json!({"unsigned": {"redacted_because": {}}})));

        let relation_event = json!({
            "content": {"m.relates_to": {"rel_type": "m.replace", "event_id": ""}}
        });
        assert!(
            relation(content(&relation_event))
                .unwrap()
                .event_id
                .is_none()
        );
        assert!(is_annotation(&json!({
            "content": {"m.relates_to": {"rel_type": "m.annotation", "event_id": "$a"}}
        })));
        assert!(!is_annotation(&json!({
            "content": {"m.relates_to": {"rel_type": "m.replace", "event_id": "$a"}}
        })));
        assert!(!mentions_bot(
            &json!({"m.mentions": {"user_ids": ["@a:b"]}}),
            "@bot:s"
        ));
        assert!(mentions_bot(
            &json!({"m.mentions": {"user_ids": ["@bot:s"]}}),
            "@bot:s"
        ));

        let member = json!({"type": "m.room.member", "state_key": "@b:s",
            "content": {"membership": "join", "is_direct": true}});
        assert_eq!(member_membership(&member), Some("join"));
        assert_eq!(member_membership(&json!({"type": "m.room.message"})), None);
        assert!(member_is_direct(&member));
        assert!(!member_is_direct(&json!({"content": {}})));
        assert_eq!(member_user_id(&member), Some("@b:s"));
        assert_eq!(member_user_id(&json!({"state_key": "bad"})), None);

        let enc =
            json!({"type": "m.room.encryption", "content": {"algorithm": "m.megolm.v1.aes-sha2"}});
        assert_eq!(encryption_algorithm(&enc), Some("m.megolm.v1.aes-sha2"));
        assert_eq!(
            encryption_algorithm(&json!({"type": "m.room.member"})),
            None
        );

        let direct = json!({
            "@a:s": ["!r1:s", "bad room", "!r2:s"],
            "bad user": ["!r3:s"],
            "@b:s": []
        });
        let rooms = direct_rooms(&direct);
        assert_eq!(rooms.len(), 1);
        assert_eq!(
            rooms["@a:s"],
            BTreeSet::from_iter(["!r1:s".to_owned(), "!r2:s".to_owned()])
        );

        let wrong_type = json!({"msgtype": "m.custom", "body": "x"});
        assert!(message_content(&wrong_type).is_none());
        assert!(message_content(&json!({"body": "x"})).is_none());
    }
}
