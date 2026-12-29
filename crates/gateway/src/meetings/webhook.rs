use super::store::{self, AdmissionError};
use crate::{
    Shared,
    stock_plugins::{MeetingPolicy, MeetingRejectionKind, TeamsMeetingsPlugin},
};
use axum::{
    body::Bytes,
    extract::{Query, State},
    http::{StatusCode, header},
    response::{IntoResponse, Response},
};
use serde_json::Value;
use std::{collections::HashMap, sync::Arc};

const MAX_BODY: usize = 1024 * 1024;
const MAX_VALIDATION_TOKEN: usize = 1024;

struct Active {
    plugin: TeamsMeetingsPlugin,
    settings: Value,
    policy: MeetingPolicy,
}

fn active(shared: &Shared) -> Option<Active> {
    let plugin = shared.meetings.plugin?;
    let root = shared.library.root();
    if !(plugin.package)(root).active {
        return None;
    }
    let settings = store::load_settings(root).ok().flatten()?;
    let policy = (plugin.policy)(&settings).ok()?;
    Some(Active {
        plugin,
        settings,
        policy,
    })
}

fn plain(status: StatusCode, message: &'static str) -> Response {
    (status, message).into_response()
}

pub(crate) async fn validation(
    State(shared): State<Arc<Shared>>,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    if active(&shared).is_none() {
        return plain(StatusCode::NOT_FOUND, "meeting integration inactive");
    }
    let Some(token) = query
        .get("validationToken")
        .filter(|token| !token.is_empty())
    else {
        return plain(StatusCode::BAD_REQUEST, "validationToken is required");
    };
    if token.len() > MAX_VALIDATION_TOKEN || token.chars().any(char::is_control) {
        return plain(StatusCode::BAD_REQUEST, "invalid validationToken");
    }
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
        token.clone(),
    )
        .into_response()
}

pub(crate) async fn notification(
    State(shared): State<Arc<Shared>>,
    Query(query): Query<HashMap<String, String>>,
    body: Bytes,
) -> Response {
    if body.len() > MAX_BODY {
        return plain(StatusCode::PAYLOAD_TOO_LARGE, "request body too large");
    }
    let Some(active) = active(&shared) else {
        return plain(StatusCode::NOT_FOUND, "meeting integration inactive");
    };
    if let Some(token) = query
        .get("validationToken")
        .filter(|token| !token.is_empty())
    {
        if token.len() <= MAX_VALIDATION_TOKEN && !token.chars().any(char::is_control) {
            return (
                StatusCode::OK,
                [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
                token.clone(),
            )
                .into_response();
        }
        return plain(StatusCode::BAD_REQUEST, "invalid validationToken");
    }
    let payload: Value = match serde_json::from_slice(&body) {
        Ok(value) => value,
        Err(_) => return plain(StatusCode::BAD_REQUEST, "invalid json"),
    };
    let Some(items) = payload.get("value").and_then(Value::as_array) else {
        return plain(StatusCode::BAD_REQUEST, "missing notification value array");
    };
    if items.is_empty() {
        return plain(StatusCode::BAD_REQUEST, "empty notification value array");
    }
    let mut notifications = Vec::with_capacity(items.len());
    for item in items {
        match (active.plugin.authorize)(&active.settings, item) {
            Ok(notification) => notifications.push(notification),
            Err(rejection) => {
                return match rejection.kind {
                    MeetingRejectionKind::Forbidden => {
                        plain(StatusCode::FORBIDDEN, "notification rejected")
                    }
                    MeetingRejectionKind::Invalid => {
                        plain(StatusCode::BAD_REQUEST, "malformed notification")
                    }
                };
            }
        }
    }
    let root = shared.library.root();
    match store::admit(root, &active.policy.tenant_id, &notifications) {
        Ok(admitted) => {
            if admitted.iter().any(|entry| !entry.duplicate) {
                shared.meetings.wake();
            }
            StatusCode::ACCEPTED.into_response()
        }
        Err(AdmissionError::Forbidden(message)) => plain(StatusCode::FORBIDDEN, message),
        Err(AdmissionError::Internal(error)) => {
            eprintln!("teams meetings could not admit notification: {error:#}");
            plain(
                StatusCode::SERVICE_UNAVAILABLE,
                "meeting storage unavailable",
            )
        }
    }
}
