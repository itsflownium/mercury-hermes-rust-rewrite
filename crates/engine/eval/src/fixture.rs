//! A deterministic loopback provider. It sees synthetic input in a temporary profile.
use axum::{
    Json, Router,
    extract::State,
    response::{Sse, sse::Event},
    routing::post,
};
use mercury_engine::Config;
use serde_json::{Value, json};
use std::{
    convert::Infallible,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
};

#[derive(Clone, Default)]
pub(super) struct Model {
    prefix: Arc<std::sync::OnceLock<Vec<u8>>>,
    pub prefix_changed: Arc<AtomicBool>,
    rounds: Arc<AtomicUsize>,
    pub recovered: Arc<AtomicBool>,
    pub recalled: Arc<AtomicBool>,
}

impl Model {
    pub async fn listen(&self) -> anyhow::Result<(Config, tokio::task::JoinHandle<()>)> {
        let app = Router::new()
            .route("/v1/chat/completions", post(reply))
            .with_state(self.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let base_url = format!("http://{}/v1", listener.local_addr()?);
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        Ok((
            Config {
                kind: Default::default(),
                commandcode_env_zdr: None,
                cliproxyapi: None,
                api_key: String::new(),
                base_url,
                model: "mercury-fixture".into(),
            },
            server,
        ))
    }

    fn answer(&self, request: &Value) -> (Value, &'static str) {
        let round = self.rounds.fetch_add(1, Ordering::SeqCst);
        if round < 3 {
            let prefix =
                serde_json::to_vec(&(&request["messages"][0], &request["tools"])).expect("JSON");
            if self.prefix.get_or_init(|| prefix.clone()) != &prefix {
                self.prefix_changed.store(true, Ordering::SeqCst);
            }
            return (
                json!({"tool_calls":[{"index":0,"id":format!("try-{round}"),"type":"function",
                "function":{"name":"get_current_time","arguments":"{}"}}]}),
                "tool_calls",
            );
        }
        if round == 3 {
            let hint = request["messages"][0]["content"]
                .as_str()
                .unwrap_or_default();
            self.recovered.store(
                hint.contains("repeated the same failed tool request"),
                Ordering::SeqCst,
            );
        }
        let last = request["messages"]
            .as_array()
            .and_then(|messages| messages.last())
            .and_then(|m| m["content"].as_str())
            .unwrap_or_default();
        if last.contains("Conversation:") && last.contains("ORCHID-742") {
            self.recalled.store(true, Ordering::SeqCst);
            return (json!({"content":"Remember ORCHID-742"}), "stop");
        }
        (json!({"content":"Stopping."}), "stop")
    }
}

async fn reply(
    State(model): State<Model>,
    Json(request): Json<Value>,
) -> Sse<impl futures_util::Stream<Item = Result<Event, Infallible>>> {
    let (delta, finish) = model.answer(&request);
    let data = json!({"choices":[{"index":0,"delta":delta,"finish_reason":finish}],
        "usage":{"prompt_tokens":100,"completion_tokens":4,"prompt_tokens_details":{"cached_tokens":25}}});
    Sse::new(futures_util::stream::iter([
        Ok(Event::default().data(data.to_string())),
        Ok(Event::default().data("[DONE]")),
    ]))
}
