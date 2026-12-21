use super::*;

#[tokio::test]
async fn a_primary_client_that_cannot_start_sends_the_turn_to_the_next_fallback() {
    async fn model(State(requests): State<Requests>, Json(body): Json<Value>) -> Response {
        requests.lock().unwrap().push(body);
        let data = json!({"choices":[{"index":0,"delta":{"content":"Finished on fallback"},"finish_reason":"stop"}]});
        let usage = json!({"choices":[],"usage":{"prompt_tokens":11,"completion_tokens":3}});
        Sse::new(stream::iter([
            Ok::<_, Infallible>(SseEvent::default().data(data.to_string())),
            Ok(SseEvent::default().data(usage.to_string())),
            Ok(SseEvent::default().data("[DONE]")),
        ]))
        .into_response()
    }

    let seen = Requests::default();
    let app = Router::new()
        .route("/v1/chat/completions", post(model))
        .with_state(seen.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let profile = tempdir().unwrap();
    let chat = tempdir().unwrap();
    std::fs::create_dir_all(profile.path().join("providers")).unwrap();
    std::fs::write(profile.path().join("providers/.sealed-in-tests"), []).unwrap();
    let store = mercury_engine::credentials::EndpointStore::open(&profile.path().join("providers"))
        .unwrap();
    let saved = store
        .save(
            None,
            "Fixture",
            &Config {
                base_url: format!("{origin}/v1"),
                model: "secondary".into(),
                api_key: "fallback-key".into(),
                kind: Default::default(),
                commandcode_env_zdr: None,
                cliproxyapi: None,
            },
        )
        .unwrap();
    mercury_engine::settings::ProfileSettings::update(
        profile.path(),
        json!({
            "approval_mode": "off",
            "fallback_providers": [
                {"provider": "endpoint:absent", "model": "absent"},
                {"provider": format!("endpoint:{}", saved.id), "model": "secondary"},
            ],
        })
        .as_object()
        .unwrap(),
    )
    .unwrap();

    // The primary resolves, but its inference client cannot be built without a key.
    let primary = Config {
        kind: mercury_engine::ProviderKind::CommandCode,
        base_url: mercury_engine::COMMANDCODE.into(),
        model: "primary".into(),
        api_key: String::new(),
        commandcode_env_zdr: None,
        cliproxyapi: None,
    };
    let (tx, events) = async_channel::unbounded();
    let mut session = Session::open_for_profile(chat.path(), None, profile.path()).unwrap();
    // A delegate's wire belongs to the failed primary, not to the saved OpenAI fallback.
    let controls = mercury_engine::TurnControls {
        delegate_wire: Some(mercury_engine::cliproxyapi::Wire::AnthropicMessages),
        ..Default::default()
    };
    session
        .run_controlled_turn(
            primary,
            Default::default(),
            "Use the fallback".into(),
            vec![],
            tx,
            CancellationToken::new(),
            controls,
        )
        .await
        .unwrap();

    assert_eq!(session.history().turns[0].status, Status::Complete);
    assert_eq!(session.history().turns[0].model, "secondary");
    let requests = seen.lock().unwrap();
    assert_eq!(
        requests.len(),
        1,
        "the failed primary sends no inference request"
    );
    assert_eq!(requests[0]["model"], "secondary");
    drop(requests);
    let warnings: Vec<String> = std::iter::from_fn(|| events.try_recv().ok())
        .filter_map(|event| match event {
            Event::Warning(message) => Some(message),
            _ => None,
        })
        .collect();
    assert!(
        warnings.iter().any(
            |warning| warning.contains("Could not start the primary provider")
                && warning.contains("secondary")
        ),
        "{warnings:?}"
    );
    let usage = mercury_engine::usage::read(chat.path()).unwrap();
    let record = usage
        .last()
        .expect("the fallback request reports its usage");
    assert_eq!(record.model, "secondary");
    assert_eq!(record.route, format!("{origin}/v1"));
    assert_eq!((record.usage.input, record.usage.output), (11, 3));
    server.abort();
}

#[tokio::test]
async fn a_tool_free_channel_can_use_a_fallback_without_tools() {
    mercury_cliproxyapi_plugin::register();
    async fn model(State(seen): State<Requests>, Json(body): Json<Value>) -> Response {
        let fallback = body["model"] == "secondary";
        seen.lock().unwrap().push(body);
        if !fallback {
            return (
                StatusCode::TOO_MANY_REQUESTS,
                [(axum::http::header::RETRY_AFTER, "60")],
                "Fixture rate limit",
            )
                .into_response();
        }
        model_reply(json!({"content":"Finished on fallback"}), "stop")
    }

    let profile = tempdir().unwrap();
    mercury_engine::settings::ProfileSettings::update(
        profile.path(),
        json!({
            "fallback_providers":[{"provider":"chat","model":"secondary"}],
        })
        .as_object()
        .unwrap(),
    )
    .unwrap();
    let seen = Requests::default();
    let app = Router::new()
        .route("/v1/models", axum::routing::get(|| async { Json(json!({"data":[
            {"id":"primary","owned_by":"fixture"},
            {"id":"vision-primary","owned_by":"fixture","modalities":{"input":["text","image"]}},
            {"id":"secondary","owned_by":"fixture","modalities":{"input":["text"]},
             "capabilities":{"tools":{"supported":false}}}
        ]})) }))
        .route("/v1/chat/completions", post(model)).with_state(seen.clone());
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
        .await
        .unwrap();
    let config = Config {
        kind: mercury_engine::ProviderKind::CliProxyApi,
        model: "primary".into(),
        api_key: "fixture-token".into(),
        base_url: format!("http://{}/v1", listener.local_addr().unwrap()),
        ..Default::default()
    };
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    let models = mercury_engine::models::discover(config.clone())
        .await
        .unwrap();
    let secondary = models.iter().find(|row| row.id == "secondary").unwrap();
    assert_eq!(secondary.supports_tools, Some(false));
    assert_eq!(secondary.supports_vision, Some(false));

    let (tx, _rx) = async_channel::unbounded();
    let mut session =
        Session::open_channel(&profile.path().join("channel"), profile.path()).unwrap();
    session
        .turn(
            config.clone(),
            "Return text".into(),
            tx.clone(),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(session.history().turns[0].status, Status::Complete);
    assert_eq!(session.history().turns[0].model, "secondary");
    let text_requests = std::mem::take(&mut *seen.lock().unwrap());
    assert_eq!(text_requests.first().unwrap()["model"], "primary");
    assert_eq!(text_requests.last().unwrap()["model"], "secondary");
    assert!(
        text_requests
            .iter()
            .all(|body| body["tools"].as_array().is_none_or(Vec::is_empty))
    );

    let mut native =
        Session::open_for_profile(&profile.path().join("native"), None, profile.path()).unwrap();
    native
        .turn(
            config.clone(),
            "Use a tool if needed".into(),
            tx.clone(),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert!(matches!(
        &native.history().turns[0].status,
        Status::Failed(reason) if reason.contains("Provider requested a wait")
            && reason.contains("does not advertise tool calling"),
    ));
    assert!(seen.lock().unwrap().is_empty());

    let mut tool_channel =
        Session::open_channel(&profile.path().join("tool-channel"), profile.path()).unwrap();
    let controls = mercury_engine::TurnControls {
        channel_tools: true,
        ..Default::default()
    };
    tool_channel
        .run_controlled_turn(
            config.clone(),
            Default::default(),
            "Use a tool if needed".into(),
            vec![],
            tx.clone(),
            CancellationToken::new(),
            controls,
        )
        .await
        .unwrap();
    assert!(matches!(
        &tool_channel.history().turns[0].status,
        Status::Failed(reason) if reason.contains("Provider requested a wait")
            && reason.contains("does not advertise tool calling"),
    ));
    assert!(seen.lock().unwrap().is_empty());

    let image_dir = profile.path().join("image-channel");
    let mut image_session = Session::open_channel(&image_dir, profile.path()).unwrap();
    let png = base64::Engine::decode(
        &base64::engine::general_purpose::STANDARD,
        "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=",
    ).unwrap();
    let image =
        mercury_engine::Attachment::capture_bytes(&image_dir, "fixture.png".into(), &png).unwrap();
    let image_config = Config {
        model: "vision-primary".into(),
        ..config
    };
    image_session
        .turn_with_attachments(
            image_config.clone(),
            "Inspect the image".into(),
            vec![image.clone()],
            tx.clone(),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert!(matches!(
        &image_session.history().turns[0].status,
        Status::Failed(reason) if reason.contains("does not advertise image input"),
    ));
    let image_requests = std::mem::take(&mut *seen.lock().unwrap());
    assert!(
        image_requests
            .iter()
            .any(|body| body["messages"].to_string().contains("data:image/png"))
    );
    assert!(
        image_requests
            .iter()
            .all(|body| body["model"] == "vision-primary")
    );

    // The previous response left this route in cooldown. Mercury checks the
    // attachment before it can pick a fallback at the start of the next turn.
    image_session
        .turn_with_attachments(
            image_config,
            "Check the image again".into(),
            vec![image],
            tx,
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert!(matches!(
        &image_session.history().turns[1].status,
        Status::Failed(reason) if reason.contains("Provider requested a wait")
            && reason.contains("does not advertise image input"),
    ));
    assert!(seen.lock().unwrap().is_empty());
    server.abort();
}

#[tokio::test]
async fn fallback_preflights_the_smaller_reported_context_window() {
    async fn model(State(requests): State<Requests>, Json(body): Json<Value>) -> Response {
        let summary = body["messages"][0]["content"]
            .as_str()
            .unwrap()
            .starts_with("You compress");
        let current = body["messages"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["content"] == "current turn marker");
        requests.lock().unwrap().push(body.clone());
        if body["model"] == "primary" && current {
            return (StatusCode::SERVICE_UNAVAILABLE, "Unavailable").into_response();
        }
        model_reply(
            json!({"content": if summary { "Earlier turns mention heron." } else { "ok" }}),
            "stop",
        )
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
        .route("/v1/models", axum::routing::get(|| async { Json(json!({"data":[
            {"id":"primary","context_length":128000}, {"id":"secondary","context_length":12000}
        ]})) }))
        .route("/v1/chat/completions", post(model)).with_state(seen.clone());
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
    let mut session = Session::open(dir.path()).unwrap();
    let (tx, _rx) = async_channel::unbounded();
    for n in 0..4 {
        session
            .turn(
                config.clone(),
                format!("old turn {n} heron {}", "x".repeat(12_000)),
                tx.clone(),
                CancellationToken::new(),
            )
            .await
            .unwrap();
    }
    session
        .turn(
            config,
            "current turn marker".into(),
            tx,
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(
        session.history().turns.last().unwrap().status,
        Status::Complete
    );
    assert_eq!(session.effective_route().unwrap().model, "secondary");
    let requests = seen.lock().unwrap();
    let fallback_start = requests
        .iter()
        .position(|r| r["model"] == "secondary")
        .unwrap();
    let primary = &requests[fallback_start - 1];
    assert_eq!(primary["model"], "primary");
    assert!(
        primary["messages"]
            .to_string()
            .contains("current turn marker")
    );
    assert!(
        requests[..fallback_start]
            .iter()
            .all(|r| r["model"] == "primary")
    );
    let fallback = &requests[fallback_start..];
    assert!(
        fallback.len() >= 2,
        "summary must precede the fallback conversational send"
    );
    assert!(fallback.iter().all(|r| r["model"] == "secondary"));
    assert!(fallback[..fallback.len() - 1].iter().all(|r| {
        r["messages"][0]["content"]
            .as_str()
            .unwrap()
            .starts_with("You compress")
    }));
    let conversation = fallback.last().unwrap();
    assert!(
        !conversation["messages"][0]["content"]
            .as_str()
            .unwrap()
            .starts_with("You compress")
    );
    let messages = conversation["messages"].to_string();
    assert!(messages.contains("Earlier turns mention heron."));
    assert!(!messages.contains("old turn 0"));
    assert!(messages.contains("current turn marker"));
    assert_eq!(primary["messages"][0], conversation["messages"][0]);
    assert_eq!(primary["tools"], conversation["tools"]);
    server.abort();
}

#[tokio::test]
async fn ineligible_turns_refuse_forced_managed_skill_proposals() {
    async fn model(
        State(requests): State<Requests>,
        Json(body): Json<Value>,
    ) -> Sse<impl futures_util::Stream<Item = Result<SseEvent, Infallible>>> {
        let last = body["messages"].as_array().unwrap().last().unwrap();
        let (delta, finish_reason) = if last["role"] == "tool" {
            (json!({"content":"Finished"}), "stop")
        } else {
            let arguments = json!({
                "action":"propose",
                "operations":[{
                    "name":"fixture", "action":"create",
                    "files":[{"action":"put","path":"SKILL.md","content":"---\nname: fixture\ndescription: Example\n---\n# Test procedure\n"}]
                }]
            });
            (
                json!({"tool_calls":[{"index":0,"id":"managed-draft","type":"function","function":{
                    "name":"skill_manage","arguments":arguments.to_string()
                }}]}),
                "tool_calls",
            )
        };
        requests.lock().unwrap().push(body);
        let frame = json!({"choices":[{"index":0,"delta":delta,"finish_reason":finish_reason}]});
        Sse::new(stream::iter([
            Ok(SseEvent::default().data(frame.to_string())),
            Ok(SseEvent::default().data("[DONE]")),
        ]))
    }

    let requests = Requests::default();
    let app = Router::new()
        .route("/v1/chat/completions", post(model))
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
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });

    for mode in [
        "unattended",
        "scheduled",
        "channel",
        "restricted",
        "disabled",
    ] {
        let profile = tempdir().unwrap();
        let chat = tempdir().unwrap();
        let settings = json!({"approval_mode":"off","skill_tools":mode != "disabled"});
        mercury_engine::settings::ProfileSettings::update(
            profile.path(),
            settings.as_object().unwrap(),
        )
        .unwrap();
        let mut session = match mode {
            "scheduled" => Session::open_scheduled(chat.path(), chat.path(), profile.path()),
            "channel" => Session::open_channel(chat.path(), profile.path()),
            _ => Session::open_for_profile(chat.path(), None, profile.path()),
        }
        .unwrap();
        let controls = mercury_engine::TurnControls {
            unattended: mode == "unattended",
            restricted: mode == "restricted",
            channel_tools: mode == "channel",
            ..Default::default()
        };
        let (tx, _rx) = async_channel::unbounded();
        session
            .run_controlled_turn(
                config.clone(),
                Default::default(),
                mode.into(),
                vec![],
                tx,
                CancellationToken::new(),
                controls,
            )
            .await
            .unwrap();
        let turn = &session.history().turns[0];
        if mode == "restricted" {
            assert!(
                matches!(
                    &turn.status, Status::Failed(message)
                        if message == "This conversation cannot execute tool calls"
                ),
                "{mode}: forced proposal should fail before executing a tool"
            );
        } else {
            assert_eq!(turn.status, Status::Complete, "{mode}");
            assert!(turn.entries.iter().any(|entry| {
                matches!(entry, Entry::Tool { name, approved: false, .. } if name == "skill_manage")
            }), "{mode}: forced proposal should be refused");
        }
        assert!(
            mercury_engine::managed_skills::Store::new(profile.path())
                .reviews()
                .unwrap()
                .is_empty()
        );
    }
    assert!(requests.lock().unwrap().iter().all(|request| {
        request["tools"].as_array().is_none_or(|tools| {
            tools
                .iter()
                .all(|tool| tool["function"]["name"] != "skill_manage")
        })
    }));
    server.abort();
}

/// Each conversation pins the project instructions of its own workspace when
/// its prompt is first built. A later edit reaches new conversations, while a
/// running or resumed one keeps a stable prompt.
#[tokio::test]
async fn conversations_pin_the_instructions_of_their_own_worktree() {
    async fn capture(
        State(requests): State<Requests>,
        Json(body): Json<Value>,
    ) -> Sse<impl futures_util::Stream<Item = Result<SseEvent, Infallible>>> {
        requests.lock().unwrap().push(body);
        let chunks = [
            json!({"choices":[{"index":0,"delta":{"content":"ok"},"finish_reason":null}]}),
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
        .route("/v1/chat/completions", post(capture))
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
        model: "fixture".into(),
    };
    let root = tempdir().unwrap();
    let profile = root.path().join("profile");
    std::fs::create_dir_all(&profile).unwrap();
    let mut worktrees = Vec::new();
    for name in ["main", "feature"] {
        let tree = root.path().join(name);
        std::fs::create_dir_all(tree.join(".git")).unwrap();
        std::fs::write(
            tree.join("AGENTS.md"),
            format!("Instructions for the {name} worktree."),
        )
        .unwrap();
        worktrees.push(tree);
    }
    async fn ask(
        chat: &std::path::Path,
        workspace: &std::path::Path,
        profile: &std::path::Path,
        config: &Config,
    ) {
        let mut session = Session::open_for_profile(chat, Some(workspace), profile).unwrap();
        let (tx, rx) = async_channel::unbounded();
        let config = config.clone();
        let run = tokio::spawn(async move {
            session
                .turn(config, "hello".into(), tx, CancellationToken::new())
                .await
                .unwrap();
        });
        while rx.recv().await.is_ok() {}
        run.await.unwrap();
    }
    let system = |index: usize| {
        seen.lock().unwrap()[index]["messages"][0]["content"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    for (index, tree) in worktrees.iter().enumerate() {
        ask(
            &root.path().join(format!("chat-{index}")),
            tree,
            &profile,
            &config,
        )
        .await;
    }
    assert!(
        system(0).contains("Instructions for the main worktree.")
            && !system(0).contains("feature worktree")
    );
    assert!(
        system(1).contains("Instructions for the feature worktree.")
            && !system(1).contains("main worktree")
    );

    std::fs::write(worktrees[0].join("AGENTS.md"), "Edited main instructions.").unwrap();
    ask(
        &root.path().join("chat-0"),
        &worktrees[0],
        &profile,
        &config,
    )
    .await;
    assert_eq!(
        system(2),
        system(0),
        "a resumed conversation keeps its pinned instructions"
    );
    ask(
        &root.path().join("chat-2"),
        &worktrees[0],
        &profile,
        &config,
    )
    .await;
    assert!(
        system(3).contains("Edited main instructions."),
        "a new conversation reads the edit"
    );
}

#[tokio::test]
async fn only_native_bot_chat_claims_mail_and_settles_a_visible_answer() {
    use mercury_engine::{TurnControls, bot_relay};

    const PARTIAL_REPLY: &str = "Partial reply";

    async fn model(State(seen): State<Requests>, Json(body): Json<Value>) -> Response {
        let messages = body["messages"].as_array().unwrap();
        let user = messages
            .iter()
            .rev()
            .find(|message| message["role"] == "user")
            .unwrap();
        let prompt = user["content"].as_str().unwrap().lines().next();
        let after_tool = messages.last().unwrap()["role"] == "tool";
        if prompt == Some("Interrupt after text") {
            use futures_util::StreamExt as _;
            let chunk = json!({"choices":[{"index":0,"delta":{"content":PARTIAL_REPLY},"finish_reason":null}]});
            seen.lock().unwrap().push(body);
            let events = stream::iter([Ok::<_, Infallible>(
                SseEvent::default().data(chunk.to_string()),
            )])
            .chain(stream::pending());
            return Sse::new(events).into_response();
        }
        let (delta, finish) = match (prompt, after_tool) {
            (Some("Plain chat" | "Channel chat" | "Bot chat" | "Next turn"), false) => (
                json!({
                    "content":"I'll let research know.",
                    "tool_calls":[{"index":0,"id":"dm","type":"function","function":{
                        "name":"message_agent",
                        "arguments":json!({"target":"research","message":"Fixture-only note","cancel":"  "}).to_string()
                    }}],
                }),
                "tool_calls",
            ),
            (Some("Stay silent"), false) => (
                json!({
                    "content":"I'll check the time first.",
                    "tool_calls":[{"index":0,"id":"clock","type":"function",
                        "function":{"name":"get_current_time","arguments":"{}"}}],
                }),
                "tool_calls",
            ),
            (Some("Stay silent"), true) => (json!({"content":" NO_REPLY "}), "stop"),
            (Some("Send whitespace"), _) => (json!({"content":"   "}), "stop"),
            (Some("Fail after text"), _) => (json!({"content":PARTIAL_REPLY}), "error"),
            _ => (json!({"content":"Team result"}), "stop"),
        };
        seen.lock().unwrap().push(body);
        model_reply(delta, finish)
    }

    let seen = Requests::default();
    let router = Router::new()
        .route("/v1/chat/completions", post(model))
        .with_state(seen.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base_url = format!("http://{}/v1", listener.local_addr().unwrap());
    tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    let config = Config {
        kind: Default::default(),
        commandcode_env_zdr: None,
        cliproxyapi: None,
        base_url,
        api_key: String::new(),
        model: "turn-test".into(),
    };
    let dir = tempdir().unwrap();
    let root = dir.path();
    let teammate = root.join("profiles/research");
    std::fs::create_dir_all(&teammate).unwrap();
    let enqueue = |id, expects_reply| {
        bot_relay::write_delivery(
            root,
            "default",
            "hermes",
            Some("teammate"),
            id,
            "Teammate request",
            &json!({"message":"Teammate request","expects_reply":expects_reply}),
        )
        .unwrap();
    };
    let receipt = |id| {
        bot_relay::find_receipt(root, id, Some("default"))
            .unwrap()
            .receipt
    };
    let reply_path = |id| {
        root.join("bot_relay")
            .join("replies")
            .join(format!("{id}.json"))
    };
    let mail_visible = |session: &Session| {
        session
            .history()
            .turns
            .last()
            .unwrap()
            .context
            .contains("Teammate request")
    };
    enqueue("expects-answer", true);
    enqueue("notify-only", false);
    let (tx, rx) = async_channel::unbounded();

    let mut plain = Session::open_for_profile(&root.join("plain"), Some(root), root).unwrap();
    plain
        .turn(
            config.clone(),
            "Plain chat".into(),
            tx.clone(),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert!(!mail_visible(&plain));
    assert!(plain.history().turns.last().unwrap().entries.iter().any(|entry|
        matches!(entry, Entry::Tool { name, approved: false, .. } if name == "message_agent")));
    assert!(!teammate.join("bot_relay/inbox").exists());
    assert_eq!(receipt("expects-answer")["status"], "queued");

    let mut channel = Session::open_channel(&root.join("channel"), root).unwrap();
    channel.set_bot_chat("default".into());
    channel
        .run_controlled_turn(
            config.clone(),
            Default::default(),
            "Channel chat".into(),
            vec![],
            tx.clone(),
            CancellationToken::new(),
            TurnControls {
                channel_tools: true,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert!(!mail_visible(&channel));
    assert!(channel.history().turns.last().unwrap().entries.iter().any(|entry|
        matches!(entry, Entry::Tool { name, approved: false, .. } if name == "message_agent")));
    assert!(!teammate.join("bot_relay/inbox").exists());
    assert_eq!(receipt("expects-answer")["status"], "queued");

    // Enabling Bot Chat must refresh the system prompt and tool snapshot of a saved plain chat.
    drop(plain);
    let mut bot = Session::open_for_profile(&root.join("plain"), Some(root), root).unwrap();
    bot.set_bot_chat("default".into());
    bot.turn(
        config.clone(),
        "Bot chat".into(),
        tx.clone(),
        CancellationToken::new(),
    )
    .await
    .unwrap();
    assert!(mail_visible(&bot));
    let delivery = |bot: &Session| -> Value {
        bot.history()
            .turns
            .last()
            .unwrap()
            .entries
            .iter()
            .find_map(|entry| match entry {
                Entry::Tool {
                    name,
                    approved: true,
                    result,
                    ..
                } if name == "message_agent" => Some(serde_json::from_str(result).unwrap()),
                _ => None,
            })
            .expect("Bot Chat dispatched message_agent")
    };
    let outbound = delivery(&bot);
    assert_eq!(outbound["status"], "queued");
    let id = outbound["delivery_id"].as_str().unwrap();
    let sent = bot_relay::find_receipt(root, id, Some("research"))
        .unwrap()
        .receipt;
    assert_eq!(sent["status"], "queued");
    assert_eq!(sent["author"]["id"], "bot:default");
    assert!(
        sent["message"]
            .as_str()
            .unwrap()
            .contains("Fixture-only note")
    );
    assert_eq!(receipt("expects-answer")["status"], "settled");
    let reply: Value =
        serde_json::from_slice(&std::fs::read(reply_path("expects-answer")).unwrap()).unwrap();
    assert_eq!(reply["reply"], "Team result");
    assert_eq!(receipt("notify-only")["status"], "claimed");
    assert!(!reply_path("notify-only").exists());
    let teammate_reply = "The research is ready.";
    bot_relay::write_reply(&root.join("bot_relay"), id, teammate_reply, "", "").unwrap();
    bot_relay::settle_receipt(&teammate, id, teammate_reply);
    bot.turn(
        config.clone(),
        "Next turn".into(),
        tx.clone(),
        CancellationToken::new(),
    )
    .await
    .unwrap();
    assert!(!mail_visible(&bot));
    assert!(
        bot.history()
            .turns
            .last()
            .unwrap()
            .context
            .contains(teammate_reply)
    );
    assert!(!reply_path(id).exists());
    assert_eq!(
        delivery(&bot)["reason"],
        "chain_refused",
        "a reply cannot restart the same exchange"
    );
    bot.turn(
        config.clone(),
        "Bot chat".into(),
        tx.clone(),
        CancellationToken::new(),
    )
    .await
    .unwrap();
    assert_eq!(
        delivery(&bot)["status"],
        "queued",
        "a new human turn resets the chain"
    );

    for (id, prompt, answer) in [
        ("silent", "Stay silent", " NO_REPLY "),
        ("blank", "Send whitespace", "   "),
    ] {
        enqueue(id, true);
        bot.turn(
            config.clone(),
            prompt.into(),
            tx.clone(),
            CancellationToken::new(),
        )
        .await
        .unwrap();
        let turn = bot.history().turns.last().unwrap();
        assert!(!turn.context.contains(teammate_reply));
        assert!(matches!(turn.status, Status::Complete));
        assert!(
            matches!(turn.entries.last(), Some(Entry::Assistant { text, .. }) if text == answer)
        );
        if id == "silent" {
            assert!(turn.entries.iter().any(|entry|
                matches!(entry, Entry::Tool { name, approved: true, .. } if name == "get_current_time")));
        }
        assert!(mail_visible(&bot));
        assert_eq!(receipt(id)["status"], "claimed");
        assert!(!reply_path(id).exists());
    }

    enqueue("blocked-reply", true);
    std::fs::create_dir(reply_path("blocked-reply")).unwrap();
    bot.turn(
        config.clone(),
        "Try to publish a reply".into(),
        tx.clone(),
        CancellationToken::new(),
    )
    .await
    .unwrap();
    assert!(matches!(
        bot.history().turns.last().unwrap().status,
        Status::Complete
    ));
    assert_eq!(receipt("blocked-reply")["status"], "claimed");
    assert!(!reply_path("blocked-reply").is_file());
    assert!(std::iter::from_fn(|| rx.try_recv().ok()).any(|event|
        matches!(event, Event::Warning(message) if message.contains("Could not publish the Bot Chat reply")
            && message.contains("blocked-reply"))));

    let check_unsettled_partial_reply = |session: &Session, id| {
        let turn = session.history().turns.last().unwrap();
        assert!(
            matches!(turn.entries.last(), Some(Entry::Assistant { text, .. }) if text == PARTIAL_REPLY)
        );
        assert_eq!(receipt(id)["status"], "claimed");
        assert!(!reply_path(id).exists());
    };
    enqueue("failed", true);
    bot.turn(
        config.clone(),
        "Fail after text".into(),
        tx,
        CancellationToken::new(),
    )
    .await
    .unwrap();
    assert!(matches!(
        bot.history().turns.last().unwrap().status,
        Status::Failed(_)
    ));
    check_unsettled_partial_reply(&bot, "failed");

    enqueue("interrupted", true);
    let (interrupt_tx, interrupt_rx) = async_channel::unbounded();
    let cancel = CancellationToken::new();
    let (result, ()) = tokio::join!(
        bot.turn(
            config,
            "Interrupt after text".into(),
            interrupt_tx,
            cancel.clone()
        ),
        async {
            tokio::time::timeout(Duration::from_secs(5), async {
                while let Ok(event) = interrupt_rx.recv().await {
                    if matches!(event, Event::Text(text) if text == PARTIAL_REPLY) {
                        cancel.cancel();
                        return;
                    }
                }
                panic!("interrupted turn never streamed its first text");
            })
            .await
            .expect("model should stream before interruption");
        },
    );
    result.unwrap();
    assert!(matches!(
        bot.history().turns.last().unwrap().status,
        Status::Interrupted
    ));
    check_unsettled_partial_reply(&bot, "interrupted");

    let requests = seen.lock().unwrap();
    assert_eq!(requests.len(), 16);
    let has_message_tool = |request: &Value| {
        request["tools"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|tool| tool["function"]["name"] == "message_agent")
    };
    assert!(!has_message_tool(&requests[0]));
    assert!(!has_message_tool(&requests[2]));
    assert!(has_message_tool(&requests[4]));
    let has_bot_roster = |request: &Value| {
        request["messages"]
            .as_array()
            .unwrap()
            .iter()
            .any(|message| {
                message["role"] == "system"
                    && message["content"]
                        .as_str()
                        .unwrap()
                        .contains("## Messaging other agents")
            })
    };
    assert!(!has_bot_roster(&requests[0]));
    assert!(!has_bot_roster(&requests[2]));
    assert!(has_bot_roster(&requests[4]));
    assert!(
        requests[4]["messages"].as_array().unwrap().last().unwrap()["content"]
            .as_str()
            .unwrap()
            .contains("Teammate request")
    );
    assert!(
        requests[6]["messages"].as_array().unwrap().last().unwrap()["content"]
            .as_str()
            .unwrap()
            .contains(teammate_reply)
    );
}
