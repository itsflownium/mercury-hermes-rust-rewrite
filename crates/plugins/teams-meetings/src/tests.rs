use axum::{
    Json, Router,
    body::{Body, Bytes},
    extract::{Path, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use mercury_engine::Config;
use mercury_engine::plugins::{Installed, PluginProvenance, PluginSource, updates};
use mercury_gateway_core::{
    Gateway, GatewayConfig, RunningGateway, messaging::test_support::dispatch,
};
use serde_json::{Value, json};
use std::{
    path::Path as FsPath,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{net::TcpListener, sync::Notify, task::JoinHandle};

const TENANT: &str = "tenant-1";
const CLIENT_ID: &str = "client-1";
const CLIENT_SECRET: &str = "client-secret-1";
const CLIENT_STATE: &str = "client-state-secret-1";
const CHAT_ID: &str = "chat-1";
const MEETING_TRANSCRIPT: &str = "meeting-1";
const MEETING_RECORDING: &str = "meeting-2";
const MEETING_EMPTY: &str = "meeting-3";
const VTT_TEXT: &str = "WEBVTT\n\n00:00:01.000 --> 00:00:04.000\nAlice: We decided to launch the beta next week.\n\n00:00:05.000 --> 00:00:08.000\nAction: Bob will prepare the release notes.\nRisk: the staging environment may slip.\n";

static TEST_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[derive(Clone, Debug)]
struct RequestLog {
    method: String,
    path: String,
}

#[derive(Clone, Debug)]
struct SentMessage {
    path: String,
    authorization: String,
    body: Value,
}

#[derive(Default)]
struct Service {
    serial: u64,
    token_requests: u64,
    requests: Vec<RequestLog>,
    sends: Vec<SentMessage>,
    block_send: bool,
    send_gate: Option<Arc<Notify>>,
    drop_send: bool,
    missing_receipt: bool,
    server_error: bool,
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
        let origin = format!("http://{}/", listener.local_addr().unwrap());
        let service = Arc::new(Mutex::new(Service::default()));
        let app = Router::new()
            .route("/{tenant}/oauth2/v2.0/token", post(token))
            .route(
                "/v1.0/communications/onlineMeetings/{meeting}",
                get(meeting),
            )
            .route(
                "/v1.0/communications/onlineMeetings/{meeting}/transcripts",
                get(transcripts),
            )
            .route(
                "/v1.0/communications/onlineMeetings/{meeting}/transcripts/{transcript}/content",
                get(transcript_content),
            )
            .route(
                "/v1.0/communications/onlineMeetings/{meeting}/recordings",
                get(recordings),
            )
            .route(
                "/v1.0/communications/onlineMeetings/{meeting}/recordings/{recording}/content",
                get(recording_content),
            )
            .route("/v1.0/chats/{chat}/messages", post(send_chat))
            .route(
                "/v1.0/teams/{team}/channels/{channel}/messages",
                post(send_channel),
            )
            .route("/hooks/{channel}", post(incoming_webhook))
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

    fn origin(&self) -> String {
        self.origin.clone()
    }

    fn requests(&self) -> Vec<RequestLog> {
        self.service.lock().unwrap().requests.clone()
    }

    fn sends(&self) -> Vec<SentMessage> {
        self.service.lock().unwrap().sends.clone()
    }

    fn set_block_send(&self, block: bool) {
        let mut service = self.service.lock().unwrap();
        service.block_send = block;
        service.send_gate = block.then(|| Arc::new(Notify::new()));
    }

    fn release_send(&self) {
        let gate = self.service.lock().unwrap().send_gate.clone();
        if let Some(gate) = gate {
            gate.notify_waiters();
        }
    }

    fn set_drop_send(&self, drop: bool) {
        self.service.lock().unwrap().drop_send = drop;
    }

    fn set_missing_receipt(&self, missing: bool) {
        self.service.lock().unwrap().missing_receipt = missing;
    }

    fn set_server_error(&self, server_error: bool) {
        self.service.lock().unwrap().server_error = server_error;
    }
}

fn authorized(headers: &HeaderMap) -> bool {
    let expected = format!("Bearer token-{TENANT}");
    headers
        .get("authorization")
        .and_then(|value| value.to_str().ok())
        == Some(expected.as_str())
}

fn log(service: &Arc<Mutex<Service>>, method: &str, path: &str) {
    service.lock().unwrap().requests.push(RequestLog {
        method: method.into(),
        path: path.into(),
    });
}

async fn token(
    State(service): State<Arc<Mutex<Service>>>,
    Path(tenant): Path<String>,
    body: Bytes,
) -> Response {
    let body = String::from_utf8_lossy(&body);
    if tenant != TENANT
        || !body.contains("grant_type=client_credentials")
        || !body.contains("client_id=client-1")
        || !body.contains("client_secret=client-secret-1")
    {
        return (StatusCode::UNAUTHORIZED, "bad token request").into_response();
    }
    service.lock().unwrap().token_requests += 1;
    Json(json!({
        "access_token": format!("token-{TENANT}"),
        "expires_in": 3600,
        "token_type": "Bearer"
    }))
    .into_response()
}

async fn meeting(
    State(service): State<Arc<Mutex<Service>>>,
    Path(meeting): Path<String>,
    headers: HeaderMap,
) -> Response {
    if !authorized(&headers) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    log(
        &service,
        "GET",
        &format!("/v1.0/communications/onlineMeetings/{meeting}"),
    );
    let subject = match meeting.as_str() {
        MEETING_TRANSCRIPT => "Launch Review",
        MEETING_RECORDING => "Recording Review",
        MEETING_EMPTY => "Empty Review",
        _ => return StatusCode::NOT_FOUND.into_response(),
    };
    Json(json!({
        "id": meeting,
        "subject": subject,
        "joinWebUrl": format!("https://teams.microsoft.com/l/meetup-join/{meeting}"),
        "startDateTime": "2026-12-29T15:00:00Z",
        "endDateTime": "2026-12-29T15:30:00Z",
        "participants": [{"displayName": "Alice"}, {"displayName": "Bob"}]
    }))
    .into_response()
}

async fn transcripts(
    State(service): State<Arc<Mutex<Service>>>,
    Path(meeting): Path<String>,
    headers: HeaderMap,
) -> Response {
    if !authorized(&headers) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    log(
        &service,
        "GET",
        &format!("/v1.0/communications/onlineMeetings/{meeting}/transcripts"),
    );
    if meeting == MEETING_TRANSCRIPT {
        Json(json!({
            "value": [{
                "id": "transcript-1",
                "displayName": "transcript.vtt",
                "status": "available",
                "lastModifiedDateTime": "2026-12-29T15:31:00Z"
            }]
        }))
        .into_response()
    } else {
        Json(json!({"value": []})).into_response()
    }
}

async fn transcript_content(
    State(service): State<Arc<Mutex<Service>>>,
    Path((meeting, transcript)): Path<(String, String)>,
    headers: HeaderMap,
) -> Response {
    if !authorized(&headers) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    log(
        &service,
        "GET",
        &format!("/v1.0/communications/onlineMeetings/{meeting}/transcripts/{transcript}/content"),
    );
    if meeting == MEETING_TRANSCRIPT && transcript == "transcript-1" {
        (
            StatusCode::OK,
            [(header::CONTENT_TYPE, "text/vtt")],
            VTT_TEXT,
        )
            .into_response()
    } else {
        StatusCode::NOT_FOUND.into_response()
    }
}

async fn recordings(
    State(service): State<Arc<Mutex<Service>>>,
    Path(meeting): Path<String>,
    headers: HeaderMap,
) -> Response {
    if !authorized(&headers) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    log(
        &service,
        "GET",
        &format!("/v1.0/communications/onlineMeetings/{meeting}/recordings"),
    );
    if meeting == MEETING_RECORDING {
        Json(json!({
            "value": [{
                "id": "recording-1",
                "displayName": "recording.wav",
                "contentType": "audio/wav",
                "status": "available",
                "lastModifiedDateTime": "2026-12-29T15:32:00Z"
            }]
        }))
        .into_response()
    } else {
        Json(json!({"value": []})).into_response()
    }
}

async fn recording_content(
    State(service): State<Arc<Mutex<Service>>>,
    Path((meeting, recording)): Path<(String, String)>,
    headers: HeaderMap,
) -> Response {
    if !authorized(&headers) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    log(
        &service,
        "GET",
        &format!("/v1.0/communications/onlineMeetings/{meeting}/recordings/{recording}/content"),
    );
    if meeting == MEETING_RECORDING && recording == "recording-1" {
        (
            StatusCode::OK,
            [(header::CONTENT_TYPE, "audio/wav")],
            wav_fixture(),
        )
            .into_response()
    } else {
        StatusCode::NOT_FOUND.into_response()
    }
}

async fn send_chat(
    State(service): State<Arc<Mutex<Service>>>,
    Path(chat): Path<String>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    send(
        &service,
        format!("/v1.0/chats/{chat}/messages"),
        headers,
        body,
    )
    .await
}

async fn send_channel(
    State(service): State<Arc<Mutex<Service>>>,
    Path((team, channel)): Path<(String, String)>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    send(
        &service,
        format!("/v1.0/teams/{team}/channels/{channel}/messages"),
        headers,
        body,
    )
    .await
}

async fn incoming_webhook(
    State(service): State<Arc<Mutex<Service>>>,
    Path(channel): Path<String>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    send_inner(&service, format!("/hooks/{channel}"), headers, body, false).await
}

async fn send(
    service: &Arc<Mutex<Service>>,
    path: String,
    headers: HeaderMap,
    body: Value,
) -> Response {
    if !authorized(&headers) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    send_inner(service, path, headers, body, true).await
}

async fn send_inner(
    service: &Arc<Mutex<Service>>,
    path: String,
    headers: HeaderMap,
    body: Value,
    authorized: bool,
) -> Response {
    let (id, block, gate, drop, missing, server_error) = {
        let mut service = service.lock().unwrap();
        service.serial += 1;
        let id = format!("msg-{}", service.serial);
        service.sends.push(SentMessage {
            path: path.clone(),
            authorization: headers
                .get("authorization")
                .and_then(|value| value.to_str().ok())
                .unwrap_or_default()
                .to_owned(),
            body,
        });
        service.requests.push(RequestLog {
            method: "POST".into(),
            path,
        });
        (
            id,
            service.block_send,
            service.send_gate.clone(),
            service.drop_send,
            service.missing_receipt,
            service.server_error,
        )
    };
    if block && let Some(gate) = gate {
        gate.notified().await;
    }
    if drop {
        let stream = futures_util::stream::once(async {
            Err::<Bytes, std::io::Error>(std::io::Error::other("fixture dropped connection"))
        });
        return Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from_stream(stream))
            .unwrap();
    }
    if missing {
        return Json(json!({})).into_response();
    }
    if server_error {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    }
    if authorized {
        Json(json!({"id": id})).into_response()
    } else {
        Json(json!({"id": format!("hook-{}", id)})).into_response()
    }
}

fn wav_fixture() -> Vec<u8> {
    let samples: Vec<i16> = (0..1600)
        .map(|index| ((index % 200) as i16 - 100) * 100)
        .collect();
    let data_len = (samples.len() * 2) as u32;
    let mut out = Vec::with_capacity(44 + samples.len() * 2);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data_len).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&16_000u32.to_le_bytes());
    out.extend_from_slice(&(16_000u32 * 2).to_le_bytes());
    out.extend_from_slice(&2u16.to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_len.to_le_bytes());
    for sample in samples {
        out.extend_from_slice(&sample.to_le_bytes());
    }
    out
}

fn install_package(root: &FsPath, enabled: bool, version: &str) {
    let row = updates::catalog_for_review(root)
        .unwrap()
        .into_iter()
        .find(|row| row.name == crate::PACKAGE_NAME)
        .unwrap();
    let source = PluginSource::from_catalog(&row.entry).unwrap();
    let checkout = root.join("plugins/teams-pipeline");
    std::fs::create_dir_all(&checkout).unwrap();
    std::fs::write(
        checkout.join("plugin.yaml"),
        format!("name: teams-pipeline\nversion: {version}\ndescription: Fixture\n"),
    )
    .unwrap();
    std::fs::write(checkout.join("__init__.py"), "").unwrap();
    let generation = "generation-0123456789abcdef";
    let packages = root
        .join("plugin-data/teams-pipeline/python-package-generations")
        .join(generation);
    std::fs::create_dir_all(&packages).unwrap();
    let provenance = PluginProvenance::capture(source, &checkout, &[], Some(&packages)).unwrap();
    let installed = Installed {
        name: "teams-pipeline".into(),
        title: "Teams Meeting Pipeline".into(),
        version: version.into(),
        description: "Fixture".into(),
        sha: row.entry.sha.clone(),
        enabled,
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

fn set_package_enabled(root: &FsPath, enabled: bool) {
    let path = root.join("plugins/installed.json");
    let mut installed: Vec<Installed> =
        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    installed[0].enabled = enabled;
    std::fs::write(path, serde_json::to_vec_pretty(&installed).unwrap()).unwrap();
}

fn gateway_config(root: &FsPath) -> GatewayConfig {
    let mut config = GatewayConfig::new(
        root,
        Config {
            base_url: "http://127.0.0.1:1/v1".into(),
            model: "fixture".into(),
            api_key: String::new(),
            ..Default::default()
        },
    );
    config.teams_meetings = Some(crate::PLUGIN);
    config
}

async fn start_gateway(root: &FsPath) -> RunningGateway {
    Gateway::start(gateway_config(root)).await.unwrap()
}

fn base_settings(fixture: &Fixture, client_state: &str) -> Value {
    json!({
        "tenant_id": TENANT,
        "client_id": CLIENT_ID,
        "client_secret": CLIENT_SECRET,
        "webhook_client_state": client_state,
        "graph_origin": fixture.origin(),
        "authority_origin": fixture.origin()
    })
}

fn settings(fixture: &Fixture, chat: &str) -> Value {
    let mut settings = base_settings(fixture, CLIENT_STATE);
    settings["delivery"] = json!({"mode": "graph_chat", "chat_id": chat});
    settings
}

fn settings_with_state(fixture: &Fixture, chat: &str, client_state: &str) -> Value {
    let mut settings = base_settings(fixture, client_state);
    settings["delivery"] = json!({"mode": "graph_chat", "chat_id": chat});
    settings
}

fn incoming_webhook_settings(fixture: &Fixture, url: &str) -> Value {
    let mut settings = base_settings(fixture, CLIENT_STATE);
    settings["delivery"] = json!({"mode": "incoming_webhook", "incoming_webhook_url": url});
    settings
}

async fn configure_with(gateway: &RunningGateway, settings: &Value) {
    dispatch(
        gateway,
        "meetings.configure",
        &json!({"settings": settings}),
        true,
    )
    .await
    .unwrap();
    dispatch(
        gateway,
        "meetings.register_subscription",
        &json!({
            "subscription_id": "sub-1",
            "resource": "communications/onlineMeetings/getAllTranscripts"
        }),
        true,
    )
    .await
    .unwrap();
}

async fn configure(gateway: &RunningGateway, fixture: &Fixture) {
    configure_with(gateway, &settings(fixture, CHAT_ID)).await;
}

fn notification(id: &str, meeting: &str, tenant: &str, subscription: &str) -> Value {
    notification_with_state(Some(id), meeting, tenant, subscription, CLIENT_STATE)
}

fn notification_without_id(meeting: &str, tenant: &str, subscription: &str, state: &str) -> Value {
    notification_with_state(None, meeting, tenant, subscription, state)
}

fn notification_with_state(
    id: Option<&str>,
    meeting: &str,
    tenant: &str,
    subscription: &str,
    state: &str,
) -> Value {
    let mut item = json!({
        "subscriptionId": subscription,
        "changeType": "updated",
        "resource": format!("communications/onlineMeetings/{meeting}"),
        "clientState": state,
        "tenantId": tenant,
        "resourceData": {"id": meeting}
    });
    if let Some(id) = id {
        item["id"] = json!(id);
    }
    json!({"value": [item]})
}

async fn post_notification(gateway: &RunningGateway, body: &Value) -> reqwest::StatusCode {
    reqwest::Client::new()
        .post(format!("http://{}/msgraph/webhook", gateway.address()))
        .json(body)
        .send()
        .await
        .unwrap()
        .status()
}

async fn jobs(gateway: &RunningGateway) -> Vec<Value> {
    dispatch(gateway, "meetings.jobs", &json!({}), true)
        .await
        .unwrap()["jobs"]
        .as_array()
        .unwrap()
        .clone()
}

async fn wait_job(
    gateway: &RunningGateway,
    notification_id: &str,
    predicate: impl Fn(&Value) -> bool,
) -> Value {
    wait_job_where(
        gateway,
        |job| job["notification_id"] == notification_id && predicate(job),
        "meeting job condition",
    )
    .await
}

async fn wait_any_job(gateway: &RunningGateway, predicate: impl Fn(&Value) -> bool) -> Value {
    wait_job_where(gateway, predicate, "meeting job condition").await
}

async fn wait_job_where(
    gateway: &RunningGateway,
    predicate: impl Fn(&Value) -> bool,
    label: &str,
) -> Value {
    let result = tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            let list = jobs(gateway).await;
            if let Some(job) = list.iter().find(|job| predicate(job)) {
                return job.clone();
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await;
    match result {
        Ok(job) => job,
        Err(_) => panic!("{label}: {:?}", jobs(gateway).await),
    }
}

struct TranscriberGuard;

impl Drop for TranscriberGuard {
    fn drop(&mut self) {
        crate::pipeline::set_test_transcriber(None);
    }
}

fn recording_transcriber(samples: &[i16]) -> Result<String, String> {
    if samples.is_empty() {
        return Err("empty audio".into());
    }
    Ok("Recording transcript: We decided to ship the release. Action: Bob writes the release notes. Risk: staging may slip.".into())
}

fn install_recording_transcriber() -> TranscriberGuard {
    crate::pipeline::set_test_transcriber(Some(recording_transcriber));
    TranscriberGuard
}

#[tokio::test]
async fn graph_notifications_are_admitted_deduped_and_revoked() {
    let _serial = TEST_LOCK.lock().await;
    let root = tempfile::tempdir().unwrap();
    install_package(root.path(), true, "0.2.2");
    let fixture = Fixture::start().await;
    let gateway = start_gateway(root.path()).await;

    let status = dispatch(&gateway, "meetings.status", &json!({}), true)
        .await
        .unwrap();
    assert_eq!(status["package"]["active"], true);
    assert_eq!(status["package"]["version"], "0.2.2");
    assert_eq!(status["package"]["tested_version"], "0.2.2");
    assert_eq!(status["configured"], false);

    configure(&gateway, &fixture).await;
    let status = dispatch(&gateway, "meetings.status", &json!({}), true)
        .await
        .unwrap();
    assert_eq!(status["configured"], true);
    assert_eq!(status["tenant_id"], TENANT);
    assert_eq!(status["subscriptions"][0]["status"], "active");

    let client = reqwest::Client::new();
    let base = format!("http://{}/msgraph/webhook", gateway.address());
    let validation = client
        .get(&base)
        .query(&[("validationToken", "handshake-token")])
        .send()
        .await
        .unwrap();
    assert_eq!(validation.status(), StatusCode::OK);
    assert_eq!(validation.text().await.unwrap(), "handshake-token");
    assert_eq!(
        client.get(&base).send().await.unwrap().status(),
        StatusCode::BAD_REQUEST
    );
    let post_validation = client
        .post(&base)
        .query(&[("validationToken", "post-handshake-token")])
        .send()
        .await
        .unwrap();
    assert_eq!(post_validation.status(), StatusCode::OK);
    assert_eq!(
        post_validation.text().await.unwrap(),
        "post-handshake-token"
    );
    let invalid = client
        .post(&base)
        .header("content-type", "application/json")
        .body("{")
        .send()
        .await
        .unwrap();
    assert_eq!(invalid.status(), StatusCode::BAD_REQUEST);

    assert_eq!(
        post_notification(
            &gateway,
            &notification("notif-1", MEETING_TRANSCRIPT, TENANT, "sub-1")
        )
        .await,
        StatusCode::ACCEPTED
    );
    let first = wait_job(&gateway, "notif-1", |job| job["status"] == "delivered").await;
    let job_id = first["job_id"].as_str().unwrap().to_owned();
    assert_eq!(first["artifact_strategy"], "transcript");
    assert_eq!(fixture.sends().len(), 1);

    assert_eq!(
        post_notification(
            &gateway,
            &notification(
                "notif-wrong-tenant",
                MEETING_TRANSCRIPT,
                "tenant-2",
                "sub-1"
            )
        )
        .await,
        StatusCode::FORBIDDEN
    );
    let mut wrong_state = notification("notif-wrong-state", MEETING_TRANSCRIPT, TENANT, "sub-1");
    wrong_state["value"][0]["clientState"] = json!("wrong-client-state");
    assert_eq!(
        post_notification(&gateway, &wrong_state).await,
        StatusCode::FORBIDDEN
    );
    assert_eq!(jobs(&gateway).await.len(), 1);

    gateway.shutdown().await.unwrap();
    let gateway = start_gateway(root.path()).await;
    assert_eq!(
        post_notification(
            &gateway,
            &notification("notif-1", MEETING_TRANSCRIPT, TENANT, "sub-1")
        )
        .await,
        StatusCode::ACCEPTED
    );
    tokio::time::sleep(Duration::from_millis(300)).await;
    let list = jobs(&gateway).await;
    assert_eq!(list.len(), 1);
    assert_eq!(list[0]["job_id"], job_id);
    assert_eq!(fixture.sends().len(), 1);

    dispatch(
        &gateway,
        "meetings.revoke_subscription",
        &json!({"subscription_id": "sub-1"}),
        true,
    )
    .await
    .unwrap();
    assert_eq!(
        post_notification(
            &gateway,
            &notification("notif-revoked", MEETING_TRANSCRIPT, TENANT, "sub-1")
        )
        .await,
        StatusCode::FORBIDDEN
    );
    assert_eq!(jobs(&gateway).await.len(), 1);
    gateway.shutdown().await.unwrap();
}

#[tokio::test]
async fn missing_or_disabled_catalog_package_keeps_meetings_inactive() {
    let _serial = TEST_LOCK.lock().await;
    let root = tempfile::tempdir().unwrap();
    let fixture = Fixture::start().await;
    let gateway = start_gateway(root.path()).await;

    let status = dispatch(&gateway, "meetings.status", &json!({}), true)
        .await
        .unwrap();
    assert_eq!(status["package"]["active"], false);
    assert!(
        status["package"]["reason"]
            .as_str()
            .unwrap()
            .contains("not installed")
    );
    let base = format!("http://{}/msgraph/webhook", gateway.address());
    let response = reqwest::Client::new()
        .get(&base)
        .query(&[("validationToken", "token")])
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    assert_eq!(
        post_notification(
            &gateway,
            &notification("notif-inactive", MEETING_TRANSCRIPT, TENANT, "sub-1")
        )
        .await,
        StatusCode::NOT_FOUND
    );
    assert!(
        dispatch(
            &gateway,
            "meetings.configure",
            &json!({"settings": settings(&fixture, CHAT_ID)}),
            true
        )
        .await
        .is_err()
    );
    gateway.shutdown().await.unwrap();

    install_package(root.path(), false, "0.2.2");
    let gateway = start_gateway(root.path()).await;
    let status = dispatch(&gateway, "meetings.status", &json!({}), true)
        .await
        .unwrap();
    assert_eq!(status["package"]["active"], false);
    assert_eq!(status["package"]["enabled"], false);
    assert_eq!(status["package"]["version"], "0.2.2");
    assert!(
        status["package"]["reason"]
            .as_str()
            .unwrap()
            .contains("disabled")
    );
    let base = format!("http://{}/msgraph/webhook", gateway.address());
    let response = reqwest::Client::new()
        .get(&base)
        .query(&[("validationToken", "token")])
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    assert!(
        dispatch(
            &gateway,
            "meetings.configure",
            &json!({"settings": settings(&fixture, CHAT_ID)}),
            true
        )
        .await
        .is_err()
    );
    gateway.shutdown().await.unwrap();

    set_package_enabled(root.path(), true);
    let gateway = start_gateway(root.path()).await;
    let status = dispatch(&gateway, "meetings.status", &json!({}), true)
        .await
        .unwrap();
    assert_eq!(status["package"]["active"], true);
    configure(&gateway, &fixture).await;
    let base = format!("http://{}/msgraph/webhook", gateway.address());
    let response = reqwest::Client::new()
        .get(&base)
        .query(&[("validationToken", "token")])
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    gateway.shutdown().await.unwrap();
}

#[tokio::test]
async fn transcript_recording_and_missing_artifacts_use_loopback_graph_fixtures() {
    let _serial = TEST_LOCK.lock().await;
    let _transcriber = install_recording_transcriber();
    let root = tempfile::tempdir().unwrap();
    install_package(root.path(), true, "0.2.2");
    let fixture = Fixture::start().await;
    let gateway = start_gateway(root.path()).await;
    configure(&gateway, &fixture).await;

    for (id, meeting) in [
        ("notif-transcript", MEETING_TRANSCRIPT),
        ("notif-recording", MEETING_RECORDING),
        ("notif-empty", MEETING_EMPTY),
    ] {
        assert_eq!(
            post_notification(&gateway, &notification(id, meeting, TENANT, "sub-1")).await,
            StatusCode::ACCEPTED
        );
    }

    let transcript = wait_job(&gateway, "notif-transcript", |job| {
        job["status"] == "delivered"
    })
    .await;
    assert_eq!(transcript["artifact_strategy"], "transcript");
    assert_eq!(transcript["artifact_id"], "transcript-1");
    assert_eq!(transcript["meeting_id"], MEETING_TRANSCRIPT);
    let transcript_summary = transcript["summary"].as_str().unwrap();
    assert!(transcript_summary.contains("Meeting summary: Launch Review"));
    assert!(transcript_summary.contains("Source: transcript transcript-1"));
    assert!(transcript_summary.contains("We decided to launch the beta next week."));
    assert!(transcript_summary.contains("Action: Bob will prepare the release notes."));
    assert_eq!(transcript["delivery"]["state"], "confirmed");
    assert_eq!(transcript["delivery"]["tenant_id"], TENANT);
    assert_eq!(transcript["delivery"]["conversation"], CHAT_ID);
    assert!(
        transcript["delivery"]["provider_message_id"]
            .as_str()
            .is_some()
    );

    let recording = wait_job(&gateway, "notif-recording", |job| {
        job["status"] == "delivered"
    })
    .await;
    assert_eq!(recording["artifact_strategy"], "recording");
    assert_eq!(recording["artifact_id"], "recording-1");
    assert_eq!(recording["meeting_id"], MEETING_RECORDING);
    let recording_summary = recording["summary"].as_str().unwrap();
    assert!(recording_summary.contains("Meeting summary: Recording Review"));
    assert!(recording_summary.contains("Source: recording recording-1 (speech to text)"));
    assert!(recording_summary.contains("Recording transcript: We decided to ship the release."));
    assert!(recording_summary.contains("Action: Bob writes the release notes."));
    assert_eq!(recording["delivery"]["state"], "confirmed");

    let empty = wait_job(&gateway, "notif-empty", |job| job["status"] == "failed").await;
    assert_eq!(empty["error"]["kind"], "artifacts_unavailable");
    assert!(
        empty["error"]["message"]
            .as_str()
            .unwrap()
            .contains(&format!(
                "No usable transcript or recording is available for meeting {MEETING_EMPTY}"
            ))
    );
    assert!(empty["delivery"].is_null());

    let sends = fixture.sends();
    assert_eq!(sends.len(), 2);
    for send in &sends {
        assert_eq!(send.path, format!("/v1.0/chats/{CHAT_ID}/messages"));
        assert_eq!(send.authorization, format!("Bearer token-{TENANT}"));
        assert!(
            send.body["body"]["content"]
                .as_str()
                .unwrap()
                .contains("Meeting summary:")
        );
    }
    let requests = fixture.requests();
    assert!(requests.iter().any(|request| {
        request.method == "GET"
            && request.path
                == format!("/v1.0/communications/onlineMeetings/{MEETING_TRANSCRIPT}/transcripts/transcript-1/content")
    }));
    assert!(!requests.iter().any(|request| {
        request
            .path
            .contains(&format!("{MEETING_TRANSCRIPT}/recordings"))
    }));
    assert!(requests.iter().any(|request| {
        request.path == format!("/v1.0/communications/onlineMeetings/{MEETING_RECORDING}/recordings/recording-1/content")
    }));
    assert!(!requests.iter().any(|request| {
        request
            .path
            .contains(&format!("{MEETING_RECORDING}/transcripts/"))
    }));
    gateway.shutdown().await.unwrap();
}

#[tokio::test]
async fn interrupted_summary_delivery_confirms_once_or_reconciles_unknown() {
    let _serial = TEST_LOCK.lock().await;
    let _transcriber = install_recording_transcriber();
    let root = tempfile::tempdir().unwrap();
    install_package(root.path(), true, "0.2.2");
    let fixture = Fixture::start().await;
    let gateway = start_gateway(root.path()).await;
    configure(&gateway, &fixture).await;

    gateway.hold_meeting_delivery(true);
    assert_eq!(
        post_notification(
            &gateway,
            &notification("notif-held", MEETING_TRANSCRIPT, TENANT, "sub-1")
        )
        .await,
        StatusCode::ACCEPTED
    );
    let held = wait_job(&gateway, "notif-held", |job| {
        job["status"] == "summary_committed" && job["delivery"]["state"] == "pending"
    })
    .await;
    assert_eq!(held["delivery"]["state"], "pending");
    assert_eq!(fixture.sends().len(), 0);
    gateway.shutdown().await.unwrap();

    let gateway = start_gateway(root.path()).await;
    let confirmed = wait_job(&gateway, "notif-held", |job| job["status"] == "delivered").await;
    assert_eq!(confirmed["delivery"]["state"], "confirmed");
    assert_eq!(confirmed["delivery"]["attempt"], 1);
    assert!(
        confirmed["delivery"]["provider_message_id"]
            .as_str()
            .is_some()
    );
    assert_eq!(fixture.sends().len(), 1);
    assert_eq!(
        fixture.sends()[0].path,
        format!("/v1.0/chats/{CHAT_ID}/messages")
    );

    fixture.set_block_send(true);
    assert_eq!(
        post_notification(
            &gateway,
            &notification("notif-unknown", MEETING_RECORDING, TENANT, "sub-1")
        )
        .await,
        StatusCode::ACCEPTED
    );
    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            let list = jobs(&gateway).await;
            if let Some(job) = list
                .iter()
                .find(|job| job["notification_id"] == "notif-unknown")
                && job["delivery"]["state"] == "sending"
                && fixture.sends().len() == 2
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("delivery attempt should reach the fixture");
    gateway.shutdown().await.unwrap();
    fixture.set_block_send(false);
    fixture.release_send();

    let gateway = start_gateway(root.path()).await;
    let unknown = wait_job(&gateway, "notif-unknown", |job| {
        job["status"] == "delivery_unknown"
    })
    .await;
    assert_eq!(unknown["delivery"]["state"], "unknown");
    assert_eq!(unknown["delivery"]["attempt"], 1);
    assert!(unknown["delivery"]["provider_message_id"].is_null());
    assert!(
        unknown["delivery"]["error"]
            .as_str()
            .unwrap()
            .contains("interrupted")
    );
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(fixture.sends().len(), 2);

    gateway.hold_meeting_delivery(true);
    assert_eq!(
        post_notification(
            &gateway,
            &notification(
                "notif-revoked-delivery",
                MEETING_TRANSCRIPT,
                TENANT,
                "sub-1"
            )
        )
        .await,
        StatusCode::ACCEPTED
    );
    wait_job(&gateway, "notif-revoked-delivery", |job| {
        job["status"] == "summary_committed" && job["delivery"]["state"] == "pending"
    })
    .await;
    dispatch(
        &gateway,
        "meetings.revoke_subscription",
        &json!({"subscription_id": "sub-1"}),
        true,
    )
    .await
    .unwrap();
    gateway.shutdown().await.unwrap();

    let gateway = start_gateway(root.path()).await;
    let blocked = wait_job(&gateway, "notif-revoked-delivery", |job| {
        job["status"] == "delivery_blocked"
    })
    .await;
    assert_eq!(blocked["delivery"]["state"], "blocked");
    assert_eq!(blocked["error"]["kind"], "subscription_revoked");
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(fixture.sends().len(), 2);
    gateway.shutdown().await.unwrap();
}

#[tokio::test]
async fn ambiguous_graph_send_outcomes_are_not_retried() {
    let _serial = TEST_LOCK.lock().await;
    let _transcriber = install_recording_transcriber();
    let root = tempfile::tempdir().unwrap();
    install_package(root.path(), true, "0.2.2");
    let fixture = Fixture::start().await;
    let gateway = start_gateway(root.path()).await;
    configure(&gateway, &fixture).await;

    fixture.set_drop_send(true);
    assert_eq!(
        post_notification(
            &gateway,
            &notification("notif-dropped", MEETING_TRANSCRIPT, TENANT, "sub-1")
        )
        .await,
        StatusCode::ACCEPTED
    );
    let dropped = wait_job(&gateway, "notif-dropped", |job| {
        job["status"] == "delivery_unknown"
    })
    .await;
    assert_eq!(dropped["delivery"]["state"], "unknown");
    assert_eq!(dropped["delivery"]["attempt"], 1);
    assert_eq!(fixture.sends().len(), 1);

    fixture.set_drop_send(false);
    fixture.set_missing_receipt(true);
    assert_eq!(
        post_notification(
            &gateway,
            &notification("notif-no-receipt", MEETING_RECORDING, TENANT, "sub-1")
        )
        .await,
        StatusCode::ACCEPTED
    );
    let no_receipt = wait_job(&gateway, "notif-no-receipt", |job| {
        job["status"] == "delivery_unknown"
    })
    .await;
    assert_eq!(no_receipt["delivery"]["state"], "unknown");
    assert_eq!(no_receipt["delivery"]["attempt"], 1);
    assert!(
        no_receipt["delivery"]["error"]
            .as_str()
            .unwrap()
            .contains("usable receipt")
    );
    assert_eq!(fixture.sends().len(), 2);

    fixture.set_missing_receipt(false);
    fixture.set_server_error(true);
    assert_eq!(
        post_notification(
            &gateway,
            &notification("notif-server-error", MEETING_TRANSCRIPT, TENANT, "sub-1")
        )
        .await,
        StatusCode::ACCEPTED
    );
    let server_error = wait_job(&gateway, "notif-server-error", |job| {
        job["status"] == "delivery_unknown"
    })
    .await;
    assert_eq!(server_error["delivery"]["state"], "unknown");
    assert_eq!(server_error["delivery"]["attempt"], 1);
    assert!(
        server_error["delivery"]["error"]
            .as_str()
            .unwrap()
            .contains("HTTP 500")
    );
    assert_eq!(fixture.sends().len(), 3);

    fixture.set_server_error(false);
    gateway.shutdown().await.unwrap();
    let gateway = start_gateway(root.path()).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(fixture.sends().len(), 3);
    let list = jobs(&gateway).await;
    assert_eq!(list.len(), 3);
    assert!(list.iter().all(|job| job["status"] == "delivery_unknown"));
    gateway.shutdown().await.unwrap();
}

#[tokio::test]
async fn incoming_webhook_destination_change_blocks_pending_delivery() {
    let _serial = TEST_LOCK.lock().await;
    let root = tempfile::tempdir().unwrap();
    install_package(root.path(), true, "0.2.2");
    let fixture = Fixture::start().await;
    let gateway = start_gateway(root.path()).await;
    let first_url = format!("{}hooks/channel-a", fixture.origin());
    let second_url = format!("{}hooks/channel-b", fixture.origin());
    configure_with(&gateway, &incoming_webhook_settings(&fixture, &first_url)).await;
    gateway.hold_meeting_delivery(true);
    assert_eq!(
        post_notification(
            &gateway,
            &notification("notif-webhook", MEETING_TRANSCRIPT, TENANT, "sub-1")
        )
        .await,
        StatusCode::ACCEPTED
    );
    wait_job(&gateway, "notif-webhook", |job| {
        job["status"] == "summary_committed" && job["delivery"]["state"] == "pending"
    })
    .await;
    let status = dispatch(&gateway, "meetings.status", &json!({}), true)
        .await
        .unwrap();
    let destination = status["target"]["conversation"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(destination.starts_with("incoming-webhook:"));
    assert!(!destination.contains("127.0.0.1"));
    assert_eq!(fixture.sends().len(), 0);

    configure_with(&gateway, &incoming_webhook_settings(&fixture, &second_url)).await;
    let changed = dispatch(&gateway, "meetings.status", &json!({}), true)
        .await
        .unwrap();
    assert_ne!(changed["target"]["conversation"], destination);
    gateway.shutdown().await.unwrap();

    let gateway = start_gateway(root.path()).await;
    let blocked = wait_job(&gateway, "notif-webhook", |job| {
        job["status"] == "delivery_blocked"
    })
    .await;
    assert_eq!(blocked["delivery"]["state"], "blocked");
    assert_eq!(blocked["error"]["kind"], "target_changed");
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(fixture.sends().len(), 0);
    gateway.shutdown().await.unwrap();
}

#[tokio::test]
async fn notification_credentials_are_stripped_and_client_state_rotation_dedupes() {
    let _serial = TEST_LOCK.lock().await;
    let root = tempfile::tempdir().unwrap();
    install_package(root.path(), true, "0.2.2");
    let fixture = Fixture::start().await;
    let gateway = start_gateway(root.path()).await;
    configure_with(
        &gateway,
        &settings_with_state(&fixture, CHAT_ID, "client-state-old"),
    )
    .await;
    assert_eq!(
        post_notification(
            &gateway,
            &notification_without_id(MEETING_TRANSCRIPT, TENANT, "sub-1", "client-state-old")
        )
        .await,
        StatusCode::ACCEPTED
    );
    let delivered = wait_any_job(&gateway, |job| job["status"] == "delivered").await;
    assert_eq!(delivered["delivery"]["state"], "confirmed");
    let db = mercury_engine::db::open(root.path()).unwrap();
    let stored: String = db
        .query_row("SELECT notification FROM meeting_jobs LIMIT 1", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert!(!stored.contains("clientState"));
    assert!(!stored.contains("client-state-old"));
    drop(db);

    configure_with(
        &gateway,
        &settings_with_state(&fixture, CHAT_ID, "client-state-new"),
    )
    .await;
    assert_eq!(
        post_notification(
            &gateway,
            &notification_without_id(MEETING_TRANSCRIPT, TENANT, "sub-1", "client-state-new")
        )
        .await,
        StatusCode::ACCEPTED
    );
    tokio::time::sleep(Duration::from_millis(300)).await;
    let list = jobs(&gateway).await;
    assert_eq!(list.len(), 1);
    assert_eq!(list[0]["job_id"], delivered["job_id"]);
    assert_eq!(fixture.sends().len(), 1);
    gateway.shutdown().await.unwrap();
}
