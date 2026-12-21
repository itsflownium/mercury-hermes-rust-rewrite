use super::*;

#[tokio::test]
async fn cron_manage_keeps_the_limit_and_zone_it_is_given_and_never_guesses_a_name() {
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
    let call = |params: Value| {
        let shared = gateway.shared.clone();
        async move { shared.dispatch("cron.manage", &params, &peer(true)).await }
    };
    let error = call(
        json!({"action":"create","name":"finite","prompt":"sample","repeat":4_294_967_296_u64}),
    )
    .await
    .unwrap_err();
    assert!(error.message.contains("repeat"), "{}", error.message);
    assert!(
        call(json!({"action":"create","name":"finite","prompt":"sample","repeat":"three"}))
            .await
            .is_err()
    );
    assert!(gateway.shared.scheduler.jobs().unwrap().is_empty());
    call(json!({"action":"create","name":"daily","prompt":"sample","repeat":3,"timezone":"Australia/Sydney"})).await.unwrap();
    let job = gateway.shared.scheduler.jobs().unwrap().pop().unwrap();
    assert_eq!(
        (job.timezone(), job.repeat.times),
        ("Australia/Sydney", Some(3))
    );
    assert!(
        call(json!({"action":"create","name":"bad zone","prompt":"sample","timezone":"Mars/Base"}))
            .await
            .is_err()
    );
    call(json!({"action":"create","name":"daily","prompt":"another"}))
        .await
        .unwrap();
    let error = call(json!({"action":"pause","name":"daily"}))
        .await
        .unwrap_err();
    assert!(error.message.contains("Several jobs"), "{}", error.message);
    assert!(
        gateway
            .shared
            .scheduler
            .jobs()
            .unwrap()
            .iter()
            .all(|job| job.enabled),
        "neither was paused"
    );
    call(json!({"action":"pause","name":job.id})).await.unwrap();
    gateway.shutdown().await.unwrap();
}

#[tokio::test]
async fn cron_manage_refuses_a_new_run_after_the_owner_starts_draining() {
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
    let job = gateway
        .shared
        .scheduler
        .create(
            cron::Draft {
                prompt: "report".into(),
                paused: true,
                ..Default::default()
            },
            chrono::Utc::now(),
        )
        .unwrap();
    {
        let _admissions = lock(&gateway.shared.admissions);
        gateway.shared.shutdown.cancel();
    }
    let error = gateway
        .shared
        .dispatch(
            "cron.manage",
            &json!({"action":"run","name":job.id}),
            &peer(true),
        )
        .await
        .unwrap_err();
    assert!(error.message.contains("shutting down"));
    assert!(gateway.shared.scheduler.runs(&job.id).unwrap().is_empty());
    gateway.shutdown().await.unwrap();
}

#[tokio::test]
async fn a_paused_draft_is_created_once_and_a_changed_resumed_or_deleted_one_conflicts() {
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
    // A draft key is a UUIDv7: the time it was made, then random bits.
    let made_at = |time: chrono::DateTime<chrono::Utc>| {
        let made = time.timestamp_millis();
        format!(
            "{:08x}-{:04x}-7a52-8a0e-9c1d3f2a6b7c",
            made >> 16,
            made & 0xffff
        )
    };
    let key = &made_at(chrono::Utc::now());
    let draft = |prompt: &str| json!({"name":"brief","prompt":prompt,"schedule":"* * * * *","paused":true,"draft_id":key});
    let submit = async |gateway: &RunningGateway, params: Value| {
        gateway
            .shared
            .dispatch("cron.submit", &params, &local)
            .await
    };
    let conflict = |error: RpcError| {
        assert_eq!(
            (error.code, error.data["reason"].as_str()),
            (4090, Some("draft_conflict")),
            "{}",
            error.message
        );
    };

    let first = submit(&gateway, draft("report")).await.unwrap();
    assert_eq!(
        (&first["job"]["enabled"], &first["job"]["state"]),
        (&json!(false), &json!("paused"))
    );
    assert_eq!(
        submit(&gateway, draft("report")).await.unwrap()["job_id"],
        first["job_id"]
    );
    gateway.shutdown().await.unwrap();

    // A retry after a restart still answers with the first job, and it never ran in between.
    let gateway = Gateway::start(GatewayConfig::new(dir.path(), config))
        .await
        .unwrap();
    assert_eq!(
        submit(&gateway, draft("report")).await.unwrap()["job_id"],
        first["job_id"]
    );
    let manage = async |params: Value| {
        gateway
            .shared
            .dispatch("cron.manage", &params, &local)
            .await
            .unwrap()
    };
    let listed = manage(json!({"action":"list"})).await;
    assert_eq!(listed["jobs"].as_array().unwrap().len(), 1);
    let status = gateway
        .shared
        .dispatch("cron.status", &json!({"job_id":first["job_id"]}), &local)
        .await
        .unwrap();
    assert_eq!(
        status["runs"],
        json!([]),
        "a paused draft has no run before it is resumed"
    );

    conflict(submit(&gateway, draft("another report")).await.unwrap_err());
    manage(json!({"action":"resume","name":first["job_id"]})).await;
    conflict(submit(&gateway, draft("report")).await.unwrap_err());
    manage(json!({"action":"remove","name":first["job_id"]})).await;
    conflict(submit(&gateway, draft("report")).await.unwrap_err());
    assert_eq!(
        manage(json!({"action":"list"})).await["jobs"],
        json!([]),
        "a late retry does not bring a deleted routine back"
    );

    // A key made more than a day ago creates nothing: whether its routine was deleted is unknown.
    let stale = made_at(chrono::Utc::now() - chrono::Duration::hours(25));
    let error = submit(
        &gateway,
        json!({"prompt":"report","paused":true,"draft_id":stale}),
    )
    .await
    .unwrap_err();
    assert_eq!(
        (error.code, error.data["reason"].as_str()),
        (4100, Some("draft_expired")),
        "{}",
        error.message
    );
    assert_eq!(manage(json!({"action":"list"})).await["jobs"], json!([]));

    // The key is a lowercase UUIDv7 and only saves a paused routine. Plain creation is unchanged.
    for params in [
        json!({"prompt":"report","paused":true,"draft_id":"draft-1"}),
        json!({"prompt":"report","paused":true,"draft_id":key.to_uppercase()}),
        json!({"prompt":"report","paused":true,"draft_id":"5d2c8e4a-1f3b-4c6d-8e9f-0a1b2c3d4e5f"}),
        json!({"prompt":"report","draft_id":made_at(chrono::Utc::now())}),
        json!({"prompt":"report","paused":true,"draft_id":7}),
    ] {
        assert_eq!(
            submit(&gateway, params.clone()).await.unwrap_err().code,
            -32602,
            "{params}"
        );
    }
    let (one, two) = (
        submit(&gateway, json!({"prompt":"report"})).await.unwrap(),
        submit(&gateway, json!({"prompt":"report"})).await.unwrap(),
    );
    assert_ne!(one["job_id"], two["job_id"]);
    assert_eq!(one["job"]["enabled"], true);
    gateway.shutdown().await.unwrap();
}

#[tokio::test]
async fn native_cron_submit_status_and_cancel_match_the_admission_contract() {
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

    // Draft form: creates the job a `cron.manage` list then shows.
    let created = call(
        "cron.submit",
        json!({"name":"daily","prompt":"report","schedule":"0 9 * * *"}),
    )
    .await
    .unwrap();
    let job_id = created["job_id"].as_str().unwrap().to_owned();
    assert_eq!(created["id"], job_id);
    assert_eq!(created["job"]["name"], "daily");
    let listed = call("cron.manage", json!({"action":"list"})).await.unwrap();
    assert!(
        listed["jobs"]
            .as_array()
            .unwrap()
            .iter()
            .any(|job| job["job_id"] == job_id)
    );

    let empty = call("cron.status", json!({"job_id":job_id})).await.unwrap();
    assert_eq!(empty["status"], "missing");
    assert_eq!(empty["runs"].as_array().unwrap().len(), 0);
    assert_eq!(empty["job"]["job_id"], job_id);

    let missing = call("cron.status", json!({"job_id":"no-such-job"}))
        .await
        .unwrap_err();
    assert_eq!(missing.code, 4004, "{}", missing.message);

    // Admission form: one firing under the caller's request identity.
    let admitted = call(
        "cron.submit",
        json!({"job_id":job_id,"request_id":"req-1","extra_prompt":null}),
    )
    .await
    .unwrap();
    let admission_id = admitted["admission_id"].as_str().unwrap().to_owned();
    let session_id = admitted["session_id"].as_str().unwrap().to_owned();
    assert_eq!(admitted["run_id"], admission_id);
    let again = call(
        "cron.submit",
        json!({"job_id":job_id,"request_id":"req-1","extra_prompt":null}),
    )
    .await
    .unwrap();
    assert_eq!(
        again["admission_id"], admission_id,
        "the same request identity admits once"
    );

    let observed = call(
        "cron.status",
        json!({"session_id":session_id,"admission_id":admission_id}),
    )
    .await
    .unwrap();
    assert!(matches!(
        observed["status"].as_str().unwrap(),
        "queued" | "started" | "terminal"
    ));
    assert_eq!(observed["job"]["job_id"], job_id);
    // Nothing listens at the fixture address, so the run settles terminal.
    let terminal = tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            let status = call("cron.status", json!({"job_id":job_id})).await.unwrap();
            if status["status"] == "terminal" {
                break status;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .unwrap();
    assert!(terminal["result"].is_array());

    // Cancelling a terminal admission leaves it terminal, in upstream shape.
    assert_eq!(
        call(
            "cron.cancel",
            json!({"session_id":session_id,"admission_id":admission_id})
        )
        .await
        .unwrap(),
        json!({"ok":true})
    );
    assert_eq!(
        call("cron.status", json!({"job_id":job_id})).await.unwrap()["status"],
        "terminal"
    );
    // A mismatched session or unknown admission is permission_denied, as upstream.
    assert_eq!(
        call(
            "cron.status",
            json!({"session_id":"other","admission_id":admission_id})
        )
        .await
        .unwrap_err()
        .code,
        4403
    );
    assert_eq!(
        call(
            "cron.cancel",
            json!({"session_id":session_id,"admission_id":"unknown"})
        )
        .await
        .unwrap_err()
        .code,
        4403
    );

    // Wrong peer: reads pass, writes need the private local client, like cron.manage.
    let other = peer(false);
    assert!(
        gateway
            .shared
            .dispatch("cron.status", &json!({"job_id":job_id}), &other)
            .await
            .is_ok()
    );
    for (method, params) in [
        (
            "cron.submit",
            json!({"name":"x","prompt":"y","schedule":"0 9 * * *"}),
        ),
        ("cron.cancel", json!({"run_id":admission_id})),
        ("cron.recover", json!({})),
    ] {
        assert_eq!(
            gateway
                .shared
                .dispatch(method, &params, &other)
                .await
                .unwrap_err()
                .code,
            4403,
            "{method}"
        );
    }
    gateway.shutdown().await.unwrap();
}

#[tokio::test]
async fn native_cron_submit_applies_extra_prompt_once_and_recover_refuses_a_mismatch() {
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

    let created = call(
        "cron.submit",
        json!({"name":"extra-daily","prompt":"report","schedule":"0 9 * * *"}),
    )
    .await
    .unwrap();
    let job_id = created["job_id"].as_str().unwrap().to_owned();

    // The store caps trigger identities at 200 bytes, so a 201-byte
    // request_id is invalid_params here, not an internal error later.
    let too_long = call(
        "cron.submit",
        json!({"job_id":job_id,"request_id":"x".repeat(201),"extra_prompt":null}),
    )
    .await
    .unwrap_err();
    assert_eq!(too_long.code, -32602, "{}", too_long.message);

    let admitted = call(
        "cron.submit",
        json!({"job_id":job_id,"request_id":"extra-req","extra_prompt":"EXTRA_ONE"}),
    )
    .await
    .unwrap();
    let admission_id = admitted["admission_id"].as_str().unwrap().to_owned();
    let session_id = admitted["session_id"].as_str().unwrap().to_owned();
    assert_eq!(admitted["job"]["prompt_preview"], "report\n\nEXTRA_ONE");
    let again = call(
        "cron.submit",
        json!({"job_id":job_id,"request_id":"extra-req","extra_prompt":"EXTRA_TWO"}),
    )
    .await
    .unwrap();
    assert_eq!(
        again["admission_id"], admission_id,
        "the same request identity admits once, first extra included"
    );

    // The firing's own turn carries the job prompt plus the extra.
    tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            let status = call("cron.status", json!({"job_id":job_id})).await.unwrap();
            if status["status"] == "terminal" {
                break status;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .unwrap();
    let history_dir = gateway.shared.library.session_dir(&session_id).unwrap();
    let history = read_history(&history_dir).unwrap();
    assert!(
        history
            .turns
            .iter()
            .any(|turn| turn.prompt == "report\n\nEXTRA_ONE"),
        "turn prompts: {:?}",
        history
            .turns
            .iter()
            .map(|turn| turn.prompt.as_str())
            .collect::<Vec<_>>()
    );

    // Identity recover with the admitted extra observes the firing;
    // a different (or missing) extra is an admission conflict.
    let recovered = call(
        "cron.recover",
        json!({"job_id":job_id,"request_id":"extra-req","extra_prompt":"EXTRA_ONE"}),
    )
    .await
    .unwrap();
    assert_eq!(recovered["status"], "terminal");
    let conflict = call(
        "cron.recover",
        json!({"job_id":job_id,"request_id":"extra-req","extra_prompt":"EXTRA_TWO"}),
    )
    .await
    .unwrap_err();
    assert_eq!(conflict.code, 4001, "{}", conflict.message);
    assert_eq!(conflict.data["reason"], "admission_conflict");
    let missing_extra = call(
        "cron.recover",
        json!({"job_id":job_id,"request_id":"extra-req"}),
    )
    .await
    .unwrap_err();
    assert_eq!(missing_extra.data["reason"], "admission_conflict");
    gateway.shutdown().await.unwrap();
}

#[tokio::test]
async fn native_cron_cancel_settles_a_queued_run_and_leaves_terminal_runs() {
    use mercury_engine::cron::{Outcome, RunStatus};
    let dir = tempfile::tempdir().unwrap();
    let config = Config {
        base_url: "http://127.0.0.1:1/v1".into(),
        model: "fixture".into(),
        api_key: String::new(),
        ..Default::default()
    };
    let mut gateway = Gateway::start(GatewayConfig::new(dir.path(), config))
        .await
        .unwrap();
    // Hold the scheduler itself so the queued claim cannot start before the cancel lands.
    let original = gateway.scheduler_task.take().unwrap();
    original.abort();
    let _ = original.await;
    let local = peer(true);
    let store = &gateway.shared.scheduler;
    let job = store
        .create(
            cron::Draft {
                prompt: "queued".into(),
                paused: true,
                ..Default::default()
            },
            chrono::Utc::now(),
        )
        .unwrap();
    let claim = store
        .claim_gateway_now(&job.id, "cancel-queued", chrono::Utc::now())
        .unwrap();
    let cancelled = gateway
        .shared
        .dispatch("cron.cancel", &json!({"run_id":claim.run.id}), &local)
        .await
        .unwrap();
    assert_eq!(cancelled["ok"], true);
    assert!(store.runs(&job.id).unwrap()[0].cancel_requested);
    // Restart the loop: it observes the latch and settles the queued run cancelled.
    let restarted = scheduler::start(gateway.shared.clone(), store.clone());
    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            if store.runs(&job.id).unwrap()[0].status == RunStatus::Cancelled {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap();

    let done = store
        .create(
            cron::Draft {
                prompt: "done".into(),
                paused: true,
                ..Default::default()
            },
            chrono::Utc::now(),
        )
        .unwrap();
    let finished = store
        .claim_gateway_now(&done.id, "already-done", chrono::Utc::now())
        .unwrap();
    store
        .finish(
            &finished,
            Outcome::Completed {
                output: "done".into(),
            },
            chrono::Utc::now(),
        )
        .unwrap();
    let after = gateway
        .shared
        .dispatch("cron.cancel", &json!({"run_id":finished.run.id}), &local)
        .await
        .unwrap();
    assert_eq!(after["status"], "terminal");
    assert_eq!(
        store.runs(&done.id).unwrap()[0].status,
        RunStatus::Completed
    );

    assert_eq!(
        gateway
            .shared
            .dispatch("cron.cancel", &json!({"run_id":"unknown-run"}), &local)
            .await
            .unwrap_err()
            .code,
        4004
    );
    restarted.abort();
    gateway.shutdown().await.unwrap();
}

#[tokio::test]
async fn native_cron_recover_settles_stuck_runs_and_skips_uncertain_admissions() {
    use axum::{Json, Router, routing::post};
    use mercury_engine::cron::RunStatus;
    use tokio::net::TcpListener;

    async fn model(Json(_request): Json<Value>) -> Json<Value> {
        Json(json!({"choices":[{"message":{"content":"done"}}]}))
    }

    let dir = tempfile::tempdir().unwrap();
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let base = format!("http://{}/v1", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        axum::serve(
            listener,
            Router::new().route("/v1/chat/completions", post(model)),
        )
        .await
        .unwrap();
    });
    let config = Config {
        base_url: base,
        model: "fixture".into(),
        api_key: String::new(),
        ..Default::default()
    };
    let mut gateway = Gateway::start(GatewayConfig::new(dir.path(), config))
        .await
        .unwrap();
    // The scan must not race the live loop; drive the store directly, as scheduler tests do.
    let scheduler_task = gateway.scheduler_task.take().unwrap();
    scheduler_task.abort();
    let _ = scheduler_task.await;
    let local = peer(true);
    let store = &gateway.shared.scheduler;
    let now = chrono::Utc::now();

    // Stuck: chat bound, then deleted.
    let deleted_job = store
        .create(
            cron::Draft {
                prompt: "deleted".into(),
                paused: true,
                ..Default::default()
            },
            now,
        )
        .unwrap();
    let deleted = store
        .claim_gateway_now(&deleted_job.id, "recover-deleted", now)
        .unwrap();
    let deleted_chat = gateway
        .shared
        .library
        .create_background_session("Run chat", "recover-deleted", |_| Ok(()))
        .unwrap();
    store
        .bind_gateway_session(&deleted.run.id, &deleted_chat.id)
        .unwrap();
    store.begin(&deleted, now).unwrap();
    gateway
        .shared
        .library
        .set_session_flags(&deleted_chat.id, Some(true), None)
        .unwrap();
    gateway
        .shared
        .library
        .delete_archived(&deleted_chat.id)
        .unwrap();

    // Stuck: running with no chat ever bound.
    let unbound_job = store
        .create(
            cron::Draft {
                prompt: "unbound".into(),
                paused: true,
                ..Default::default()
            },
            now,
        )
        .unwrap();
    let unbound = store
        .claim_gateway_now(&unbound_job.id, "recover-unbound", now)
        .unwrap();
    store.begin(&unbound, now).unwrap();

    // Uncertain: a saved admission still started, mirroring the scheduler fixture.
    let uncertain_job = store
        .create(
            cron::Draft {
                prompt: "scheduled".into(),
                paused: true,
                ..Default::default()
            },
            now,
        )
        .unwrap();
    let uncertain = store
        .claim_gateway_now(&uncertain_job.id, "recover-uncertain", now)
        .unwrap();
    let workspace = dir.path().canonicalize().unwrap();
    let chat = gateway
        .shared
        .library
        .create_background_session(
            "Run · scheduled",
            &format!("scheduled-run:{}", uncertain.run.id),
            |summary| {
                Settings {
                    source: "scheduled".into(),
                    cwd: Some(workspace.clone()),
                    model: Some("fixture".into()),
                    ..Default::default()
                }
                .save(&summary.directory)
            },
        )
        .unwrap();
    store
        .bind_gateway_session(&uncertain.run.id, &chat.id)
        .unwrap();
    let session = gateway.shared.session(&chat.id).await.unwrap();
    store.begin(&uncertain, now).unwrap();
    let submission = format!("cron:{}", uncertain.run.id);
    gateway
        .shared
        .submit_background(
            session.clone(),
            "scheduled".into(),
            submission.clone(),
            false,
            None,
            None,
        )
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(10), async {
        while gateway
            .shared
            .submission_receipt(&session, &submission)
            .is_none_or(|receipt| receipt["status"] != "terminal")
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    let workers = std::mem::take(&mut *lock(&gateway.shared.turns));
    for worker in workers {
        worker.await.unwrap();
    }
    let path = session.dir.clone();
    gateway.shared.sessions.lock().await.remove(&chat.id);
    drop(session);
    let mut record = mercury_engine::conversation_json(&path).unwrap().unwrap();
    record["authority"]["receipts"][0]["status"] = json!("started");
    record["authority"]["receipts"][0]["outcome"] = Value::Null;
    record["authority"]["receipts"][0]["result"] = Value::Null;
    record["turns"][0]["status"] = json!({"state":"running"});
    mercury_engine::restore_conversation(&path, record.clone()).unwrap();

    let recovered = gateway
        .shared
        .dispatch("cron.recover", &json!({}), &local)
        .await
        .unwrap();
    assert_eq!(recovered["recovered"], 2);
    assert_eq!(recovered["skipped_uncertain"], 1);
    let settled: Vec<&str> = recovered["settled_run_ids"]
        .as_array()
        .unwrap()
        .iter()
        .map(|id| id.as_str().unwrap())
        .collect();
    assert!(
        settled.contains(&deleted.run.id.as_str()) && settled.contains(&unbound.run.id.as_str())
    );
    let deleted_run = store
        .runs(&deleted_job.id)
        .unwrap()
        .into_iter()
        .next()
        .unwrap();
    assert_eq!(deleted_run.status, RunStatus::Failed);
    assert!(deleted_run.error.unwrap().contains("chat was deleted"));
    let unbound_run = store
        .runs(&unbound_job.id)
        .unwrap()
        .into_iter()
        .next()
        .unwrap();
    assert_eq!(unbound_run.status, RunStatus::Failed);
    assert!(
        unbound_run
            .error
            .unwrap()
            .contains("before this run's chat was bound")
    );
    assert_eq!(
        store.runs(&uncertain_job.id).unwrap()[0].status,
        RunStatus::Running,
        "uncertain admission untouched"
    );
    assert_eq!(
        mercury_engine::conversation_json(&path).unwrap().unwrap(),
        record
    );

    // Upstream form: re-observe by request identity, or answer missing.
    let observed = gateway.shared.dispatch("cron.recover",
        &json!({"job_id":uncertain_job.id,"request_id":"recover-uncertain","extra_prompt":null}), &local).await.unwrap();
    assert_eq!(observed["status"], "started");
    assert_eq!(observed["admission_id"], uncertain.run.id);
    assert_eq!(observed["job"]["job_id"], uncertain_job.id);
    let missing = gateway
        .shared
        .dispatch(
            "cron.recover",
            &json!({"job_id":deleted_job.id,"request_id":"never-admitted","extra_prompt":null}),
            &local,
        )
        .await
        .unwrap();
    assert_eq!(missing, json!({"status":"missing","result":null}));

    gateway.shutdown().await.unwrap();
    server.abort();
}
