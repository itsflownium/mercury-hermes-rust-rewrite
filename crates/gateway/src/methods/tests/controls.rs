use super::*;

#[tokio::test]
async fn session_control_reads_idle_and_drives_the_live_loop_state() {
    let dir = tempfile::tempdir().unwrap();
    let config = Config {
        base_url: "http://127.0.0.1:1/v1".into(),
        model: "fixture".into(),
        api_key: String::new(),
        ..Default::default()
    };
    let gateway = Gateway::start(GatewayConfig::new(dir.path(), config))
        .await
        .unwrap();
    let local = peer(true);
    let call =
        async |method: &str, params: Value| gateway.shared.dispatch(method, &params, &local).await;
    let sid = call("session.create", json!({"title":"Chat"}))
        .await
        .unwrap()["session_id"]
        .as_str()
        .unwrap()
        .to_owned();
    call("session.resume", json!({"session_id":sid}))
        .await
        .unwrap();

    // Idle read returns the upstream snapshot shape with empty state.
    let idle = call("session.control.read", json!({"session_id":sid}))
        .await
        .unwrap();
    assert_eq!(idle["control"]["goal"], Value::Null);
    assert_eq!(idle["control"]["heartbeat"], Value::Null);
    assert_eq!(idle["control"]["loop"], Value::Null);
    assert_eq!(idle["control"]["revision"], "");
    assert_eq!(idle["control"]["updated_at"].as_f64(), Some(0.0));

    // Shape probes with {} fail on missing parameters, never -32601.
    let probe = call("session.control", json!({})).await.unwrap_err();
    assert_eq!(probe.code, 4004);
    assert!(
        probe.message.contains("action is required"),
        "{}",
        probe.message
    );
    let probe = call("session.control.read", json!({})).await.unwrap_err();
    assert_ne!(probe.code, -32601);
    assert!(probe.message.contains("session_id"), "{}", probe.message);

    // Unknown sessions error like prompt.receipt siblings (4004 not_found).
    let missing = call(
        "session.control.read",
        json!({"session_id":"missing-session"}),
    )
    .await
    .unwrap_err();
    assert_eq!(missing.code, 4004);
    assert_eq!(missing.data["reason"], "not_found");
    let missing = call(
        "session.control",
        json!({"session_id":"missing-session","action":"loop.pause"}),
    )
    .await
    .unwrap_err();
    assert_eq!(missing.code, 4004);
    assert_eq!(missing.data["reason"], "not_found");

    // Set a loop through the same slash path real clients use.
    let started = call(
        "slash.exec",
        json!({"session_id":sid,"command":"/loop every 1h fixture loop --later --forever"}),
    )
    .await
    .unwrap();
    assert_eq!(started["result"]["loop"]["status"], "running");
    let active = call("session.control.read", json!({"session_id":sid}))
        .await
        .unwrap()["control"]
        .clone();
    assert_eq!(active["loop"]["status"], "active");
    assert_eq!(active["loop"]["prompt"], "fixture loop");
    assert_eq!(active["loop"]["mode"], "interval");
    assert_eq!(active["loop"]["interval_seconds"].as_f64(), Some(3600.0));
    assert!(
        active["loop"]["next_due_at"]
            .as_f64()
            .is_some_and(|due| due > 0.0)
    );
    assert!(!active["revision"].as_str().unwrap().is_empty());
    let reread = call("session.control.read", json!({"session_id":sid}))
        .await
        .unwrap()["control"]
        .clone();
    assert_eq!(reread["revision"], active["revision"]);

    // loop.pause mutates the live loop state: the slash accessor real
    // clients (and the scheduler's due check) read now reports paused.
    let paused = call(
        "session.control",
        json!({"session_id":sid,"action":"loop.pause"}),
    )
    .await
    .unwrap();
    assert_eq!(paused["control"]["loop"]["status"], "paused");
    assert_eq!(
        paused["control"]["loop"]["paused_reason"],
        "Paused by the operator"
    );
    assert_eq!(paused["dispatch"]["type"], "exec");
    assert!(
        paused["dispatch"]["output"]
            .as_str()
            .unwrap()
            .contains("paused")
    );
    assert_eq!(paused["dispatch"]["notice"], Value::Null);
    assert_eq!(paused["dispatch"]["message"], Value::Null);
    assert_eq!(paused["dispatch"]["display"], Value::Null);
    let slash = call(
        "slash.exec",
        json!({"session_id":sid,"command":"/loop status"}),
    )
    .await
    .unwrap();
    assert_eq!(slash["result"]["loop"]["status"], "paused");
    let read_back = call("session.control.read", json!({"session_id":sid}))
        .await
        .unwrap()["control"]
        .clone();
    assert_eq!(read_back["loop"]["status"], "paused");
    assert_ne!(read_back["revision"], active["revision"]);

    let resumed = call(
        "session.control",
        json!({"session_id":sid,"action":"loop.resume"}),
    )
    .await
    .unwrap();
    assert_eq!(resumed["control"]["loop"]["status"], "active");

    // Goal actions drive the local goal state; over a plain loop they
    // leave it alone. Heartbeat has no local equivalent: refuse, never fake.
    for action in ["goal.pause", "goal.resume", "goal.clear", "goal.unwait"] {
        let acted = call("session.control", json!({"session_id":sid,"action":action}))
            .await
            .unwrap();
        assert_eq!(acted["control"]["goal"], Value::Null, "{action}");
        assert_eq!(acted["control"]["loop"]["status"], "active", "{action}");
    }
    let subgoal = call(
        "session.control",
        json!({"session_id":sid,"action":"subgoal.clear"}),
    )
    .await
    .unwrap_err();
    assert_eq!(subgoal.data["reason"], "goal_inactive");
    for action in ["heartbeat.pause", "heartbeat.resume", "heartbeat.clear"] {
        let refused = call("session.control", json!({"session_id":sid,"action":action}))
            .await
            .unwrap_err();
        assert_eq!(refused.code, 4001, "{action}");
        assert_eq!(refused.data["reason"], "unsupported_control", "{action}");
    }
    let unknown = call(
        "session.control",
        json!({"session_id":sid,"action":"loop.explode"}),
    )
    .await
    .unwrap_err();
    assert_eq!(unknown.code, 4004);
    assert!(
        unknown.message.contains("unknown action"),
        "{}",
        unknown.message
    );
    let gate = call(
        "session.control",
        json!({"session_id":sid,"action":"goal.gate.add"}),
    )
    .await
    .unwrap_err();
    assert_eq!(gate.code, 4004);

    // Stop hides the loop from the snapshot, as upstream cleared state does.
    let stopped = call(
        "session.control",
        json!({"session_id":sid,"action":"loop.stop"}),
    )
    .await
    .unwrap();
    assert_eq!(stopped["control"]["loop"], Value::Null);
    assert_eq!(stopped["control"]["revision"], "");
    let slash = call(
        "slash.exec",
        json!({"session_id":sid,"command":"/loop status"}),
    )
    .await
    .unwrap();
    assert_eq!(slash["result"]["loop"]["status"], "stopped");
    gateway.shutdown().await.unwrap();
}

#[tokio::test]
async fn goal_control_words_win_over_trailing_text_and_refuse_bad_counts() {
    let dir = tempfile::tempdir().unwrap();
    let config = Config {
        base_url: "http://127.0.0.1:1/v1".into(),
        model: "fixture".into(),
        api_key: String::new(),
        ..Default::default()
    };
    let gateway = Gateway::start(GatewayConfig::new(dir.path(), config))
        .await
        .unwrap();
    let local = peer(true);
    let call =
        async |method: &str, params: Value| gateway.shared.dispatch(method, &params, &local).await;
    let sid = call("session.create", json!({"title":"Chat"}))
        .await
        .unwrap()["session_id"]
        .as_str()
        .unwrap()
        .to_owned();
    call("session.resume", json!({"session_id":sid}))
        .await
        .unwrap();

    // `status please` reports the goal and says what it ignored; it does not
    // set an objective.
    let status = call(
        "slash.exec",
        json!({"session_id":sid,"command":"/goal status please"}),
    )
    .await
    .unwrap();
    let output = status["result"]["output"].as_str().unwrap();
    assert!(output.contains("No loop or goal is set"), "{output}");
    assert!(output.contains("ignored 'please'"), "{output}");

    // A signed count is a count: out-of-range ones are refused, never read
    // as a bare resume or as goal text.
    for invalid in [
        "/goal continue 0",
        "/goal continue -1",
        "/goal resume +5000",
    ] {
        let refused = call("slash.exec", json!({"session_id":sid,"command":invalid}))
            .await
            .unwrap_err();
        assert_eq!(refused.code, -32602, "{invalid}");
    }

    // A bare continuation needs a goal to act on.
    let missing = call(
        "slash.exec",
        json!({"session_id":sid,"command":"/goal continue"}),
    )
    .await
    .unwrap_err();
    assert_eq!(missing.data["reason"], "goal_inactive");
    gateway.shutdown().await.unwrap();
}

#[tokio::test]
async fn subagent_tail_pages_the_persisted_child_transcript() {
    use mercury_engine::subagents::Progress;

    let dir = tempfile::tempdir().unwrap();
    let library = Library::open(dir.path()).unwrap();
    let parent = library.create_session(None, Some("Parent")).unwrap();
    let child = "fixture-child";
    let child_dir = dir.path().join("subagents").join(child);
    let mut history = History::default();
    history.turns.push(mercury_engine::Turn {
        prompt: "child prompt".into(),
        attachments: Vec::new(),
        context: String::new(),
        model: "fixture".into(),
        entries: vec![Entry::Assistant {
            text: "child answer".into(),
            calls: Vec::new(),
            continuation: None,
        }],
        status: mercury_engine::Status::Complete,
        message_times: Vec::new(),
    });
    mercury_engine::create_conversation(&child_dir, &history).unwrap();
    let rows = std::collections::BTreeMap::from([(
        child.to_owned(),
        Progress {
            id: child.to_owned(),
            delegation_id: "batch".into(),
            status: "completed".into(),
            session_dir: child_dir,
            ..Default::default()
        },
    )]);
    std::fs::write(
        parent.directory.join("delegations.json"),
        serde_json::to_vec(&rows).unwrap(),
    )
    .unwrap();

    let config = Config {
        base_url: "http://127.0.0.1:1/v1".into(),
        model: "fixture".into(),
        ..Default::default()
    };
    let gateway = Gateway::start(GatewayConfig::new(dir.path(), config))
        .await
        .unwrap();
    let local = peer(true);
    gateway
        .shared
        .dispatch("session.resume", &json!({"session_id":parent.id}), &local)
        .await
        .unwrap();
    let recent = gateway
        .shared
        .dispatch(
            "subagent.tail",
            &json!({"session_id":parent.id,"subagent_id":child,"limit":1}),
            &local,
        )
        .await
        .unwrap();
    assert_eq!(recent["lines"][0]["text"], "child answer");
    assert_eq!(recent["count"], 1);
    assert_eq!(recent["has_more"], true);
    let earlier = gateway.shared.dispatch("subagent.tail",
        &json!({"session_id":parent.id,"subagent_id":child,"limit":1,"before_cursor":recent["next_cursor"]}), &local,
    ).await.unwrap();
    assert_eq!(earlier["lines"][0]["text"], "child prompt");
    assert_eq!(earlier["has_more"], false);
    gateway.shutdown().await.unwrap();
}

#[tokio::test]
async fn stale_native_grant_cannot_control_children() {
    use crate::permissions::{Principal, SessionGrant, SessionOperation};

    let dir = tempfile::tempdir().unwrap();
    let config = Config {
        base_url: "http://127.0.0.1:1/v1".into(),
        model: "fixture".into(),
        ..Default::default()
    };
    let gateway = Gateway::start(GatewayConfig::new(dir.path(), config))
        .await
        .unwrap();
    let mut local = peer(true);
    let created = gateway
        .shared
        .dispatch("session.create", &json!({"title":"Children"}), &local)
        .await
        .unwrap();
    let sid = created["session_id"].as_str().unwrap();
    gateway
        .shared
        .dispatch("session.resume", &json!({"session_id":sid}), &local)
        .await
        .unwrap();
    local.principal = Some(Principal::scoped_at_route(
        gateway.shared.profile_name.clone(),
        SessionGrant {
            actor: "fixture".into(),
            sessions: [sid.to_owned()].into(),
            operations: [SessionOperation::Control].into(),
        },
        crate::peer_routes::initial_route_generation() + 1,
    ));
    let params = json!({"session_id":sid,"subagent_id":"child","text":"Focus here"});
    // Exercise the handler fence after dispatch and attachment.
    let interrupted = gateway
        .shared
        .subagent_interrupt(&params, &local)
        .await
        .unwrap_err();
    let steered = gateway
        .shared
        .subagent_steer(&params, &local)
        .await
        .unwrap_err();
    assert_eq!(interrupted.data["reason"], "stale_route");
    assert_eq!(steered.data["reason"], "stale_route");
    gateway.shutdown().await.unwrap();
}

#[tokio::test]
async fn concurrent_delegation_pauses_leave_flag_and_ledgers_agreed() {
    let dir = tempfile::tempdir().unwrap();
    let config = Config {
        base_url: "http://127.0.0.1:1/v1".into(),
        model: "fixture".into(),
        api_key: String::new(),
        ..Default::default()
    };
    let gateway = Gateway::start(GatewayConfig::new(dir.path(), config))
        .await
        .unwrap();
    let local = peer(true);
    let call =
        async |method: &str, params: Value| gateway.shared.dispatch(method, &params, &local).await;
    let sid = call("session.create", json!({"title":"Pauses"}))
        .await
        .unwrap()["session_id"]
        .as_str()
        .unwrap()
        .to_owned();
    call("session.resume", json!({"session_id":sid}))
        .await
        .unwrap();

    let live = gateway.shared.session(&sid).await.unwrap();
    let flag = || {
        gateway
            .shared
            .delegation_paused
            .load(std::sync::atomic::Ordering::SeqCst)
    };

    for paused in [true, false] {
        assert_eq!(flag(), !paused);
        assert_eq!(live.delegations.is_paused(), !paused);
        let sessions = gateway.shared.sessions.lock().await;
        let shared = gateway.shared.clone();
        let dispatch = tokio::spawn(async move {
            let params = json!({"paused": paused});
            let peer = peer(true);
            shared.dispatch("delegation.pause", &params, &peer).await
        });
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
        for _ in 0..100 {
            assert_eq!(
                flag(),
                !paused,
                "pause flag moved while the sessions lock was held"
            );
            assert!(
                !dispatch.is_finished(),
                "pause dispatch finished while the sessions lock was held"
            );
            if tokio::time::Instant::now() >= deadline {
                panic!(
                    "spawned delegation.pause dispatch did not reach the sessions lock await within the bounded yields while the lock was held"
                );
            }
            tokio::task::yield_now().await;
        }
        drop(sessions);
        dispatch.await.unwrap().unwrap();
        assert_eq!(flag(), paused);
        assert_eq!(live.delegations.is_paused(), paused);
    }

    for _ in 0..4 {
        let race = |paused: bool| {
            let shared = gateway.shared.clone();
            let peer = peer(true);
            tokio::spawn(async move {
                let params = json!({"paused": paused});
                shared.dispatch("delegation.pause", &params, &peer).await
            })
        };
        let (pausing, unpausing) = (race(true), race(false));
        pausing.await.unwrap().unwrap();
        unpausing.await.unwrap().unwrap();
        let flag = gateway
            .shared
            .delegation_paused
            .load(std::sync::atomic::Ordering::SeqCst);
        let sessions = gateway.shared.sessions.lock().await;
        assert!(!sessions.is_empty());
        for session in sessions.values() {
            assert_eq!(session.delegations.is_paused(), flag);
        }
    }
    gateway.shutdown().await.unwrap();
}

#[tokio::test]
async fn session_control_drives_the_goal_lifecycle_and_it_survives_a_restart() {
    use crate::session_loop::{LoopCommand, LoopSpec};

    let dir = tempfile::tempdir().unwrap();
    let config = Config {
        base_url: "http://127.0.0.1:1/v1".into(),
        model: "fixture".into(),
        api_key: String::new(),
        ..Default::default()
    };
    let gateway = Gateway::start(GatewayConfig::new(dir.path(), config))
        .await
        .unwrap();
    let local = peer(true);
    let call =
        async |method: &str, params: Value| gateway.shared.dispatch(method, &params, &local).await;
    let sid = call("session.create", json!({"title":"Goal control"}))
        .await
        .unwrap()["session_id"]
        .as_str()
        .unwrap()
        .to_owned();
    call("session.resume", json!({"session_id":sid}))
        .await
        .unwrap();

    // A goal through the same start path /goal uses; due in an hour so
    // the scheduler cannot fire a wakeup into this test.
    let session = gateway.shared.session(&sid).await.unwrap();
    let mut spec = LoopSpec::goal("Ship the fixture".into());
    spec.later = true;
    spec.interval_ms = Some(3_600_000);
    let started = gateway
        .shared
        .control_session_loop(session.clone(), LoopCommand::Start(spec), None, None)
        .await
        .unwrap();
    assert!(
        started["output"]
            .as_str()
            .unwrap()
            .starts_with("Goal running"),
        "{}",
        started["output"]
    );
    drop(session);

    let active = call("session.control.read", json!({"session_id":sid}))
        .await
        .unwrap()["control"]
        .clone();
    assert_eq!(active["goal"]["title"], "Ship the fixture");
    assert_eq!(active["goal"]["status"], "active");
    assert_eq!(active["goal"]["turns_used"], 0);
    assert_eq!(active["goal"]["max_turns"], 20);
    assert_eq!(active["goal"]["subgoals"], json!([]));
    assert_eq!(active["goal"]["gates"], json!([]));
    assert_eq!(active["goal"]["contract"]["outcome"], "");
    assert_eq!(active["goal"]["criteria"].as_array().unwrap().len(), 1);
    assert_eq!(active["goal"]["criteria"][0]["text"], "Ship the fixture");
    assert_eq!(active["goal"]["criteria"][0]["evidence"], Value::Null);
    assert_eq!(active["goal"]["revision"], 1);
    assert_eq!(active["goal"]["parked"], Value::Null);
    assert!(active["goal"].get("wait_barrier").is_none());
    assert!(!active["revision"].as_str().unwrap().is_empty());
    assert!(
        active["updated_at"]
            .as_f64()
            .is_some_and(|updated| updated > 0.0)
    );
    let reread = call("session.control.read", json!({"session_id":sid}))
        .await
        .unwrap()["control"]
        .clone();
    assert_eq!(reread["revision"], active["revision"]);

    // Subgoal edits append criteria; the snapshot revision moves with them.
    let added = call(
        "session.control",
        json!({"session_id":sid,"action":"subgoal.add","args":{"text":"  Tests pass  "}}),
    )
    .await
    .unwrap();
    assert_eq!(added["dispatch"]["type"], "exec");
    assert_eq!(added["control"]["goal"]["subgoals"], json!(["Tests pass"]));
    assert_eq!(
        added["control"]["goal"]["criteria"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert_eq!(
        added["control"]["goal"]["criteria"][1]["text"],
        "Tests pass"
    );
    assert_eq!(added["control"]["goal"]["revision"], 2);
    assert_ne!(added["control"]["revision"], active["revision"]);

    // Kept validation: blank text and a zero index never reach the state.
    let blank = call(
        "session.control",
        json!({"session_id":sid,"action":"subgoal.add","args":{"text":"  "}}),
    )
    .await
    .unwrap_err();
    assert_eq!(blank.code, 4004);
    let zero = call(
        "session.control",
        json!({"session_id":sid,"action":"subgoal.remove","args":{"index":0}}),
    )
    .await
    .unwrap_err();
    assert_eq!(zero.code, 4004);
    let bounds = call(
        "session.control",
        json!({"session_id":sid,"action":"subgoal.remove","args":{"index":99}}),
    )
    .await
    .unwrap_err();
    assert_eq!(bounds.data["reason"], "invalid_params");
    assert!(
        bounds.message.contains("Choose a criterion"),
        "{}",
        bounds.message
    );

    // Pause suspends the goal and drops any barrier; resume reactivates it.
    let paused = call(
        "session.control",
        json!({"session_id":sid,"action":"goal.pause"}),
    )
    .await
    .unwrap();
    assert_eq!(paused["control"]["goal"]["status"], "paused");
    assert_eq!(
        paused["control"]["goal"]["paused_reason"],
        "Paused by the operator"
    );
    assert_eq!(paused["control"]["goal"]["parked"], Value::Null);
    assert_eq!(paused["control"]["loop"]["status"], "paused");
    let unwaited = call(
        "session.control",
        json!({"session_id":sid,"action":"goal.unwait"}),
    )
    .await
    .unwrap();
    assert_eq!(unwaited["control"]["goal"]["status"], "paused");

    let resumed = call(
        "session.control",
        json!({"session_id":sid,"action":"goal.resume"}),
    )
    .await
    .unwrap();
    assert_eq!(resumed["control"]["goal"]["status"], "active");
    assert_eq!(resumed["control"]["goal"]["parked"], Value::Null);
    // Re-pause at once so no wakeup can fire into the rest of the test.
    call(
        "session.control",
        json!({"session_id":sid,"action":"goal.pause"}),
    )
    .await
    .unwrap();

    // Subgoal indexes count added criteria: 1 is the first added one.
    let removed = call(
        "session.control",
        json!({"session_id":sid,"action":"subgoal.remove","args":{"index":1}}),
    )
    .await
    .unwrap();
    assert_eq!(removed["control"]["goal"]["subgoals"], json!([]));
    assert_eq!(
        removed["control"]["goal"]["criteria"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    call(
        "session.control",
        json!({"session_id":sid,"action":"subgoal.add","args":{"text":"Announce it"}}),
    )
    .await
    .unwrap();
    let cleared = call(
        "session.control",
        json!({"session_id":sid,"action":"subgoal.clear"}),
    )
    .await
    .unwrap();
    assert_eq!(
        cleared["control"]["goal"]["criteria"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    let bounds = call(
        "session.control",
        json!({"session_id":sid,"action":"subgoal.remove","args":{"index":1}}),
    )
    .await
    .unwrap_err();
    assert_eq!(bounds.data["reason"], "invalid_params");

    // The goal persists inside the loop state across a gateway restart.
    gateway.shutdown().await.unwrap();
    let config2 = Config {
        base_url: "http://127.0.0.1:1/v1".into(),
        model: "fixture".into(),
        api_key: String::new(),
        ..Default::default()
    };
    let gateway2 = Gateway::start(GatewayConfig::new(dir.path(), config2))
        .await
        .unwrap();
    let local2 = peer(true);
    gateway2
        .shared
        .dispatch("session.resume", &json!({"session_id":sid}), &local2)
        .await
        .unwrap();
    let restored = gateway2
        .shared
        .dispatch("session.control.read", &json!({"session_id":sid}), &local2)
        .await
        .unwrap()["control"]
        .clone();
    assert_eq!(restored["goal"]["title"], "Ship the fixture");
    assert_eq!(restored["goal"]["status"], "paused");
    assert_eq!(restored["goal"]["criteria"].as_array().unwrap().len(), 1);
    assert_eq!(restored["goal"]["criteria"][0]["text"], "Ship the fixture");

    // Clear removes the goal; a later resume has nothing to resume.
    let cleared = gateway2
        .shared
        .dispatch(
            "session.control",
            &json!({"session_id":sid,"action":"goal.clear"}),
            &local2,
        )
        .await
        .unwrap();
    assert_eq!(cleared["control"]["goal"], Value::Null);
    assert_eq!(cleared["control"]["loop"], Value::Null);
    assert_eq!(cleared["control"]["revision"], "");
    let resumed = gateway2
        .shared
        .dispatch(
            "session.control",
            &json!({"session_id":sid,"action":"goal.resume"}),
            &local2,
        )
        .await
        .unwrap();
    assert_eq!(resumed["control"]["goal"], Value::Null);
    gateway2.shutdown().await.unwrap();
}

#[tokio::test]
async fn a_goal_dismissal_rechecks_the_snapshot_it_was_offered_on() {
    use crate::session_loop::{LoopCommand, LoopSpec};

    let dir = tempfile::tempdir().unwrap();
    let config = Config {
        base_url: "http://127.0.0.1:1/v1".into(),
        model: "fixture".into(),
        api_key: String::new(),
        ..Default::default()
    };
    let gateway = Gateway::start(GatewayConfig::new(dir.path(), config))
        .await
        .unwrap();
    let local = peer(true);
    let call =
        async |method: &str, params: Value| gateway.shared.dispatch(method, &params, &local).await;
    let sid = call("session.create", json!({"title":"Goal dismiss"}))
        .await
        .unwrap()["session_id"]
        .as_str()
        .unwrap()
        .to_owned();
    call("session.resume", json!({"session_id":sid}))
        .await
        .unwrap();
    let start = async |objective: &str| {
        let session = gateway.shared.session(&sid).await.unwrap();
        let mut spec = LoopSpec::goal(objective.into());
        spec.later = true;
        spec.interval_ms = Some(3_600_000);
        gateway
            .shared
            .control_session_loop(session, LoopCommand::Start(spec), None, None)
            .await
            .unwrap();
    };
    start("Ship the fixture").await;

    let offered = call("session.control.read", json!({"session_id":sid}))
        .await
        .unwrap()["control"]
        .clone();
    let revision = offered["revision"].as_str().unwrap().to_owned();
    assert!(!revision.is_empty());

    // A revision that is not a non-empty string never reaches the state.
    for bad in [json!(7), json!(""), json!("   ")] {
        let refused = call(
            "session.control",
            json!({"session_id":sid,"action":"goal.clear","args":{"revision":bad}}),
        )
        .await
        .unwrap_err();
        assert_eq!(refused.code, 4004, "{bad}");
    }

    // A snapshot that no longer describes this goal cannot clear it.
    let stale = call(
        "session.control",
        json!({"session_id":sid,"action":"goal.clear","args":{"revision":"not-the-goal"}}),
    )
    .await
    .unwrap_err();
    assert_eq!(stale.code, 4001);
    assert_eq!(stale.data["reason"], "stale_goal");
    assert_eq!(
        call("session.control.read", json!({"session_id":sid}))
            .await
            .unwrap()["control"]["goal"]["title"],
        "Ship the fixture"
    );

    // The goal clears on the revision it was offered on.
    let cleared = call(
        "session.control",
        json!({"session_id":sid,"action":"goal.clear","args":{"revision":revision}}),
    )
    .await
    .unwrap();
    assert_eq!(cleared["control"]["goal"], Value::Null);
    assert_eq!(cleared["control"]["loop"], Value::Null);

    // A replacement goal keeps its own revision: the old one clears nothing.
    start("Ship the replacement").await;
    let replacement = call("session.control.read", json!({"session_id":sid}))
        .await
        .unwrap()["control"]
        .clone();
    assert_ne!(replacement["revision"], offered["revision"]);
    let late = call(
        "session.control",
        json!({"session_id":sid,"action":"goal.clear","args":{"revision":revision}}),
    )
    .await
    .unwrap_err();
    assert_eq!(late.data["reason"], "stale_goal");
    assert_eq!(
        call("session.control.read", json!({"session_id":sid}))
            .await
            .unwrap()["control"]["goal"]["title"],
        "Ship the replacement"
    );
    // A plain clear (no revision) still works for the slash command path.
    let plain = call(
        "session.control",
        json!({"session_id":sid,"action":"goal.clear"}),
    )
    .await
    .unwrap();
    assert_eq!(plain["control"]["goal"], Value::Null);
    gateway.shutdown().await.unwrap();
}

#[tokio::test]
async fn a_continued_goal_cannot_be_dismissed_on_its_old_snapshot() {
    use crate::session_loop::{LoopCommand, LoopSpec};

    let dir = tempfile::tempdir().unwrap();
    let config = Config {
        base_url: "http://127.0.0.1:1/v1".into(),
        model: "fixture".into(),
        api_key: String::new(),
        ..Default::default()
    };
    let gateway = Gateway::start(GatewayConfig::new(dir.path(), config))
        .await
        .unwrap();
    let local = peer(true);
    let call =
        async |method: &str, params: Value| gateway.shared.dispatch(method, &params, &local).await;
    let sid = call("session.create", json!({"title":"Goal continue"}))
        .await
        .unwrap()["session_id"]
        .as_str()
        .unwrap()
        .to_owned();
    call("session.resume", json!({"session_id":sid}))
        .await
        .unwrap();
    let session = gateway.shared.session(&sid).await.unwrap();
    let mut spec = LoopSpec::goal("Ship the fixture".into());
    spec.later = true;
    spec.interval_ms = Some(3_600_000);
    gateway
        .shared
        .control_session_loop(session, LoopCommand::Start(spec), None, None)
        .await
        .unwrap();
    call(
        "session.control",
        json!({"session_id":sid,"action":"goal.pause"}),
    )
    .await
    .unwrap();

    // The desktop offered dismissal on the paused goal.
    let offered = call("session.control.read", json!({"session_id":sid}))
        .await
        .unwrap()["control"]
        .clone();
    let revision = offered["revision"].as_str().unwrap().to_owned();
    assert_eq!(offered["goal"]["status"], "paused");

    // The owner continues it instead: a fresh round keeps the goal and its evidence.
    let session = gateway.shared.session(&sid).await.unwrap();
    gateway
        .shared
        .control_session_loop(session, LoopCommand::Continue(None), None, None)
        .await
        .unwrap();
    let continued = call("session.control.read", json!({"session_id":sid}))
        .await
        .unwrap()["control"]
        .clone();
    assert_ne!(
        continued["revision"], offered["revision"],
        "continuing changes the snapshot"
    );
    assert_eq!(continued["goal"]["status"], "active");

    // The old snapshot's dismissal is refused and the continued goal stays.
    let late = call(
        "session.control",
        json!({"session_id":sid,"action":"goal.clear","args":{"revision":revision}}),
    )
    .await
    .unwrap_err();
    assert_eq!(late.code, 4001);
    assert_eq!(late.data["reason"], "stale_goal");
    assert_eq!(
        call("session.control.read", json!({"session_id":sid}))
            .await
            .unwrap()["control"]["goal"]["title"],
        "Ship the fixture"
    );
    gateway.shutdown().await.unwrap();
}
