use super::routing::wait_requests;
use super::*;
use axum::http::StatusCode;
use fixture::SendFailure;

async fn send_trigger(
    fixture: &Fixture,
    model: &Model,
    room: &str,
    event_id: &str,
    text: &str,
    request_count: usize,
) {
    fixture.push_timeline(
        room,
        vec![text_event(event_id, room, "@alice:example.org", text)],
    );
    wait_requests(model, request_count).await;
}

#[tokio::test]
async fn status_error_maps_unknown_errcodes_and_retry_buckets() {
    let root = tempfile::tempdir().unwrap();
    let fixture = Fixture::start().await;
    let bot = fixture.user_id.clone();
    let alice = "@alice:example.org";
    let room = "!status:example.org";
    fixture.add_room(room, false, true, &[(&bot, "join"), (alice, "join")]);
    let access = json!({"users": [alice], "direct_tools": true});
    let (model, gateway, _) = start_ready(root.path(), &fixture, "matrix-status", access).await;

    // A bare 404 (no Matrix errcode) is still a NotFound, which carries the
    // send_forbidden refusal; other error kinds do not.
    fixture.push_send_failure(SendFailure::Status(StatusCode::NOT_FOUND, "M_UNKNOWN"));
    send_trigger(&fixture, &model, room, "$nf", "not found", 1).await;
    wait_status(&gateway, |status| {
        status["verification"]["matrix-status"]["last_refusal"] == "send_forbidden"
    })
    .await;
    assert_eq!(fixture.visible_events().len(), 0);

    // A bare 429 is rate limiting even without the M_LIMIT_EXCEEDED errcode:
    // the send retries instead of refusing.
    fixture.push_send_failure(SendFailure::Status(
        StatusCode::TOO_MANY_REQUESTS,
        "M_UNKNOWN",
    ));
    send_trigger(&fixture, &model, room, "$limited", "limited", 2).await;
    wait_sends(&fixture, 1).await;
    wait_status(&gateway, |status| {
        status["deliveries"]
            .as_array()
            .is_some_and(|rows| rows.iter().any(|row| row["state"] == "sent"))
    })
    .await;

    // Server errors carrying Matrix errcodes map by code, not by status.
    for (id, code) in [("$sf", "M_FORBIDDEN"), ("$snf", "M_NOT_FOUND")] {
        fixture.push_send_failure(SendFailure::Status(StatusCode::INTERNAL_SERVER_ERROR, code));
        send_trigger(
            &fixture,
            &model,
            room,
            id,
            "coded",
            model.requests().len() + 1,
        )
        .await;
        wait_status(&gateway, |status| {
            status["verification"]["matrix-status"]["last_refusal"] == "send_forbidden"
        })
        .await;
    }
    assert_eq!(fixture.visible_events().len(), 1);

    // A plain 5xx is a short retry, not the long provider bucket the
    // M_LIMIT_EXCEEDED arm would impose.
    fixture.push_send_failure(SendFailure::Status(
        StatusCode::INTERNAL_SERVER_ERROR,
        "M_UNKNOWN",
    ));
    send_trigger(
        &fixture,
        &model,
        room,
        "$plain5xx",
        "server error",
        model.requests().len() + 1,
    )
    .await;
    wait_sends(&fixture, 2).await;

    // An unclassified status is a permanent rejection, never a retry.
    fixture.push_send_failure(SendFailure::Status(StatusCode::IM_A_TEAPOT, "M_UNKNOWN"));
    let attempts = fixture.send_attempts() + 1;
    send_trigger(
        &fixture,
        &model,
        room,
        "$teapot",
        "teapot",
        model.requests().len() + 1,
    )
    .await;
    tokio::time::timeout(Duration::from_secs(10), async {
        while fixture.send_attempts() < attempts {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("teapot send attempt");
    tokio::time::sleep(Duration::from_millis(1200)).await;
    assert_eq!(fixture.send_attempts(), attempts);
    assert_eq!(fixture.visible_events().len(), 2);
    gateway.shutdown().await.unwrap();
}

#[tokio::test]
async fn sync_failures_back_off_and_recover() {
    let root = tempfile::tempdir().unwrap();
    let fixture = Fixture::start().await;
    let bot = fixture.user_id.clone();
    let alice = "@alice:example.org";
    let room = "!synce:example.org";
    fixture.add_room(room, false, true, &[(&bot, "join"), (alice, "join")]);
    let access = json!({"users": [alice], "direct_tools": true});
    let (model, gateway, _) = start_ready(root.path(), &fixture, "matrix-syncerr", access).await;

    // Both the invalid-payload arm and the generic-error arm sleep and retry.
    fixture.push_sync_failure(StatusCode::BAD_REQUEST, "M_UNKNOWN");
    fixture.push_sync_failure(StatusCode::INTERNAL_SERVER_ERROR, "M_UNKNOWN");
    fixture.push_timeline(
        room,
        vec![text_event("$after", room, alice, "after errors")],
    );
    wait_requests(&model, 1).await;
    wait_sends(&fixture, 1).await;
    wait_status(&gateway, |status| {
        input_state(status, "$after") == Some("done")
    })
    .await;

    // A persistent invalid response keeps backing off instead of spinning or
    // stopping: polls keep arriving, but only at the doubling cadence.
    let before = fixture.sync_sinces().len();
    for _ in 0..8 {
        fixture.push_sync_failure(StatusCode::BAD_REQUEST, "M_UNKNOWN");
    }
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let total = fixture.sync_sinces().len() - before;
    assert!(
        (2..=10).contains(&total),
        "invalid syncs should retry at the backoff cadence, saw {total}"
    );
    gateway.shutdown().await.unwrap();

    // The generic-error arm backs off the same way.
    let gateway = model.gateway(root.path(), vec![]).await;
    wait_ready(&gateway, "matrix-syncerr").await;
    let before = fixture.sync_sinces().len();
    for _ in 0..8 {
        fixture.push_sync_failure(StatusCode::INTERNAL_SERVER_ERROR, "M_UNKNOWN");
    }
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let total = fixture.sync_sinces().len() - before;
    assert!(
        (2..=10).contains(&total),
        "generic sync failures should retry at the backoff cadence, saw {total}"
    );
    gateway.shutdown().await.unwrap();

    // Rate limiting backs off at retry_after (1s default) and keeps polling.
    let gateway = model.gateway(root.path(), vec![]).await;
    wait_ready(&gateway, "matrix-syncerr").await;
    let before = fixture.sync_sinces().len();
    for _ in 0..8 {
        fixture.push_sync_failure(StatusCode::TOO_MANY_REQUESTS, "M_LIMIT_EXCEEDED");
    }
    tokio::time::sleep(Duration::from_millis(2500)).await;
    let total = fixture.sync_sinces().len() - before;
    assert!(
        (2..=10).contains(&total),
        "rate-limited syncs should retry at retry_after, saw {total}"
    );
    gateway.shutdown().await.unwrap();
}

#[tokio::test]
async fn sync_status_errors_map_before_errcodes() {
    let root = tempfile::tempdir().unwrap();
    let fixture = Fixture::start().await;
    let bot = fixture.user_id.clone();
    let alice = "@alice:example.org";
    let room = "!statuses:example.org";
    fixture.add_room(room, false, true, &[(&bot, "join"), (alice, "join")]);
    let access = json!({"users": [alice], "direct_tools": true});
    let (_model, gateway, _) = start_ready(root.path(), &fixture, "matrix-statuses", access).await;

    // A bare 403 is Forbidden, not Invalid: the sync retries without ever
    // raising the invalid_sync refusal and the connection recovers.
    fixture.push_sync_failure(StatusCode::FORBIDDEN, "M_UNKNOWN");
    wait_status(&gateway, |status| {
        status["verification"]["matrix-statuses"]["ready"] == false
    })
    .await;
    wait_ready(&gateway, "matrix-statuses").await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    let status = gateway.messaging_status().await.unwrap();
    assert_eq!(
        status["verification"]["matrix-statuses"]["last_refusal"],
        Value::Null
    );

    // M_LIMIT_EXCEEDED maps by errcode even on an unclassified status: the
    // sync retries instead of refusing.
    fixture.push_sync_failure(StatusCode::IM_A_TEAPOT, "M_LIMIT_EXCEEDED");
    wait_status(&gateway, |status| {
        status["verification"]["matrix-statuses"]["ready"] == false
    })
    .await;
    wait_ready(&gateway, "matrix-statuses").await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    let status = gateway.messaging_status().await.unwrap();
    assert_eq!(
        status["verification"]["matrix-statuses"]["last_refusal"],
        Value::Null
    );

    // A 400 carrying a Matrix errcode still maps by status: the
    // BAD_REQUEST arm runs before the errcode guards, so it is Invalid,
    // not Forbidden, and the invalid_sync refusal is raised.
    fixture.push_sync_failure(StatusCode::BAD_REQUEST, "M_FORBIDDEN");
    wait_status(&gateway, |status| {
        status["verification"]["matrix-statuses"]["last_refusal"] == "invalid_sync"
    })
    .await;
    wait_ready(&gateway, "matrix-statuses").await;
    gateway.shutdown().await.unwrap();
}

#[tokio::test]
async fn credential_status_errors_stop_the_connection() {
    let root = tempfile::tempdir().unwrap();
    let fixture = Fixture::start().await;
    let bot = fixture.user_id.clone();
    let alice = "@alice:example.org";
    let room = "!creds:example.org";
    fixture.add_room(room, false, true, &[(&bot, "join"), (alice, "join")]);
    let access = json!({"users": [alice], "direct_tools": true});
    let (model, gateway, _) = start_ready(root.path(), &fixture, "matrix-creds", access).await;

    // A bare 401 is Credentials: the connection refuses and stops instead of
    // retrying as a generic failure.
    fixture.push_sync_failure(StatusCode::UNAUTHORIZED, "M_UNKNOWN");
    wait_status(&gateway, |status| {
        status["verification"]["matrix-creds"]["last_refusal"] == "credentials"
            && status["connections"]
                .as_array()
                .is_some_and(|rows| rows.iter().any(|row| row["health"] == "credentials"))
    })
    .await;
    gateway.shutdown().await.unwrap();

    // M_UNKNOWN_TOKEN maps by errcode on a 5xx too: credentials, not the
    // generic retryable bucket.
    let gateway = model.gateway(root.path(), vec![]).await;
    fixture.push_sync_failure(StatusCode::INTERNAL_SERVER_ERROR, "M_UNKNOWN_TOKEN");
    wait_status(&gateway, |status| {
        status["verification"]["matrix-creds"]["last_refusal"] == "credentials"
            && status["connections"]
                .as_array()
                .is_some_and(|rows| rows.iter().any(|row| row["health"] == "credentials"))
    })
    .await;
    gateway.shutdown().await.unwrap();
}

#[tokio::test]
async fn malformed_sync_tokens_are_rejected_and_validated() {
    let root = tempfile::tempdir().unwrap();
    let fixture = Fixture::start().await;
    let bot = fixture.user_id.clone();
    let alice = "@alice:example.org";
    let room = "!tokens:example.org";
    fixture.add_room(room, false, true, &[(&bot, "join"), (alice, "join")]);
    let access = json!({"users": [alice], "direct_tools": true});
    let (model, gateway, _) = start_ready(root.path(), &fixture, "matrix-tokens", access).await;

    // An empty continuation token is invalid; the connection refuses and
    // keeps polling rather than committing it.
    fixture.push_custom_batch(
        json!({"next_batch": "", "rooms": {"join": {}, "invite": {}, "leave": {}}}),
    );
    wait_status(&gateway, |status| {
        status["verification"]["matrix-tokens"]["last_refusal"] == "invalid_sync"
    })
    .await;

    fixture.push_custom_batch(
        json!({"next_batch": "s_ok", "rooms": {"join": {}, "invite": {}, "leave": {}}}),
    );
    wait_ready(&gateway, "matrix-tokens").await;

    // A NUL-containing token is also rejected.
    fixture.push_custom_batch(
        json!({"next_batch": "s\0bad", "rooms": {"join": {}, "invite": {}, "leave": {}}}),
    );
    fixture.push_custom_batch(
        json!({"next_batch": "s_good", "rooms": {"join": {}, "invite": {}, "leave": {}}}),
    );
    wait_ready(&gateway, "matrix-tokens").await;

    // An oversized continuation token is rejected too.
    fixture.push_custom_batch(
        json!({"next_batch": "x".repeat(70_000), "rooms": {"join": {}, "invite": {}, "leave": {}}}),
    );
    wait_status(&gateway, |status| {
        status["verification"]["matrix-tokens"]["last_refusal"] == "invalid_sync"
    })
    .await;
    fixture.push_custom_batch(
        json!({"next_batch": "s_fine", "rooms": {"join": {}, "invite": {}, "leave": {}}}),
    );
    wait_ready(&gateway, "matrix-tokens").await;

    // A long but in-bounds token still commits.
    fixture.push_custom_batch(
        json!({"next_batch": "s".repeat(2_000), "rooms": {"join": {}, "invite": {}, "leave": {}}}),
    );
    fixture.push_timeline(room, vec![text_event("$post", room, alice, "post token")]);
    wait_requests(&model, 1).await;
    wait_sends(&fixture, 1).await;

    // A token at the exact 64KiB boundary is in bounds: it commits and polling
    // stalls behind it (the oversized `since` query never reaches the
    // homeserver). A stricter guard would reject it and spin on the old token.
    let before = fixture.sync_sinces().len();
    fixture.push_custom_batch(
        json!({"next_batch": "b".repeat(65_536), "rooms": {"join": {}, "invite": {}, "leave": {}}}),
    );
    tokio::time::sleep(Duration::from_millis(600)).await;
    let polls = fixture.sync_sinces().len() - before;
    assert!(
        polls <= 4,
        "a committed boundary token stalls polling, saw {polls} polls"
    );
    gateway.shutdown().await.unwrap();
}

#[tokio::test]
async fn transient_join_and_commit_failures_retry() {
    let root = tempfile::tempdir().unwrap();
    let fixture = Fixture::start().await;
    let alice = "@alice:example.org";
    let access = json!({"users": [alice], "direct_tools": true});
    let (model, gateway, _) = start_ready(root.path(), &fixture, "matrix-join", access).await;

    // A retriable join failure backs off and retries in-process.
    fixture.push_join_failure(StatusCode::INTERNAL_SERVER_ERROR, "M_UNKNOWN");
    fixture.push_invite("!invited:example.org", alice, false);
    let joins = tokio::time::timeout(Duration::from_secs(20), async {
        while fixture.joins().is_empty() {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await;
    assert!(joins.is_ok(), "join should retry after a 5xx failure");
    wait_ready(&gateway, "matrix-join").await;
    gateway.shutdown().await.unwrap();

    // A staged batch whose commit hits the same failure retries through the
    // recover path after a restart.
    fixture.set_stage_only(true);
    let gateway = model.gateway(root.path(), vec![]).await;
    fixture.push_invite("!invited2:example.org", alice, false);
    wait_status(&gateway, |status| {
        status["verification"]["matrix-join"]["sync"]["staged_batches"] == 1
            && status["verification"]["matrix-join"]["ready"] == false
    })
    .await;
    gateway.shutdown().await.unwrap();

    fixture.set_stage_only(false);
    fixture.push_join_failure(StatusCode::INTERNAL_SERVER_ERROR, "M_UNKNOWN");
    let gateway = model.gateway(root.path(), vec![]).await;
    wait_ready(&gateway, "matrix-join").await;
    let joins = tokio::time::timeout(Duration::from_secs(20), async {
        while fixture.joins().len() < 2 {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await;
    assert!(
        joins.is_ok(),
        "recover should retry the staged invite's join"
    );
    gateway.shutdown().await.unwrap();
}

#[tokio::test]
async fn recover_failures_back_off_inside_the_loop() {
    let root = tempfile::tempdir().unwrap();
    let fixture = Fixture::start().await;
    let alice = "@alice:example.org";
    let access = json!({"users": [alice], "direct_tools": true});
    let (model, gateway, _) = start_ready(root.path(), &fixture, "matrix-recover", access).await;
    gateway.shutdown().await.unwrap();

    fixture.set_stage_only(true);
    let gateway = model.gateway(root.path(), vec![]).await;
    fixture.push_invite("!invited:example.org", alice, false);
    wait_status(&gateway, |status| {
        status["verification"]["matrix-recover"]["sync"]["staged_batches"] == 1
    })
    .await;
    gateway.shutdown().await.unwrap();

    // With the invite staged, recover() keeps hitting the failing join and
    // takes the in-loop backoff arm: retries continue at a doubling cadence
    // without the drive ever exiting, so health stays connecting and never
    // flaps to backoff or stopped.
    fixture.set_stage_only(false);
    for _ in 0..60 {
        fixture.push_join_failure(StatusCode::INTERNAL_SERVER_ERROR, "M_UNKNOWN");
    }
    let gateway = model.gateway(root.path(), vec![]).await;
    let retries = tokio::time::timeout(Duration::from_secs(20), async {
        while fixture.join_attempts() < 3 {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await;
    assert!(
        retries.is_ok(),
        "recover should keep retrying the failed join"
    );
    tokio::time::sleep(Duration::from_secs(1)).await;
    let attempts = fixture.join_attempts();
    assert!(
        attempts <= 8,
        "recover backoff should double between retries, saw {attempts}"
    );
    for _ in 0..5 {
        let status = gateway.messaging_status().await.unwrap();
        let health = status["connections"]
            .as_array()
            .and_then(|rows| rows.first())
            .map(|row| row["health"].clone());
        assert!(
            !matches!(health, Some(Value::String(ref h)) if h == "backoff" || h == "stopped"),
            "recover failures must not exit the drive loop: {health:?}"
        );
        tokio::time::sleep(Duration::from_millis(150)).await;
    }
    gateway.shutdown().await.unwrap();
}

#[tokio::test]
async fn backfill_stops_after_eight_pages() {
    let root = tempfile::tempdir().unwrap();
    let fixture = Fixture::start().await;
    let bot = fixture.user_id.clone();
    let alice = "@alice:example.org";
    let room = "!paged:example.org";
    fixture.add_room(room, false, true, &[(&bot, "join"), (alice, "join")]);
    fixture.set_baseline_timeline(room, vec![text_event("$base", room, alice, "base")]);
    for page in 1..=10 {
        let next = (page < 10).then(|| format!("p{}", page + 1));
        fixture.set_backfill(
            room,
            &format!("p{page}"),
            vec![text_event(
                &format!("$b{page}"),
                room,
                alice,
                &format!("backfill {page}"),
            )],
            next.as_deref(),
        );
    }
    let access = json!({"users": [alice], "direct_tools": true});
    let (model, gateway, _) = start_ready(root.path(), &fixture, "matrix-paged", access).await;

    fixture.push_limited(room, vec![text_event("$new", room, alice, "newest")], "p1");
    wait_requests(&model, 9).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(fixture.messages_calls(), 8);
    assert_eq!(model.requests().len(), 9);
    gateway.shutdown().await.unwrap();
}

#[tokio::test]
async fn limited_timeline_without_anchor_marks_gap_without_backfill() {
    let root = tempfile::tempdir().unwrap();
    let fixture = Fixture::start().await;
    let bot = fixture.user_id.clone();
    let alice = "@alice:example.org";
    let room = "!noanchor:example.org";
    fixture.add_room(room, false, true, &[(&bot, "join"), (alice, "join")]);
    fixture.set_backfill(
        room,
        "pb",
        vec![text_event("$old", room, alice, "old")],
        Some("end"),
    );
    let access = json!({"users": [alice], "direct_tools": true});
    let (model, gateway, _) = start_ready(root.path(), &fixture, "matrix-noanchor", access).await;

    fixture.push_limited(room, vec![text_event("$new", room, alice, "newest")], "pb");
    wait_requests(&model, 1).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(fixture.messages_calls(), 0);
    assert_eq!(model.requests().len(), 1);
    gateway.shutdown().await.unwrap();
}

#[tokio::test]
async fn malformed_event_ids_are_skipped() {
    let root = tempfile::tempdir().unwrap();
    let fixture = Fixture::start().await;
    let bot = fixture.user_id.clone();
    let alice = "@alice:example.org";
    let room = "!badid:example.org";
    fixture.add_room(room, false, true, &[(&bot, "join"), (alice, "join")]);
    let access = json!({"users": [alice], "direct_tools": true});
    let (model, gateway, _) = start_ready(root.path(), &fixture, "matrix-badid", access).await;

    fixture.push_timeline(
        room,
        vec![
            json!({
                "event_id": "not-an-id",
                "type": "m.room.message",
                "sender": alice,
                "room_id": room,
                "origin_server_ts": 1_767_000_000_000_i64,
                "content": {"msgtype": "m.text", "body": "bad id"},
            }),
            text_event("$good", room, alice, "good"),
        ],
    );
    wait_requests(&model, 1).await;
    wait_sends(&fixture, 1).await;
    let status = wait_status(&gateway, |status| {
        input_state(status, "$good") == Some("done")
    })
    .await;
    assert_eq!(model.requests().len(), 1);
    assert_eq!(
        status["verification"]["matrix-badid"]["last_refusal"],
        Value::Null
    );
    gateway.shutdown().await.unwrap();
}

#[tokio::test]
async fn unjoined_rooms_still_track_seen_events() {
    let root = tempfile::tempdir().unwrap();
    let fixture = Fixture::start().await;
    let bot = fixture.user_id.clone();
    let alice = "@alice:example.org";
    let room = "!unjoined:example.org";
    fixture.add_room(room, false, true, &[(&bot, "invite"), (alice, "join")]);
    let access = json!({"users": [alice], "direct_tools": true});
    let (model, gateway, _) = start_ready(root.path(), &fixture, "matrix-unjoined", access).await;

    // While the bot is not joined, timeline events are tracked but not
    // processed.
    fixture.push_timeline(room, vec![text_event("$pre", room, alice, "pre join")]);
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert!(model.requests().is_empty());

    // On join, the already-seen event is the dedup boundary: the baseline
    // batch replays $pre without submitting it, and only later events reach
    // the model.
    fixture.set_member(room, &bot, "join");
    fixture.push_room_state(
        room,
        vec![json!({
            "type": "m.room.member",
            "state_key": bot,
            "sender": alice,
            "content": {"membership": "join"},
        })],
        vec![text_event("$pre", room, alice, "pre join")],
    );
    tokio::time::sleep(Duration::from_millis(400)).await;
    fixture.push_timeline(room, vec![text_event("$post", room, alice, "post join")]);
    wait_requests(&model, 1).await;
    wait_sends(&fixture, 1).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(model.requests().len(), 1);
    gateway.shutdown().await.unwrap();
}

#[tokio::test]
async fn invites_for_other_users_are_ignored() {
    let root = tempfile::tempdir().unwrap();
    let fixture = Fixture::start().await;
    let alice = "@alice:example.org";
    let access = json!({"users": [alice], "direct_tools": true});
    let (_model, gateway, _) = start_ready(root.path(), &fixture, "matrix-invite", access).await;

    let mut batch = Batch::default();
    batch.invite.insert(
        "!foreign:example.org".into(),
        json!({
            "invite_state": {"events": [
                {
                    "type": "m.room.member",
                    "state_key": "@carol:example.org",
                    "sender": alice,
                    "content": {"membership": "invite", "is_direct": false}
                }
            ]}
        }),
    );
    fixture.push_batch(batch);
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert!(fixture.joins().is_empty());
    gateway.shutdown().await.unwrap();
}

#[tokio::test]
async fn account_data_marks_rooms_direct() {
    let root = tempfile::tempdir().unwrap();
    let fixture = Fixture::start().await;
    let bot = fixture.user_id.clone();
    let alice = "@alice:example.org";
    let room = "!dmflag:example.org";
    fixture.add_room(room, false, false, &[(&bot, "join"), (alice, "join")]);
    let access = json!({"users": [alice], "direct_tools": true});
    let (model, gateway, _) = start_ready(root.path(), &fixture, "matrix-dmflag", access).await;

    // A non-mention in a plain group room is ignored.
    fixture.push_timeline(room, vec![text_event("$plain", room, alice, "plain")]);
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert!(model.requests().is_empty());

    // After m.direct account data marks the room, the same kind of message
    // routes as a DM.
    let mut batch = Batch::default();
    batch.account_data.push(json!({
        "type": "m.direct",
        "content": {bot: [room]}
    }));
    batch.join.insert(
        room.into(),
        json!({"timeline": {"events": [text_event("$dm", room, alice, "as dm")], "limited": false}}),
    );
    fixture.push_batch(batch);
    wait_requests(&model, 1).await;
    wait_sends(&fixture, 1).await;
    gateway.shutdown().await.unwrap();
}

#[tokio::test]
async fn stored_room_keys_drive_sends_and_self_keys_are_ignored() {
    let root = tempfile::tempdir().unwrap();
    let fixture = Fixture::start().await;
    let bot = fixture.user_id.clone();
    let alice = "@alice:example.org";
    let room = "!keystored:example.org";
    fixture.add_room(room, true, true, &[(&bot, "join"), (alice, "join")]);
    fixture.add_device(alice, "ALICEDEV", true);
    let access = json!({"users": [alice], "direct_tools": true});
    let (model, gateway, _) = start_ready(root.path(), &fixture, "matrix-keys", access).await;

    // A key shared over to-device becomes the outbound session.
    let key = Fixture::random_room_key();
    fixture.push_to_device(vec![fixture.room_key_event(
        room,
        alice,
        "stored-session",
        &key,
    )]);
    let first = fixture.encrypted_event(
        "$first",
        room,
        alice,
        "ALICEDEV",
        fixture.encrypt_content_from(
            room,
            alice,
            "ALICEDEV",
            &json!({"msgtype": "m.text", "body": "one"}),
        ),
    );
    fixture.push_timeline(room, vec![first]);
    wait_requests(&model, 1).await;
    wait_sends(&fixture, 1).await;
    let sent = fixture.visible_events();
    assert_eq!(sent[0].content["session_id"], "stored-session");

    // The bot must never consume its own to-device key event.
    let self_key = Fixture::random_room_key();
    fixture.push_to_device(vec![fixture.room_key_event(
        room,
        &bot,
        "self-session",
        &self_key,
    )]);
    let second = fixture.encrypted_event(
        "$second",
        room,
        alice,
        "ALICEDEV",
        fixture.encrypt_content_from(
            room,
            alice,
            "ALICEDEV",
            &json!({"msgtype": "m.text", "body": "two"}),
        ),
    );
    fixture.push_timeline(room, vec![second]);
    wait_requests(&model, 2).await;
    wait_sends(&fixture, 2).await;
    let sent = fixture.visible_events();
    assert_eq!(sent[1].content["session_id"], "stored-session");
    gateway.shutdown().await.unwrap();
}

#[tokio::test]
async fn device_keys_are_cached_between_encrypted_events() {
    let root = tempfile::tempdir().unwrap();
    let fixture = Fixture::start().await;
    let bot = fixture.user_id.clone();
    let alice = "@alice:example.org";
    let room = "!devicecache:example.org";
    fixture.add_room(room, true, true, &[(&bot, "join"), (alice, "join")]);
    fixture.add_device(alice, "ALICEDEV", true);
    let access = json!({"users": [alice], "direct_tools": true});
    let (model, gateway, _) = start_ready(root.path(), &fixture, "matrix-devices", access).await;
    let baseline = fixture.keys_queries();

    for (id, body) in [("$dev1", "first"), ("$dev2", "second")] {
        let event = fixture.encrypted_event(
            id,
            room,
            alice,
            "ALICEDEV",
            fixture.encrypt_content_from(
                room,
                alice,
                "ALICEDEV",
                &json!({"msgtype": "m.text", "body": body}),
            ),
        );
        fixture.push_timeline(room, vec![event]);
    }
    wait_requests(&model, 2).await;
    wait_sends(&fixture, 2).await;
    assert_eq!(fixture.keys_queries(), baseline + 1);
    gateway.shutdown().await.unwrap();
}

#[tokio::test]
async fn malformed_room_key_sessions_are_dropped() {
    let root = tempfile::tempdir().unwrap();
    let fixture = Fixture::start().await;
    let bot = fixture.user_id.clone();
    let alice = "@alice:example.org";
    let room = "!badkeys:example.org";
    fixture.add_room(room, true, true, &[(&bot, "join"), (alice, "join")]);
    fixture.add_device(alice, "ALICEDEV", true);
    let access = json!({"users": [alice], "direct_tools": true});
    let (model, gateway, _) = start_ready(root.path(), &fixture, "matrix-badkeys", access).await;

    // Keys with malformed session ids or unknown algorithms are dropped
    // before storage, so their encrypted events stay pending on the key.
    for (index, session_id, algorithm) in [
        (
            0,
            "".to_owned(),
            mercury_matrix_protocol::crypto::FIXTURE_ALGORITHM.to_owned(),
        ),
        (
            1,
            "s".repeat(513),
            mercury_matrix_protocol::crypto::FIXTURE_ALGORITHM.to_owned(),
        ),
        (
            2,
            "s\0id".to_owned(),
            mercury_matrix_protocol::crypto::FIXTURE_ALGORITHM.to_owned(),
        ),
        (3, "mystery-session".to_owned(), "m.unsupported".to_owned()),
    ] {
        let key = Fixture::random_room_key();
        let mut event = fixture.room_key_event(room, alice, "ignored", &key);
        event["content"]["session_id"] = json!(session_id);
        event["content"]["algorithm"] = json!(algorithm);
        fixture.push_to_device(vec![event]);
        fixture.push_timeline(
            room,
            vec![fixture.encrypted_event(
                &format!("$bad{index}"),
                room,
                alice,
                "ALICEDEV",
                fixture.encrypt_content_with_key(
                    room,
                    alice,
                    "ALICEDEV",
                    &json!({"msgtype": "m.text", "body": "locked"}),
                    &session_id,
                    &key,
                ),
            )],
        );
    }
    wait_status(&gateway, |status| {
        status["verification"]["matrix-badkeys"]["sync"]["pending"] == 4
    })
    .await;

    // The megolm algorithm label is accepted alongside the fixture one.
    let megolm_key = Fixture::random_room_key();
    let mut megolm = fixture.room_key_event(room, alice, "megolm-session", &megolm_key);
    megolm["content"]["algorithm"] = json!("m.megolm.v1.aes-sha2");
    fixture.push_to_device(vec![megolm]);
    fixture.push_timeline(
        room,
        vec![fixture.encrypted_event(
            "$open",
            room,
            alice,
            "ALICEDEV",
            fixture.encrypt_content_with_key(
                room,
                alice,
                "ALICEDEV",
                &json!({"msgtype": "m.text", "body": "open"}),
                "megolm-session",
                &megolm_key,
            ),
        )],
    );
    wait_requests(&model, 1).await;
    wait_sends(&fixture, 1).await;
    gateway.shutdown().await.unwrap();
}

#[tokio::test]
async fn boundary_text_sizes_and_media_failures_are_reported() {
    let root = tempfile::tempdir().unwrap();
    let fixture = Fixture::start().await;
    let bot = fixture.user_id.clone();
    let alice = "@alice:example.org";
    let room = "!bounds:example.org";
    fixture.add_room(room, false, true, &[(&bot, "join"), (alice, "join")]);
    let access = json!({"users": [alice], "direct_tools": true});
    let (model, gateway, _) = start_ready(root.path(), &fixture, "matrix-bounds", access).await;

    // Text of exactly the intake limit is accepted.
    let body = "x".repeat(256 * 1024);
    fixture.push_timeline(room, vec![text_event("$big", room, alice, &body)]);
    wait_requests(&model, 1).await;
    wait_sends(&fixture, 1).await;

    // A download that 404s is a permanent media failure.
    fixture.push_timeline(
        room,
        vec![room_event(
            "$gone",
            room,
            alice,
            json!({
                "msgtype": "m.file",
                "body": "gone.bin",
                "url": "mxc://example.org/missing-media",
                "info": {"mimetype": "application/octet-stream", "size": 4},
            }),
        )],
    );
    wait_status(&gateway, |status| {
        status["verification"]["matrix-bounds"]["last_refusal"] == "media_forbidden"
    })
    .await;

    // A payload larger than its declared size is an invalid media failure.
    let big = fixture.add_media(&vec![7u8; 64], "application/octet-stream");
    fixture.push_timeline(
        room,
        vec![room_event(
            "$oversized",
            room,
            alice,
            json!({
                "msgtype": "m.file",
                "body": "oversized.bin",
                "url": big,
                "info": {"mimetype": "application/octet-stream", "size": 4},
            }),
        )],
    );
    wait_status(&gateway, |status| {
        status["verification"]["matrix-bounds"]["last_refusal"] == "invalid_media"
    })
    .await;
    gateway.shutdown().await.unwrap();
}

#[tokio::test]
async fn media_without_required_protection_is_refused() {
    let root = tempfile::tempdir().unwrap();
    let fixture = Fixture::start().await;
    let bot = fixture.user_id.clone();
    let alice = "@alice:example.org";
    let room = "!protected:example.org";
    fixture.add_room(room, false, true, &[(&bot, "join"), (alice, "join")]);
    let media = fixture.add_media(b"secret-bytes", "application/octet-stream");
    // The room needs the e2ee proof the unencrypted room cannot provide.
    let access = json!({
        "users": [alice],
        "direct_tools": true,
        "scope": {"direct": {"delivery": {"protection": "matrix_e2ee"}}},
    });
    let (_model, gateway, _) = start_ready(root.path(), &fixture, "matrix-protected", access).await;

    fixture.push_timeline(
        room,
        vec![room_event(
            "$unprotected",
            room,
            alice,
            json!({
                "msgtype": "m.file",
                "body": "secret.bin",
                "url": media,
                "info": {"mimetype": "application/octet-stream", "size": 12},
            }),
        )],
    );
    wait_status(&gateway, |status| {
        status["verification"]["matrix-protected"]["last_refusal"] == "media_protection_unavailable"
    })
    .await;
    gateway.shutdown().await.unwrap();
}
