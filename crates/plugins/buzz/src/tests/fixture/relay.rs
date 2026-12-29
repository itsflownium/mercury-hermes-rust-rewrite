use crate::nostr::{AUTH_KIND, Event};
use axum::{
    Router,
    extract::{
        Path, State,
        ws::{Message as WsMessage, WebSocket, WebSocketUpgrade},
    },
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
    routing::get,
};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};
use tokio::{net::TcpListener, sync::mpsc, task::JoinHandle};

#[derive(Clone, Debug)]
struct Media {
    status: u16,
    body: Vec<u8>,
    content_type: String,
    location: Option<String>,
}

enum SocketCommand {
    Event(Value),
    Close,
}

#[derive(Default)]
struct Inner {
    challenge_serial: u64,
    connections: usize,
    auth_events: Vec<Value>,
    auth_failures: Vec<String>,
    requests: Vec<RelayRequest>,
    stored: Vec<Value>,
    media: HashMap<String, Media>,
    media_requests: Vec<String>,
    active: Option<mpsc::UnboundedSender<SocketCommand>>,
    eose: bool,
    require_auth: bool,
    reject_auth: bool,
    unavailable: bool,
}

#[derive(Clone, Debug)]
pub struct RelayRequest {
    pub sub_id: String,
    pub filter: Value,
}

pub struct RelayFixture {
    pub origin: String,
    pub ws_url: String,
    inner: Arc<Mutex<Inner>>,
    task: JoinHandle<()>,
}

impl Drop for RelayFixture {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl RelayFixture {
    pub async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let origin = format!("http://127.0.0.1:{port}");
        let ws_url = format!("ws://127.0.0.1:{port}");
        let inner = Arc::new(Mutex::new(Inner {
            eose: true,
            require_auth: true,
            ..Inner::default()
        }));
        let app = Router::new()
            .route("/", get(upgrade))
            .route("/media/{name}", get(media))
            .with_state((inner.clone(), ws_url.clone()))
            .layer(axum::extract::DefaultBodyLimit::max(2_000_000));
        let task = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        Self {
            origin,
            ws_url,
            inner,
            task,
        }
    }

    pub fn set_eose(&self, eose: bool) {
        self.inner.lock().unwrap().eose = eose;
    }

    pub fn set_reject_auth(&self, reject: bool) {
        self.inner.lock().unwrap().reject_auth = reject;
    }

    pub fn set_unavailable(&self, unavailable: bool) {
        self.inner.lock().unwrap().unavailable = unavailable;
    }

    pub fn connections(&self) -> usize {
        self.inner.lock().unwrap().connections
    }

    pub fn auth_events(&self) -> Vec<Value> {
        self.inner.lock().unwrap().auth_events.clone()
    }

    pub fn auth_failures(&self) -> Vec<String> {
        self.inner.lock().unwrap().auth_failures.clone()
    }

    pub fn requests(&self) -> Vec<RelayRequest> {
        self.inner.lock().unwrap().requests.clone()
    }

    pub fn media_requests(&self) -> Vec<String> {
        self.inner.lock().unwrap().media_requests.clone()
    }

    pub fn store_event(&self, event: Value) {
        self.inner.lock().unwrap().stored.push(event);
    }

    pub fn push_event(&self, event: Value) {
        let mut inner = self.inner.lock().unwrap();
        inner.stored.push(event.clone());
        if let Some(active) = &inner.active {
            let _ = active.send(SocketCommand::Event(event));
        }
    }

    pub fn disconnect(&self) {
        let mut inner = self.inner.lock().unwrap();
        if let Some(active) = inner.active.take() {
            let _ = active.send(SocketCommand::Close);
        }
    }

    pub fn add_media(&self, name: &str, bytes: &[u8]) {
        self.inner.lock().unwrap().media.insert(
            name.into(),
            Media {
                status: 200,
                body: bytes.to_vec(),
                content_type: "application/octet-stream".into(),
                location: None,
            },
        );
    }

    pub fn add_media_redirect(&self, name: &str, location: &str) {
        self.inner.lock().unwrap().media.insert(
            name.into(),
            Media {
                status: 302,
                body: Vec::new(),
                content_type: "text/plain".into(),
                location: Some(location.into()),
            },
        );
    }

    pub fn media_url(&self, name: &str) -> String {
        format!("{}/media/{name}", self.origin)
    }
}

fn tag_matches(event: &Value, name: &str, allowed: &Value) -> bool {
    let Some(allowed) = allowed.as_array() else {
        return false;
    };
    event["tags"].as_array().into_iter().flatten().any(|tag| {
        let Some(fields) = tag.as_array() else {
            return false;
        };
        fields.first().and_then(Value::as_str) == Some(name)
            && fields.get(1).and_then(Value::as_str).is_some_and(|value| {
                allowed
                    .iter()
                    .any(|candidate| candidate.as_str() == Some(value))
            })
    })
}

fn matches_filter(event: &Value, filter: &Value) -> bool {
    if let Some(kinds) = filter.get("kinds").and_then(Value::as_array)
        && !kinds
            .iter()
            .any(|kind| kind.as_u64() == event["kind"].as_u64())
    {
        return false;
    }
    if let Some(channels) = filter.get("#h")
        && !tag_matches(event, "h", channels)
    {
        return false;
    }
    if let Some(pubkeys) = filter.get("#p")
        && !tag_matches(event, "p", pubkeys)
    {
        return false;
    }
    if let Some(since) = filter.get("since").and_then(Value::as_i64)
        && event["created_at"].as_i64().unwrap_or_default() < since
    {
        return false;
    }
    true
}

async fn upgrade(
    State((inner, ws_url)): State<(Arc<Mutex<Inner>>, String)>,
    websocket: WebSocketUpgrade,
) -> Response {
    if inner.lock().unwrap().unavailable {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    }
    websocket.on_upgrade(move |socket| run_socket(inner, ws_url, socket))
}

async fn run_socket(inner: Arc<Mutex<Inner>>, ws_url: String, mut socket: WebSocket) {
    let (outbound_tx, mut outbound_rx) = mpsc::unbounded_channel::<SocketCommand>();
    let challenge = {
        let mut state = inner.lock().unwrap();
        state.challenge_serial += 1;
        state.connections += 1;
        state.active = Some(outbound_tx);
        format!("challenge-{}", state.challenge_serial)
    };
    if socket
        .send(WsMessage::Text(
            json!(["AUTH", challenge]).to_string().into(),
        ))
        .await
        .is_err()
    {
        clear_active(&inner, &challenge);
        return;
    }
    let mut authenticated = false;
    let mut subscriptions: HashMap<String, Value> = HashMap::new();
    loop {
        tokio::select! {
            command = outbound_rx.recv() => match command {
                Some(SocketCommand::Event(event)) => {
                    for (sub_id, filter) in &subscriptions {
                        if matches_filter(&event, filter)
                            && socket
                                .send(WsMessage::Text(
                                    json!(["EVENT", sub_id, event]).to_string().into(),
                                ))
                                .await
                                .is_err()
                        {
                            return;
                        }
                    }
                }
                Some(SocketCommand::Close) | None => {
                    let _ = socket.send(WsMessage::Close(None)).await;
                    return;
                }
            },
            received = socket.recv() => {
                let Some(Ok(frame)) = received else {
                    return;
                };
                let WsMessage::Text(text) = frame else {
                    continue;
                };
                let Ok(value) = serde_json::from_str::<Value>(&text) else {
                    continue;
                };
                let Some(array) = value.as_array() else {
                    continue;
                };
                match array.first().and_then(Value::as_str) {
                    Some("AUTH") => {
                        let raw = array.get(1).cloned().unwrap_or(Value::Null);
                        let id = raw.get("id").and_then(Value::as_str).unwrap_or_default().to_owned();
                        let reject = inner.lock().unwrap().reject_auth;
                        let failure = if reject {
                            Some("auth rejected".to_owned())
                        } else if let Some(event) = Event::parse(&raw) {
                            if event.verify().is_err() {
                                Some("invalid signature".to_owned())
                            } else if event.kind != AUTH_KIND {
                                Some("wrong kind".to_owned())
                            } else if event.tag("relay") != Some(ws_url.as_str()) {
                                Some("wrong relay".to_owned())
                            } else if event.tag("challenge") != Some(challenge.as_str()) {
                                Some("wrong challenge".to_owned())
                            } else {
                                None
                            }
                        } else {
                            Some("malformed auth event".to_owned())
                        };
                        if let Some(failure) = failure {
                            inner.lock().unwrap().auth_failures.push(failure);
                            let _ = socket.send(WsMessage::Text(json!(["OK", id, false, "auth-required"]).to_string().into())).await;
                            return;
                        }
                        inner.lock().unwrap().auth_events.push(raw);
                        authenticated = true;
                        let _ = socket.send(WsMessage::Text(json!(["OK", id, true, ""]).to_string().into())).await;
                    }
                    Some("REQ") => {
                        let Some(sub_id) = array.get(1).and_then(Value::as_str).map(str::to_owned) else { continue; };
                        let filter = array.get(2).cloned().unwrap_or(Value::Null);
                        if !authenticated && inner.lock().unwrap().require_auth {
                            let _ = socket.send(WsMessage::Text(json!(["CLOSED", sub_id, "auth-required: authenticate first"]).to_string().into())).await;
                            continue;
                        }
                        {
                            let mut state = inner.lock().unwrap();
                            state.requests.push(RelayRequest { sub_id: sub_id.clone(), filter: filter.clone() });
                        }
                        let mut replay: Vec<Value> = inner.lock().unwrap().stored.iter().filter(|event| matches_filter(event, &filter)).cloned().collect();
                        replay.sort_by(|left, right| {
                            (left["created_at"].as_i64(), left["id"].as_str()).cmp(&(right["created_at"].as_i64(), right["id"].as_str()))
                        });
                        for event in replay {
                            if socket.send(WsMessage::Text(json!(["EVENT", sub_id, event]).to_string().into())).await.is_err() {
                                return;
                            }
                        }
                        let eose = inner.lock().unwrap().eose;
                        if eose {
                            let _ = socket.send(WsMessage::Text(json!(["EOSE", sub_id]).to_string().into())).await;
                        }
                        subscriptions.insert(sub_id, filter);
                    }
                    Some("CLOSE") => {
                        if let Some(sub_id) = array.get(1).and_then(Value::as_str) {
                            subscriptions.remove(sub_id);
                        }
                    }
                    _ => {}
                }
            }
        }
    }
}

fn clear_active(inner: &Arc<Mutex<Inner>>, _challenge: &str) {
    let mut state = inner.lock().unwrap();
    state.active = None;
}

async fn media(
    State((inner, _)): State<(Arc<Mutex<Inner>>, String)>,
    Path(name): Path<String>,
) -> Response {
    let media = {
        let mut state = inner.lock().unwrap();
        state.media_requests.push(name.clone());
        state.media.get(&name).cloned()
    };
    let Some(media) = media else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let status = StatusCode::from_u16(media.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    let mut headers = HeaderMap::new();
    headers.insert(header::CONTENT_TYPE, media.content_type.parse().unwrap());
    if let Some(location) = &media.location {
        headers.insert(header::LOCATION, location.parse().unwrap());
    }
    (status, headers, media.body).into_response()
}
