use super::*;

#[test]
fn a_loop_deadline_crossed_after_a_scan_remains_visible() {
    let deadlines = vec![
        ("inspected".to_owned(), Some(100)),
        ("newly due".to_owned(), Some(101)),
    ];
    assert_eq!(
        next_loop_deadline(deadlines.clone(), 100)
            .unwrap()
            .timestamp_millis(),
        101
    );
    assert!(next_loop_deadline(deadlines, 101).is_none());
}
use axum::{
    Json, Router,
    body::{Body, Bytes},
    http::header,
    response::{IntoResponse, Response},
    routing::post,
};
use futures_util::{StreamExt, stream};
use std::convert::Infallible;
use tokio::{net::TcpListener, time::timeout};

async fn model(Json(request): Json<Value>) -> Response {
    let last = request["messages"].as_array().unwrap().last().unwrap();
    if last["content"] == "slow" {
        let chunk = "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"Waiting\"},\"finish_reason\":null}]}\n\n";
        let body = stream::once(async move { Ok::<_, Infallible>(Bytes::from(chunk)) })
            .chain(stream::pending());
        return (
            [(header::CONTENT_TYPE, "text/event-stream")],
            Body::from_stream(body),
        )
            .into_response();
    }
    let content = if last["content"] == "quiet" {
        "`[SILENT]`"
    } else {
        "done"
    };
    let chunk = json!({"choices":[{"index":0,"delta":{"content":content},"finish_reason":"stop"}]});
    (
        [(header::CONTENT_TYPE, "text/event-stream")],
        format!("data: {chunk}\n\n"),
    )
        .into_response()
}

#[test]
fn a_deadline_crossed_after_a_sweep_wakes_immediately() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open_view(dir.path()).unwrap();
    let checked_at = chrono::DateTime::from_timestamp(1_800_000_000, 0).unwrap();
    store
        .create(
            cron::Draft {
                prompt: "check".into(),
                schedule: "* * * * * *".into(),
                ..Default::default()
            },
            checked_at,
        )
        .unwrap();

    let now = checked_at + chrono::Duration::seconds(1);
    assert_eq!(deadline_wait(&store, checked_at, now), Some(Duration::ZERO));
    assert_eq!(deadline_wait(&store, now, now), None);
}

#[tokio::test]
async fn a_seconds_schedule_runs_twice_before_the_next_poll() {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir(dir.path().join("scripts")).unwrap();
    // Each run outlasts the one-second interval, so the next occurrence comes due while it is live.
    fs::write(
        dir.path().join("scripts/tick.py"),
        "import time\ntime.sleep(1.5)\nprint('tick')",
    )
    .unwrap();
    let store = Store::open_view(dir.path()).unwrap();
    let job = store
        .create(
            cron::Draft {
                script: "tick.py".into(),
                no_agent: true,
                repeat: Some(2),
                schedule: "* * * * * *".into(),
                ..Default::default()
            },
            chrono::Utc::now(),
        )
        .unwrap();
    let config = Config {
        base_url: "http://127.0.0.1:1/v1".into(),
        model: "fixture".into(),
        api_key: String::new(),
        ..Default::default()
    };
    let gateway = Gateway::start(GatewayConfig::new(dir.path(), config))
        .await
        .unwrap();
    let admitted = timeout(Duration::from_secs(13), async {
        loop {
            if store.runs(&job.id).unwrap().len() == 2 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await;
    let completed = if admitted.is_ok() {
        timeout(Duration::from_secs(15), async {
            loop {
                if store
                    .runs(&job.id)
                    .unwrap()
                    .iter()
                    .all(|run| !run.status.live())
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .is_ok()
    } else {
        false
    };
    let runs = store.runs(&job.id).unwrap();
    gateway.shutdown().await.unwrap();
    assert!(
        admitted.is_ok(),
        "both occurrences must be admitted before the 15-second recovery poll: {runs:?}"
    );
    assert!(
        completed && runs.iter().all(|run| run.status == RunStatus::Completed),
        "both scripts must complete: {runs:?}"
    );
}

#[tokio::test]
async fn a_claimed_run_stays_recoverable_when_admission_pauses() {
    let dir = tempfile::tempdir().unwrap();
    let (gateway, server) = isolated_gateway(dir.path()).await;
    let store = &gateway.shared.scheduler;
    let now = chrono::Utc::now();
    let job = store
        .create(
            cron::Draft {
                prompt: "scheduled".into(),
                paused: true,
                ..Default::default()
            },
            now,
        )
        .unwrap();
    let claim = store.claim_gateway_now(&job.id, "manual", now).unwrap();
    gateway.shared.admission_paused.cancel();

    run(gateway.shared.clone(), store.clone(), claim)
        .await
        .unwrap();

    let runs = store.gateway_claims().unwrap();
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].run.status, RunStatus::Claimed);
    assert!(runs[0].run.gateway_session.is_none());
    assert!(!gateway.shared.drain_scheduler_pending().unwrap());
    gateway.shutdown().await.unwrap();
    server.abort();
}

#[tokio::test]
async fn a_run_whose_chat_was_deleted_ends_and_frees_its_slot() {
    let dir = tempfile::tempdir().unwrap();
    let (gateway, server) = isolated_gateway(dir.path()).await;
    let store = &gateway.shared.scheduler;
    let now = chrono::Utc::now();
    let job = store
        .create(
            cron::Draft {
                prompt: "reminder".into(),
                paused: true,
                ..Default::default()
            },
            now,
        )
        .unwrap();
    let claim = store.claim_gateway_now(&job.id, "manual", now).unwrap();
    let chat = gateway
        .shared
        .library
        .create_background_session("Run chat", "sample", |_| Ok(()))
        .unwrap();
    store.bind_gateway_session(&claim.run.id, &chat.id).unwrap();
    store.begin(&claim, now).unwrap();
    gateway
        .shared
        .library
        .set_session_flags(&chat.id, Some(true), None)
        .unwrap();
    gateway.shared.library.delete_archived(&chat.id).unwrap();
    store.cancel(&claim.run.id).unwrap();
    let recovered = store.gateway_claims().unwrap().pop().unwrap();
    run(gateway.shared.clone(), store.clone(), recovered)
        .await
        .unwrap();
    assert!(store.gateway_claims().unwrap().is_empty());
    assert_eq!(store.runs(&job.id).unwrap()[0].status, RunStatus::Cancelled);
    server.abort();
}

async fn isolated_gateway(root: &Path) -> (RunningGateway, JoinHandle<()>) {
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
        kind: Default::default(),
        commandcode_env_zdr: None,
        cliproxyapi: None,
        base_url: base,
        model: "fixture".into(),
        api_key: String::new(),
    };
    let mut gateway = Gateway::start(GatewayConfig::new(root, config))
        .await
        .unwrap();
    let scheduler = gateway.scheduler_task.take().unwrap();
    scheduler.abort();
    let _ = scheduler.await;
    (gateway, server)
}

async fn bound_claim(gateway: &RunningGateway) -> (Claim, Arc<LiveSession>) {
    bound_claim_for(
        gateway,
        cron::Draft {
            prompt: "scheduled".into(),
            paused: true,
            ..Default::default()
        },
    )
    .await
}

async fn bound_claim_for(
    gateway: &RunningGateway,
    draft: cron::Draft,
) -> (Claim, Arc<LiveSession>) {
    let store = &gateway.shared.scheduler;
    let job = store.create(draft, chrono::Utc::now()).unwrap();
    let claim = store
        .claim_gateway_now(&job.id, "manual", chrono::Utc::now())
        .unwrap();
    let mut route = gateway.shared.profile_model();
    let workspace = prepare_workspace(store, &claim, &mut route.config).unwrap();
    let session = session_for(&gateway.shared, store, &claim, &workspace, &route)
        .await
        .unwrap();
    store.begin(&claim, chrono::Utc::now()).unwrap();
    let claim = store
        .gateway_claims()
        .unwrap()
        .into_iter()
        .find(|saved| saved.run.id == claim.run.id)
        .unwrap();
    (claim, session)
}

#[tokio::test]
async fn a_legacy_pinned_chat_is_bound_only_before_admission_on_the_original_route() {
    for case in [
        "unchanged",
        "provider",
        "model",
        "source",
        "workspace",
        "missing model",
        "admitted",
    ] {
        let dir = tempfile::tempdir().unwrap();
        let (gateway, server) = isolated_gateway(dir.path()).await;
        let shared = &gateway.shared;
        let store = &shared.scheduler;
        let route = shared.profile_model();
        let now = chrono::Utc::now();
        let job = store
            .create(
                cron::Draft {
                    provider: Some(route.config.base_url.clone()),
                    model: Some(route.config.model.clone()),
                    prompt: "scheduled".into(),
                    paused: true,
                    ..Default::default()
                },
                now,
            )
            .unwrap();
        let claim = store.claim_gateway_now(&job.id, "manual", now).unwrap();
        let workspace = prepare_workspace(store, &claim, &mut route.config.clone()).unwrap();
        let settings = Settings {
            source: if case == "source" {
                "desktop"
            } else {
                "scheduled"
            }
            .into(),
            cwd: Some(if case == "workspace" {
                dir.path().to_owned()
            } else {
                workspace
            }),
            model: match case {
                "model" => Some("different".into()),
                "missing model" => None,
                _ => Some(route.config.model.clone()),
            },
            ..Default::default()
        };
        let chat = shared
            .library
            .create_background_session(
                "Run",
                &format!("scheduled-run:{}", claim.run.id),
                |summary| settings.save(&summary.directory),
            )
            .unwrap();
        store.bind_gateway_session(&claim.run.id, &chat.id).unwrap();
        let replacement = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        if case == "admitted" {
            store.begin(&claim, now).unwrap();
            let session = shared.session(&chat.id).await.unwrap();
            let submission = format!("cron:{}", claim.run.id);
            shared
                .submit_background(
                    session.clone(),
                    job.prompt.clone(),
                    submission.clone(),
                    false,
                    None,
                    None,
                )
                .await
                .unwrap();
            wait_for_receipt(shared, &session, &submission, "terminal").await;
        }
        if matches!(case, "provider" | "admitted") {
            lock(&shared.provider).config.base_url =
                format!("http://{}/v1", replacement.local_addr().unwrap());
        }
        let recovered = store.gateway_claims().unwrap().pop().unwrap();
        run(shared.clone(), store.clone(), recovered).await.unwrap();
        let saved = Settings::read(&chat.directory).unwrap();
        let result = &store.runs(&job.id).unwrap()[0];
        assert_eq!(
            result.status,
            if matches!(case, "unchanged" | "admitted") {
                RunStatus::Completed
            } else {
                RunStatus::Failed
            },
            "{case}"
        );
        assert_eq!(
            saved.model_endpoint.is_some(),
            case == "unchanged",
            "{case}"
        );
        if case == "unchanged" {
            assert!(
                saved.model_endpoint
                    == Some(provider_catalog::ModelEndpoint::new(None, &route.config).unwrap())
            );
        }
        let record = read_record(&chat.directory).unwrap();
        let count = usize::from(matches!(case, "unchanged" | "admitted"));
        assert_eq!(record.history.turns.len(), count, "{case}");
        assert_eq!(
            record.authority.map_or(0, |a| a.receipts.len()),
            count,
            "{case}"
        );
        assert!(
            timeout(Duration::from_millis(50), replacement.accept())
                .await
                .is_err()
        );
        server.abort();
    }
}

#[tokio::test]
async fn a_prepared_pinned_job_never_submits_to_a_replacement_default() {
    for change in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let (gateway, server) = isolated_gateway(dir.path()).await;
        let store = &gateway.shared.scheduler;
        let replacement = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let mut route = gateway.shared.profile_model();
        let now = chrono::Utc::now();
        let job = store
            .create(
                cron::Draft {
                    provider: Some(route.config.base_url.clone()),
                    model: Some(route.config.model.clone()),
                    prompt: "Reviewed routine".into(),
                    paused: true,
                    ..Default::default()
                },
                now,
            )
            .unwrap();
        let claim = store.claim_gateway_now(&job.id, "manual", now).unwrap();
        let workspace = prepare_workspace(store, &claim, &mut route.config).unwrap();
        if change {
            lock(&gateway.shared.provider).config.base_url =
                format!("http://{}/v1", replacement.local_addr().unwrap());
        }
        let result = session_for(&gateway.shared, store, &claim, &workspace, &route).await;
        if change {
            assert!(result.is_err());
        } else {
            let session = result.unwrap();
            assert_eq!(lock(&session.config).base_url, route.config.base_url);
            assert!(lock(&session.settings).model_endpoint.is_some());
            gateway
                .shared
                .submit_background(
                    session,
                    job.prompt.clone(),
                    claim.run.id.clone(),
                    false,
                    Some(&route),
                    None,
                )
                .await
                .unwrap();
        }
        assert!(
            timeout(Duration::from_millis(100), replacement.accept())
                .await
                .is_err()
        );
        server.abort();
    }
}

#[tokio::test]
async fn a_pinned_admission_rejects_a_changed_route_but_replays_its_existing_receipt() {
    let dir = tempfile::tempdir().unwrap();
    let (gateway, server) = isolated_gateway(dir.path()).await;
    let shared = &gateway.shared;
    let route = shared.profile_model();
    let (claim, session) = bound_claim_for(
        &gateway,
        cron::Draft {
            provider: Some(route.config.base_url.clone()),
            model: Some(route.config.model.clone()),
            prompt: "scheduled".into(),
            paused: true,
            ..Default::default()
        },
    )
    .await;
    let submission = format!("cron:{}", claim.run.id);
    for change in ["model", "endpoint", "credential", "group"] {
        {
            let _admissions = lock(&shared.admissions);
            let mut settings = lock(&session.settings);
            let mut config = lock(&session.config);
            match change {
                "model" => config.model = "alternate".into(),
                "endpoint" => settings.model_endpoint = None,
                "credential" => config.api_key = "replacement".into(),
                "group" => settings.generation_options.provider_group = Some("alternate".into()),
                _ => unreachable!(),
            }
        }
        let error = shared
            .submit_background(
                session.clone(),
                "scheduled".into(),
                submission.clone(),
                false,
                Some(&route),
                None,
            )
            .await
            .unwrap_err();
        assert_eq!(error.data["reason"], "provider_changed", "{change}");
        assert!(
            lock(&session.view).authority.receipts.is_empty(),
            "{change}"
        );
        {
            let _admissions = lock(&shared.admissions);
            let mut settings = lock(&session.settings);
            let mut config = lock(&session.config);
            config.model.clone_from(&route.config.model);
            config.api_key.clone_from(&route.config.api_key);
            settings.model_endpoint = Some(route.admission_endpoint().unwrap());
            settings
                .generation_options
                .provider_group
                .clone_from(&route.group);
        }
    }
    let admitted = shared
        .submit_background(
            session.clone(),
            "scheduled".into(),
            submission.clone(),
            false,
            Some(&route),
            None,
        )
        .await
        .unwrap();
    wait_for_receipt(shared, &session, &submission, "terminal").await;
    {
        let _admissions = lock(&shared.admissions);
        lock(&session.config).model = "alternate".into();
    }
    let replay = shared
        .submit_background(
            session.clone(),
            "scheduled".into(),
            submission,
            false,
            Some(&route),
            None,
        )
        .await
        .unwrap();
    assert_eq!(admitted["admission_id"], replay["admission_id"]);
    {
        let view = lock(&session.view);
        assert_eq!(view.authority.receipts.len(), 1);
        assert_eq!(view.authority.receipts[0].model, route.config.model);
    }
    gateway.shutdown().await.unwrap();
    server.abort();
}

#[tokio::test]
async fn browser_inbox_routine_runs_once_and_keeps_both_chats_across_replay() {
    let dir = tempfile::tempdir().unwrap();
    let (gateway, server) = isolated_gateway(dir.path()).await;
    let shared = &gateway.shared;
    let store = &shared.scheduler;
    let now = chrono::Utc::now();
    let ms = now.timestamp_millis();
    let create = || JobOperation::CreateInbox {
        key: format!(
            "{:08x}-{:04x}-7000-8000-000000000001",
            ms >> 16,
            ms & 0xffff
        ),
        name: "Report".into(),
        prompt: "scheduled".into(),
        schedule: "in 1m".into(),
    };
    let saved = change_job(shared.clone(), create()).await.unwrap();
    let mut due = store.claim_due(now + chrono::Duration::minutes(2)).unwrap();
    assert_eq!(due.len(), 1);
    let claim = due.pop().unwrap();
    assert_eq!(saved["job_id"], claim.job.id);
    let id = claim.run.id.clone();
    run(shared.clone(), store.clone(), claim).await.unwrap();
    assert_eq!(change_job(shared.clone(), create()).await.unwrap(), saved);
    assert!(
        store
            .claim_due(now + chrono::Duration::minutes(5))
            .unwrap()
            .is_empty()
    );
    let (items, unread) = store.inbox_items(50).unwrap();
    assert_eq!((items.len(), unread), (1, 1));
    let item = &items[0];
    assert_eq!(item.run_id, id);
    assert_eq!(item.output, "done");
    assert_ne!(item.session_id, item.routine_session_id);
    for chat in [&item.session_id, &item.routine_session_id] {
        assert!(shared.library.session(chat.as_ref().unwrap()).is_ok());
    }
    store
        .set_inbox_read(&item.id, true, chrono::Utc::now())
        .unwrap()
        .unwrap();
    let reopened = Store::open_view(dir.path()).unwrap();
    let (items, unread) = reopened.inbox_items(50).unwrap();
    assert_eq!(
        (reopened.jobs().unwrap().len(), items.len(), unread),
        (1, 1, 0)
    );
    assert_eq!(items[0].run_id, id);
    server.abort();
}

#[tokio::test]
async fn a_scheduled_run_keeps_its_own_folder_and_leaves_the_users_new_chat_alone() {
    let dir = tempfile::tempdir().unwrap();
    let (project, job_folder) = (dir.path().join("project-a"), dir.path().join("job-b"));
    fs::create_dir(&project).unwrap();
    fs::create_dir(&job_folder).unwrap();
    fs::write(
        dir.path().join("agent-settings.json"),
        serde_json::json!({"default_directory": project}).to_string(),
    )
    .unwrap();
    let library = Library::open(dir.path()).unwrap();
    let blank = library.create_session(None, None).unwrap();
    let (gateway, server) = isolated_gateway(dir.path()).await;
    let (claim, session) = bound_claim_for(
        &gateway,
        cron::Draft {
            prompt: "scheduled".into(),
            workdir: Some(job_folder.clone()),
            paused: true,
            ..Default::default()
        },
    )
    .await;
    let run_chat = claim.run.gateway_session.clone().unwrap();
    assert_ne!(run_chat, blank.id, "the run has a chat of its own");
    assert_eq!(
        library.active_session().unwrap().map(|s| s.id),
        Some(blank.id.clone()),
        "the user's selection is unchanged"
    );
    assert_eq!(library.session(&blank.id).unwrap().title, "New chat");
    assert_eq!(
        library.session(&run_chat).unwrap().project_id,
        None,
        "not filed under the default project"
    );
    assert_eq!(
        gateway
            .shared
            .library
            .workspace_for_session(&run_chat)
            .unwrap(),
        None
    );
    assert_eq!(
        session.settings.lock().unwrap().cwd.as_deref(),
        Some(job_folder.canonicalize().unwrap().as_path())
    );
    server.abort();
}

#[test]
fn a_completion_records_silence_and_a_human_steer() {
    let mut payload = json!({"text":"","status":"complete"});
    mark_delivery(&mut payload, true, false);
    assert_eq!(payload["silenced"], true);
    assert_eq!(payload["interactive"], Value::Null);
    let mut payload = json!({"text":"[SILENT]","status":"complete"});
    mark_delivery(&mut payload, false, true);
    assert_eq!(
        payload["interactive"], true,
        "a replay quotes the steered reply"
    );
    assert_eq!(payload["silenced"], Value::Null);
    let mut payload = json!({"text":"done","status":"complete"});
    mark_delivery(&mut payload, false, false);
    assert_eq!(
        payload,
        json!({"text":"done","status":"complete"}),
        "an ordinary delivery adds nothing"
    );
}

#[tokio::test]
async fn a_restricted_turn_keeps_its_held_reply_off_the_wire() {
    let dir = tempfile::tempdir().unwrap();
    let (gateway, server) = isolated_gateway(dir.path()).await;
    let id = gateway
        .shared
        .library
        .create_session(None, None)
        .unwrap()
        .id;
    let session = gateway.shared.session(&id).await.unwrap();
    let mut stream = TurnStream {
        first_tool_feedback: None,
        unattended: false,
        silence_eligible: true,
        hold: ReplyHold::for_turn(true),
        approval_context: None,
        id: "turn".into(),
        actor: EffectActor::operator(None),
        workspace: None,
        segment: 0,
        offset: 0,
        sealed: Default::default(),
        tools: Default::default(),
        results: Default::default(),
    };
    assert_eq!(
        stream.hold.chunk("A streamed reply."),
        None,
        "the reply is held first"
    );
    let deltas = |session: &Arc<LiveSession>| {
        let view = lock(&session.view);
        view.replay_after(0)
            .filter(|event| event["type"] == "message.delta")
            .map(|event| {
                event["payload"]["text"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned()
            })
            .collect::<Vec<_>>()
    };
    gateway.shared.settle_finish(&session, &mut stream, true);
    assert!(
        deltas(&session).is_empty(),
        "a restricted turn broadcasts nothing"
    );
    gateway.shared.settle_finish(&session, &mut stream, false);
    assert_eq!(
        deltas(&session),
        ["A streamed reply."],
        "the ordinary turn gets its answer once"
    );
    gateway.shutdown().await.unwrap();
    server.abort();
}

#[tokio::test]
async fn a_quiet_agent_run_keeps_its_transcript_and_skips_channel_delivery() {
    let dir = tempfile::tempdir().unwrap();
    let (gateway, server) = isolated_gateway(dir.path()).await;
    let store = &gateway.shared.scheduler;
    let mut quiet_chat = None;
    let mut normal_chat = None;
    for (prompt, expected) in [("quiet", ""), ("scheduled", "done")] {
        let job = store
            .create(
                cron::Draft {
                    prompt: prompt.into(),
                    deliver: format!("channel:route-{}", "a".repeat(64)),
                    paused: true,
                    ..Default::default()
                },
                chrono::Utc::now(),
            )
            .unwrap();
        let claim = store
            .claim_gateway_now(&job.id, prompt, chrono::Utc::now())
            .unwrap();
        run(gateway.shared.clone(), store.clone(), claim)
            .await
            .unwrap();
        let result = store.runs(&job.id).unwrap().pop().unwrap();
        assert_eq!(result.status, RunStatus::Completed);
        assert_eq!(result.output, expected);
        let chat = result.gateway_session.clone().unwrap();
        let session = gateway.shared.session(&chat).await.unwrap();
        if expected.is_empty() {
            assert!(result.delivery.is_none());
            let run_dir = gateway.shared.library.session_dir(&chat).unwrap();
            let record = read_record(&run_dir).unwrap();
            assert!(record.history.turns[0].entries.iter().any(|entry| {
                matches!(entry, mercury_engine::Entry::Assistant { text, .. } if text == "`[SILENT]`")
            }), "the audit record keeps the marker");
            let view = lock(&session.view);
            // The receipt is what a restart or a settlement retry replays: no reply text,
            // and the silence verdict travels with it.
            let receipt = view
                .authority
                .receipts
                .iter()
                .find(|receipt| {
                    receipt.input_id.as_deref() == Some(format!("cron:{}", result.id).as_str())
                })
                .expect("the run's admission");
            assert_eq!(receipt.result.as_ref().unwrap()["text"], "");
            assert_eq!(receipt.result.as_ref().unwrap()["silenced"], true);
            // The viewer's transcript keeps the row's identity and turn status but withholds
            // the marker; a second read (a reconnect) projects the same rows.
            let rows = transcript(&chat, &view.history, Some(&view.authority));
            assert_eq!(rows.len(), 2, "{rows:?}");
            let marker = &rows[1];
            assert_eq!(marker["role"], "assistant");
            assert_eq!(marker["display_kind"], "hidden");
            assert_eq!(marker["text"], "");
            assert_eq!(marker["row_id"], 2);
            let turn_id = marker["turn_id"].as_str().expect("a projected turn id");
            assert_eq!(marker["message_id"], format!("{turn_id}-row-1"));
            assert_eq!(marker["turn_status"], "complete");
            // A running reply that is still a marker prefix stays hidden.
            let mut growing = view.history.clone();
            let turn = growing.turns.last_mut().unwrap();
            turn.status = mercury_engine::Status::Running;
            if let mercury_engine::Entry::Assistant { text, .. } = turn.entries.last_mut().unwrap()
            {
                *text = "`[SI".into();
            }
            let projected = transcript(&chat, &growing, Some(&view.authority));
            assert_eq!(projected[1]["display_kind"], "hidden", "{projected:?}");
            assert_eq!(projected[1]["text"], "", "{projected:?}");
            // A steer and an ordinary answer do not resurrect the earlier marker.
            let mut steered = view.history.clone();
            let turn = steered.turns.last_mut().unwrap();
            turn.entries.push(mercury_engine::Entry::User {
                text: "steer".into(),
            });
            turn.entries.push(mercury_engine::Entry::Assistant {
                text: "A real answer.".into(),
                calls: vec![],
                continuation: None,
            });
            let projected = transcript(&chat, &steered, Some(&view.authority));
            assert_eq!(projected[1]["display_kind"], "hidden", "{projected:?}");
            assert_eq!(projected[3]["text"], "A real answer.", "{projected:?}");
            // A human steer asking for the literal marker keeps the earlier automation
            // marker hidden and shows the interactive reply.
            let mut literal = steered.clone();
            let turn = literal.turns.last_mut().unwrap();
            turn.entries.push(mercury_engine::Entry::User {
                text: "print [SILENT]".into(),
            });
            turn.entries.push(mercury_engine::Entry::Assistant {
                text: "[SILENT]".into(),
                calls: vec![],
                continuation: None,
            });
            let projected = transcript(&chat, &literal, Some(&view.authority));
            assert_eq!(projected[1]["display_kind"], "hidden", "{projected:?}");
            assert_eq!(
                projected[5]["text"], "[SILENT]",
                "a steered reply is interactive"
            );
            // The inverse: the same marker in an ordinary chat stays visible.
            let ordinary = transcript(&chat, &view.history, None);
            assert_eq!(ordinary[1]["text"], "`[SILENT]`", "{ordinary:?}");
            // An empty trailing entry does not hide an earlier marker from the preview check.
            let mut trailing = view.history.clone();
            trailing
                .turns
                .last_mut()
                .unwrap()
                .entries
                .push(mercury_engine::Entry::Assistant {
                    text: String::new(),
                    calls: vec![],
                    continuation: None,
                });
            assert_eq!(visible_last_reply(&trailing, Some(&view.authority)), None);
            // A settled steer is interactive delivery, so its literal marker is quoted.
            let mut hold = ReplyHold::for_turn(true);
            assert_eq!(hold.chunk("[SILENT]"), None);
            assert_eq!(hold.boundary(), None);
            let stream = TurnStream {
                first_tool_feedback: None,
                unattended: false,
                silence_eligible: true,
                hold,
                approval_context: None,
                id: "turn".into(),
                actor: receipt
                    .effect_actor()
                    .cloned()
                    .expect("scheduled turn actor"),
                workspace: receipt.workspace.clone(),
                segment: 0,
                offset: 0,
                sealed: Default::default(),
                tools: Default::default(),
                results: Default::default(),
            };
            let turn = view.history.turns.last().unwrap().clone();
            assert_eq!(
                settled_reply(&stream, Some(&turn), "complete"),
                ("`[SILENT]`".into(), false)
            );
            quiet_chat = Some(chat.clone());
            assert_eq!(
                transcript(&chat, &view.history, Some(&view.authority)),
                rows
            );
            drop(view);
            let page = stored_transcript_page(&chat, &json!({}), &session).unwrap();
            assert_eq!(page["count"], 2);
            for key in [
                "role",
                "row_id",
                "message_id",
                "display_kind",
                "text",
                "turn_status",
            ] {
                assert_eq!(page["messages"][1][key], rows[1][key], "{key}");
            }
        } else {
            normal_chat = Some(chat.clone());
            assert_eq!(
                result.delivery.unwrap().status,
                DeliveryStatus::MissingRoute
            );
            let view = lock(&session.view);
            let rows = transcript(&chat, &view.history, Some(&view.authority));
            assert_eq!(rows.len(), 2, "{rows:?}");
            assert_eq!(rows[1]["text"], "done");
            assert_eq!(rows[1]["display_kind"], serde_json::Value::Null);
            let receipt = view
                .authority
                .receipts
                .iter()
                .find(|receipt| {
                    receipt.input_id.as_deref() == Some(format!("cron:{}", result.id).as_str())
                })
                .expect("the run's admission");
            assert_eq!(
                receipt.result.as_ref().unwrap()["silenced"],
                serde_json::Value::Null
            );
        }
    }
    // Previews: an automation marker is not a reply, and an ordinary chat keeps it.
    let human = gateway.shared.library.create_session(None, None).unwrap();
    mercury_engine::restore_conversation(
        &human.directory,
        json!({"version":1,"turns":[{
        "prompt":"print the marker","model":"fixture",
        "entries":[{"role":"assistant","text":"[SILENT]","calls":[]}],
        "status":{"state":"complete"}}]}),
    )
    .unwrap();
    let peer = Peer {
        id: new_id(),
        events: Arc::default(),
        stop: CancellationToken::new(),
        canonical: true,
        local_native: true,
        principal: None,
        allow_unattached: false,
        verified_identity: None,
        member: None,
        provider_admin: true,
    };
    let listed = gateway
        .shared
        .dispatch(
            "session.list",
            &json!({"scope":"stored","limit":100}),
            &peer,
        )
        .await
        .unwrap();
    let row = |id: &str| {
        listed["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["id"] == id)
            .cloned()
            .unwrap()
    };
    assert_eq!(
        row(quiet_chat.as_deref().unwrap())["last_reply"],
        Value::Null
    );
    assert_eq!(row(normal_chat.as_deref().unwrap())["last_reply"], "done");
    assert_eq!(row(&human.id)["last_reply"], "[SILENT]");
    let url = format!("{}/api/sessions?limit=100", gateway.http_url());
    let page: Value = reqwest::Client::new()
        .get(url)
        .bearer_auth(gateway.token())
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let row = |id: &str| {
        page["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["id"] == id)
            .cloned()
            .unwrap()
    };
    assert_eq!(
        row(quiet_chat.as_deref().unwrap())["last_reply_preview"],
        Value::Null
    );
    assert_eq!(
        row(normal_chat.as_deref().unwrap())["last_reply_preview"],
        "done"
    );
    assert_eq!(row(&human.id)["last_reply_preview"], "[SILENT]");
    gateway.shutdown().await.unwrap();
    server.abort();
    // A restart reads the verdict from the durable admission, not from this process.
    let (gateway, server) = isolated_gateway(dir.path()).await;
    let chat = quiet_chat.expect("the quiet run's chat");
    let session = gateway.shared.session(&chat).await.unwrap();
    {
        let view = lock(&session.view);
        let rows = transcript(&chat, &view.history, Some(&view.authority));
        assert_eq!(rows.len(), 2, "{rows:?}");
        assert_eq!(rows[1]["display_kind"], "hidden");
        assert_eq!(rows[1]["text"], "");
    }
    gateway.shutdown().await.unwrap();
    server.abort();
}

/// A completed quiet routine run and the chat it produced.
async fn quiet_run_chat(gateway: &RunningGateway) -> String {
    let store = &gateway.shared.scheduler;
    let job = store
        .create(
            cron::Draft {
                prompt: "quiet".into(),
                paused: true,
                ..Default::default()
            },
            chrono::Utc::now(),
        )
        .unwrap();
    let claim = store
        .claim_gateway_now(&job.id, "quiet", chrono::Utc::now())
        .unwrap();
    run(gateway.shared.clone(), store.clone(), claim)
        .await
        .unwrap();
    store
        .runs(&job.id)
        .unwrap()
        .pop()
        .unwrap()
        .gateway_session
        .unwrap()
}

/// Append entries to the only turn of a stored chat, the shape a reload reads.
fn append_to_stored_turn(directory: &Path, entries: &[Value]) {
    let mut saved = mercury_engine::conversation_json(directory)
        .unwrap()
        .expect("the chat's record");
    saved["turns"][0]["entries"]
        .as_array_mut()
        .unwrap()
        .extend_from_slice(entries);
    mercury_engine::restore_conversation(directory, saved).unwrap();
}

fn listing_peer() -> Peer {
    Peer {
        id: new_id(),
        events: Arc::default(),
        stop: CancellationToken::new(),
        canonical: true,
        local_native: true,
        principal: None,
        allow_unattached: false,
        verified_identity: None,
        member: None,
        provider_admin: true,
    }
}

/// The previews a stored chat carries, from the RPC list and the REST list.
async fn listed_previews(gateway: &RunningGateway, chat: &str) -> (Value, Value) {
    let listed = gateway
        .shared
        .dispatch(
            "session.list",
            &json!({"scope":"stored","limit":100}),
            &listing_peer(),
        )
        .await
        .unwrap();
    let last_reply = listed["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == chat)
        .map(|row| row["last_reply"].clone())
        .unwrap();
    let page: Value = reqwest::Client::new()
        .get(format!("{}/api/sessions?limit=100", gateway.http_url()))
        .bearer_auth(gateway.token())
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let preview = page["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == chat)
        .map(|row| row["last_reply_preview"].clone())
        .unwrap();
    (last_reply, preview)
}

#[tokio::test]
async fn a_steered_routine_keeps_its_literal_reply_across_a_reload() {
    let dir = tempfile::tempdir().unwrap();
    let (gateway, server) = isolated_gateway(dir.path()).await;
    let chat = quiet_run_chat(&gateway).await;
    let run_dir = gateway.shared.library.session_dir(&chat).unwrap();
    // The stored shape of an automation turn a human interrupted: the marker the routine
    // produced, then the request for the literal marker and the answer to that request.
    append_to_stored_turn(
        &run_dir,
        &[
            json!({"role":"user","text":"print the literal marker"}),
            json!({"role":"assistant","text":"[SILENT]","calls":[]}),
        ],
    );
    gateway.shutdown().await.unwrap();
    server.abort();

    let (gateway, server) = isolated_gateway(dir.path()).await;
    // Both list paths read the stored record here: the chat is not open in this gateway.
    let (last_reply, preview) = listed_previews(&gateway, &chat).await;
    assert_eq!(
        last_reply, "[SILENT]",
        "the steered reply is the chat's last reply"
    );
    assert_eq!(preview, "[SILENT]", "and the preview of it");
    let session = gateway.shared.session(&chat).await.unwrap();
    {
        let view = lock(&session.view);
        let rows = transcript(&chat, &view.history, Some(&view.authority));
        assert_eq!(rows.len(), 4, "{rows:?}");
        assert_eq!(
            rows[1]["display_kind"], "hidden",
            "the automation marker stays withheld"
        );
        assert_eq!(rows[1]["text"], "");
        assert_eq!(
            rows[1]["row_id"], 2,
            "the marker keeps its row and message id"
        );
        assert_eq!(
            rows[3]["text"], "[SILENT]",
            "the steered reply is interactive delivery"
        );
        assert_eq!(rows[3]["display_kind"], Value::Null, "{rows:?}");
    }
    let page = stored_transcript_page(&chat, &json!({}), &session).unwrap();
    assert_eq!(page["messages"][1]["display_kind"], "hidden", "{page:?}");
    assert_eq!(page["messages"][3]["text"], "[SILENT]");
    gateway.shutdown().await.unwrap();
    server.abort();
}

#[tokio::test]
async fn an_empty_trailing_entry_keeps_a_silenced_marker_out_of_the_previews() {
    let dir = tempfile::tempdir().unwrap();
    let (gateway, server) = isolated_gateway(dir.path()).await;
    let chat = quiet_run_chat(&gateway).await;
    let run_dir = gateway.shared.library.session_dir(&chat).unwrap();
    // The marker is the last nonempty reply even when an empty assistant entry follows it,
    // so the visibility check and the preview text have to read that same row.
    append_to_stored_turn(
        &run_dir,
        &[json!({"role":"assistant","text":"","calls":[]})],
    );
    gateway.shutdown().await.unwrap();
    server.abort();

    let (gateway, server) = isolated_gateway(dir.path()).await;
    let (last_reply, preview) = listed_previews(&gateway, &chat).await;
    assert_eq!(
        last_reply,
        Value::Null,
        "the silenced marker is not a reply"
    );
    assert_eq!(preview, Value::Null);
    let session = gateway.shared.session(&chat).await.unwrap();
    {
        let view = lock(&session.view);
        let rows = transcript(&chat, &view.history, Some(&view.authority));
        assert_eq!(rows[1]["display_kind"], "hidden", "{rows:?}");
        assert_eq!(rows[2]["text"], "", "{rows:?}");
    }
    gateway.shutdown().await.unwrap();
    server.abort();
}

#[tokio::test]
async fn a_routine_run_after_archiving_uses_a_new_conversation() {
    let dir = tempfile::tempdir().unwrap();
    let (gateway, server) = isolated_gateway(dir.path()).await;
    let store = &gateway.shared.scheduler;
    let job = store
        .create(
            cron::Draft {
                prompt: "scheduled".into(),
                paused: true,
                ..Default::default()
            },
            chrono::Utc::now(),
        )
        .unwrap();
    let first = store
        .claim_gateway_now(&job.id, "before-archive", chrono::Utc::now())
        .unwrap();
    run(gateway.shared.clone(), store.clone(), first)
        .await
        .unwrap();
    let old = routine_for(&gateway.shared, &job.id, job.title())
        .await
        .unwrap();
    let old_id = lock(&old.summary).id.clone();
    assert_eq!(read_record(&old.dir).unwrap().history.turns.len(), 1);
    gateway.shared.library.set_archived(&old_id, true).unwrap();

    let second = store
        .claim_gateway_now(&job.id, "after-archive", chrono::Utc::now())
        .unwrap();
    run(gateway.shared.clone(), store.clone(), second)
        .await
        .unwrap();
    let current = routine_for(&gateway.shared, &job.id, job.title())
        .await
        .unwrap();
    let current_id = lock(&current.summary).id.clone();
    assert_ne!(current_id, old_id);
    assert_eq!(read_record(&current.dir).unwrap().history.turns.len(), 1);
    assert!(gateway.shared.library.session(&old_id).unwrap().archived);
    assert_eq!(read_record(&old.dir).unwrap().history.turns.len(), 1);
    server.abort();
}

#[tokio::test]
async fn recovering_a_published_run_keeps_its_routine_destination() {
    let dir = tempfile::tempdir().unwrap();
    let (gateway, server) = isolated_gateway(dir.path()).await;
    let store = &gateway.shared.scheduler;
    let (claim, _) = bound_claim(&gateway).await;
    let turn = mercury_engine::Turn {
        message_times: vec![],
        prompt: "scheduled".into(),
        context: String::new(),
        attachments: vec![],
        model: "fixture".into(),
        entries: vec![mercury_engine::Entry::Assistant {
            continuation: None,
            text: "done".into(),
            calls: vec![],
        }],
        status: mercury_engine::Status::Complete,
    };
    assert!(matches!(
        publish_routine_turn(&gateway.shared, store, &claim, &turn, None)
            .await
            .unwrap(),
        RoutinePublication::Settled(None)
    ));
    let saved = store
        .gateway_claims()
        .unwrap()
        .into_iter()
        .find(|saved| saved.run.id == claim.run.id)
        .unwrap();
    let archived_id = saved.run.gateway_routine_session.as_deref().unwrap();
    let archived = gateway
        .shared
        .library
        .set_archived(archived_id, true)
        .unwrap();
    let replacement = routine_for(&gateway.shared, &claim.job.id, claim.job.title())
        .await
        .unwrap();
    assert_ne!(lock(&replacement.summary).id, archived_id);

    assert!(matches!(
        publish_routine_turn(&gateway.shared, store, &saved, &turn, None)
            .await
            .unwrap(),
        RoutinePublication::Settled(None)
    ));
    assert_eq!(
        read_record(&archived.directory)
            .unwrap()
            .history
            .turns
            .len(),
        1
    );
    assert!(
        read_record(&replacement.dir)
            .unwrap()
            .history
            .turns
            .is_empty()
    );
    server.abort();
}

#[tokio::test]
async fn scheduled_runs_appear_as_cron_chats_for_stock_clients() {
    let dir = tempfile::tempdir().unwrap();
    let library = Library::open(dir.path()).unwrap();
    let run = library.create_session(None, Some("Run · nightly")).unwrap();
    Settings {
        source: "scheduled".into(),
        ..Default::default()
    }
    .save(&run.directory)
    .unwrap();
    let mut history = mercury_engine::History::default();
    history.turns.push(mercury_engine::Turn {
        message_times: vec![],
        prompt: "scheduled".into(),
        context: String::new(),
        attachments: vec![],
        model: "fixture".into(),
        entries: vec![mercury_engine::Entry::Assistant {
            continuation: None,
            text: "done".into(),
            calls: vec![],
        }],
        status: mercury_engine::Status::Complete,
    });
    mercury_engine::restore_conversation(&run.directory, serde_json::to_value(&history).unwrap())
        .unwrap();
    let (gateway, server) = isolated_gateway(dir.path()).await;
    let sidebar: Value = reqwest::Client::new()
        .get(format!(
            "{}/api/profiles/sessions/sidebar?recents_profile=default&recents_exclude=cron",
            gateway.http_url()
        ))
        .bearer_auth(gateway.token())
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let ids = |list: &Value| {
        list["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| s["id"].as_str().unwrap().to_owned())
            .collect::<Vec<_>>()
    };
    assert_eq!(ids(&sidebar["cron"]), [run.id.clone()], "{sidebar}");
    assert!(!ids(&sidebar["recents"]).contains(&run.id), "{sidebar}");
    server.abort();
}

async fn wait_for_receipt(shared: &Shared, session: &LiveSession, input: &str, status: &str) {
    timeout(Duration::from_secs(5), async {
        while shared
            .submission_receipt(session, input)
            .is_none_or(|receipt| receipt["status"] != status)
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn missing_workdirs_settle_new_and_previously_bound_claims() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = dir.path().join("removed-workspace");
    fs::create_dir(&workspace).unwrap();
    let library = Library::open(dir.path()).unwrap();
    let store = Store::open_gateway(dir.path()).unwrap();
    let mut run_ids = Vec::new();
    let mut unbound_id = None;
    for bound in [false, true] {
        let job = store
            .create(
                cron::Draft {
                    prompt: "must not execute".into(),
                    workdir: Some(workspace.clone()),
                    paused: true,
                    ..Default::default()
                },
                chrono::Utc::now(),
            )
            .unwrap();
        let claim = store
            .claim_gateway_now(&job.id, &format!("missing-{bound}"), chrono::Utc::now())
            .unwrap();
        if bound {
            let summary = library.create_session(None, None).unwrap();
            Settings {
                source: "scheduled".into(),
                cwd: Some(workspace.clone()),
                model: Some("fixture".into()),
                ..Default::default()
            }
            .save(&summary.directory)
            .unwrap();
            store
                .bind_gateway_session(&claim.run.id, &summary.id)
                .unwrap();
            store.begin(&claim, chrono::Utc::now()).unwrap();
        } else {
            unbound_id = Some(claim.run.id.clone());
        }
        run_ids.push((job.id, claim.run.id));
    }
    fs::remove_dir(&workspace).unwrap();
    drop(store);
    let view = Store::open_view(dir.path()).unwrap();
    let config = Config {
        kind: Default::default(),
        commandcode_env_zdr: None,
        cliproxyapi: None,
        base_url: "http://127.0.0.1:1/v1".into(),
        model: "fixture".into(),
        api_key: String::new(),
    };
    let mut gateway = Gateway::start(GatewayConfig::new(dir.path(), config))
        .await
        .unwrap();
    timeout(Duration::from_secs(5), async {
        loop {
            if run_ids.iter().all(|(job, id)| {
                view.runs(job)
                    .unwrap()
                    .iter()
                    .any(|run| run.id == *id && run.status == RunStatus::Failed)
            }) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    let scheduler = gateway.scheduler_task.take().unwrap();
    scheduler.abort();
    let _ = scheduler.await;
    assert!(
        gateway
            .shared
            .scheduler
            .gateway_claims()
            .unwrap()
            .is_empty()
    );
    for (job, _) in &run_ids {
        let run = view.runs(job).unwrap().into_iter().next().unwrap();
        assert!(run.error.unwrap().contains("working directory"));
        if Some(&run.id) == unbound_id.as_ref() {
            assert!(run.gateway_session.is_none());
        }
    }
    let job = view
        .create(
            cron::Draft {
                prompt: "next job".into(),
                schedule: "every 1m".into(),
                ..Default::default()
            },
            chrono::Utc::now(),
        )
        .unwrap();
    let due = cron::instant(job.next_run_at.as_deref().unwrap()).unwrap();
    assert_eq!(
        gateway.shared.scheduler.claim_due(due).unwrap().len(),
        1,
        "failed workspaces must release scheduler capacity"
    );
    gateway.shutdown().await.unwrap();
}

#[tokio::test]
async fn cancelling_active_run_does_not_interrupt_its_followup() {
    let dir = tempfile::tempdir().unwrap();
    let (gateway, server) = isolated_gateway(dir.path()).await;
    let (claim, session) = bound_claim(&gateway).await;
    let submission = format!("cron:{}", claim.run.id);
    gateway
        .shared
        .submit_background(
            session.clone(),
            "slow".into(),
            submission.clone(),
            false,
            None,
            None,
        )
        .await
        .unwrap();
    gateway
        .shared
        .submit_background(
            session.clone(),
            "slow".into(),
            "followup".into(),
            false,
            None,
            None,
        )
        .await
        .unwrap();
    wait_for_receipt(&gateway.shared, &session, &submission, "started").await;
    wait_for_receipt(&gateway.shared, &session, "followup", "queued").await;
    gateway.shared.scheduler.cancel(&claim.run.id).unwrap();
    timeout(
        Duration::from_secs(5),
        run(
            gateway.shared.clone(),
            gateway.shared.scheduler.clone(),
            claim.clone(),
        ),
    )
    .await
    .unwrap()
    .unwrap();
    wait_for_receipt(&gateway.shared, &session, "followup", "started").await;
    {
        let view = lock(&session.view);
        assert!(
            !view.cancel.as_ref().unwrap().is_cancelled(),
            "a later admission owns this cancellation token"
        );
        assert_eq!(
            view.authority
                .receipts
                .iter()
                .find(|receipt| receipt.input_id.as_deref() == Some("followup"))
                .unwrap()
                .status,
            "started"
        );
    }
    assert_eq!(
        gateway.shared.scheduler.runs(&claim.job.id).unwrap()[0].status,
        RunStatus::Cancelled
    );
    drop(session);
    gateway.shutdown().await.unwrap();
    server.abort();
}

#[tokio::test]
async fn cancelling_queued_run_does_not_interrupt_the_active_user_turn() {
    let dir = tempfile::tempdir().unwrap();
    let (gateway, server) = isolated_gateway(dir.path()).await;
    let (claim, session) = bound_claim(&gateway).await;
    let submission = format!("cron:{}", claim.run.id);
    gateway
        .shared
        .submit_background(
            session.clone(),
            "slow".into(),
            "active-user".into(),
            false,
            None,
            None,
        )
        .await
        .unwrap();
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
    gateway.shared.scheduler.cancel(&claim.run.id).unwrap();
    timeout(
        Duration::from_secs(5),
        run(
            gateway.shared.clone(),
            gateway.shared.scheduler.clone(),
            claim.clone(),
        ),
    )
    .await
    .unwrap()
    .unwrap();
    {
        let view = lock(&session.view);
        assert!(!view.cancel.as_ref().unwrap().is_cancelled());
        assert_eq!(
            view.authority
                .receipts
                .iter()
                .find(|receipt| receipt.input_id.as_deref() == Some(&submission))
                .unwrap()
                .outcome
                .as_deref(),
            Some("cancelled")
        );
    }
    assert_eq!(
        gateway.shared.scheduler.runs(&claim.job.id).unwrap()[0].status,
        RunStatus::Cancelled
    );
    drop(session);
    gateway.shutdown().await.unwrap();
    server.abort();
}

#[tokio::test]
async fn missing_workdir_does_not_resubmit_or_settle_an_uncertain_admission() {
    let dir = tempfile::tempdir().unwrap();
    let (gateway, server) = isolated_gateway(dir.path()).await;
    let (claim, session) = bound_claim(&gateway).await;
    let submission = format!("cron:{}", claim.run.id);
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
    wait_for_receipt(&gateway.shared, &session, &submission, "terminal").await;
    let workers = std::mem::take(&mut *lock(&gateway.shared.turns));
    for worker in workers {
        worker.await.unwrap();
    }
    let id = lock(&session.summary).id.clone();
    let workspace = lock(&session.settings).cwd.clone().unwrap();
    let path = session.dir.clone();
    gateway.shared.sessions.lock().await.remove(&id);
    drop(session);
    let mut record = mercury_engine::conversation_json(&path).unwrap().unwrap();
    record["authority"]["receipts"][0]["status"] = json!("started");
    record["authority"]["receipts"][0]["outcome"] = Value::Null;
    record["authority"]["receipts"][0]["result"] = Value::Null;
    record["turns"][0]["status"] = json!({"state":"running"});
    mercury_engine::restore_conversation(&path, record.clone()).unwrap();
    fs::remove_dir(&workspace).unwrap();

    assert!(
        run(
            gateway.shared.clone(),
            gateway.shared.scheduler.clone(),
            claim.clone()
        )
        .await
        .is_err()
    );
    assert_eq!(
        mercury_engine::conversation_json(&path).unwrap().unwrap(),
        record,
        "an uncertain admission must retain its original identity and disposition"
    );
    assert_eq!(
        gateway.shared.scheduler.runs(&claim.job.id).unwrap()[0].status,
        RunStatus::Running
    );
    gateway
        .shared
        .scheduler
        .finish(
            &claim,
            Outcome::Cancelled {
                reason: "test complete".into(),
            },
            chrono::Utc::now(),
        )
        .unwrap();
    gateway.shutdown().await.unwrap();
    server.abort();
}

#[tokio::test]
async fn completed_run_publishes_after_restart_without_its_provider_or_workspace() {
    use mercury_engine::cron::{Draft, RunStatus};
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
    let dir = tempfile::tempdir().unwrap();
    let workspace = dir.path().join("removed-workspace");
    fs::create_dir(&workspace).unwrap();
    let view = Store::open_view(dir.path()).unwrap();
    let job = view
        .create(
            Draft {
                name: "Recovery".into(),
                prompt: "scheduled".into(),
                workdir: Some(workspace.clone()),
                paused: true,
                ..Draft::default()
            },
            chrono::Utc::now(),
        )
        .unwrap();
    let config = Config {
        kind: Default::default(),
        commandcode_env_zdr: None,
        cliproxyapi: None,
        base_url: base,
        model: "fixture".into(),
        api_key: String::new(),
    };
    let gateway = Gateway::start(GatewayConfig::new(dir.path(), config))
        .await
        .unwrap();
    let routine = routine_for(&gateway.shared, &job.id, job.title())
        .await
        .unwrap();
    let routine_id = lock(&routine.summary).id.clone();
    gateway
        .shared
        .submit_background(
            routine.clone(),
            "slow".into(),
            "block-routine".into(),
            false,
            None,
            None,
        )
        .await
        .unwrap();
    let claim = gateway
        .shared
        .scheduler
        .claim_gateway_now(&job.id, "manual-once", chrono::Utc::now())
        .unwrap();
    gateway.shared.scheduler_notify.notify_one();
    timeout(Duration::from_secs(20), async {
        loop {
            let run = view
                .runs(&job.id)
                .unwrap()
                .into_iter()
                .find(|run| run.id == claim.run.id)
                .unwrap();
            if let Some(id) = run.gateway_session {
                let session = gateway.shared.session(&id).await.unwrap();
                if gateway
                    .shared
                    .submission_receipt(&session, &format!("cron:{}", run.id))
                    .is_some_and(|receipt| receipt["status"] == "terminal")
                {
                    break;
                }
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(view.runs(&job.id).unwrap()[0].status, RunStatus::Running);
    drop(routine);
    gateway.shutdown().await.unwrap();
    fs::remove_dir(&workspace).unwrap();
    let invalid = Config {
        kind: Default::default(),
        commandcode_env_zdr: None,
        cliproxyapi: None,
        base_url: String::new(),
        model: "fixture".into(),
        api_key: String::new(),
    };
    let gateway = Gateway::start(GatewayConfig::new(dir.path(), invalid))
        .await
        .unwrap();
    timeout(Duration::from_secs(20), async {
        loop {
            if view
                .runs(&job.id)
                .unwrap()
                .iter()
                .any(|run| run.status == RunStatus::Completed)
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .unwrap();
    let routine = gateway.shared.session(&routine_id).await.unwrap();
    let history = lock(&routine.view).history.clone();
    assert_eq!(
        history
            .turns
            .iter()
            .filter(|turn| turn.prompt == "scheduled")
            .count(),
        1
    );
    assert_eq!(view.runs(&job.id).unwrap().len(), 1);
    drop(routine);
    gateway.shutdown().await.unwrap();
    server.abort();
}

#[tokio::test]
async fn a_script_only_job_finishes_without_the_model() {
    use mercury_engine::cron::{Draft, RunStatus};
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir(dir.path().join("scripts")).unwrap();
    fs::write(dir.path().join("scripts/report.py"), "print('disk ok')").unwrap();
    let view = Store::open_view(dir.path()).unwrap();
    let job = view
        .create(
            Draft {
                script: "report.py".into(),
                no_agent: true,
                paused: true,
                ..Draft::default()
            },
            chrono::Utc::now(),
        )
        .unwrap();
    assert_eq!(job.title(), "report.py");
    let draft = job.draft();
    assert!(draft.no_agent && draft.script == "report.py");
    // Nothing listens here: a model request would fail the run.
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
    gateway
        .shared
        .scheduler
        .claim_gateway_now(&job.id, "manual-script", chrono::Utc::now())
        .unwrap();
    gateway.shared.scheduler_notify.notify_one();
    let run = timeout(Duration::from_secs(30), async {
        loop {
            let run = view.runs(&job.id).unwrap().remove(0);
            if !run.status.live() {
                break run;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(run.status, RunStatus::Completed, "{}", run.output);
    assert_eq!(run.output, "disk ok");
    gateway.shutdown().await.unwrap();
}

#[tokio::test]
async fn an_admitted_script_job_recovers_without_repeating_preflight() {
    let dir = tempfile::tempdir().unwrap();
    let (gateway, server) = isolated_gateway(dir.path()).await;
    let (claim, session) = bound_claim_for(
        &gateway,
        cron::Draft {
            prompt: "scheduled".into(),
            script: "missing-after-restart.py".into(),
            paused: true,
            ..Default::default()
        },
    )
    .await;
    let submission = format!("cron:{}", claim.run.id);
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
    wait_for_receipt(&gateway.shared, &session, &submission, "terminal").await;
    run(
        gateway.shared.clone(),
        gateway.shared.scheduler.clone(),
        claim.clone(),
    )
    .await
    .unwrap();
    assert_eq!(
        gateway.shared.scheduler.runs(&claim.job.id).unwrap()[0].status,
        RunStatus::Completed
    );
    assert_eq!(lock(&session.view).history.turns.len(), 1);
    drop(session);
    gateway.shutdown().await.unwrap();
    server.abort();
}

#[tokio::test]
async fn shutdown_stops_preflight_and_restart_does_not_repeat_its_effects() {
    let dir = tempfile::tempdir().unwrap();
    let scripts = dir.path().join("scripts");
    fs::create_dir(&scripts).unwrap();
    fs::write(scripts.join("slow.py"), "from pathlib import Path\nimport time\np = Path(__file__).with_name('starts')\np.write_text(str(int(p.read_text()) + 1) if p.exists() else '1')\ntime.sleep(30)\n").unwrap();
    let view = Store::open_view(dir.path()).unwrap();
    let job = view
        .create(
            cron::Draft {
                script: "slow.py".into(),
                no_agent: true,
                paused: true,
                ..Default::default()
            },
            chrono::Utc::now(),
        )
        .unwrap();
    let config = Config {
        kind: Default::default(),
        commandcode_env_zdr: None,
        cliproxyapi: None,
        base_url: "http://127.0.0.1:1/v1".into(),
        model: "fixture".into(),
        api_key: String::new(),
    };
    let gateway = Gateway::start(GatewayConfig::new(dir.path(), config.clone()))
        .await
        .unwrap();
    gateway
        .shared
        .scheduler
        .claim_gateway_now(&job.id, "manual-script", chrono::Utc::now())
        .unwrap();
    gateway.shared.scheduler_notify.notify_one();
    timeout(Duration::from_secs(10), async {
        while fs::read_to_string(scripts.join("starts")).ok().as_deref() != Some("1") {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    timeout(Duration::from_secs(5), gateway.shutdown())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(view.runs(&job.id).unwrap()[0].status, RunStatus::Running);
    let gateway = Gateway::start(GatewayConfig::new(dir.path(), config))
        .await
        .unwrap();
    timeout(Duration::from_secs(5), async {
        while view.runs(&job.id).unwrap()[0].status.live() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(view.runs(&job.id).unwrap()[0].status, RunStatus::Failed);
    assert_eq!(fs::read_to_string(scripts.join("starts")).unwrap(), "1");
    gateway.shutdown().await.unwrap();
}
