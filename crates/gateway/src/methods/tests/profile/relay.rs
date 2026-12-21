use super::*;

#[tokio::test]
async fn bot_relay_doors_move_mail_between_the_mailbox_files() {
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
    let shared = &gateway.shared;
    let local = peer(true);
    let call = async |method: &str, params: Value| shared.dispatch(method, &params, &local).await;
    call("profiles.create", json!({"name":"work"}))
        .await
        .unwrap();
    call("profiles.create", json!({"name":"other"}))
        .await
        .unwrap();
    let root = dir.path().to_path_buf();
    let relay = root.join("bot_relay");

    // roster.sync drops invalid rows, dedupes first-wins, and replaces the file.
    let synced = call(
        "bot_relay.roster.sync",
        json!({"agents":[
            {"profile":"default","handle":"hermes","connection_id":"conn-a","title":"First"},
            {"profile":"work","handle":"@workbot","connection_id":"conn-b","title":"Work bot"},
            {"profile":"default","handle":"hermes","connection_id":"conn-a","title":"Duplicate"},
            {"profile":"nohandle","connection_id":"conn-c"},
            {"profile":5,"handle":"numeric","connection_id":"conn-d"},
            {"profile":"../escape","handle":"escape","connection_id":"conn-e"},
            {"handle":"orphan","connection_id":"conn-f"},
            "not-a-row",
        ]}),
    )
    .await
    .unwrap();
    assert_eq!(synced, json!({"count":2}));
    let roster: Value =
        serde_json::from_str(&fs::read_to_string(relay.join("remote_roster.json")).unwrap())
            .unwrap();
    assert_eq!(roster["agents"].as_array().unwrap().len(), 2);
    assert_eq!(roster["agents"][0]["title"], "First");
    assert_eq!(roster["agents"][1]["handle"], "workbot");
    assert!(roster["updated_at"].as_i64().unwrap() > 0);
    assert_eq!(
        call("bot_relay.roster.sync", json!({"agents":[]}))
            .await
            .unwrap(),
        json!({"count":0})
    );

    // outbox.drain claims parseable envelopes once; the unparseable file is
    // claimed too (upstream renames before parsing) but never returned.
    fs::create_dir_all(relay.join("outbox")).unwrap();
    let env = json!({"id":"env-1","from_profile":"work","from_handle":"work","target_connection":"conn-a","target_profile":"default","target_handle":"hermes","message":"hi there"});
    fs::write(relay.join("outbox/env-1.json"), env.to_string()).unwrap();
    fs::write(relay.join("outbox/broken.json"), "{not json").unwrap();
    let drained = call("bot_relay.outbox.drain", json!({})).await.unwrap();
    assert_eq!(drained["envelopes"].as_array().unwrap().len(), 1);
    assert_eq!(drained["envelopes"][0]["id"], "env-1");
    assert!(relay.join("claimed/env-1.json").is_file());
    assert!(relay.join("claimed/broken.json").is_file());
    assert_eq!(
        call("bot_relay.outbox.drain", json!({})).await.unwrap()["envelopes"]
            .as_array()
            .unwrap()
            .len(),
        0
    );

    // deliver queues an inbox envelope in the target home plus a sender
    // receipt; "hermes" is the default alias. No agent is claimed to run.
    let first = "0123456789abcdef0123456789abcdef";
    let receipt = call("bot_relay.deliver", json!({"id":first,"profile":"hermes","message":"Message from 🤖 Work (@work): first hello","from_profile":"work","from_handle":"work","from_connection":"conn-b"})).await.unwrap();
    assert_eq!(receipt["status"], "queued");
    assert_eq!(receipt["delivery_id"], first);
    assert!(
        Path::new(receipt["profile_home"].as_str().unwrap())
            .join(format!("bot_relay/inbox/{first}.json"))
            .is_file()
    );
    assert_eq!(receipt["session_id"], "");
    assert_eq!(receipt["admission_id"], Value::Null);
    assert_eq!(
        receipt["message"],
        "Message from 🤖 Work (@work): first hello"
    );
    let inbox: Value = serde_json::from_str(
        &fs::read_to_string(relay.join(format!("inbox/{first}.json"))).unwrap(),
    )
    .unwrap();
    assert_eq!(inbox["profile"], "default");
    assert_eq!(inbox["from_handle"], "work");
    assert_eq!(inbox["from_connection"], "conn-b");
    let ledger: Value = serde_json::from_str(
        &fs::read_to_string(root.join(format!("runtime/bot_live_delivery/{first}.json"))).unwrap(),
    )
    .unwrap();
    assert_eq!(ledger["author"]["id"], "bot:work");
    assert_eq!(ledger["status"], "queued");

    tokio::time::sleep(std::time::Duration::from_millis(30)).await;
    let second = "fedcba9876543210fedcba9876543210";
    call(
        "bot_relay.deliver",
        json!({"id":second,"profile":"other","message":"second hello","from_profile":"work"}),
    )
    .await
    .unwrap();
    assert!(
        root.join(format!("profiles/other/bot_relay/inbox/{second}.json"))
            .is_file()
    );

    // bot_delivery.list reads the sender's receipts newest first.
    let listed = call("bot_delivery.list", json!({"profile":"work"}))
        .await
        .unwrap();
    assert_eq!(listed["sender"], "work");
    let rows = listed["deliveries"].as_array().unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["delivery_id"], second);
    assert_eq!(rows[0]["target"], "other");
    assert_eq!(rows[0]["target_handle"], "other");
    assert_eq!(rows[0]["state"], "queued");
    assert_eq!(rows[0]["preview"], "second hello");
    assert!(rows[0]["since"].as_f64().unwrap() > 0.0);
    assert_eq!(rows[1]["delivery_id"], first);
    assert_eq!(rows[1]["target"], "default");
    assert_eq!(rows[1]["target_handle"], "hermes");
    assert_eq!(rows[1]["preview"], "first hello");
    assert_eq!(
        call("bot_delivery.list", json!({})).await.unwrap()["deliveries"]
            .as_array()
            .unwrap()
            .len(),
        0
    );
    let listed_default = call("bot_delivery.list", json!({})).await.unwrap();
    assert_eq!(listed_default["sender"], "default");
    // Canonical non-local peers keep the doors (upstream's Desktop socket); none is PRIVATE-gated.
    assert!(
        shared
            .dispatch(
                "bot_delivery.list",
                &json!({"profile":"work"}),
                &peer(false)
            )
            .await
            .is_ok()
    );

    let unknown = call("bot_delivery.list", json!({"profile":"ghost"}))
        .await
        .unwrap_err();
    assert_eq!(unknown.code, 4092);
    assert_eq!(unknown.data["reason"], "unknown_profile");
    let unknown = call(
        "bot_relay.deliver",
        json!({"id":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","profile":"ghost","message":"boo"}),
    )
    .await
    .unwrap_err();
    assert_eq!(unknown.code, 4092);
    assert_eq!(unknown.data["reason"], "unknown_profile");
    assert_eq!(
        call(
            "bot_relay.deliver",
            json!({"id":"xyz","profile":"work","message":"boo"})
        )
        .await
        .unwrap_err()
        .code,
        4090
    );
    assert_eq!(
        call(
            "bot_relay.deliver",
            json!({"id":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","profile":"work"})
        )
        .await
        .unwrap_err()
        .code,
        4090
    );

    // reply writes once (the first settled reply stands) and rejects unsafe ids.
    let reply_id = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    assert_eq!(
        call(
            "bot_relay.reply",
            json!({"id":reply_id,"reply":"back at you"})
        )
        .await
        .unwrap(),
        json!({"ok":true})
    );
    let reply: Value = serde_json::from_str(
        &fs::read_to_string(relay.join(format!("replies/{reply_id}.json"))).unwrap(),
    )
    .unwrap();
    assert_eq!(reply["reply"], "back at you");
    assert!(reply["updated_at"].as_i64().unwrap() > 0);
    call("bot_relay.reply", json!({"id":reply_id,"reply":"changed"}))
        .await
        .unwrap();
    let again: Value = serde_json::from_str(
        &fs::read_to_string(relay.join(format!("replies/{reply_id}.json"))).unwrap(),
    )
    .unwrap();
    assert_eq!(again["reply"], "back at you");
    assert_eq!(
        call("bot_relay.reply", json!({"id":"../escape"}))
            .await
            .unwrap_err()
            .code,
        4094
    );
    assert_eq!(
        call("bot_relay.reply", json!({})).await.unwrap_err().code,
        4093
    );
    gateway.shutdown().await.unwrap();
}

#[tokio::test]
async fn message_agent_dm_lands_in_bot_delivery_list_and_protocol_is_advertised() {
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
    let shared = &gateway.shared;
    let local = peer(true);
    shared
        .dispatch("profiles.create", &json!({"name":"work"}), &local)
        .await
        .unwrap();
    shared
        .dispatch("profiles.create", &json!({"name":"other"}), &local)
        .await
        .unwrap();

    let listed = shared
        .dispatch("profiles.list", &json!({}), &local)
        .await
        .unwrap();
    assert_eq!(listed["bot_mode_protocol"], true);

    // A DM sent through the engine's shared store (the message_agent tool
    // path) is visible to the existing gateway sender listing.
    let root = dir.path().to_path_buf();
    let sender_home = root.join("profiles/work");
    let mut chain = mercury_engine::bot_relay::DmChain::default();
    let ack = mercury_engine::bot_relay::send_dm(
        &sender_home,
        &mut chain,
        "other",
        "gateway-visible hello",
        "",
        "",
        true,
    );
    assert_eq!(ack["status"], "queued", "{ack}");
    let deliveries_list = shared
        .dispatch("bot_delivery.list", &json!({"profile":"work"}), &local)
        .await
        .unwrap();
    let rows = deliveries_list["deliveries"].as_array().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["delivery_id"], ack["delivery_id"]);
    assert_eq!(rows[0]["target"], "other");
    assert_eq!(rows[0]["state"], "queued");
    assert_eq!(rows[0]["preview"], "gateway-visible hello");
    gateway.shutdown().await.unwrap();
}

#[tokio::test]
async fn bot_relay_cancel_and_settle_withdraw_queued_mail() {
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
    let shared = &gateway.shared;
    let local = peer(true);
    let call = async |method: &str, params: Value| shared.dispatch(method, &params, &local).await;
    call("profiles.create", json!({"name":"work"}))
        .await
        .unwrap();
    call("profiles.create", json!({"name":"other"}))
        .await
        .unwrap();
    let root = dir.path().to_path_buf();
    let other_home = root.join("profiles/other");
    let receipt_of = |id: &str| -> Value {
        serde_json::from_str(
            &fs::read_to_string(other_home.join(format!("runtime/bot_live_delivery/{id}.json")))
                .unwrap(),
        )
        .unwrap()
    };

    // Cancel withdraws only the sender's own queued delivery: the inbox
    // envelope goes, the receipt reads cancelled, and the sender listing
    // shows it as failed/cancelled. Re-cancelling answers finished.
    let first = "a".repeat(32);
    call(
        "bot_relay.deliver",
        json!({"id":first,"profile":"other","message":"first hello","from_profile":"work"}),
    )
    .await
    .unwrap();
    assert!(
        other_home
            .join(format!("bot_relay/inbox/{first}.json"))
            .is_file()
    );
    let foreign = call(
        "bot_relay.cancel",
        json!({"id":first,"author_id":"bot:other"}),
    )
    .await
    .unwrap_err();
    assert_eq!(foreign.code, 4091);
    assert_eq!(foreign.data["reason"], "permission_denied");
    let unproven = call("bot_relay.cancel", json!({"id":first}))
        .await
        .unwrap_err();
    assert_eq!(unproven.code, 4091);
    let cancelled = call(
        "bot_relay.cancel",
        json!({"id":first,"author_id":"bot:work"}),
    )
    .await
    .unwrap();
    assert_eq!(
        cancelled,
        json!({"delivery_id":first,"status":"cancelled","receipt_status":"cancelled"})
    );
    assert!(
        !other_home
            .join(format!("bot_relay/inbox/{first}.json"))
            .exists()
    );
    assert_eq!(receipt_of(&first)["status"], "cancelled");
    let listed = call("bot_delivery.list", json!({"profile":"work"}))
        .await
        .unwrap();
    let rows = listed["deliveries"].as_array().unwrap();
    let row = rows.iter().find(|row| row["delivery_id"] == first).unwrap();
    assert_eq!(row["state"], "failed");
    assert_eq!(row["reason"], "cancelled");
    let again = call("bot_relay.cancel", json!({"id":first,"author_id":"work"}))
        .await
        .unwrap();
    assert_eq!(again["status"], "finished");
    assert_eq!(again["receipt_status"], "cancelled");

    // A claimed envelope can no longer be withdrawn: stopping is noted
    // on the receipt and the claimed file stays put.
    let second = "b".repeat(32);
    call(
        "bot_relay.deliver",
        json!({"id":second,"profile":"other","message":"second hello","from_profile":"work"}),
    )
    .await
    .unwrap();
    assert_eq!(mercury_engine::bot_relay::claim_inbox(&other_home).len(), 1);
    let stopping = call(
        "bot_relay.cancel",
        json!({"id":second,"from_profile":"work"}),
    )
    .await
    .unwrap();
    assert_eq!(stopping["status"], "stopping");
    assert_eq!(stopping["receipt_status"], "claimed");
    assert_eq!(receipt_of(&second)["cancel_pending"], true);
    assert!(
        other_home
            .join(format!("bot_relay/inbox/claimed/{second}.json"))
            .is_file()
    );

    // Unknown and malformed ids refuse distinctly; an unknown target
    // profile scope answers like the sibling doors.
    let unknown_id = "e".repeat(64);
    let unknown = call(
        "bot_relay.cancel",
        json!({"id":unknown_id,"author_id":"bot:work"}),
    )
    .await
    .unwrap_err();
    assert_eq!(unknown.code, 4094);
    assert_eq!(unknown.data["reason"], "not_found");
    assert_eq!(
        call(
            "bot_relay.cancel",
            json!({"id":"xyz","author_id":"bot:work"})
        )
        .await
        .unwrap_err()
        .code,
        4090
    );
    assert_eq!(
        call(
            "bot_relay.cancel",
            json!({"profile":"ghost","id":second,"author_id":"bot:work"})
        )
        .await
        .unwrap_err()
        .code,
        4092
    );

    // Settle finalizes a queued delivery as never sent, in the deliver
    // receipt shape; settling the terminal receipt again is a no-op read.
    let third = "c".repeat(32);
    call(
        "bot_relay.deliver",
        json!({"id":third,"profile":"other","message":"third hello","from_profile":"work"}),
    )
    .await
    .unwrap();
    let settled = call("bot_relay.settle", json!({"id":third})).await.unwrap();
    assert_eq!(settled["status"], "failed");
    assert_eq!(settled["delivery_id"], third);
    assert_eq!(settled["reason"], "runtime_coordination_required");
    assert_eq!(settled["refused"], true);
    assert_eq!(settled["message"], "third hello");
    assert_eq!(
        Path::new(settled["profile_home"].as_str().unwrap())
            .canonicalize()
            .unwrap(),
        other_home.canonicalize().unwrap()
    );
    assert_eq!(settled["session_id"], "");
    assert_eq!(settled["admission_id"], Value::Null);
    assert!(
        !other_home
            .join(format!("bot_relay/inbox/{third}.json"))
            .exists()
    );
    assert_eq!(receipt_of(&third)["status"], "failed");
    let again = call("bot_relay.settle", json!({"id":third,"reason":"cancelled"}))
        .await
        .unwrap();
    assert_eq!(again["status"], "failed");
    assert_eq!(again["reason"], "runtime_coordination_required");
    let listed = call("bot_delivery.list", json!({"profile":"work"}))
        .await
        .unwrap();
    let row = listed["deliveries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["delivery_id"] == third)
        .unwrap()
        .clone();
    assert_eq!(row["state"], "failed");
    assert_eq!(row["reason"], "runtime_coordination_required");

    // The delivery_id alias and an explicit reason ride along; unknown
    // ids and missing ids refuse like cancel's.
    let fourth = "d".repeat(32);
    call(
        "bot_relay.deliver",
        json!({"id":fourth,"profile":"other","message":"fourth hello","from_profile":"work"}),
    )
    .await
    .unwrap();
    let settled = call(
        "bot_relay.settle",
        json!({"delivery_id":fourth,"reason":"coordination_unavailable"}),
    )
    .await
    .unwrap();
    assert_eq!(settled["reason"], "coordination_unavailable");
    assert_eq!(
        call("bot_relay.settle", json!({"id":unknown_id}))
            .await
            .unwrap_err()
            .code,
        4094
    );
    assert_eq!(
        call("bot_relay.settle", json!({})).await.unwrap_err().code,
        4090
    );
    gateway.shutdown().await.unwrap();
}
