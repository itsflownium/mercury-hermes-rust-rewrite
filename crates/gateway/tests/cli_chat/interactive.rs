use super::*;

#[tokio::test]
async fn chat_repeated_gaps_require_the_watched_receipt_not_the_newest() -> Result<()> {
    let root = tempdir()?;
    let newer = json!({
        "admission_id":"newer","status":"terminal","outcome":"complete","result":{"text":"newer reply"}
    });
    let replaying = json!({
        "session_id":"watched-session","replay_epoch":"original","last_sequence":14,
        "replay_from_sequence":10,"running":false,"messages_omitted":true,"messages":[],
        "pending":[],"latest_receipt":newer
    });
    let required = json!({
        "session_id":"watched-session","replay_epoch":"replacement","last_sequence":20,
        "running":false,"messages_omitted":true,"messages":[],"snapshot_required":true
    });
    let full = json!({
        "session_id":"watched-session","replay_epoch":"replacement","last_sequence":21,
        "running":false,"messages_omitted":false,"messages":[{"role":"assistant","text":"newer reply"}],
        "native_history":{"turns":[]},"pending":[],"latest_receipt":newer,"prompts":[{"prompt_id":"review"}]
    });
    let watched = json!({
        "admission_id":"watched","ref":{"session_id":"watched-session"},"status":"terminal",
        "outcome":"error","result":{"error":FAILURE_MESSAGE}
    });
    let mut command = scripted_owner(root.path(), vec![
        vec![script_resume(None, script_running(), None), script_gap()],
        vec![
            script_resume(Some(10), replaying, None),
            Exchange::Event(json!({
                "session_id":"watched-session","type":"message.delta","seq":11,"replay_epoch":"original","replayed":true,
                "admission_id":"watched","payload":{"text":"partial"}
            })),
            script_gap(),
        ],
        vec![
            script_resume(Some(11), required, Some(full)),
            Exchange::Request("prompt.receipt", json!({
                "session_id":"watched-session","admission_id":"watched","include_result":true
            }), Ok(watched.clone())),
        ],
    ]).await?;
    let output = Process::start(&mut command)?.finish().await?;
    assert!(!output.status.success());
    let error: Value = serde_json::from_str(&output.stderr)?;
    assert_eq!(error["error"]["message"], FAILURE_MESSAGE);
    let records = output.stdout_records();
    let snapshots: Vec<_> = records
        .iter()
        .filter(|event| event["type"] == "session.resume")
        .collect();
    assert_eq!(snapshots.len(), 3);
    assert_eq!(
        snapshots[1]["seq"], 10,
        "intact recovery must not acknowledge its undelivered tail"
    );
    assert_compact(snapshots[1]);
    assert_eq!(snapshots[2]["seq"], 21);
    assert_eq!(snapshots[2]["replay_epoch"], "replacement");
    assert_eq!(snapshots[2]["payload"]["snapshot_required"], true);
    assert_eq!(
        snapshots[2]["payload"]["messages"][0]["text"],
        "newer reply"
    );
    assert_eq!(
        snapshots[2]["payload"]["prompts"],
        json!([{"prompt_id":"review"}])
    );
    assert_eq!(only_record(&records, "message.delta")["seq"], 11);
    assert_eq!(only_record(&records, "prompt.receipt")["payload"], watched);
    Ok(())
}

#[tokio::test]
async fn chat_reauthorizes_scoped_policy_change_but_not_membership_withdrawal() -> Result<()> {
    for withdrawn in [false, true] {
        let root = tempdir()?;
        let mut script = vec![script_resume(None, script_running(), None)];
        if withdrawn {
            script.push(Exchange::MembershipWithdrawn);
        } else {
            script.extend([
                Exchange::Event(json!({"type":"teams.policy.changed","payload":{"revision":2}})),
                Exchange::Request("session.status", json!({"session_id":"watched-session"}), Err(json!({
                    "code":4403,"message":"Permission denied","data":{"reason":"permission_denied"}
                }))),
            ]);
        }
        let mut command = scripted_owner(root.path(), vec![script]).await?;
        let output = Process::start(&mut command)?.finish().await?;
        assert!(!output.status.success());
        let error: Value = serde_json::from_str(&output.stderr)?;
        if withdrawn {
            assert_eq!(
                error["error"]["message"],
                "Gateway disconnected: Teams membership was withdrawn"
            );
            assert!(error["error"]["code"].is_null());
        } else {
            assert_eq!(error["error"]["stage"], "rpc");
            assert_eq!(error["error"]["code"], 4403);
            assert_eq!(error["error"]["reason"], "permission_denied");
        }
        let records = output.stdout_records();
        assert_eq!(
            records.len(),
            1,
            "policy notice must not advance the delivery cursor"
        );
        assert_eq!(records[0]["seq"], 10);
    }
    Ok(())
}

const CLAIM_FAILURE: &str = "Could not claim queued turn: fixture rejected the claim write";

fn script_claim_failure(seq: u64, admission: &str, replayed: bool) -> Exchange {
    Exchange::Event(json!({
        "session_id":"watched-session","type":"error","seq":seq,"replay_epoch":"original","replayed":replayed,
        "payload":{"reason":"queued_claim_failed","message":CLAIM_FAILURE,"group_round_id":"root","admission_id":admission}
    }))
}

fn reactivated_child_snapshot() -> Value {
    json!({
        "session_id":"watched-session","replay_epoch":"original","last_sequence":10,"running":false,
        "pending":[{"admission_id":"child","group_round_id":"root","status":"queued"}],
        "group_round":{"group_round_id":"root","status":"interrupted"}
    })
}

#[tokio::test]
async fn chat_plain_resume_follows_reactivated_queued_child_before_it_is_claimed() -> Result<()> {
    let root = tempdir()?;
    let mut snapshot = reactivated_child_snapshot();
    snapshot["replay_from_sequence"] = json!(9);
    let claimed = json!({
        "session_id":"watched-session","type":"session.info","seq":12,"replay_epoch":"original",
        "payload":{"running":true,"execution_generation":2,"pending":[
            {"admission_id":"child","status":"started","execution_generation":2}
        ]}
    });
    let complete = json!({
        "session_id":"watched-session","type":"message.complete","seq":13,"replay_epoch":"original",
        "admission_id":"child","payload":{"status":"complete","text":REACTIVATED_GRACE_ANSWER}
    });
    let mut command = scripted_owner(
        root.path(),
        vec![vec![
            script_resume(Some(9), snapshot, None),
            script_claim_failure(10, "child", true),
            script_claim_failure(11, "different-child", false),
            Exchange::Event(claimed),
            Exchange::Event(complete),
        ]],
    )
    .await?;
    let records = Process::start(command.args(["--after", "9", "--epoch", "original"]))?
        .finish()
        .await?
        .records();
    let claim_diagnostics: Vec<_> = records
        .iter()
        .filter(|event| event["type"] == "error")
        .map(|event| event["seq"].as_u64().unwrap())
        .collect();
    assert_eq!(claim_diagnostics, [10, 11]);
    let completed = only_record(&records, "message.complete");
    assert_eq!(completed["admission_id"], "child");
    assert_eq!(completed["payload"]["text"], REACTIVATED_GRACE_ANSWER);
    assert_eq!(completed["seq"], 13);
    Ok(())
}

#[tokio::test]
async fn chat_reports_live_claim_failure_of_the_watched_queued_child() -> Result<()> {
    let root = tempdir()?;
    let mut command = scripted_owner(
        root.path(),
        vec![vec![
            script_resume(None, reactivated_child_snapshot(), None),
            script_claim_failure(11, "child", false),
        ]],
    )
    .await?;
    let output = Process::start(&mut command)?.finish().await?;
    assert!(!output.status.success());
    let error: Value = serde_json::from_str(&output.stderr)?;
    let message = error["error"]["message"]
        .as_str()
        .context("queued claim failure")?;
    assert!(message.contains(CLAIM_FAILURE));
    assert!(message.contains("still queued"));
    let records = output.stdout_records();
    assert_eq!(
        only_record(&records, "session.resume")["payload"]["pending"][0]["status"],
        "queued"
    );
    let failure = only_record(&records, "error");
    assert_eq!(failure["payload"]["admission_id"], "child");
    assert_eq!(failure["seq"], 11);
    assert_eq!(records.last(), Some(failure));
    Ok(())
}

#[tokio::test]
async fn chat_watches_current_group_parking_without_stopping_at_replayed_pause() -> Result<()> {
    let root = tempdir()?;
    let snapshot = json!({
        "session_id":"watched-session","replay_epoch":"original","last_sequence":10,"replay_from_sequence":9,
        "messages_omitted":true,"messages":[],"running":true,"execution_generation":1,
        "pending":[{"admission_id":"root","group_round_id":"root","status":"started","execution_generation":1}],
        "group_round":{"group_round_id":"root","status":"pending"}
    });
    let parked = json!({
        "running":false,"pending":[{"admission_id":"root","group_round_id":"root","status":"parked"}]
    });
    let notice = |seq, replayed| {
        Exchange::Event(json!({
            "session_id":"watched-session","replay_epoch":"original","type":"session.info",
            "seq":seq,"replayed":replayed,"payload":parked
        }))
    };
    let mut command = scripted_owner(root.path(), vec![
        vec![script_resume(Some(9), snapshot, None), notice(10, true), notice(11, false)],
        vec![Exchange::Resume {
            params: json!({
                "session_id":"watched-session","last_sequence":11,"replay_epoch":"original","group_round_id":"root"
            }),
            snapshot: json!({
                "session_id":"watched-session","replay_epoch":"original","last_sequence":11,
                "running":false,"messages_omitted":true,"messages":[],"pending":parked["pending"],
                "group_round":{"group_round_id":"root","status":"parked"}
            }),
            reset: None,
        }],
    ]).await?;
    let output = Process::start(command.args(["--after", "9", "--epoch", "original"]))?
        .finish()
        .await?;
    assert!(!output.status.success());
    let error: Value = serde_json::from_str(&output.stderr)?;
    assert_eq!(
        error["error"]["message"],
        "The owner parked this group round; inspect the session snapshot"
    );
    let records = output.stdout_records();
    let delivered: Vec<_> = records
        .iter()
        .filter(|event| event["type"] == "session.info")
        .map(|event| event["seq"].as_u64().unwrap())
        .collect();
    assert_eq!(delivered, [10, 11]);
    assert_eq!(
        records.last().context("parked group snapshot")?["payload"]["group_round"]["status"],
        "parked"
    );
    Ok(())
}

async fn piped(command: &mut Command, input: &str) -> Result<Output> {
    let mut process = Process::with_input(command, Stdio::piped())?;
    process.send(input).await?;
    drop(process.child.stdin.take());
    process.finish().await
}

#[tokio::test]
async fn piped_chat_separates_json_lines_from_errors_and_rejects_ambiguous_input() -> Result<()> {
    let root = tempdir()?;
    let home = Library::open(root.path())?.create_profile(PROFILE)?.path;
    let detached = piped(discovered_chat(root.path()).arg("--stdin"), HANDBACK_PROMPT).await?;
    assert!(!detached.status.success());
    assert!(detached.stdout.is_empty());
    assert_eq!(
        serde_json::from_str::<Value>(&detached.stderr)?["error"]["stage"],
        "discovery"
    );
    let (url, requests) = start_model().await?;
    let (gateway, _) = start_owner(&home, &url, &home.join("gateway.token")).await?;
    for (args, input) in [
        (vec!["--stdin", "message"], "conflict"),
        (vec!["--stdin"], " \r\n"),
        (vec!["--stdin", "--resume", "--session", "x"], "conflict"),
    ] {
        let failed = piped(discovered_chat(root.path()).args(args), input).await?;
        assert!(!failed.status.success());
        assert!(failed.stdout.is_empty());
        assert_eq!(
            serde_json::from_str::<Value>(&failed.stderr)?["error"]["stage"],
            "command"
        );
    }
    assert_eq!(requests.submissions.load(Ordering::Relaxed), 0);
    let output = piped(
        discovered_chat(root.path()).args(["--stdin", "--title", "Piped"]),
        HANDBACK_PROMPT,
    )
    .await?;
    assert!(output.stderr.is_empty(), "{}", output.stderr);
    let lines = output.records();
    let accepted = only_record(&lines, "prompt.accepted");
    let complete = only_record(&lines, "message.complete");
    assert_eq!(complete["admission_id"], accepted["admission_id"]);
    assert_eq!(complete["payload"]["status"], "complete");
    let sid = accepted["session_id"].as_str().unwrap();
    let failed = piped(
        discovered_chat(root.path()).args(["--stdin", "--session", sid]),
        FAILURE_PROMPT,
    )
    .await?;
    assert!(!failed.status.success());
    assert!(
        serde_json::from_str::<Value>(&failed.stderr)?["error"]["message"]
            .as_str()
            .unwrap()
            .contains(FAILURE_MESSAGE)
    );
    assert_eq!(
        only_record(&failed.stdout_records(), "message.complete")["payload"]["status"],
        "error"
    );
    assert_eq!(requests.submissions.load(Ordering::Relaxed), 2);
    stop_owner(&home, gateway).await
}

#[tokio::test]
async fn interactive_chat_uses_live_completions_recovers_one_pending_approval_and_branches()
-> Result<()> {
    let root = tempdir()?;
    let home = Library::open(root.path())?.create_profile(PROFILE)?.path;
    ProfileSettings::update(
        &Library::open(&home)?,
        json!({"approval_mode":"manual","clock_tools":true,"memory_provider":"off"})
            .as_object()
            .unwrap(),
    )?;
    let (url, requests) = start_model().await?;
    let token_file = home.join("gateway.token");
    let (gateway, _) = start_owner(&home, &url, &token_file).await?;
    let mut chat = Process::with_input(
        discovered_chat(root.path()).arg("--interactive"),
        Stdio::piped(),
    )?;
    let first = chat.record("type", "session.resume").await?;
    let sid = first["session_id"].as_str().context("missing session")?;
    chat.send(":help\n:complete /he\n").await?;
    let help = chat.record("type", "chat.help").await?;
    assert!(
        help["payload"]["controls"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item == ":once ID")
    );
    let suggestions = chat.record("type", "command.complete").await?;
    assert!(
        suggestions["payload"]["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["text"] == "/help")
    );
    chat.send(&format!("{PROMPT}\n")).await?;
    let accepted = chat.record("type", "prompt.accepted").await?;
    let approval = chat.record("type", "approval.request").await?;
    let id = approval["payload"]["prompt_id"].as_str().unwrap();
    let viewer = GatewayClient::new(ClientOptions::default());
    owner::discover(&home)
        .await?
        .unwrap()
        .connect(&viewer)
        .await?;
    let mut events = viewer.subscribe();
    let snapshot = viewer
        .request("session.resume", json!({"session_id":sid}))
        .await?;
    assert_eq!(snapshot["prompts"][0], approval["payload"]);
    chat.send(":reconnect\n").await?;
    let resumed = chat.record("type", "session.resume").await?;
    assert_eq!(resumed["session_id"], sid);
    assert_eq!(resumed["payload"]["info"]["profile_name"], PROFILE);
    assert_eq!(resumed["payload"]["prompts"][0], approval["payload"]);
    chat.send(":once unknown\n").await?;
    chat.record("type", "chat.error").await?;
    assert_eq!(requests.continuations.load(Ordering::Relaxed), 0);
    chat.send(&format!(":once {id}\n")).await?;
    assert_eq!(
        chat.record("type", "approval.respond").await?["payload"]["choice"],
        "once"
    );
    let complete = chat.record("type", "message.complete").await?;
    assert_eq!(complete["admission_id"], accepted["admission_id"]);
    assert_eq!(complete["payload"]["status"], "complete");
    let desktop = session_event(&mut events, sid, "message.complete").await?;
    assert_eq!(desktop["payload"], complete["payload"]);
    viewer.close();
    chat.send(&format!(":once {id}\n:branch Copy\n")).await?;
    chat.record("type", "chat.error").await?;
    let branch = chat.record("type", "session.branch").await?;
    let child = chat.record("type", "session.resume").await?;
    assert_ne!(child["session_id"], sid);
    assert_eq!(child["session_id"], branch["payload"]["session_id"]);
    assert_eq!(
        child["payload"]["native_history"]["turns"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    chat.send(&format!("{HANDBACK_PROMPT}\n")).await?;
    chat.record("type", "prompt.accepted").await?;
    assert_eq!(
        chat.record("type", "message.complete").await?["payload"]["status"],
        "complete"
    );
    let turn_id = child["payload"]["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["text"] == PROMPT)
        .and_then(|row| row["turn_id"].as_str())
        .context("missing display turn id")?;
    chat.send(&format!(":sessions\n:rewind {turn_id}\n"))
        .await?;
    let sessions = chat.record("type", "session.list").await?;
    assert!(
        sessions["payload"]["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["id"] == sid)
    );
    assert_eq!(
        chat.record("type", "session.rewind.preview").await?["payload"]["kept_turns"],
        1
    );
    chat.send(":confirm\n").await?;
    assert_eq!(
        chat.record("type", "session.mutate").await?["payload"]["kept_turns"],
        1
    );
    let retained = chat.record("type", "session.resume").await?;
    assert_eq!(
        retained["payload"]["native_history"]["turns"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    chat.send(":rewind 0\n").await?;
    let proof = chat.record("type", "session.rewind.preview").await?;
    assert_eq!(proof["payload"]["removed_turns"], 1);
    chat.send(":confirm\n").await?;
    assert_eq!(
        chat.record("type", "session.mutate").await?["payload"]["kept_turns"],
        0
    );
    let trimmed = chat.record("type", "session.resume").await?;
    assert_eq!(trimmed["payload"]["native_history"]["turns"], json!([]));
    chat.send(&format!(":attach {sid}\n")).await?;
    assert_eq!(
        chat.record("type", "session.resume").await?["session_id"],
        sid
    );
    chat.send(":quit\n").await?;
    assert!(chat.finish().await?.status.success());
    stop_owner(&home, gateway).await?;
    let (gateway, _) = start_owner(&home, &url, &token_file).await?;
    let restored = piped(
        discovered_chat(root.path()).args(["--interactive", "--session", sid]),
        ":quit\n",
    )
    .await?
    .records();
    let reopened = only_record(&restored, "session.resume");
    assert_eq!(
        reopened["payload"]["latest_receipt"]["admission_id"],
        accepted["admission_id"]
    );
    assert_eq!(
        reopened["payload"]["native_history"]["turns"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(requests.submissions.load(Ordering::Relaxed), 2);
    assert_eq!(requests.continuations.load(Ordering::Relaxed), 1);
    stop_owner(&home, gateway).await
}

#[tokio::test]
async fn piped_chat_reports_permission_denial_and_cancellation_without_attempting_another_submission()
-> Result<()> {
    let dir = tempdir()?;
    let args = ["--stdin", "--session", "watched-session"];
    let prompt = "first line\n第二行\n";
    let snapshot = json!({"session_id":"watched-session","replay_epoch":"original","last_sequence":10,"pending":[]});
    let rejected =
        json!({"code":4403,"message":"Permission denied","data":{"reason":"permission_denied"}});
    let mut denied = scripted_chat(
        dir.path(),
        vec![vec![
            script_resume(None, snapshot.clone(), None),
            Exchange::Submit(Err(rejected)),
        ]],
        &args,
    )
    .await?;
    let output = piped(&mut denied, prompt).await?;
    assert!(!output.status.success());
    let error: Value = serde_json::from_str(&output.stderr)?;
    assert_eq!(error["error"]["stage"], "rpc");
    assert_eq!(error["error"]["code"], 4403);
    assert_eq!(error["error"]["reason"], "permission_denied");
    let rows = output.stdout_records();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["type"], "session.resume");
    let receipt = json!({"admission_id":"mine","status":"started"});
    let event = json!({"type":"message.complete","session_id":"watched-session","admission_id":"mine","seq":11,
        "replay_epoch":"original","payload":{"status":"cancelled"}});
    let mut cancelled = scripted_chat(
        dir.path(),
        vec![vec![
            script_resume(None, snapshot, None),
            Exchange::Submit(Ok(receipt)),
            Exchange::Event(event),
        ]],
        &args,
    )
    .await?;
    let output = piped(&mut cancelled, prompt).await?;
    assert!(!output.status.success());
    let error: Value = serde_json::from_str(&output.stderr)?;
    assert_eq!(error["error"]["stage"], "command");
    assert!(
        error["error"]["message"]
            .as_str()
            .unwrap()
            .contains("cancelled")
    );
    let rows = output.stdout_records();
    assert_eq!(
        only_record(&rows, "prompt.accepted")["admission_id"],
        "mine"
    );
    assert_eq!(
        only_record(&rows, "message.complete")["payload"]["status"],
        "cancelled"
    );
    Ok(())
}

#[tokio::test]
async fn interactive_chat_refreshes_on_gaps_and_keeps_only_current_approvals_and_commands()
-> Result<()> {
    let dir = tempdir()?;
    let sid = "watched-session";
    let args = ["--interactive", "--session", sid];
    let inventory =
        json!({"methods":["rpc.discover","session.resume","approval.respond","prompt.cancel"]});
    let initial = script_running();
    let mut refreshed = script_running();
    refreshed["last_sequence"] = json!(12);
    refreshed["prompts"] = json!([{"prompt_id":"current","execution_generation":3},
        {"prompt_id":"settled","execution_generation":3},{"prompt_id":"cancelled","execution_generation":3}]);
    let deny =
        json!({"session_id":sid,"prompt_id":"current","execution_generation":3,"choice":"deny"});
    let script = vec![
        Exchange::Request("rpc.discover", json!({}), Ok(inventory)),
        script_resume(None, initial, None),
        Exchange::Event(
            json!({"session_id":"other","type":"approval.request","seq":11,"replay_epoch":"original","payload":{"prompt_id":"foreign","execution_generation":1}}),
        ),
        Exchange::Event(
            json!({"session_id":sid,"type":"approval.request","seq":10,"replay_epoch":"original","payload":{"prompt_id":"stale","execution_generation":2}}),
        ),
        script_gap(),
        script_resume(None, refreshed, None),
        Exchange::Event(
            json!({"session_id":sid,"type":"approval.settled","seq":13,"replay_epoch":"original","payload":{"prompt_id":"settled"}}),
        ),
        Exchange::Event(
            json!({"session_id":sid,"type":"approval.cancelled","seq":14,"replay_epoch":"original","payload":{"request_ids":["cancelled"]}}),
        ),
        Exchange::Request("approval.respond", deny, Ok(json!({"ok":true}))),
        Exchange::Request(
            "prompt.cancel",
            json!({"session_id":sid,"admission_id":"watched"}),
            Ok(json!({"status":"cancelled"})),
        ),
    ];
    let mut command = scripted_chat(dir.path(), vec![script], &args).await?;
    let mut chat = Process::with_input(&mut command, Stdio::piped())?;
    assert_eq!(chat.record("type", "session.resume").await?["seq"], 10);
    assert_eq!(chat.record("type", "session.resume").await?["seq"], 12);
    chat.record("type", "approval.cancelled").await?;
    chat.send(":help\n:once foreign\n:once stale\n:once cancelled\n:once settled\n:branch denied\n:confirm\n:deny current\n:cancel watched\n").await?;
    let help = chat.record("type", "chat.help").await?;
    let controls = &help["payload"]["controls"];
    assert!(
        !controls
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c == ":branch [title]" || c == ":complete [prefix]")
    );
    assert_eq!(help["payload"]["items"], json!([]));
    for _ in 0..6 {
        chat.record("type", "chat.error").await?;
    }
    assert_eq!(
        chat.record("type", "approval.respond").await?["payload"]["choice"],
        "deny"
    );
    assert_eq!(
        chat.record("type", "prompt.cancel").await?["payload"]["status"],
        "cancelled"
    );
    chat.send(":quit\n").await?;
    assert!(chat.finish().await?.status.success());
    Ok(())
}
