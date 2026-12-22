#[path = "turn/delegation.rs"]
mod delegation;
#[path = "turn/mcp.rs"]
mod mcp;
use delegation::delegating_server;
#[path = "turn/routing.rs"]
mod routing;

use axum::{
    Json, Router,
    extract::State,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response, Sse, sse::Event as SseEvent},
    routing::post,
};
use futures_util::stream;
use mercury_engine::{CancellationToken, Config, Entry, Event, Session, Status};
use serde_json::{Value, json};
use std::{
    convert::Infallible,
    sync::{Arc, Mutex},
    time::Duration,
};
use tempfile::tempdir;
use tokio::sync::{Notify, oneshot};

fn model_reply(delta: Value, finish: &str) -> Response {
    let data = json!({"choices":[{"index":0,"delta":delta,"finish_reason":finish}]});
    Sse::new(stream::iter([
        Ok::<_, Infallible>(SseEvent::default().data(data.to_string())),
        Ok(SseEvent::default().data("[DONE]")),
    ]))
    .into_response()
}

type Requests = Arc<Mutex<Vec<Value>>>;

#[path = "turn/channel_attachment.rs"]
mod channel_attachment;

#[tokio::test]
async fn external_connector_revocation_keeps_the_advertised_prefix_until_refresh() {
    use mercury_engine::{connector, settings::ProfileSettings};

    async fn mcp(State(requests): State<Requests>, Json(request): Json<Value>) -> Json<Value> {
        requests.lock().unwrap().push(request.clone());
        let result = match request["method"].as_str().unwrap() {
            "initialize" => json!({
                "protocolVersion":request["params"]["protocolVersion"], "capabilities":{"tools":{}}
            }),
            "notifications/initialized" => return Json(Value::Null),
            "tools/list" => json!({"tools":[{
                "name":"lookup", "description":"Find a memory", "inputSchema":{"type":"object"}
            }]}),
            "tools/call" => {
                assert_eq!(request["params"]["name"], "lookup");
                json!({"content":[{"type":"text","text":"external answer"}]})
            }
            method => panic!("unexpected memory connector method: {method}"),
        };
        Json(json!({"jsonrpc":"2.0", "id":request["id"], "result":result}))
    }

    async fn model(
        State(model_requests): State<Requests>,
        Json(body): Json<Value>,
    ) -> Sse<impl futures_util::Stream<Item = Result<SseEvent, Infallible>>> {
        model_requests.lock().unwrap().push(body.clone());
        let tools = body["tools"].as_array().unwrap();
        let offers = |name: &str| tools.iter().any(|s| s["function"]["name"] == name);
        assert!(!offers("memory_query"));
        let last = body["messages"].as_array().unwrap().last().unwrap();
        let (delta, finish) =
            if last["role"] == "tool" {
                let expected =
                    if body["messages"].as_array().unwrap().iter().any(|message| {
                        matches!(message["content"].as_str(), Some("rotated" | "off"))
                    }) {
                        "Tool is unavailable for this turn"
                    } else {
                        "external answer"
                    };
                assert!(last["content"].as_str().unwrap().contains(expected));
                (json!({"content":"found"}), "stop")
            } else if matches!(
                last["content"].as_str(),
                Some("external" | "rotated" | "off")
            ) {
                assert!(offers("mcp__lookup"));
                assert!(!offers("memory"));
                (
                    json!({"tool_calls":[{"index":0,"id":"lookup-1","type":"function","function":{
                        "name":"mcp__lookup","arguments":"{}"
                    }}]}),
                    "tool_calls",
                )
            } else {
                assert!(!offers("mcp__lookup"));
                assert_eq!(offers("memory"), last["content"] == "notes");
                (json!({"content":"ok"}), "stop")
            };
        let data = json!({"choices":[{"index":0,"delta":delta,"finish_reason":finish}]});
        Sse::new(stream::iter([
            Ok(SseEvent::default().data(data.to_string())),
            Ok(SseEvent::default().data("[DONE]")),
        ]))
    }

    let seen = Requests::default();
    let model_requests = Requests::default();
    let server = Router::new()
        .route("/mcp", post(mcp))
        .with_state(seen.clone())
        .route("/v1/chat/completions", post(model))
        .with_state(model_requests.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        axum::serve(listener, server).await.unwrap();
    });
    let profile = tempdir().unwrap();
    let chat = tempdir().unwrap();
    let config = Config {
        kind: Default::default(),
        commandcode_env_zdr: None,
        cliproxyapi: None,
        base_url: format!("{url}/v1"),
        model: "fixture".into(),
        api_key: String::new(),
    };
    connector::save(
        profile.path(),
        &format!("{url}/mcp"),
        "fixture-principal-one",
        false,
    )
    .unwrap();
    std::fs::write(profile.path().join("SOUL.md"), "Initial fixture persona").unwrap();
    let (events, _receiver) = async_channel::unbounded();
    let mut external_count = 0;
    for (prompt, selection) in [
        ("external", "external"),
        ("rotated", "external"),
        ("off", "off"),
        ("notes", "notes"),
    ] {
        let mut session = Session::open_for_profile(chat.path(), None, profile.path()).unwrap();
        if prompt == "rotated" {
            std::fs::write(profile.path().join("SOUL.md"), "New fixture persona").unwrap();
            connector::save(
                profile.path(),
                &format!("{url}/mcp"),
                "fixture-principal-two",
                false,
            )
            .unwrap();
        }
        if selection == "notes" {
            assert!(session.writer().clear_prompt_snapshots().unwrap());
        }
        let patch = json!({"external_memory_connector":true, "memory_provider":selection, "approval_mode":"off"});
        ProfileSettings::update(profile.path(), patch.as_object().unwrap()).unwrap();
        session
            .turn(
                config.clone(),
                prompt.into(),
                events.clone(),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(
            session.history().turns.last().unwrap().status,
            Status::Complete
        );
        let requests = seen.lock().unwrap();
        if selection == "external" {
            assert_eq!(
                requests
                    .iter()
                    .filter(|r| r["method"] == "tools/call")
                    .count(),
                1
            );
            external_count = requests.len();
        } else {
            assert_eq!(
                requests.len(),
                external_count,
                "deselected memory server was contacted"
            );
        }
    }
    let requests = model_requests.lock().unwrap();
    assert_eq!(requests.len(), 7);
    for body in &requests[..6] {
        assert_eq!(body["messages"][0], requests[0]["messages"][0]);
        assert_eq!(body["tools"], requests[0]["tools"]);
    }
    assert!(
        requests[6]["messages"][0]["content"]
            .as_str()
            .unwrap()
            .contains("New fixture persona")
    );
    assert_ne!(requests[6]["tools"], requests[0]["tools"]);
    server.abort();
}

#[tokio::test]
async fn a_chat_turn_continues_when_its_mcp_server_is_unavailable() {
    async fn model(
        State(requests): State<Requests>,
        Json(body): Json<Value>,
    ) -> Sse<impl futures_util::Stream<Item = Result<SseEvent, Infallible>>> {
        requests.lock().unwrap().push(body);
        let reply =
            json!({"choices":[{"index":0,"delta":{"content":"Hello"},"finish_reason":"stop"}]});
        Sse::new(stream::iter([Ok(
            SseEvent::default().data(reply.to_string())
        )]))
    }

    let requests = Requests::default();
    let server = Router::new()
        .route("/v1/chat/completions", post(model))
        .route(
            "/mcp",
            post(|| async { axum::http::StatusCode::SERVICE_UNAVAILABLE }),
        )
        .with_state(requests.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        axum::serve(listener, server).await.unwrap();
    });
    let profile = tempdir().unwrap();
    let dir = tempdir().unwrap();
    mercury_engine::connector::save(profile.path(), &format!("{origin}/mcp"), "", false).unwrap();
    let mut session = Session::open_for_profile(dir.path(), None, profile.path()).unwrap();
    let config = Config {
        kind: Default::default(),
        commandcode_env_zdr: None,
        cliproxyapi: None,
        base_url: format!("{origin}/v1"),
        model: "fixture".into(),
        api_key: String::new(),
    };
    let (events, received) = async_channel::unbounded();
    session
        .turn(config, "Hello".into(), events, CancellationToken::new())
        .await
        .unwrap();

    assert_eq!(
        session.history().turns.last().unwrap().status,
        Status::Complete
    );
    assert_eq!(requests.lock().unwrap().len(), 1);
    let warnings: Vec<_> = std::iter::from_fn(|| received.try_recv().ok())
        .filter_map(|event| match event {
            Event::Warning(message) => Some(message),
            _ => None,
        })
        .collect();
    assert_eq!(
        warnings,
        ["The profile MCP server is unavailable for this turn."]
    );
    server.abort();
}

#[tokio::test]
async fn plugin_prompt_and_context_contributions_follow_the_session_snapshot_and_live_owner() {
    use mercury_engine::native_memory::{MemoryQuery, MemoryRequest, MemorySelection, MemoryTool};
    use mercury_engine::plugins::{self, CatalogEntry, Installed, PluginProvenance, PluginSource};
    use mercury_engine::settings::ProfileSettings;
    use std::path::Path;
    use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};

    if plugins::python_host().is_none() {
        return; // This integration also runs against the packaged host in the workspace build.
    }
    fn install(root: &Path, revision: u64, tag: &str) {
        let checkout = root.join("plugins/contributor");
        std::fs::create_dir_all(&checkout).unwrap();
        std::fs::write(
            checkout.join("plugin.yaml"),
            "name: contributor\nversion: 1.0.0\n",
        )
        .unwrap();
        std::fs::write(
            checkout.join("__init__.py"),
            format!(
                r#"
import asyncio
import os
from pathlib import Path

data = Path(os.environ["PLUGIN_DATA"])

class Reference:
    prefix = "guide"
    async def expand(self, target):
        if target == "hold":
            (data / "reference-entered").write_text("entered")
            while not (data / "reference-release").exists():
                await asyncio.sleep(0.01)
            return "revoked-reference-output"
        return "doc-{tag}:" + target

def excess_section(context):
    (data / "excess-section-called").write_text("called")
    return "section past the budget"

def register(ctx):
    ctx.register_context_reference(Reference())
    if "{tag}" == "bounded":
        ctx.register_system_prompt_section("first", "x" * 4000)
        ctx.register_system_prompt_section("second", "y" * 4000)
        ctx.register_system_prompt_section("third", excess_section)
    else:
        ctx.register_system_prompt_section("profile-rules", "{tag}-frozen-section")
"#
            ),
        )
        .unwrap();
        let source = PluginSource::from_catalog(&CatalogEntry {
            repo: "https://example.test/fixtures/contributor".into(),
            sha: format!("{revision:040x}"),
            ..Default::default()
        })
        .unwrap();
        let generation = format!("generation-{revision:016x}");
        let packages = root
            .join("plugin-data/contributor/python-package-generations")
            .join(&generation);
        std::fs::create_dir_all(&packages).unwrap();
        let installed = Installed {
            name: "contributor".into(),
            sha: source.commit.clone(),
            enabled: true,
            revision,
            servers: vec!["python".into()],
            python_package_generation: Some(generation),
            provenance: Some(
                PluginProvenance::capture(source, &checkout, &[], Some(&packages)).unwrap(),
            ),
            ..Default::default()
        };
        std::fs::write(
            root.join("plugins/installed.json"),
            serde_json::to_vec(&[installed]).unwrap(),
        )
        .unwrap();
    }

    async fn record(State(requests): State<Requests>, Json(body): Json<Value>) -> Response {
        requests.lock().unwrap().push(body);
        model_reply(json!({"content":"ready"}), "stop")
    }
    #[derive(Default)]
    struct MemoryProbe(AtomicUsize);
    impl MemoryQuery for MemoryProbe {
        fn tools(&self) -> Vec<MemoryTool> {
            vec![]
        }
        fn invoke(&self, _: MemoryRequest, _: &Config) -> anyhow::Result<MemorySelection> {
            anyhow::bail!("fixture did not request memory tools")
        }
        fn context_notice(&self, _: &str, _: &Config) -> anyhow::Result<Option<String>> {
            self.0.fetch_add(1, SeqCst);
            Ok(None)
        }
    }
    let profile = tempdir().unwrap();
    let requests = Requests::default();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base_url = format!("http://{}/v1", listener.local_addr().unwrap());
    let router = Router::new()
        .route("/v1/chat/completions", post(record))
        .with_state(requests.clone());
    let server = tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    let config = Config {
        base_url,
        model: "contribution-fixture".into(),
        api_key: String::new(),
        kind: Default::default(),
        commandcode_env_zdr: None,
        cliproxyapi: None,
    };
    let (events, _messages) = async_channel::unbounded::<Event>();
    let assert_model = |index: usize, prompt: &str, context: Option<&str>| {
        let requests = requests.lock().unwrap();
        let request = &requests[index];
        assert!(
            request["messages"][0]["content"]
                .as_str()
                .unwrap()
                .contains(prompt)
        );
        if let Some(context) = context {
            assert!(request["messages"].to_string().contains(context));
        }
    };

    install(profile.path(), 1, "first");
    let path = profile.path().join("first-chat");
    let mut first = Session::open_for_profile(&path, Some(profile.path()), profile.path()).unwrap();
    let memory = Arc::new(MemoryProbe::default());
    first.set_native_memory(true, Some(memory.clone()));
    first
        .turn(
            config.clone(),
            "Start a chat".into(),
            events.clone(),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_model(0, "first-frozen-section", None);
    assert_eq!(memory.0.load(SeqCst), 1);
    first.set_native_memory(true, Some(memory.clone()));
    first
        .turn(
            config.clone(),
            "Read @guide:one and @guide:also".into(),
            events.clone(),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_model(1, "first-frozen-section", Some("doc-first:one"));
    assert!(first.history().turns[1].context.contains("doc-first:also"));
    assert_eq!(
        memory.0.load(SeqCst),
        1,
        "an explicit plugin reference excludes automatic recall"
    );

    install(profile.path(), 2, "second");
    first
        .turn(
            config.clone(),
            "Read @guide:two".into(),
            events.clone(),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_model(2, "first-frozen-section", None);
    assert!(!first.history().turns[2].context.contains("doc-second:two"));

    let path = profile.path().join("second-chat");
    let mut second =
        Session::open_for_profile(&path, Some(profile.path()), profile.path()).unwrap();
    second
        .turn(
            config.clone(),
            "Read @guide:three".into(),
            events.clone(),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_model(3, "second-frozen-section", Some("doc-second:three"));

    let path = profile.path().join("restricted-chat");
    let mut restricted =
        Session::open_for_profile(&path, Some(profile.path()), profile.path()).unwrap();
    restricted
        .run_controlled_turn(
            config.clone(),
            Default::default(),
            "Read @guide:restricted".into(),
            vec![],
            events.clone(),
            CancellationToken::new(),
            mercury_engine::TurnControls {
                restricted: true,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert!(
        !requests.lock().unwrap()[4]["messages"]
            .to_string()
            .contains("second-frozen-section")
    );
    assert!(
        !restricted.history().turns[0]
            .context
            .contains("doc-second:restricted")
    );

    let data = profile.path().join("plugin-data/contributor");
    let revoke = async {
        while !data.join("reference-entered").exists() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        ProfileSettings::update(
            profile.path(),
            json!({"mcp_tools":false}).as_object().unwrap(),
        )
        .unwrap();
        std::fs::write(data.join("reference-release"), "release").unwrap();
    };
    let (turn, ()) = tokio::time::timeout(Duration::from_secs(8), async {
        tokio::join!(
            second.turn(
                config.clone(),
                "Read @guide:hold".into(),
                events.clone(),
                CancellationToken::new()
            ),
            revoke,
        )
    })
    .await
    .unwrap();
    turn.unwrap();
    assert_model(5, "second-frozen-section", None);
    assert!(
        !second.history().turns[1]
            .context
            .contains("revoked-reference-output")
    );
    ProfileSettings::update(
        profile.path(),
        json!({"mcp_tools":true}).as_object().unwrap(),
    )
    .unwrap();

    plugins::set_enabled(profile.path(), "contributor", false).unwrap();
    second
        .turn(
            config.clone(),
            "Read @guide:four".into(),
            events.clone(),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_model(6, "second-frozen-section", None);
    assert!(
        !second.history().turns[2]
            .context
            .contains("doc-second:four")
    );

    install(profile.path(), 3, "bounded");
    let path = profile.path().join("bounded-chat");
    let mut bounded =
        Session::open_for_profile(&path, Some(profile.path()), profile.path()).unwrap();
    bounded
        .turn(
            config,
            "Start a chat".into(),
            events,
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_model(
        7,
        &format!("{}\n\n{}", "x".repeat(4000), "y".repeat(3998)),
        None,
    );
    assert!(!data.join("excess-section-called").exists());
    server.abort();
}

async fn fake_model(
    State(requests): State<Requests>,
    Json(body): Json<Value>,
) -> Sse<impl futures_util::Stream<Item = Result<SseEvent, Infallible>>> {
    let mut requests = requests.lock().unwrap();
    let prior = body["messages"].as_array().unwrap().last().unwrap();
    let mut chunks = Vec::new();
    if prior["role"] == "tool" {
        assert_eq!(prior["tool_call_id"], "clock-1");
        let payload: Value = serde_json::from_str(prior["content"].as_str().unwrap()).unwrap();
        let output = payload
            .get("utc")
            .or(payload.get("error"))
            .unwrap()
            .as_str()
            .unwrap();
        for text in ["Clock result: ", output] {
            chunks.push(
                json!({"choices":[{"index":0,"delta":{"content":text},"finish_reason":null}]}),
            );
        }
        chunks.push(json!({"choices":[{"index":0,"delta":{},"finish_reason":"stop"}]}));
    } else {
        let tools = body["tools"].as_array().unwrap();
        assert!(
            tools
                .iter()
                .any(|tool| tool["function"]["name"] == "get_current_time")
        );
        chunks.push(json!({"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"clock-1","type":"function","function":{"name":"get_current_","arguments":"{"}}]},"finish_reason":null}]}));
        chunks.push(json!({"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"function":{"name":"time","arguments":"}"}}]},"finish_reason":"tool_calls"}]}));
    }
    requests.push(body);
    let events = chunks
        .into_iter()
        .map(|data| Ok(SseEvent::default().data(data.to_string())))
        .chain(std::iter::once(Ok(SseEvent::default().data("[DONE]"))));
    Sse::new(stream::iter(events))
}

async fn setup() -> (Config, Requests) {
    setup_with(post(fake_model)).await
}

async fn setup_with(model: axum::routing::MethodRouter<Requests>) -> (Config, Requests) {
    let seen = Requests::default();
    let server = Router::new()
        .route("/v1/chat/completions", model)
        .with_state(seen.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base_url = format!("http://{}/v1", listener.local_addr().unwrap());
    tokio::spawn(async move {
        axum::serve(listener, server).await.unwrap();
    });
    (
        Config {
            kind: Default::default(),
            commandcode_env_zdr: None,
            cliproxyapi: None,
            base_url,
            api_key: String::new(),
            model: "turn-test".into(),
        },
        seen,
    )
}

#[tokio::test]
async fn approval_streams_real_clock_returns_result_and_reopens() {
    let (config, seen) = setup().await;
    let dir = tempdir().unwrap();
    let timeout_s = 90;
    mercury_engine::settings::ProfileSettings::update(
        dir.path(),
        json!({"approval_mode":"manual","approval_timeout":timeout_s})
            .as_object()
            .unwrap(),
    )
    .unwrap();
    let deadline = || chrono::Utc::now().timestamp_millis() + timeout_s * 1000;
    let earliest = deadline();
    let mut session = Session::open(dir.path()).unwrap();
    assert!(Session::open(dir.path()).is_err());
    let (tx, rx) = async_channel::unbounded();
    let task = tokio::spawn(async move {
        session
            .turn(
                config,
                "Read the UTC clock.".into(),
                tx,
                CancellationToken::new(),
            )
            .await
            .unwrap();
        session
    });
    let mut streamed = String::new();
    let mut pieces = 0;
    while let Ok(event) = rx.recv().await {
        match event {
            Event::Approval {
                call,
                answer,
                deadline: until,
                expires_ms,
                ..
            } => {
                assert!(until > tokio::time::Instant::now());
                assert!((earliest..=deadline()).contains(&expires_ms));
                assert_eq!(call.name, "get_current_time");
                assert_eq!(seen.lock().unwrap().len(), 1);
                answer.send(true).await.unwrap();
            }
            Event::Text(chunk) => {
                pieces += 1;
                streamed.push_str(&chunk);
            }
            _ => {}
        }
    }
    let session = task.await.unwrap();
    let saved = session.history().clone();
    let turn = &saved.turns[0];
    assert_eq!(turn.status, Status::Complete);
    assert_eq!(seen.lock().unwrap().len(), 2);
    assert_eq!(pieces, 2);
    let Entry::Tool {
        approved: true,
        result,
        ..
    } = &turn.entries[1]
    else {
        panic!("expected approved tool result")
    };
    let payload: Value = serde_json::from_str(result).unwrap();
    let utc = payload["utc"].as_str().unwrap();
    assert!(chrono::DateTime::parse_from_rfc3339(utc).is_ok());
    assert_eq!(streamed, format!("Clock result: {utc}"));
    drop(session);
    let restored = Session::open(dir.path()).unwrap();
    assert_eq!(restored.history(), &saved);
}

#[tokio::test]
async fn denied_tool_sends_denial_and_never_returns_time() {
    let (config, _) = setup().await;
    let dir = tempdir().unwrap();
    manual(dir.path());
    let mut session = Session::open(dir.path()).unwrap();
    let (tx, rx) = async_channel::unbounded();
    let task = tokio::spawn(async move {
        session
            .turn(config, "Time?".into(), tx, CancellationToken::new())
            .await
            .unwrap();
        session
    });
    while let Ok(event) = rx.recv().await {
        if let Event::Approval { answer, .. } = event {
            answer.send(false).await.unwrap();
        }
    }
    let session = task.await.unwrap();
    let turn = &session.history().turns[0];
    assert_eq!(turn.status, Status::Complete);
    assert!(
        matches!(&turn.entries[1], Entry::Tool { approved:false, result, .. } if result.contains("denied") && !result.contains("\"utc\""))
    );
}

#[tokio::test]
async fn three_denials_add_only_a_request_local_hint_and_keep_each_approval() {
    async fn model(State(requests): State<Requests>, Json(body): Json<Value>) -> Response {
        let mut requests = requests.lock().unwrap();
        let round = requests.len();
        requests.push(body);
        if round < 3 {
            model_reply(
                json!({"tool_calls":[{"index":0,"id":format!("attempt-{round}"),"type":"function","function":{"name":"get_current_time","arguments":"{}"}}]}),
                "tool_calls",
            )
        } else {
            model_reply(json!({"content":"I will stop."}), "stop")
        }
    }

    let (config, seen) = setup_with(post(model)).await;
    let dir = tempdir().unwrap();
    manual(dir.path());
    let mut session = Session::open(dir.path()).unwrap();
    let (tx, rx) = async_channel::unbounded();
    let task = tokio::spawn(async move {
        session
            .turn(
                config.clone(),
                "Time?".into(),
                tx.clone(),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        session
            .turn(config, "New topic".into(), tx, CancellationToken::new())
            .await
            .unwrap();
        session
    });
    let mut approvals = 0;
    while let Ok(event) = rx.recv().await {
        if let Event::Approval { answer, .. } = event {
            approvals += 1;
            answer.send(false).await.unwrap();
        }
    }
    let session = task.await.unwrap();
    assert_eq!(approvals, 3);
    let marker = "repeated the same failed tool request";
    let requests = seen.lock().unwrap();
    assert_eq!(requests.len(), 5);
    for (round, request) in requests.iter().enumerate() {
        assert_eq!(
            request["messages"][0]["content"]
                .as_str()
                .unwrap()
                .contains(marker),
            round == 3
        );
    }
    assert!(
        !serde_json::to_string(session.history())
            .unwrap()
            .contains(marker)
    );
}

#[tokio::test]
async fn a_clock_revoked_while_approval_is_pending_stays_advertised_but_never_runs() {
    let (config, seen) = setup().await;
    let dir = tempdir().unwrap();
    manual(dir.path());
    let mut session = Session::open(dir.path()).unwrap();
    let (tx, rx) = async_channel::unbounded();
    let task = tokio::spawn(async move {
        session
            .turn(config, "Time?".into(), tx, CancellationToken::new())
            .await
            .unwrap();
        session
    });
    while let Ok(event) = rx.recv().await {
        if let Event::Approval { answer, .. } = event {
            mercury_engine::settings::ProfileSettings::update(
                dir.path(),
                json!({"clock_tools":false}).as_object().unwrap(),
            )
            .unwrap();
            answer.send(true).await.unwrap();
        }
    }
    let session = task.await.unwrap();
    let turn = &session.history().turns[0];
    assert_eq!(turn.status, Status::Complete);
    assert!(
        matches!(&turn.entries[1], Entry::Tool { approved:false, result, .. }
        if result.contains("unavailable") && !result.contains("\"utc\""))
    );
    let requests = seen.lock().unwrap();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0]["tools"], requests[1]["tools"]);
}

#[tokio::test]
async fn cancelling_at_approval_never_executes_or_resends_tool() {
    let (config, seen) = setup().await;
    let dir = tempdir().unwrap();
    manual(dir.path());
    let mut session = Session::open(dir.path()).unwrap();
    let (tx, rx) = async_channel::unbounded();
    let cancel = CancellationToken::new();
    let stop = cancel.clone();
    let task = tokio::spawn(async move {
        session
            .turn(config, "Time?".into(), tx, cancel)
            .await
            .unwrap();
    });
    while let Ok(event) = rx.recv().await {
        if let Event::Approval { answer, .. } = event {
            stop.cancel();
            answer.close();
        }
    }
    task.await.unwrap();
    let restored = Session::open(dir.path()).unwrap();
    let turn = &restored.history().turns[0];
    assert_eq!(turn.status, Status::Interrupted);
    assert!(!turn.entries.iter().any(|e| matches!(e, Entry::Tool { .. })));
    assert_eq!(seen.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn profile_memory_write_is_reviewed_and_context_is_frozen_until_reopen() {
    async fn memory_model(
        State(seen): State<Requests>,
        Json(body): Json<Value>,
    ) -> Sse<impl futures_util::Stream<Item = Result<SseEvent, Infallible>>> {
        let mut requests = seen.lock().unwrap();
        let i = requests.len();
        assert!(
            body["tools"]
                .as_array()
                .unwrap()
                .iter()
                .any(|t| t["function"]["name"] == "memory")
        );
        requests.push(body);
        let delta = if i == 0 {
            json!({"tool_calls":[{"index":0,"id":"mem-1","type":"function","function":{"name":"memory","arguments":r#"{"target":"user","action":"add","content":"Synthetic fixture prefers blue."}"#}}]})
        } else {
            json!({"content":"ok"})
        };
        let chunks = [
            json!({"choices":[{"index":0,"delta":delta,"finish_reason":null}]}),
            json!({"choices":[{"index":0,"delta":{},"finish_reason":if i==0 {"tool_calls"} else {"stop"}}]}),
        ];
        Sse::new(stream::iter(
            chunks
                .into_iter()
                .map(|j| Ok(SseEvent::default().data(j.to_string())))
                .chain(std::iter::once(Ok(SseEvent::default().data("[DONE]")))),
        ))
    }
    let requests = Requests::default();
    let router = Router::new()
        .route("/v1/chat/completions", post(memory_model))
        .with_state(requests.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let config = Config {
        kind: Default::default(),
        commandcode_env_zdr: None,
        cliproxyapi: None,
        base_url: format!("http://{}/v1", listener.local_addr().unwrap()),
        model: "fixture".into(),
        api_key: String::new(),
    };
    tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    let profile = tempdir().unwrap();
    let first = tempdir().unwrap();
    let second = tempdir().unwrap();
    let mut session = Session::open_for_profile(first.path(), None, profile.path()).unwrap();
    let (tx, rx) = async_channel::unbounded();
    let model = config.clone();
    let task = tokio::spawn(async move {
        session
            .turn(
                model,
                "Save my preference".into(),
                tx,
                CancellationToken::new(),
            )
            .await
            .unwrap();
        session
    });
    let mut approved = false;
    while let Ok(event) = rx.recv().await {
        if let Event::Approval { call, answer, .. } = event {
            assert_eq!(call.name, "memory");
            let review: Value = serde_json::from_str(&call.arguments).unwrap();
            assert_eq!(review["target"], "user");
            assert!(
                review["operations"]
                    .to_string()
                    .contains("Synthetic fixture prefers blue.")
            );
            assert!(!profile.path().join("memories/USER.md").exists());
            approved = true;
            answer.send(true).await.unwrap();
        }
    }
    assert!(approved);
    let session = task.await.unwrap();
    assert_eq!(session.history().turns[0].status, Status::Complete);
    let mut changes = serde_json::Map::new();
    changes.insert("skill_tools".into(), serde_json::json!(false));
    mercury_engine::settings::ProfileSettings::update(profile.path(), &changes).unwrap();
    let mut reopened = Session::open_for_profile(second.path(), None, profile.path()).unwrap();
    let (tx, _rx) = async_channel::unbounded();
    reopened
        .turn(
            config,
            "Recall my preference".into(),
            tx,
            CancellationToken::new(),
        )
        .await
        .unwrap();
    let req = requests.lock().unwrap();
    assert_eq!(req.len(), 3);
    assert!(
        !req[1]["messages"][0]["content"]
            .as_str()
            .unwrap()
            .contains("Synthetic fixture prefers blue.")
    );
    assert!(
        !req[2]["messages"][0]["content"]
            .as_str()
            .unwrap()
            .contains("Synthetic fixture prefers blue.")
    );
    assert!(
        req[2]["messages"][1]["content"]
            .as_str()
            .unwrap()
            .contains("Synthetic fixture prefers blue.")
    );
    for (request, skills_enabled) in [(&req[0], true), (&req[1], true), (&req[2], false)] {
        let tools = request["tools"].as_array().unwrap();
        let description = tools
            .iter()
            .find(|tool| tool["function"]["name"] == "memory")
            .expect("memory remains available")["function"]["description"]
            .as_str()
            .expect("memory has a description");

        // Managed skills (#125) offer skill_manage on attended native turns; the memory guidance
        // names it exactly when it is offered.
        let manages_skills = tools
            .iter()
            .any(|tool| tool["function"]["name"] == "skill_manage");
        assert_eq!(
            description.matches("skill_manage").count(),
            usize::from(manages_skills)
        );
        assert!(!description.contains("session_search"));
        let expected_hint_count = if skills_enabled { 1 } else { 0 };
        for hint in ["skills_list", "skill_view"] {
            let tool_is_available = tools.iter().any(|tool| tool["function"]["name"] == hint);
            assert_eq!(
                tool_is_available, skills_enabled,
                "unexpected availability for {hint}"
            );
            assert_eq!(
                description.matches(hint).count(),
                expected_hint_count,
                "memory guidance should mention {hint} exactly when the tool is available"
            );
        }
    }
}

/// These tests exercise the approval prompt, so they pin the Manual mode.
fn manual(dir: &std::path::Path) {
    let mut changes = serde_json::Map::new();
    changes.insert("approval_mode".into(), serde_json::json!("manual"));
    mercury_engine::settings::ProfileSettings::update(dir, &changes).unwrap();
}

/// A group round as the desktop runs it: one transcript, each member's turn in
/// its own profile. The second bot sees the first's reply and its own persona.
#[tokio::test]
async fn group_round_runs_each_member_in_its_profile_over_one_transcript() {
    async fn echo(
        State(requests): State<Requests>,
        Json(body): Json<Value>,
    ) -> Sse<impl futures_util::Stream<Item = Result<SseEvent, Infallible>>> {
        let system = body["messages"][0]["content"].as_str().unwrap().to_owned();
        let who = if system.contains("You are Ada") {
            "Ada"
        } else if system.contains("You are Grace") {
            "Grace"
        } else {
            "nobody"
        };
        requests.lock().unwrap().push(body);
        let chunks = [
            json!({"choices":[{"index":0,"delta":{"content":format!("{who} here")},"finish_reason":null}]}),
            json!({"choices":[{"index":0,"delta":{},"finish_reason":"stop"}]}),
        ];
        Sse::new(stream::iter(
            chunks
                .into_iter()
                .map(|d| Ok(SseEvent::default().data(d.to_string())))
                .chain(std::iter::once(Ok(SseEvent::default().data("[DONE]")))),
        ))
    }
    let seen = Requests::default();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base_url = format!("http://{}/v1", listener.local_addr().unwrap());
    let app = Router::new()
        .route("/v1/chat/completions", post(echo))
        .with_state(seen.clone());
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    let config = Config {
        kind: Default::default(),
        commandcode_env_zdr: None,
        cliproxyapi: None,
        base_url,
        api_key: String::new(),
        model: "group".into(),
    };
    let root = tempdir().unwrap();
    let chat = root.path().join("chat");
    std::fs::create_dir_all(&chat).unwrap();
    for (bot, soul) in [
        ("ada", "You are Ada, terse."),
        ("grace", "You are Grace, kind."),
    ] {
        let profile = root.path().join("profiles").join(bot);
        std::fs::create_dir_all(&profile).unwrap();
        std::fs::write(profile.join("SOUL.md"), soul).unwrap();
    }
    for (bot, prompt) in [("ada", "Review this plan"), ("grace", "@Grace — your turn")] {
        let mut session =
            Session::open_for_profile(&chat, None, &root.path().join("profiles").join(bot))
                .unwrap();
        let (tx, rx) = async_channel::unbounded();
        let config = config.clone();
        let run = tokio::spawn(async move {
            session
                .turn(config, prompt.into(), tx, CancellationToken::new())
                .await
                .unwrap();
            session
        });
        while rx.recv().await.is_ok() {}
        let session = run.await.unwrap();
        assert_eq!(
            session.history().turns.last().unwrap().status,
            Status::Complete
        );
        drop(session);
    }
    let history = Session::open(&chat).unwrap().history().clone();
    let replies: Vec<_> = history
        .turns
        .iter()
        .map(|t| match &t.entries[0] {
            Entry::Assistant { text, .. } => text.clone(),
            _ => String::new(),
        })
        .collect();
    assert_eq!(
        replies,
        ["Ada here", "Grace here"],
        "each member answered in its own persona"
    );
    let second = &seen.lock().unwrap()[1];
    assert!(
        second["messages"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["content"] == "Ada here"),
        "Grace sees Ada's reply"
    );
}

/// The endpoint reports no window and refuses long requests, as local model servers do.
#[tokio::test]
async fn a_chat_that_outgrows_the_model_is_compressed_and_goes_on() {
    use axum::response::IntoResponse;
    async fn model(
        State(requests): State<Requests>,
        Json(body): Json<Value>,
    ) -> axum::response::Response {
        let size = body["messages"].to_string().len();
        requests.lock().unwrap().push(body.clone());
        if size > 60_000 {
            return (axum::http::StatusCode::BAD_REQUEST, Json(json!({"error":{"message":"This model's maximum context length is 15000 tokens"}}))).into_response();
        }
        let summary = body["messages"][0]["content"]
            .as_str()
            .unwrap()
            .starts_with("You compress");
        let reply = if summary {
            "The code word is heron."
        } else {
            "ok"
        };
        let events = [
            json!({"choices":[{"index":0,"delta":{"content":reply},"finish_reason":"stop"}]})
                .to_string(),
            "[DONE]".into(),
        ];
        Sse::new(futures_util::stream::iter(
            events.map(|data| Ok::<_, Infallible>(SseEvent::default().data(data))),
        ))
        .into_response()
    }
    let seen = Requests::default();
    let app = Router::new()
        .route("/v1/chat/completions", post(model))
        .with_state(seen.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let config = Config {
        kind: Default::default(),
        commandcode_env_zdr: None,
        cliproxyapi: None,
        base_url: format!("http://{}/v1", listener.local_addr().unwrap()),
        model: "small-local-model".into(),
        api_key: String::new(),
    };
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let dir = tempdir().unwrap();
    let mut session = Session::open(dir.path()).unwrap();
    for n in 0..8 {
        if n == 1 {
            std::fs::write(
                dir.path().join("SOUL.md"),
                "Edited during ongoing conversation",
            )
            .unwrap();
        }
        let (tx, rx) = async_channel::unbounded();
        let prompt = format!("message {n} the code word is heron {}", "x".repeat(12_000));
        session
            .turn(config.clone(), prompt, tx, CancellationToken::new())
            .await
            .unwrap();
        drop(rx);
        let turn = session.history().turns.last().unwrap();
        assert_eq!(turn.status, Status::Complete, "message {n}");
    }
    assert_eq!(session.history().turns.len(), 8, "the transcript is kept");
    let seen = seen.lock().unwrap();
    let last = seen.last().unwrap()["messages"].to_string();
    assert!(last.contains("The code word is heron.") && !last.contains("message 0"));
    assert_eq!(seen[0]["messages"][0], seen.last().unwrap()["messages"][0]);
    assert_eq!(seen[0]["tools"], seen.last().unwrap()["tools"]);
    drop(seen);
    drop(session);
    // The summary is part of the saved conversation.
    let reopened = Session::open(dir.path()).unwrap();
    assert!(reopened.history().active_summary().is_some());
}

#[tokio::test]
async fn provider_fallback_uses_the_same_prompt_and_ordered_tools() {
    async fn model(State(requests): State<Requests>, Json(body): Json<Value>) -> Response {
        let primary = body["model"] == "primary";
        requests.lock().unwrap().push(body);
        if primary {
            return (axum::http::StatusCode::SERVICE_UNAVAILABLE, "Unavailable").into_response();
        }
        model_reply(json!({"content":"Finished on fallback"}), "stop")
    }
    let dir = tempdir().unwrap();
    mercury_engine::settings::ProfileSettings::update(
        dir.path(),
        json!({
            "fallback_providers":[{"provider":"chat","model":"secondary"}],
        })
        .as_object()
        .unwrap(),
    )
    .unwrap();
    let seen = Requests::default();
    let app = Router::new()
        .route("/v1/chat/completions", post(model))
        .with_state(seen.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let config = Config {
        kind: Default::default(),
        commandcode_env_zdr: None,
        cliproxyapi: None,
        model: "primary".into(),
        api_key: String::new(),
        base_url: format!("http://{}/v1", listener.local_addr().unwrap()),
    };
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    let (tx, _rx) = async_channel::unbounded();
    let mut session = Session::open(dir.path()).unwrap();
    session
        .turn(
            config,
            "Keep the prompt on fallback".into(),
            tx,
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(session.history().turns[0].status, Status::Complete);
    assert_eq!(session.history().turns[0].model, "secondary");
    let requests = seen.lock().unwrap();
    assert_eq!(requests.len(), 3);
    assert_eq!(requests[0]["model"], "primary");
    assert_eq!(requests[1], requests[0]);
    assert_eq!(requests[2]["model"], "secondary");
    assert_eq!(requests[0]["messages"], requests[2]["messages"]);
    assert_eq!(requests[0]["tools"], requests[2]["tools"]);
    server.abort();
}

#[tokio::test]
async fn truncated_sse_preserves_visible_text_without_replaying_or_running_an_unfinished_call() {
    async fn model(State(seen): State<Requests>, Json(body): Json<Value>) -> Response {
        seen.lock().unwrap().push(body);
        let visible = json!({"choices":[{"index":0,"delta":{"content":"visible once"},"finish_reason":null}]});
        let partial = json!({"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"partial","type":"function","function":{"name":"write_file","arguments":"{\"path\":\"note\""}}]},"finish_reason":null}]});
        (
            [(axum::http::header::CONTENT_TYPE, "text/event-stream")],
            format!("data: {visible}\n\ndata: {partial}\n\ndata: {{\"choices\":"),
        )
            .into_response()
    }
    let (mut config, seen) = setup_with(post(model)).await;
    config.api_key = "synthetic-private-token".into();
    let profile = tempdir().unwrap();
    let mut session = Session::open(profile.path()).unwrap();
    let (events, rx) = async_channel::unbounded();
    session
        .turn(
            config,
            "Only show the result once".into(),
            events,
            CancellationToken::new(),
        )
        .await
        .unwrap();
    let mut visible = String::new();
    while let Ok(event) = rx.try_recv() {
        match event {
            Event::Text(part) => visible.push_str(&part),
            Event::Approval { .. } => panic!("unfinished tool call reached approval"),
            Event::Warning(text) => assert!(!text.contains("synthetic-private-token")),
            _ => {}
        }
    }
    assert_eq!(visible, "visible once");
    assert!(
        matches!(&session.history().turns[0].status,Status::Failed(msg) if !msg.contains("synthetic-private-token"))
    );
    assert_eq!(seen.lock().unwrap().len(), 1);
    assert!(!session.workspace_root().join("note").exists());
}

#[tokio::test]
async fn late_provider_failure_never_replays_a_streamed_answer_on_a_fallback() {
    async fn model(State(seen): State<Requests>, Json(body): Json<Value>) -> Response {
        let primary = body["model"] == "primary";
        seen.lock().unwrap().push(body);
        if primary {
            model_reply(json!({"content":"Already shown."}), "error")
        } else {
            model_reply(json!({"content":"Duplicate answer."}), "stop")
        }
    }
    let dir = tempdir().unwrap();
    let settings = json!({"fallback_providers":[{"provider":"chat","model":"secondary"}]});
    mercury_engine::settings::ProfileSettings::update(dir.path(), settings.as_object().unwrap())
        .unwrap();
    let seen = Requests::default();
    let app = Router::new()
        .route("/v1/chat/completions", post(model))
        .with_state(seen.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let config = Config {
        model: "primary".into(),
        api_key: String::new(),
        base_url: format!("http://{}/v1", listener.local_addr().unwrap()),
        ..Default::default()
    };
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let (tx, rx) = async_channel::unbounded();
    let mut session = Session::open(dir.path()).unwrap();
    session
        .turn(config, "Show once".into(), tx, CancellationToken::new())
        .await
        .unwrap();
    let mut shown = String::new();
    while let Ok(event) = rx.try_recv() {
        if let Event::Text(part) = event {
            shown.push_str(&part);
        }
    }
    assert_eq!(shown, "Already shown.");
    assert!(matches!(
        session.history().turns[0].status,
        Status::Failed(_)
    ));
    assert_eq!(seen.lock().unwrap().len(), 1);
    server.abort();
}

#[tokio::test]
async fn a_channel_turn_does_not_delegate_past_its_limits() {
    let (config, seen) = delegating_server().await;
    let dir = tempdir().unwrap();
    let mut session = Session::open_channel(&dir.path().join("chat"), dir.path()).unwrap();
    let controls = mercury_engine::TurnControls {
        channel_tools: true,
        channel_policy: mercury_engine::ChannelTurnPolicy {
            prompt: Some("Authorized room instructions".into()),
            ..Default::default()
        },
        ..Default::default()
    };
    let (tx, _rx) = async_channel::unbounded();
    session
        .run_controlled_turn(
            config.clone(),
            Default::default(),
            "Split this work".into(),
            vec![],
            tx.clone(),
            CancellationToken::new(),
            controls,
        )
        .await
        .unwrap();
    session
        .run_controlled_turn(
            config,
            Default::default(),
            "Restricted channel message".into(),
            vec![],
            tx,
            CancellationToken::new(),
            Default::default(),
        )
        .await
        .unwrap();
    let requests = seen.lock().unwrap();
    assert_eq!(requests.len(), 2);
    assert!(
        requests.iter().all(|r| r["child"] == false
            && !r["tools"]
                .as_array()
                .unwrap()
                .iter()
                .any(|t| t == "delegate_task")),
        "{requests:?}"
    );
    assert!(
        requests[0]["system"]
            .as_str()
            .unwrap()
            .contains("Authorized room instructions")
    );
    assert_eq!(requests[0]["input"], "Split this work");
    assert!(
        !requests[1]["system"]
            .as_str()
            .unwrap()
            .contains("Authorized room instructions")
    );
    assert!(requests[1]["tools"].as_array().unwrap().is_empty());
}
