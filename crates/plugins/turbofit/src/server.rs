//! The local OpenAI-compatible address Mercury talks to. Every reply is passed on as it arrives.
use crate::request;
use anyhow::Result;
use axum::{
    Json, Router,
    body::{Body, Bytes},
    extract::{DefaultBodyLimit, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use futures_util::StreamExt;
use serde_json::json;
use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::{net::TcpListener, sync::watch};

/// Images are sent inline, so requests can be large.
const MAX_REQUEST: usize = 64 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Status {
    Loading,
    /// Unloaded because another program is using the GPU.
    Yielded,
    Ready {
        port: u16,
        model: String,
        context: u32,
    },
    Failed(String),
}

/// Counts replies in progress, so a better model is never loaded in the middle of a chat.
#[derive(Clone, Default)]
pub struct Active(Arc<AtomicUsize>);

impl Active {
    pub fn busy(&self) -> bool {
        self.0.load(Ordering::SeqCst) > 0
    }
    fn begin(&self) -> Busy {
        self.0.fetch_add(1, Ordering::SeqCst);
        Busy(self.0.clone())
    }
}

struct Busy(Arc<AtomicUsize>);

impl Drop for Busy {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

struct App {
    active: Active,
    status: watch::Receiver<Status>,
    client: reqwest::Client,
}

pub fn router(status: watch::Receiver<Status>, active: Active) -> Result<Router> {
    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(5))
        .build()?;
    Ok(Router::new()
        .route("/health", get(health))
        .route("/v1/models", get(models))
        .route("/v1/chat/completions", post(chat))
        .layer(axum::middleware::from_fn(local_only))
        .layer(DefaultBodyLimit::max(MAX_REQUEST))
        .with_state(Arc::new(App {
            active,
            status,
            client,
        })))
}

pub async fn serve(
    listener: TcpListener,
    status: watch::Receiver<Status>,
    active: Active,
    stop: impl Future<Output = ()> + Send + 'static,
) -> Result<()> {
    Ok(axum::serve(listener, router(status, active)?)
        .with_graceful_shutdown(stop)
        .await?)
}

/// Web pages must not reach the model through the user's browser.
async fn local_only(
    headers: HeaderMap,
    request: axum::extract::Request,
    next: axum::middleware::Next,
) -> Response {
    let host = headers
        .get(header::HOST)
        .and_then(|host| host.to_str().ok())
        .unwrap_or_default();
    let name = host.rsplit_once(':').map_or(host, |(name, _)| name);
    let named = ["localhost", "127.0.0.1", "[::1]"]
        .iter()
        .any(|local| name.eq_ignore_ascii_case(local));
    if !named || headers.contains_key(header::ORIGIN) || headers.contains_key("sec-fetch-site") {
        return error(
            StatusCode::FORBIDDEN,
            "Only programs on this computer can use this address",
        );
    }
    next.run(request).await
}

async fn health(State(app): State<Arc<App>>) -> Response {
    match ready(&app) {
        Ok(_) => Json(json!({"status": "ok"})).into_response(),
        Err(refusal) => refusal,
    }
}

/// `auto` is always listed, so it can be chosen while the model is still loading.
async fn models(State(app): State<Arc<App>>) -> Response {
    let mut rows = vec![json!({"id": "auto", "object": "model", "owned_by": "turbofit"})];
    if let Status::Ready { model, context, .. } = &*app.status.borrow() {
        rows[0]["context_length"] = (*context).into();
        rows.push(json!({"id": model, "object": "model", "owned_by": "turbofit", "context_length": context}));
    }
    Json(json!({"object": "list", "data": rows})).into_response()
}

async fn chat(State(app): State<Arc<App>>, body: Bytes) -> Response {
    let wanted = match request::model(&body) {
        Ok(wanted) => wanted,
        Err(problem) => return error(StatusCode::BAD_REQUEST, &problem.to_string()),
    };
    let (port, loaded) = match ready(&app) {
        Ok(ready) => ready,
        Err(refusal) => return refusal,
    };
    // A model named explicitly is never answered by a different one.
    if wanted != "auto" && wanted != loaded {
        return error(
            StatusCode::NOT_FOUND,
            &format!("{wanted} is not loaded. Choose auto or {loaded}"),
        );
    }
    let body = match request::prepare(&body, &loaded) {
        Ok(body) => body,
        Err(problem) => return error(StatusCode::BAD_REQUEST, &problem.to_string()),
    };
    let busy = app.active.begin();
    let sent = app
        .client
        .post(format!("http://127.0.0.1:{port}/v1/chat/completions"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(body)
        .send()
        .await;
    match sent {
        Ok(reply) => relay(reply, busy),
        Err(_) => unavailable("The local model stopped responding"),
    }
}

/// Pass the reply on piece by piece. Dropping it, when the chat is cancelled, stops the model too.
fn relay(reply: reqwest::Response, busy: Busy) -> Response {
    let (status, kind) = (
        reply.status(),
        reply.headers().get(header::CONTENT_TYPE).cloned(),
    );
    let mut response = Response::new(Body::from_stream(reply.bytes_stream().map(move |piece| {
        let _ = &busy;
        piece
    })));
    *response.status_mut() = status;
    if let Some(kind) = kind {
        response.headers_mut().insert(header::CONTENT_TYPE, kind);
    }
    response
}

fn ready(app: &App) -> Result<(u16, String), Response> {
    match &*app.status.borrow() {
        Status::Ready { port, model, .. } => Ok((*port, model.clone())),
        Status::Loading => Err(unavailable("The local model is loading. Try again shortly")),
        Status::Yielded => Err(unavailable(
            "The local model is unloaded while another program uses the GPU",
        )),
        Status::Failed(reason) => Err(error(StatusCode::INTERNAL_SERVER_ERROR, reason)),
    }
}

fn unavailable(message: &str) -> Response {
    let mut response = error(StatusCode::SERVICE_UNAVAILABLE, message);
    response
        .headers_mut()
        .insert(header::RETRY_AFTER, header::HeaderValue::from_static("15"));
    response
}

fn error(status: StatusCode, message: &str) -> Response {
    (
        status,
        Json(json!({"error": {"message": message, "type": "turbofit_error"}})),
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;
    use tokio::sync::{Notify, mpsc};

    async fn listen(router: Router) -> u16 {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        port
    }

    async fn front(status: Status) -> (String, watch::Sender<Status>) {
        let (sender, receiver) = watch::channel(status);
        (
            format!(
                "http://127.0.0.1:{}",
                listen(router(receiver, Active::default()).unwrap()).await
            ),
            sender,
        )
    }

    fn post(base: &str, body: Value) -> reqwest::RequestBuilder {
        reqwest::Client::new()
            .post(format!("{base}/v1/chat/completions"))
            .body(body.to_string())
    }

    /// A stand-in model that sends one piece, then waits to be released before the next.
    async fn model(release: Arc<Notify>) -> (Status, mpsc::UnboundedReceiver<Value>) {
        let (seen, requests) = mpsc::unbounded_channel();
        let app = Router::new().route(
            "/v1/chat/completions",
            post_route(move |body: Bytes| {
                let (seen, release) = (seen.clone(), release.clone());
                async move {
                    seen.send(serde_json::from_slice(&body).unwrap()).unwrap();
                    let (sender, mut pieces) = mpsc::channel::<Result<Bytes, std::io::Error>>(1);
                    tokio::spawn(async move {
                        sender.send(Ok("data: one\n\n".into())).await.unwrap();
                        release.notified().await;
                        let _ = sender.send(Ok("data: [DONE]\n\n".into())).await;
                    });
                    let stream =
                        futures_util::stream::poll_fn(move |context| pieces.poll_recv(context));
                    (
                        [(header::CONTENT_TYPE, "text/event-stream")],
                        Body::from_stream(stream),
                    )
                }
            }),
        );
        (
            Status::Ready {
                port: listen(app).await,
                model: "qwen4".into(),
                context: 65536,
            },
            requests,
        )
    }
    use axum::routing::post as post_route;

    #[tokio::test]
    async fn replies_stream_for_auto_and_for_a_named_model() {
        for name in ["auto", "qwen4"] {
            let release = Arc::new(Notify::new());
            let (status, mut requests) = model(release.clone()).await;
            let (base, _keep) = front(status).await;
            let mut reply = post(&base, json!({"model": name, "stream": true}))
                .send()
                .await
                .unwrap();
            assert_eq!(reply.headers()[header::CONTENT_TYPE], "text/event-stream");
            // The first piece arrives while the model is still writing the rest.
            assert_eq!(
                reply.chunk().await.unwrap().unwrap(),
                "data: one\n\n",
                "{name}"
            );
            release.notify_one();
            assert_eq!(reply.chunk().await.unwrap().unwrap(), "data: [DONE]\n\n");
            assert_eq!(requests.recv().await.unwrap()["model"], "qwen4");
        }
    }

    #[tokio::test]
    async fn a_model_that_is_not_loaded_is_refused_rather_than_swapped() {
        let (base, sender) = front(Status::Ready {
            port: 1,
            model: "qwen4".into(),
            context: 65536,
        })
        .await;
        assert_eq!(
            post(&base, json!({"model": "other"}))
                .send()
                .await
                .unwrap()
                .status(),
            404
        );
        assert_eq!(
            post(&base, json!({"model": "auto"}))
                .send()
                .await
                .unwrap()
                .status(),
            503,
            "engine gone"
        );
        for status in [Status::Loading, Status::Yielded] {
            sender.send_replace(status);
            let reply = post(&base, json!({"model": "auto"})).send().await.unwrap();
            assert_eq!(
                (
                    reply.status().as_u16(),
                    &reply.headers()[header::RETRY_AFTER]
                ),
                (503, &"15".parse().unwrap())
            );
        }
        sender.send_replace(Status::Failed("no memory".into()));
        assert!(
            post(&base, json!({}))
                .send()
                .await
                .unwrap()
                .text()
                .await
                .unwrap()
                .contains("no memory")
        );
    }

    #[tokio::test]
    async fn auto_is_always_listed_and_web_pages_are_refused() {
        let (base, sender) = front(Status::Loading).await;
        let ids = async || {
            let raw = reqwest::get(format!("{base}/v1/models"))
                .await
                .unwrap()
                .text()
                .await
                .unwrap();
            let list: Value = serde_json::from_str(&raw).unwrap();
            list["data"]
                .as_array()
                .unwrap()
                .iter()
                .map(|row| row["id"].as_str().unwrap().to_owned())
                .collect::<Vec<_>>()
        };
        assert_eq!(ids().await, ["auto"]);
        sender.send_replace(Status::Ready {
            port: 1,
            model: "qwen4".into(),
            context: 65536,
        });
        assert_eq!(ids().await, ["auto", "qwen4"]);
        let client = reqwest::Client::new();
        for (name, value) in [
            ("origin", "https://example.com"),
            ("sec-fetch-site", "cross-site"),
            ("host", "evil.test"),
        ] {
            let reply = client
                .get(format!("{base}/v1/models"))
                .header(name, value)
                .send()
                .await
                .unwrap();
            assert_eq!(reply.status(), 403, "{name}");
        }
    }
}
