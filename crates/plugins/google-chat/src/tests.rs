use axum::{
    Json, Router,
    body::Bytes,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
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
    signature::{RSA_PKCS1_2048_8192_SHA256, RSA_PKCS1_SHA256, RsaKeyPair, RsaPublicKeyComponents},
};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::{net::TcpListener, task::JoinHandle};

const ALICE: &str = "users/alice";
const BOB: &str = "users/bob";
const APP_USER: &str = "users/app-bot";
const PROJECT: &str = "1234567890";
const SERVICE_ACCOUNT: &str = "bot@project.iam.gserviceaccount.com";
const ISSUER: &str = "chat@system.gserviceaccount.com";
const ACCESS_TOKEN: &str = "fixture-access";

struct TestKey {
    key: RsaKeyPair,
    jwk: Value,
    pkcs8: String,
    kid: String,
}

impl TestKey {
    fn load() -> Self {
        let fixture: Value = serde_json::from_str(include_str!(
            "../../../gateway/src/auth/oauth-fixture-key.json"
        ))
        .unwrap();
        let pkcs8 = fixture["pkcs8"].as_str().unwrap().to_owned();
        let der = URL_SAFE_NO_PAD.decode(&pkcs8).unwrap();
        let key = RsaKeyPair::from_pkcs8(&der).unwrap();
        let jwk = fixture["jwk"].clone();
        let kid = jwk["kid"].as_str().unwrap().to_owned();
        Self {
            key,
            jwk,
            pkcs8,
            kid,
        }
    }

    fn pem(&self) -> String {
        let der = URL_SAFE_NO_PAD.decode(&self.pkcs8).unwrap();
        let encoded = base64::engine::general_purpose::STANDARD.encode(der);
        let mut pem = String::from("-----BEGIN PRIVATE KEY-----\n");
        for chunk in encoded.as_bytes().chunks(64) {
            pem.push_str(std::str::from_utf8(chunk).unwrap());
            pem.push('\n');
        }
        pem.push_str("-----END PRIVATE KEY-----\n");
        pem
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

    fn verify(&self, compact: &str) -> bool {
        let Some((signed, signature)) = compact.rsplit_once('.') else {
            return false;
        };
        let Ok(signature) = URL_SAFE_NO_PAD.decode(signature) else {
            return false;
        };
        let n = URL_SAFE_NO_PAD
            .decode(self.jwk["n"].as_str().unwrap())
            .unwrap();
        let e = URL_SAFE_NO_PAD
            .decode(self.jwk["e"].as_str().unwrap())
            .unwrap();
        RsaPublicKeyComponents { n: &n, e: &e }
            .verify(&RSA_PKCS1_2048_8192_SHA256, signed.as_bytes(), &signature)
            .is_ok()
    }
}

struct Sent {
    space: String,
    query: HashMap<String, String>,
    body: Value,
}

struct Service {
    origin: String,
    key: Arc<TestKey>,
    serial: u64,
    sends: Vec<Sent>,
    token_requests: u64,
    fail_next_create: Option<StatusCode>,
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
            origin: origin.clone(),
            key,
            serial: 0,
            sends: Vec::new(),
            token_requests: 0,
            fail_next_create: None,
        }));
        let app = Router::new()
            .route("/keys", get(keys))
            .route("/token", post(token))
            .route("/v1/spaces/{space}/messages", post(create_message))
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
                space: sent.space.clone(),
                query: sent.query.clone(),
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

    fn fail_next_create(&self, status: StatusCode) {
        self.service.lock().unwrap().fail_next_create = Some(status);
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
    if form.get("grant_type").map(String::as_str)
        != Some("urn:ietf:params:oauth:grant-type:jwt-bearer")
    {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let Some(assertion) = form.get("assertion") else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let mut service = service.lock().unwrap();
    if !service.key.verify(assertion) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let claims = decode_claims(assertion);
    if claims["iss"] != SERVICE_ACCOUNT
        || claims["scope"] != "https://www.googleapis.com/auth/chat.bot"
        || claims["aud"] != format!("{}/token", service.origin)
    {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    service.token_requests += 1;
    Json(json!({"access_token":ACCESS_TOKEN,"expires_in":3600})).into_response()
}

async fn create_message(
    State(service): State<Arc<Mutex<Service>>>,
    Path(space): Path<String>,
    Query(query): Query<HashMap<String, String>>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    if headers
        .get("authorization")
        .and_then(|value| value.to_str().ok())
        != Some("Bearer fixture-access")
    {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let mut service = service.lock().unwrap();
    service.serial += 1;
    let name = format!("spaces/{space}/messages/sent-{}", service.serial);
    service.sends.push(Sent { space, query, body });
    if let Some(status) = service.fail_next_create.take() {
        return (status, "message recorded before gateway failure").into_response();
    }
    Json(json!({"name": name})).into_response()
}

fn decode_claims(compact: &str) -> Value {
    let claims = compact.split('.').nth(1).unwrap();
    serde_json::from_slice(&URL_SAFE_NO_PAD.decode(claims).unwrap()).unwrap()
}

fn unix_seconds() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or_default()
}

fn signed_token(key: &TestKey, issuer: &str, audience: &str, lifetime: i64) -> String {
    let now = unix_seconds() as i64;
    key.sign(json!({
        "iss": issuer,
        "aud": audience,
        "iat": now,
        "exp": now + lifetime,
    }))
}

fn model() -> impl std::future::Future<Output = Model> {
    async { Model::new().await.with_stock_adapter(crate::STOCK_ADAPTER) }
}

async fn configure_and_enroll(
    gateway: &RunningGateway,
    fixture: &Fixture,
    key: &TestKey,
    name: &str,
) -> Value {
    let settings = json!({
        "project_number": PROJECT,
        "service_account_email": SERVICE_ACCOUNT,
        "issuer": ISSUER,
        "jwks_url": format!("{}/keys", fixture.origin),
        "token_url": format!("{}/token", fixture.origin),
        "api_origin": fixture.origin,
        "webhook_port": 0,
        "app_user_id": APP_USER,
        "access": {
            "users": [ALICE],
            "operators": [ALICE],
            "direct_tools": true,
            "rooms": {"spaces/ROOM": {"mention_required": true}}
        }
    });
    dispatch(
        gateway,
        "messaging.profile.google_chat.create",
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
            EnrollmentCredential::new(key.pem()).unwrap(),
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
    .expect("Google Chat gateway status condition")
}

async fn wait_sends(fixture: &Fixture, count: usize) {
    tokio::time::timeout(Duration::from_secs(15), async {
        while fixture.sends().len() < count {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("Google Chat fixture sends");
}

async fn post_event(
    client: &reqwest::Client,
    port: u16,
    token: &str,
    event: Value,
) -> reqwest::Result<reqwest::Response> {
    client
        .post(format!("http://127.0.0.1:{port}/google-chat/events"))
        .bearer_auth(token)
        .json(&event)
        .send()
        .await
}

async fn post_raw(
    client: &reqwest::Client,
    port: u16,
    token: &str,
    body: &'static str,
) -> reqwest::Result<reqwest::Response> {
    client
        .post(format!("http://127.0.0.1:{port}/google-chat/events"))
        .bearer_auth(token)
        .header("content-type", "application/json")
        .body(body)
        .send()
        .await
}

fn dm_event(name: &str, text: &str) -> Value {
    json!({
        "type": "MESSAGE",
        "message": {
            "name": name,
            "sender": {"name": ALICE, "type": "HUMAN"},
            "text": text,
            "argumentText": text,
            "thread": {"name": "spaces/DM1/threads/t1"},
            "space": {"name": "spaces/DM1", "type": "DM"}
        },
        "space": {"name": "spaces/DM1", "type": "DM"},
        "user": {"name": ALICE, "type": "HUMAN"}
    })
}

fn group_event(name: &str, text: &str) -> Value {
    json!({
        "type": "MESSAGE",
        "message": {
            "name": name,
            "sender": {"name": ALICE, "type": "HUMAN"},
            "text": format!("<{APP_USER}> {text}"),
            "argumentText": text,
            "annotations": [{
                "type": "USER_MENTION",
                "userMention": {"user": {"name": APP_USER}}
            }],
            "thread": {"name": "spaces/ROOM/threads/t2"},
            "space": {"name": "spaces/ROOM", "type": "ROOM"}
        },
        "space": {"name": "spaces/ROOM", "type": "ROOM"},
        "user": {"name": ALICE, "type": "HUMAN"}
    })
}

#[tokio::test]
async fn google_chat_dm_thread_redelivery_and_revocation() {
    let root = tempfile::tempdir().unwrap();
    let key = Arc::new(TestKey::load());
    let fixture = Fixture::start(key.clone()).await;
    let model = model().await;
    let gateway = model.gateway(root.path(), vec![]).await;
    let status = configure_and_enroll(&gateway, &fixture, &key, "google-chat-one").await;
    assert_eq!(
        status["verification"]["google-chat-one"]["project_number"],
        PROJECT
    );
    let port = status["verification"]["google-chat-one"]["webhook_port"]
        .as_u64()
        .unwrap() as u16;
    let client = reqwest::Client::new();
    let token = signed_token(&key, ISSUER, PROJECT, 300);

    let response = post_event(
        &client,
        port,
        &token,
        dm_event("spaces/DM1/messages/m1", "hello"),
    )
    .await
    .unwrap();
    assert_eq!(response.status(), 200);
    wait_sends(&fixture, 1).await;
    let first = fixture.take_sends().remove(0);
    assert_eq!(first.space, "DM1");
    assert_eq!(first.body["text"], "answer hello");
    assert_eq!(first.body["thread"]["name"], "spaces/DM1/threads/t1");
    assert_eq!(
        first.query.get("messageReplyOption").map(String::as_str),
        Some("REPLY_MESSAGE_OR_FAIL")
    );
    assert_eq!(model.requests().len(), 1);

    let response = post_event(
        &client,
        port,
        &token,
        group_event("spaces/ROOM/messages/m2", "thread hello"),
    )
    .await
    .unwrap();
    assert_eq!(response.status(), 200);
    wait_sends(&fixture, 1).await;
    let second = fixture.take_sends().remove(0);
    assert_eq!(second.space, "ROOM");
    assert_eq!(second.body["text"], "answer thread hello");
    assert_eq!(second.body["thread"]["name"], "spaces/ROOM/threads/t2");
    assert_eq!(model.requests().len(), 2);

    let response = post_event(
        &client,
        port,
        &token,
        dm_event("spaces/DM1/messages/m1", "hello"),
    )
    .await
    .unwrap();
    assert_eq!(response.status(), 200);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(fixture.sends().len(), 0);
    assert_eq!(model.requests().len(), 2);

    let response = post_event(
        &client,
        port,
        "bad-token",
        dm_event("spaces/DM1/messages/m1", "hello"),
    )
    .await
    .unwrap();
    assert_eq!(response.status(), 401);

    let bob = json!({
        "type": "MESSAGE",
        "message": {
            "name": "spaces/DM1/messages/m-bob",
            "sender": {"name": BOB, "type": "HUMAN"},
            "text": "denied",
            "argumentText": "denied",
            "thread": {"name": "spaces/DM1/threads/t1"},
            "space": {"name": "spaces/DM1", "type": "DM"}
        },
        "space": {"name": "spaces/DM1", "type": "DM"},
        "user": {"name": BOB, "type": "HUMAN"}
    });
    let response = post_event(&client, port, &token, bob).await.unwrap();
    assert_eq!(response.status(), 200);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(fixture.sends().len(), 0);
    assert_eq!(model.requests().len(), 2);

    let card = json!({
        "type": "CARD_CLICKED",
        "message": {
            "name": "spaces/DM1/messages/card1",
            "thread": {"name": "spaces/DM1/threads/t1"},
            "space": {"name": "spaces/DM1", "type": "DM"}
        },
        "space": {"name": "spaces/DM1", "type": "DM"},
        "user": {"name": ALICE, "type": "HUMAN"},
        "action": {
            "actionMethodName": "choose",
            "parameters": [{"key": "choice", "value": "yes"}]
        }
    });
    let response = post_event(&client, port, &token, card).await.unwrap();
    assert_eq!(response.status(), 200);
    wait_sends(&fixture, 1).await;
    let third = fixture.take_sends().remove(0);
    assert_eq!(third.body["text"], "answer yes");
    assert_eq!(model.requests().len(), 3);

    gateway.shutdown().await.unwrap();
    let resumed = model.gateway(root.path(), vec![]).await;
    let status = wait_status(&resumed, |status| {
        status["verification"]["google-chat-one"]["ready"] == true
    })
    .await;
    let port = status["verification"]["google-chat-one"]["webhook_port"]
        .as_u64()
        .unwrap() as u16;
    let response = post_event(
        &client,
        port,
        &token,
        dm_event("spaces/DM1/messages/m1", "hello"),
    )
    .await
    .unwrap();
    assert_eq!(response.status(), 200);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(fixture.sends().len(), 0);
    assert_eq!(model.requests().len(), 3);

    let response = post_event(
        &client,
        port,
        &token,
        dm_event("spaces/DM1/messages/m3", "after restart"),
    )
    .await
    .unwrap();
    assert_eq!(response.status(), 200);
    wait_sends(&fixture, 1).await;
    let fourth = fixture.take_sends().remove(0);
    assert_eq!(fourth.body["text"], "answer after restart");
    assert_eq!(model.requests().len(), 4);
    assert!(fixture.token_requests() >= 2);

    resumed
        .enable_adapter("google-chat-one", false)
        .await
        .unwrap();
    let stopped = post_event(
        &client,
        port,
        &token,
        dm_event("spaces/DM1/messages/m4", "disabled"),
    )
    .await;
    assert!(stopped.is_err() || stopped.unwrap().status() != 200);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(fixture.sends().len(), 0);
    assert_eq!(model.requests().len(), 4);
    resumed.shutdown().await.unwrap();
}

#[tokio::test]
async fn intake_rejects_malformed_and_non_object_json() {
    let root = tempfile::tempdir().unwrap();
    let key = Arc::new(TestKey::load());
    let fixture = Fixture::start(key.clone()).await;
    let model = model().await;
    let gateway = model.gateway(root.path(), vec![]).await;
    let status = configure_and_enroll(&gateway, &fixture, &key, "google-chat-json").await;
    let port = status["verification"]["google-chat-json"]["webhook_port"]
        .as_u64()
        .unwrap() as u16;
    let client = reqwest::Client::new();
    let token = signed_token(&key, ISSUER, PROJECT, 300);
    for body in ["{not-json", "[]", "null"] {
        let response = post_raw(&client, port, &token, body).await.unwrap();
        assert_eq!(response.status(), 400, "{body}");
    }
    let response = post_event(
        &client,
        port,
        &token,
        dm_event("spaces/DM1/messages/after-bad-json", "hello"),
    )
    .await
    .unwrap();
    assert_eq!(response.status(), 200);
    wait_sends(&fixture, 1).await;
    assert_eq!(fixture.take_sends().remove(0).body["text"], "answer hello");
    gateway.shutdown().await.unwrap();
}

#[tokio::test]
async fn deny_only_prompt_fixture_omits_approval_commands() {
    let key = Arc::new(TestKey::load());
    let fixture = Fixture::start(key.clone()).await;
    let origin = reqwest::Url::parse(&format!("{}/", fixture.origin)).unwrap();
    let api = crate::api::Api::new(
        origin,
        format!("{}/token", fixture.origin),
        SERVICE_ACCOUNT.into(),
        &key.pem(),
    )
    .unwrap();
    let intent = DeliveryIntent {
        id: "deny-only-prompt".into(),
        room: Room {
            kind: RoomKind::Direct,
            chat: "spaces/DM1".into(),
            thread: Some("spaces/DM1/threads/t1".into()),
        },
        reply_anchor: Some("spaces/DM1/messages/m1".into()),
        edit_target: None,
        body: DeliveryBody::Prompt {
            action_id: "approval-1".into(),
            prompt: Prompt::Approval {
                text: "Preview shortened and the full command could not be shown here, so only Deny is offered.".into(),
                allow_session: true,
                allow_persistent: true,
                deny_only: true,
            },
        },
    };
    let parts = crate::delivery::prepare(&intent).unwrap();
    assert_eq!(parts.len(), 1);
    let DeliveryBody::Reply(message) = &parts[0].body else {
        panic!("deny-only prompt must render as text");
    };
    let cancel = tokio_util::sync::CancellationToken::new();
    api.create_message(
        &parts[0].room.chat,
        parts[0].room.thread.as_deref(),
        &message.text,
        &cancel,
    )
    .await
    .unwrap();
    let sent = fixture.take_sends().remove(0);
    let text = sent.body["text"].as_str().unwrap();
    assert!(text.ends_with("Reply with /deny"));
    assert!(!text.contains("/approve"));
    assert!(!text.contains("approve-session"));
    assert!(!text.contains("approve-always"));
}

#[tokio::test]
async fn recorded_message_with_gateway_failure_remains_uncertain_without_retry() {
    let root = tempfile::tempdir().unwrap();
    let key = Arc::new(TestKey::load());
    let fixture = Fixture::start(key.clone()).await;
    let model = model().await;
    let gateway = model.gateway(root.path(), vec![]).await;
    let status = configure_and_enroll(&gateway, &fixture, &key, "google-chat-uncertain").await;
    let port = status["verification"]["google-chat-uncertain"]["webhook_port"]
        .as_u64()
        .unwrap() as u16;
    let client = reqwest::Client::new();
    let token = signed_token(&key, ISSUER, PROJECT, 300);
    fixture.fail_next_create(StatusCode::BAD_GATEWAY);

    let response = post_event(
        &client,
        port,
        &token,
        dm_event("spaces/DM1/messages/lost", "hello"),
    )
    .await
    .unwrap();
    assert_eq!(response.status(), 200);
    wait_status(&gateway, |status| {
        status["deliveries"]
            .as_array()
            .is_some_and(|rows| rows.iter().any(|row| row["part_state"] == "uncertain"))
    })
    .await;
    assert_eq!(fixture.sends().len(), 1);
    assert_eq!(fixture.sends()[0].body["text"], "answer hello");
    assert_eq!(model.requests().len(), 1);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(fixture.sends().len(), 1);
    assert_eq!(model.requests().len(), 1);
    gateway.shutdown().await.unwrap();

    let resumed = model.gateway(root.path(), vec![]).await;
    let status = wait_status(&resumed, |status| {
        status["verification"]["google-chat-uncertain"]["ready"] == true
    })
    .await;
    assert!(
        status["deliveries"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["part_state"] == "uncertain")
    );
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(fixture.sends().len(), 1);
    assert_eq!(model.requests().len(), 1);
    resumed.shutdown().await.unwrap();
}
