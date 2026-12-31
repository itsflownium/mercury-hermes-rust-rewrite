use axum::{
    Json, Router,
    extract::{Query, State},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use mercury_gateway_core::{
    RunningGateway,
    messaging::{
        DeliveryBody, DeliveryIntent, EnrollmentCredential, Prompt, Room, RoomKind,
        test_support::{Model, dispatch},
    },
};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    path::Path,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{net::TcpListener, task::JoinHandle};
use tokio_util::sync::CancellationToken;

const ALICE: &str = "+15550002222";
const BOB: &str = "+15550003333";
const PASSWORD: &str = "fixture-password";
const PATH_TOKEN: &str = "fixture-webhook-secret";
const DM_CHAT: &str = "iMessage;-;+15550002222";
const GROUP_CHAT: &str = "iMessage;+;group-1";

struct Sent {
    chat_guid: String,
    temp_guid: String,
    message: String,
    method: String,
}

struct Service {
    password: String,
    serial: u64,
    sends: Vec<Sent>,
    webhooks: Vec<Value>,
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
        let service = Arc::new(Mutex::new(Service {
            password: PASSWORD.into(),
            serial: 0,
            sends: Vec::new(),
            webhooks: Vec::new(),
        }));
        let app = Router::new()
            .route("/api/v1/server/info", get(server_info))
            .route("/api/v1/webhook", post(register_webhook))
            .route("/api/v1/message/text", post(send_text))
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
                chat_guid: sent.chat_guid.clone(),
                temp_guid: sent.temp_guid.clone(),
                message: sent.message.clone(),
                method: sent.method.clone(),
            })
            .collect()
    }

    fn take_sends(&self) -> Vec<Sent> {
        std::mem::take(&mut self.service.lock().unwrap().sends)
    }

    fn webhooks(&self) -> Vec<Value> {
        self.service.lock().unwrap().webhooks.clone()
    }
}

fn check_password(query: &HashMap<String, String>, service: &Service) {
    assert_eq!(
        query.get("password").map(String::as_str),
        Some(service.password.as_str())
    );
}

async fn server_info(
    State(service): State<Arc<Mutex<Service>>>,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let service = service.lock().unwrap();
    check_password(&query, &service);
    Json(json!({"data":{"server_version":"fixture","os_version":"macOS"}})).into_response()
}

async fn register_webhook(
    State(service): State<Arc<Mutex<Service>>>,
    Query(query): Query<HashMap<String, String>>,
    Json(body): Json<Value>,
) -> Response {
    let mut service = service.lock().unwrap();
    check_password(&query, &service);
    service.serial += 1;
    let id = format!("webhook-{}", service.serial);
    service.webhooks.push(body);
    Json(json!({"data":{"id":id,"url":service.webhooks.last().unwrap()["url"]}})).into_response()
}

async fn send_text(
    State(service): State<Arc<Mutex<Service>>>,
    Query(query): Query<HashMap<String, String>>,
    Json(body): Json<Value>,
) -> Response {
    let mut service = service.lock().unwrap();
    check_password(&query, &service);
    service.serial += 1;
    let guid = format!("sent-{}", service.serial);
    service.sends.push(Sent {
        chat_guid: body["chatGuid"].as_str().unwrap_or_default().to_owned(),
        temp_guid: body["tempGuid"].as_str().unwrap_or_default().to_owned(),
        message: body["message"].as_str().unwrap_or_default().to_owned(),
        method: body["method"].as_str().unwrap_or_default().to_owned(),
    });
    Json(json!({"data":{"guid":guid}})).into_response()
}

fn model() -> impl std::future::Future<Output = Model> {
    async { Model::new().await.with_stock_adapter(crate::STOCK_ADAPTER) }
}

#[tokio::test]
async fn deny_only_approval_prompt_offers_no_approval_command() {
    let fixture = Fixture::start().await;
    let settings = json!({
        "server_url": fixture.origin,
        "webhook_port": 0,
        "webhook_secret": PATH_TOKEN,
        "bot_handle": "@mercury-bot",
        "access": {
            "users": [ALICE],
            "operators": [ALICE]
        }
    });
    let configuration = crate::configure(Path::new("."), settings).unwrap();
    let verified = configuration
        .factory
        .connect_enrolled(
            EnrollmentCredential::new(PASSWORD.into()).unwrap(),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    let intent = DeliveryIntent {
        id: "deny-only-card".into(),
        room: Room {
            kind: RoomKind::Direct,
            chat: DM_CHAT.into(),
            thread: None,
        },
        reply_anchor: Some("msg-1".into()),
        edit_target: None,
        body: DeliveryBody::Prompt {
            action_id: "action-1".into(),
            prompt: Prompt::Approval {
                text: "Preview shortened (20 characters) and the full command could not be shown here, \
                       so only Deny is offered. Review it in the CLI or Desktop app."
                    .into(),
                allow_session: true,
                allow_persistent: true,
                deny_only: true,
            },
        },
    };
    let parts = verified.adapter.prepare(&intent).unwrap();
    assert_eq!(parts.len(), 1);
    let DeliveryBody::Reply(message) = &parts[0].body else {
        panic!("expected a text reply");
    };
    assert!(message.text.ends_with("Reply with /deny"));
    assert!(!message.text.contains("/approve"));
}

async fn configure_and_enroll(gateway: &RunningGateway, fixture: &Fixture, name: &str) -> Value {
    let settings = json!({
        "server_url": fixture.origin,
        "webhook_port": 0,
        "webhook_secret": PATH_TOKEN,
        "bot_handle": "@mercury-bot",
        "access": {
            "users": [ALICE],
            "operators": [ALICE],
            "direct_tools": true,
            "rooms": {GROUP_CHAT: {"mention_required": true}}
        }
    });
    dispatch(
        gateway,
        "messaging.profile.bluebubbles.create",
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
            EnrollmentCredential::new(PASSWORD.into()).unwrap(),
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
    .expect("BlueBubbles gateway status condition")
}

async fn wait_sends(fixture: &Fixture, count: usize) {
    tokio::time::timeout(Duration::from_secs(15), async {
        while fixture.sends().len() < count {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("BlueBubbles fixture sends");
}

async fn post_webhook(
    client: &reqwest::Client,
    port: u16,
    webhook_path: &str,
    event: Value,
) -> reqwest::Result<reqwest::Response> {
    client
        .post(format!(
            "http://127.0.0.1:{port}/bluebubbles/webhook/{webhook_path}"
        ))
        .json(&event)
        .send()
        .await
}

fn dm_event(guid: &str, text: &str) -> Value {
    json!({
        "type": "new-message",
        "data": {
            "guid": guid,
            "text": text,
            "handle": {"address": ALICE},
            "chats": [{
                "guid": DM_CHAT,
                "style": 43,
                "participants": [{"address": ALICE}]
            }],
            "isFromMe": false
        }
    })
}

fn group_event(guid: &str, text: &str) -> Value {
    json!({
        "type": "new-message",
        "data": {
            "guid": guid,
            "text": text,
            "handle": {"address": ALICE},
            "chats": [{
                "guid": GROUP_CHAT,
                "style": 45,
                "participants": [{"address": ALICE}, {"address": BOB}]
            }],
            "isFromMe": false
        }
    })
}

#[tokio::test]
async fn bluebubbles_dm_group_redelivery_restart_and_revocation() {
    let root = tempfile::tempdir().unwrap();
    let fixture = Fixture::start().await;
    let model = model().await;
    let gateway = model.gateway(root.path(), vec![]).await;
    let status = configure_and_enroll(&gateway, &fixture, "bluebubbles-one").await;
    let port = status["verification"]["bluebubbles-one"]["webhook_port"]
        .as_u64()
        .unwrap() as u16;
    let webhooks = fixture.webhooks();
    assert_eq!(webhooks.len(), 1);
    assert_eq!(
        webhooks[0]["url"],
        format!("http://127.0.0.1:{port}/bluebubbles/webhook/{PATH_TOKEN}")
    );
    assert_eq!(webhooks[0]["events"], json!(["new-message"]));
    let client = reqwest::Client::new();

    let response = post_webhook(&client, port, PATH_TOKEN, dm_event("msg-1", "hello"))
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    wait_sends(&fixture, 1).await;
    let first = fixture.take_sends().remove(0);
    assert_eq!(first.chat_guid, DM_CHAT);
    assert_eq!(first.message, "answer hello");
    assert_eq!(first.method, "apple-script");
    assert!(first.temp_guid.starts_with("mercury-"));
    assert_eq!(model.requests().len(), 1);

    let response = post_webhook(
        &client,
        port,
        PATH_TOKEN,
        group_event("msg-2", "@mercury-bot thread hello"),
    )
    .await
    .unwrap();
    assert_eq!(response.status(), 200);
    wait_sends(&fixture, 1).await;
    let second = fixture.take_sends().remove(0);
    assert_eq!(second.chat_guid, GROUP_CHAT);
    assert_eq!(second.message, "answer @mercury-bot thread hello");
    assert_eq!(model.requests().len(), 2);

    let response = post_webhook(&client, port, PATH_TOKEN, dm_event("msg-1", "hello"))
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(fixture.sends().len(), 0);
    assert_eq!(model.requests().len(), 2);

    let response = post_webhook(&client, port, "wrong-secret", dm_event("msg-3", "hello"))
        .await
        .unwrap();
    assert_eq!(response.status(), 404);

    let bob = json!({
        "type": "new-message",
        "data": {
            "guid": "msg-bob",
            "text": "denied",
            "handle": {"address": BOB},
            "chats": [{
                "guid": DM_CHAT,
                "style": 43,
                "participants": [{"address": ALICE}]
            }],
            "isFromMe": false
        }
    });
    let response = post_webhook(&client, port, PATH_TOKEN, bob).await.unwrap();
    assert_eq!(response.status(), 200);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(fixture.sends().len(), 0);
    assert_eq!(model.requests().len(), 2);

    gateway.shutdown().await.unwrap();
    let resumed = model.gateway(root.path(), vec![]).await;
    let status = wait_status(&resumed, |status| {
        status["verification"]["bluebubbles-one"]["ready"] == true
    })
    .await;
    let port = status["verification"]["bluebubbles-one"]["webhook_port"]
        .as_u64()
        .unwrap() as u16;
    assert_eq!(fixture.webhooks().len(), 2);
    let response = post_webhook(&client, port, PATH_TOKEN, dm_event("msg-1", "hello"))
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(fixture.sends().len(), 0);
    assert_eq!(model.requests().len(), 2);

    let response = post_webhook(
        &client,
        port,
        PATH_TOKEN,
        dm_event("msg-4", "after restart"),
    )
    .await
    .unwrap();
    assert_eq!(response.status(), 200);
    wait_sends(&fixture, 1).await;
    let third = fixture.take_sends().remove(0);
    assert_eq!(third.message, "answer after restart");
    assert_eq!(model.requests().len(), 3);

    resumed
        .enable_adapter("bluebubbles-one", false)
        .await
        .unwrap();
    let stopped = post_webhook(&client, port, PATH_TOKEN, dm_event("msg-5", "disabled")).await;
    assert!(stopped.is_err() || stopped.unwrap().status() != 200);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(fixture.sends().len(), 0);
    assert_eq!(model.requests().len(), 3);
    resumed.shutdown().await.unwrap();
}
