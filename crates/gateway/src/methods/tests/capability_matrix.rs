use super::*;

#[tokio::test]
async fn every_advertised_method_answers_in_its_published_shape() {
    // Free-tier RPCs use the installation directory even with a temporary gateway.
    // Keep them off the user's profile and any pending native upgrade.
    const CHILD: &str = "MERCURY_TEST_RPC_HOME";
    if std::env::var_os(CHILD).is_none() {
        let home = tempfile::tempdir().unwrap();
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "methods::tests::every_advertised_method_answers_in_its_published_shape",
            ])
            .env(CHILD, "1")
            .env("MERCURY_DATA_DIR", home.path())
            .status()
            .unwrap();
        assert!(status.success());
        return;
    }
    use mercury_engine::managed_skills::{FileEdit, Operation, SkillAction, Store};

    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().join("Design");
    fs::create_dir(&folder).unwrap();
    fs::write(folder.join("notes.md"), "x").unwrap();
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
    let call = async |method: &str, params: Value| {
        Box::pin(shared.dispatch(method, &params, &local)).await
    };

    let made = call(
        "projects.create",
        json!({"name":"Design work","folders":[folder],"use":true}),
    )
    .await
    .unwrap();
    let id = made["project"]["id"].as_str().unwrap().to_owned();
    assert_eq!(
        call("projects.list", json!({})).await.unwrap()["active_id"],
        id
    );
    assert_eq!(
        call("projects.update", json!({"id":id,"name":"Renamed"}))
            .await
            .unwrap()["project"]["name"],
        "Renamed"
    );
    assert_eq!(
        call("projects.get", json!({"id":id})).await.unwrap()["project"]["name"],
        "Renamed"
    );
    assert_eq!(
        call("projects.for_cwd", json!({"cwd":folder}))
            .await
            .unwrap()["project"]["id"],
        id
    );
    assert_eq!(
        call("complete.path", json!({"cwd":folder,"word":"@no"}))
            .await
            .unwrap()["items"][0]["text"],
        "notes.md"
    );
    call("projects.set_active", json!({"id":null}))
        .await
        .unwrap();
    let node = call("projects.project_sessions", json!({"project_id":id}))
        .await
        .unwrap()["project"]
        .clone();
    assert_eq!(node["id"], id);
    assert_eq!(node["sessionCount"].as_u64(), Some(0));
    let deleted = call("projects.delete", json!({"id":id})).await.unwrap();
    assert_eq!(deleted["projects"], json!([]));
    assert_eq!(deleted["active_id"], json!(null));

    assert!(
        call("profiles.create", json!({"name":"work","soul":"Be brief."}))
            .await
            .unwrap()["soul_written"]
            == true
    );
    assert_eq!(
        call("profiles.describe", json!({"name":"work"}))
            .await
            .unwrap()["soul"],
        "Be brief."
    );
    assert!(
        call("profiles.list", json!({})).await.unwrap()["profiles"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["name"] == "work")
    );
    assert_eq!(
        call("config.get", json!({"key":"approval_mode"}))
            .await
            .unwrap()["value"],
        "smart"
    );
    assert_eq!(
        call("config.set", json!({"key":"approval_mode","value":"smart"}))
            .await
            .unwrap()["value"],
        "smart"
    );

    // Spawn-tree snapshots: list answers {} in the loop below, but save and
    // load need their arguments exercised here.
    let tree = call("spawn_tree.save", json!({"session_id":"shape","finished_at":1700000100.0,"label":"shape run","subagents":[{"id":"a"}]})).await.unwrap();
    assert_eq!(
        call("spawn_tree.load", json!({"path":tree["path"].clone()}))
            .await
            .unwrap()["label"],
        "shape run"
    );
    let trees = call("spawn_tree.list", json!({"session_id":"shape"}))
        .await
        .unwrap();
    assert_eq!(trees["entries"].as_array().unwrap().len(), 1);
    assert_eq!(trees["entries"][0]["path"], tree["path"]);

    let job = call(
        "cron.manage",
        json!({"action":"create","name":"daily","prompt":"report","schedule":"0 9 * * *"}),
    )
    .await
    .unwrap();
    assert_eq!(job["jobs"][0]["name"], "daily");
    assert_eq!(
        call("cron.manage", json!({"action":"pause","name":"daily"}))
            .await
            .unwrap()["jobs"][0]["enabled"],
        false
    );
    assert_eq!(
        call("cron.manage", json!({"action":"remove","name":"daily"}))
            .await
            .unwrap()["count"],
        0
    );

    let session = call("session.create", json!({"title":"Chat"}))
        .await
        .unwrap()["session_id"]
        .as_str()
        .unwrap()
        .to_owned();
    call("session.resume", json!({"session_id":session}))
        .await
        .unwrap();
    let of = || json!({"session_id":session});
    assert_eq!(
        call("session.most_recent", json!({})).await.unwrap()["session_id"],
        session
    );
    assert_eq!(
        call("session.usage", of()).await.unwrap()["context_estimated"],
        true
    );
    assert_eq!(
        call("session.context_breakdown", of()).await.unwrap()["categories"]
            .as_array()
            .unwrap()
            .len(),
        4
    );
    assert_eq!(
        call("i18n.catalog", json!({"lang":"en"})).await.unwrap(),
        json!({"lang":"en","surface":"core","messages":{}})
    );
    assert_eq!(
        call("session.compress", of()).await.unwrap()["status"],
        "noop"
    );
    assert_eq!(call("rollback.list", of()).await.unwrap()["enabled"], false);
    call("session.close", of()).await.unwrap();
    assert_eq!(
        call("session.archive", of()).await.unwrap()["archived"],
        true
    );
    assert_eq!(
        call("session.delete", of()).await.unwrap()["deleted"],
        session
    );

    // workspace.move answers the upstream shape for a stored chat.
    let shape_session = call("session.create", json!({"title":"Shape"}))
        .await
        .unwrap()["session_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let moved_shape = call(
        "session.workspace.move",
        json!({"session_key":shape_session,"cwd":folder}),
    )
    .await
    .unwrap();
    assert_eq!(
        moved_shape["cwd"],
        json!(fs::canonicalize(&folder).unwrap())
    );
    assert!(
        moved_shape["branch"].is_null() || moved_shape["branch"].is_string(),
        "{moved_shape}"
    );
    assert!(
        moved_shape["git_repo_root"].is_null() || moved_shape["git_repo_root"].is_string(),
        "{moved_shape}"
    );
    call("session.close", json!({"session_id":shape_session}))
        .await
        .unwrap();

    // Its url and outcome are required, as upstream's FreeTierChallengeResultParams.
    assert!(
        call(
            "free_tier.challenge_result",
            json!({"url":"https://challenge.example/a","outcome":"closed"})
        )
        .await
        .unwrap()["accepted"]
            .is_boolean()
    );
    // The screen's lease: one viewer takes over, and the public view never carries its id.
    let taken = call("display.lease.acquire", json!({"viewer_id":"viewer-a"}))
        .await
        .unwrap();
    assert_eq!(taken["lease"]["holder"], "human");
    assert!(taken["lease"]["viewer_id"].is_null());
    assert_eq!(
        call("display.status", json!({})).await.unwrap()["lease"]["holder"],
        "human"
    );
    assert_eq!(
        call("display.thumbnail", json!({})).await.unwrap()["available"],
        false
    );
    assert_eq!(
        call("display.lease.release", json!({"viewer_id":"viewer-a"}))
            .await
            .unwrap()["lease"]["holder"],
        "agent"
    );
    // Starting needs a Linux host with Xvnc and Xfce, which this test does not assume.
    let store = Store::new(shared.library.root());
    let propose = |name: &str| {
        store
            .propose(vec![Operation {
                name: name.into(),
                action: SkillAction::Create,
                expected_revision: None,
                files: vec![FileEdit::Put {
                    path: "SKILL.md".into(),
                    content: format!(
                        "---\nname: {name}\ndescription: Method fixture\n---\nReview this procedure.\n"
                    ),
                }],
            }])
            .unwrap()
    };
    let review = propose("method-fixture");
    assert_eq!(
        call("skill.review.list", json!({})).await.unwrap()["reviews"][0]["id"],
        review.id
    );
    assert_eq!(
        call("skill.review.get", json!({"proposal_id":review.id}))
            .await
            .unwrap()["revision"],
        review.revision
    );
    let decision = json!({"proposal_id":review.id,"expected_revision":review.revision});
    assert_eq!(
        call("skill.review.approve", decision).await.unwrap()["status"],
        "approved"
    );
    let protection = json!({"name":"method-fixture","expected_revision":1,"protected":true});
    assert_eq!(
        call("skill.protect", protection).await.unwrap()["protected"],
        true
    );
    let pinned = json!({"name":"method-fixture","expected_revision":2,"pinned":true});
    assert_eq!(
        call("skill.curator.pin", pinned).await.unwrap()["pinned"],
        true
    );
    let policy = json!({"idle_seconds":30,"interval_seconds":60,"stale_days":14,"archive_days":30});
    assert_eq!(
        call("skill.curator.configure", json!({"policy":policy}))
            .await
            .unwrap()["policy"],
        policy
    );
    let graph = call("skill.learning.graph", json!({"name":"method-fixture"}))
        .await
        .unwrap();
    assert_eq!(graph["skills"][0]["id"], "method-fixture");
    assert_eq!(graph["skills"][0]["pinned"], true);
    let restorable = propose("restore-fixture");
    store
        .resolve(&restorable.id, &restorable.revision, true)
        .unwrap();
    let archive = store
        .propose(vec![Operation {
            name: "restore-fixture".into(),
            action: SkillAction::Archive,
            expected_revision: Some(1),
            files: vec![],
        }])
        .unwrap();
    store.resolve(&archive.id, &archive.revision, true).unwrap();
    assert_eq!(
        call(
            "skill.curator.restore",
            json!({"name":"restore-fixture","expected_revision":2})
        )
        .await
        .unwrap()["archived"],
        false
    );
    let edit = store.propose(vec![Operation {
        name: "restore-fixture".into(),
        action: SkillAction::Edit,
        expected_revision: Some(3),
        files: vec![FileEdit::Put {
            path: "SKILL.md".into(),
            content: "---\nname: restore-fixture\ndescription: Method fixture\n---\nA changed procedure.\n".into(),
        }],
    }]).unwrap();
    store.resolve(&edit.id, &edit.revision, true).unwrap();
    let rollback = call(
        "skill.rollback",
        json!({"name":"restore-fixture","revision":1}),
    )
    .await
    .unwrap();
    assert_eq!(
        (rollback["status"].as_str(), rollback["skills"][0].as_str()),
        (Some("pending"), Some("restore-fixture"))
    );
    let review = propose("rejection-fixture");
    let decision = json!({"proposal_id":review.id,"expected_revision":review.revision});
    assert_eq!(
        call("skill.review.reject", decision).await.unwrap()["status"],
        "rejected"
    );

    // Bot-relay deliver/reply need their envelope arguments exercised here;
    // roster.sync, outbox.drain, and bot_delivery.list answer {} in the loop.
    let relay_id = "0123456789abcdef0123456789abcdef";
    let delivered = call(
        "bot_relay.deliver",
        json!({"id":relay_id,"profile":"work","message":"shape check"}),
    )
    .await
    .unwrap();
    assert_eq!(delivered["status"], "queued");
    assert_eq!(delivered["delivery_id"], relay_id);
    assert_eq!(
        call(
            "bot_relay.reply",
            json!({"id":relay_id,"reply":"shape reply"})
        )
        .await
        .unwrap(),
        json!({"ok":true})
    );
    let cancel_id = "c".repeat(32);
    call(
        "bot_relay.deliver",
        json!({"id":cancel_id,"profile":"work","message":"shape cancel","from_profile":"work"}),
    )
    .await
    .unwrap();
    assert_eq!(
        call(
            "bot_relay.cancel",
            json!({"id":cancel_id,"author_id":"bot:work"})
        )
        .await
        .unwrap()["status"],
        "cancelled"
    );
    let settle_id = "d".repeat(32);
    call(
        "bot_relay.deliver",
        json!({"id":settle_id,"profile":"work","message":"shape settle","from_profile":"work"}),
    )
    .await
    .unwrap();
    assert_eq!(
        call("bot_relay.settle", json!({"id":settle_id}))
            .await
            .unwrap()["reason"],
        "runtime_coordination_required"
    );

    // connectors.tools needs its slug; with the endpoint configured but
    // MCP tools disabled it answers the empty stale list without probing.
    mercury_engine::connector::save(
        shared.library.root(),
        "http://127.0.0.1:1234/mcp",
        "",
        false,
    )
    .unwrap();
    mercury_engine::settings::ProfileSettings::update(
        shared.library.root(),
        json!({"mcp_tools":false}).as_object().unwrap(),
    )
    .unwrap();
    let mcp_tools_reply = call("connectors.tools", json!({"slug":"mcp"}))
        .await
        .unwrap();
    assert_eq!(mcp_tools_reply["tools"], json!([]));
    assert_eq!(mcp_tools_reply["stale"], true);

    {
        use mercury_engine::subagents::Progress;
        use std::collections::BTreeMap;
        let owner = call("session.create", json!({"title":"Delegation shape"}))
            .await
            .unwrap()["session_id"]
            .as_str()
            .unwrap()
            .to_owned();
        call("session.close", json!({"session_id":owner}))
            .await
            .unwrap();
        let ledger: BTreeMap<String, Progress> = BTreeMap::from([
            (
                "child-held".into(),
                Progress {
                    id: "child-held".into(),
                    delegation_id: "batch".into(),
                    goal: "Hold".into(),
                    status: "running".into(),
                    started_at: 1700000000,
                    updated_at: 1700000000,
                    ..Default::default()
                },
            ),
            (
                "child-done".into(),
                Progress {
                    id: "child-done".into(),
                    delegation_id: "batch".into(),
                    goal: "Finish".into(),
                    status: "completed".into(),
                    summary: Some("Done".into()),
                    task_index: 1,
                    started_at: 1700000000,
                    updated_at: 1700000060,
                    ..Default::default()
                },
            ),
        ]);
        let dir = shared.library.session_dir(&owner).unwrap();
        fs::write(
            dir.join("delegations.json"),
            serde_json::to_vec(&ledger).unwrap(),
        )
        .unwrap();
        call("session.resume", json!({"session_id":owner}))
            .await
            .unwrap();
        let listed = call("subagent.list", json!({"session_id":owner}))
            .await
            .unwrap();
        assert_eq!(listed["subagents"], json!([]));
        assert_eq!(listed["delegations"].as_array().unwrap().len(), 1);
        assert_eq!(listed["delegations"][0]["delegation_id"], "batch");
        assert_eq!(listed["delegations"][0]["status"], "interrupted");
        let missed = call(
            "subagent.interrupt",
            json!({"session_id":owner,"subagent_id":"child-held"}),
        )
        .await
        .unwrap();
        assert_eq!(missed, json!({"found":false,"subagent_id":"child-held"}));
        assert_eq!(
            call("subagent.roster", json!({})).await.unwrap()["sessions"],
            json!([])
        );
        let status = call("delegation.status", json!({})).await.unwrap();
        assert_eq!(status["active"], json!([]));
        assert_eq!(status["paused"], false);
        assert_eq!(status["max_spawn_depth"], 1);
        assert_eq!(status["max_concurrent_children"], 3);
        assert_eq!(
            call("delegation.pause", json!({"paused":true}))
                .await
                .unwrap(),
            json!({"paused":true})
        );
        assert_eq!(
            call("delegation.status", json!({})).await.unwrap()["paused"],
            true
        );
        assert_eq!(
            call("delegation.pause", json!({"paused":false}))
                .await
                .unwrap(),
            json!({"paused":false})
        );
    }

    // command.dispatch needs its command name; the version builtin answers.
    assert_eq!(
        call("command.dispatch", json!({"name":"version"}))
            .await
            .unwrap()["type"],
        "exec"
    );

    // request.answer with an unknown id answers expired as a result.
    assert_eq!(
        call(
            "request.answer",
            json!({"id":"req-missing-shape","result":{"answer":"x"}})
        )
        .await
        .unwrap(),
        json!({"status":"expired"})
    );

    #[cfg(unix)]
    {
        let mut child = std::process::Command::new("sleep")
            .arg("30")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let pid = child.id();
        let birth = crate::worker_executions::live_birth(pid).unwrap();
        let worker_sid = call("session.create", json!({"title":"Worker shape"}))
            .await
            .unwrap()["session_id"]
            .as_str()
            .unwrap()
            .to_owned();
        let generation = call("session.resume", json!({"session_id":worker_sid}))
            .await
            .unwrap()["execution_generation"]
            .as_u64()
            .unwrap();
        let profile_id = shared.profile_id.clone();
        let epoch = shared.authority_epoch;
        let secret = "w".repeat(32);
        let scope = |extra: Value| {
            let mut params = json!({
                "profile_id": profile_id,
                "session_id": worker_sid,
                "execution_id": "shape-fixture",
                "generation": generation,
                "pid": pid,
                "birth": birth,
                "secret": secret,
            });
            params
                .as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            params
        };
        let registered = call("worker.register", scope(json!({"kind":"compute"})))
            .await
            .unwrap();
        assert_eq!(registered["status"], "registered");
        let adopted = call("worker.adopt", scope(json!({}))).await.unwrap();
        assert_eq!(adopted["status"], "running");
        let finished = call(
            "worker.persist",
            scope(json!({"epoch":epoch,"sequence":1,"operation":"execution.finish","payload":{}})),
        )
        .await
        .unwrap();
        assert_eq!(finished["status"], "terminal");
        child.kill().unwrap();
        child.wait().unwrap();
    }

    assert!(!crate::static_methods().any(|name| name == "kanban.run"));

    // terminal.resize needs its session_id; it records the client width.
    let terminal_sid = call("session.create", json!({"title":"Terminal shape"}))
        .await
        .unwrap()["session_id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(
        call(
            "terminal.resize",
            json!({"session_id":terminal_sid,"cols":120})
        )
        .await
        .unwrap(),
        json!({"cols":120})
    );

    let unanswered = [
        "llm.oneshot",
        "prompt.btw",
        "command.resolve",
        "skill.curator.consolidate",
        "free_tier.challenge_result",
        "display.start",
        "display.lease.acquire",
    ];
    let exercised_with_arguments = [
        "cron.cancel",
        "cron.recover",
        "cron.status",
        "cron.submit",
        "worker.register",
        "worker.adopt",
        "worker.persist",
        "bot_relay.cancel",
        "bot_relay.deliver",
        "bot_relay.reply",
        "bot_relay.settle",
        "config.get",
        "config.set",
        "tools.configure",
        "connectors.policy.set",
        "memory.notes", // profile::notes
        "profiles.configure",
        "profiles.create",
        "profiles.get_asset",
        "profiles.set_asset",
        "projects.archive",
        "projects.create",
        "projects.delete",
        "projects.project_sessions",
        "projects.update",
        "projects.get",
        "projects.add_folder",
        "projects.remove_folder",
        "projects.set_primary",
        "projects.record_repos",
        "skill.curator.configure",
        "skill.curator.pin",
        "skill.curator.restore",
        "skill.protect",
        "skill.review.get",
        "skill.review.approve",
        "skill.review.reject",
        "spawn_tree.load",
        "spawn_tree.save",
        "delegation.pause",
        "delegation.status",
        "subagent.interrupt",
        "subagent.list",
        "subagent.roster",
        "subagent.steer",
        "subagent.tail",
        "inbox.read",
        "skill.rollback",
        "connectors.tools",
        "plugins.catalog.lookup",
        "terminal.resize",
        "i18n.catalog",
        "request.answer",
        "command.dispatch",
        "image.attach",
        "image.attach_bytes",
        "image.detach",
        "media.attach",
        "media.attach_bytes",
        "pdf.attach",
        // Covered with real arguments and a local HTTP fixture in `mcp`.
        "mcp.servers.add",
        "mcp.servers.remove",
        "mcp.servers.set_api_key",
        "mcp.servers.test",
        "mcp.servers.oauth.start",
        "mcp.servers.oauth.callback",
        "mcp.servers.oauth.poll",
        "mcp.servers.oauth.cancel",
    ];
    for method in crate::profile_registry::METHODS.iter().filter(|name| {
        !name.starts_with("session.")
            && !name.starts_with("rollback.")
            && !unanswered.contains(name)
            && !exercised_with_arguments.contains(name)
    }) {
        call(method, json!({}))
            .await
            .unwrap_or_else(|error| panic!("{method}: {}", error.message));
    }

    // Another authenticated client may look, and may not change the profile.
    let other = peer(false);
    for (method, params) in [
        ("projects.create", json!({"folders":[folder]})),
        ("profiles.create", json!({"name":"x"})),
        ("cron.manage", json!({"action":"run","name":"a"})),
        ("session.delete", of()),
    ] {
        assert!(
            shared.dispatch(method, &params, &other).await.is_err(),
            "{method}"
        );
    }
    assert!(
        shared
            .dispatch("projects.list", &json!({}), &other)
            .await
            .is_ok()
    );
    assert!(
        shared
            .dispatch("skill.learning.graph", &json!({}), &other)
            .await
            .is_err()
    );
    assert!(
        shared
            .dispatch("skill.curator.status", &json!({}), &other)
            .await
            .is_err()
    );
    assert_eq!(
        crate::profile_registry::METHODS.len(),
        crate::profile_registry::METHODS
            .iter()
            .collect::<std::collections::BTreeSet<_>>()
            .len()
    );
    gateway.shutdown().await.unwrap();
}
