use axum::{
    Json, Router,
    extract::{Query, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use mercury_gateway_core::{
    RunningGateway,
    messaging::{
        EnrollmentCredential,
        test_support::{Model, dispatch},
    },
};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, VecDeque},
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{net::TcpListener, task::JoinHandle};

const ACCOUNT: &str = "wx-account-fixture";
const TOKEN: &str = "fixture-token";
const ALICE: &str = "alice@im.wechat";

#[derive(Default)]
struct Service {
    origin: String,
    serial: u64,
    sends: Vec<Value>,
    uploads: Vec<Value>,
    uploaded: Vec<(String, Vec<u8>)>,
    media: HashMap<String, Vec<u8>>,
    queue: VecDeque<Value>,
    cursor: u64,
}

struct Fixture {
    origin: String,
    cdn_origin: String,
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
        let cdn_origin = format!("{origin}/c2c");
        let service = Arc::new(Mutex::new(Service {
            origin: origin.clone(),
            ..Service::default()
        }));
        let app = Router::new()
            .route("/ilink/bot/getconfig", post(get_config))
            .route("/ilink/bot/getupdates", post(get_updates))
            .route("/ilink/bot/sendmessage", post(send_message))
            .route("/ilink/bot/getuploadurl", post(get_upload_url))
            .route("/cdn/upload", post(upload))
            .route("/cdn/download", get(download))
            .with_state(service.clone());
        let task = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        Self {
            origin,
            cdn_origin,
            service,
            task,
        }
    }

    fn sends(&self) -> Vec<Value> {
        self.service.lock().unwrap().sends.clone()
    }

    fn take_sends(&self) -> Vec<Value> {
        std::mem::take(&mut self.service.lock().unwrap().sends)
    }

    fn uploads(&self) -> Vec<Value> {
        self.service.lock().unwrap().uploads.clone()
    }

    fn uploaded(&self) -> Vec<(String, Vec<u8>)> {
        self.service.lock().unwrap().uploaded.clone()
    }

    fn push_message(&self, message: Value) {
        self.service.lock().unwrap().queue.push_back(message);
    }

    fn push_text(&self, id: i64, text: &str, context_token: &str) {
        self.push_message(json!({
            "message_id": id,
            "from_user_id": ALICE,
            "to_user_id": ACCOUNT,
            "message_type": 1,
            "message_state": 2,
            "context_token": context_token,
            "item_list": [{"type": 1, "text_item": {"text": text}}],
        }));
    }

    fn push_text_with_files(
        &self,
        id: i64,
        text: &str,
        context_token: &str,
        files: &[(&str, &[u8])],
    ) {
        let mut service = self.service.lock().unwrap();
        let origin = service.origin.clone();
        let mut items = vec![json!({"type": 1, "text_item": {"text": text}})];
        for (index, (name, bytes)) in files.iter().enumerate() {
            let key = [index as u8 + 1; 16];
            let ciphertext = crate::media::encrypt(bytes, &key);
            let param = format!("in-{id}-{index}");
            service.media.insert(param.clone(), ciphertext);
            items.push(json!({
                "type": 4,
                "file_item": {
                    "file_name": name,
                    "len": bytes.len().to_string(),
                    "media": {
                        "full_url": format!("{origin}/cdn/download?encrypted_query_param={param}"),
                        "aes_key": crate::media::encode_key(&key),
                        "encrypt_type": 1,
                    },
                },
            }));
        }
        service.queue.push_back(json!({
            "message_id": id,
            "from_user_id": ALICE,
            "to_user_id": ACCOUNT,
            "message_type": 1,
            "message_state": 2,
            "context_token": context_token,
            "item_list": items,
        }));
    }
}

fn check_headers(headers: &HeaderMap) {
    assert_eq!(
        headers
            .get("authorization")
            .and_then(|value| value.to_str().ok()),
        Some("Bearer fixture-token")
    );
    assert_eq!(
        headers
            .get("authorizationtype")
            .and_then(|value| value.to_str().ok()),
        Some("ilink_bot_token")
    );
    assert_eq!(
        headers
            .get("ilink-app-id")
            .and_then(|value| value.to_str().ok()),
        Some("bot")
    );
    assert!(
        headers
            .get("x-wechat-uin")
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| !value.is_empty())
    );
}

async fn get_config(headers: HeaderMap) -> Json<Value> {
    check_headers(&headers);
    Json(json!({"ret": 0, "typing_ticket": "fixture-ticket"}))
}

async fn get_updates(
    State(service): State<Arc<Mutex<Service>>>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Json<Value> {
    check_headers(&headers);
    assert!(body["get_updates_buf"].is_string());
    let mut service = service.lock().unwrap();
    let messages: Vec<Value> = service.queue.drain(..).collect();
    if !messages.is_empty() {
        service.cursor += 1;
    }
    Json(json!({
        "ret": 0,
        "msgs": messages,
        "get_updates_buf": format!("cursor-{}", service.cursor),
    }))
}

async fn send_message(
    State(service): State<Arc<Mutex<Service>>>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Json<Value> {
    check_headers(&headers);
    service.lock().unwrap().sends.push(body);
    Json(json!({"ret": 0}))
}

async fn get_upload_url(
    State(service): State<Arc<Mutex<Service>>>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Json<Value> {
    check_headers(&headers);
    let mut service = service.lock().unwrap();
    service.uploads.push(body.clone());
    let origin = service.origin.clone();
    let filekey = body["filekey"].as_str().unwrap_or_default();
    Json(json!({
        "upload_full_url": format!("{origin}/cdn/upload?filekey={filekey}"),
        "upload_param": "fixture-upload-param",
    }))
}

async fn upload(State(service): State<Arc<Mutex<Service>>>, body: axum::body::Bytes) -> Response {
    let mut service = service.lock().unwrap();
    service.serial += 1;
    let param = format!("upload-{}", service.serial);
    service.uploaded.push((param.clone(), body.to_vec()));
    let mut headers = HeaderMap::new();
    headers.insert("x-encrypted-param", param.parse().unwrap());
    (StatusCode::OK, headers).into_response()
}

async fn download(
    State(service): State<Arc<Mutex<Service>>>,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let Some(param) = query.get("encrypted_query_param") else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let service = service.lock().unwrap();
    match service.media.get(param) {
        Some(bytes) => (StatusCode::OK, bytes.clone()).into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

fn model() -> impl std::future::Future<Output = Model> {
    async { Model::new().await.with_stock_adapter(crate::STOCK_ADAPTER) }
}

fn install_weixin_package(root: &std::path::Path) {
    use mercury_engine::plugins::{Installed, PluginProvenance, PluginSource, updates};
    let row = updates::catalog_for_review(root)
        .unwrap()
        .into_iter()
        .find(|row| row.name == "weixin")
        .unwrap();
    let source = PluginSource::from_catalog(&row.entry).unwrap();
    let checkout = root.join("plugins/weixin");
    std::fs::create_dir_all(&checkout).unwrap();
    std::fs::write(
        checkout.join("plugin.yaml"),
        "name: weixin\nversion: 3.1.0\ndescription: Fixture\n",
    )
    .unwrap();
    std::fs::write(checkout.join("__init__.py"), "").unwrap();
    let generation = "generation-0123456789abcdef";
    let packages = root
        .join("plugin-data/weixin/python-package-generations")
        .join(generation);
    std::fs::create_dir_all(&packages).unwrap();
    let provenance = PluginProvenance::capture(source, &checkout, &[], Some(&packages)).unwrap();
    let installed = Installed {
        name: "weixin".into(),
        title: "Weixin".into(),
        version: "3.1.0".into(),
        description: "Fixture".into(),
        sha: row.entry.sha,
        enabled: true,
        servers: vec!["python".into()],
        skills: vec![],
        revision: 0,
        python_package_generation: Some(generation.into()),
        provenance: Some(provenance),
    };
    std::fs::create_dir_all(root.join("plugins")).unwrap();
    std::fs::write(
        root.join("plugins/installed.json"),
        serde_json::to_vec_pretty(&vec![installed]).unwrap(),
    )
    .unwrap();
}

async fn configure_and_enroll(gateway: &RunningGateway, fixture: &Fixture, name: &str) -> Value {
    let settings = json!({
        "account_id": ACCOUNT,
        "api_origin": fixture.origin,
        "cdn_origin": fixture.cdn_origin,
        "access": {"users": [ALICE], "operators": [ALICE], "direct_tools": true}
    });
    dispatch(
        gateway,
        "messaging.profile.weixin.create",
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
            EnrollmentCredential::new(TOKEN.into()).unwrap(),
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
    .expect("Weixin gateway status condition")
}

async fn wait_sends(fixture: &Fixture, count: usize) {
    tokio::time::timeout(Duration::from_secs(15), async {
        while fixture.sends().len() < count {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("Weixin fixture sends");
}

fn input_row<'a>(status: &'a Value, id: &str) -> &'a Value {
    status["input"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == id)
        .unwrap_or_else(|| panic!("input row {id} missing from {status}"))
}

#[test]
fn settings_require_an_enabled_weixin_package() {
    let root = tempfile::tempdir().unwrap();
    let settings = json!({"account_id": ACCOUNT});
    assert!(crate::configure(root.path(), settings.clone()).is_err());
    install_weixin_package(root.path());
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
    assert!(crate::configure(root.path(), settings).is_err());
}

#[tokio::test]
async fn weixin_peer_conversation_replay_after_reconnect_keeps_one_turn_receipt_and_media() {
    let root = tempfile::tempdir().unwrap();
    install_weixin_package(root.path());
    let fixture = Fixture::start().await;
    let model = model().await;
    let gateway = model.gateway(root.path(), vec![]).await;
    let status = configure_and_enroll(&gateway, &fixture, "weixin-one").await;
    assert_eq!(
        status["verification"]["weixin-one"]["package_version"],
        "3.1.0"
    );

    fixture.push_text_with_files(
        1001,
        "hello",
        "ctx-1",
        &[
            ("one.txt", b"first payload"),
            ("two.txt", b"second payload"),
        ],
    );
    wait_sends(&fixture, 1).await;
    let first = fixture.take_sends().remove(0);
    assert_eq!(first["msg"]["to_user_id"], ALICE);
    assert_eq!(first["msg"]["context_token"], "ctx-1");
    assert_eq!(first["msg"]["item_list"][0]["type"], 1);
    assert_eq!(
        first["msg"]["item_list"][0]["text_item"]["text"],
        "answer attachment"
    );
    let requests = model.requests();
    assert_eq!(requests.len(), 1);
    let parts = requests[0]["messages"].as_array().unwrap().last().unwrap()["content"]
        .as_array()
        .unwrap();
    assert_eq!(parts.len(), 3);
    assert!(parts[0]["text"].as_str().unwrap().contains("hello"));
    assert_eq!(parts[1]["text"], "Attached file \"one.txt\"\nfirst payload");
    assert_eq!(
        parts[2]["text"],
        "Attached file \"two.txt\"\nsecond payload"
    );
    let status = wait_status(&gateway, |status| {
        status["input"].as_array().is_some_and(|rows| {
            rows.iter()
                .any(|row| row["id"] == "wx-1001" && row["state"] == "done")
        })
    })
    .await;
    let turns = model.requests().len();
    let deliveries = status["deliveries"].as_array().unwrap().len();
    gateway.shutdown().await.unwrap();

    let resumed = model.gateway(root.path(), vec![]).await;
    let status = wait_status(&resumed, |status| {
        status["verification"]["weixin-one"]["ready"] == true
    })
    .await;
    assert_eq!(
        status["verification"]["weixin-one"]["package_version"],
        "3.1.0"
    );
    fixture.push_text_with_files(
        1001,
        "hello",
        "ctx-1",
        &[
            ("one.txt", b"first payload"),
            ("two.txt", b"second payload"),
        ],
    );
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(fixture.sends().len(), 0);
    assert_eq!(model.requests().len(), turns);
    let status = resumed.messaging_status().await.unwrap();
    assert_eq!(status["deliveries"].as_array().unwrap().len(), deliveries);
    assert_eq!(input_row(&status, "wx-1001")["state"], "done");

    fixture.push_text(1002, "after reconnect", "ctx-2");
    wait_sends(&fixture, 1).await;
    let followup = fixture.take_sends().remove(0);
    assert_eq!(followup["msg"]["to_user_id"], ALICE);
    assert_eq!(followup["msg"]["context_token"], "ctx-2");
    assert_eq!(
        followup["msg"]["item_list"][0]["text_item"]["text"],
        "answer after reconnect"
    );
    assert_eq!(model.requests().len(), turns + 1);

    resumed.enable_adapter("weixin-one", false).await.unwrap();
    fixture.push_text(1003, "disabled", "ctx-3");
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(fixture.sends().len(), 0);
    assert_eq!(model.requests().len(), turns + 1);
    resumed.shutdown().await.unwrap();
}

#[tokio::test]
async fn weixin_reply_uploads_encrypted_media_and_preserves_identity() {
    let root = tempfile::tempdir().unwrap();
    install_weixin_package(root.path());
    let fixture = Fixture::start().await;
    let model = model().await;
    let gateway = model.gateway(root.path(), vec![]).await;
    configure_and_enroll(&gateway, &fixture, "weixin-media").await;

    fixture.push_text(2000, "hello", "ctx-media");
    wait_sends(&fixture, 1).await;
    let status = wait_status(&gateway, |status| {
        status["input"].as_array().is_some_and(|rows| {
            rows.iter()
                .any(|row| row["id"] == "wx-2000" && row["state"] == "done")
        })
    })
    .await;
    let session = input_row(&status, "wx-2000")["session"]
        .as_str()
        .unwrap()
        .to_owned();
    let workspace = root
        .path()
        .join("sessions")
        .join(&session)
        .join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    std::fs::write(workspace.join("result.txt"), b"scoped artifact").unwrap();
    fixture.take_sends();

    model.set_waiting_reply(
        "saved
MEDIA:result.txt",
    );
    model.release_waiting_turn();
    fixture.push_text(2001, "steer wait", "ctx-media");
    wait_sends(&fixture, 2).await;
    let sends = fixture.take_sends();
    assert_eq!(sends[0]["msg"]["item_list"][0]["type"], 1);
    assert_eq!(
        sends[0]["msg"]["item_list"][0]["text_item"]["text"],
        "saved"
    );
    let item = &sends[1]["msg"]["item_list"][0];
    assert_eq!(item["type"], 4);
    assert_eq!(item["file_item"]["file_name"], "result.txt");
    assert_eq!(item["file_item"]["len"], "15");
    let param = item["file_item"]["media"]["encrypt_query_param"]
        .as_str()
        .unwrap();
    let key = item["file_item"]["media"]["aes_key"].as_str().unwrap();
    let uploaded = fixture.uploaded();
    let (_, ciphertext) = uploaded
        .iter()
        .find(|(stored, _)| stored == param)
        .expect("uploaded media");
    let plaintext = crate::media::decrypt(ciphertext, key).unwrap();
    assert_eq!(plaintext, b"scoped artifact");
    let uploads = fixture.uploads();
    assert_eq!(uploads.len(), 1);
    assert_eq!(uploads[0]["rawsize"], 15);
    assert_eq!(
        uploads[0]["rawfilemd5"],
        crate::media::md5_hex(b"scoped artifact")
    );
    assert_eq!(uploads[0]["filesize"], ciphertext.len());
    assert_eq!(uploads[0]["media_type"], 3);
    assert_eq!(uploads[0]["to_user_id"], ALICE);
    gateway.shutdown().await.unwrap();
}

#[test]
fn settings_and_credentials_are_bound_to_the_application_and_api_origin() {
    use super::{Settings, replace_credential};
    let base = json!({"account_id": ACCOUNT});
    assert!(replace_credential(
        &base,
        &json!({"account_id":ACCOUNT,"cdn_origin":"http://localhost:1234"})
    ));
    let mut settings: Settings = serde_json::from_value(base.clone()).unwrap();
    settings.validate().unwrap();
    assert!(!replace_credential(
        &base,
        &json!({"account_id":ACCOUNT,"intents":12})
    ));
    assert!(replace_credential(&base, &json!({"account_id":"another"})));
    for origin in ["http://localhost:8888", "http://127.0.0.1:1234"] {
        settings.api_origin = Some(origin.into());
        settings.validate().unwrap();
        assert!(replace_credential(
            &base,
            &serde_json::to_value(&settings).unwrap()
        ));
    }
    for origin in [
        "http://example.com:8888",
        "http://localhost",
        "http://user@localhost:1234",
        "http://localhost:1234/?query",
    ] {
        settings.api_origin = Some(origin.into());
        assert!(settings.validate().is_err());
    }
    settings.api_origin = None;
    for id in [" ".to_string(), "x".repeat(129), "id\n".to_string()] {
        settings.account_id = id;
        assert!(settings.validate().is_err());
    }
}

#[tokio::test]
async fn deny_only_approval_prompt_never_offers_approval() {
    use mercury_gateway_core::messaging::{
        Adapter, DeliveryBody, DeliveryIntent, Prompt, Room, RoomKind,
    };
    use tokio_util::sync::CancellationToken;

    let fixture = Fixture::start().await;
    let settings: crate::Settings = serde_json::from_value(json!({
        "account_id": ACCOUNT,
        "api_origin": fixture.origin,
        "cdn_origin": fixture.cdn_origin,
    }))
    .unwrap();
    let (api_origin, cdn_origin) = settings.origins().unwrap();
    let connection = Arc::new(crate::Connection {
        api: crate::Api::new(api_origin, cdn_origin, ACCOUNT.into(), TOKEN.into()).unwrap(),
        settings,
        status: Arc::new(Mutex::new(Value::Null)),
    });
    let adapter = crate::Weixin(connection.clone());
    let intent = DeliveryIntent {
        id: "approval-deny-only".into(),
        room: Room {
            kind: RoomKind::Direct,
            chat: ALICE.into(),
            thread: None,
        },
        reply_anchor: None,
        edit_target: None,
        body: DeliveryBody::Prompt {
            action_id: "action-deny-only".into(),
            prompt: Prompt::Approval {
                text: "Command shortened and the full command could not be shown here, so only Deny is offered. Review it in the CLI or Desktop app.".into(),
                allow_session: true,
                allow_persistent: true,
                deny_only: true,
            },
        },
    };
    let parts = adapter.prepare(&intent).expect("deny-only approval prompt");
    assert_eq!(parts.len(), 1);
    let DeliveryBody::Reply(message) = &parts[0].body else {
        panic!("approval prompt must render as text");
    };
    assert!(message.text.ends_with("Reply with /deny"));
    assert!(!message.text.contains("/approve"));
    let cancel = CancellationToken::new();
    connection
        .api
        .send_message(
            ALICE,
            "ctx-deny-only",
            "wx-approval-deny-only-0",
            vec![json!({"type": 1, "text_item": {"text": message.text}})],
            &cancel,
        )
        .await
        .unwrap();
    let sends = fixture.take_sends();
    assert_eq!(sends.len(), 1);
    let posted = sends[0]["msg"]["item_list"][0]["text_item"]["text"]
        .as_str()
        .unwrap();
    assert!(posted.ends_with("Reply with /deny"));
    assert!(!posted.contains("/approve"));
}

#[test]
fn verified_identity_does_not_imply_poll_readiness() {
    use super::{Adapter, AdapterFactory, Api, Connection, Factory, Settings, Weixin};
    for (fixture, expected) in [
        (None, Some("https://ilinkai.weixin.qq.com")),
        (Some("http://localhost:1234"), None),
    ] {
        let settings: Settings =
            serde_json::from_value(json!({"account_id":ACCOUNT,"api_origin":fixture})).unwrap();
        let (api, cdn) = settings.origins().unwrap();
        let status = Arc::new(Mutex::new(Value::Null));
        let factory = Factory {
            settings: settings.clone(),
            status: status.clone(),
            package_version: "1".into(),
        };
        assert_eq!(
            factory.descriptor().capabilities.prompt_text,
            super::PROMPT_TEXT
        );
        let adapter = Weixin(Arc::new(Connection {
            api: Api::new(api, cdn, ACCOUNT.into(), TOKEN.into()).unwrap(),
            settings,
            status,
        }));
        assert!(!adapter.initial_transport_ready());
        let identity = adapter.verified_installation().unwrap();
        assert_eq!(identity.installation, ACCOUNT);
        assert_eq!(identity.origin.as_deref(), expected);
    }
}
