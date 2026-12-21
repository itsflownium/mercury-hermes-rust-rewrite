use super::*;

/// delegate_task: the parent fans out two children that run in their own saved
/// sessions without the delegation tool; their answers come back as the result.
#[tokio::test]
async fn delegation_runs_children_and_returns_their_answers() {
    async fn model(
        State(requests): State<Requests>,
        Json(body): Json<Value>,
    ) -> Sse<impl futures_util::Stream<Item = Result<SseEvent, Infallible>>> {
        let messages = body["messages"].as_array().unwrap().clone();
        let names: Vec<String> = body["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["function"]["name"].as_str().unwrap().to_owned())
            .collect();
        let first_user = messages.iter().find(|m| m["role"] == "user").unwrap()["content"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        let last = messages.last().unwrap().clone();
        requests
            .lock()
            .unwrap()
            .push(json!({"child": first_user.starts_with("You are a subagent"), "tools": names}));
        let chunks = if first_user.starts_with("You are a subagent") {
            let goal = first_user
                .split("Goal: ")
                .nth(1)
                .unwrap()
                .lines()
                .next()
                .unwrap()
                .to_owned();
            vec![
                json!({"choices":[{"index":0,"delta":{"content":format!("answer for {goal}")},"finish_reason":"stop"}]}),
            ]
        } else if last["role"] == "tool" {
            let result: Value = serde_json::from_str(last["content"].as_str().unwrap()).unwrap();
            let summaries: Vec<String> = result["results"]
                .as_array()
                .unwrap()
                .iter()
                .map(|r| r["summary"].as_str().unwrap().to_owned())
                .collect();
            vec![
                json!({"choices":[{"index":0,"delta":{"content":summaries.join(" | ")},"finish_reason":"stop"}]}),
            ]
        } else {
            let args =
                json!({"tasks":[{"goal":"alpha"},{"goal":"beta","context":"use beta notes"}]})
                    .to_string();
            vec![
                json!({"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"d1","type":"function","function":{"name":"delegate_task","arguments":args}}]},"finish_reason":"tool_calls"}]}),
            ]
        };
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
        .route("/v1/chat/completions", post(model))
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
        model: "m".into(),
    };
    let dir = tempdir().unwrap();
    let mut session = Session::open(dir.path()).unwrap();
    let (tx, rx) = async_channel::unbounded();
    let run = tokio::spawn(async move {
        session
            .turn(
                config,
                "Split this work".into(),
                tx,
                CancellationToken::new(),
            )
            .await
            .unwrap();
        session
    });
    let mut finished = std::collections::BTreeMap::new();
    while let Ok(event) = rx.recv().await {
        if let Event::Subagent(p) = event {
            if p.status == "completed" {
                finished.insert(p.goal.clone(), p.summary.clone().unwrap());
            }
        }
    }
    let session = run.await.unwrap();
    assert_eq!(
        finished.get("alpha").map(String::as_str),
        Some("answer for alpha")
    );
    assert_eq!(
        finished.get("beta").map(String::as_str),
        Some("answer for beta")
    );
    let turn = session.history().turns.last().unwrap();
    assert_eq!(turn.status, Status::Complete);
    let Entry::Assistant { text, .. } = turn.entries.last().unwrap() else {
        panic!()
    };
    assert_eq!(text, "answer for alpha | answer for beta");
    let requests = seen.lock().unwrap();
    assert!(
        requests
            .iter()
            .filter(|r| r["child"] == true)
            .all(|r| !r["tools"]
                .as_array()
                .unwrap()
                .iter()
                .any(|t| t == "delegate_task")),
        "children cannot delegate"
    );
    assert!(
        requests
            .iter()
            .filter(|r| r["child"] == true)
            .all(|r| !r["tools"]
                .as_array()
                .unwrap()
                .iter()
                .any(|t| t == "skill_manage")),
        "children cannot stage managed skills"
    );
    assert!(requests.iter().any(|r| {
        r["child"] == false
            && r["tools"]
                .as_array()
                .unwrap()
                .iter()
                .any(|t| t == "delegate_task")
    }));
    assert_eq!(
        std::fs::read_dir(dir.path().join("subagents"))
            .unwrap()
            .count(),
        2,
        "each child keeps its own session"
    );
}

/// A batch comes back inside the share of the parent's context it may use: the short answer is
/// untouched, the long one keeps a real share with its complete text under the child's session,
/// and a failed child still reports its id, status and error.
#[tokio::test]
async fn a_delegated_batch_is_bounded_to_the_parents_remaining_context() {
    #[derive(Clone, Default)]
    struct Fixture {
        seen: Requests,
        long: Arc<Mutex<String>>,
    }

    async fn model(State(fixture): State<Fixture>, Json(body): Json<Value>) -> Response {
        let messages = body["messages"].as_array().unwrap().clone();
        let prompt = messages
            .iter()
            .find(|message| message["role"] == "user")
            .and_then(|message| message["content"].as_str())
            .unwrap_or_default()
            .to_owned();
        let child = prompt.starts_with("You are a subagent");
        fixture
            .seen
            .lock()
            .unwrap()
            .push(json!({"child": child, "model": body["model"]}));
        if !child {
            if messages.last().unwrap()["role"] == "tool" {
                return model_reply(json!({"content": "The batch is back."}), "stop");
            }
            let arguments = json!({"tasks": [
                {"goal":"Give the long answer"},
                {"goal":"Give the short answer"},
                {"goal":"Fail on purpose"}
            ]})
            .to_string();
            return model_reply(
                json!({"tool_calls":[{
                    "index":0,"id":"batch","type":"function",
                    "function":{"name":"delegate_task","arguments":arguments}
                }]}),
                "tool_calls",
            );
        }
        let goal = prompt
            .split("Goal: ")
            .nth(1)
            .unwrap_or_default()
            .lines()
            .next()
            .unwrap_or_default();
        if goal.contains("Fail on purpose") {
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        }
        if goal.contains("Give the long answer") {
            return model_reply(
                json!({"content": fixture.long.lock().unwrap().clone()}),
                "stop",
            );
        }
        model_reply(json!({"content":"Short answer kept whole."}), "stop")
    }

    // Twice the parent's window in the prompt: the route is nearly full when the batch returns.
    let long = "見出し: 結果は保存されました。\n".repeat(700);
    let fixture = Fixture {
        long: Arc::new(Mutex::new(long.clone())),
        ..Default::default()
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base_url = format!("http://{}/v1", listener.local_addr().unwrap());
    let app = Router::new()
        .route(
            "/v1/models",
            axum::routing::get(|| async {
                Json(json!({"data":[
                    {"id":"parent-model","context_length":32000}
                ]}))
            }),
        )
        .route("/v1/chat/completions", post(model))
        .with_state(fixture.clone());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let config = Config {
        kind: Default::default(),
        commandcode_env_zdr: None,
        cliproxyapi: None,
        base_url,
        api_key: String::new(),
        model: "parent-model".into(),
    };
    let dir = tempdir().unwrap();
    let mut session = Session::open(dir.path()).unwrap();
    let prompt = format!(
        "Split this work.\n{}",
        "A filler line the parent already carries.\n".repeat(2_500)
    );
    let (tx, _rx) = async_channel::unbounded();
    tokio::time::timeout(
        std::time::Duration::from_secs(20),
        session.turn(config, prompt, tx, CancellationToken::new()),
    )
    .await
    .expect("the parent turn finishes")
    .unwrap();
    assert_eq!(
        session.history().turns.last().unwrap().status,
        Status::Complete
    );

    let turn = session.history().turns.last().unwrap();
    let result = turn
        .entries
        .iter()
        .find_map(|entry| match entry {
            Entry::Tool { name, result, .. } if name == "delegate_task" => Some(result),
            _ => None,
        })
        .expect("the parent holds the delegation result");
    assert_eq!(
        serde_json::from_str::<Value>(result).unwrap().to_string(),
        *result,
        "a bounded batch reaches the parent exactly as the delegation wrote it"
    );
    let payload: Value = serde_json::from_str(result).unwrap();
    let results = payload["results"].as_array().unwrap();
    assert_eq!(results.len(), 3);
    let delegation = payload["delegation_id"].as_str().unwrap();
    for (index, result) in results.iter().enumerate() {
        assert_eq!(
            result["id"],
            format!("{delegation}-{index}"),
            "ordering and ids are stable"
        );
        assert_eq!(result["task_index"], index);
    }
    assert_eq!(results[0]["goal"], "Give the long answer");
    assert_eq!(
        results[1]["summary"], "Short answer kept whole.",
        "a short result is returned intact"
    );
    assert_eq!(results[1]["status"], "completed");
    let fitted = results[0]["summary"].as_str().unwrap();
    assert!(
        fitted.len() <= 2_000,
        "{} bytes exceeds the floor a full parent can take",
        fitted.len()
    );
    assert!(
        fitted.len() > 1_200,
        "the long result still keeps a usable share: {}",
        fitted.len()
    );
    assert!(
        fitted.contains("結果"),
        "the head is cut on a character boundary, not mid-glyph"
    );
    assert!(fitted.contains("Summary truncated — full text: "));
    assert_eq!(results[2]["status"], "failed");
    assert!(
        results[2]["summary"].as_str().unwrap().contains("500"),
        "the terminal error stays visible"
    );
    let saved = dir
        .path()
        .join("subagents")
        .join(results[0]["id"].as_str().unwrap())
        .join("summary.md");
    assert_eq!(
        std::fs::read_to_string(&saved).unwrap(),
        long,
        "the complete answer is kept under the child's session"
    );
    let named = fitted
        .split("full text: ")
        .nth(1)
        .and_then(|rest| rest.split(']').next())
        .expect("the footer names the complete text");
    let named = named
        .strip_suffix(" (under the profile directory)")
        .unwrap_or(named);
    let named = if std::path::Path::new(named).is_absolute() {
        std::path::PathBuf::from(named)
    } else {
        dir.path().join(named)
    };
    assert_eq!(named, saved, "the footer names where it is");
    assert!(result.len() < 50_000);
}

#[tokio::test]
async fn background_delegation_uses_its_role_route_recovers_results_and_cancels_only_one_child() {
    #[derive(Clone, Default)]
    struct Fixture {
        first_started: Arc<Notify>,
        child_requests: Requests,
    }

    async fn model(State(fixture): State<Fixture>, Json(body): Json<Value>) -> Response {
        let messages = body["messages"].as_array().unwrap();
        if body["model"] == "parent-model" {
            if messages.iter().any(|message| message["role"] == "tool") {
                return model_reply(json!({"content":"The parent can keep going."}), "stop");
            }
            let arguments = json!({"background":true,"tasks":[
                {"goal":"Wait for an operator","role":"research","route":"notes"},
                {"goal":"Return the second answer","role":"research","route":"notes"}
            ]});
            return model_reply(
                json!({"tool_calls":[{
                    "index":0,"id":"background-pair","type":"function",
                    "function":{"name":"delegate_task","arguments":arguments.to_string()}
                }]}),
                "tool_calls",
            );
        }
        assert_eq!(body["model"], "child-model");
        assert_eq!(body["max_tokens"], 128);
        let offered = body["tools"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|tool| tool["function"]["name"] == "terminal");
        assert!(!offered, "the role withdrew terminal tools");
        let holds = messages.iter().any(|message| {
            message["role"] == "user"
                && message["content"]
                    .as_str()
                    .is_some_and(|text| text.contains("Wait for an operator"))
        });
        fixture.child_requests.lock().unwrap().push(body);
        if holds {
            fixture.first_started.notify_one();
            return std::future::pending::<Response>().await;
        }
        model_reply(json!({"content":"The second answer."}), "stop")
    }

    let fixture = Fixture::default();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base_url = format!("http://{}/v1", listener.local_addr().unwrap());
    let router = Router::new()
        .route("/v1/chat/completions", post(model))
        .with_state(fixture.clone());
    let server = tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    let profile = tempdir().unwrap();
    let changes = json!({"delegation":{
        "routes":{"notes":{"provider":"chat","model":"child-model"}},
        "roles":{"research":{"routes":["notes"],"allow_background":true,
            "max_concurrent":1,"max_turns":2,"timeout_seconds":10,"max_output_tokens":128,
            "terminal_tools":false}}
    }});
    mercury_engine::settings::ProfileSettings::update(profile.path(), changes.as_object().unwrap())
        .unwrap();
    let directory = profile.path().join("parent");
    let mut session =
        Session::open_for_profile(&directory, Some(profile.path()), profile.path()).unwrap();
    let controls = session.delegation_controls();
    let (events, _receiver) = async_channel::unbounded();
    let config = Config {
        base_url,
        model: "parent-model".into(),
        api_key: String::new(),
        kind: Default::default(),
        commandcode_env_zdr: None,
        cliproxyapi: None,
    };
    tokio::time::timeout(
        Duration::from_secs(5),
        session.turn(
            config.clone(),
            "Start two background children.".into(),
            events,
            CancellationToken::new(),
        ),
    )
    .await
    .expect("the parent must not wait for background work")
    .unwrap();
    let queued = session.history().turns[0]
        .entries
        .iter()
        .find_map(|entry| match entry {
            Entry::Tool { name, result, .. } if name == "delegate_task" => Some(result),
            _ => None,
        })
        .expect("the parent received its queued delegation");
    let queued: Value = serde_json::from_str(queued).unwrap();
    let delegation = queued["delegation_id"].as_str().unwrap();
    assert!(!delegation.is_empty());
    let children = queued["results"].as_array().unwrap();
    assert_eq!(children.len(), 2);
    for (index, (child, goal)) in children
        .iter()
        .zip(["Wait for an operator", "Return the second answer"])
        .enumerate()
    {
        assert_eq!(child["delegation_id"], delegation);
        assert_eq!(child["task_index"], index);
        assert_eq!(child["task_count"], 2);
        assert_eq!(child["goal"], goal);
        assert_eq!(child["status"], "queued");
        assert_eq!(child["model"], "child-model");
        assert_eq!(child["role"], "research");
        assert_eq!(child["route"], "notes");
        assert_eq!(child["background"], true);
        assert!(child["started_at"].as_i64().unwrap() > 0);
        assert!(child["updated_at"].as_i64().unwrap() > 0);
    }
    tokio::time::timeout(Duration::from_secs(5), fixture.first_started.notified())
        .await
        .unwrap();
    // Check task identity separately from the ledger's timestamp order.
    let mut progress = controls.list(None);
    progress.sort_by_key(|child| child.task_index);
    assert_eq!(
        (progress[0].status.as_str(), progress[1].status.as_str()),
        ("running", "queued")
    );
    assert_eq!(fixture.child_requests.lock().unwrap().len(), 1);
    assert_eq!(controls.cancel(Some(&progress[0].id)).unwrap(), 1);
    tokio::time::timeout(Duration::from_secs(5), controls.wait_idle())
        .await
        .unwrap();
    let listed = controls.list(Some(&progress[0].delegation_id));
    let mut result = listed.clone();
    result.sort_by_key(|child| child.task_index);
    assert_eq!(
        (result[0].status.as_str(), result[1].status.as_str()),
        ("interrupted", "completed")
    );
    for (settled, admitted) in result.iter().zip(children) {
        assert_eq!(admitted["id"], settled.id);
        assert_eq!(
            settled.session_dir,
            profile.path().join("subagents").join(&settled.id)
        );
    }
    assert_eq!(result[1].summary.as_deref(), Some("The second answer."));
    assert_eq!(fixture.child_requests.lock().unwrap().len(), 2);

    drop(session);
    let reopened = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if let Ok(session) =
                Session::open_for_profile(&directory, Some(profile.path()), profile.path())
            {
                break session;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(reopened.delegation_controls().list(None), listed);
    let other = Session::open_for_profile(
        &profile.path().join("other"),
        Some(profile.path()),
        profile.path(),
    )
    .unwrap();
    assert!(
        other
            .delegation_controls()
            .list(Some(&result[1].id))
            .is_empty()
    );
    assert_eq!(
        other
            .delegation_controls()
            .cancel(Some(&result[1].id))
            .unwrap(),
        0
    );

    for (scheduled, unattended) in [(true, false), (false, true)] {
        let directory = profile
            .path()
            .join(if scheduled { "scheduled" } else { "unattended" });
        let mut rejected = if scheduled {
            Session::open_scheduled(&directory, profile.path(), profile.path()).unwrap()
        } else {
            Session::open_for_profile(&directory, Some(profile.path()), profile.path()).unwrap()
        };
        let (events, _receiver) = async_channel::unbounded();
        let policy = mercury_engine::TurnControls {
            unattended,
            ..Default::default()
        };
        tokio::time::timeout(
            Duration::from_secs(5),
            rejected.run_controlled_turn(
                config.clone(),
                Default::default(),
                "Start background work.".into(),
                vec![],
                events,
                CancellationToken::new(),
                policy,
            ),
        )
        .await
        .unwrap()
        .unwrap();
        let refusal = rejected.history().turns[0]
            .entries
            .iter()
            .find_map(|entry| match entry {
                Entry::Tool { name, result, .. } if name == "delegate_task" => Some(result),
                _ => None,
            })
            .expect("the delegate tool returned an explanation");
        let refusal: Value = serde_json::from_str(refusal).unwrap();
        assert_eq!(
            refusal["error"],
            "Background delegation requires an attended native conversation"
        );
        assert!(rejected.delegation_controls().list(None).is_empty());
        assert_eq!(fixture.child_requests.lock().unwrap().len(), 2);
    }
    server.abort();
}

/// A model that delegates one task, recording which tools each request offered.
async fn delegating_model(
    State(requests): State<Requests>,
    Json(body): Json<Value>,
) -> Sse<impl futures_util::Stream<Item = Result<SseEvent, Infallible>>> {
    let messages = body["messages"].as_array().unwrap().clone();
    let names: Vec<String> = body["tools"]
        .as_array()
        .map(|tools| {
            tools
                .iter()
                .map(|t| t["function"]["name"].as_str().unwrap().to_owned())
                .collect()
        })
        .unwrap_or_default();
    let child = messages.iter().any(|m| {
        m["role"] == "user"
            && m["content"]
                .as_str()
                .is_some_and(|c| c.starts_with("You are a subagent"))
    });
    requests.lock().unwrap().push(json!({
        "child": child, "tools": names, "system": messages[0]["content"],
        "input": messages[1]["content"],
    }));
    let chunk = if child
        || messages.last().unwrap()["role"] == "tool"
        || !names.iter().any(|n| n == "delegate_task")
    {
        json!({"choices":[{"index":0,"delta":{"content":"done"},"finish_reason":"stop"}]})
    } else {
        let args = if messages
            .iter()
            .any(|m| m["role"] == "user" && m["content"] == "Reject malformed delegation")
        {
            json!({"tasks":[{"goal":"benign first task"},{"goal":17},{"goal":"benign last task"}]})
        } else {
            json!({"tasks":[{"goal":"build it"}]})
        }
        .to_string();
        json!({"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"d1","type":"function","function":{"name":"delegate_task","arguments":args}}]},"finish_reason":"tool_calls"}]})
    };
    Sse::new(stream::iter([
        Ok(SseEvent::default().data(chunk.to_string())),
        Ok(SseEvent::default().data("[DONE]")),
    ]))
}

pub(super) async fn delegating_server() -> (Config, Requests) {
    let seen = Requests::default();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base_url = format!("http://{}/v1", listener.local_addr().unwrap());
    let app = Router::new()
        .route("/v1/chat/completions", post(delegating_model))
        .with_state(seen.clone());
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (
        Config {
            kind: Default::default(),
            commandcode_env_zdr: None,
            cliproxyapi: None,
            base_url,
            api_key: String::new(),
            model: "m".into(),
        },
        seen,
    )
}

#[tokio::test]
async fn delegation_rejects_malformed_batch_before_dispatch() {
    let (config, seen) = delegating_server().await;
    let dir = tempdir().unwrap();
    let mut session = Session::open(dir.path()).unwrap();
    let (tx, rx) = async_channel::unbounded();
    tokio::time::timeout(
        std::time::Duration::from_secs(5),
        session.turn(
            config,
            "Reject malformed delegation".into(),
            tx,
            CancellationToken::new(),
        ),
    )
    .await
    .expect("parent turn should finish within five seconds")
    .unwrap();
    let mut subagent_events = Vec::new();
    while let Ok(event) = rx.try_recv() {
        if let Event::Subagent(progress) = event {
            subagent_events.push(progress);
        }
    }

    assert!(
        subagent_events.is_empty(),
        "invalid batches must not publish child progress"
    );
    let requests = seen.lock().unwrap();
    assert_eq!(
        requests.len(),
        2,
        "only the parent's tool request and follow-up inference should run"
    );
    assert!(
        requests.iter().all(|request| request["child"] == false),
        "no child inference should run: {requests:?}"
    );
    drop(requests);

    let turn = session.history().turns.last().unwrap();
    assert_eq!(turn.status, Status::Complete);
    let tool_result = turn
        .entries
        .iter()
        .find_map(|entry| match entry {
            Entry::Tool { name, result, .. } if name == "delegate_task" => Some(result),
            _ => None,
        })
        .expect("parent turn should contain the delegate_task result");
    let payload: Value = serde_json::from_str(tool_result).unwrap();
    assert!(
        payload["error"].is_string(),
        "the parent should receive an error: {payload}"
    );
    assert_eq!(
        payload["task_index"], 1,
        "the malformed goal is at zero-based index 1"
    );
    match std::fs::read_dir(dir.path().join("subagents")) {
        Ok(mut children) => assert!(
            children.next().is_none(),
            "an invalid batch must not save child sessions"
        ),
        Err(error) => assert_eq!(error.kind(), std::io::ErrorKind::NotFound),
    }
}

#[tokio::test]
async fn a_delegated_child_can_run_commands_when_its_parent_can() {
    let (config, seen) = delegating_server().await;
    let dir = tempdir().unwrap();
    let mut session = Session::open(dir.path()).unwrap();
    assert!(session.process_controls().is_none());
    session.enable_local_processes("conversation").unwrap();
    assert!(session.process_controls().is_some());
    let (tx, rx) = async_channel::unbounded();
    let run = tokio::spawn(async move {
        session
            .turn(
                config,
                "Build and test".into(),
                tx,
                CancellationToken::new(),
            )
            .await
            .unwrap()
    });
    while rx.recv().await.is_ok() {}
    run.await.unwrap();
    let requests = seen.lock().unwrap();
    let child: Vec<_> = requests.iter().filter(|r| r["child"] == true).collect();
    assert!(!child.is_empty(), "the task was delegated");
    assert!(
        child.iter().all(|r| r["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t == "terminal")),
        "{child:?}"
    );
}
