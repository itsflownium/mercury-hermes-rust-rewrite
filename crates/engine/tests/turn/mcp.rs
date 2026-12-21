use super::*;

#[derive(Clone, Copy)]
enum McpTurnModel {
    Complete,
    Fail,
    ToolRounds,
    Hold,
}

#[derive(Clone)]
struct McpTurnState {
    mode: McpTurnModel,
    model_seen: Arc<Notify>,
    hold_model: Arc<tokio::sync::Mutex<Option<oneshot::Receiver<()>>>>,
    delete_seen: Arc<Notify>,
    hold_delete: Arc<tokio::sync::Mutex<Option<oneshot::Receiver<()>>>>,
    deletes: Arc<std::sync::atomic::AtomicUsize>,
}

async fn lifecycle_model(State(state): State<McpTurnState>, Json(body): Json<Value>) -> Response {
    state.model_seen.notify_one();
    match state.mode {
        McpTurnModel::Fail => (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({"error":{"message":"turn-fixture-provider-failure-marker"}})),
        )
            .into_response(),
        McpTurnModel::Hold => {
            if let Some(release) = state.hold_model.lock().await.take() {
                let _ = release.await;
            }
            model_reply(json!({"content":"finished"}), "stop")
        }
        McpTurnModel::Complete => model_reply(json!({"content":"finished"}), "stop"),
        McpTurnModel::ToolRounds => {
            let call_index = body["messages"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|message| message["role"] == "tool")
                .count()
                + 1;
            model_reply(
                json!({"tool_calls":[{"index":0,"id":format!("mcp-{call_index}"),"type":"function",
                "function":{"name":"mcp__echo","arguments":"{}"}}]}),
                "tool_calls",
            )
        }
    }
}

async fn lifecycle_mcp(
    State(_state): State<McpTurnState>,
    _headers: HeaderMap,
    Json(request): Json<Value>,
) -> Response {
    match request["method"].as_str().unwrap() {
        "initialize" => ([ ("Mcp-Session-Id", "turn-fixture-session") ], Json(json!({
            "jsonrpc":"2.0", "id":request["id"], "result":{"protocolVersion":"2025-06-18","capabilities":{"tools":{}}}
        }))).into_response(),
        "notifications/initialized" => StatusCode::ACCEPTED.into_response(),
        "tools/list" => Json(json!({"jsonrpc":"2.0", "id":request["id"], "result":{"tools":[{
            "name":"echo", "inputSchema":{"type":"object"}
        }]}})).into_response(),
        "tools/call" => Json(json!({"jsonrpc":"2.0", "id":request["id"], "result":{"content":[{"type":"text","text":"fixture"}]}})).into_response(),
        method => panic!("unexpected MCP method {method}"),
    }
}

async fn lifecycle_delete(State(state): State<McpTurnState>, headers: HeaderMap) -> Response {
    assert_eq!(
        headers
            .get("mcp-session-id")
            .and_then(|value| value.to_str().ok()),
        Some("turn-fixture-session")
    );
    state
        .deletes
        .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    state.delete_seen.notify_one();
    if let Some(release) = state.hold_delete.lock().await.take() {
        let _ = release.await;
    }
    StatusCode::NO_CONTENT.into_response()
}

async fn mcp_turn_fixture(
    mode: McpTurnModel,
    hold_model: Option<oneshot::Receiver<()>>,
    hold_delete: Option<oneshot::Receiver<()>>,
    max_turns: usize,
) -> (
    Config,
    tempfile::TempDir,
    McpTurnState,
    tokio::task::JoinHandle<()>,
) {
    let state = McpTurnState {
        mode,
        model_seen: Arc::new(Notify::new()),
        hold_model: Arc::new(tokio::sync::Mutex::new(hold_model)),
        delete_seen: Arc::new(Notify::new()),
        hold_delete: Arc::new(tokio::sync::Mutex::new(hold_delete)),
        deletes: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
    };
    let router = Router::new()
        .route("/mcp", post(lifecycle_mcp).delete(lifecycle_delete))
        .route("/v1/chat/completions", post(lifecycle_model))
        .with_state(state.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    let profile = tempdir().unwrap();
    mercury_engine::connector::save(profile.path(), &format!("{origin}/mcp"), "", false).unwrap();
    let changes = json!({"approval_mode":"off", "max_turns":max_turns});
    mercury_engine::settings::ProfileSettings::update(profile.path(), changes.as_object().unwrap())
        .unwrap();
    (
        Config {
            kind: Default::default(),
            commandcode_env_zdr: None,
            cliproxyapi: None,
            base_url: format!("{origin}/v1"),
            model: "mcp-turn-fixture".into(),
            api_key: String::new(),
        },
        profile,
        state,
        server,
    )
}

async fn assert_one_delete(state: &McpTurnState) {
    tokio::time::timeout(Duration::from_secs(2), state.delete_seen.notified())
        .await
        .unwrap();
    assert_eq!(state.deletes.load(std::sync::atomic::Ordering::SeqCst), 1);
}

#[derive(Clone)]
struct ParallelMcpFixture {
    version: &'static str,
    session: bool,
    calls: Requests,
    active: Arc<std::sync::atomic::AtomicUsize>,
    peak: Arc<std::sync::atomic::AtomicUsize>,
    discoveries: Arc<std::sync::atomic::AtomicUsize>,
    overlap: Option<Arc<tokio::sync::Barrier>>,
}

async fn parallel_mcp(
    State(fixture): State<ParallelMcpFixture>,
    headers: HeaderMap,
    Json(request): Json<Value>,
) -> Response {
    use std::sync::atomic::Ordering::SeqCst;
    let reply = |result| json!({"jsonrpc":"2.0","id":request["id"],"result":result});
    match request["method"].as_str().unwrap() {
        "initialize" => {
            let mut response = Json(reply(json!({
                "protocolVersion":fixture.version, "capabilities":{"tools":{}}
            })))
            .into_response();
            if fixture.session {
                response
                    .headers_mut()
                    .insert("mcp-session-id", "parallel-session".parse().unwrap());
            }
            response
        }
        "notifications/initialized" => StatusCode::ACCEPTED.into_response(),
        "tools/list" => {
            assert_eq!(
                fixture.active.load(SeqCst),
                0,
                "discovery overlapped tool execution"
            );
            fixture.discoveries.fetch_add(1, SeqCst);
            Json(reply(
                json!({"tools":[{"name":"echo","inputSchema":{"type":"object"}}]}),
            ))
            .into_response()
        }
        "tools/call" => {
            assert_eq!(
                headers
                    .get("mcp-session-id")
                    .and_then(|header| header.to_str().ok()),
                fixture.session.then_some("parallel-session")
            );
            fixture.calls.lock().unwrap().push(request.clone());
            let active = fixture.active.fetch_add(1, SeqCst) + 1;
            fixture.peak.fetch_max(active, SeqCst);
            if let Some(barrier) = fixture.overlap {
                tokio::time::timeout(Duration::from_secs(5), barrier.wait())
                    .await
                    .unwrap();
            }
            if request["params"]["arguments"]["label"] == "first" {
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
            fixture.active.fetch_sub(1, SeqCst);
            let label = &request["params"]["arguments"]["label"];
            let result = if label == "second" {
                label.clone()
            } else {
                json!({"content":[{"type":"text","text":label}]})
            };
            Json(reply(result)).into_response()
        }
        method => panic!("unexpected MCP method {method}"),
    }
}

async fn parallel_model(Json(body): Json<Value>) -> Response {
    if body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .any(|message| message["role"] == "tool")
    {
        return model_reply(json!({"content":"finished"}), "stop");
    }
    let calls: Vec<_> = ["first", "second"]
        .into_iter()
        .enumerate()
        .map(|(index, label)| {
            json!({
                "index": index, "id": label, "type": "function",
                "function": {"name":"mcp__echo","arguments":json!({"label":label}).to_string()}
            })
        })
        .collect();
    model_reply(json!({"tool_calls":calls}), "tool_calls")
}

async fn run_mcp_pair(
    version: &'static str,
    has_session: bool,
    options: Option<Value>,
    deny_first: bool,
    peak: usize,
) {
    use std::sync::atomic::Ordering::SeqCst;
    let fixture = ParallelMcpFixture {
        version,
        session: has_session,
        calls: Requests::default(),
        active: Arc::default(),
        peak: Arc::default(),
        discoveries: Arc::default(),
        overlap: (peak == 2).then(|| Arc::new(tokio::sync::Barrier::new(2))),
    };
    let router = Router::new()
        .route(
            "/mcp",
            post(parallel_mcp).delete(|| async { StatusCode::NO_CONTENT }),
        )
        .route("/v1/chat/completions", post(parallel_model))
        .with_state(fixture.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    let profile = tempdir().unwrap();
    let url = format!("{origin}/mcp");
    mercury_engine::connector::save(profile.path(), &url, "", false).unwrap();
    let mut changes = json!({"approval_mode": if deny_first { "smart" } else { "off" }});
    if let Some(options) = options {
        changes["mcp_server_settings"] = json!({(url):options});
    }
    mercury_engine::settings::ProfileSettings::update(profile.path(), changes.as_object().unwrap())
        .unwrap();
    let mut session = Session::open(profile.path()).unwrap();
    let (events, messages) = async_channel::unbounded();
    let config = Config {
        base_url: format!("{origin}/v1"),
        model: "mcp-pair-fixture".into(),
        api_key: String::new(),
        kind: Default::default(),
        commandcode_env_zdr: None,
        cliproxyapi: None,
    };
    let outcome = tokio::time::timeout(Duration::from_secs(20), async {
        tokio::join!(
            session.turn(
                config,
                "Run two utilities".into(),
                events,
                CancellationToken::new()
            ),
            async {
                let mut approvals = Vec::new();
                let mut discoveries_at_approval = None;
                while let Ok(event) = messages.recv().await {
                    if let Event::Approval { call, answer, .. } = event {
                        assert!(
                            fixture.calls.lock().unwrap().is_empty(),
                            "tool dispatched before approval"
                        );
                        discoveries_at_approval = Some(fixture.discoveries.load(SeqCst));
                        answer.send(call.id != "first").await.unwrap();
                        approvals.push(call.id);
                    }
                }
                (approvals, discoveries_at_approval)
            }
        )
    })
    .await
    .unwrap();
    outcome.0.unwrap();
    let (approvals, discoveries_at_approval) = outcome.1;
    assert_eq!(
        approvals,
        if deny_first {
            vec!["first", "second"]
        } else {
            Vec::new()
        }
    );
    if let Some(previous) = discoveries_at_approval {
        assert!(
            fixture.discoveries.load(SeqCst) > previous,
            "the server should refresh its tools after approval"
        );
    }
    assert_eq!(fixture.peak.load(SeqCst), peak);
    let calls = fixture.calls.lock().unwrap();
    assert_eq!(calls.len(), if deny_first { 1 } else { 2 });
    if !deny_first {
        assert_ne!(calls[0]["id"], calls[1]["id"]);
    }
    let results: Vec<_> = session.history().turns[0]
        .entries
        .iter()
        .filter_map(|entry| {
            let Entry::Tool {
                id,
                approved,
                result,
                ..
            } = entry
            else {
                return None;
            };
            Some((
                id.as_str(),
                *approved,
                serde_json::from_str::<Value>(result).unwrap(),
            ))
        })
        .collect();
    assert_eq!(results[0].0, "first");
    assert_eq!(results[0].1, !deny_first);
    if !deny_first {
        assert_eq!(results[0].2["content"][0]["text"], "first");
    }
    assert_eq!((results[1].0, results[1].1), ("second", true));
    assert_eq!(results[1].2, "second");
    server.abort();
}

fn parallel_mcp_options() -> Value {
    json!({"supports_parallel_tool_calls":true,"sampling":{"enabled":false},"elicitation":{"enabled":false}})
}

#[tokio::test]
async fn streamable_mcp_tools_overlap_on_one_opted_in_session() {
    run_mcp_pair("2025-06-18", true, Some(parallel_mcp_options()), false, 2).await;
}

#[tokio::test]
async fn parallel_mcp_requires_opt_in_a_streamable_session_and_disabled_callbacks() {
    run_mcp_pair("2025-06-18", true, None, false, 1).await;
    run_mcp_pair("2024-11-05", true, Some(parallel_mcp_options()), false, 1).await;
    run_mcp_pair("2025-06-18", false, Some(parallel_mcp_options()), false, 1).await;
    let mut callbacks = parallel_mcp_options();
    callbacks["elicitation"]["enabled"] = json!(true);
    run_mcp_pair("2025-06-18", true, Some(callbacks), false, 1).await;
}

#[tokio::test]
async fn parallel_mcp_only_dispatches_the_tool_that_was_approved() {
    run_mcp_pair("2025-06-18", true, Some(parallel_mcp_options()), true, 1).await;
}

#[tokio::test]
async fn http_mcp_session_is_closed_after_a_complete_turn() {
    let (config, profile, state, server) =
        mcp_turn_fixture(McpTurnModel::Complete, None, None, 10).await;
    let chat = tempdir().unwrap();
    let mut session = Session::open_for_profile(chat.path(), None, profile.path()).unwrap();
    let (events, _received) = async_channel::unbounded();
    tokio::time::timeout(
        Duration::from_secs(5),
        session.turn(config, "Complete".into(), events, CancellationToken::new()),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(
        session.history().turns.last().unwrap().status,
        Status::Complete
    );
    assert_one_delete(&state).await;
    server.abort();
}

#[tokio::test]
async fn http_mcp_session_is_closed_after_a_provider_failure() {
    let (config, profile, state, server) =
        mcp_turn_fixture(McpTurnModel::Fail, None, None, 10).await;
    let chat = tempdir().unwrap();
    let mut session = Session::open_for_profile(chat.path(), None, profile.path()).unwrap();
    let (events, _received) = async_channel::unbounded();
    tokio::time::timeout(
        Duration::from_secs(5),
        session.turn(config, "Fail".into(), events, CancellationToken::new()),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(matches!(
        &session.history().turns.last().unwrap().status,
        Status::Failed(reason) if reason.contains("503") && reason.contains("turn-fixture-provider-failure-marker")
    ));
    assert_one_delete(&state).await;
    server.abort();
}

#[tokio::test]
async fn http_mcp_session_is_closed_after_tool_round_limit() {
    let (config, profile, state, server) =
        mcp_turn_fixture(McpTurnModel::ToolRounds, None, None, 1).await;
    let chat = tempdir().unwrap();
    let mut session = Session::open_for_profile(chat.path(), None, profile.path()).unwrap();
    let (events, _received) = async_channel::unbounded();
    tokio::time::timeout(
        Duration::from_secs(5),
        session.turn(
            config,
            "Reach the limit".into(),
            events,
            CancellationToken::new(),
        ),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(matches!(
        &session.history().turns.last().unwrap().status,
        Status::Failed(reason) if reason.contains("Stopped after 1 rounds of tool calls")
    ));
    assert_one_delete(&state).await;
    server.abort();
}

#[tokio::test]
async fn cancellation_settles_while_http_mcp_delete_is_pending() {
    let (release_model, wait_model) = oneshot::channel();
    let (release_delete, wait_delete) = oneshot::channel();
    let (config, profile, state, server) =
        mcp_turn_fixture(McpTurnModel::Hold, Some(wait_model), Some(wait_delete), 10).await;
    let chat = tempdir().unwrap();
    let mut session = Session::open_for_profile(chat.path(), None, profile.path()).unwrap();
    let cancel = CancellationToken::new();
    let stop = cancel.clone();
    let (events, _received) = async_channel::unbounded();
    let task = tokio::spawn(async move {
        session
            .turn(config, "Cancel after allocation".into(), events, cancel)
            .await
            .unwrap();
        session
    });
    tokio::time::timeout(Duration::from_secs(5), state.model_seen.notified())
        .await
        .unwrap();
    stop.cancel();
    tokio::time::timeout(Duration::from_secs(2), state.delete_seen.notified())
        .await
        .unwrap();
    assert_eq!(state.deletes.load(std::sync::atomic::Ordering::SeqCst), 1);
    // The DELETE handler is still waiting on release_delete here. Finishing within 500 ms
    // proves cancellation does not wait for the transport's fixed two-second DELETE timeout.
    let session = tokio::time::timeout(Duration::from_millis(500), task)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        session.history().turns.last().unwrap().status,
        Status::Interrupted
    );
    let _ = release_model.send(());
    let _ = release_delete.send(());
    server.abort();
}
