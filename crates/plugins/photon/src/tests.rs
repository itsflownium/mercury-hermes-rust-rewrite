use axum::{
    Json, Router,
    body::{Body, Bytes},
    extract::{Query, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use base64::Engine;
use futures_util::stream;
use mercury_gateway_core::{
    RunningGateway,
    messaging::{
        EnrollmentCredential,
        test_support::{Model, dispatch},
    },
};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, VecDeque},
    io::Write,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{net::TcpListener, sync::broadcast, task::JoinHandle};

const ALICE: &str = "+15550000100";
const BOB: &str = "+15550000200";
const PROJECT_A: &str = "project-a";
const SECRET_A: &str = "secret-a";
const LINE_A: &str = "+15550000001";
const PROJECT_B: &str = "project-b";
const SECRET_B: &str = "secret-b";
const LINE_B: &str = "+15550000002";
const PACKAGE_VERSION: &str = "0.4.0";

#[derive(Clone, Debug)]
enum Signal {
    Event(Value),
    Disconnect(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum InterruptMode {
    AfterAccept,
    BeforeAccept,
}

#[derive(Clone, Debug)]
struct Interrupt {
    mode: InterruptMode,
    path: Option<String>,
    space: Option<String>,
    text: Option<String>,
    remaining: usize,
}

impl Interrupt {
    fn matches(&self, path: &str, space: Option<&str>, text: &str) -> bool {
        self.remaining > 0
            && self.path.as_deref().is_none_or(|wanted| wanted == path)
            && self
                .space
                .as_deref()
                .is_none_or(|wanted| Some(wanted) == space)
            && self.text.as_deref().is_none_or(|wanted| wanted == text)
    }
}

#[derive(Clone, Debug)]
struct StreamConnection {
    project: String,
    after: Option<String>,
}

#[derive(Clone, Debug)]
struct SendRecord {
    path: String,
    project: String,
    line: String,
    body: Value,
}

#[derive(Clone, Debug)]
struct HistoryEntry {
    message_id: String,
    project_id: String,
    line: String,
    space_id: String,
    operation_key: String,
    kind: String,
    text: String,
}

#[derive(Clone, Debug)]
struct RejectedEntry {
    project_id: String,
    line: String,
    space_id: String,
    operation_key: String,
    reason: String,
}

#[derive(Clone, Debug)]
struct Project {
    id: String,
    secret: String,
    line: String,
    phone: Option<String>,
    revoked: bool,
    next_seq: u64,
    retention_start: u64,
    events: Vec<Value>,
    history: Vec<HistoryEntry>,
    rejected: Vec<RejectedEntry>,
    sends: Vec<SendRecord>,
    typing: Vec<Value>,
    reads: Vec<Value>,
    reactions: Vec<Value>,
    verifies: usize,
    interrupt: Option<Interrupt>,
}

impl Project {
    fn new(id: &str, secret: &str, line: &str, phone: Option<&str>) -> Self {
        Self {
            id: id.to_owned(),
            secret: secret.to_owned(),
            line: line.to_owned(),
            phone: phone.map(str::to_owned),
            revoked: false,
            next_seq: 0,
            retention_start: 0,
            events: Vec::new(),
            history: Vec::new(),
            rejected: Vec::new(),
            sends: Vec::new(),
            typing: Vec::new(),
            reads: Vec::new(),
            reactions: Vec::new(),
            verifies: 0,
            interrupt: None,
        }
    }
}

struct Service {
    projects: BTreeMap<String, Project>,
    streams: Vec<StreamConnection>,
    signals: broadcast::Sender<Signal>,
}

pub(super) struct Fixture {
    pub(super) origin: String,
    service: Arc<Mutex<Service>>,
    task: JoinHandle<()>,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Fixture {
    pub(super) async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let origin = format!("http://127.0.0.1:{port}");
        let (signals, _) = broadcast::channel(4096);
        let service = Arc::new(Mutex::new(Service {
            projects: BTreeMap::from([
                (
                    PROJECT_A.to_owned(),
                    Project::new(PROJECT_A, SECRET_A, LINE_A, Some(ALICE)),
                ),
                (
                    PROJECT_B.to_owned(),
                    Project::new(PROJECT_B, SECRET_B, LINE_B, Some(BOB)),
                ),
            ]),
            streams: Vec::new(),
            signals,
        }));
        let app = Router::new()
            .route("/verify", post(verify))
            .route("/inbound", get(inbound))
            .route("/send", post(send_text))
            .route("/send-attachment", post(send_attachment))
            .route("/send-poll", post(send_poll))
            .route("/react", post(react))
            .route("/typing", post(typing))
            .route("/read", post(read))
            .route("/history", post(history))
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

    fn push_raw(&self, project: &str, mut value: Value) -> Value {
        let (event, signals) = {
            let mut service = self.service.lock().unwrap();
            let signals = service.signals.clone();
            let entry = service.projects.get_mut(project).unwrap();
            entry.next_seq += 1;
            let seq = entry.next_seq;
            value["projectId"] = json!(project);
            value["sequence"] = json!(seq);
            value["cursor"] = json!(seq.to_string());
            entry.events.push(value.clone());
            (value, signals)
        };
        let _ = signals.send(Signal::Event(event.clone()));
        event
    }

    fn push_message(
        &self,
        project: &str,
        space_type: &str,
        space_id: &str,
        message: Value,
    ) -> String {
        let event = self.push_raw(
            project,
            json!({
                "type": "message",
                "space": {"type": space_type, "id": space_id},
                "message": message,
            }),
        );
        event["cursor"].as_str().unwrap().to_owned()
    }

    fn push_event(&self, project: &str, event: Value) {
        self.push_raw(project, event);
    }

    fn disconnect(&self, project: &str) {
        let signals = self.service.lock().unwrap().signals.clone();
        let _ = signals.send(Signal::Disconnect(project.to_owned()));
    }

    fn revoke(&self, project: &str) {
        self.service
            .lock()
            .unwrap()
            .projects
            .get_mut(project)
            .unwrap()
            .revoked = true;
        self.push_raw(project, json!({"type": "line_revoked"}));
    }

    fn mark_gap_before(&self, project: &str, sequence: u64) {
        self.service
            .lock()
            .unwrap()
            .projects
            .get_mut(project)
            .unwrap()
            .retention_start = sequence;
    }

    fn interrupt(
        &self,
        project: &str,
        mode: InterruptMode,
        path: Option<&str>,
        space: Option<&str>,
        text: Option<&str>,
        remaining: usize,
    ) {
        self.service
            .lock()
            .unwrap()
            .projects
            .get_mut(project)
            .unwrap()
            .interrupt = Some(Interrupt {
            mode,
            path: path.map(str::to_owned),
            space: space.map(str::to_owned),
            text: text.map(str::to_owned),
            remaining,
        });
    }

    fn sends(&self, project: &str) -> Vec<SendRecord> {
        self.service
            .lock()
            .unwrap()
            .projects
            .get(project)
            .unwrap()
            .sends
            .clone()
    }

    fn take_sends(&self, project: &str) -> Vec<SendRecord> {
        std::mem::take(
            &mut self
                .service
                .lock()
                .unwrap()
                .projects
                .get_mut(project)
                .unwrap()
                .sends,
        )
    }

    fn history(&self, project: &str) -> Vec<HistoryEntry> {
        self.service
            .lock()
            .unwrap()
            .projects
            .get(project)
            .unwrap()
            .history
            .clone()
    }

    fn typing(&self, project: &str) -> Vec<Value> {
        self.service
            .lock()
            .unwrap()
            .projects
            .get(project)
            .unwrap()
            .typing
            .clone()
    }

    fn reads(&self, project: &str) -> Vec<Value> {
        self.service
            .lock()
            .unwrap()
            .projects
            .get(project)
            .unwrap()
            .reads
            .clone()
    }

    fn verifies(&self, project: &str) -> usize {
        self.service
            .lock()
            .unwrap()
            .projects
            .get(project)
            .unwrap()
            .verifies
    }

    fn streams(&self, project: &str) -> Vec<StreamConnection> {
        self.service
            .lock()
            .unwrap()
            .streams
            .iter()
            .filter(|stream| stream.project == project)
            .cloned()
            .collect()
    }
}

fn authorize(service: &Arc<Mutex<Service>>, headers: &HeaderMap) -> Result<String, Box<Response>> {
    let project_id = headers
        .get("x-photon-project-id")
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_owned();
    let token = headers
        .get("x-photon-sidecar-token")
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default();
    let service = service.lock().unwrap();
    let Some(project) = service.projects.get(&project_id) else {
        return Err(Box::new(
            (
                StatusCode::UNAUTHORIZED,
                Json(json!({"ok":false,"error":"unknown_project"})),
            )
                .into_response(),
        ));
    };
    if project.revoked {
        return Err(Box::new(
            (
                StatusCode::FORBIDDEN,
                Json(json!({"ok":false,"error":"line_revoked"})),
            )
                .into_response(),
        ));
    }
    if token != crate::api::sidecar_token(&project_id, &project.secret) {
        return Err(Box::new(
            (
                StatusCode::UNAUTHORIZED,
                Json(json!({"ok":false,"error":"unauthorized"})),
            )
                .into_response(),
        ));
    }
    Ok(project_id)
}

async fn verify(
    State(service): State<Arc<Mutex<Service>>>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let project_id = match authorize(&service, &headers) {
        Ok(project_id) => project_id,
        Err(response) => return *response,
    };
    if body["projectId"].as_str() != Some(project_id.as_str()) {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"ok":false,"error":"project_mismatch"})),
        )
            .into_response();
    }
    let (line, phone) = {
        let mut service = service.lock().unwrap();
        let project = service.projects.get_mut(&project_id).unwrap();
        project.verifies += 1;
        (project.line.clone(), project.phone.clone())
    };
    Json(json!({
        "ok": true,
        "projectId": project_id,
        "line": line,
        "phone": phone,
        "capabilities": {"text": true, "polls": true, "tapbacks": true, "attachments": true, "effects": true},
    }))
    .into_response()
}

#[derive(serde::Deserialize)]
struct InboundQuery {
    after: Option<String>,
}

async fn inbound(
    State(service): State<Arc<Mutex<Service>>>,
    Query(query): Query<InboundQuery>,
    headers: HeaderMap,
) -> Response {
    let project_id = match authorize(&service, &headers) {
        Ok(project_id) => project_id,
        Err(response) => return *response,
    };
    let (receiver, pending) = {
        let mut service = service.lock().unwrap();
        let receiver = service.signals.subscribe();
        service.streams.push(StreamConnection {
            project: project_id.clone(),
            after: query.after.clone(),
        });
        let entry = service.projects.get(&project_id).unwrap();
        let head = entry.next_seq.to_string();
        let mut pending = VecDeque::new();
        let mut push = |value: Value| {
            let mut line = value.to_string().into_bytes();
            line.push(b'\n');
            pending.push_back(Bytes::from(line));
        };
        push(json!({
            "type": "ready",
            "projectId": project_id,
            "line": entry.line,
            "cursor": head,
        }));
        let mut replay = Vec::new();
        if let Some(after) = query.after.as_deref() {
            let after = after.parse::<u64>().unwrap_or(0);
            if after < entry.retention_start {
                push(json!({
                    "type": "gap",
                    "projectId": project_id,
                    "cursor": head,
                }));
            } else {
                replay = entry
                    .events
                    .iter()
                    .filter(|event| event["sequence"].as_u64().unwrap_or(0) > after)
                    .cloned()
                    .collect();
            }
        }
        for event in replay {
            push(event);
        }
        (receiver, pending)
    };
    let state = InboundStream {
        receiver,
        project: project_id,
        pending,
    };
    let body = stream::unfold(state, |mut state| async move {
        loop {
            if let Some(line) = state.pending.pop_front() {
                return Some((Ok::<_, std::io::Error>(line), state));
            }
            match state.receiver.recv().await {
                Ok(Signal::Event(value)) if value["projectId"] == state.project => {
                    let mut line = value.to_string().into_bytes();
                    line.push(b'\n');
                    return Some((Ok(Bytes::from(line)), state));
                }
                Ok(Signal::Disconnect(project)) if project == state.project => return None,
                Ok(_) => continue,
                Err(broadcast::error::RecvError::Lagged(_)) => continue,
                Err(_) => return None,
            }
        }
    });
    Response::builder()
        .header("content-type", "application/x-ndjson")
        .body(Body::from_stream(body))
        .unwrap()
}

struct InboundStream {
    receiver: broadcast::Receiver<Signal>,
    project: String,
    pending: VecDeque<Bytes>,
}

async fn send_text(
    State(service): State<Arc<Mutex<Service>>>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    handle_send(service, headers, body, "/send").await
}

async fn send_attachment(
    State(service): State<Arc<Mutex<Service>>>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    handle_send(service, headers, body, "/send-attachment").await
}

async fn send_poll(
    State(service): State<Arc<Mutex<Service>>>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    handle_send(service, headers, body, "/send-poll").await
}

async fn handle_send(
    service: Arc<Mutex<Service>>,
    headers: HeaderMap,
    body: Value,
    path: &str,
) -> Response {
    let project_id = match authorize(&service, &headers) {
        Ok(project_id) => project_id,
        Err(response) => return *response,
    };
    let mut service = service.lock().unwrap();
    let project = service.projects.get_mut(&project_id).unwrap();
    let line = project.line.clone();
    project.sends.push(SendRecord {
        path: path.to_owned(),
        project: project_id.clone(),
        line: line.clone(),
        body: body.clone(),
    });
    let space = body["spaceId"].as_str().unwrap_or_default();
    let kind = match path {
        "/send-attachment" => "attachment",
        "/send-poll" => "poll",
        _ => "text",
    };
    if let Some(plan) = project.interrupt.clone()
        && plan.matches(path, Some(space), body["text"].as_str().unwrap_or_default())
    {
        let plan = plan.clone();
        if let Some(interrupt) = project.interrupt.as_mut() {
            interrupt.remaining = interrupt.remaining.saturating_sub(1);
            if interrupt.remaining == 0 {
                project.interrupt = None;
            }
        }
        match plan.mode {
            InterruptMode::AfterAccept => {
                let message_id = format!("photon-msg-{}-{}", project.id, project.history.len() + 1);
                project.history.push(HistoryEntry {
                    message_id,
                    project_id: project.id.clone(),
                    line,
                    space_id: space.to_owned(),
                    operation_key: body["operationKey"].as_str().unwrap_or_default().to_owned(),
                    kind: kind.to_owned(),
                    text: body["text"].as_str().unwrap_or_default().to_owned(),
                });
            }
            InterruptMode::BeforeAccept => {
                project.rejected.push(RejectedEntry {
                    project_id: project.id.clone(),
                    line,
                    space_id: space.to_owned(),
                    operation_key: body["operationKey"].as_str().unwrap_or_default().to_owned(),
                    reason: "not_accepted".into(),
                });
            }
        }
        return (
            StatusCode::BAD_GATEWAY,
            Json(json!({"ok":false,"error":"upstream_lost_response","errorClass":"uncertain"})),
        )
            .into_response();
    }
    let message_id = format!("photon-msg-{}-{}", project.id, project.history.len() + 1);
    project.history.push(HistoryEntry {
        message_id: message_id.clone(),
        project_id: project.id.clone(),
        line,
        space_id: space.to_owned(),
        operation_key: body["operationKey"].as_str().unwrap_or_default().to_owned(),
        kind: kind.to_owned(),
        text: body["text"].as_str().unwrap_or_default().to_owned(),
    });
    Json(json!({"ok": true, "messageId": message_id})).into_response()
}

async fn react(
    State(service): State<Arc<Mutex<Service>>>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let project_id = match authorize(&service, &headers) {
        Ok(project_id) => project_id,
        Err(response) => return *response,
    };
    service
        .lock()
        .unwrap()
        .projects
        .get_mut(&project_id)
        .unwrap()
        .reactions
        .push(body);
    Json(json!({"ok": true})).into_response()
}

async fn typing(
    State(service): State<Arc<Mutex<Service>>>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let project_id = match authorize(&service, &headers) {
        Ok(project_id) => project_id,
        Err(response) => return *response,
    };
    service
        .lock()
        .unwrap()
        .projects
        .get_mut(&project_id)
        .unwrap()
        .typing
        .push(body);
    Json(json!({"ok": true})).into_response()
}

async fn read(
    State(service): State<Arc<Mutex<Service>>>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let project_id = match authorize(&service, &headers) {
        Ok(project_id) => project_id,
        Err(response) => return *response,
    };
    service
        .lock()
        .unwrap()
        .projects
        .get_mut(&project_id)
        .unwrap()
        .reads
        .push(body);
    Json(json!({"ok": true})).into_response()
}

async fn history(
    State(service): State<Arc<Mutex<Service>>>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let project_id = match authorize(&service, &headers) {
        Ok(project_id) => project_id,
        Err(response) => return *response,
    };
    let space = body["spaceId"].as_str().unwrap_or_default();
    let operation_key = body["operationKey"].as_str().unwrap_or_default();
    let service = service.lock().unwrap();
    let project = service.projects.get(&project_id).unwrap();
    let messages: Vec<Value> = project
        .history
        .iter()
        .filter(|entry| entry.space_id == space && entry.operation_key == operation_key)
        .map(|entry| {
            json!({
                "messageId": entry.message_id,
                "projectId": entry.project_id,
                "line": entry.line,
                "spaceId": entry.space_id,
                "operationKey": entry.operation_key,
                "kind": entry.kind,
            })
        })
        .collect();
    let rejected: Vec<Value> = project
        .rejected
        .iter()
        .filter(|entry| entry.space_id == space && entry.operation_key == operation_key)
        .map(|entry| {
            json!({
                "projectId": entry.project_id,
                "line": entry.line,
                "spaceId": entry.space_id,
                "operationKey": entry.operation_key,
                "reason": entry.reason,
            })
        })
        .collect();
    Json(json!({"ok": true, "messages": messages, "rejected": rejected})).into_response()
}

async fn model() -> Model {
    Model::new().await.with_stock_adapter(crate::STOCK_ADAPTER)
}

fn install_photon_package(root: &std::path::Path) {
    use mercury_engine::plugins::{Installed, PluginProvenance, PluginSource};
    let sha = "a".repeat(40);
    let repo = "https://github.com/example/photon";
    let table = json!([[
        "photon",
        "Photon iMessage",
        "platform",
        repo,
        "Photon",
        repo,
        sha,
        "",
        [],
        false
    ]]);
    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    encoder
        .write_all(&serde_json::to_vec(&table).unwrap())
        .unwrap();
    let gz = encoder.finish().unwrap();
    std::fs::create_dir_all(root.join("plugins")).unwrap();
    std::fs::write(root.join("plugins/catalog.json.gz"), gz).unwrap();
    let checkout = root.join("plugins/photon");
    std::fs::create_dir_all(&checkout).unwrap();
    std::fs::write(
        checkout.join("plugin.yaml"),
        format!("name: photon\nversion: {PACKAGE_VERSION}\ndescription: Fixture\n"),
    )
    .unwrap();
    std::fs::write(checkout.join("__init__.py"), "").unwrap();
    let source = PluginSource::from_catalog(&mercury_engine::plugins::CatalogEntry {
        name: "photon".into(),
        title: "Photon".into(),
        repo: repo.into(),
        sha: sha.clone(),
        subdir: String::new(),
    })
    .unwrap();
    let generation = "generation-0123456789abcdef";
    let packages = root
        .join("plugin-data/photon/python-package-generations")
        .join(generation);
    std::fs::create_dir_all(&packages).unwrap();
    let provenance = PluginProvenance::capture(source, &checkout, &[], Some(&packages)).unwrap();
    let installed = Installed {
        name: "photon".into(),
        title: "Photon".into(),
        version: PACKAGE_VERSION.into(),
        description: "Fixture".into(),
        sha,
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

fn set_package_enabled(root: &std::path::Path, enabled: bool) {
    let path = root.join("plugins/installed.json");
    let mut installed: Vec<mercury_engine::plugins::Installed> =
        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    installed[0].enabled = enabled;
    std::fs::write(&path, serde_json::to_vec(&installed).unwrap()).unwrap();
}

#[allow(clippy::too_many_arguments)]
async fn configure_and_enroll(
    gateway: &RunningGateway,
    fixture: &Fixture,
    name: &str,
    project_id: &str,
    secret: &str,
    line: &str,
    phone: &str,
    users: &[&str],
) -> Value {
    let settings = json!({
        "project_id": project_id,
        "line": line,
        "phone": phone,
        "sidecar_origin": fixture.origin,
        "read_receipts": true,
        "access": {
            "users": users,
            "operators": users,
            "direct_tools": true,
            "rooms": {"space-group-team": {"tools": true}}
        }
    });
    dispatch(
        gateway,
        "messaging.profile.photon.create",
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
            EnrollmentCredential::new(secret.into()).unwrap(),
        )
        .await
        .unwrap();
    wait_status(gateway, |status| {
        status["verification"][name]["ready"] == true
    })
    .await
}

async fn wait_status(gateway: &RunningGateway, predicate: impl Fn(&Value) -> bool) -> Value {
    let last = std::sync::Arc::new(Mutex::new(Value::Null));
    let result = tokio::time::timeout(Duration::from_secs(15), {
        let last = last.clone();
        async move {
            loop {
                let status = gateway.messaging_status().await.unwrap();
                if predicate(&status) {
                    return status;
                }
                *last.lock().unwrap() = status;
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }
    })
    .await;
    match result {
        Ok(status) => status,
        Err(_) => panic!("Photon gateway status condition: {}", last.lock().unwrap()),
    }
}

async fn wait_sends(fixture: &Fixture, project: &str, count: usize) -> Vec<SendRecord> {
    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            let sends = fixture.sends(project);
            if sends.len() >= count {
                return sends;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("Photon fixture sends")
}

async fn wait_sends_where(
    fixture: &Fixture,
    project: &str,
    predicate: impl Fn(&SendRecord) -> bool,
) -> SendRecord {
    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            if let Some(send) = fixture
                .sends(project)
                .into_iter()
                .find(|send| predicate(send))
            {
                return send;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap_or_else(|_| {
        panic!(
            "Photon fixture matching send for {project}: {:?}",
            fixture.sends(project)
        )
    })
}

async fn wait_streams(fixture: &Fixture, project: &str, count: usize) {
    tokio::time::timeout(Duration::from_secs(15), async {
        while fixture.streams(project).len() < count {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("Photon fixture stream reconnect")
}

fn input_row<'a>(status: &'a Value, id: &str) -> Option<&'a Value> {
    status["input"]
        .as_array()?
        .iter()
        .find(|row| row["id"] == id)
}

fn delivery_rows<'a>(status: &'a Value, id: &str) -> Vec<&'a Value> {
    status["deliveries"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|row| row["id"] == id)
        .collect()
}

fn message(id: &str, sender: &str, text: &str) -> Value {
    json!({"id": id, "sender": {"phone": sender}, "text": text})
}

#[test]
fn settings_require_an_enabled_photon_package() {
    let root = tempfile::tempdir().unwrap();
    let settings = json!({"project_id": PROJECT_A});
    assert!(crate::configure(root.path(), settings.clone()).is_err());
    install_photon_package(root.path());
    let configured = crate::configure(root.path(), settings.clone()).unwrap();
    assert_eq!(configured.policy.users.len(), 0);
    set_package_enabled(root.path(), false);
    assert!(crate::configure(root.path(), settings).is_err());
}

#[test]
fn settings_and_credentials_are_bound_to_the_enrollment() {
    use super::{Settings, replace_credential};
    let base = json!({"project_id": PROJECT_A, "line": LINE_A, "phone": ALICE});
    let mut settings: Settings = serde_json::from_value(base.clone()).unwrap();
    settings.validate().unwrap();
    assert!(!replace_credential(
        &base,
        &json!({"project_id": PROJECT_A, "line": LINE_A, "phone": ALICE, "read_receipts": true})
    ));
    assert!(!replace_credential(
        &base,
        &json!({
            "project_id": PROJECT_A, "line": LINE_A, "phone": ALICE,
            "access": {"users": [ALICE]}
        })
    ));
    for changed in [
        json!({"project_id": PROJECT_B, "line": LINE_A, "phone": ALICE}),
        json!({"project_id": PROJECT_A, "line": LINE_B, "phone": ALICE}),
        json!({"project_id": PROJECT_A, "line": LINE_A, "phone": BOB}),
        json!({"project_id": PROJECT_A, "line": LINE_A, "phone": ALICE, "sidecar_port": 8790}),
        json!({"project_id": PROJECT_A, "line": LINE_A, "phone": ALICE, "sidecar_origin": "http://localhost:9000"}),
    ] {
        assert!(replace_credential(&base, &changed), "{changed}");
    }
    for origin in ["http://localhost:8888", "http://127.0.0.1:1234"] {
        settings.sidecar_origin = Some(origin.into());
        settings.validate().unwrap();
    }
    for origin in [
        "http://example.com:8888",
        "http://localhost",
        "http://user@localhost:1234",
        "http://localhost:1234/path",
    ] {
        settings.sidecar_origin = Some(origin.into());
        assert!(settings.validate().is_err(), "{origin}");
    }
    settings.sidecar_origin = None;
    for project in [" ".to_string(), "x".repeat(129), "id\n".to_string()] {
        settings.project_id = project;
        assert!(settings.validate().is_err());
    }
}

#[tokio::test]
async fn photon_enrollment_routes_direct_and_group_with_native_poll_and_revocation() {
    let root = tempfile::tempdir().unwrap();
    install_photon_package(root.path());
    let fixture = Fixture::start().await;
    let model = model().await;
    let gateway = model.gateway(root.path(), vec![]).await;
    let status = configure_and_enroll(
        &gateway,
        &fixture,
        "photon-a",
        PROJECT_A,
        SECRET_A,
        LINE_A,
        ALICE,
        &[ALICE],
    )
    .await;
    assert_eq!(
        status["verification"]["photon-a"]["package_version"],
        PACKAGE_VERSION
    );
    assert_eq!(status["verification"]["photon-a"]["project_id"], PROJECT_A);
    assert_eq!(status["verification"]["photon-a"]["line"], LINE_A);
    assert_eq!(status["verification"]["photon-a"]["revoked"], false);
    configure_and_enroll(
        &gateway,
        &fixture,
        "photon-b",
        PROJECT_B,
        SECRET_B,
        LINE_B,
        BOB,
        &[BOB],
    )
    .await;
    assert!(fixture.verifies(PROJECT_A) >= 2);
    assert!(fixture.verifies(PROJECT_B) >= 2);

    let dm_space = "space-dm-alice";
    let group_space = "space-group-team";
    fixture.push_message(
        PROJECT_A,
        "dm",
        dm_space,
        message("photon-in-1", ALICE, "hello"),
    );
    let status = wait_status(&gateway, |status| {
        input_row(status, "photon-in-1").is_some_and(|row| row["state"] == "done")
    })
    .await;
    let hello = wait_sends_where(&fixture, PROJECT_A, |send| {
        send.path == "/send" && send.body["text"] == "answer hello"
    })
    .await;
    assert_eq!(hello.project, PROJECT_A);
    assert_eq!(hello.line, LINE_A);
    assert_eq!(hello.body["projectId"], PROJECT_A);
    assert_eq!(hello.body["spaceId"], dm_space);
    let dm_session = input_row(&status, "photon-in-1").unwrap()["session"]
        .as_str()
        .unwrap()
        .to_owned();
    let identity_a = status["connections"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["name"] == "photon-a")
        .unwrap()["identity"]
        .clone();
    assert_eq!(
        input_row(&status, "photon-in-1").unwrap()["connection"],
        identity_a
    );
    fixture.take_sends(PROJECT_A);

    fixture.push_message(
        PROJECT_A,
        "group",
        group_space,
        json!({"id":"photon-in-2","sender":{"phone":ALICE},"text":"group hello","mentioned":true}),
    );
    let group = wait_sends_where(&fixture, PROJECT_A, |send| {
        send.body["text"] == "answer group hello"
    })
    .await;
    assert_eq!(group.body["spaceId"], group_space);
    let status = wait_status(&gateway, |status| {
        input_row(status, "photon-in-2").is_some_and(|row| row["state"] == "done")
    })
    .await;
    let group_session = input_row(&status, "photon-in-2").unwrap()["session"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_ne!(dm_session, group_session);
    fixture.take_sends(PROJECT_A);

    let missing_type = fixture.push_raw(
        PROJECT_A,
        json!({
            "type": "message",
            "space": {"id": dm_space},
            "message": message("photon-in-no-type", ALICE, "must not be a direct message"),
        }),
    );
    assert!(missing_type["cursor"].is_string());
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(fixture.sends(PROJECT_A).is_empty());
    let status = gateway.messaging_status().await.unwrap();
    assert!(input_row(&status, "photon-in-no-type").is_none());

    fixture.interrupt(
        PROJECT_A,
        InterruptMode::AfterAccept,
        Some("/send-poll"),
        Some(dm_space),
        None,
        1,
    );
    fixture.push_message(
        PROJECT_A,
        "dm",
        dm_space,
        message("photon-in-3", ALICE, "clarify"),
    );
    let poll = wait_sends_where(&fixture, PROJECT_A, |send| send.path == "/send-poll").await;
    wait_status(&gateway, |status| {
        status["deliveries"]
            .as_array()
            .is_some_and(|rows| rows.iter().any(|row| row["part_state"] == "uncertain"))
    })
    .await;
    let streams = fixture.streams(PROJECT_A).len();
    fixture.disconnect(PROJECT_A);
    wait_streams(&fixture, PROJECT_A, streams + 1).await;
    assert_eq!(
        fixture
            .sends(PROJECT_A)
            .iter()
            .filter(|send| send.path == "/send-poll")
            .count(),
        1
    );
    assert_eq!(poll.body["projectId"], PROJECT_A);
    assert_eq!(poll.body["spaceId"], dm_space);
    assert_eq!(poll.body["title"], "Choose a release branch");
    assert_eq!(poll.body["options"], json!(["stable", "preview"]));
    let poll_message_id = fixture
        .history(PROJECT_A)
        .into_iter()
        .rev()
        .find(|entry| entry.kind == "poll")
        .unwrap()
        .message_id;
    fixture.take_sends(PROJECT_A);

    fixture.push_event(
        PROJECT_A,
        json!({
            "type": "poll_option",
            "id": "photon-vote-1",
            "space": {"type": "dm", "id": dm_space},
            "pollMessageId": poll_message_id,
            "option": "stable",
            "sender": {"phone": ALICE},
        }),
    );
    let vote = wait_sends_where(&fixture, PROJECT_A, |send| {
        send.path == "/send" && send.body["text"] == "answer {\"answer\":\"stable\"}"
    })
    .await;
    assert_eq!(vote.body["projectId"], PROJECT_A);
    let status = wait_status(&gateway, |status| {
        input_row(status, "photon-vote-1").is_some_and(|row| row["state"] == "done")
    })
    .await;
    let turns = model.requests().len();
    let deliveries = status["deliveries"].as_array().unwrap().len();
    fixture.take_sends(PROJECT_A);

    fixture.push_event(
        PROJECT_A,
        json!({
            "type": "poll_option",
            "id": "photon-vote-1",
            "space": {"type": "dm", "id": dm_space},
            "pollMessageId": poll_message_id,
            "option": "stable",
            "sender": {"phone": ALICE},
        }),
    );
    fixture.push_event(
        PROJECT_A,
        json!({
            "type": "poll_option",
            "id": "photon-vote-forged",
            "space": {"type": "dm", "id": dm_space},
            "pollMessageId": "unknown-poll",
            "option": "preview",
            "sender": {"phone": ALICE},
        }),
    );
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert!(fixture.sends(PROJECT_A).is_empty());
    assert_eq!(model.requests().len(), turns);
    let status = gateway.messaging_status().await.unwrap();
    assert_eq!(status["deliveries"].as_array().unwrap().len(), deliveries);
    assert_eq!(
        input_row(&status, "photon-vote-1").unwrap()["state"],
        "done"
    );

    assert!(
        fixture
            .typing(PROJECT_A)
            .iter()
            .any(|body| body["state"] == "start")
    );
    assert!(
        fixture
            .reads(PROJECT_A)
            .iter()
            .any(|body| body["messageId"] == "photon-in-1")
    );
    let history = fixture.history(PROJECT_A);
    let first_receipt = history[0].message_id.clone();
    fixture.push_event(
        PROJECT_A,
        json!({
            "type": "receipt",
            "id": "photon-receipt-1",
            "space": {"type": "dm", "id": dm_space},
            "messageId": first_receipt,
            "state": "delivered",
        }),
    );
    wait_status(&gateway, |status| {
        status["deliveries"].as_array().is_some_and(|rows| {
            rows.iter().any(|row| {
                row["provider_status"]
                    .as_array()
                    .is_some_and(|items| items.iter().any(|item| item["state"] == "delivered"))
            })
        })
    })
    .await;

    fixture.push_message(
        PROJECT_B,
        "dm",
        "space-dm-bob",
        message("photon-b-1", BOB, "hello b"),
    );
    let hello_b = wait_sends_where(&fixture, PROJECT_B, |send| {
        send.body["text"] == "answer hello b"
    })
    .await;
    assert_eq!(hello_b.body["projectId"], PROJECT_B);
    let status = wait_status(&gateway, |status| {
        input_row(status, "photon-b-1").is_some_and(|row| row["state"] == "done")
    })
    .await;
    assert!(input_row(&status, "photon-in-1").is_some());
    assert_ne!(
        input_row(&status, "photon-b-1").unwrap()["session"],
        input_row(&status, "photon-in-1").unwrap()["session"]
    );
    assert!(
        fixture
            .history(PROJECT_B)
            .iter()
            .all(|entry| entry.project_id == PROJECT_B && entry.line == LINE_B)
    );

    fixture.revoke(PROJECT_A);
    wait_status(&gateway, |status| {
        status["verification"]["photon-a"]["revoked"] == true
            && status["connections"].as_array().is_some_and(|rows| {
                rows.iter()
                    .any(|row| row["name"] == "photon-a" && row["health"] == "credentials")
            })
    })
    .await;
    fixture.take_sends(PROJECT_A);
    fixture.push_message(
        PROJECT_A,
        "dm",
        dm_space,
        message("photon-in-4", ALICE, "revoked"),
    );
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert!(fixture.sends(PROJECT_A).is_empty());
    let status = gateway.messaging_status().await.unwrap();
    assert!(input_row(&status, "photon-in-4").is_none());
    assert_eq!(
        status["connections"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["name"] == "photon-b")
            .unwrap()["health"],
        "ready"
    );
    gateway.shutdown().await.unwrap();
}

#[tokio::test]
async fn photon_stream_reconnect_redelivery_preserves_conversation_and_media_order() {
    let root = tempfile::tempdir().unwrap();
    install_photon_package(root.path());
    let fixture = Fixture::start().await;
    let model = model().await;
    let gateway = model.gateway(root.path(), vec![]).await;
    configure_and_enroll(
        &gateway,
        &fixture,
        "photon-a",
        PROJECT_A,
        SECRET_A,
        LINE_A,
        ALICE,
        &[ALICE],
    )
    .await;
    let space = "space-dm-alice";
    fixture.push_message(
        PROJECT_A,
        "dm",
        space,
        message("photon-in-1", ALICE, "first"),
    );
    wait_sends(&fixture, PROJECT_A, 1).await;
    let status = wait_status(&gateway, |status| {
        input_row(status, "photon-in-1").is_some_and(|row| row["state"] == "done")
    })
    .await;
    let session = input_row(&status, "photon-in-1").unwrap()["session"]
        .as_str()
        .unwrap()
        .to_owned();
    fixture.take_sends(PROJECT_A);

    let first = base64::engine::general_purpose::STANDARD.encode("first payload");
    let second = base64::engine::general_purpose::STANDARD.encode("second payload");
    fixture.push_message(
        PROJECT_A,
        "dm",
        space,
        json!({
            "id": "photon-in-2",
            "sender": {"phone": ALICE},
            "text": "keep this order",
            "attachments": [
                {"id": "att-1", "name": "one.txt", "mimeType": "text/plain", "kind": "attachment", "size": 13, "data": first},
                {"id": "att-2", "name": "two.txt", "mimeType": "text/plain", "kind": "attachment", "size": 14, "data": second},
            ]
        }),
    );
    wait_sends(&fixture, PROJECT_A, 1).await;
    let status = wait_status(&gateway, |status| {
        input_row(status, "photon-in-2").is_some_and(|row| row["state"] == "done")
    })
    .await;
    assert_eq!(
        input_row(&status, "photon-in-2").unwrap()["session"],
        session
    );
    let requests = model.requests();
    let turn = requests.last().unwrap()["messages"]
        .as_array()
        .unwrap()
        .last()
        .unwrap();
    let parts = turn["content"].as_array().unwrap();
    assert_eq!(parts.len(), 3);
    assert!(
        parts[0]["text"]
            .as_str()
            .unwrap()
            .contains("keep this order")
    );
    assert_eq!(parts[1]["text"], "Attached file \"one.txt\"\nfirst payload");
    assert_eq!(
        parts[2]["text"],
        "Attached file \"two.txt\"\nsecond payload"
    );
    let turns = requests.len();
    fixture.take_sends(PROJECT_A);

    let streams = fixture.streams(PROJECT_A).len();
    let committed = status["verification"]["photon-a"]["stream_offset"]
        .as_str()
        .unwrap()
        .to_owned();
    fixture.disconnect(PROJECT_A);
    wait_streams(&fixture, PROJECT_A, streams + 1).await;
    wait_status(&gateway, |status| {
        status["verification"]["photon-a"]["ready"] == true
    })
    .await;
    assert_eq!(
        fixture.streams(PROJECT_A).last().unwrap().after.as_deref(),
        Some(committed.as_str())
    );

    fixture.push_message(
        PROJECT_A,
        "dm",
        space,
        json!({
            "id": "photon-in-2",
            "sender": {"phone": ALICE},
            "text": "keep this order",
            "attachments": [
                {"id": "att-1", "name": "one.txt", "mimeType": "text/plain", "kind": "attachment", "size": 13, "data": first},
                {"id": "att-2", "name": "two.txt", "mimeType": "text/plain", "kind": "attachment", "size": 14, "data": second},
            ]
        }),
    );
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert!(fixture.sends(PROJECT_A).is_empty());
    assert_eq!(model.requests().len(), turns);
    let status = gateway.messaging_status().await.unwrap();
    assert_eq!(
        input_row(&status, "photon-in-2").unwrap()["session"],
        session
    );

    fixture.push_message(
        PROJECT_A,
        "dm",
        space,
        message("photon-in-3", ALICE, "after reconnect"),
    );
    wait_sends_where(&fixture, PROJECT_A, |send| {
        send.body["text"] == "answer after reconnect"
    })
    .await;
    let status = wait_status(&gateway, |status| {
        input_row(status, "photon-in-3").is_some_and(|row| row["state"] == "done")
    })
    .await;
    assert_eq!(
        input_row(&status, "photon-in-3").unwrap()["session"],
        session
    );
    assert_eq!(model.requests().len(), turns + 1);
    fixture.take_sends(PROJECT_A);

    let last_sequence = fixture
        .service
        .lock()
        .unwrap()
        .projects
        .get(PROJECT_A)
        .unwrap()
        .next_seq;
    fixture.mark_gap_before(PROJECT_A, last_sequence + 1);
    fixture.disconnect(PROJECT_A);
    wait_status(&gateway, |status| {
        status["connections"].as_array().is_some_and(|rows| {
            rows.iter()
                .any(|row| row["name"] == "photon-a" && row["gap"] == true)
        })
    })
    .await;
    wait_status(&gateway, |status| {
        status["verification"]["photon-a"]["ready"] == true
    })
    .await;
    fixture.push_message(
        PROJECT_A,
        "dm",
        space,
        message("photon-in-4", ALICE, "after gap"),
    );
    wait_sends_where(&fixture, PROJECT_A, |send| {
        send.body["text"] == "answer after gap"
    })
    .await;
    wait_status(&gateway, |status| {
        input_row(status, "photon-in-4").is_some_and(|row| row["state"] == "done")
    })
    .await;
    gateway.shutdown().await.unwrap();
}

#[tokio::test]
async fn photon_multipart_send_reconciles_receipts_and_isolates_enrollments() {
    let root = tempfile::tempdir().unwrap();
    install_photon_package(root.path());
    mercury_engine::settings::ProfileSettings::update(
        root.path(),
        json!({"approval_mode": "off"}).as_object().unwrap(),
    )
    .unwrap();
    let fixture = Fixture::start().await;
    let model = model().await;
    let gateway = model.gateway(root.path(), vec![]).await;
    configure_and_enroll(
        &gateway,
        &fixture,
        "photon-a",
        PROJECT_A,
        SECRET_A,
        LINE_A,
        ALICE,
        &[ALICE],
    )
    .await;
    configure_and_enroll(
        &gateway,
        &fixture,
        "photon-b",
        PROJECT_B,
        SECRET_B,
        LINE_B,
        BOB,
        &[BOB],
    )
    .await;
    let space_a = "space-dm-alice";
    let space_b = "space-dm-bob";
    fixture.push_message(
        PROJECT_A,
        "dm",
        space_a,
        message("photon-in-setup", ALICE, "hello"),
    );
    let status = wait_status(&gateway, |status| {
        input_row(status, "photon-in-setup").is_some_and(|row| row["state"] == "done")
    })
    .await;
    wait_sends_where(&fixture, PROJECT_A, |send| {
        send.path == "/send" && send.body["text"] == "answer hello"
    })
    .await;
    let setup_session = input_row(&status, "photon-in-setup").unwrap()["session"]
        .as_str()
        .unwrap();
    std::fs::create_dir_all(
        root.path()
            .join("sessions")
            .join(setup_session)
            .join("workspace"),
    )
    .unwrap();
    fixture.take_sends(PROJECT_A);
    let history_base = fixture.history(PROJECT_A).len();

    fixture.interrupt(
        PROJECT_A,
        InterruptMode::AfterAccept,
        Some("/send-attachment"),
        Some(space_a),
        None,
        1,
    );
    fixture.push_message(
        PROJECT_A,
        "dm",
        space_a,
        message("photon-in-artifact", ALICE, "write artifact"),
    );
    let status = wait_status(&gateway, |status| {
        input_row(status, "photon-in-artifact").is_some_and(|row| row["state"] == "done")
            && status["deliveries"].as_array().is_some_and(|rows| {
                rows.iter().any(|row| {
                    row["connection"]
                        .as_str()
                        .is_some_and(|connection| !connection.is_empty())
                        && row["part"] == 1
                        && row["part_state"] == "uncertain"
                })
            })
    })
    .await;
    let delivery_id = status["deliveries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["part"] == 1 && row["part_state"] == "uncertain")
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let history_a: Vec<_> = fixture
        .history(PROJECT_A)
        .into_iter()
        .skip(history_base)
        .filter(|entry| entry.text != "Working…")
        .collect();
    assert_eq!(history_a.len(), 2);
    assert_eq!(history_a[0].kind, "text");
    assert_eq!(history_a[0].text, "saved");
    assert_eq!(history_a[1].kind, "attachment");
    assert!(fixture.history(PROJECT_B).is_empty());
    let status = gateway.messaging_status().await.unwrap();
    assert!(input_row(&status, "photon-in-artifact").is_some());
    assert!(
        status["deliveries"]
            .as_array()
            .unwrap()
            .iter()
            .all(|row| row["connection"] != "photon-b")
    );
    assert!(fixture.sends(PROJECT_B).is_empty());

    let streams = fixture.streams(PROJECT_A).len();
    fixture.disconnect(PROJECT_A);
    wait_streams(&fixture, PROJECT_A, streams + 1).await;
    let status = wait_status(&gateway, |status| {
        delivery_rows(status, &delivery_id)
            .iter()
            .all(|row| row["part_state"] == "sent")
            && delivery_rows(status, &delivery_id).len() == 2
    })
    .await;
    assert_eq!(delivery_rows(&status, &delivery_id).len(), 2);
    assert_eq!(
        fixture
            .history(PROJECT_A)
            .into_iter()
            .skip(history_base)
            .filter(|entry| entry.text != "Working…")
            .count(),
        2
    );
    assert_eq!(
        fixture
            .sends(PROJECT_A)
            .iter()
            .filter(|send| send.path == "/send-attachment")
            .count(),
        1
    );
    fixture.take_sends(PROJECT_A);

    fixture.interrupt(
        PROJECT_A,
        InterruptMode::BeforeAccept,
        Some("/send"),
        Some(space_a),
        Some("answer retry me"),
        1,
    );
    fixture.push_message(
        PROJECT_A,
        "dm",
        space_a,
        message("photon-in-retry", ALICE, "retry me"),
    );
    let status = wait_status(&gateway, |status| {
        input_row(status, "photon-in-retry").is_some_and(|row| row["state"] == "done")
            && status["deliveries"].as_array().is_some_and(|rows| {
                rows.iter().any(|row| {
                    row["id"] != delivery_id.as_str()
                        && row["part"] == 0
                        && row["part_state"] == "uncertain"
                })
            })
    })
    .await;
    let retry_delivery = status["deliveries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| {
            row["id"] != delivery_id.as_str()
                && row["part"] == 0
                && row["part_state"] == "uncertain"
        })
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let streams = fixture.streams(PROJECT_A).len();
    fixture.disconnect(PROJECT_A);
    wait_streams(&fixture, PROJECT_A, streams + 1).await;
    // Slow runs also publish progress rows. Check the interrupted reply itself.
    wait_status(&gateway, |status| {
        delivery_rows(status, &retry_delivery)
            .iter()
            .any(|row| row["part_state"] == "sent" && row["attempt"] == 2)
    })
    .await;
    assert_eq!(
        fixture
            .sends(PROJECT_A)
            .iter()
            .filter(|send| send.path == "/send" && send.body["text"] == "answer retry me")
            .count(),
        2
    );
    assert_eq!(
        fixture
            .history(PROJECT_A)
            .iter()
            .filter(|entry| {
                entry.kind == "text"
                    && entry.space_id == space_a
                    && entry.text != "Working…"
                    && entry.text != "answer hello"
            })
            .count(),
        2
    );

    fixture.push_message(
        PROJECT_B,
        "dm",
        space_b,
        message("photon-b-in", BOB, "hello b"),
    );
    let hello_b = wait_sends_where(&fixture, PROJECT_B, |send| {
        send.body["text"] == "answer hello b"
    })
    .await;
    assert_eq!(hello_b.body["projectId"], PROJECT_B);
    let status = wait_status(&gateway, |status| {
        input_row(status, "photon-b-in").is_some_and(|row| row["state"] == "done")
    })
    .await;
    let session_a = input_row(&status, "photon-in-artifact").unwrap()["session"]
        .as_str()
        .unwrap();
    let session_b = input_row(&status, "photon-b-in").unwrap()["session"]
        .as_str()
        .unwrap();
    assert_ne!(session_a, session_b);
    assert!(
        fixture
            .history(PROJECT_B)
            .iter()
            .all(|entry| entry.project_id == PROJECT_B && entry.space_id == space_b)
    );
    gateway.shutdown().await.unwrap();
}
