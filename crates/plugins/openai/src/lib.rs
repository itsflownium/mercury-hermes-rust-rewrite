//! Opt-in inbound OpenAI text API. The owning gateway supplies an authenticated
//! RunClient per request. Credentials and approval decisions stay with the owner.
mod input;
mod stream;
mod wire;

use axum::{
    Extension, Json, Router,
    extract::{Path, rejection::JsonRejection},
    http::{HeaderMap, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use input::{Protocol, Request};
use mercury_gateway_core::{RunClient, RunError, RunTicket, stock_plugins::RunAdapter};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{fs, io::Read, path::Path as FilePath, time::Duration};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Settings {
    enabled: bool,
}

/// A missing, malformed, oversized or linked settings file leaves the routes
/// unmounted. The file belongs to this profile, even in a multi-profile owner.
pub fn for_profile(root: &FilePath) -> Option<RunAdapter> {
    let path = root.join("openai-api.json");
    let meta = fs::symlink_metadata(&path).ok()?;
    if !meta.is_file() || meta.len() > 4096 {
        return None;
    }
    let mut bytes = Vec::new();
    fs::File::open(path)
        .ok()?
        .take(4097)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() > 4096 || !serde_json::from_slice::<Settings>(&bytes).ok()?.enabled {
        return None;
    }
    Some(RunAdapter {
        routes,
        capabilities,
    })
}

fn capabilities() -> Value {
    json!({
        "name":"openai", "protocols":["chat.completions","responses"],
        "models":"/v1/models","input":["text"],"stream":true,
        "tools":"server_managed","approvals":"native","client_tools":false,
        "response_retrieval":true,"response_cancel":true,"persistent_sessions":true
    })
}

fn routes() -> Router {
    Router::new()
        .route("/v1/models", get(models))
        .route("/v1/chat/completions", post(chat))
        .route("/v1/responses", post(responses))
        .route("/v1/responses/{id}", get(retrieve))
        .route("/v1/responses/{id}/cancel", post(cancel))
}

type Reply = Result<Response, RunError>;
type Body = Result<Json<Request>, JsonRejection>;

async fn models(Extension(client): Extension<RunClient>) -> Reply {
    let selected = client.model().await?;
    let model = |id: &str| json!({"id":id,"object":"model","created":0,"owned_by":"mercury"});
    let mut data = vec![model("mercury")];
    if !selected.is_empty() && selected != "mercury" {
        data.push(model(&selected));
    }
    Ok(Json(json!({"object":"list","data":data})).into_response())
}

async fn chat(Extension(client): Extension<RunClient>, headers: HeaderMap, body: Body) -> Reply {
    submit(Protocol::Chat, client, headers, body).await
}

async fn responses(
    Extension(client): Extension<RunClient>,
    headers: HeaderMap,
    body: Body,
) -> Reply {
    submit(Protocol::Responses, client, headers, body).await
}

fn invalid(message: &str) -> Response {
    wire::error(StatusCode::BAD_REQUEST, "unsupported_request", message)
}

fn session(headers: &HeaderMap) -> Result<Option<&str>, RunError> {
    let mut values = headers.get_all("x-mercury-session-id").iter();
    let id = values
        .next()
        .map(|v| v.to_str())
        .transpose()
        .map_err(|_| invalid("Invalid session identifier"))?;
    if values.next().is_some() {
        return Err(invalid("Supply a single session identifier").into());
    }
    Ok(id)
}

async fn submit(protocol: Protocol, client: RunClient, headers: HeaderMap, body: Body) -> Reply {
    let Json(request) = body.map_err(|e| {
        if e.status() == StatusCode::PAYLOAD_TOO_LARGE {
            wire::error(
                e.status(),
                "body_too_large",
                "Request exceeds the run input limit",
            )
        } else {
            invalid("Use a valid JSON text request with supported field types")
        }
    })?;
    let turn = request
        .turn(protocol, session(&headers)?)
        .map_err(|error| match error {
            input::Error::Invalid(message) => invalid(message),
            input::Error::Unsupported(param, reason) => wire::unsupported(&param, reason),
        })?;
    let ticket = client
        .submit(
            protocol.name(),
            turn.prompt,
            turn.model,
            turn.session,
            turn.previous,
        )
        .await?;
    let response = if turn.stream {
        stream::serve(protocol, ticket.clone()).await?
    } else {
        let snapshot = if turn.background {
            ticket.snapshot(0, None).await?
        } else {
            observe(&ticket, WaitFor::ResultOrPrompt).await?
        };
        wire::reply(protocol, &ticket, &snapshot)
    };
    Ok(identified(&ticket, response))
}

async fn lookup(client: &RunClient, id: &str) -> Result<RunTicket, RunError> {
    let run = input::run_id(id).ok_or_else(|| invalid("Invalid response ID"))?;
    client.lookup(Protocol::Responses.name(), &run).await
}

async fn retrieve(Extension(client): Extension<RunClient>, Path(id): Path<String>) -> Reply {
    let ticket = lookup(&client, &id).await?;
    let current = ticket.snapshot(0, None).await?;
    Ok(identified(
        &ticket,
        wire::reply(Protocol::Responses, &ticket, &current),
    ))
}

async fn cancel(Extension(client): Extension<RunClient>, Path(id): Path<String>) -> Reply {
    let ticket = lookup(&client, &id).await?;
    let current = ticket.snapshot(0, None).await?;
    if !wire::terminal(&current) {
        ticket.cancel().await?;
    }
    // Cancellation is asynchronous. A prompt may still be visible until
    // the owner has committed the terminal receipt.
    let settled =
        tokio::time::timeout(Duration::from_secs(15), observe(&ticket, WaitFor::Terminal))
            .await
            .map_err(|_| {
                wire::error(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "stopping",
                    "Cancellation requested. Retrieve the response to check its status",
                )
            })??;
    Ok(identified(
        &ticket,
        wire::reply(Protocol::Responses, &ticket, &settled),
    ))
}

enum WaitFor {
    ResultOrPrompt,
    Terminal,
}

async fn observe(ticket: &RunTicket, until: WaitFor) -> Result<Value, RunError> {
    let mut snapshot = ticket.snapshot(0, None).await?;
    while !wire::terminal(&snapshot) {
        if matches!(until, WaitFor::ResultOrPrompt) && !snapshot["pending"].is_null() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(60)).await;
        snapshot = ticket
            .snapshot(
                snapshot["sequence"].as_u64().unwrap_or_default(),
                snapshot["epoch"].as_str(),
            )
            .await?;
    }
    Ok(snapshot)
}

fn identified(ticket: &RunTicket, mut response: Response) -> Response {
    for (header, value) in [
        ("x-mercury-run-id", ticket.id().as_str()),
        ("x-mercury-session-id", ticket.session_id()),
    ] {
        if let Ok(value) = HeaderValue::from_str(value) {
            response.headers_mut().insert(header, value);
        }
    }
    if ticket.replayed() {
        response
            .headers_mut()
            .insert("idempotency-replayed", HeaderValue::from_static("true"));
    }
    response
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enabling_is_explicit_local_and_strict() {
        let profile = tempfile::tempdir().unwrap();
        let path = profile.path().join("openai-api.json");
        assert!(for_profile(profile.path()).is_none());
        for text in [
            "",
            "true",
            "{}",
            r#"{"enabled":false}"#,
            r#"{"enabled":true,"unknown":true}"#,
        ] {
            fs::write(&path, text).unwrap();
            assert!(for_profile(profile.path()).is_none());
        }
        fs::write(
            &path,
            format!("{}{}", " ".repeat(4096), r#"{"enabled":true}"#),
        )
        .unwrap();
        assert!(for_profile(profile.path()).is_none());
        fs::write(&path, r#"{"enabled":true}"#).unwrap();
        assert!(for_profile(profile.path()).is_some());
        #[cfg(unix)]
        {
            let other = tempfile::tempdir().unwrap();
            std::os::unix::fs::symlink(&path, other.path().join("openai-api.json")).unwrap();
            assert!(for_profile(other.path()).is_none());
        }
    }
}
