use super::routing::wait_requests;
use super::*;

#[tokio::test]
async fn late_key_recovers_pending_ciphertext_and_refuses_corrupt_or_untrusted() {
    let root = tempfile::tempdir().unwrap();
    let fixture = Fixture::start().await;
    let bot = fixture.user_id.clone();
    let alice = "@alice:example.org";
    let room = "!late:example.org";
    fixture.add_room(room, true, true, &[(&bot, "join"), (alice, "join")]);
    fixture.add_device(alice, "ALICEDEV", true);
    fixture.add_device(alice, "ALICEUNVERIFIED", false);
    let access = json!({"users": [alice], "direct_tools": true});
    let (model, gateway, _) = start_ready(root.path(), &fixture, "matrix-late", access).await;

    let key = Fixture::random_room_key();
    let session = "late-session";
    let inner = json!({"msgtype": "m.text", "body": "late secret"});
    let content = fixture.encrypt_content_with_key(room, alice, "ALICEDEV", &inner, session, &key);
    let late = fixture.encrypted_event("$late1", room, alice, "ALICEDEV", content);
    fixture.push_timeline(room, vec![late.clone()]);
    wait_status(&gateway, |status| {
        status["verification"]["matrix-late"]["last_refusal"] == "missing_key"
    })
    .await;
    assert!(model.requests().is_empty());
    assert!(fixture.sends().is_empty());

    fixture.push_to_device(vec![fixture.room_key_event(room, alice, session, &key)]);
    wait_requests(&model, 1).await;
    wait_sends(&fixture, 1).await;
    wait_status(&gateway, |status| {
        input_state(status, "$late1") == Some("done")
    })
    .await;
    assert_eq!(
        fixture.decrypt_sent(&fixture.visible_events()[0])["body"],
        "answer late secret"
    );

    // Redelivery of the same event resolves to the original input.
    fixture.push_timeline(room, vec![late]);
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(model.requests().len(), 1);
    assert_eq!(fixture.visible_events().len(), 1);

    let derived = fixture.encrypt_content_from(
        room,
        alice,
        "ALICEDEV",
        &json!({"msgtype": "m.text", "body": "corrupt me"}),
    );
    let mut bad = derived.clone();
    let text = bad["ciphertext"].as_str().unwrap().to_owned();
    bad["ciphertext"] = json!(format!("{}!", &text[..text.len() - 2]));
    fixture.push_timeline(
        room,
        vec![fixture.encrypted_event("$corrupt", room, alice, "ALICEDEV", bad)],
    );
    wait_status(&gateway, |status| {
        status["verification"]["matrix-late"]["last_refusal"] == "corrupt_ciphertext"
    })
    .await;

    let unverified = fixture.encrypt_content_from(
        room,
        alice,
        "ALICEUNVERIFIED",
        &json!({"msgtype": "m.text", "body": "unverified"}),
    );
    fixture.push_timeline(
        room,
        vec![fixture.encrypted_event("$unverified", room, alice, "ALICEUNVERIFIED", unverified)],
    );
    wait_status(&gateway, |status| {
        status["verification"]["matrix-late"]["last_refusal"] == "unverified_device"
    })
    .await;

    let mut mismatched = derived;
    mismatched["sender_key"] = json!("another-curve-key");
    fixture.push_timeline(
        room,
        vec![fixture.encrypted_event("$mismatch", room, alice, "ALICEDEV", mismatched)],
    );
    wait_status(&gateway, |status| {
        status["verification"]["matrix-late"]["last_refusal"] == "sender_key_mismatch"
    })
    .await;

    fixture.set_device_verified(alice, "ALICEDEV", false);
    let mut batch = Batch::default();
    batch.device_lists_changed.push(alice.into());
    batch.join.insert(
        room.into(),
        json!({"timeline": {"events": [
            fixture.encrypted_event(
                "$trust-lost",
                room,
                alice,
                "ALICEDEV",
                fixture.encrypt_content_from(
                    room,
                    alice,
                    "ALICEDEV",
                    &json!({"msgtype": "m.text", "body": "after trust loss"})
                )
            )
        ], "limited": false}}),
    );
    fixture.push_batch(batch);
    let status = wait_status(&gateway, |status| {
        status["verification"]["matrix-late"]["last_refusal"] == "unverified_device"
    })
    .await;
    assert_eq!(model.requests().len(), 1);
    assert_eq!(fixture.visible_events().len(), 1);
    assert_eq!(status["verification"]["matrix-late"]["sync"]["pending"], 0);
    gateway.shutdown().await.unwrap();
}

#[tokio::test]
async fn staged_sync_batch_survives_restart_without_replaying_baseline_or_work() {
    let root = tempfile::tempdir().unwrap();
    let fixture = Fixture::start().await;
    let bot = fixture.user_id.clone();
    let alice = "@alice:example.org";
    let room = "!restart:example.org";
    fixture.add_room(room, false, true, &[(&bot, "join"), (alice, "join")]);
    let access = json!({"users": [alice], "direct_tools": true});
    install_matrix_package(root.path());
    let model = model().await;

    fixture.set_stage_only(true);
    let gateway = model.gateway(root.path(), vec![]).await;
    configure(
        &gateway,
        "matrix-restart",
        settings(&fixture, access.clone()),
    )
    .await;
    enroll(&gateway, "matrix-restart", &fixture.access_token)
        .await
        .unwrap();
    wait_status(&gateway, |status| {
        status["verification"]["matrix-restart"]["sync"]["staged_batches"] == 1
            && status["verification"]["matrix-restart"]["ready"] == false
    })
    .await;
    assert!(model.requests().is_empty());
    gateway.shutdown().await.unwrap();

    fixture.set_stage_only(false);
    let gateway = model.gateway(root.path(), vec![]).await;
    wait_ready(&gateway, "matrix-restart").await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(model.requests().is_empty());
    assert!(fixture.visible_events().is_empty());

    fixture.set_stage_only(true);
    fixture.push_timeline(
        room,
        vec![text_event("$staged", room, alice, "staged message")],
    );
    wait_status(&gateway, |status| {
        status["verification"]["matrix-restart"]["sync"]["staged_batches"] == 1
            && status["verification"]["matrix-restart"]["ready"] == false
    })
    .await;
    assert!(model.requests().is_empty());
    gateway.shutdown().await.unwrap();

    fixture.set_stage_only(false);
    let gateway = model.gateway(root.path(), vec![]).await;
    wait_requests(&model, 1).await;
    wait_sends(&fixture, 1).await;
    wait_status(&gateway, |status| {
        input_state(status, "$staged") == Some("done")
    })
    .await;
    assert_eq!(fixture.visible_events().len(), 1);
    assert_eq!(
        fixture.decrypt_sent(&fixture.visible_events()[0])["body"],
        "answer staged message"
    );
    assert_eq!(
        fixture
            .sync_sinces()
            .iter()
            .filter(|since| since.is_none())
            .count(),
        1
    );
    gateway.shutdown().await.unwrap();
}

#[tokio::test]
async fn accepted_response_loss_retransmits_same_transaction_and_rate_limit_retries() {
    let root = tempfile::tempdir().unwrap();
    let fixture = Fixture::start().await;
    let bot = fixture.user_id.clone();
    let alice = "@alice:example.org";
    let room = "!retry:example.org";
    fixture.add_room(room, false, true, &[(&bot, "join"), (alice, "join")]);
    let access = json!({"users": [alice], "direct_tools": true});
    let (model, gateway, _) = start_ready(root.path(), &fixture, "matrix-retry", access).await;

    fixture.push_send_failure(SendFailure::AcceptThenServerError);
    fixture.push_timeline(
        room,
        vec![text_event("$loss", room, alice, "lose response")],
    );
    wait_requests(&model, 1).await;
    let status = wait_status(&gateway, |status| {
        status["deliveries"]
            .as_array()
            .is_some_and(|rows| rows.iter().any(|row| row["state"] == "sent"))
            && input_state(status, "$loss") == Some("done")
    })
    .await;
    assert_eq!(status["deliveries"].as_array().unwrap().len(), 1);
    assert_eq!(fixture.visible_events().len(), 1);
    assert_eq!(
        fixture.decrypt_sent(&fixture.visible_events()[0])["body"],
        "answer lose response"
    );
    let attempts: Vec<_> = fixture
        .sends()
        .into_iter()
        .filter(|event| event.room_id == room)
        .collect();
    assert!(attempts.len() >= 2);
    assert!(
        attempts
            .windows(2)
            .all(|pair| { pair[0].txn_id == pair[1].txn_id && pair[0].content == pair[1].content })
    );

    fixture.push_send_failure(SendFailure::RateLimit(150));
    fixture.push_timeline(
        room,
        vec![text_event("$limited", room, alice, "rate limited")],
    );
    wait_requests(&model, 2).await;
    wait_sends(&fixture, 2).await;
    let status = wait_status(&gateway, |status| {
        input_state(status, "$limited") == Some("done")
            && status["deliveries"]
                .as_array()
                .is_some_and(|rows| rows.iter().all(|row| row["state"] == "sent"))
    })
    .await;
    assert_eq!(status["deliveries"].as_array().unwrap().len(), 2);
    assert_eq!(fixture.visible_events().len(), 2);
    assert!(fixture.send_attempts() >= 4);
    assert_eq!(
        fixture.decrypt_sent(&fixture.visible_events()[1])["body"],
        "answer rate limited"
    );

    fixture.push_send_failure(SendFailure::Forbidden);
    fixture.push_timeline(
        room,
        vec![text_event("$forbidden", room, alice, "forbidden send")],
    );
    wait_requests(&model, 3).await;
    wait_status(&gateway, |status| {
        status["verification"]["matrix-retry"]["last_refusal"] == "send_forbidden"
    })
    .await;
    assert_eq!(fixture.visible_events().len(), 2);
    gateway.shutdown().await.unwrap();
}

#[tokio::test]
async fn profiles_keep_matrix_stores_and_deliveries_isolated() {
    let root = tempfile::tempdir().unwrap();
    let first = Fixture::start().await;
    let second = Fixture::start().await;
    let alice = "@alice:example.org";
    for (fixture, room) in [
        (&first, "!first:example.org"),
        (&second, "!second:example.org"),
    ] {
        fixture.add_room(
            room,
            false,
            true,
            &[(&fixture.user_id, "join"), (alice, "join")],
        );
    }
    install_matrix_package(root.path());
    let model = model().await;
    let gateway = model.gateway(root.path(), vec![]).await;
    let access = json!({"users": [alice], "direct_tools": true});
    configure(&gateway, "matrix-first", settings(&first, access.clone())).await;
    configure(&gateway, "matrix-second", settings(&second, access)).await;
    enroll(&gateway, "matrix-first", &first.access_token)
        .await
        .unwrap();
    enroll(&gateway, "matrix-second", &second.access_token)
        .await
        .unwrap();
    wait_status(&gateway, |status| {
        status["verification"]["matrix-first"]["ready"] == true
            && status["verification"]["matrix-second"]["ready"] == true
    })
    .await;

    first.push_timeline(
        "!first:example.org",
        vec![text_event(
            "$first",
            "!first:example.org",
            alice,
            "first message",
        )],
    );
    second.push_timeline(
        "!second:example.org",
        vec![text_event(
            "$second",
            "!second:example.org",
            alice,
            "second message",
        )],
    );
    wait_requests(&model, 2).await;
    wait_sends(&first, 1).await;
    wait_sends(&second, 1).await;
    let status = wait_status(&gateway, |status| {
        input_state(status, "$first") == Some("done")
            && input_state(status, "$second") == Some("done")
    })
    .await;
    assert_eq!(first.visible_events().len(), 1);
    assert_eq!(second.visible_events().len(), 1);
    assert_eq!(first.visible_events()[0].room_id, "!first:example.org");
    assert_eq!(second.visible_events()[0].room_id, "!second:example.org");
    assert_eq!(
        first.decrypt_sent(&first.visible_events()[0])["body"],
        "answer first message"
    );
    assert_eq!(
        second.decrypt_sent(&second.visible_events()[0])["body"],
        "answer second message"
    );
    let serialized = serde_json::to_string(&status).unwrap();
    assert!(!serialized.contains(&first.access_token));
    assert!(!serialized.contains(&second.access_token));
    assert_ne!(
        input_row(&status, "$first")["session"],
        input_row(&status, "$second")["session"]
    );
    gateway.shutdown().await.unwrap();
}

#[tokio::test]
async fn changed_device_key_stops_reuse_with_device_key_mismatch() {
    let root = tempfile::tempdir().unwrap();
    let fixture = Fixture::start().await;
    let bot = fixture.user_id.clone();
    let alice = "@alice:example.org";
    let room = "!mismatch:example.org";
    fixture.add_room(room, false, true, &[(&bot, "join"), (alice, "join")]);
    let access = json!({"users": [alice], "direct_tools": true});
    install_matrix_package(root.path());
    let model = model().await;
    let gateway = model.gateway(root.path(), vec![]).await;
    configure(&gateway, "matrix-device", settings(&fixture, access)).await;
    enroll(&gateway, "matrix-device", &fixture.access_token)
        .await
        .unwrap();
    wait_ready(&gateway, "matrix-device").await;
    gateway.shutdown().await.unwrap();

    fixture.set_device_material(
        &bot,
        &fixture.device_id,
        "curve-changed",
        "ed-changed",
        true,
    );
    let gateway = model.gateway(root.path(), vec![]).await;
    let status = wait_status(&gateway, |status| {
        status["verification"]["matrix-device"]["crypto"]["recovery"] == "device_key_mismatch"
    })
    .await;
    assert_eq!(
        status["verification"]["matrix-device"]["last_refusal"],
        "device_key_mismatch"
    );
    assert_eq!(status["connections"][0]["health"], "credentials");
    assert!(model.requests().is_empty());
    assert!(fixture.sends().is_empty());
    gateway.shutdown().await.unwrap();
}

#[tokio::test]
async fn revoked_access_token_stops_the_connection_until_reauthorization() {
    let root = tempfile::tempdir().unwrap();
    let fixture = Fixture::start().await;
    let bot = fixture.user_id.clone();
    let alice = "@alice:example.org";
    let room = "!revoked:example.org";
    fixture.add_room(room, false, true, &[(&bot, "join"), (alice, "join")]);
    let access = json!({"users": [alice], "direct_tools": true});
    let (model, gateway, _) = start_ready(root.path(), &fixture, "matrix-revoked", access).await;
    fixture.set_token("replacement-token");
    let status = wait_status(&gateway, |status| {
        status["verification"]["matrix-revoked"]["last_refusal"] == "credentials"
    })
    .await;
    assert_eq!(status["connections"][0]["health"], "credentials");
    assert_eq!(status["verification"]["matrix-revoked"]["ready"], false);
    assert!(model.requests().is_empty());
    gateway.shutdown().await.unwrap();
}
