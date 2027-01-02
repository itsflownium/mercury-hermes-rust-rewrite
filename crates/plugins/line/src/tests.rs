use axum::{
    Json, Router,
    extract::State,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use mercury_gateway_core::{
    RunningGateway,
    messaging::{
        DeliveryBody, DeliveryIntent, EnrollmentCredential, Message, PreparationFailure, Room,
        RoomKind,
        test_support::{Model, dispatch},
    },
};
use ring::hmac;
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    path::Path,
    sync::{Arc, Mutex},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::{net::TcpListener, task::JoinHandle};

const BOT_ID: &str = "Ubot-fixture";
const ACCESS_TOKEN: &str = "line-channel-access-token";
const CHANNEL_SECRET: &str = "line-channel-secret";
const ALICE: &str = "Ualice";
const BOB: &str = "Ubob";
const GROUP: &str = "Cgroup";

#[derive(Clone, Debug)]
struct ReplySent {
    token: String,
    messages: Vec<Value>,
}

#[derive(Clone, Debug)]
struct PushSent {
    to: String,
    messages: Vec<Value>,
    retry_key: String,
}

#[derive(Default)]
struct Service {
    serial: u64,
    replies: Vec<ReplySent>,
    pushes: Vec<PushSent>,
    consumed_tokens: HashSet<String>,
    push_keys: HashMap<String, String>,
    quota: Option<u64>,
    consumption: u64,
    reply_failure: Option<(u16, String)>,
    accept_then_fail_reply: bool,
    accept_then_fail_push: bool,
    duplicate_push: bool,
    conflict_without_evidence: bool,
    malformed_reply_success: bool,
}

struct Fixture {
    origin: String,
    service: Arc<Mutex<Service>>,
    task: JoinHandle<()>,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Fixture {
    async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let origin = format!("http://127.0.0.1:{port}");
        let service = Arc::new(Mutex::new(Service::default()));
        let app = Router::new()
            .route("/v2/bot/info", get(bot_info))
            .route("/v2/bot/message/reply", post(reply))
            .route("/v2/bot/message/push", post(push))
            .route("/v2/bot/message/quota", get(quota))
            .route("/v2/bot/message/quota/consumption", get(consumption))
            .with_state(service.clone());
        let task = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        Self {
            origin,
            service,
            task,
        }
    }

    fn origin(&self) -> &str {
        &self.origin
    }

    fn sign(&self, body: &[u8]) -> String {
        sign_with(CHANNEL_SECRET, body)
    }

    fn replies(&self) -> Vec<ReplySent> {
        self.service.lock().unwrap().replies.clone()
    }

    fn take_replies(&self) -> Vec<ReplySent> {
        std::mem::take(&mut self.service.lock().unwrap().replies)
    }

    fn pushes(&self) -> Vec<PushSent> {
        self.service.lock().unwrap().pushes.clone()
    }

    fn take_pushes(&self) -> Vec<PushSent> {
        std::mem::take(&mut self.service.lock().unwrap().pushes)
    }

    fn set_quota(&self, limit: Option<u64>, consumption: u64) {
        let mut service = self.service.lock().unwrap();
        service.quota = limit;
        service.consumption = consumption;
    }

    fn set_reply_failure(&self, failure: Option<(u16, String)>) {
        self.service.lock().unwrap().reply_failure = failure;
    }

    fn set_accept_then_fail_reply(&self, value: bool) {
        self.service.lock().unwrap().accept_then_fail_reply = value;
    }

    fn set_accept_then_fail_push(&self, value: bool) {
        self.service.lock().unwrap().accept_then_fail_push = value;
    }

    fn set_duplicate_push(&self, value: bool) {
        self.service.lock().unwrap().duplicate_push = value;
    }

    fn set_conflict_without_evidence(&self, value: bool) {
        self.service.lock().unwrap().conflict_without_evidence = value;
    }

    fn set_malformed_reply_success(&self, value: bool) {
        self.service.lock().unwrap().malformed_reply_success = value;
    }
}

fn sign_with(secret: &str, body: &[u8]) -> String {
    let key = hmac::Key::new(hmac::HMAC_SHA256, secret.as_bytes());
    let tag = hmac::sign(&key, body);
    STANDARD.encode(tag.as_ref())
}

fn authorized(headers: &HeaderMap) -> bool {
    headers
        .get("authorization")
        .and_then(|value| value.to_str().ok())
        == Some(&format!("Bearer {ACCESS_TOKEN}"))
}

fn error_response(status: u16, message: &str) -> Response {
    (
        StatusCode::from_u16(status).unwrap(),
        Json(json!({"message": message})),
    )
        .into_response()
}

async fn bot_info(State(_): State<Arc<Mutex<Service>>>, headers: HeaderMap) -> Response {
    if !authorized(&headers) {
        return error_response(401, "Invalid access token");
    }
    Json(json!({
        "userId": BOT_ID,
        "basicId": "@fixture",
        "displayName": "Fixture Bot",
        "chatMode": "chat",
        "markAsReadMode": "manual"
    }))
    .into_response()
}

async fn reply(
    State(service): State<Arc<Mutex<Service>>>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    if !authorized(&headers) {
        return error_response(401, "Invalid access token");
    }
    let Some(token) = body["replyToken"]
        .as_str()
        .filter(|token| !token.is_empty())
    else {
        return error_response(400, "Invalid reply token");
    };
    let messages = body["messages"].as_array().cloned().unwrap_or_default();
    let mut service = service.lock().unwrap();
    if let Some((status, message)) = service.reply_failure.take() {
        return error_response(status, &message);
    }
    if service.consumed_tokens.contains(token) {
        return error_response(400, "Invalid reply token");
    }
    service.consumed_tokens.insert(token.to_owned());
    service.serial += 1;
    let request_id = format!("line-reply-{}", service.serial);
    service.replies.push(ReplySent {
        token: token.to_owned(),
        messages,
    });
    if service.accept_then_fail_reply {
        return error_response(500, "fixture lost response");
    }
    if service.malformed_reply_success {
        return (
            StatusCode::OK,
            [("x-line-request-id", request_id)],
            "{not json",
        )
            .into_response();
    }
    (
        StatusCode::OK,
        [("x-line-request-id", request_id)],
        Json(json!({})),
    )
        .into_response()
}

fn valid_retry_key(value: &str) -> bool {
    value.len() == 36
        && value.as_bytes().iter().enumerate().all(|(index, byte)| {
            if matches!(index, 8 | 13 | 18 | 23) {
                *byte == b'-'
            } else {
                byte.is_ascii_hexdigit()
            }
        })
}

async fn push(
    State(service): State<Arc<Mutex<Service>>>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    if !authorized(&headers) {
        return error_response(401, "Invalid access token");
    }
    let Some(retry_key) = headers
        .get("x-line-retry-key")
        .and_then(|value| value.to_str().ok())
        .filter(|value| valid_retry_key(value))
    else {
        return error_response(400, "Invalid retry key");
    };
    let Some(to) = body["to"].as_str().filter(|to| !to.is_empty()) else {
        return error_response(400, "Invalid recipient");
    };
    let messages = body["messages"].as_array().cloned().unwrap_or_default();
    let mut service = service.lock().unwrap();
    service.pushes.push(PushSent {
        to: to.to_owned(),
        messages,
        retry_key: retry_key.to_owned(),
    });
    if service.duplicate_push {
        return (
            StatusCode::CONFLICT,
            Json(json!({
                "message": "The retry key is already accepted",
                "sentMessages": [{"id": "line-push-duplicate", "quoteToken": "q"}]
            })),
        )
            .into_response();
    }
    if service.conflict_without_evidence {
        return StatusCode::CONFLICT.into_response();
    }
    if let Some(id) = service.push_keys.get(retry_key).cloned() {
        return (
            StatusCode::CONFLICT,
            Json(json!({
                "message": "The retry key is already accepted",
                "sentMessages": [{"id": id, "quoteToken": "q"}]
            })),
        )
            .into_response();
    }
    if let Some(limit) = service.quota
        && service.consumption >= limit
    {
        return error_response(429, "You have reached your monthly limit.");
    }
    service.serial += 1;
    let id = format!("line-push-{}", service.serial);
    service.push_keys.insert(retry_key.to_owned(), id.clone());
    service.consumption += 1;
    if service.accept_then_fail_push {
        return error_response(500, "fixture lost response");
    }
    Json(json!({"sentMessages": [{"id": id, "quoteToken": "q"}]})).into_response()
}

async fn quota(State(service): State<Arc<Mutex<Service>>>, headers: HeaderMap) -> Response {
    if !authorized(&headers) {
        return error_response(401, "Invalid access token");
    }
    let service = service.lock().unwrap();
    match service.quota {
        Some(limit) => Json(json!({"type": "limited", "value": limit})).into_response(),
        None => Json(json!({"type": "none"})).into_response(),
    }
}

async fn consumption(State(service): State<Arc<Mutex<Service>>>, headers: HeaderMap) -> Response {
    if !authorized(&headers) {
        return error_response(401, "Invalid access token");
    }
    let service = service.lock().unwrap();
    Json(json!({"totalUsage": service.consumption})).into_response()
}

fn install_line_package(root: &Path) {
    use mercury_engine::plugins::{Installed, PluginProvenance, PluginSource, updates};
    let sha = "a".repeat(40);
    let rows = vec![json!([
        "line",
        "LINE fixture",
        "platform",
        "https://example.test/line",
        "LINE",
        "https://example.test/fixtures/plugins",
        sha,
        "line",
        [],
        false
    ])];
    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    std::io::Write::write_all(&mut encoder, &serde_json::to_vec(&rows).unwrap()).unwrap();
    let gz = encoder.finish().unwrap();
    std::fs::create_dir_all(root.join("plugins")).unwrap();
    std::fs::write(root.join("plugins/catalog.json.gz"), gz).unwrap();
    let row = updates::catalog_for_review(root)
        .unwrap()
        .into_iter()
        .find(|row| row.name == "line")
        .unwrap();
    let source = PluginSource::from_catalog(&row.entry).unwrap();
    let checkout = root.join("plugins/line");
    std::fs::create_dir_all(&checkout).unwrap();
    std::fs::write(
        checkout.join("plugin.yaml"),
        "name: line\nversion: 2.0.1\ndescription: Fixture\n",
    )
    .unwrap();
    std::fs::write(checkout.join("__init__.py"), "").unwrap();
    let generation = "generation-0123456789abcdef";
    let packages = root
        .join("plugin-data/line/python-package-generations")
        .join(generation);
    std::fs::create_dir_all(&packages).unwrap();
    let provenance = PluginProvenance::capture(source, &checkout, &[], Some(&packages)).unwrap();
    let installed = Installed {
        name: "line".into(),
        title: "LINE".into(),
        version: "2.0.1".into(),
        description: "Fixture".into(),
        sha: row.entry.sha,
        enabled: true,
        servers: vec!["python".into()],
        skills: vec![],
        revision: 0,
        python_package_generation: Some(generation.into()),
        provenance: Some(provenance),
    };
    std::fs::write(
        root.join("plugins/installed.json"),
        serde_json::to_vec_pretty(&vec![installed]).unwrap(),
    )
    .unwrap();
}

fn base_settings(fixture: &Fixture) -> Value {
    json!({
        "bot_id": BOT_ID,
        "api_origin": fixture.origin(),
        "receiver_bind": "127.0.0.1:0",
        "access": {
            "users": [ALICE, BOB],
            "rooms": { GROUP: {"mention_required": false, "tools": true} }
        }
    })
}

fn with_extra(mut settings: Value, extra: Value) -> Value {
    if let (Some(base), Some(extra)) = (settings.as_object_mut(), extra.as_object()) {
        for (key, value) in extra {
            base.insert(key.clone(), value.clone());
        }
    }
    settings
}

async fn configure_and_enroll(gateway: &RunningGateway, name: &str, settings: Value) -> Value {
    dispatch(
        gateway,
        "messaging.profile.line.create",
        &json!({"name": name, "settings": settings}),
        true,
    )
    .await
    .unwrap();
    let lease = gateway
        .begin_adapter_enrollment(name, Duration::from_secs(60))
        .await
        .unwrap();
    let credential = json!({
        "channel_access_token": ACCESS_TOKEN,
        "channel_secret": CHANNEL_SECRET
    })
    .to_string();
    gateway
        .complete_adapter_enrollment(
            name,
            &lease.id,
            EnrollmentCredential::new(credential).unwrap(),
        )
        .await
        .unwrap();
    wait_status(gateway, |status| {
        status["verification"][name]["ready"] == true
    })
    .await
}

async fn wait_status(gateway: &RunningGateway, predicate: impl Fn(&Value) -> bool) -> Value {
    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            let status = gateway.messaging_status().await.unwrap();
            if predicate(&status) {
                return status;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("LINE gateway status condition")
}

async fn wait_replies(fixture: &Fixture, count: usize) {
    tokio::time::timeout(Duration::from_secs(15), async {
        while fixture.replies().len() < count {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("LINE fixture replies");
}

async fn wait_pushes(fixture: &Fixture, count: usize) {
    tokio::time::timeout(Duration::from_secs(15), async {
        while fixture.pushes().len() < count {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("LINE fixture pushes");
}

async fn wait_requests(model: &Model, count: usize) {
    tokio::time::timeout(Duration::from_secs(15), async {
        while model.requests().len() < count {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("LINE model requests");
}

async fn wait_delivery(gateway: &RunningGateway, predicate: impl Fn(&Value) -> bool) -> Value {
    wait_status(gateway, |status| {
        status["deliveries"]
            .as_array()
            .is_some_and(|rows| rows.iter().any(|row| predicate(row)))
    })
    .await
}

fn receiver_url(status: &Value, name: &str) -> String {
    status["verification"][name]["receiver_address"]
        .as_str()
        .unwrap()
        .to_owned()
}

fn input_row<'a>(status: &'a Value, id: &str) -> &'a Value {
    status["input"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == id)
        .unwrap_or_else(|| panic!("input row {id} missing from {status}"))
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64
}

fn event_message(
    webhook_event: &str,
    message_id: &str,
    source: Value,
    text: &str,
    reply_token: &str,
    timestamp: i64,
) -> Value {
    json!({
        "type": "message",
        "webhookEventId": webhook_event,
        "timestamp": timestamp,
        "source": source,
        "replyToken": reply_token,
        "message": {"type": "text", "id": message_id, "text": text}
    })
}

async fn post_signed(fixture: &Fixture, url: &str, body: &Value) -> reqwest::Response {
    let bytes = serde_json::to_vec(body).unwrap();
    let signature = fixture.sign(&bytes);
    post_raw(url, &bytes, &signature).await
}

async fn post_raw(url: &str, body: &[u8], signature: &str) -> reqwest::Response {
    reqwest::Client::new()
        .post(url)
        .header("x-line-signature", signature)
        .header("content-type", "application/json")
        .body(body.to_vec())
        .send()
        .await
        .unwrap()
}

fn model() -> impl std::future::Future<Output = Model> {
    async { Model::new().await.with_stock_adapter(crate::STOCK_ADAPTER) }
}

#[test]
fn settings_require_an_enabled_trusted_line_package() {
    let root = tempfile::tempdir().unwrap();
    let settings = json!({"bot_id": BOT_ID});
    assert!(crate::configure(root.path(), settings.clone()).is_err());
    install_line_package(root.path());
    assert!(crate::configure(root.path(), settings.clone()).is_ok());
    let mut installed: Vec<mercury_engine::plugins::Installed> =
        serde_json::from_slice(&std::fs::read(root.path().join("plugins/installed.json")).unwrap())
            .unwrap();
    installed[0].enabled = false;
    std::fs::write(
        root.path().join("plugins/installed.json"),
        serde_json::to_vec(&installed).unwrap(),
    )
    .unwrap();
    assert!(crate::configure(root.path(), settings.clone()).is_err());
    installed[0].enabled = true;
    std::fs::write(
        root.path().join("plugins/installed.json"),
        serde_json::to_vec(&installed).unwrap(),
    )
    .unwrap();
    std::fs::write(root.path().join("plugins/line/__init__.py"), "tampered").unwrap();
    assert!(crate::configure(root.path(), settings).is_err());
}

#[test]
fn prepare_strips_markdown_and_rejects_attachments() {
    let room = Room {
        kind: RoomKind::Direct,
        chat: ALICE.into(),
        thread: None,
    };
    let intent = DeliveryIntent {
        id: "reply-1".into(),
        room: room.clone(),
        reply_anchor: Some("evt-1".into()),
        edit_target: None,
        body: DeliveryBody::Reply(Message::text("**bold** [link](https://x.com)")),
    };
    let parts = crate::delivery::prepare(&intent).unwrap();
    assert_eq!(parts.len(), 1);
    let DeliveryBody::Reply(message) = &parts[0].body else {
        panic!("expected text reply");
    };
    assert_eq!(message.text, "bold link (https://x.com)");
    let mut attachment = Message::text("file");
    attachment
        .attachments
        .push(serde_json::from_value(json!({"id": "file-1", "name": "result.txt"})).unwrap());
    let intent = DeliveryIntent {
        body: DeliveryBody::Reply(attachment),
        ..intent
    };
    assert_eq!(
        crate::delivery::prepare(&intent).unwrap_err(),
        PreparationFailure::Unsupported
    );
    let chunks = crate::delivery::split_for_line(&"x".repeat(30_000));
    assert_eq!(chunks.len(), 5);
    assert!(chunks.iter().all(|chunk| chunk.chars().count() <= 4_500));
    assert!(chunks.last().unwrap().ends_with('…'));
}

#[tokio::test]
async fn line_signed_batch_routes_dm_and_group_and_replays_after_restart() {
    let root = tempfile::tempdir().unwrap();
    install_line_package(root.path());
    let fixture = Fixture::start().await;
    let model = model().await;
    let gateway = model.gateway(root.path(), vec![]).await;
    let settings = with_extra(base_settings(&fixture), json!({"reply_token_ttl_ms": 5000}));
    let status = configure_and_enroll(&gateway, "line-one", settings).await;
    assert_eq!(
        status["verification"]["line-one"]["package_version"],
        "2.0.1"
    );
    let url = receiver_url(&status, "line-one");
    let timestamp = now_ms();
    let batch = json!({
        "destination": BOT_ID,
        "events": [
            event_message(
                "evt-dm-1",
                "msg-dm-1",
                json!({"type": "user", "userId": ALICE}),
                "hello",
                "token-dm-1",
                timestamp
            ),
            event_message(
                "evt-group-1",
                "msg-group-1",
                json!({"type": "group", "groupId": GROUP, "userId": BOB}),
                "group hello",
                "token-group-1",
                timestamp
            )
        ]
    });
    let response = post_signed(&fixture, &url, &batch).await;
    assert_eq!(response.status().as_u16(), 200);
    wait_replies(&fixture, 2).await;
    let replies = fixture.take_replies();
    let dm = replies
        .iter()
        .find(|reply| reply.token == "token-dm-1")
        .unwrap();
    assert_eq!(dm.messages[0]["text"], "answer hello");
    let group = replies
        .iter()
        .find(|reply| reply.token == "token-group-1")
        .unwrap();
    assert_eq!(group.messages[0]["text"], "answer group hello");
    assert!(fixture.pushes().is_empty());
    let status = wait_status(&gateway, |status| {
        status["input"].as_array().is_some_and(|rows| {
            rows.iter()
                .any(|row| row["id"] == "evt-dm-1" && row["state"] == "done")
                && rows
                    .iter()
                    .any(|row| row["id"] == "evt-group-1" && row["state"] == "done")
        })
    })
    .await;
    let turns = model.requests().len();
    let deliveries = status["deliveries"].as_array().unwrap().len();
    gateway.shutdown().await.unwrap();

    let resumed = model.gateway(root.path(), vec![]).await;
    let status = wait_status(&resumed, |status| {
        status["verification"]["line-one"]["ready"] == true
    })
    .await;
    assert_eq!(
        status["verification"]["line-one"]["package_version"],
        "2.0.1"
    );
    let url = receiver_url(&status, "line-one");
    let replay = post_signed(&fixture, &url, &batch).await;
    assert_eq!(replay.status().as_u16(), 200);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(fixture.replies().is_empty());
    assert_eq!(model.requests().len(), turns);
    let status = resumed.messaging_status().await.unwrap();
    assert_eq!(status["deliveries"].as_array().unwrap().len(), deliveries);
    assert_eq!(input_row(&status, "evt-dm-1")["state"], "done");
    assert_eq!(input_row(&status, "evt-group-1")["state"], "done");

    let followup = json!({
        "destination": BOT_ID,
        "events": [event_message(
            "evt-dm-2",
            "msg-dm-2",
            json!({"type": "user", "userId": ALICE}),
            "after reconnect",
            "token-dm-2",
            now_ms()
        )]
    });
    let response = post_signed(&fixture, &url, &followup).await;
    assert_eq!(response.status().as_u16(), 200);
    wait_replies(&fixture, 1).await;
    let reply = fixture.take_replies().remove(0);
    assert_eq!(reply.token, "token-dm-2");
    assert_eq!(reply.messages[0]["text"], "answer after reconnect");
    assert_eq!(model.requests().len(), turns + 1);

    resumed.enable_adapter("line-one", false).await.unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;
    let disabled = reqwest::Client::new()
        .post(&url)
        .header("x-line-signature", fixture.sign(b"{}"))
        .body(b"{}".to_vec())
        .send()
        .await;
    assert!(disabled.is_err() || !disabled.unwrap().status().is_success());
    assert_eq!(model.requests().len(), turns + 1);
    resumed.shutdown().await.unwrap();
}

#[tokio::test]
async fn line_rejects_invalid_signature_destination_and_handles_empty_verification() {
    let root = tempfile::tempdir().unwrap();
    install_line_package(root.path());
    let fixture = Fixture::start().await;
    let model = model().await;
    let gateway = model.gateway(root.path(), vec![]).await;
    let settings = with_extra(base_settings(&fixture), json!({"reply_token_ttl_ms": 5000}));
    let status = configure_and_enroll(&gateway, "line-one", settings).await;
    let url = receiver_url(&status, "line-one");

    let empty = json!({"destination": BOT_ID, "events": []});
    let response = post_signed(&fixture, &url, &empty).await;
    assert_eq!(response.status().as_u16(), 200);
    let response = post_raw(&url, b"", &fixture.sign(b"")).await;
    assert_eq!(response.status().as_u16(), 200);

    let event = event_message(
        "evt-invalid",
        "msg-invalid",
        json!({"type": "user", "userId": ALICE}),
        "hello",
        "token-invalid",
        now_ms(),
    );
    let batch = json!({"destination": BOT_ID, "events": [event.clone()]});
    let bytes = serde_json::to_vec(&batch).unwrap();
    let response = post_raw(&url, &bytes, "invalid").await;
    assert_eq!(response.status().as_u16(), 401);
    let wrong_channel = sign_with("another-channel-secret", &bytes);
    let response = post_raw(&url, &bytes, &wrong_channel).await;
    assert_eq!(response.status().as_u16(), 401);
    let wrong_destination = json!({"destination": "Uother", "events": [event.clone()]});
    let response = post_signed(&fixture, &url, &wrong_destination).await;
    assert_eq!(response.status().as_u16(), 403);
    let malformed = b"{not json";
    let response = post_raw(&url, malformed, &fixture.sign(malformed)).await;
    assert_eq!(response.status().as_u16(), 400);
    assert_eq!(model.requests().len(), 0);
    assert!(fixture.replies().is_empty());

    let mixed = json!({
        "destination": BOT_ID,
        "events": [
            event_message(
                "evt-mixed-ok",
                "msg-mixed-ok",
                json!({"type": "user", "userId": ALICE}),
                "mixed",
                "token-mixed-ok",
                now_ms()
            ),
            {
                "type": "message",
                "webhookEventId": "evt-mixed-image",
                "timestamp": now_ms(),
                "source": {"type": "user", "userId": ALICE},
                "replyToken": "token-mixed-image",
                "message": {"type": "image", "id": "msg-mixed-image"}
            },
            {
                "type": "follow",
                "webhookEventId": "evt-mixed-follow",
                "timestamp": now_ms(),
                "source": {"type": "user", "userId": ALICE},
                "replyToken": "token-mixed-follow"
            }
        ]
    });
    let response = post_signed(&fixture, &url, &mixed).await;
    assert_eq!(response.status().as_u16(), 200);
    wait_replies(&fixture, 1).await;
    let reply = fixture.take_replies().remove(0);
    assert_eq!(reply.token, "token-mixed-ok");
    assert_eq!(reply.messages[0]["text"], "answer mixed");
    assert_eq!(model.requests().len(), 1);

    let conflict = json!({
        "destination": BOT_ID,
        "events": [event_message(
            "evt-mixed-ok",
            "msg-mixed-ok",
            json!({"type": "user", "userId": ALICE}),
            "changed",
            "token-mixed-ok",
            now_ms()
        )]
    });
    let response = post_signed(&fixture, &url, &conflict).await;
    assert_eq!(response.status().as_u16(), 200);
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(model.requests().len(), 1);
    assert!(fixture.replies().is_empty());
    gateway.shutdown().await.unwrap();
}

#[tokio::test]
async fn line_expired_reply_token_is_refused_without_metered_push() {
    let root = tempfile::tempdir().unwrap();
    install_line_package(root.path());
    let fixture = Fixture::start().await;
    let model = model().await;
    let gateway = model.gateway(root.path(), vec![]).await;
    let settings = with_extra(
        base_settings(&fixture),
        json!({"reply_token_ttl_ms": 150, "push_fallback": false}),
    );
    let status = configure_and_enroll(&gateway, "line-one", settings).await;
    let url = receiver_url(&status, "line-one");
    let batch = json!({
        "destination": BOT_ID,
        "events": [event_message(
            "evt-hold",
            "msg-hold",
            json!({"type": "user", "userId": ALICE}),
            "steer wait",
            "token-hold",
            now_ms()
        )]
    });
    let response = post_signed(&fixture, &url, &batch).await;
    assert_eq!(response.status().as_u16(), 200);
    wait_requests(&model, 1).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    model.release_waiting_turn();
    let status = wait_delivery(&gateway, |row| {
        row["part_state"] == "rejected" && row["error"] == "reply_window_closed"
    })
    .await;
    assert_eq!(status["deliveries"].as_array().unwrap().len(), 1);
    assert!(fixture.replies().is_empty());
    assert!(fixture.pushes().is_empty());
    gateway.shutdown().await.unwrap();
}

#[tokio::test]
async fn line_expired_reply_token_uses_approved_push_with_retry_key() {
    let root = tempfile::tempdir().unwrap();
    install_line_package(root.path());
    let fixture = Fixture::start().await;
    let model = model().await;
    let gateway = model.gateway(root.path(), vec![]).await;
    let settings = with_extra(
        base_settings(&fixture),
        json!({"reply_token_ttl_ms": 150, "push_fallback": true}),
    );
    let status = configure_and_enroll(&gateway, "line-one", settings).await;
    let url = receiver_url(&status, "line-one");
    let batch = json!({
        "destination": BOT_ID,
        "events": [event_message(
            "evt-hold",
            "msg-hold",
            json!({"type": "user", "userId": ALICE}),
            "steer wait",
            "token-hold",
            now_ms()
        )]
    });
    let response = post_signed(&fixture, &url, &batch).await;
    assert_eq!(response.status().as_u16(), 200);
    wait_requests(&model, 1).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    model.release_waiting_turn();
    wait_pushes(&fixture, 1).await;
    let push = fixture.take_pushes().remove(0);
    assert_eq!(push.to, ALICE);
    assert_eq!(push.messages[0]["text"], "Working");
    assert!(valid_retry_key(&push.retry_key));
    wait_delivery(&gateway, |row| row["part_state"] == "sent").await;
    assert!(fixture.replies().is_empty());
    gateway.shutdown().await.unwrap();
}

#[tokio::test]
async fn line_push_lost_response_retries_with_same_retry_key_and_confirms() {
    let root = tempfile::tempdir().unwrap();
    install_line_package(root.path());
    let fixture = Fixture::start().await;
    fixture.set_accept_then_fail_push(true);
    let model = model().await;
    let gateway = model.gateway(root.path(), vec![]).await;
    let settings = with_extra(
        base_settings(&fixture),
        json!({"reply_token_ttl_ms": 150, "push_fallback": true}),
    );
    let status = configure_and_enroll(&gateway, "line-one", settings).await;
    let url = receiver_url(&status, "line-one");
    let batch = json!({
        "destination": BOT_ID,
        "events": [event_message(
            "evt-hold",
            "msg-hold",
            json!({"type": "user", "userId": ALICE}),
            "steer wait",
            "token-hold",
            now_ms()
        )]
    });
    let response = post_signed(&fixture, &url, &batch).await;
    assert_eq!(response.status().as_u16(), 200);
    wait_requests(&model, 1).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    model.release_waiting_turn();
    wait_pushes(&fixture, 2).await;
    let pushes = fixture.take_pushes();
    assert_eq!(pushes.len(), 2);
    assert_eq!(pushes[0].retry_key, pushes[1].retry_key);
    assert!(valid_retry_key(&pushes[0].retry_key));
    wait_delivery(&gateway, |row| row["part_state"] == "sent").await;
    assert!(fixture.replies().is_empty());
    gateway.shutdown().await.unwrap();
}

#[tokio::test]
async fn line_push_quota_exhaustion_refuses_without_sending() {
    let root = tempfile::tempdir().unwrap();
    install_line_package(root.path());
    let fixture = Fixture::start().await;
    fixture.set_quota(Some(1), 1);
    let model = model().await;
    let gateway = model.gateway(root.path(), vec![]).await;
    let settings = with_extra(
        base_settings(&fixture),
        json!({"reply_token_ttl_ms": 150, "push_fallback": true}),
    );
    let status = configure_and_enroll(&gateway, "line-one", settings).await;
    let url = receiver_url(&status, "line-one");
    let batch = json!({
        "destination": BOT_ID,
        "events": [event_message(
            "evt-hold",
            "msg-hold",
            json!({"type": "user", "userId": ALICE}),
            "steer wait",
            "token-hold",
            now_ms()
        )]
    });
    let response = post_signed(&fixture, &url, &batch).await;
    assert_eq!(response.status().as_u16(), 200);
    wait_requests(&model, 1).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    model.release_waiting_turn();
    wait_delivery(&gateway, |row| row["part_state"] == "rejected").await;
    assert!(fixture.pushes().is_empty());
    gateway.shutdown().await.unwrap();
}

#[tokio::test]
async fn line_redelivery_renews_unused_reply_token() {
    let root = tempfile::tempdir().unwrap();
    install_line_package(root.path());
    let fixture = Fixture::start().await;
    let model = model().await;
    let gateway = model.gateway(root.path(), vec![]).await;
    let settings = with_extra(base_settings(&fixture), json!({"reply_token_ttl_ms": 5000}));
    let status = configure_and_enroll(&gateway, "line-one", settings).await;
    let url = receiver_url(&status, "line-one");
    let first = json!({
        "destination": BOT_ID,
        "events": [event_message(
            "evt-renew",
            "msg-renew",
            json!({"type": "user", "userId": ALICE}),
            "steer wait",
            "token-old",
            now_ms()
        )]
    });
    let response = post_signed(&fixture, &url, &first).await;
    assert_eq!(response.status().as_u16(), 200);
    wait_requests(&model, 1).await;
    let renewed = json!({
        "destination": BOT_ID,
        "events": [event_message(
            "evt-renew",
            "msg-renew",
            json!({"type": "user", "userId": ALICE}),
            "steer wait",
            "token-new",
            now_ms()
        )]
    });
    let response = post_signed(&fixture, &url, &renewed).await;
    assert_eq!(response.status().as_u16(), 200);
    model.release_waiting_turn();
    wait_replies(&fixture, 1).await;
    let reply = fixture.take_replies().remove(0);
    assert_eq!(reply.token, "token-new");
    assert_eq!(reply.messages[0]["text"], "Working");
    assert_eq!(model.requests().len(), 1);
    gateway.shutdown().await.unwrap();
}

#[tokio::test]
async fn line_consumed_reply_token_is_not_restored() {
    let root = tempfile::tempdir().unwrap();
    install_line_package(root.path());
    let fixture = Fixture::start().await;
    let model = model().await;
    let gateway = model.gateway(root.path(), vec![]).await;
    let settings = with_extra(base_settings(&fixture), json!({"reply_token_ttl_ms": 5000}));
    let status = configure_and_enroll(&gateway, "line-one", settings).await;
    let url = receiver_url(&status, "line-one");
    let first = json!({
        "destination": BOT_ID,
        "events": [event_message(
            "evt-consumed",
            "msg-consumed",
            json!({"type": "user", "userId": ALICE}),
            "hello",
            "token-first",
            now_ms()
        )]
    });
    let response = post_signed(&fixture, &url, &first).await;
    assert_eq!(response.status().as_u16(), 200);
    wait_replies(&fixture, 1).await;
    assert_eq!(fixture.take_replies().remove(0).token, "token-first");
    let redelivery = json!({
        "destination": BOT_ID,
        "events": [event_message(
            "evt-consumed",
            "msg-consumed",
            json!({"type": "user", "userId": ALICE}),
            "hello",
            "token-second",
            now_ms()
        )]
    });
    let response = post_signed(&fixture, &url, &redelivery).await;
    assert_eq!(response.status().as_u16(), 200);
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(fixture.replies().is_empty());
    assert_eq!(model.requests().len(), 1);
    gateway.shutdown().await.unwrap();
}

#[tokio::test]
async fn line_uncertain_reply_token_is_not_restored() {
    let root = tempfile::tempdir().unwrap();
    install_line_package(root.path());
    let fixture = Fixture::start().await;
    fixture.set_accept_then_fail_reply(true);
    let model = model().await;
    let gateway = model.gateway(root.path(), vec![]).await;
    let settings = with_extra(base_settings(&fixture), json!({"reply_token_ttl_ms": 5000}));
    let status = configure_and_enroll(&gateway, "line-one", settings).await;
    let url = receiver_url(&status, "line-one");
    let first = json!({
        "destination": BOT_ID,
        "events": [event_message(
            "evt-uncertain",
            "msg-uncertain",
            json!({"type": "user", "userId": ALICE}),
            "hello",
            "token-uncertain",
            now_ms()
        )]
    });
    let response = post_signed(&fixture, &url, &first).await;
    assert_eq!(response.status().as_u16(), 200);
    wait_delivery(&gateway, |row| row["part_state"] == "uncertain").await;
    assert_eq!(fixture.replies().len(), 1);
    let redelivery = json!({
        "destination": BOT_ID,
        "events": [event_message(
            "evt-uncertain",
            "msg-uncertain",
            json!({"type": "user", "userId": ALICE}),
            "hello",
            "token-new",
            now_ms()
        )]
    });
    let response = post_signed(&fixture, &url, &redelivery).await;
    assert_eq!(response.status().as_u16(), 200);
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(fixture.replies().len(), 1);
    assert_eq!(model.requests().len(), 1);
    gateway.shutdown().await.unwrap();
}

#[tokio::test]
async fn line_rejected_reply_token_uses_approved_push_fallback() {
    let root = tempfile::tempdir().unwrap();
    install_line_package(root.path());
    let fixture = Fixture::start().await;
    fixture.set_reply_failure(Some((400, "Invalid reply token".into())));
    let model = model().await;
    let gateway = model.gateway(root.path(), vec![]).await;
    let settings = with_extra(
        base_settings(&fixture),
        json!({"reply_token_ttl_ms": 5000, "push_fallback": true}),
    );
    let status = configure_and_enroll(&gateway, "line-one", settings).await;
    let url = receiver_url(&status, "line-one");
    let batch = json!({
        "destination": BOT_ID,
        "events": [event_message(
            "evt-rejected",
            "msg-rejected",
            json!({"type": "user", "userId": ALICE}),
            "hello",
            "token-rejected",
            now_ms()
        )]
    });
    let response = post_signed(&fixture, &url, &batch).await;
    assert_eq!(response.status().as_u16(), 200);
    wait_pushes(&fixture, 1).await;
    let push = fixture.take_pushes().remove(0);
    assert_eq!(push.to, ALICE);
    assert_eq!(push.messages[0]["text"], "answer hello");
    assert!(valid_retry_key(&push.retry_key));
    wait_delivery(&gateway, |row| row["part_state"] == "sent").await;
    gateway.shutdown().await.unwrap();
}

#[tokio::test]
async fn line_duplicate_push_acknowledgement_confirms() {
    let root = tempfile::tempdir().unwrap();
    install_line_package(root.path());
    let fixture = Fixture::start().await;
    fixture.set_duplicate_push(true);
    let model = model().await;
    let gateway = model.gateway(root.path(), vec![]).await;
    let settings = with_extra(
        base_settings(&fixture),
        json!({"reply_token_ttl_ms": 150, "push_fallback": true}),
    );
    let status = configure_and_enroll(&gateway, "line-one", settings).await;
    let url = receiver_url(&status, "line-one");
    let batch = json!({
        "destination": BOT_ID,
        "events": [event_message(
            "evt-hold",
            "msg-hold",
            json!({"type": "user", "userId": ALICE}),
            "steer wait",
            "token-hold",
            now_ms()
        )]
    });
    let response = post_signed(&fixture, &url, &batch).await;
    assert_eq!(response.status().as_u16(), 200);
    wait_requests(&model, 1).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    model.release_waiting_turn();
    wait_pushes(&fixture, 1).await;
    wait_delivery(&gateway, |row| row["part_state"] == "sent").await;
    gateway.shutdown().await.unwrap();
}

#[tokio::test]
async fn line_ambiguous_push_conflict_is_not_confirmed() {
    let root = tempfile::tempdir().unwrap();
    install_line_package(root.path());
    let fixture = Fixture::start().await;
    fixture.set_conflict_without_evidence(true);
    let model = model().await;
    let gateway = model.gateway(root.path(), vec![]).await;
    let settings = with_extra(
        base_settings(&fixture),
        json!({"reply_token_ttl_ms": 150, "push_fallback": true}),
    );
    let status = configure_and_enroll(&gateway, "line-one", settings).await;
    let url = receiver_url(&status, "line-one");
    let batch = json!({
        "destination": BOT_ID,
        "events": [event_message(
            "evt-hold",
            "msg-hold",
            json!({"type": "user", "userId": ALICE}),
            "steer wait",
            "token-hold",
            now_ms()
        )]
    });
    let response = post_signed(&fixture, &url, &batch).await;
    assert_eq!(response.status().as_u16(), 200);
    wait_requests(&model, 1).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    model.release_waiting_turn();
    wait_pushes(&fixture, 1).await;
    let status = wait_delivery(&gateway, |row| {
        row["part_state"] == "pending" && row["error"] == "rate_limited"
    })
    .await;
    let deliveries = status["deliveries"].as_array().unwrap();
    assert!(
        deliveries
            .iter()
            .all(|row| row["part_state"] != "sent" && row["part_state"] != "rejected")
    );
    assert!(fixture.replies().is_empty());
    gateway.shutdown().await.unwrap();
}

#[tokio::test]
async fn line_malformed_success_reply_is_uncertain() {
    let root = tempfile::tempdir().unwrap();
    install_line_package(root.path());
    let fixture = Fixture::start().await;
    fixture.set_malformed_reply_success(true);
    let model = model().await;
    let gateway = model.gateway(root.path(), vec![]).await;
    let settings = with_extra(base_settings(&fixture), json!({"reply_token_ttl_ms": 5000}));
    let status = configure_and_enroll(&gateway, "line-one", settings).await;
    let url = receiver_url(&status, "line-one");
    let batch = json!({
        "destination": BOT_ID,
        "events": [event_message(
            "evt-malformed",
            "msg-malformed",
            json!({"type": "user", "userId": ALICE}),
            "hello",
            "token-malformed",
            now_ms()
        )]
    });
    let response = post_signed(&fixture, &url, &batch).await;
    assert_eq!(response.status().as_u16(), 200);
    wait_replies(&fixture, 1).await;
    let status = wait_delivery(&gateway, |row| row["part_state"] == "uncertain").await;
    let deliveries = status["deliveries"].as_array().unwrap();
    assert!(deliveries.iter().all(|row| row["part_state"] != "rejected"));
    assert!(fixture.pushes().is_empty());
    gateway.shutdown().await.unwrap();
}

#[tokio::test]
async fn line_wrong_bot_identity_is_refused() {
    let root = tempfile::tempdir().unwrap();
    install_line_package(root.path());
    let fixture = Fixture::start().await;
    let model = model().await;
    let gateway = model.gateway(root.path(), vec![]).await;
    let mut settings = base_settings(&fixture);
    settings["bot_id"] = json!("Uwrong");
    dispatch(
        &gateway,
        "messaging.profile.line.create",
        &json!({"name": "line-wrong", "settings": settings}),
        true,
    )
    .await
    .unwrap();
    let lease = gateway
        .begin_adapter_enrollment("line-wrong", Duration::from_secs(60))
        .await
        .unwrap();
    let credential = json!({
        "channel_access_token": ACCESS_TOKEN,
        "channel_secret": CHANNEL_SECRET
    })
    .to_string();
    let result = gateway
        .complete_adapter_enrollment(
            "line-wrong",
            &lease.id,
            EnrollmentCredential::new(credential).unwrap(),
        )
        .await;
    assert!(result.is_err());
    let status = gateway.messaging_status().await.unwrap();
    assert_eq!(
        status["verification"]["line-wrong"]["verification"],
        "wrong_bot"
    );
    gateway.shutdown().await.unwrap();
}
