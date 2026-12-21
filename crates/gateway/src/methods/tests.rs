mod capability_matrix;
mod controls;
mod cron_admission;

use super::*;

mod btw;
mod client_hello;
mod connectors;
mod external_routine;
mod groups;
mod images;
mod media;
mod model;
mod pdf_attach;
mod plugins_catalog;
mod plugins_manage;
mod profile;
mod prune;
mod request_answer;
mod resume_queue;
mod session_create;
mod session_undo;
mod stored_sessions;
mod terminal;
mod worker_race;
mod workspace_move;
mod worktrees;

fn peer(local_native: bool) -> Peer {
    Peer {
        id: new_id(),
        events: Arc::default(),
        stop: CancellationToken::new(),
        canonical: true,
        local_native,
        provider_admin: local_native,
        verified_identity: None,
        member: None,
        principal: None,
        allow_unattached: false,
    }
}

#[tokio::test]
async fn a_chat_reopens_after_its_profile_folder_moves() {
    let dir = tempfile::tempdir().unwrap();
    let config = Config {
        kind: Default::default(),
        commandcode_env_zdr: None,
        cliproxyapi: None,
        base_url: "http://127.0.0.1:1/v1".into(),
        model: "fixture".into(),
        api_key: String::new(),
    };
    let (before, after) = (dir.path().join("work"), dir.path().join("office"));
    let gateway = Gateway::start(GatewayConfig::new(&before, config.clone()))
        .await
        .unwrap();
    let local = peer(true);
    let session = gateway
        .shared
        .dispatch("session.create", &json!({"title":"Chat"}), &local)
        .await
        .unwrap()["session_id"]
        .as_str()
        .unwrap()
        .to_owned();
    // Renaming saves the chat's settings, with its workspace's absolute path.
    gateway
        .shared
        .dispatch(
            "session.title",
            &json!({"session_id":session,"title":"Renamed"}),
            &local,
        )
        .await
        .unwrap();
    gateway
        .shared
        .dispatch("session.close", &json!({"session_id":session}), &local)
        .await
        .unwrap();
    gateway.shutdown().await.unwrap();
    // As a profile rename does.
    fs::rename(&before, &after).unwrap();
    let gateway = Gateway::start(GatewayConfig::new(&after, config))
        .await
        .unwrap();
    gateway
        .shared
        .dispatch("session.resume", &json!({"session_id":session}), &local)
        .await
        .unwrap();
    gateway.shutdown().await.unwrap();
}

#[tokio::test]
async fn reopening_keeps_an_existing_workspace_with_a_matching_suffix() {
    let dir = tempfile::tempdir().unwrap();
    let config = Config {
        base_url: "http://127.0.0.1:1/v1".into(),
        model: "fixture".into(),
        ..Default::default()
    };
    let root = dir.path().join("profile");
    let gateway = Gateway::start(GatewayConfig::new(&root, config.clone()))
        .await
        .unwrap();
    let peer = peer(true);
    let created = gateway
        .shared
        .dispatch("session.create", &json!({}), &peer)
        .await
        .unwrap();
    let id = created["session_id"].as_str().unwrap();
    gateway
        .shared
        .dispatch("session.close", &json!({"session_id":id}), &peer)
        .await
        .unwrap();
    gateway.shutdown().await.unwrap();

    let workspace = dir
        .path()
        .join("custom")
        .join("sessions")
        .join(id)
        .join("workspace");
    fs::create_dir_all(&workspace).unwrap();
    let workspace = fs::canonicalize(workspace).unwrap();
    let session = Library::open(&root).unwrap().session(id).unwrap();
    let mut settings = Settings::read(&session.directory).unwrap();
    settings.cwd = Some(workspace.clone());
    settings.save(&session.directory).unwrap();

    let reopened = Gateway::start(GatewayConfig::new(&root, config))
        .await
        .unwrap();
    let snapshot = reopened
        .shared
        .dispatch("session.resume", &json!({"session_id":id}), &peer)
        .await
        .unwrap();
    assert_eq!(
        Path::new(snapshot["info"]["cwd"].as_str().unwrap()),
        workspace
    );
    reopened.shutdown().await.unwrap();
}

#[tokio::test]
async fn the_chat_list_says_which_chats_are_pinned() {
    let dir = tempfile::tempdir().unwrap();
    let config = Config {
        kind: Default::default(),
        commandcode_env_zdr: None,
        cliproxyapi: None,
        base_url: "http://127.0.0.1:1/v1".into(),
        model: "fixture".into(),
        api_key: String::new(),
    };
    let gateway = Gateway::start(GatewayConfig::new(dir.path(), config))
        .await
        .unwrap();
    let local = peer(true);
    let call = async |method: &str, params: Value| {
        gateway
            .shared
            .dispatch(method, &params, &local)
            .await
            .unwrap()
    };
    let pinned = call("session.create", json!({"title":"Pinned"})).await["session_id"]
        .as_str()
        .unwrap()
        .to_owned();
    call("session.create", json!({"title":"Loose"})).await;
    call(
        "catalog.session.set",
        json!({"session_id":pinned,"pinned":true}),
    )
    .await;
    let rows = call("session.list", json!({"scope":"stored"})).await;
    assert_eq!(rows["profile_name"], gateway.shared.profile_name);
    let live = call("session.active_list", json!({})).await;
    assert_eq!(live["profile_name"], rows["profile_name"]);
    let pin = |title: &str| {
        rows["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["title"] == title)
            .unwrap()["pinned"]
            .clone()
    };
    assert_eq!((pin("Pinned"), pin("Loose")), (json!(true), json!(false)));
    gateway.shutdown().await.unwrap();
}

#[tokio::test]
async fn events_stats_counts_replay_buffers() {
    let dir = tempfile::tempdir().unwrap();
    let config = Config {
        kind: Default::default(),
        commandcode_env_zdr: None,
        cliproxyapi: None,
        base_url: "http://127.0.0.1:1/v1".into(),
        model: "fixture".into(),
        api_key: String::new(),
    };
    let gateway = Gateway::start(GatewayConfig::new(dir.path().join("data"), config))
        .await
        .unwrap();
    let shared = &gateway.shared;
    let local = peer(true);
    let call = async |method: &str, params: Value| shared.dispatch(method, &params, &local).await;

    let empty = call("session.events.stats", json!({})).await.unwrap();
    assert_eq!(empty["sessions"], 0);
    assert_eq!(empty["events"], 0);
    assert_eq!(empty["bytes"], 0);
    assert_eq!(empty["max_per_session"], 512);
    assert_eq!(empty["max_bytes_per_session"], 524_288);
    assert_eq!(empty["max_bytes_process"], 33_554_432);

    let id = call("session.create", json!({"title":"Stats"}))
        .await
        .unwrap()["session_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let session = shared.session(&id).await.unwrap();
    shared.emit(&session, "message.delta", json!({"text":"hi"}));
    shared.emit(&session, "message.done", json!({"text":"done"}));

    let stats = call("session.events.stats", json!({"profile":null}))
        .await
        .unwrap();
    let replayed = call("session.events.since", json!({"session_id":id}))
        .await
        .unwrap();
    assert_eq!(stats["sessions"], 1);
    assert_eq!(stats["events"], replayed["count"]);
    assert!(stats["bytes"].as_u64().unwrap() > 0);
    gateway.shutdown().await.unwrap();
}

#[tokio::test]
async fn session_detach_hands_back_without_closing() {
    let dir = tempfile::tempdir().unwrap();
    let config = Config {
        kind: Default::default(),
        commandcode_env_zdr: None,
        cliproxyapi: None,
        base_url: "http://127.0.0.1:1/v1".into(),
        model: "fixture".into(),
        api_key: String::new(),
    };
    let gateway = Gateway::start(GatewayConfig::new(dir.path(), config))
        .await
        .unwrap();
    let shared = &gateway.shared;
    let viewer = peer(true);
    let id = shared
        .dispatch("session.create", &json!({"title":"Detach"}), &viewer)
        .await
        .unwrap()["session_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let snapshot = shared
        .dispatch("session.resume", &json!({"session_id":id}), &viewer)
        .await
        .unwrap();
    let subscription = snapshot["subscription_id"].as_str().unwrap().to_owned();
    // A subscription this peer does not hold answers detached:false, changing nothing.
    let refused = shared
        .dispatch(
            "session.detach",
            &json!({"session_id":id,"subscription_id":"nope"}),
            &viewer,
        )
        .await
        .unwrap();
    assert_eq!(
        refused,
        json!({"session_id":id,"subscription_id":"nope","detached":false})
    );
    let live = shared.session(&id).await.unwrap();
    assert!(lock(&live.peers).contains_key(&viewer.id));
    // Detaching mid-turn ends only this viewer's hold: the session stays live.
    lock(&live.view).running = true;
    let detached = shared
        .dispatch(
            "session.detach",
            &json!({"session_id":id,"subscription_id":subscription}),
            &viewer,
        )
        .await
        .unwrap();
    assert_eq!(detached["detached"], true);
    assert!(lock(&live.peers).is_empty());
    assert!(
        shared
            .dispatch(
                "prompt.submit",
                &json!({"session_id":id,"request_id":"after-detach","text":"hi"}),
                &viewer
            )
            .await
            .is_err(),
        "a detached peer can no longer submit"
    );
    lock(&live.view).running = false;
    drop(live);
    // The stored row stays listed and resumable by a new peer.
    let next = peer(true);
    let snapshot = shared
        .dispatch("session.resume", &json!({"session_id":id}), &next)
        .await
        .unwrap();
    assert_eq!(
        snapshot["subscription_id"],
        json!(format!("{}:{id}", next.id))
    );
    assert!(shared.dispatch("session.detach", &json!({"session_id":id,"subscription_id":snapshot["subscription_id"].clone(),"end_reason":"Not Snake"}), &next).await.is_err());
    // A closing detach evicts the idle live session; its row stays resumable.
    let closing = shared.dispatch("session.detach", &json!({"session_id":id,"subscription_id":snapshot["subscription_id"].clone(),"end_reason":"cli_close"}), &next).await.unwrap();
    assert_eq!(closing["detached"], true);
    assert!(!shared.sessions.lock().await.contains_key(&id));
    assert!(shared.library.session(&id).is_ok());
    gateway.shutdown().await.unwrap();
}

#[tokio::test]
async fn session_detach_eviction_never_removes_a_concurrently_resumed_viewer() {
    let dir = tempfile::tempdir().unwrap();
    let config = Config {
        kind: Default::default(),
        commandcode_env_zdr: None,
        cliproxyapi: None,
        base_url: "http://127.0.0.1:1/v1".into(),
        model: "fixture".into(),
        api_key: String::new(),
    };
    let gateway = Gateway::start(GatewayConfig::new(dir.path(), config))
        .await
        .unwrap();
    let shared = &gateway.shared;
    // Race the closing detach against a second peer's resume many
    // times. Whichever runs first, the resumed viewer must end up
    // subscribed to the live session in the table: the detach holds
    // the session-table lock across its idle check and removal (as
    // `session.close` does), so it can never evict a session another
    // client resumed in between.
    for iteration in 0..25 {
        let viewer = peer(true);
        let other = peer(true);
        let id = shared
            .dispatch(
                "session.create",
                &json!({"title":format!("Detach race {iteration}")}),
                &viewer,
            )
            .await
            .unwrap()["session_id"]
            .as_str()
            .unwrap()
            .to_owned();
        let snapshot = shared
            .dispatch("session.resume", &json!({"session_id":id}), &viewer)
            .await
            .unwrap();
        let subscription = snapshot["subscription_id"].as_str().unwrap().to_owned();
        let detach_shared = shared.clone();
        let detach_id = id.clone();
        let detach_sub = subscription.clone();
        let detach_peer = viewer.clone();
        let detach = tokio::spawn(async move {
            detach_shared.dispatch("session.detach", &json!({"session_id":detach_id,"subscription_id":detach_sub,"end_reason":"cli_close"}), &detach_peer).await
        });
        let resume_shared = shared.clone();
        let resume_id = id.clone();
        let resume_peer = other.clone();
        let resume = tokio::spawn(async move {
            resume_shared
                .dispatch(
                    "session.resume",
                    &json!({"session_id":resume_id}),
                    &resume_peer,
                )
                .await
        });
        let detached = detach.await.unwrap().unwrap();
        assert_eq!(detached["detached"], true, "iteration {iteration}");
        resume.await.unwrap().unwrap();
        let live = shared.session(&id).await.unwrap();
        let peers = lock(&live.peers);
        assert!(
            peers.contains_key(&other.id),
            "iteration {iteration}: resumed viewer lost its live session"
        );
        assert!(
            !peers.contains_key(&viewer.id),
            "iteration {iteration}: detaching viewer still subscribed"
        );
        drop(peers);
        drop(live);
    }
    gateway.shutdown().await.unwrap();
}

#[tokio::test]
async fn account_usage_answers_contract_shape_and_rejects_unknown_sessions() {
    let dir = tempfile::tempdir().unwrap();
    let config = Config {
        kind: Default::default(),
        commandcode_env_zdr: None,
        cliproxyapi: None,
        base_url: "http://127.0.0.1:1/v1".into(),
        model: "fixture".into(),
        api_key: String::new(),
    };
    let gateway = Gateway::start(GatewayConfig::new(dir.path(), config))
        .await
        .unwrap();
    let shared = &gateway.shared;
    let local = peer(true);
    let id = shared
        .dispatch("session.create", &json!({"title":"Usage"}), &local)
        .await
        .unwrap()["session_id"]
        .as_str()
        .unwrap()
        .to_owned();
    // The fixture route is neither OpenCode Go nor Nous: no lines are
    // sourced, so the account blocks stay honestly empty/null.
    let usage = shared
        .dispatch("session.account_usage", &json!({"session_id":id}), &local)
        .await
        .unwrap();
    assert_eq!(usage["lines"], json!([]));
    assert_eq!(usage["nous_lines"], json!([]));
    assert_eq!(usage["nous_route"], false);
    assert_eq!(usage["nous_usage"], Value::Null);
    assert!(
        shared
            .dispatch(
                "session.account_usage",
                &json!({"session_id":"missing"}),
                &local
            )
            .await
            .is_err()
    );
    gateway.shutdown().await.unwrap();
}

#[tokio::test]
async fn session_branch_forks_a_live_session() {
    let dir = tempfile::tempdir().unwrap();
    let config = Config {
        kind: Default::default(),
        commandcode_env_zdr: None,
        cliproxyapi: None,
        base_url: "http://127.0.0.1:1/v1".into(),
        model: "fixture".into(),
        api_key: String::new(),
    };
    let root = dir.path().join("data");
    // Seed a stored parent with two turns before the gateway opens it.
    let library = Library::open(&root).unwrap();
    let parent = library.create_session(None, Some("Parent chat")).unwrap();
    let mut history = mercury_engine::History::default();
    for prompt in ["first question", "second question"] {
        history.turns.push(mercury_engine::Turn {
            message_times: vec![],
            context: String::new(),
            attachments: vec![],
            prompt: prompt.to_owned(),
            model: "fixture".to_owned(),
            entries: vec![mercury_engine::Entry::Assistant {
                text: "answer".to_owned(),
                calls: vec![],
                continuation: None,
            }],
            status: mercury_engine::Status::Complete,
        });
    }
    mercury_engine::restore_conversation(
        &parent.directory,
        serde_json::to_value(&history).unwrap(),
    )
    .unwrap();
    drop(library);

    let gateway = Gateway::start(GatewayConfig::new(&root, config))
        .await
        .unwrap();
    let shared = &gateway.shared;
    let local = peer(true);
    let call = async |method: &str, params: Value| shared.dispatch(method, &params, &local).await;

    // Shape probe: no session_id is invalid params, not a crash.
    let probe = call("session.branch", json!({})).await.unwrap_err();
    assert_eq!(probe.code, -32602);

    call("session.resume", json!({"session_id": parent.id}))
        .await
        .unwrap();
    let branched = call("session.branch", json!({"session_id": parent.id}))
        .await
        .unwrap();
    let child = branched["session_id"].as_str().unwrap().to_owned();
    assert_ne!(child, parent.id);
    assert_eq!(branched["stored_session_id"], child);
    assert_eq!(branched["parent"], parent.id);
    assert_eq!(branched["title"], "Parent chat #2");
    assert_eq!(branched["info"]["title"], "Parent chat #2");
    assert!(branched["message_count"].as_u64().unwrap() >= 2);
    assert!(branched["messages"].to_string().contains("first question"));

    // Unknown source is 4004; a source with no turns is 4008.
    let missing = call("session.branch", json!({"session_id": "missing-session"}))
        .await
        .unwrap_err();
    assert_eq!(missing.code, 4004);
    let empty = call("session.create", json!({"title": "Empty"}))
        .await
        .unwrap()["session_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let nothing = call("session.branch", json!({"session_id": empty}))
        .await
        .unwrap_err();
    assert_eq!(nothing.code, 4008);

    // name + count + idempotency_key mirror the upstream contract.
    let fork =
        json!({"session_id": parent.id, "name": "Fork", "count": 1, "idempotency_key": "retry-1"});
    let first = call("session.branch", fork.clone()).await.unwrap();
    let retry = call("session.branch", fork).await.unwrap();
    assert_eq!(first["title"], "Fork");
    assert_eq!(first["session_id"], retry["session_id"]);
    assert!(first["message_count"].as_u64().unwrap() < branched["message_count"].as_u64().unwrap());
    assert!(!first["messages"].to_string().contains("second question"));

    // branch_whole is the same fork without the echoed transcript.
    let whole = call("session.branch_whole", json!({"session_id": parent.id}))
        .await
        .unwrap();
    assert_eq!(whole["parent"], parent.id);
    assert_eq!(whole["messages"], json!([]));
    assert_eq!(whole["messages_omitted"], true);
    gateway.shutdown().await.unwrap();
}

#[test]
fn reads_the_battery_report() {
    let text =
        "Now drawing from 'AC Power'\n -InternalBattery-0 (id=1)\t87%; charging; 0:40 remaining";
    assert_eq!(
        battery_report(text).unwrap(),
        json!({"available":true,"percent":87,"plugged":true})
    );
    assert!(battery_report("Now drawing from 'AC Power'").is_none());
}
#[tokio::test]
async fn an_unreadable_conversation_is_left_out_of_the_session_list() {
    let dir = tempfile::tempdir().unwrap();
    let config = Config {
        kind: Default::default(),
        commandcode_env_zdr: None,
        cliproxyapi: None,
        base_url: "http://127.0.0.1:1/v1".into(),
        model: "fixture".into(),
        api_key: String::new(),
    };
    let gateway = Gateway::start(GatewayConfig::new(dir.path().join("data"), config))
        .await
        .unwrap();
    let shared = &gateway.shared;
    let local = peer(true);
    let call = async |method: &str, params: Value| shared.dispatch(method, &params, &local).await;
    let good = call("session.create", json!({"title":"Good"}))
        .await
        .unwrap()["session_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let bad = call("session.create", json!({"title":"Bad"}))
        .await
        .unwrap()["session_id"]
        .as_str()
        .unwrap()
        .to_owned();
    call("session.close", json!({"session_id":good}))
        .await
        .unwrap();
    call("session.close", json!({"session_id":bad}))
        .await
        .unwrap();
    fs::write(
        shared
            .library
            .session_dir(&bad)
            .unwrap()
            .join("gateway.json"),
        "{not json",
    )
    .unwrap();

    let listed = call("session.list", json!({"scope":"stored"}))
        .await
        .unwrap();
    let ids: Vec<_> = listed["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["id"].clone())
        .collect();
    assert_eq!(ids, vec![json!(good)]);
    // A keyed create still succeeds while another conversation is damaged.
    call(
        "session.create",
        json!({"title":"Keyed","request_id":"fixture-key"}),
    )
    .await
    .unwrap();
    gateway.shutdown().await.unwrap();
}

#[tokio::test]
async fn session_control_requires_attachment_and_keeps_a_paused_loop_across_restart() {
    let dir = tempfile::tempdir().unwrap();
    let config = Config {
        base_url: "http://127.0.0.1:1/v1".into(),
        model: "fixture".into(),
        api_key: String::new(),
        ..Default::default()
    };
    let gateway = Gateway::start(GatewayConfig::new(dir.path(), config.clone()))
        .await
        .unwrap();
    let local = peer(true);
    let call =
        async |method: &str, params: Value| gateway.shared.dispatch(method, &params, &local).await;
    let sid = call("session.create", json!({"title":"Control"}))
        .await
        .unwrap()["session_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let session = json!({"session_id":sid});
    call("session.resume", session.clone()).await.unwrap();
    call(
        "slash.exec",
        json!({"session_id":sid,"command":"/loop every 1h fixture loop --later --forever"}),
    )
    .await
    .unwrap();
    let active = call("session.control.read", session.clone()).await.unwrap();
    let updated = active["control"]["updated_at"].as_f64().unwrap();
    assert!(updated > 0.0 && updated < active["control"]["loop"]["next_due_at"].as_f64().unwrap());

    let pause = json!({"session_id":sid,"action":"loop.pause"});
    for other in [
        peer(true),
        Peer {
            canonical: false,
            ..peer(false)
        },
    ] {
        assert!(
            gateway
                .shared
                .dispatch("session.control.read", &session, &other)
                .await
                .is_err()
        );
        assert!(
            gateway
                .shared
                .dispatch("session.control", &pause, &other)
                .await
                .is_err()
        );
    }
    for action in [json!(true), json!(-1), json!("x".repeat(10000))] {
        assert!(
            call("session.control", json!({"session_id":sid,"action":action}))
                .await
                .is_err()
        );
    }
    assert_eq!(
        call("session.control.read", session.clone()).await.unwrap()["control"]["loop"]["status"],
        "active"
    );
    let paused = call("session.control", pause).await.unwrap();
    call("session.title", json!({"session_id":sid,"title":"Renamed"}))
        .await
        .unwrap();
    let renamed = call("session.control.read", session.clone()).await.unwrap();
    assert_eq!(
        renamed["control"]["updated_at"],
        paused["control"]["updated_at"]
    );
    gateway.shutdown().await.unwrap();

    let reopened = Gateway::start(GatewayConfig::new(dir.path(), config))
        .await
        .unwrap();
    let local = peer(true);
    reopened
        .shared
        .dispatch("session.resume", &session, &local)
        .await
        .unwrap();
    let restored = reopened
        .shared
        .dispatch("session.control.read", &session, &local)
        .await
        .unwrap();
    assert_eq!(restored["control"]["loop"]["status"], "paused");
    assert_eq!(
        restored["control"]["revision"],
        paused["control"]["revision"]
    );
    reopened.shutdown().await.unwrap();
}

#[tokio::test]
async fn moving_a_chat_between_projects_follows_the_destination_and_refuses_an_open_chat() {
    let dir = tempfile::tempdir().unwrap();
    let (site, docs) = (dir.path().join("site"), dir.path().join("docs"));
    fs::create_dir(&site).unwrap();
    fs::create_dir(&docs).unwrap();
    let config = Config {
        kind: Default::default(),
        commandcode_env_zdr: None,
        cliproxyapi: None,
        base_url: "http://127.0.0.1:1/v1".into(),
        model: "fixture".into(),
        api_key: String::new(),
    };
    let gateway = Gateway::start(GatewayConfig::new(dir.path().join("profile"), config))
        .await
        .unwrap();
    let shared = gateway.shared.clone();
    let local = peer(true);
    let call = async |method: &str, params: Value| shared.dispatch(method, &params, &local).await;
    let site_id = call(
        "projects.create",
        json!({"primary_path":site,"name":"Site"}),
    )
    .await
    .unwrap()["project"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let docs_id = call(
        "projects.create",
        json!({"primary_path":docs,"name":"Docs"}),
    )
    .await
    .unwrap()["project"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let created = call(
        "session.create",
        json!({"title":"Plan","project_id":site_id}),
    )
    .await
    .unwrap();
    let id = created["session_id"].as_str().unwrap().to_owned();
    call("session.close", json!({"session_id":id}))
        .await
        .unwrap();

    // A destination that is not a project, and a missing one, are refused before anything moves.
    assert_eq!(
        call("catalog.session.move", json!({"session_id":id}))
            .await
            .unwrap_err()
            .code,
        -32602
    );
    assert_eq!(
        call(
            "catalog.session.move",
            json!({"session_id":id,"project_id":""})
        )
        .await
        .unwrap_err()
        .code,
        -32602
    );
    assert_eq!(
        call(
            "catalog.session.move",
            json!({"session_id":id,"project_id":"project-missing"})
        )
        .await
        .unwrap_err()
        .code,
        4004
    );
    assert_eq!(
        shared.library.session(&id).unwrap().project_id.as_deref(),
        Some(site_id.as_str())
    );

    // The moved chat keeps its folder and files, and comes back in the destination workspace.
    let moved = call(
        "catalog.session.move",
        json!({"session_id":id,"project_id":docs_id}),
    )
    .await
    .unwrap();
    assert_eq!(moved["session"]["project_id"], json!(docs_id));
    assert_eq!(
        moved["session"]["directory"],
        json!(shared.library.session_dir(&id).unwrap().to_string_lossy()),
        "the chat keeps the folder it owns"
    );
    let resumed = call("session.resume", json!({"session_id":id}))
        .await
        .unwrap();
    assert_eq!(
        resumed["info"]["cwd"],
        json!(fs::canonicalize(&docs).unwrap().to_string_lossy())
    );
    assert_eq!(resumed["info"]["project_id"], json!(docs_id));
    let settings = Settings::read(&shared.library.session_dir(&id).unwrap()).unwrap();
    assert_eq!(
        settings.cwd.as_deref(),
        Some(fs::canonicalize(&docs).unwrap().as_path())
    );

    // A chat that is still open cannot move: its engine owns the workspace it opened with.
    let busy = call(
        "catalog.session.move",
        json!({"session_id":id,"project_id":site_id}),
    )
    .await
    .unwrap_err();
    assert_eq!(busy.code, 4001);
    assert!(
        busy.message.contains("Close this conversation"),
        "{}",
        busy.message
    );
    assert_eq!(
        shared.library.session(&id).unwrap().project_id.as_deref(),
        Some(docs_id.as_str())
    );

    // A completed turn can still hold its last writer reference when the
    // client closes the conversation and immediately moves it.
    let finishing = shared.session(&id).await.unwrap();
    call("session.close", json!({"session_id":id}))
        .await
        .unwrap();
    let loose = {
        let moving = call(
            "catalog.session.move",
            json!({"session_id":id,"project_id":Value::Null}),
        );
        tokio::pin!(moving);
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(40), &mut moving)
                .await
                .is_err()
        );
        let sessions = shared
            .sessions
            .try_lock()
            .expect("other chats remain accessible");
        assert!(
            sessions
                .get(&id)
                .is_some_and(|cached| Arc::ptr_eq(cached, &finishing))
        );
        drop(sessions);
        drop(finishing);
        moving.await.unwrap()
    };
    assert_eq!(loose["session"]["project_id"], Value::Null);
    let resumed = call("session.resume", json!({"session_id":id}))
        .await
        .unwrap();
    assert_eq!(
        resumed["info"]["cwd"],
        json!(
            shared
                .library
                .session_dir(&id)
                .unwrap()
                .join("workspace")
                .to_string_lossy()
        )
    );
    drop(shared);
    gateway.shutdown().await.unwrap();
}

#[tokio::test]
async fn a_failed_prompt_refresh_aborts_the_move_and_a_retry_repairs_it() {
    use rusqlite::Connection;

    let dir = tempfile::tempdir().unwrap();
    let (site, docs) = (dir.path().join("site"), dir.path().join("docs"));
    fs::create_dir(&site).unwrap();
    fs::create_dir(&docs).unwrap();
    let config = Config {
        kind: Default::default(),
        commandcode_env_zdr: None,
        cliproxyapi: None,
        base_url: "http://127.0.0.1:1/v1".into(),
        model: "fixture".into(),
        api_key: String::new(),
    };
    let root = dir.path().join("profile");
    let gateway = Gateway::start(GatewayConfig::new(&root, config))
        .await
        .unwrap();
    let shared = gateway.shared.clone();
    let local = peer(true);
    let call = async |method: &str, params: Value| shared.dispatch(method, &params, &local).await;

    let site_id = call(
        "projects.create",
        json!({"primary_path":site,"name":"Site"}),
    )
    .await
    .unwrap()["project"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let docs_id = call(
        "projects.create",
        json!({"primary_path":docs,"name":"Docs"}),
    )
    .await
    .unwrap()["project"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let id = call(
        "session.create",
        json!({"title":"Plan","project_id":site_id}),
    )
    .await
    .unwrap()["session_id"]
        .as_str()
        .unwrap()
        .to_owned();
    call("session.close", json!({"session_id":id}))
        .await
        .unwrap();
    let session_dir = shared.library.session_dir(&id).unwrap();
    let db_path = root.join("mercury.db");
    let conversation = format!("sessions/{id}");

    // Pin a snapshot that names the source workspace's instructions. A move must clear it.
    {
        let db = Connection::open(&db_path).unwrap();
        db.execute_batch(
            r#"
            CREATE TABLE IF NOT EXISTS conversation_prompt_snapshots (
                conversation TEXT NOT NULL, scope TEXT NOT NULL, body TEXT NOT NULL,
                PRIMARY KEY (conversation, scope))
        "#,
        )
        .unwrap();
        db.execute(
            "INSERT INTO conversation_prompt_snapshots (conversation, scope, body)
             VALUES (?1, ?2, ?3) ON CONFLICT (conversation, scope) DO UPDATE SET body = excluded.body",
            rusqlite::params![conversation, "native", serde_json::to_string(&json!({"system":"source workspace instructions","tools":[]})).unwrap()],
        ).unwrap();
    }
    let snapshot_rows = |conversation: &str| -> i64 {
        Connection::open(&db_path)
            .unwrap()
            .query_row(
                "SELECT count(*) FROM conversation_prompt_snapshots WHERE conversation = ?1",
                [conversation],
                |row| row.get(0),
            )
            .unwrap()
    };
    assert_eq!(
        snapshot_rows(&conversation),
        1,
        "the source snapshot must be pinned before the move"
    );

    // A bot belongs to its roster. Reject a move without invalidating its pinned instructions.
    let bot = shared.library.create_bot("Ada", "", "", "").unwrap();
    let chat = shared.library.bot_chat(&bot.name).unwrap();
    let bot_conversation = format!("sessions/{}", chat.id);
    Connection::open(&db_path)
        .unwrap()
        .execute(
            "INSERT INTO conversation_prompt_snapshots (conversation, scope, body)
         SELECT ?1, scope, body FROM conversation_prompt_snapshots WHERE conversation = ?2",
            [&bot_conversation, &conversation],
        )
        .unwrap();
    assert_eq!(snapshot_rows(&bot_conversation), 1);
    assert_eq!(
        call(
            "catalog.session.move",
            json!({"session_id":chat.id,"project_id":docs_id})
        )
        .await
        .unwrap_err()
        .code,
        -32602
    );
    assert_eq!(
        snapshot_rows(&bot_conversation),
        1,
        "a refused move cleared the bot's prompt"
    );
    let before_cwd = Settings::read(&session_dir).unwrap().cwd;

    // Fail only the snapshot clear: the trigger aborts its DELETE while catalog and settings
    // writes would still succeed. The old unwrap_or(false) called that a successful move.
    {
        let db = Connection::open(&db_path).unwrap();
        db.execute_batch(
            r#"
            CREATE TRIGGER reject_snapshot_clear BEFORE DELETE ON conversation_prompt_snapshots
            BEGIN SELECT RAISE(ABORT, 'fixture rejected the prompt snapshot write'); END;
        "#,
        )
        .unwrap();
    }
    let failed = call(
        "catalog.session.move",
        json!({"session_id":id,"project_id":docs_id}),
    )
    .await
    .unwrap_err();
    assert_eq!(failed.code, -32603, "{failed:?}");
    assert_eq!(
        shared.library.session(&id).unwrap().project_id.as_deref(),
        Some(site_id.as_str()),
        "a failed refresh must not publish the destination"
    );
    assert_eq!(
        Settings::read(&session_dir).unwrap().cwd,
        before_cwd,
        "settings must not change on a failed refresh"
    );
    assert_eq!(
        snapshot_rows(&conversation),
        1,
        "the stale source snapshot must survive for the retry"
    );

    // Drop the fixture and retry: the move clears the snapshot and lands in the destination.
    {
        let db = Connection::open(&db_path).unwrap();
        db.execute_batch("DROP TRIGGER reject_snapshot_clear;")
            .unwrap();
    }
    let moved = call(
        "catalog.session.move",
        json!({"session_id":id,"project_id":docs_id}),
    )
    .await
    .unwrap();
    assert_eq!(moved["moved"], json!(true));
    assert_eq!(moved["context_refreshed"], json!(true));
    assert_eq!(moved["session"]["project_id"], json!(docs_id));
    assert_eq!(
        snapshot_rows(&conversation),
        0,
        "the retry repaired the stale source snapshot"
    );
    assert_ne!(Settings::read(&session_dir).unwrap().cwd, before_cwd);

    drop(shared);
    gateway.shutdown().await.unwrap();
}

mod machine_facts;
mod mcp;
