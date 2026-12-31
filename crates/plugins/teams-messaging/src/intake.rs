use super::{Connection, Settings, auth::TokenClaims, auth::VerifyError, lock, safe_url, store};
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

pub(super) const ACTIVITY_PATH: &str = "/api/messages";
const MAX_BODY: usize = 1024 * 1024;

struct ActivityState {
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
    let state = Arc::new(ActivityState {
        ingress: ingress.clone(),
        connection: connection.clone(),
    });
    let router = Router::new()
        .route(ACTIVITY_PATH, post(activity))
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

async fn activity(
    State(state): State<Arc<ActivityState>>,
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
        return unauthorized();
    };
    let claims = match state.connection.verifier.verify(token).await {
        Ok(claims) => claims,
        Err(VerifyError::Invalid) => {
            if let Some(status) = lock(&state.connection.status).as_object_mut() {
                let failures = status["auth_failures"].as_u64().unwrap_or(0) + 1;
                status.insert("auth_failures".into(), json!(failures));
            }
            return unauthorized();
        }
        Err(VerifyError::Unavailable) => return unavailable(),
    };
    let Ok(value) = activity_object(&body) else {
        return (StatusCode::BAD_REQUEST, "invalid JSON").into_response();
    };
    let event = match parse_activity(&value, &state.connection.settings, &claims) {
        Ok(Some(event)) => event,
        Ok(None) => return (StatusCode::OK, Json(json!({}))).into_response(),
        Err(code) => return (code, "invalid activity").into_response(),
    };
    if store::write_service_url(
        &state.ingress,
        &event.room.chat,
        value["serviceUrl"].as_str().unwrap_or_default(),
    )
    .is_err()
    {
        return unavailable();
    }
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
        Err(_) => unavailable(),
    }
}

fn activity_object(body: &[u8]) -> Result<Value, ()> {
    let Json(fields) = Json::<serde_json::Map<String, Value>>::from_bytes(body).map_err(|_| ())?;
    for key in ["type", "id", "serviceUrl", "channelId", "replyToId", "text"] {
        if fields.get(key).is_some_and(|value| !value.is_string()) {
            return Err(());
        }
    }
    for key in ["from", "recipient", "conversation", "channelData"] {
        if fields.get(key).is_some_and(|value| !value.is_object()) {
            return Err(());
        }
    }
    if fields
        .get("entities")
        .is_some_and(|value| !value.is_array())
    {
        return Err(());
    }
    Ok(Value::Object(fields))
}

fn parse_activity(
    value: &Value,
    settings: &Settings,
    claims: &TokenClaims,
) -> Result<Option<InboundEvent>, StatusCode> {
    let activity_type = value["type"].as_str().unwrap_or_default();
    if !matches!(activity_type, "message" | "invoke") {
        return Ok(None);
    }
    if value["recipient"]["id"].as_str() != Some(settings.app_id.as_str()) {
        return Err(StatusCode::FORBIDDEN);
    }
    let service_url = value["serviceUrl"]
        .as_str()
        .filter(|url| !url.is_empty())
        .ok_or(StatusCode::BAD_REQUEST)?;
    safe_url(service_url, "Microsoft Teams service URL").map_err(|_| StatusCode::BAD_REQUEST)?;
    if claims.serviceurl.as_deref() != Some(service_url) {
        return Err(StatusCode::FORBIDDEN);
    }
    if let Some(expected) = settings.tenant_id.as_deref() {
        let tenant = &value["channelData"]["tenant"]["id"];
        let conversation_tenant = &value["conversation"]["tenantId"];
        if (tenant.is_null() && conversation_tenant.is_null())
            || [tenant, conversation_tenant].iter().any(|id| !id.is_null() && id.as_str() != Some(expected))
        {
            return Err(StatusCode::FORBIDDEN);
        }
    }
    let conversation = &value["conversation"];
    let conversation_id = conversation["id"]
        .as_str()
        .filter(|id| !id.is_empty())
        .ok_or(StatusCode::BAD_REQUEST)?;
    let conversation_type = conversation["conversationType"]
        .as_str()
        .unwrap_or("personal");
    let room_kind = if conversation_type == "personal" {
        RoomKind::Direct
    } else {
        RoomKind::Group
    };
    let sender = value["from"]["id"]
        .as_str()
        .filter(|id| !id.is_empty())
        .ok_or(StatusCode::BAD_REQUEST)?;
    if sender == settings.app_id {
        return Ok(None);
    }
    let activity_id = value["id"]
        .as_str()
        .filter(|id| !id.is_empty())
        .ok_or(StatusCode::BAD_REQUEST)?;
    let (text, mentioned) = match activity_type {
        "message" => {
            let original = value["text"].as_str().unwrap_or_default();
            let text = strip_mentions(original);
            if text.is_empty() {
                return Ok(None);
            }
            let mentioned = room_kind == RoomKind::Direct
                || value["entities"].as_array().is_some_and(|entities| {
                    entities.iter().any(|entity| {
                        entity["type"].as_str() == Some("mention")
                            && entity["mentioned"]["id"].as_str() == Some(settings.app_id.as_str())
                    })
                });
            (text, mentioned)
        }
        "invoke" => {
            let action = &value["value"]["action"];
            let data = &action["data"];
            let text = ["choice", "value", "text"]
                .into_iter()
                .find_map(|key| data[key].as_str())
                .map(str::trim)
                .filter(|text| !text.is_empty())
                .map(str::to_owned);
            let Some(text) = text else {
                return Ok(None);
            };
            (text, true)
        }
        _ => return Ok(None),
    };
    let thread = if conversation_type == "channel" {
        value["replyToId"]
            .as_str()
            .filter(|root| !root.is_empty())
            .map(str::to_owned)
    } else {
        None
    };
    let event_id = format!("teams-{activity_id}");
    Ok(Some(InboundEvent {
        id: event_id.clone(),
        room: Room {
            kind: room_kind,
            chat: conversation_id.to_owned(),
            thread,
        },
        sender: Sender {
            id: sender.to_owned(),
            roles: Default::default(),
        },
        reply_anchor: Some(event_id),
        mentioned,
        body: InboundBody::Message(Message::text(text)),
    }))
}

fn strip_mentions(text: &str) -> String {
    let mut output = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find("<at>") {
        output.push_str(&rest[..start]);
        let Some(end) = rest[start + 4..].find("</at>") else {
            output.push_str(&rest[start..]);
            return output.trim().to_owned();
        };
        rest = &rest[start + 4 + end + 5..];
    }
    output.push_str(rest);
    output.trim().to_owned()
}

fn unauthorized() -> Response {
    (StatusCode::UNAUTHORIZED, "invalid bearer token").into_response()
}

fn unavailable() -> Response {
    (StatusCode::SERVICE_UNAVAILABLE, "gateway unavailable").into_response()
}

#[test]
fn malformed_activity_objects_are_rejected() {
    assert!(activity_object(b"[]").is_err());
    assert!(activity_object(b"not json").is_err());
    for key in ["type", "id", "serviceUrl", "channelId", "replyToId", "text"] {
        let mut value = json!({});
        value[key] = json!(1);
        assert!(activity_object(&serde_json::to_vec(&value).unwrap()).is_err());
    }
    for key in ["from", "recipient", "conversation", "channelData"] {
        let mut value = json!({});
        value[key] = json!("wrong");
        assert!(activity_object(&serde_json::to_vec(&value).unwrap()).is_err());
    }
    let mut value = json!({});
    value["entities"] = json!({});
    assert!(activity_object(&serde_json::to_vec(&value).unwrap()).is_err());
    assert!(activity_object(br#"{"type":"message","id":"activity-1"}"#).is_ok());
}
