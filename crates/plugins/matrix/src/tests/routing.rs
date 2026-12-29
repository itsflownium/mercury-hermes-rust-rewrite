use super::*;

pub(super) async fn wait_requests(model: &Model, count: usize) {
    tokio::time::timeout(Duration::from_secs(20), async {
        while model.requests().len() < count {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("Matrix model requests");
}

#[tokio::test]
async fn dm_room_thread_mention_gating_and_session_isolation() {
    let root = tempfile::tempdir().unwrap();
    let fixture = Fixture::start().await;
    let bot = fixture.user_id.clone();
    let alice = "@alice:example.org";
    let bob = "@bob:example.org";
    fixture.add_room(
        "!dm:example.org",
        false,
        true,
        &[(&bot, "join"), (alice, "join")],
    );
    fixture.add_room(
        "!group:example.org",
        false,
        false,
        &[(&bot, "join"), (alice, "join"), (bob, "join")],
    );
    fixture.add_room(
        "!other:example.org",
        false,
        false,
        &[(&bot, "join"), (alice, "join")],
    );
    let access = json!({
        "users": [alice, bob],
        "direct_tools": true,
        "rooms": {
            "!group:example.org": {"mention_required": true, "per_participant": true},
            "!other:example.org": {"mention_required": true, "per_participant": true}
        }
    });
    let (model, gateway, _) = start_ready(root.path(), &fixture, "matrix-one", access).await;

    let mention = json!({"user_ids": [bot]});
    let mut batch = Batch::default();
    batch.join.insert(
        "!dm:example.org".into(),
        json!({"timeline": {"events": [
            text_event("$dm1", "!dm:example.org", alice, "hello dm")
        ], "limited": false}}),
    );
    batch.join.insert(
        "!group:example.org".into(),
        json!({"timeline": {"events": [
            text_event("$g-unmentioned", "!group:example.org", alice, "no mention"),
            room_event("$g-alice", "!group:example.org", alice, json!({
                "msgtype": "m.text", "body": "hey bot", "m.mentions": mention
            })),
            room_event("$g-bob", "!group:example.org", bob, json!({
                "msgtype": "m.text", "body": "hey bot", "m.mentions": mention
            })),
            room_event("$thread1", "!group:example.org", alice, json!({
                "msgtype": "m.text",
                "body": "in thread",
                "m.mentions": mention,
                "m.relates_to": {"rel_type": "m.thread", "event_id": "$root"}
            }))
        ], "limited": false}}),
    );
    batch.join.insert(
        "!other:example.org".into(),
        json!({"timeline": {"events": [
            room_event("$other1", "!other:example.org", alice, json!({
                "msgtype": "m.text", "body": "other room", "m.mentions": mention
            }))
        ], "limited": false}}),
    );
    fixture.push_batch(batch);
    wait_requests(&model, 5).await;
    wait_sends(&fixture, 5).await;

    let status = wait_status(&gateway, |status| {
        ["$dm1", "$g-alice", "$g-bob", "$thread1", "$other1"]
            .iter()
            .all(|id| input_state(status, id) == Some("done"))
    })
    .await;
    assert_eq!(input_row(&status, "$g-unmentioned")["state"], "refused");
    assert!(input_row(&status, "$g-unmentioned")["session"].is_null());
    let sessions: Vec<String> = ["$dm1", "$g-alice", "$g-bob", "$thread1", "$other1"]
        .iter()
        .map(|id| {
            input_row(&status, id)["session"]
                .as_str()
                .unwrap()
                .to_owned()
        })
        .collect();
    let unique: std::collections::BTreeSet<_> = sessions.iter().collect();
    assert_eq!(unique.len(), sessions.len(), "{sessions:?}");

    let sends = fixture.visible_events();
    let dm = sends
        .iter()
        .find(|event| event.room_id == "!dm:example.org")
        .unwrap();
    let dm_content = fixture.decrypt_sent(dm);
    assert_eq!(dm_content["body"], "answer hello dm");
    assert_eq!(
        dm_content["m.relates_to"]["m.in_reply_to"]["event_id"],
        "$dm1"
    );
    let thread = sends
        .iter()
        .find(|event| {
            event.room_id == "!group:example.org" && event.content.to_string().contains("$thread1")
        })
        .unwrap();
    let thread_content = fixture.decrypt_sent(thread);
    assert_eq!(thread_content["m.relates_to"]["rel_type"], "m.thread");
    assert_eq!(thread_content["m.relates_to"]["event_id"], "$root");
    assert_eq!(
        thread_content["m.relates_to"]["m.in_reply_to"]["event_id"],
        "$thread1"
    );
    assert_eq!(fixture.visible_events().len(), 5);
    gateway.shutdown().await.unwrap();
}

#[tokio::test]
async fn encrypted_text_thread_and_media_round_trip() {
    let root = tempfile::tempdir().unwrap();
    let fixture = Fixture::start().await;
    let bot = fixture.user_id.clone();
    let alice = "@alice:example.org";
    let bob = "@bob:example.org";
    fixture.add_room(
        "!encdm:example.org",
        true,
        true,
        &[(&bot, "join"), (alice, "join")],
    );
    fixture.add_room(
        "!encroom:example.org",
        true,
        false,
        &[(&bot, "join"), (alice, "join"), (bob, "join")],
    );
    fixture.add_device(alice, "ALICEDEV", true);
    fixture.add_device(bob, "BOBDEV", true);
    let access = json!({
        "users": [alice, bob],
        "direct_tools": true,
        "rooms": {
            "!encroom:example.org": {"mention_required": true, "per_participant": true}
        }
    });
    let (model, gateway, _) = start_ready(root.path(), &fixture, "matrix-enc", access).await;

    let dm_inner = json!({"msgtype": "m.text", "body": "top secret dm"});
    let dm_content =
        fixture.encrypt_content_from("!encdm:example.org", alice, "ALICEDEV", &dm_inner);
    let dm_event = fixture.encrypted_event(
        "$enc-dm",
        "!encdm:example.org",
        alice,
        "ALICEDEV",
        dm_content,
    );

    let thread_inner = json!({
        "msgtype": "m.text",
        "body": "thread secret",
        "m.mentions": {"user_ids": [bot]},
        "m.relates_to": {"rel_type": "m.thread", "event_id": "$enc-root"}
    });
    let thread_content =
        fixture.encrypt_content_from("!encroom:example.org", alice, "ALICEDEV", &thread_inner);
    let thread_event = fixture.encrypted_event(
        "$enc-thread",
        "!encroom:example.org",
        alice,
        "ALICEDEV",
        thread_content,
    );

    let media_plaintext = b"secret image bytes";
    let (file, size) = fixture.encrypt_media(media_plaintext, "image/png");
    let media_url = file["url"].as_str().unwrap().to_owned();
    let media_inner = json!({
        "msgtype": "m.image",
        "body": "hidden.png",
        "filename": "hidden.png",
        "file": file,
        "info": {"mimetype": "image/png", "size": size},
        "m.mentions": {"user_ids": [bot]}
    });
    let media_content =
        fixture.encrypt_content_from("!encroom:example.org", alice, "ALICEDEV", &media_inner);
    let media_event = fixture.encrypted_event(
        "$enc-media",
        "!encroom:example.org",
        alice,
        "ALICEDEV",
        media_content,
    );

    let mut batch = Batch::default();
    batch.join.insert(
        "!encdm:example.org".into(),
        json!({"timeline": {"events": [dm_event], "limited": false}}),
    );
    batch.join.insert(
        "!encroom:example.org".into(),
        json!({"timeline": {"events": [thread_event, media_event], "limited": false}}),
    );
    fixture.push_batch(batch);
    wait_requests(&model, 3).await;
    wait_sends(&fixture, 3).await;

    let status = wait_status(&gateway, |status| {
        ["$enc-dm", "$enc-thread", "$enc-media"]
            .iter()
            .all(|id| input_state(status, id) == Some("done"))
    })
    .await;
    let redacted = serde_json::to_string(&status).unwrap();
    assert!(!redacted.contains(&fixture.access_token));
    assert!(!redacted.contains("top secret"));
    assert!(!redacted.contains("thread secret"));
    assert!(!redacted.contains("hidden.png"));
    assert_eq!(
        fixture.downloads(),
        vec![media_url.trim_start_matches("mxc://").to_owned()]
    );

    let sends = fixture.visible_events();
    assert_eq!(sends.len(), 3);
    assert!(
        sends
            .iter()
            .all(|event| event.event_type == "m.room.encrypted")
    );
    for event in &sends {
        let raw = event.content.to_string();
        assert!(!raw.contains("top secret"));
        assert!(!raw.contains("thread secret"));
        assert!(!raw.contains("answer"));
    }
    let dm = sends
        .iter()
        .find(|event| event.room_id == "!encdm:example.org")
        .unwrap();
    let dm_reply = fixture.decrypt_sent(dm);
    assert_eq!(dm_reply["body"], "answer top secret dm");
    assert_eq!(
        dm_reply["m.relates_to"]["m.in_reply_to"]["event_id"],
        "$enc-dm"
    );
    let thread = sends
        .iter()
        .find(|event| {
            event.room_id == "!encroom:example.org"
                && fixture
                    .decrypt_sent(event)
                    .to_string()
                    .contains("thread secret")
        })
        .unwrap();
    let thread_reply = fixture.decrypt_sent(thread);
    assert_eq!(thread_reply["m.relates_to"]["rel_type"], "m.thread");
    assert_eq!(thread_reply["m.relates_to"]["event_id"], "$enc-root");
    assert_eq!(
        thread_reply["m.relates_to"]["m.in_reply_to"]["event_id"],
        "$enc-thread"
    );
    gateway.shutdown().await.unwrap();
}

#[tokio::test]
async fn limited_timeline_backfills_to_boundary_and_reports_unrecoverable_gap() {
    let root = tempfile::tempdir().unwrap();
    let fixture = Fixture::start().await;
    let bot = fixture.user_id.clone();
    let alice = "@alice:example.org";
    let room = "!hist:example.org";
    fixture.add_room(room, false, true, &[(&bot, "join"), (alice, "join")]);
    fixture.set_baseline_timeline(room, vec![text_event("$old", room, alice, "old")]);
    let access = json!({"users": [alice], "direct_tools": true});
    let (model, gateway, _) = start_ready(root.path(), &fixture, "matrix-hist", access).await;

    fixture.set_backfill(
        room,
        "pb1",
        vec![
            text_event("$m2", room, alice, "missed two"),
            text_event("$m1", room, alice, "missed one"),
            text_event("$old", room, alice, "old"),
        ],
        Some("pb0"),
    );
    fixture.push_limited(room, vec![text_event("$new", room, alice, "live")], "pb1");
    wait_requests(&model, 3).await;
    wait_sends(&fixture, 3).await;
    let status = wait_status(&gateway, |status| {
        ["$m1", "$m2", "$new"]
            .iter()
            .all(|id| input_state(status, id) == Some("done"))
    })
    .await;
    assert_eq!(status["verification"]["matrix-hist"]["sync"]["gap"], false);
    let bodies: Vec<String> = model
        .requests()
        .iter()
        .map(|request| {
            request["messages"].as_array().unwrap().last().unwrap()["content"]
                .as_str()
                .unwrap()
                .to_owned()
        })
        .collect();
    assert_eq!(bodies, ["missed one", "missed two", "live"]);

    fixture.push_limited(
        room,
        vec![text_event("$gap-new", room, alice, "after gap")],
        "pb2",
    );
    wait_requests(&model, 4).await;
    wait_sends(&fixture, 4).await;
    let status = wait_status(&gateway, |status| {
        status["verification"]["matrix-hist"]["sync"]["gap"] == true
            && input_state(status, "$gap-new") == Some("done")
    })
    .await;
    assert_eq!(status["connections"][0]["gap"], true);
    gateway.shutdown().await.unwrap();
}

fn member_state_event(room_id: &str, user_id: &str, membership: &str) -> Value {
    json!({
        "type": "m.room.member",
        "state_key": user_id,
        "sender": user_id,
        "room_id": room_id,
        "content": {"membership": membership}
    })
}

#[tokio::test]
async fn invite_authorization_access_loss_and_send_membership_recheck() {
    let root = tempfile::tempdir().unwrap();
    let fixture = Fixture::start().await;
    let bot = fixture.user_id.clone();
    let alice = "@alice:example.org";
    let bob = "@bob:example.org";
    fixture.add_room(
        "!restricted:example.org",
        false,
        false,
        &[(&bot, "join"), (alice, "join"), (bob, "join")],
    );
    fixture.add_room(
        "!leave:example.org",
        false,
        false,
        &[(&bot, "join"), (alice, "join")],
    );
    fixture.add_room(
        "!hold:example.org",
        false,
        true,
        &[(&bot, "join"), (alice, "join")],
    );
    let access = json!({
        "users": [alice],
        "direct_tools": true,
        "rooms": {"!restricted:example.org": {"mention_required": true}}
    });
    let (model, gateway, _) = start_ready(root.path(), &fixture, "matrix-auth", access).await;

    fixture.push_invite("!bad:example.org", "@mallory:example.org", false);
    wait_status(&gateway, |status| {
        status["verification"]["matrix-auth"]["last_refusal"] == "unauthorized_invite"
    })
    .await;
    assert!(fixture.joins().is_empty());

    fixture.deny_join(true);
    fixture.push_invite("!denied:example.org", alice, false);
    wait_status(&gateway, |status| {
        status["verification"]["matrix-auth"]["last_refusal"] == "join_refused"
    })
    .await;
    assert!(fixture.joins().is_empty());

    fixture.deny_join(false);
    fixture.push_invite("!joined:example.org", alice, true);
    tokio::time::timeout(Duration::from_secs(20), async {
        while !fixture
            .joins()
            .iter()
            .any(|room| room == "!joined:example.org")
        {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("authorized invite join");
    fixture.set_member("!joined:example.org", alice, "join");
    fixture.push_room_state(
        "!joined:example.org",
        vec![
            member_state_event("!joined:example.org", &bot, "join"),
            member_state_event("!joined:example.org", alice, "join"),
        ],
        Vec::new(),
    );
    wait_status(&gateway, |status| {
        status["verification"]["matrix-auth"]["sync"]["continuity"] == "ready"
            && status["verification"]["matrix-auth"]["sync"]["pending"] == 0
    })
    .await;

    fixture.push_timeline(
        "!restricted:example.org",
        vec![room_event(
            "$bob-denied",
            "!restricted:example.org",
            bob,
            json!({"msgtype": "m.text", "body": "bob", "m.mentions": {"user_ids": [bot]}}),
        )],
    );
    wait_status(&gateway, |status| {
        input_state(status, "$bob-denied") == Some("refused")
    })
    .await;
    assert!(model.requests().is_empty());

    fixture.push_room_state(
        "!leave:example.org",
        vec![member_state_event("!leave:example.org", alice, "leave")],
        vec![room_event(
            "$left",
            "!leave:example.org",
            alice,
            json!({"msgtype": "m.text", "body": "left"}),
        )],
    );
    wait_status(&gateway, |status| {
        status["verification"]["matrix-auth"]["last_refusal"] == "sender_not_joined"
    })
    .await;
    assert!(model.requests().is_empty());

    fixture.push_timeline(
        "!joined:example.org",
        vec![text_event(
            "$invited-hello",
            "!joined:example.org",
            alice,
            "invited hello",
        )],
    );
    wait_requests(&model, 1).await;
    wait_sends(&fixture, 1).await;
    assert_eq!(fixture.visible_events()[0].room_id, "!joined:example.org");

    fixture.push_send_failure(SendFailure::ServerError);
    fixture.push_timeline(
        "!hold:example.org",
        vec![text_event("$hold", "!hold:example.org", alice, "retry")],
    );
    wait_requests(&model, 2).await;
    tokio::time::timeout(Duration::from_secs(20), async {
        while fixture.send_attempts() == 0 {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("first send attempt");
    fixture.set_member("!hold:example.org", &bot, "leave");
    wait_status(&gateway, |status| {
        status["verification"]["matrix-auth"]["last_refusal"] == "bot_not_joined"
    })
    .await;
    assert_eq!(fixture.visible_events().len(), 1);
    gateway.shutdown().await.unwrap();
}

#[tokio::test]
async fn outbound_encrypted_media_uploads_ciphertext_and_decrypts_to_artifact() {
    let root = tempfile::tempdir().unwrap();
    let fixture = Fixture::start().await;
    let bot = fixture.user_id.clone();
    let alice = "@alice:example.org";
    let room = "!media-enc:example.org";
    fixture.add_room(room, true, true, &[(&bot, "join"), (alice, "join")]);
    fixture.add_device(alice, "ALICEDEV", true);
    let access = json!({
        "users": [alice],
        "direct_tools": true,
        "scope": {"direct": {"turn": {"approval": "off"}}}
    });
    let (model, gateway, _) = start_ready(root.path(), &fixture, "matrix-media", access).await;

    let content = fixture.encrypt_content_from(
        room,
        alice,
        "ALICEDEV",
        &json!({"msgtype": "m.text", "body": "write artifact"}),
    );
    fixture.push_timeline(
        room,
        vec![fixture.encrypted_event("$artifact", room, alice, "ALICEDEV", content)],
    );
    wait_requests(&model, 2).await;
    wait_sends(&fixture, 2).await;
    wait_status(&gateway, |status| {
        input_state(status, "$artifact") == Some("done")
    })
    .await;
    let sends = fixture.visible_events();
    assert_eq!(sends.len(), 2);
    assert!(
        sends
            .iter()
            .all(|event| event.event_type == "m.room.encrypted")
    );
    let mut file_event = None;
    let mut text_body = None;
    for sent in &sends {
        let raw = sent.content.to_string();
        assert!(!raw.contains("result.txt"));
        assert!(!raw.contains("scoped artifact"));
        let inner = fixture.decrypt_sent(sent);
        if inner["msgtype"] == "m.file" {
            file_event = Some(inner);
        } else {
            text_body = inner["body"].as_str().map(str::to_owned);
        }
    }
    assert_eq!(text_body.as_deref(), Some("saved"));
    let inner = file_event.expect("encrypted file event");
    assert_eq!(inner["body"], "result.txt");
    let file = &inner["file"];
    let plaintext = fixture
        .decrypt_uploaded_media(file)
        .expect("encrypted upload decrypts");
    assert_eq!(plaintext, b"scoped artifact");
    let uploads = fixture.uploads();
    assert_eq!(uploads.len(), 1);
    assert_eq!(uploads[0].0, "result.txt");
    assert_eq!(uploads[0].1, "application/octet-stream");
    assert!(uploads[0].2 > b"scoped artifact".len());
    gateway.shutdown().await.unwrap();
}

#[tokio::test]
async fn outbound_plaintext_media_uploads_original_bytes() {
    let root = tempfile::tempdir().unwrap();
    let fixture = Fixture::start().await;
    let bot = fixture.user_id.clone();
    let alice = "@alice:example.org";
    let room = "!media-plain:example.org";
    fixture.add_room(room, false, true, &[(&bot, "join"), (alice, "join")]);
    let access = json!({
        "users": [alice],
        "direct_tools": true,
        "scope": {"direct": {"turn": {"approval": "off"}}}
    });
    let (model, gateway, _) = start_ready(root.path(), &fixture, "matrix-media", access).await;

    fixture.push_timeline(
        room,
        vec![text_event("$artifact", room, alice, "write artifact")],
    );
    wait_requests(&model, 2).await;
    wait_sends(&fixture, 2).await;
    let sends = fixture.visible_events();
    assert_eq!(sends.len(), 2);
    assert_eq!(sends[0].event_type, "m.room.message");
    assert_eq!(sends[0].content["msgtype"], "m.text");
    assert_eq!(sends[0].content["body"], "saved");
    let file = sends
        .iter()
        .find(|event| event.content["msgtype"] == "m.file")
        .unwrap();
    assert_eq!(file.content["body"], "result.txt");
    let url = file.content["url"].as_str().unwrap();
    let (content_type, bytes) = fixture.media_bytes(url).unwrap();
    assert_eq!(bytes, b"scoped artifact");
    assert_eq!(content_type, "text/plain");
    assert_eq!(fixture.uploads().len(), 1);
    gateway.shutdown().await.unwrap();
}

#[tokio::test]
async fn power_levels_block_senders_and_bot_without_send_permission() {
    let root = tempfile::tempdir().unwrap();
    let fixture = Fixture::start().await;
    let bot = fixture.user_id.clone();
    let alice = "@alice:example.org";
    let sender_room = "!sender-power:example.org";
    let bot_room = "!bot-power:example.org";
    fixture.add_room(
        sender_room,
        false,
        false,
        &[(&bot, "join"), (alice, "join")],
    );
    fixture.add_room(bot_room, false, false, &[(&bot, "join"), (alice, "join")]);
    fixture.set_power(
        sender_room,
        json!({
            "users": {&bot: 100, alice: 0},
            "events": {"m.room.message": 50},
            "events_default": 0,
            "users_default": 0
        }),
    );
    fixture.set_power(
        bot_room,
        json!({
            "users": {&bot: 0, alice: 100},
            "events": {"m.room.message": 50},
            "events_default": 0,
            "users_default": 0
        }),
    );
    let access = json!({"users": [alice], "direct_tools": true});
    let (model, gateway, _) = start_ready(root.path(), &fixture, "matrix-power", access).await;

    fixture.push_timeline(
        sender_room,
        vec![text_event("$no-power", sender_room, alice, "not allowed")],
    );
    wait_status(&gateway, |status| {
        status["verification"]["matrix-power"]["last_refusal"] == "sender_power_insufficient"
    })
    .await;
    assert!(model.requests().is_empty());

    fixture.push_timeline(
        bot_room,
        vec![text_event(
            "$bot-no-power",
            bot_room,
            alice,
            "bot cannot reply",
        )],
    );
    wait_status(&gateway, |status| {
        status["verification"]["matrix-power"]["last_refusal"] == "bot_power_insufficient"
    })
    .await;
    assert!(model.requests().is_empty());
    assert!(fixture.sends().is_empty());
    gateway.shutdown().await.unwrap();
}

#[tokio::test]
async fn suppresses_self_redacted_replacements_reactions_notices_and_ignored_actors() {
    let root = tempfile::tempdir().unwrap();
    let fixture = Fixture::start().await;
    let bot = fixture.user_id.clone();
    let alice = "@alice:example.org";
    let bridge = "@bridge:example.org";
    let room = "!noise:example.org";
    fixture.add_room(
        room,
        false,
        true,
        &[(&bot, "join"), (alice, "join"), (bridge, "join")],
    );
    let access = json!({"users": [alice], "direct_tools": true});
    let mut config = settings(&fixture, access);
    config["ignored_users"] = json!([bridge]);
    install_matrix_package(root.path());
    let model = model().await;
    let gateway = model.gateway(root.path(), vec![]).await;
    configure(&gateway, "matrix-noise", config).await;
    enroll(&gateway, "matrix-noise", &fixture.access_token)
        .await
        .unwrap();
    wait_ready(&gateway, "matrix-noise").await;

    let mut redacted = text_event("$redacted", room, alice, "redacted");
    redacted["unsigned"] = json!({"redacted_because": {"type": "m.room.redaction"}});
    let mut batch = Batch::default();
    batch.join.insert(
        room.into(),
        json!({"timeline": {"events": [
            text_event("$self", room, &bot, "self"),
            redacted,
            room_event("$replace", room, alice, json!({
                "msgtype": "m.text", "body": "* edited",
                "m.relates_to": {"rel_type": "m.replace", "event_id": "$earlier"}
            })),
            room_event("$reaction", room, alice, json!({
                "msgtype": "m.text", "body": "👍",
                "m.relates_to": {"rel_type": "m.annotation", "event_id": "$earlier", "key": "👍"}
            })),
            room_event("$notice", room, alice, json!({"msgtype": "m.notice", "body": "notice"})),
            text_event("$ignored", room, bridge, "bridge echo"),
            text_event("$empty", room, alice, "   "),
            text_event("$alive", room, alice, "real message")
        ], "limited": false}}),
    );
    fixture.push_batch(batch);
    wait_requests(&model, 1).await;
    wait_sends(&fixture, 1).await;
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert_eq!(model.requests().len(), 1);
    assert_eq!(fixture.visible_events().len(), 1);
    assert_eq!(
        fixture.decrypt_sent(&fixture.visible_events()[0])["body"],
        "answer real message"
    );
    gateway.shutdown().await.unwrap();
}

#[tokio::test]
async fn strict_thread_mentions_require_a_mention_even_after_participation() {
    let root = tempfile::tempdir().unwrap();
    let fixture = Fixture::start().await;
    let bot = fixture.user_id.clone();
    let alice = "@alice:example.org";
    let room = "!threads:example.org";
    fixture.add_room(room, false, false, &[(&bot, "join"), (alice, "join")]);
    let access = json!({
        "users": [alice],
        "direct_tools": true,
        "rooms": {room: {"mention_required": true, "per_participant": true}}
    });
    let mut config = settings(&fixture, access);
    config["thread_mention_required"] = json!(true);
    install_matrix_package(root.path());
    let model = model().await;
    let gateway = model.gateway(root.path(), vec![]).await;
    configure(&gateway, "matrix-strict", config).await;
    enroll(&gateway, "matrix-strict", &fixture.access_token)
        .await
        .unwrap();
    wait_ready(&gateway, "matrix-strict").await;

    fixture.push_timeline(
        room,
        vec![room_event(
            "$t1",
            room,
            alice,
            json!({
                "msgtype": "m.text", "body": "first",
                "m.mentions": {"user_ids": [&bot]},
                "m.relates_to": {"rel_type": "m.thread", "event_id": "$root"}
            }),
        )],
    );
    wait_requests(&model, 1).await;
    wait_sends(&fixture, 1).await;
    fixture.push_timeline(
        room,
        vec![room_event(
            "$t2",
            room,
            alice,
            json!({
                "msgtype": "m.text", "body": "follow up",
                "m.relates_to": {"rel_type": "m.thread", "event_id": "$root"}
            }),
        )],
    );
    wait_status(&gateway, |status| {
        input_state(status, "$t2") == Some("refused")
    })
    .await;
    assert_eq!(model.requests().len(), 1);
    assert_eq!(fixture.visible_events().len(), 1);
    gateway.shutdown().await.unwrap();
}

#[tokio::test]
async fn participated_thread_continues_and_direct_auto_thread_uses_the_event_root() {
    let root = tempfile::tempdir().unwrap();
    let fixture = Fixture::start().await;
    let bot = fixture.user_id.clone();
    let alice = "@alice:example.org";
    let room = "!threads:example.org";
    let dm = "!auto-dm:example.org";
    fixture.add_room(room, false, false, &[(&bot, "join"), (alice, "join")]);
    fixture.add_room(dm, false, true, &[(&bot, "join"), (alice, "join")]);
    let access = json!({
        "users": [alice],
        "direct_tools": true,
        "rooms": {room: {"mention_required": true, "per_participant": true}}
    });
    let mut config = settings(&fixture, access);
    config["auto_thread_direct"] = json!(true);
    install_matrix_package(root.path());
    let model = model().await;
    let gateway = model.gateway(root.path(), vec![]).await;
    configure(&gateway, "matrix-continue", config).await;
    enroll(&gateway, "matrix-continue", &fixture.access_token)
        .await
        .unwrap();
    wait_ready(&gateway, "matrix-continue").await;

    fixture.push_timeline(
        room,
        vec![room_event(
            "$c1",
            room,
            alice,
            json!({
                "msgtype": "m.text", "body": "first",
                "m.mentions": {"user_ids": [&bot]},
                "m.relates_to": {"rel_type": "m.thread", "event_id": "$root"}
            }),
        )],
    );
    wait_requests(&model, 1).await;
    wait_sends(&fixture, 1).await;
    fixture.push_timeline(
        room,
        vec![room_event(
            "$c2",
            room,
            alice,
            json!({
                "msgtype": "m.text", "body": "follow up",
                "m.relates_to": {"rel_type": "m.thread", "event_id": "$root"}
            }),
        )],
    );
    wait_requests(&model, 2).await;
    wait_sends(&fixture, 2).await;

    fixture.push_timeline(dm, vec![text_event("$auto", dm, alice, "auto thread")]);
    wait_requests(&model, 3).await;
    wait_sends(&fixture, 3).await;
    let auto = fixture
        .visible_events()
        .into_iter()
        .find(|event| event.room_id == dm)
        .unwrap();
    let content = fixture.decrypt_sent(&auto);
    assert_eq!(content["m.relates_to"]["rel_type"], "m.thread");
    assert_eq!(content["m.relates_to"]["event_id"], "$auto");
    assert_eq!(
        content["m.relates_to"]["m.in_reply_to"]["event_id"],
        "$auto"
    );
    gateway.shutdown().await.unwrap();
}
