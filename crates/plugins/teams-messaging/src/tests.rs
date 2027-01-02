use axum::{
    Json, Router,
    body::Bytes,
    extract::{Path, State},
    http::HeaderMap,
    response::{IntoResponse, Response},
    routing::{get, post},
};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use mercury_gateway_core::{
    RunningGateway,
    messaging::{
        DeliveryBody, DeliveryIntent, EnrollmentCredential, Prompt, Room, RoomKind,
        test_support::{Model, dispatch},
    },
};
use ring::{
    rand::SystemRandom,
    signature::{RSA_PKCS1_SHA256, RsaKeyPair},
};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::{net::TcpListener, task::JoinHandle};
use tokio_util::sync::CancellationToken;

const ALICE: &str = "user-alice";
const BOB: &str = "user-bob";
const APP_ID: &str = "teams-app-fixture";
const SECRET: &str = "fixture-secret";
const ISSUER: &str = "https://api.botframework.com";
const ACCESS_TOKEN: &str = "fixture-access";

struct TestKey {
    key: RsaKeyPair,
    jwk: Value,
    kid: String,
}

impl TestKey {
    fn load() -> Self {
        let fixture: Value = serde_json::from_str(include_str!(
            "../../../gateway/src/auth/oauth-fixture-key.json"
        ))
        .unwrap();
        let der = URL_SAFE_NO_PAD
            .decode(fixture["pkcs8"].as_str().unwrap())
            .unwrap();
        let key = RsaKeyPair::from_pkcs8(&der).unwrap();
        let jwk = fixture["jwk"].clone();
        let kid = jwk["kid"].as_str().unwrap().to_owned();
        Self { key, jwk, kid }
    }

    fn sign(&self, claims: Value) -> String {
        let header = URL_SAFE_NO_PAD.encode(json!({"alg":"RS256","kid":self.kid}).to_string());
        let claims = URL_SAFE_NO_PAD.encode(claims.to_string());
        let signed = format!("{header}.{claims}");
        let mut signature = vec![0; self.key.public().modulus_len()];
        self.key
            .sign(
                &RSA_PKCS1_SHA256,
                &SystemRandom::new(),
                signed.as_bytes(),
                &mut signature,
            )
            .unwrap();
        format!("{signed}.{}", URL_SAFE_NO_PAD.encode(signature))
    }
}

struct Sent {
    conversation: String,
    activity: Option<String>,
    body: Value,
}

struct Service {
    key: Arc<TestKey>,
    serial: u64,
    sends: Vec<Sent>,
    token_requests: u64,
    fail_next_send: bool,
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
    async fn start(key: Arc<TestKey>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let origin = format!("http://127.0.0.1:{port}");
        let service = Arc::new(Mutex::new(Service {
            key,
            serial: 0,
            sends: Vec::new(),
            token_requests: 0,
            fail_next_send: false,
        }));
        let app = Router::new()
            .route("/keys", get(keys))
            .route("/token", post(token))
            .route(
                "/v3/conversations/{conversation}/activities",
                post(create_activity),
            )
            .route(
                "/v3/conversations/{conversation}/activities/{activity}",
                post(reply_activity),
            )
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

    fn sends(&self) -> Vec<Sent> {
        let service = self.service.lock().unwrap();
        service
            .sends
            .iter()
            .map(|sent| Sent {
                conversation: sent.conversation.clone(),
                activity: sent.activity.clone(),
                body: sent.body.clone(),
            })
            .collect()
    }

    fn take_sends(&self) -> Vec<Sent> {
        std::mem::take(&mut self.service.lock().unwrap().sends)
    }

    fn token_requests(&self) -> u64 {
        self.service.lock().unwrap().token_requests
    }

    fn fail_next_send(&self) {
        self.service.lock().unwrap().fail_next_send = true;
    }
}

async fn keys(State(service): State<Arc<Mutex<Service>>>) -> Json<Value> {
    let jwk = service.lock().unwrap().key.jwk.clone();
    Json(json!({"keys":[jwk]}))
}

async fn token(State(service): State<Arc<Mutex<Service>>>, body: Bytes) -> Response {
    let form: HashMap<String, String> = form_urlencoded::parse(&body)
        .map(|(key, value)| (key.into_owned(), value.into_owned()))
        .collect();
    if form.get("grant_type").map(String::as_str) != Some("client_credentials")
        || form.get("client_id").map(String::as_str) != Some(APP_ID)
        || form.get("client_secret").map(String::as_str) != Some(SECRET)
        || form.get("scope").map(String::as_str) != Some("https://api.botframework.com/.default")
    {
        return axum::http::StatusCode::UNAUTHORIZED.into_response();
    }
    service.lock().unwrap().token_requests += 1;
    Json(json!({"access_token":ACCESS_TOKEN,"expires_in":3600})).into_response()
}

async fn create_activity(
    State(service): State<Arc<Mutex<Service>>>,
    Path(conversation): Path<String>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    record(service, conversation, None, headers, body)
}

async fn reply_activity(
    State(service): State<Arc<Mutex<Service>>>,
    Path((conversation, activity)): Path<(String, String)>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    record(service, conversation, Some(activity), headers, body)
}

fn record(
    service: Arc<Mutex<Service>>,
    conversation: String,
    activity: Option<String>,
    headers: HeaderMap,
    body: Value,
) -> Response {
    if headers
        .get("authorization")
        .and_then(|value| value.to_str().ok())
        != Some("Bearer fixture-access")
    {
        return axum::http::StatusCode::UNAUTHORIZED.into_response();
    }
    let mut service = service.lock().unwrap();
    service.serial += 1;
    let id = format!("sent-{}", service.serial);
    service.sends.push(Sent {
        conversation,
        activity,
        body,
    });
    if std::mem::take(&mut service.fail_next_send) {
        return axum::http::StatusCode::BAD_GATEWAY.into_response();
    }
    Json(json!({"id": id})).into_response()
}

fn unix_seconds() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or_default()
}

fn signed_token(key: &TestKey, audience: &str, service_url: &str) -> String {
    let now = unix_seconds() as i64;
    key.sign(json!({
        "iss": ISSUER,
        "aud": audience,
        "iat": now,
        "exp": now + 300,
        "serviceurl": service_url,
    }))
}

fn model() -> impl std::future::Future<Output = Model> {
    async { Model::new().await.with_stock_adapter(crate::STOCK_ADAPTER) }
}

async fn configure_and_enroll(gateway: &RunningGateway, fixture: &Fixture, name: &str) -> Value {
    let settings = json!({
        "app_id": APP_ID,
        "tenant_id": "fixture-tenant",
        "issuer": ISSUER,
        "jwks_url": format!("{}/keys", fixture.origin),
        "token_url": format!("{}/token", fixture.origin),
        "scope": "https://api.botframework.com/.default",
        "webhook_port": 0,
        "access": {
            "users": [ALICE],
            "operators": [ALICE],
            "direct_tools": true,
            "rooms": {
                "conv-group": {"mention_required": true},
                "conv-channel": {"mention_required": true}
            }
        }
    });
    dispatch(
        gateway,
        "messaging.profile.teams.create",
        &json!({"name": name, "settings": settings}),
        true,
    )
    .await
    .unwrap();
    let lease = gateway
        .begin_adapter_enrollment(name, Duration::from_secs(60))
        .await
        .unwrap();
    gateway
        .complete_adapter_enrollment(
            name,
            &lease.id,
            EnrollmentCredential::new(SECRET.into()).unwrap(),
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
    .expect("Teams gateway status condition")
}

async fn wait_sends(fixture: &Fixture, count: usize) {
    tokio::time::timeout(Duration::from_secs(15), async {
        while fixture.sends().len() < count {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("Teams fixture sends");
}

async fn post_activity(
    client: &reqwest::Client,
    port: u16,
    token: &str,
    activity: Value,
) -> reqwest::Result<reqwest::Response> {
    client
        .post(format!("http://127.0.0.1:{port}/api/messages"))
        .bearer_auth(token)
        .json(&activity)
        .send()
        .await
}

fn dm_activity(id: &str, text: &str) -> Value {
    json!({
        "type": "message",
        "id": id,
        "serviceUrl": "http://127.0.0.1:1/",
        "channelId": "msteams",
        "from": {"id": ALICE},
        "recipient": {"id": APP_ID},
        "conversation": {"id": "conv-dm", "tenantId": "fixture-tenant", "conversationType": "personal"},
        "text": text
    })
}

fn group_activity(id: &str, text: &str) -> Value {
    json!({
        "type": "message",
        "id": id,
        "serviceUrl": "http://127.0.0.1:1/",
        "channelId": "msteams",
        "from": {"id": ALICE},
        "recipient": {"id": APP_ID},
        "conversation": {"id": "conv-group", "tenantId": "fixture-tenant", "conversationType": "groupChat"},
        "text": format!("<at>Mercury</at> {text}"),
        "entities": [{
            "type": "mention",
            "mentioned": {"id": APP_ID},
            "text": "<at>Mercury</at>"
        }]
    })
}

fn channel_activity(id: &str, root: &str, text: &str) -> Value {
    json!({
        "type": "message",
        "id": id,
        "serviceUrl": "http://127.0.0.1:1/",
        "channelId": "msteams",
        "from": {"id": ALICE},
        "recipient": {"id": APP_ID},
        "conversation": {"id": "conv-channel", "tenantId": "fixture-tenant", "conversationType": "channel"},
        "replyToId": root,
        "text": format!("<at>Mercury</at> {text}"),
        "entities": [{
            "type": "mention",
            "mentioned": {"id": APP_ID},
            "text": "<at>Mercury</at>"
        }]
    })
}

#[tokio::test]
async fn teams_dm_group_channel_card_redelivery_restart_and_revocation() {
    let root = tempfile::tempdir().unwrap();
    let key = Arc::new(TestKey::load());
    let fixture = Fixture::start(key.clone()).await;
    let model = model().await;
    let gateway = model.gateway(root.path(), vec![]).await;
    let status = configure_and_enroll(&gateway, &fixture, "teams-one").await;
    let port = status["verification"]["teams-one"]["webhook_port"]
        .as_u64()
        .unwrap() as u16;
    let client = reqwest::Client::new();
    let token = signed_token(&key, APP_ID, &fixture.origin);

    for tenant in [Value::Null, json!("other-tenant")] {
        let mut wrong = dm_activity("wrong-tenant", "hello");
        wrong["serviceUrl"] = json!(fixture.origin);
        wrong["conversation"]["tenantId"] = tenant;
        assert_eq!(post_activity(&client, port, &token, wrong).await.unwrap().status(), 403);
    }
    let mut wrong = dm_activity("wrong-service", "hello");
    wrong["serviceUrl"] = json!("https://example.test/");
    assert_eq!(post_activity(&client, port, &token, wrong).await.unwrap().status(), 403);
    let mut dm = dm_activity("activity-1", "hello");
    dm["serviceUrl"] = json!(fixture.origin);
    let response = post_activity(&client, port, &token, dm.clone())
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    wait_sends(&fixture, 1).await;
    let first = fixture.take_sends().remove(0);
    assert_eq!(first.conversation, "conv-dm");
    assert_eq!(first.activity.as_deref(), Some("activity-1"));
    assert_eq!(first.body["text"], "answer hello");
    assert_eq!(model.requests().len(), 1);

    let mut group = group_activity("activity-2", "thread hello");
    group["serviceUrl"] = json!(fixture.origin);
    let response = post_activity(&client, port, &token, group).await.unwrap();
    assert_eq!(response.status(), 200);
    wait_sends(&fixture, 1).await;
    let second = fixture.take_sends().remove(0);
    assert_eq!(second.conversation, "conv-group");
    assert_eq!(second.activity.as_deref(), Some("activity-2"));
    assert_eq!(second.body["text"], "answer thread hello");
    assert_eq!(model.requests().len(), 2);

    let mut channel = channel_activity("activity-3", "root-1", "channel hello");
    channel["serviceUrl"] = json!(fixture.origin);
    let response = post_activity(&client, port, &token, channel).await.unwrap();
    assert_eq!(response.status(), 200);
    wait_sends(&fixture, 1).await;
    let third = fixture.take_sends().remove(0);
    assert_eq!(third.conversation, "conv-channel");
    assert_eq!(third.activity.as_deref(), Some("root-1"));
    assert_eq!(third.body["text"], "answer channel hello");
    assert_eq!(model.requests().len(), 3);

    let response = post_activity(&client, port, &token, dm.clone())
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(fixture.sends().len(), 0);
    assert_eq!(model.requests().len(), 3);

    let response = post_activity(&client, port, "bad-token", dm.clone())
        .await
        .unwrap();
    assert_eq!(response.status(), 401);

    let mut bob = dm_activity("activity-bob", "denied");
    bob["serviceUrl"] = json!(fixture.origin);
    bob["from"]["id"] = json!(BOB);
    let response = post_activity(&client, port, &token, bob).await.unwrap();
    assert_eq!(response.status(), 200);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(fixture.sends().len(), 0);
    assert_eq!(model.requests().len(), 3);

    let card = json!({
        "type": "invoke",
        "id": "activity-card",
        "name": "adaptiveCard/action",
        "serviceUrl": fixture.origin,
        "channelId": "msteams",
        "from": {"id": ALICE},
        "recipient": {"id": APP_ID},
        "conversation": {"id": "conv-dm", "tenantId": "fixture-tenant", "conversationType": "personal"},
        "value": {"action": {"data": {"choice": "yes"}}}
    });
    let response = post_activity(&client, port, &token, card).await.unwrap();
    assert_eq!(response.status(), 200);
    wait_sends(&fixture, 1).await;
    let fourth = fixture.take_sends().remove(0);
    assert_eq!(fourth.conversation, "conv-dm");
    assert_eq!(fourth.activity.as_deref(), Some("activity-card"));
    assert_eq!(fourth.body["text"], "answer yes");
    assert_eq!(model.requests().len(), 4);

    gateway.shutdown().await.unwrap();
    let resumed = model.gateway(root.path(), vec![]).await;
    let status = wait_status(&resumed, |status| {
        status["verification"]["teams-one"]["ready"] == true
    })
    .await;
    let port = status["verification"]["teams-one"]["webhook_port"]
        .as_u64()
        .unwrap() as u16;
    let response = post_activity(&client, port, &token, dm.clone())
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(fixture.sends().len(), 0);
    assert_eq!(model.requests().len(), 4);

    let mut next = dm_activity("activity-4", "after restart");
    next["serviceUrl"] = json!(fixture.origin);
    let response = post_activity(&client, port, &token, next).await.unwrap();
    assert_eq!(response.status(), 200);
    wait_sends(&fixture, 1).await;
    let fifth = fixture.take_sends().remove(0);
    assert_eq!(fifth.body["text"], "answer after restart");
    assert_eq!(model.requests().len(), 5);
    assert!(fixture.token_requests() >= 2);

    resumed.enable_adapter("teams-one", false).await.unwrap();
    let stopped = post_activity(&client, port, &token, dm).await;
    assert!(stopped.is_err() || stopped.unwrap().status() != 200);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(fixture.sends().len(), 0);
    assert_eq!(model.requests().len(), 5);
    resumed.shutdown().await.unwrap();
}

#[tokio::test]
async fn deny_only_approval_prompt_sends_no_approval_command() {
    let key = Arc::new(TestKey::load());
    let fixture = Fixture::start(key).await;
    let api = crate::Api::new(
        format!("{}/token", fixture.origin),
        "https://api.botframework.com/.default".into(),
        APP_ID.into(),
        SECRET.into(),
    );
    let approval = |deny_only| DeliveryIntent {
        id: "approval".into(),
        room: Room {
            kind: RoomKind::Direct,
            chat: "conv-dm".into(),
            thread: None,
        },
        reply_anchor: Some("teams-activity-1".into()),
        edit_target: None,
        body: DeliveryBody::Prompt {
            action_id: "action-1".into(),
            prompt: Prompt::Approval {
                text: "Preview shortened (4001 characters) and the full command could not be shown here, so only Deny is offered. Review it in the CLI or Desktop app."
                    .into(),
                allow_session: true,
                allow_persistent: true,
                deny_only,
            },
        },
    };
    let parts = crate::delivery::prepare(&approval(true)).unwrap();
    let DeliveryBody::Reply(message) = &parts[0].body else {
        panic!("expected a text prompt");
    };
    assert!(message.text.ends_with("Reply with /deny"));
    assert!(!message.text.contains("/approve"));
    let receipt = api
        .send_activity(
            &fixture.origin,
            "conv-dm",
            Some("activity-1"),
            &message.text,
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(receipt, "sent-1");
    let sent = fixture.take_sends().remove(0);
    assert_eq!(sent.conversation, "conv-dm");
    assert_eq!(sent.activity.as_deref(), Some("activity-1"));
    let text = sent.body["text"].as_str().unwrap();
    assert!(text.ends_with("Reply with /deny"));
    assert!(!text.contains("/approve"));

    let parts = crate::delivery::prepare(&approval(false)).unwrap();
    let DeliveryBody::Reply(message) = &parts[0].body else {
        panic!("expected a text prompt");
    };
    assert!(message.text.contains("Reply with /approve"));
    assert!(message.text.ends_with("or /deny"));
}

#[tokio::test]
async fn committed_message_with_a_502_response_stays_uncertain_without_retry() {
    let root = tempfile::tempdir().unwrap();
    let key = Arc::new(TestKey::load());
    let fixture = Fixture::start(key.clone()).await;
    let model = model().await;
    let gateway = model.gateway(root.path(), vec![]).await;
    let status = configure_and_enroll(&gateway, &fixture, "teams-502").await;
    let port = status["verification"]["teams-502"]["webhook_port"]
        .as_u64()
        .unwrap() as u16;
    let client = reqwest::Client::new();
    let token = signed_token(&key, APP_ID, &fixture.origin);
    fixture.fail_next_send();
    let mut dm = dm_activity("activity-502", "hello");
    dm["serviceUrl"] = json!(fixture.origin);
    let response = post_activity(&client, port, &token, dm).await.unwrap();
    assert_eq!(response.status(), 200);
    wait_sends(&fixture, 1).await;
    let recorded = fixture.take_sends().remove(0);
    assert_eq!(recorded.conversation, "conv-dm");
    assert_eq!(recorded.activity.as_deref(), Some("activity-502"));
    assert_eq!(recorded.body["text"], "answer hello");
    let status = wait_status(&gateway, |status| {
        status["deliveries"]
            .as_array()
            .is_some_and(|rows| rows.iter().any(|row| row["part_state"] == "uncertain"))
    })
    .await;
    let delivery = status["deliveries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["part_state"] == "uncertain")
        .unwrap();
    assert_eq!(delivery["error"], "send_outcome_unknown");
    assert_eq!(model.requests().len(), 1);
    tokio::time::sleep(Duration::from_millis(1_500)).await;
    assert_eq!(fixture.sends().len(), 0);
    assert_eq!(model.requests().len(), 1);
    let status = gateway.messaging_status().await.unwrap();
    assert!(
        status["deliveries"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["part_state"] == "uncertain")
    );
    gateway.shutdown().await.unwrap();
}
