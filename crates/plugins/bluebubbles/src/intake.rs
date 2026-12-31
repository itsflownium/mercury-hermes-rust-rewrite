use super::{Connection, Settings, lock};
use axum::{
    Json, Router,
    body::Bytes,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::post,
};
use mercury_gateway_core::messaging::{
    ConnectionFailure, GatewayError, InboundBody, InboundEvent, Ingress, Message, Room, RoomKind,
    Sender,
};
use serde_json::{Value, json};
use std::sync::Arc;
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;

const WEBHOOK_PREFIX: &str = "/bluebubbles/webhook";
const MAX_BODY: usize = 256 * 1024;

struct WebhookState {
    ingress: Ingress,
    connection: Arc<Connection>,
}

pub(super) async fn serve(
    connection: Arc<Connection>,
    ingress: Ingress,
    cancel: CancellationToken,
) -> ConnectionFailure {
    let listener = match TcpListener::bind(("127.0.0.1", connection.settings.webhook_port)).await {
        Ok(listener) => listener,
        Err(_) => return ConnectionFailure::Retryable,
    };
    let port = listener
        .local_addr()
        .map(|address| address.port())
        .unwrap_or(connection.settings.webhook_port);
    let webhook_url = connection.settings.webhook_url(port);
    let webhook_id = match connection.api.register_webhook(&webhook_url, &cancel).await {
        Ok(id) => id,
        Err(error) => return super::connection_failure(error),
    };
    if let Some(status) = lock(&connection.status).as_object_mut() {
        status.insert("webhook_port".into(), json!(port));
        status.insert("webhook_id".into(), json!(webhook_id));
        status.insert("ready".into(), json!(true));
    }
    if ingress.report_transport_ready(true).is_err() {
        return ConnectionFailure::Stopped;
    }
    let state = Arc::new(WebhookState {
        ingress: ingress.clone(),
        connection: connection.clone(),
    });
    let router = Router::new()
        .route(&format!("{WEBHOOK_PREFIX}/{{secret}}"), post(inbound))
        .with_state(state);
    let shutdown = async move {
        tokio::select! {
            _ = cancel.cancelled() => {}
            _ = ingress.intake_paused() => {}
        }
    };
    let result = axum::serve(listener, router)
        .with_graceful_shutdown(shutdown)
        .await;
    if let Some(status) = lock(&connection.status).as_object_mut() {
        status.insert("ready".into(), json!(false));
    }
    if result.is_err() {
        ConnectionFailure::Retryable
    } else {
        ConnectionFailure::Stopped
    }
}

async fn inbound(
    State(state): State<Arc<WebhookState>>,
    Path(secret): Path<String>,
    _headers: HeaderMap,
    body: Bytes,
) -> Response {
    if !constant_time_eq(
        secret.as_bytes(),
        state.connection.settings.webhook_secret.as_bytes(),
    ) {
        return (StatusCode::NOT_FOUND, "unknown webhook").into_response();
    }
    if body.len() > MAX_BODY {
        return (StatusCode::PAYLOAD_TOO_LARGE, "request body too large").into_response();
    }
    let Ok(Json(value)) = Json::<serde_json::Map<String, Value>>::from_bytes(&body) else {
        return (StatusCode::BAD_REQUEST, "invalid JSON").into_response();
    };
    let value = Value::Object(value);
    let Some(event) = parse_event(&value, &state.connection.settings) else {
        return (StatusCode::OK, Json(json!({}))).into_response();
    };
    match state.ingress.submit(vec![event], None).await {
        Ok(_) => {
            if let Some(status) = lock(&state.connection.status).as_object_mut() {
                let events = status["events"].as_u64().unwrap_or(0) + 1;
                status.insert("events".into(), json!(events));
            }
            (StatusCode::OK, Json(json!({}))).into_response()
        }
        Err(GatewayError::Invalid | GatewayError::Unsupported) => {
            (StatusCode::BAD_REQUEST, "invalid event").into_response()
        }
        Err(_) => (StatusCode::SERVICE_UNAVAILABLE, "gateway unavailable").into_response(),
    }
}

fn parse_event(value: &Value, settings: &Settings) -> Option<InboundEvent> {
    if value["type"].as_str() != Some("new-message") {
        return None;
    }
    let data = &value["data"];
    if data["isFromMe"].as_bool() == Some(true) {
        return None;
    }
    let guid = data["guid"].as_str().filter(|guid| !guid.is_empty())?;
    let text = data["text"].as_str().unwrap_or_default().trim();
    if text.is_empty() {
        return None;
    }
    let sender = data["handle"]["address"]
        .as_str()
        .or_else(|| data["sender"]["address"].as_str())
        .filter(|sender| !sender.is_empty())?;
    let chat = data["chats"]
        .as_array()
        .and_then(|chats| chats.first())
        .unwrap_or(&Value::Null);
    let chat_guid = chat["guid"]
        .as_str()
        .or_else(|| data["chatGuid"].as_str())
        .filter(|chat| !chat.is_empty())?;
    let participants = chat["participants"].as_array().map_or(0, Vec::len);
    let group = chat["style"].as_i64() == Some(45) || (chat["style"].is_null() && participants > 2);
    let kind = if group {
        RoomKind::Group
    } else {
        RoomKind::Direct
    };
    let mentioned = kind == RoomKind::Direct
        || settings
            .bot_handle
            .as_ref()
            .is_some_and(|handle| text.to_lowercase().contains(&handle.to_lowercase()));
    let event_id = format!("bb-{guid}");
    Some(InboundEvent {
        id: event_id.clone(),
        room: Room {
            kind,
            chat: chat_guid.to_owned(),
            thread: None,
        },
        sender: Sender {
            id: sender.to_owned(),
            roles: Default::default(),
        },
        reply_anchor: Some(event_id),
        mentioned,
        body: InboundBody::Message(Message::text(text)),
    })
}

fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    let mut diff = 0u8;
    for (left, right) in left.iter().zip(right) {
        diff |= left ^ right;
    }
    diff == 0
}
