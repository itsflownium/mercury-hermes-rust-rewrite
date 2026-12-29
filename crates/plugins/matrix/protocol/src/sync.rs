//! Bounded Matrix sync and media response shapes.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct SyncResponse {
    pub next_batch: String,
    #[serde(default)]
    pub rooms: Rooms,
    #[serde(default)]
    pub account_data: AccountData,
    #[serde(default)]
    pub to_device: ToDevice,
    #[serde(default)]
    pub device_lists: DeviceLists,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct Rooms {
    #[serde(default)]
    pub join: BTreeMap<String, JoinedRoom>,
    #[serde(default)]
    pub invite: BTreeMap<String, InvitedRoom>,
    #[serde(default)]
    pub leave: BTreeMap<String, Value>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct JoinedRoom {
    #[serde(default)]
    pub state: EventList,
    #[serde(default)]
    pub timeline: Timeline,
    #[serde(default)]
    pub account_data: AccountData,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct InvitedRoom {
    #[serde(default)]
    pub invite_state: EventList,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct EventList {
    #[serde(default)]
    pub events: Vec<Value>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct Timeline {
    #[serde(default)]
    pub events: Vec<Value>,
    #[serde(default)]
    pub limited: bool,
    #[serde(default)]
    pub prev_batch: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct AccountData {
    #[serde(default)]
    pub events: Vec<Value>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct ToDevice {
    #[serde(default)]
    pub events: Vec<Value>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct DeviceLists {
    #[serde(default)]
    pub changed: Vec<String>,
    #[serde(default)]
    pub left: Vec<String>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct WhoAmI {
    pub user_id: String,
    pub device_id: Option<String>,
    #[serde(default)]
    pub is_guest: bool,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct MessagesResponse {
    #[serde(default)]
    pub start: Option<String>,
    #[serde(default)]
    pub end: Option<String>,
    #[serde(default)]
    pub chunk: Vec<Value>,
    #[serde(default)]
    pub state: Vec<Value>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct KeysQueryResponse {
    #[serde(default)]
    pub device_keys: BTreeMap<String, BTreeMap<String, Value>>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct UploadResponse {
    pub content_uri: String,
}

#[derive(Clone, Debug, Deserialize)]
pub struct SendEventResponse {
    pub event_id: String,
}

#[derive(Clone, Debug, Deserialize)]
pub struct JoinResponse {
    #[serde(default)]
    pub room_id: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct DeviceKeys {
    pub user_id: String,
    pub device_id: String,
    pub curve25519: String,
    pub ed25519: String,
    pub verified: bool,
}
