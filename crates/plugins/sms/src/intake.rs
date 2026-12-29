use super::{Connection, Settings, lock, store};
use axum::{
    Router,
    body::Bytes,
    extract::State,
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
    routing::post,
};
use base64::Engine as _;
use mercury_gateway_core::messaging::{
    ConnectionFailure, GatewayError, InboundBody, InboundEvent, Ingress, Message, Room, RoomKind,
    Sender,
};
use serde_json::json;
use std::{collections::HashMap, sync::Arc};
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;

pub(super) const WEBHOOK_PATH: &str = "/sms/webhook";
pub(super) const STATUS_PATH: &str = "/sms/status";
const MAX_BODY: usize = 64 * 1024;

struct WebhookState {
    ingress: Ingress,
    settings: Settings,
    auth_token: String,
    status: Arc<std::sync::Mutex<serde_json::Value>>,
    callbacks: std::sync::Mutex<()>,
    port: u16,
}

pub(super) fn status_url(settings: &Settings, port: u16) -> String {
    if let Some(url) = &settings.status_url {
        return url.clone();
    }
    if let Some(url) = &settings.webhook_url
        && let Some(prefix) = url.strip_suffix(WEBHOOK_PATH)
    {
        return format!("{prefix}{STATUS_PATH}");
    }
    format!("http://127.0.0.1:{port}{STATUS_PATH}")
}

fn webhook_url(settings: &Settings, port: u16) -> String {
    settings
        .webhook_url
        .clone()
        .unwrap_or_else(|| format!("http://127.0.0.1:{port}{WEBHOOK_PATH}"))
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
        settings: connection.settings.clone(),
        auth_token: connection.auth_token.clone(),
        status: connection.status.clone(),
        callbacks: std::sync::Mutex::new(()),
        port,
    });
    let router = Router::new()
        .route(WEBHOOK_PATH, post(inbound))
        .route(STATUS_PATH, post(status))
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

#[derive(Debug, PartialEq)]
enum Consent {
    Update(bool),
    Help,
    Message,
}

fn consent(provider: Option<&str>, text: &str) -> Consent {
    let provider = provider.unwrap_or_default().trim().to_ascii_uppercase();
    let body = text.to_ascii_uppercase();
    // A STOP always wins. A provider-handled HELP must never opt someone back in.
    let stop = |value: &str| {
        matches!(
            value,
            "STOP" | "STOPALL" | "UNSUBSCRIBE" | "CANCEL" | "END" | "QUIT"
        )
    };
    if stop(&provider) || stop(&body) {
        return Consent::Update(true);
    }
    let command = if provider.is_empty() { body } else { provider };
    match command.as_str() {
        "START" | "YES" | "UNSTOP" => Consent::Update(false),
        "HELP" | "INFO" => Consent::Help,
        _ => Consent::Message,
    }
}

#[test]
fn provider_consent_controls_do_not_reenable_blocked_contacts() {
    assert_eq!(consent(Some(" help "), "yes"), Consent::Help);
    assert_eq!(consent(None, "INFO"), Consent::Help);
    assert_eq!(consent(Some("STOP"), "yes"), Consent::Update(true));
    assert_eq!(consent(Some("START"), "stop"), Consent::Update(true));
    assert_eq!(consent(Some("START"), "rejoin"), Consent::Update(false));
    assert_eq!(consent(None, "start"), Consent::Update(false));
    assert_eq!(consent(None, "chat"), Consent::Message);
}

async fn inbound(
    State(state): State<Arc<WebhookState>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if body.len() > MAX_BODY {
        return (StatusCode::PAYLOAD_TOO_LARGE, "request body too large").into_response();
    }
    let Ok(form) = parse_form(&body) else {
        return bad_request("invalid form");
    };
    let url = webhook_url(&state.settings, state.port);
    if !verify_signature(&headers, &body, &url, &state.auth_token) {
        return unauthorized("invalid signature");
    }
    if form.get("AccountSid").map(String::as_str) != Some(state.settings.account_sid.as_str())
        || form.get("To").map(String::as_str) != Some(state.settings.from_number.as_str())
    {
        return unauthorized("account or destination mismatch");
    }
    let Some(from) = form.get("From").filter(|value| !value.trim().is_empty()) else {
        return unauthorized("missing sender");
    };
    let Some(sid) = form
        .get("MessageSid")
        .filter(|value| !value.trim().is_empty())
    else {
        return bad_request("missing message SID");
    };
    let text = form
        .get("Body")
        .map(String::as_str)
        .unwrap_or_default()
        .trim();
    if from == &state.settings.from_number {
        return twiml_ok();
    }
    match consent(form.get("OptOutType").map(String::as_str), text) {
        Consent::Update(opt_out) => {
            if store::write_opted_out(&state.ingress, from, sid, opt_out).is_err() {
                return unavailable();
            }
            return twiml_ok();
        }
        Consent::Help => return twiml_ok(),
        Consent::Message => {}
    }
    let Ok(opted_out) = store::read_opted_out(&state.ingress, from) else {
        return unavailable();
    };
    if opted_out || text.is_empty() {
        return twiml_ok();
    }
    let event_id = format!("sms-{sid}");
    let event = InboundEvent {
        id: event_id.clone(),
        room: Room {
            kind: RoomKind::Direct,
            chat: from.clone(),
            thread: None,
        },
        sender: Sender {
            id: from.clone(),
            roles: Default::default(),
        },
        reply_anchor: Some(event_id),
        mentioned: true,
        body: InboundBody::Message(Message::text(text)),
    };
    match state.ingress.submit(vec![event], None).await {
        Ok(_) => twiml_ok(),
        Err(GatewayError::Invalid | GatewayError::Unsupported) => bad_request("invalid event"),
        Err(_) => unavailable(),
    }
}

async fn status(
    State(state): State<Arc<WebhookState>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if body.len() > MAX_BODY {
        return (StatusCode::PAYLOAD_TOO_LARGE, "request body too large").into_response();
    }
    let Ok(form) = parse_form(&body) else {
        return bad_request("invalid form");
    };
    let url = status_url(&state.settings, state.port);
    if !verify_signature(&headers, &body, &url, &state.auth_token) {
        return unauthorized("invalid signature");
    }
    if form.get("AccountSid").map(String::as_str) != Some(state.settings.account_sid.as_str())
        || form.get("From").map(String::as_str) != Some(state.settings.from_number.as_str())
    {
        return unauthorized("account or sender mismatch");
    }
    let Some(sid) = form
        .get("MessageSid")
        .filter(|value| !value.trim().is_empty())
    else {
        return bad_request("missing message SID");
    };
    let Some(message_status) = form
        .get("MessageStatus")
        .filter(|value| !value.trim().is_empty())
    else {
        return bad_request("missing message status");
    };
    // Keep publication ordered with the committed transition, without holding the status lock over I/O.
    let _callback = lock(&state.callbacks);
    let updated = match store::update_status(&state.ingress, sid, message_status) {
        Ok(updated) => updated,
        Err(_) => return unavailable(),
    };
    if let Some(status) = lock(&state.status).as_object_mut() {
        let callbacks = status["status_callbacks"].as_u64().unwrap_or(0) + 1;
        status.insert("status_callbacks".into(), json!(callbacks));
        if updated {
            status.insert("last_status".into(), json!(message_status));
        }
    }
    twiml_ok()
}

fn parse_form(body: &[u8]) -> Result<HashMap<String, String>, ()> {
    let mut form = HashMap::new();
    for (key, value) in form_urlencoded::parse(body) {
        let key = key.into_owned();
        let value = value.into_owned();
        if let Some(existing) = form.get(&key) {
            if existing != &value {
                return Err(());
            }
        } else {
            form.insert(key, value);
        }
    }
    Ok(form)
}

fn verify_signature(headers: &HeaderMap, body: &[u8], url: &str, token: &str) -> bool {
    let signature = headers
        .get("x-twilio-signature")
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default();
    if signature.is_empty() {
        return false;
    }
    let mut pairs: Vec<(String, String)> = form_urlencoded::parse(body)
        .map(|(key, value)| (key.into_owned(), value.into_owned()))
        .collect();
    pairs.sort();
    let mut input = url.to_owned();
    for (key, value) in &pairs {
        input.push_str(key);
        input.push_str(value);
    }
    let key = ring::hmac::Key::new(ring::hmac::HMAC_SHA1_FOR_LEGACY_USE_ONLY, token.as_bytes());
    let tag = ring::hmac::sign(&key, input.as_bytes());
    let expected = base64::engine::general_purpose::STANDARD.encode(tag.as_ref());
    constant_time_eq(expected.as_bytes(), signature.as_bytes())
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

fn twiml_ok() -> Response {
    (
        [(header::CONTENT_TYPE, "text/xml")],
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?><Response></Response>",
    )
        .into_response()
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

#[tokio::test]
async fn successful_webhook_returns_empty_twiml() {
    let response = twiml_ok();
    assert_eq!(response.headers()[header::CONTENT_TYPE], "text/xml");
    let body = axum::body::to_bytes(response.into_body(), 1024)
        .await
        .unwrap();
    assert_eq!(
        &body[..],
        br#"<?xml version="1.0" encoding="UTF-8"?><Response></Response>"#
    );
}

#[test]
fn duplicate_fields_must_agree() {
    assert_eq!(unavailable().status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(parse_form(b"Body=a&Body=a").unwrap()["Body"], "a");
    assert!(parse_form(b"Body=a&Body=b").is_err());
    assert_eq!(
        bad_request("invalid form").status(),
        StatusCode::BAD_REQUEST
    );
}
