use super::*;

/// A rewind applies to the open conversation, not only to its saved copy.
#[tokio::test]
async fn the_next_turn_after_a_rewind_neither_sends_nor_restores_removed_turns() {
    let requests = Arc::new(StdMutex::new(Vec::<String>::new()));
    let captured = requests.clone();
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        axum::serve(listener, Router::new().route("/v1/chat/completions", post(move |body: String| {
            lock(&captured).push(body);
            async {
                ([(header::CONTENT_TYPE, "text/event-stream")],
                    "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"done\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n")
            }
        }))).await.unwrap();
    });
    let directory = tempfile::tempdir().unwrap();
    let gateway = Gateway::start(GatewayConfig::new(
        directory.path(),
        Config {
            kind: Default::default(),
            commandcode_env_zdr: None,
            cliproxyapi: None,
            base_url: format!("http://{address}/v1"),
            model: "fixture".into(),
            api_key: String::new(),
        },
    ))
    .await
    .unwrap();
    let shared = &gateway.shared;
    let peer = Peer {
        id: "rewinder".into(),
        events: Arc::default(),
        stop: CancellationToken::new(),
        canonical: true,
        local_native: true,
        provider_admin: true,
        verified_identity: None,
        member: None,
        principal: None,
        allow_unattached: false,
    };
    let created = shared
        .create(&json!({"source":"gui"}), &peer)
        .await
        .unwrap_or_else(|e| panic!("{}", e.message));
    let sid = created["session_id"].as_str().unwrap().to_owned();
    let session = shared
        .session(&sid)
        .await
        .unwrap_or_else(|e| panic!("{}", e.message));
    peer.subscribe(&session, &sid);
    let say = async |text: &str| {
        shared
            .submit(
                &json!({"session_id":sid,"text":text,"submission_id":text}),
                &peer,
            )
            .await
            .unwrap_or_else(|e| panic!("{}", e.message));
        tokio::time::timeout(Duration::from_secs(10), async {
            while lock(&session.view).running {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
    };
    for text in ["kept-turn", "removed-turn-one", "removed-turn-two"] {
        say(text).await;
    }
    // A Python memory provider had not received the last turn yet.
    {
        let mut view = lock(&session.view);
        let mut next = view.authority.clone();
        next.receipts.back_mut().unwrap().python_delivery =
            Some(python_memory::PythonDelivery::Pending);
        next.persist(&session.writer, None).unwrap();
        view.authority = next;
    }
    let before = shared.snapshot(&session, &peer, false);
    shared.mutate(&json!({"session_id":sid,"operation":"rewind","request_id":"once","payload":{"keep_turns":1},
        "expected_revision":before["revision"],"expected_generation":before["execution_generation"]}), &peer, true)
        .await.unwrap_or_else(|e| panic!("{}", e.message));
    assert_eq!(
        lock(&session.view)
            .authority
            .receipts
            .back()
            .unwrap()
            .python_delivery,
        Some(python_memory::PythonDelivery::Ineligible)
    );
    lock(&requests).clear();
    say("after-rewind").await;
    assert!(
        !lock(&requests)
            .iter()
            .any(|body| body.contains("removed-turn")),
        "{requests:?}"
    );
    let saved = mercury_engine::conversation_json(&session.dir)
        .unwrap()
        .unwrap();
    let prompts: Vec<_> = saved["turns"]
        .as_array()
        .unwrap()
        .iter()
        .map(|turn| turn["prompt"].as_str().unwrap())
        .collect();
    assert_eq!(prompts, ["kept-turn", "after-rewind"]);
    // Each turn has a prompt and an answer. Rows 3 through 6 belonged to removed turns.
    let url = format!("{}/api/sessions/{sid}/messages", gateway.http_url());
    let client = reqwest::Client::new();
    let read = async |suffix: &str| {
        client
            .get(format!("{url}{suffix}"))
            .bearer_auth(gateway.token())
            .send()
            .await
            .unwrap()
    };
    assert_eq!(read("/3").await.status(), StatusCode::NOT_FOUND);
    let current = read("").await.json::<Value>().await.unwrap();
    let ids = |rows: &[Value]| {
        rows.iter()
            .map(|row| row["row_id"].as_u64().unwrap())
            .collect::<Vec<_>>()
    };
    assert_eq!(ids(current["messages"].as_array().unwrap()), [1, 2, 7, 8]);
    assert_eq!(
        read("/7").await.json::<Value>().await.unwrap()["message"]["content"],
        "after-rewind"
    );
    assert_eq!(read("/6").await.status(), StatusCode::NOT_FOUND);
    let newest = read("?order=latest&limit=2")
        .await
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(ids(newest["messages"].as_array().unwrap()), [7, 8]);
    let cursor = newest["pagination"]["next_cursor"].as_str().unwrap();
    let older = read(&format!("?order=latest&limit=2&before_cursor={cursor}"))
        .await
        .error_for_status()
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(ids(older["messages"].as_array().unwrap()), [1, 2]);
    assert_eq!(older["pagination"]["has_more"], false);

    // Replay the last admission as the active run with an out-of-date epoch.
    let admission = {
        let mut view = lock(&session.view);
        let id = view.authority.receipts.back().unwrap().id.clone();
        view.running = true;
        view.current_admission = Some(id.clone());
        id
    };
    let replay = shared
        .http_run_snapshot(&sid, &admission, 0, Some("stale"))
        .await
        .unwrap();
    assert_eq!(ids(replay["messages"].as_array().unwrap()), [7, 8]);
    {
        let mut view = lock(&session.view);
        view.running = false;
        view.current_admission = None;
    }

    // Crossing the first rewind must carry its gap forward even after reopening.
    let before = shared.snapshot(&session, &peer, false);
    shared.mutate(&json!({"session_id":sid,"operation":"rewind","request_id":"again","payload":{"keep_turns":0},
        "expected_revision":before["revision"],"expected_generation":before["execution_generation"]}), &peer, true)
        .await.unwrap_or_else(|e| panic!("{}", e.message));
    say("replacement").await;
    let saved = read_record(&session.dir).unwrap();
    assert_eq!(
        ids(&transcript(&sid, &saved.history, saved.authority.as_ref())),
        [9, 10]
    );
    assert_eq!(read("/7").await.status(), StatusCode::NOT_FOUND);
    assert_eq!(
        read("/9").await.json::<Value>().await.unwrap()["message"]["content"],
        "replacement"
    );
    assert_eq!(
        read(&format!("?order=latest&limit=2&before_cursor={cursor}"))
            .await
            .status(),
        StatusCode::BAD_REQUEST
    );
    gateway.shutdown().await.unwrap();
    server.abort();
}
