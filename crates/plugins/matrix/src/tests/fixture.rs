use axum::{
    Json, Router,
    body::Bytes,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode, header::CONTENT_TYPE},
    response::{IntoResponse, Response},
    routing::{get, post, put},
};
use mercury_matrix_protocol::{
    crypto::{
        self as fixture_crypto, FIXTURE_ALGORITHM, KEY_LEN, NONCE_LEN, b64, decrypt_event_content,
        derived_room_session, device_fingerprint, encrypt_event_content, random_bytes,
    },
    ids::parse_mxc_uri,
    sync::DeviceKeys,
};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, VecDeque},
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{net::TcpListener, sync::Notify, task::JoinHandle};

#[derive(Clone)]
pub(super) struct DeviceKey {
    pub user_id: String,
    pub device_id: String,
    pub curve25519: String,
    pub ed25519: String,
    pub verified: bool,
}

#[derive(Clone, Debug)]
pub(super) struct SentEvent {
    pub room_id: String,
    pub event_type: String,
    pub txn_id: String,
    pub content: Value,
}

#[derive(Clone)]
pub(super) struct RoomFixture {
    pub members: BTreeMap<String, String>,
    pub encrypted: bool,
    pub algorithm: Option<String>,
    pub power: Option<Value>,
    pub baseline_timeline: Vec<Value>,
    pub direct: bool,
}

#[derive(Clone, Debug)]
pub(super) enum SendFailure {
    AcceptThenServerError,
    RateLimit(u64),
    ServerError,
    Forbidden,
    Status(StatusCode, &'static str),
}

#[derive(Clone, Default)]
pub(super) struct Batch {
    pub join: BTreeMap<String, Value>,
    pub invite: BTreeMap<String, Value>,
    pub to_device: Vec<Value>,
    pub account_data: Vec<Value>,
    pub device_lists_changed: Vec<String>,
    pub device_lists_left: Vec<String>,
}

struct QueuedBatch {
    previous: Option<String>,
    response: Value,
}

struct Service {
    token: String,
    user_id: String,
    device_id: String,
    server_name: String,
    whoami_user: Option<String>,
    whoami_device: Option<String>,
    whoami_guest: bool,
    keys: BTreeMap<(String, String), DeviceKey>,
    rooms: BTreeMap<String, RoomFixture>,
    queued: VecDeque<QueuedBatch>,
    delivered: BTreeMap<Option<String>, Value>,
    next_serial: u64,
    tail_token: String,
    backfill: BTreeMap<(String, String), (Vec<Value>, Option<String>)>,
    media: BTreeMap<(String, String), (String, Vec<u8>)>,
    room_keys: BTreeMap<(String, String), [u8; KEY_LEN]>,
    sync_sinces: Vec<Option<String>>,
    sends: Vec<SentEvent>,
    visible_events: Vec<SentEvent>,
    uploads: Vec<(String, String, usize)>,
    downloads: Vec<String>,
    joins: Vec<String>,
    keys_queries: usize,
    whoami_calls: usize,
    media_serial: u64,
    event_serial: u64,
    txn: BTreeMap<(String, String, String), (String, String, String)>,
    send_failures: VecDeque<SendFailure>,
    send_attempts: usize,
    sync_failures: VecDeque<(StatusCode, String)>,
    join_failures: VecDeque<(StatusCode, String)>,
    join_attempts: usize,
    messages_calls: usize,
    deny_join: bool,
    omit_keys: bool,
    versions: Vec<String>,
}

impl Service {
    fn new(user_id: &str, device_id: &str, token: &str, server_name: &str) -> Self {
        let mut keys = BTreeMap::new();
        let key = DeviceKey {
            user_id: user_id.into(),
            device_id: device_id.into(),
            curve25519: format!("curve-{device_id}"),
            ed25519: format!("ed-{device_id}"),
            verified: true,
        };
        keys.insert((user_id.into(), device_id.into()), key);
        Self {
            token: token.into(),
            user_id: user_id.into(),
            device_id: device_id.into(),
            server_name: server_name.into(),
            whoami_user: None,
            whoami_device: None,
            whoami_guest: false,
            keys,
            rooms: BTreeMap::new(),
            queued: VecDeque::new(),
            delivered: BTreeMap::new(),
            next_serial: 1,
            tail_token: "s0".into(),
            backfill: BTreeMap::new(),
            media: BTreeMap::new(),
            room_keys: BTreeMap::new(),
            sync_sinces: Vec::new(),
            sends: Vec::new(),
            visible_events: Vec::new(),
            uploads: Vec::new(),
            downloads: Vec::new(),
            joins: Vec::new(),
            keys_queries: 0,
            whoami_calls: 0,
            media_serial: 0,
            event_serial: 0,
            txn: BTreeMap::new(),
            send_failures: VecDeque::new(),
            send_attempts: 0,
            sync_failures: VecDeque::new(),
            join_failures: VecDeque::new(),
            join_attempts: 0,
            messages_calls: 0,
            deny_join: false,
            omit_keys: false,
            versions: vec!["r0.6.1".into(), "v1.1".into(), "v1.11".into()],
        }
    }
}

#[derive(Clone)]
struct AppState {
    service: Arc<Mutex<Service>>,
    notify: Arc<Notify>,
}

pub(super) struct Fixture {
    pub origin: String,
    pub user_id: String,
    pub device_id: String,
    pub access_token: String,
    pub server_name: String,
    pub scope: String,
    state: AppState,
    task: JoinHandle<()>,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Fixture {
    pub async fn start() -> Self {
        let user_id = "@bot:example.org".to_owned();
        let device_id = "BOTDEV".to_owned();
        let access_token = "matrix-access-token".to_owned();
        let server_name = "example.org".to_owned();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let origin = format!("http://127.0.0.1:{}", address.port());
        let scope = origin.clone();
        let service = Arc::new(Mutex::new(Service::new(
            &user_id,
            &device_id,
            &access_token,
            &server_name,
        )));
        let state = AppState {
            service,
            notify: Arc::new(Notify::new()),
        };
        let app = Router::new()
            .route("/_matrix/client/versions", get(versions))
            .route("/_matrix/client/v3/account/whoami", get(whoami))
            .route("/_matrix/client/v3/keys/query", post(keys_query))
            .route("/_matrix/client/v3/sync", get(sync))
            .route("/_matrix/client/v3/join/{room_id}", post(join))
            .route("/_matrix/client/v3/rooms/{room_id}/messages", get(messages))
            .route(
                "/_matrix/client/v3/rooms/{room_id}/state/m.room.member/{user_id}",
                get(member_state),
            )
            .route(
                "/_matrix/client/v3/rooms/{room_id}/send/{event_type}/{txn_id}",
                put(send_event),
            )
            .route("/_matrix/media/v3/upload", post(upload))
            .route(
                "/_matrix/client/v1/media/download/{server}/{media_id}",
                get(download),
            )
            .with_state(state.clone());
        let task = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        Self {
            origin,
            user_id,
            device_id,
            access_token,
            server_name,
            scope,
            state,
            task,
        }
    }

    fn service(&self) -> std::sync::MutexGuard<'_, Service> {
        self.state.service.lock().unwrap()
    }

    pub fn add_device(&self, user_id: &str, device_id: &str, verified: bool) -> DeviceKey {
        let key = DeviceKey {
            user_id: user_id.into(),
            device_id: device_id.into(),
            curve25519: format!("curve-{device_id}"),
            ed25519: format!("ed-{device_id}"),
            verified,
        };
        self.service()
            .keys
            .insert((user_id.into(), device_id.into()), key.clone());
        key
    }

    pub fn set_device_verified(&self, user_id: &str, device_id: &str, verified: bool) {
        if let Some(key) = self
            .service()
            .keys
            .get_mut(&(user_id.into(), device_id.into()))
        {
            key.verified = verified;
        }
    }

    pub fn set_device_material(
        &self,
        user_id: &str,
        device_id: &str,
        curve25519: &str,
        ed25519: &str,
        verified: bool,
    ) {
        self.service().keys.insert(
            (user_id.into(), device_id.into()),
            DeviceKey {
                user_id: user_id.into(),
                device_id: device_id.into(),
                curve25519: curve25519.into(),
                ed25519: ed25519.into(),
                verified,
            },
        );
    }

    pub fn set_token(&self, token: &str) {
        self.service().token = token.into();
    }

    pub fn set_whoami(&self, user_id: Option<&str>, device_id: Option<&str>, guest: bool) {
        let mut service = self.service();
        service.whoami_user = user_id.map(str::to_owned);
        service.whoami_device = device_id.map(str::to_owned);
        service.whoami_guest = guest;
    }

    pub fn set_omit_keys(&self, omit: bool) {
        self.service().omit_keys = omit;
    }

    pub fn deny_join(&self, deny: bool) {
        self.service().deny_join = deny;
    }

    pub fn set_versions(&self, versions: Vec<String>) {
        self.service().versions = versions;
    }

    pub fn set_stage_only(&self, value: bool) {
        super::set_stage_only(&self.scope, value);
    }

    pub fn device_key(&self, user_id: &str, device_id: &str) -> DeviceKey {
        self.service()
            .keys
            .get(&(user_id.into(), device_id.into()))
            .cloned()
            .expect("fixture device key")
    }

    pub fn device_curve(&self, user_id: &str, device_id: &str) -> String {
        self.device_key(user_id, device_id).curve25519
    }

    pub fn fingerprint(&self, user_id: &str, device_id: &str) -> String {
        let key = self.device_key(user_id, device_id);
        device_fingerprint(&DeviceKeys {
            user_id: key.user_id,
            device_id: key.device_id,
            curve25519: key.curve25519,
            ed25519: key.ed25519,
            verified: key.verified,
        })
    }

    pub fn add_room(&self, room_id: &str, encrypted: bool, direct: bool, members: &[(&str, &str)]) {
        let mut map = BTreeMap::new();
        for (user, membership) in members {
            map.insert((*user).to_owned(), (*membership).to_owned());
        }
        self.service().rooms.insert(
            room_id.into(),
            RoomFixture {
                members: map,
                encrypted,
                algorithm: encrypted.then(|| "m.megolm.v1.aes-sha2".into()),
                power: None,
                baseline_timeline: Vec::new(),
                direct,
            },
        );
    }

    pub fn set_power(&self, room_id: &str, power: Value) {
        self.service()
            .rooms
            .get_mut(room_id)
            .expect("fixture room")
            .power = Some(power);
    }

    pub fn set_baseline_timeline(&self, room_id: &str, events: Vec<Value>) {
        self.service()
            .rooms
            .get_mut(room_id)
            .expect("fixture room")
            .baseline_timeline = events;
    }

    pub fn set_member(&self, room_id: &str, user_id: &str, membership: &str) {
        self.service()
            .rooms
            .get_mut(room_id)
            .expect("fixture room")
            .members
            .insert(user_id.into(), membership.into());
    }

    pub fn set_backfill(&self, room_id: &str, from: &str, chunk: Vec<Value>, end: Option<&str>) {
        self.service().backfill.insert(
            (room_id.into(), from.into()),
            (chunk, end.map(str::to_owned)),
        );
    }

    pub fn push_batch(&self, batch: Batch) -> String {
        let mut service = self.service();
        let previous = service.tail_token.clone();
        let next = format!("s{}", service.next_serial);
        service.next_serial += 1;
        service.tail_token = next.clone();
        let mut response = json!({
            "next_batch": next,
            "rooms": {
                "join": batch.join,
                "invite": batch.invite,
                "leave": {},
            },
            "to_device": {"events": batch.to_device},
            "account_data": {"events": batch.account_data},
            "device_lists": {"changed": batch.device_lists_changed, "left": batch.device_lists_left},
        });
        response["next_batch"] = json!(next);
        service.queued.push_back(QueuedBatch {
            previous: Some(previous),
            response,
        });
        drop(service);
        self.state.notify.notify_waiters();
        next
    }

    pub fn push_timeline(&self, room_id: &str, events: Vec<Value>) -> String {
        let mut batch = Batch::default();
        batch.join.insert(
            room_id.into(),
            json!({"timeline": {"events": events, "limited": false}}),
        );
        self.push_batch(batch)
    }

    pub fn push_limited(&self, room_id: &str, events: Vec<Value>, prev_batch: &str) -> String {
        let mut batch = Batch::default();
        batch.join.insert(
            room_id.into(),
            json!({"timeline": {"events": events, "limited": true, "prev_batch": prev_batch}}),
        );
        self.push_batch(batch)
    }

    pub fn push_to_device(&self, events: Vec<Value>) -> String {
        let batch = Batch {
            to_device: events,
            ..Default::default()
        };
        self.push_batch(batch)
    }

    pub fn push_room_state(&self, room_id: &str, state: Vec<Value>, events: Vec<Value>) -> String {
        let mut batch = Batch::default();
        batch.join.insert(
            room_id.into(),
            json!({"state": {"events": state}, "timeline": {"events": events, "limited": false}}),
        );
        self.push_batch(batch)
    }

    pub fn push_invite(&self, room_id: &str, inviter: &str, is_direct: bool) -> String {
        let mut batch = Batch::default();
        batch.invite.insert(
            room_id.into(),
            json!({
                "invite_state": {"events": [
                    {
                        "type": "m.room.member",
                        "state_key": self.user_id,
                        "sender": inviter,
                        "content": {"membership": "invite", "is_direct": is_direct}
                    }
                ]}
            }),
        );
        self.push_batch(batch)
    }

    pub fn push_send_failure(&self, failure: SendFailure) {
        self.service().send_failures.push_back(failure);
    }

    pub fn push_sync_failure(&self, status: StatusCode, errcode: &str) {
        self.service()
            .sync_failures
            .push_back((status, errcode.into()));
    }

    pub fn push_join_failure(&self, status: StatusCode, errcode: &str) {
        self.service()
            .join_failures
            .push_back((status, errcode.into()));
    }

    pub fn push_custom_batch(&self, response: Value) -> String {
        let mut service = self.service();
        let previous = service.tail_token.clone();
        let next = response["next_batch"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        // Only advance the tail for tokens the plugin would commit; rejected
        // tokens leave the connection polling from the same position.
        if !next.is_empty() && next.len() <= 64 * 1024 && !next.contains('\0') {
            service.tail_token = next.clone();
        }
        service.queued.push_back(QueuedBatch {
            previous: Some(previous),
            response,
        });
        drop(service);
        self.state.notify.notify_waiters();
        next
    }

    pub fn messages_calls(&self) -> usize {
        self.service().messages_calls
    }

    pub fn sync_sinces(&self) -> Vec<Option<String>> {
        self.service().sync_sinces.clone()
    }

    pub fn sends(&self) -> Vec<SentEvent> {
        self.service().sends.clone()
    }

    pub fn visible_events(&self) -> Vec<SentEvent> {
        self.service().visible_events.clone()
    }

    pub fn uploads(&self) -> Vec<(String, String, usize)> {
        self.service().uploads.clone()
    }

    pub fn downloads(&self) -> Vec<String> {
        self.service().downloads.clone()
    }

    pub fn joins(&self) -> Vec<String> {
        self.service().joins.clone()
    }

    pub fn keys_queries(&self) -> usize {
        self.service().keys_queries
    }

    pub fn whoami_calls(&self) -> usize {
        self.service().whoami_calls
    }

    pub fn send_attempts(&self) -> usize {
        self.service().send_attempts
    }

    pub fn join_attempts(&self) -> usize {
        self.service().join_attempts
    }

    pub fn add_media(&self, bytes: &[u8], content_type: &str) -> String {
        let mut service = self.service();
        service.media_serial += 1;
        let media_id = format!("m{}", service.media_serial);
        service.media.insert(
            (self.server_name.clone(), media_id.clone()),
            (content_type.into(), bytes.to_vec()),
        );
        format!("mxc://{}/{}", self.server_name, media_id)
    }

    pub fn media_bytes(&self, url: &str) -> Option<(String, Vec<u8>)> {
        let (server, media_id) = parse_mxc_uri(url)?;
        self.service()
            .media
            .get(&(server.to_owned(), media_id.to_owned()))
            .cloned()
    }

    pub fn encrypt_content_from(
        &self,
        room_id: &str,
        sender: &str,
        sender_device: &str,
        inner: &Value,
    ) -> Value {
        let connection_key = fixture_crypto::connection_key(
            &self.access_token,
            &self.scope,
            &self.user_id,
            &self.device_id,
        );
        let (key, session_id) = derived_room_session(&connection_key, room_id);
        let sender_key = self.device_curve(sender, sender_device);
        encrypt_event_content(&key, &session_id, &sender_key, sender_device, inner).unwrap()
    }

    pub fn encrypt_content_with_key(
        &self,
        room_id: &str,
        sender: &str,
        sender_device: &str,
        inner: &Value,
        session_id: &str,
        key: &[u8; KEY_LEN],
    ) -> Value {
        let sender_key = self.device_curve(sender, sender_device);
        self.service()
            .room_keys
            .insert((room_id.into(), session_id.into()), *key);
        encrypt_event_content(key, session_id, &sender_key, sender_device, inner).unwrap()
    }

    pub fn room_key_event(
        &self,
        room_id: &str,
        sender: &str,
        session_id: &str,
        key: &[u8; KEY_LEN],
    ) -> Value {
        self.service()
            .room_keys
            .insert((room_id.into(), session_id.into()), *key);
        json!({
            "type": "m.room_key",
            "sender": sender,
            "content": {
                "algorithm": FIXTURE_ALGORITHM,
                "room_id": room_id,
                "session_id": session_id,
                "session_key": b64(key),
            }
        })
    }

    pub fn random_room_key() -> [u8; KEY_LEN] {
        random_bytes::<KEY_LEN>()
    }

    pub fn encrypted_event(
        &self,
        event_id: &str,
        room_id: &str,
        sender: &str,
        _sender_device: &str,
        encrypted_content: Value,
    ) -> Value {
        json!({
            "event_id": event_id,
            "type": "m.room.encrypted",
            "sender": sender,
            "room_id": room_id,
            "origin_server_ts": 1_767_000_000_000_i64,
            "content": encrypted_content,
        })
    }

    pub fn encrypt_media(&self, plaintext: &[u8], content_type: &str) -> (Value, usize) {
        let key = random_bytes::<KEY_LEN>();
        let nonce = random_bytes::<NONCE_LEN>();
        let (ciphertext, descriptor) =
            fixture_crypto::encrypt_attachment(&key, nonce, plaintext).unwrap();
        let url = self.add_media(&ciphertext, content_type);
        (
            json!({
                "url": url,
                "key": descriptor.key,
                "iv": descriptor.iv,
                "hashes": {"sha256": descriptor.sha256},
                "v": "v2",
            }),
            plaintext.len(),
        )
    }

    pub fn decrypt_uploaded_media(&self, file: &Value) -> Option<Vec<u8>> {
        let url = file.get("url")?.as_str()?;
        let (_, ciphertext) = self.media_bytes(url)?;
        let key = file.get("key")?.as_str()?;
        let iv = file.get("iv")?.as_str()?;
        let sha = file
            .get("hashes")
            .and_then(|hashes| hashes.get("sha256"))
            .and_then(Value::as_str);
        fixture_crypto::decrypt_attachment(key, iv, sha, &ciphertext).ok()
    }

    pub fn decrypt_sent(&self, event: &SentEvent) -> Value {
        if event.event_type != "m.room.encrypted" {
            return event.content.clone();
        }
        let connection_key = fixture_crypto::connection_key(
            &self.access_token,
            &self.scope,
            &self.user_id,
            &self.device_id,
        );
        let (derived_key, derived_session) = derived_room_session(&connection_key, &event.room_id);
        if let Ok(content) = decrypt_event_content(
            &derived_key,
            &event.content,
            Some(&derived_session),
            None,
            None,
        ) {
            return content;
        }
        for ((room_id, session_id), key) in &self.service().room_keys {
            if room_id == &event.room_id
                && let Ok(content) =
                    decrypt_event_content(key, &event.content, Some(session_id), None, None)
            {
                return content;
            }
        }
        Value::Null
    }
}

fn error(status: StatusCode, code: &str, message: &str) -> Response {
    (status, Json(json!({"errcode": code, "error": message}))).into_response()
}

fn authorized(headers: &HeaderMap, service: &Service) -> bool {
    headers
        .get("authorization")
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value == format!("Bearer {}", service.token))
}

async fn versions(State(state): State<AppState>) -> Response {
    let service = state.service.lock().unwrap();
    Json(json!({"versions": service.versions, "unstable_features": {}})).into_response()
}

async fn whoami(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let mut service = state.service.lock().unwrap();
    if !authorized(&headers, &service) {
        return error(
            StatusCode::UNAUTHORIZED,
            "M_UNKNOWN_TOKEN",
            "Invalid access token",
        );
    }
    service.whoami_calls += 1;
    let user_id = service
        .whoami_user
        .clone()
        .unwrap_or_else(|| service.user_id.clone());
    let device_id = service
        .whoami_device
        .clone()
        .unwrap_or_else(|| service.device_id.clone());
    Json(json!({"user_id": user_id, "device_id": device_id, "is_guest": service.whoami_guest}))
        .into_response()
}

async fn keys_query(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let mut service = state.service.lock().unwrap();
    if !authorized(&headers, &service) {
        return error(
            StatusCode::UNAUTHORIZED,
            "M_UNKNOWN_TOKEN",
            "Invalid access token",
        );
    }
    service.keys_queries += 1;
    if service.omit_keys {
        return Json(json!({"device_keys": {}})).into_response();
    }
    let users: Vec<String> = body["device_keys"]
        .as_object()
        .map(|map| map.keys().cloned().collect())
        .unwrap_or_default();
    let mut device_keys = serde_json::Map::new();
    for user in users {
        let mut devices = serde_json::Map::new();
        for ((key_user, device_id), key) in &service.keys {
            if key_user != &user {
                continue;
            }
            devices.insert(
                device_id.clone(),
                json!({
                    "user_id": key.user_id,
                    "device_id": key.device_id,
                    "algorithms": ["m.olm.v1.curve25519-aes-sha2", "m.megolm.v1.aes-sha2"],
                    "keys": {
                        format!("curve25519:{}", key.device_id): key.curve25519,
                        format!("ed25519:{}", key.device_id): key.ed25519,
                    },
                    "verified": key.verified,
                    "signatures": {},
                }),
            );
        }
        device_keys.insert(user, Value::Object(devices));
    }
    Json(json!({"device_keys": device_keys})).into_response()
}

fn baseline_response(service: &Service) -> Value {
    let mut join = serde_json::Map::new();
    let mut direct = BTreeMap::<String, Vec<String>>::new();
    for (room_id, room) in &service.rooms {
        let mut state = Vec::new();
        for (user, membership) in &room.members {
            let mut content = json!({"membership": membership});
            if room.direct && user == &service.user_id {
                content["is_direct"] = json!(true);
            }
            state.push(json!({
                "type": "m.room.member",
                "state_key": user,
                "sender": user,
                "content": content,
            }));
        }
        if room.encrypted {
            state.push(json!({
                "type": "m.room.encryption",
                "state_key": "",
                "sender": service.user_id,
                "content": {"algorithm": room.algorithm.clone().unwrap_or_else(|| "m.megolm.v1.aes-sha2".into())},
            }));
        }
        if let Some(power) = &room.power {
            state.push(json!({
                "type": "m.room.power_levels",
                "state_key": "",
                "sender": service.user_id,
                "content": power,
            }));
        }
        join.insert(
            room_id.clone(),
            json!({
                "state": {"events": state},
                "timeline": {"events": room.baseline_timeline, "limited": false},
                "account_data": {"events": []},
            }),
        );
        if room.direct {
            direct
                .entry(service.user_id.clone())
                .or_default()
                .push(room_id.clone());
        }
    }
    let account_data = if direct.is_empty() {
        Vec::new()
    } else {
        vec![json!({"type": "m.direct", "content": direct})]
    };
    json!({
        "next_batch": "s0",
        "rooms": {"join": join, "invite": {}, "leave": {}},
        "to_device": {"events": []},
        "account_data": {"events": account_data},
        "device_lists": {"changed": [], "left": []},
    })
}

async fn sync(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<BTreeMap<String, String>>,
) -> Response {
    let since = query.get("since").cloned();
    {
        let mut service = state.service.lock().unwrap();
        if !authorized(&headers, &service) {
            return error(
                StatusCode::UNAUTHORIZED,
                "M_UNKNOWN_TOKEN",
                "Invalid access token",
            );
        }
        service.sync_sinces.push(since.clone());
        if let Some((status, code)) = service.sync_failures.pop_front() {
            return error(status, &code, "fixture sync failure");
        }
        if since.is_none() {
            if let Some(response) = service.delivered.get(&None) {
                return Json(response.clone()).into_response();
            }
            let response = baseline_response(&service);
            service.delivered.insert(None, response.clone());
            return Json(response).into_response();
        }
        let token = since.clone().unwrap();
        if let Some(position) = service
            .queued
            .iter()
            .position(|batch| batch.previous.as_deref() == Some(token.as_str()))
        {
            let batch = service.queued.remove(position).unwrap();
            service
                .delivered
                .insert(Some(token.clone()), batch.response.clone());
            return Json(batch.response).into_response();
        }
        if let Some(response) = service.delivered.get(&Some(token.clone())) {
            return Json(response.clone()).into_response();
        }
    }
    let _ = tokio::time::timeout(Duration::from_millis(100), state.notify.notified()).await;
    let mut service = state.service.lock().unwrap();
    let token = since.unwrap_or_default();
    if let Some(position) = service
        .queued
        .iter()
        .position(|batch| batch.previous.as_deref() == Some(token.as_str()))
    {
        let batch = service.queued.remove(position).unwrap();
        service
            .delivered
            .insert(Some(token), batch.response.clone());
        return Json(batch.response).into_response();
    }
    Json(json!({"next_batch": token})).into_response()
}

async fn join(
    State(state): State<AppState>,
    Path(room_id): Path<String>,
    headers: HeaderMap,
) -> Response {
    let mut service = state.service.lock().unwrap();
    if !authorized(&headers, &service) {
        return error(
            StatusCode::UNAUTHORIZED,
            "M_UNKNOWN_TOKEN",
            "Invalid access token",
        );
    }
    service.join_attempts += 1;
    if let Some((status, code)) = service.join_failures.pop_front() {
        return error(status, &code, "fixture join failure");
    }
    if service.deny_join {
        return error(StatusCode::FORBIDDEN, "M_FORBIDDEN", "Join refused");
    }
    service.joins.push(room_id.clone());
    let user = service.user_id.clone();
    let room = service
        .rooms
        .entry(room_id.clone())
        .or_insert_with(|| RoomFixture {
            members: BTreeMap::new(),
            encrypted: false,
            algorithm: None,
            power: None,
            baseline_timeline: Vec::new(),
            direct: false,
        });
    room.members.insert(user, "join".into());
    Json(json!({"room_id": room_id})).into_response()
}

async fn messages(
    State(state): State<AppState>,
    Path(room_id): Path<String>,
    Query(query): Query<BTreeMap<String, String>>,
    headers: HeaderMap,
) -> Response {
    let mut service = state.service.lock().unwrap();
    if !authorized(&headers, &service) {
        return error(
            StatusCode::UNAUTHORIZED,
            "M_UNKNOWN_TOKEN",
            "Invalid access token",
        );
    }
    service.messages_calls += 1;
    let from = query.get("from").cloned().unwrap_or_default();
    let Some((chunk, end)) = service.backfill.get(&(room_id.clone(), from.clone())) else {
        return error(StatusCode::FORBIDDEN, "M_FORBIDDEN", "History unavailable");
    };
    Json(json!({"start": from, "end": end, "chunk": chunk, "state": []})).into_response()
}

async fn member_state(
    State(state): State<AppState>,
    Path((room_id, user_id)): Path<(String, String)>,
    headers: HeaderMap,
) -> Response {
    let service = state.service.lock().unwrap();
    if !authorized(&headers, &service) {
        return error(
            StatusCode::UNAUTHORIZED,
            "M_UNKNOWN_TOKEN",
            "Invalid access token",
        );
    }
    let Some(membership) = service
        .rooms
        .get(&room_id)
        .and_then(|room| room.members.get(&user_id))
    else {
        return error(StatusCode::NOT_FOUND, "M_NOT_FOUND", "Membership unknown");
    };
    Json(json!({"membership": membership})).into_response()
}

async fn send_event(
    State(state): State<AppState>,
    Path((room_id, event_type, txn_id)): Path<(String, String, String)>,
    headers: HeaderMap,
    Json(content): Json<Value>,
) -> Response {
    let mut service = state.service.lock().unwrap();
    if !authorized(&headers, &service) {
        return error(
            StatusCode::UNAUTHORIZED,
            "M_UNKNOWN_TOKEN",
            "Invalid access token",
        );
    }
    service.send_attempts += 1;
    let mut lose_response = false;
    if let Some(failure) = service.send_failures.pop_front() {
        match failure {
            SendFailure::RateLimit(ms) => {
                return (
                    StatusCode::TOO_MANY_REQUESTS,
                    Json(json!({"errcode": "M_LIMIT_EXCEEDED", "retry_after_ms": ms})),
                )
                    .into_response();
            }
            SendFailure::ServerError => {
                return error(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "M_UNKNOWN",
                    "fixture failure",
                );
            }
            SendFailure::Forbidden => {
                return error(StatusCode::FORBIDDEN, "M_FORBIDDEN", "fixture refusal");
            }
            SendFailure::AcceptThenServerError => lose_response = true,
            SendFailure::Status(status, code) => {
                return error(status, code, "fixture send failure");
            }
        }
    }
    let membership = service
        .rooms
        .get(&room_id)
        .and_then(|room| room.members.get(&service.user_id))
        .cloned();
    if membership.as_deref() != Some("join") {
        return error(StatusCode::FORBIDDEN, "M_FORBIDDEN", "Not joined");
    }
    let hash = fixture_crypto::hex(&fixture_crypto::sha256(
        format!("{event_type}\n{content}").as_bytes(),
    ));
    let key = (service.device_id.clone(), room_id.clone(), txn_id.clone());
    if let Some((stored_type, stored_hash, event_id)) = service.txn.get(&key).cloned() {
        if stored_type != event_type || stored_hash != hash {
            return error(
                StatusCode::BAD_REQUEST,
                "M_INVALID_PARAM",
                "Transaction reused",
            );
        }
        service.sends.push(SentEvent {
            room_id,
            event_type,
            txn_id,
            content,
        });
        if lose_response {
            return error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "M_UNKNOWN",
                "lost response",
            );
        }
        return Json(json!({"event_id": event_id})).into_response();
    }
    service.event_serial += 1;
    let event_id = format!("$sent{}", service.event_serial);
    service
        .txn
        .insert(key, (event_type.clone(), hash, event_id.clone()));
    let sent = SentEvent {
        room_id: room_id.clone(),
        event_type: event_type.clone(),
        txn_id: txn_id.clone(),
        content: content.clone(),
    };
    service.sends.push(sent.clone());
    service.visible_events.push(sent);
    if lose_response {
        return error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "M_UNKNOWN",
            "lost response",
        );
    }
    Json(json!({"event_id": event_id})).into_response()
}

async fn upload(
    State(state): State<AppState>,
    Query(query): Query<BTreeMap<String, String>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let mut service = state.service.lock().unwrap();
    if !authorized(&headers, &service) {
        return error(
            StatusCode::UNAUTHORIZED,
            "M_UNKNOWN_TOKEN",
            "Invalid access token",
        );
    }
    let filename = query
        .get("filename")
        .cloned()
        .unwrap_or_else(|| "file".into());
    let content_type = headers
        .get(CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("application/octet-stream")
        .to_owned();
    service.media_serial += 1;
    let media_id = format!("m{}", service.media_serial);
    service
        .uploads
        .push((filename, content_type.clone(), body.len()));
    let server_name = service.server_name.clone();
    service.media.insert(
        (server_name, media_id.clone()),
        (content_type, body.to_vec()),
    );
    Json(json!({"content_uri": format!("mxc://{}/{}", service.server_name, media_id)}))
        .into_response()
}

async fn download(
    State(state): State<AppState>,
    Path((server, media_id)): Path<(String, String)>,
    headers: HeaderMap,
) -> Response {
    let mut service = state.service.lock().unwrap();
    if !authorized(&headers, &service) {
        return error(
            StatusCode::UNAUTHORIZED,
            "M_UNKNOWN_TOKEN",
            "Invalid access token",
        );
    }
    service.downloads.push(format!("{server}/{media_id}"));
    let Some((content_type, bytes)) = service.media.get(&(server, media_id)).cloned() else {
        return error(StatusCode::NOT_FOUND, "M_NOT_FOUND", "Media missing");
    };
    ([(CONTENT_TYPE, content_type)], bytes).into_response()
}
