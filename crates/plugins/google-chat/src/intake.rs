use super::{Connection, Settings, auth::VerifyError, lock};
use axum::{
    Json, Router,
    body::Bytes,
    extract::State,
    http::{HeaderMap, StatusCode, header},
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

pub(super) const WEBHOOK_PATH: &str = "/google-chat/events";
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
    if let Some(status) = lock(&connection.status).as_object_mut() {
        status.insert("webhook_port".into(), json!(port));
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
        .route(WEBHOOK_PATH, post(inbound))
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
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if body.len() > MAX_BODY {
        return (StatusCode::PAYLOAD_TOO_LARGE, "request body too large").into_response();
    }
    let Some(token) = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
        .filter(|token| !token.is_empty())
    else {
        return unauthorized("missing bearer token");
    };
    match state.connection.verifier.verify(token).await {
        Ok(()) => {}
        Err(VerifyError::Invalid) => {
            if let Some(status) = lock(&state.connection.status).as_object_mut() {
                let failures = status["auth_failures"].as_u64().unwrap_or(0) + 1;
                status.insert("auth_failures".into(), json!(failures));
            }
            return unauthorized("invalid bearer token");
        }
        Err(VerifyError::Unavailable) => return unavailable(),
    }
    let Ok(Json(value)) = Json::<serde_json::Map<String, Value>>::from_bytes(&body) else {
        return bad_request("invalid JSON");
    };
    let value = Value::Object(value);
    let Some(event) = parse_event(&value, &state.connection.settings) else {
        return ok_json();
    };
    match state.ingress.submit(vec![event], None).await {
        Ok(_) => {
            if let Some(status) = lock(&state.connection.status).as_object_mut() {
                let events = status["events"].as_u64().unwrap_or(0) + 1;
                status.insert("events".into(), json!(events));
            }
            ok_json()
        }
        Err(GatewayError::Invalid | GatewayError::Unsupported) => bad_request("invalid event"),
        Err(_) => unavailable(),
    }
}

fn parse_event(value: &Value, settings: &Settings) -> Option<InboundEvent> {
    match value["type"].as_str()? {
        "MESSAGE" => parse_message(value, settings),
        "CARD_CLICKED" => parse_card(value),
        _ => None,
    }
}

fn parse_message(value: &Value, settings: &Settings) -> Option<InboundEvent> {
    let message = &value["message"];
    let space = object_or(&message["space"], &value["space"]);
    let space_name = space["name"].as_str().filter(|name| !name.is_empty())?;
    let room_kind = room_kind(space);
    let sender = object_or(&message["sender"], &value["user"]);
    let sender_name = sender["name"].as_str().filter(|name| !name.is_empty())?;
    if sender["type"].as_str() == Some("BOT") {
        return None;
    }
    let message_name = message["name"].as_str().filter(|name| !name.is_empty())?;
    let text = message["argumentText"]
        .as_str()
        .filter(|text| !text.trim().is_empty())
        .or_else(|| message["text"].as_str())
        .unwrap_or_default()
        .trim();
    if text.is_empty() {
        return None;
    }
    let thread = message["thread"]["name"]
        .as_str()
        .filter(|thread| !thread.is_empty())
        .map(str::to_owned);
    let mentioned = room_kind == RoomKind::Direct || mentioned_in(message, settings);
    Some(InboundEvent {
        id: message_name.to_owned(),
        room: Room {
            kind: room_kind,
            chat: space_name.to_owned(),
            thread,
        },
        sender: Sender {
            id: sender_name.to_owned(),
            roles: Default::default(),
        },
        reply_anchor: Some(message_name.to_owned()),
        mentioned,
        body: InboundBody::Message(Message::text(text)),
    })
}

fn parse_card(value: &Value) -> Option<InboundEvent> {
    let message = &value["message"];
    let space = object_or(&message["space"], &value["space"]);
    let space_name = space["name"].as_str().filter(|name| !name.is_empty())?;
    let room_kind = room_kind(space);
    let user = object_or(&message["sender"], &value["user"]);
    let sender_name = user["name"].as_str().filter(|name| !name.is_empty())?;
    if user["type"].as_str() == Some("BOT") {
        return None;
    }
    let action = &value["action"];
    let method = action["actionMethodName"]
        .as_str()
        .filter(|method| !method.is_empty())
        .unwrap_or("card");
    let text = action["parameters"]
        .as_array()
        .and_then(|parameters| {
            parameters
                .iter()
                .find(|parameter| {
                    matches!(parameter["key"].as_str(), Some("choice" | "value" | "text"))
                })
                .or_else(|| parameters.first())
                .and_then(|parameter| parameter["value"].as_str())
        })
        .map(str::trim)
        .filter(|text| !text.is_empty())?;
    let message_name = message["name"]
        .as_str()
        .filter(|name| !name.is_empty())
        .unwrap_or(space_name);
    let event_id = format!("{message_name}:card:{method}:{text}");
    let thread = message["thread"]["name"]
        .as_str()
        .filter(|thread| !thread.is_empty())
        .map(str::to_owned);
    Some(InboundEvent {
        id: event_id.clone(),
        room: Room {
            kind: room_kind,
            chat: space_name.to_owned(),
            thread,
        },
        sender: Sender {
            id: sender_name.to_owned(),
            roles: Default::default(),
        },
        reply_anchor: Some(event_id),
        mentioned: true,
        body: InboundBody::Message(Message::text(text)),
    })
}

fn object_or<'a>(primary: &'a Value, fallback: &'a Value) -> &'a Value {
    if primary.is_object() {
        primary
    } else {
        fallback
    }
}

fn room_kind(space: &Value) -> RoomKind {
    if space["type"].as_str() == Some("DM") {
        RoomKind::Direct
    } else {
        RoomKind::Group
    }
}

fn mentioned_in(message: &Value, settings: &Settings) -> bool {
    let Some(annotations) = message["annotations"].as_array() else {
        return false;
    };
    annotations.iter().any(|annotation| {
        if annotation["type"].as_str() != Some("USER_MENTION") {
            return false;
        }
        match &settings.app_user_id {
            Some(app_user_id) => {
                annotation["userMention"]["user"]["name"].as_str() == Some(app_user_id.as_str())
            }
            None => true,
        }
    })
}

fn ok_json() -> Response {
    (StatusCode::OK, Json(json!({}))).into_response()
}

fn bad_request(message: &'static str) -> Response {
    (StatusCode::BAD_REQUEST, message).into_response()
}

fn unauthorized(message: &'static str) -> Response {
    (StatusCode::UNAUTHORIZED, message).into_response()
}

fn unavailable() -> Response {
    (StatusCode::SERVICE_UNAVAILABLE, "gateway unavailable").into_response()
}
