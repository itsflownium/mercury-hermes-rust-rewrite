use super::*;

#[tokio::test]
async fn removed_dm_and_group_grants_refuse_delivery_before_dispatch() {
    let root = tempfile::tempdir().unwrap();
    let fixture = Fixture::start().await;
    let model = Model::new().await.with_stock_adapter(crate::STOCK_ADAPTER);
    let gateway = model.gateway(root.path(), vec![]).await;
    let settings = settings_for(&fixture, None, &["1", "member-7"], &["2"]);
    enroll(&gateway, &fixture, "simplex-policy", settings).await;

    fixture.emit_item(group_item(
        2,
        "member-7",
        60,
        "steer wait",
        false,
        None,
        None,
    ));
    tokio::time::timeout(Duration::from_secs(10), async {
        while model.requests().is_empty() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    set_policy(
        &gateway,
        "simplex-policy",
        policy_value(&["1", "member-7"], &[]),
    )
    .await;
    model.release_waiting_turn();
    wait_status(&gateway, |status| {
        find_input(status, "-g-2-60").is_some_and(|row| row["state"] == "done")
    })
    .await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(
        fixture.sends().is_empty(),
        "removed group grant must refuse delivery"
    );

    set_policy(&gateway, "simplex-policy", policy_value(&["1"], &[])).await;
    fixture.emit_item(direct_item(1, 61, "steer wait", None, None));
    tokio::time::timeout(Duration::from_secs(10), async {
        while model.requests().len() < 2 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    set_policy(&gateway, "simplex-policy", policy_value(&[], &[])).await;
    model.release_waiting_turn();
    wait_status(&gateway, |status| {
        find_input(status, "-d-1-61").is_some_and(|row| row["state"] == "done")
    })
    .await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(
        fixture.sends().is_empty(),
        "removed DM grant must refuse delivery"
    );
    gateway.shutdown().await.unwrap();
}

fn mono_wav(samples: usize) -> Vec<u8> {
    let data_len = (samples * 2) as u32;
    let mut wav = Vec::with_capacity(44 + samples * 2);
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&(36 + data_len).to_le_bytes());
    wav.extend_from_slice(b"WAVEfmt ");
    wav.extend_from_slice(&16u32.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes()); // PCM
    wav.extend_from_slice(&1u16.to_le_bytes()); // mono
    wav.extend_from_slice(&16_000u32.to_le_bytes());
    wav.extend_from_slice(&32_000u32.to_le_bytes());
    wav.extend_from_slice(&2u16.to_le_bytes());
    wav.extend_from_slice(&16u16.to_le_bytes());
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&data_len.to_le_bytes());
    wav.resize(44 + samples * 2, 0);
    wav
}

struct StubAudio;

impl AudioService for StubAudio {
    fn transcribe<'a>(
        &'a self,
        _profile: &'a Path,
        _wav: &'a [u8],
    ) -> mercury_gateway_core::messaging::AdapterFuture<'a, Result<String, GatewayError>> {
        Box::pin(async { Ok("transcribed voice note".to_owned()) })
    }
}

#[tokio::test]
async fn contact_and_group_events_update_membership_verification_and_gaps() {
    let root = tempfile::tempdir().unwrap();
    let fixture = Fixture::start().await;
    let model = Model::new().await.with_stock_adapter(crate::STOCK_ADAPTER);
    let gateway = model.gateway(root.path(), vec![]).await;
    let settings = settings_for(
        &fixture,
        None,
        &["1", "9", "member-7", "member-8", "member-9"],
        &["2"],
    );
    enroll(&gateway, &fixture, "simplex-events", settings).await;

    // The connect sweep verifies destinations for every admitted contact/group.
    let db = mercury_engine::db::open_current_read_only(root.path())
        .unwrap()
        .unwrap();
    let verified: i64 = db
        .query_row(
            "SELECT count(*) FROM messaging_verified_destinations",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(verified, 2);
    drop(db);

    // A contact request with a non-positive id is ignored entirely.
    let user = fixture.service.lock().unwrap().user.clone();
    fixture.push_raw(json!({
        "type": "contactRequest",
        "user": user,
        "contactRequest": {"contactRequestId": 0}
    }));
    tokio::time::sleep(Duration::from_millis(300)).await;
    let db = mercury_engine::db::open_current_read_only(root.path())
        .unwrap()
        .unwrap();
    let request_events: i64 = db
        .query_row(
            "SELECT count(*) FROM messaging_simplex_events WHERE event_id LIKE '%-cr-%'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(request_events, 0);
    drop(db);

    // A foreign-user contact event reports a gap instead of mutating state.
    fixture.push_contact_event(
        "contactConnected",
        Some(active_user(2, 999, 888, 777)),
        9,
        "mallory",
    );
    wait_status(&gateway, |status| status["connections"][0]["gap"] == true).await;

    // A contact event for an admitted contact records membership and verifies
    // its destination for evidence-free delivery.
    fixture.push_contact_event("contactConnected", None, 9, "mallory");
    let expected_room = serde_json::to_string(&Room {
        kind: RoomKind::Direct,
        chat: "9".to_owned(),
        thread: None,
    })
    .unwrap();
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let db = mercury_engine::db::open_current_read_only(root.path())
                .unwrap()
                .unwrap();
            let rows: i64 = db
                .query_row(
                    "SELECT count(*) FROM messaging_verified_destinations d
                     JOIN messaging_routes r ON r.id = d.route WHERE r.room = ?1",
                    [&expected_room],
                    |row| row.get(0),
                )
                .unwrap();
            drop(db);
            if rows == 1 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("contact event verifies the admitted contact");

    // Group membership events gate delivery: delete then rejoin.
    fixture.emit_item(group_item(2, "member-7", 20, "before", false, None, None));
    wait_sends(&fixture, 1).await;
    fixture.push_group_event("deletedMemberUser", 2, "team");
    tokio::time::sleep(Duration::from_millis(300)).await;
    fixture.emit_item(group_item(
        2,
        "member-7",
        21,
        "while out",
        false,
        None,
        None,
    ));
    wait_status(&gateway, |status| {
        find_input(status, "-g-2-21").is_some_and(|row| row["state"] == "done")
    })
    .await;
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert_eq!(fixture.sends().len(), 1, "unjoined groups refuse delivery");

    fixture.push_group_event("userJoinedGroup", 2, "team");
    tokio::time::sleep(Duration::from_millis(300)).await;
    fixture.emit_item(group_item(2, "member-7", 22, "back in", false, None, None));
    wait_sends(&fixture, 2).await;
    assert_eq!(
        fixture.sends()[1].messages[0]["msgContent"]["text"],
        "answer back in"
    );

    // A group quote names its member author, which must survive hydration.
    fixture.emit_item(group_item(
        2,
        "member-8",
        23,
        "group quote",
        false,
        None,
        Some(json!({
            "itemId": 20,
            "chatDir": {"type": "groupRcv", "groupMember": {"memberId": "member-9"}},
            "content": {"type": "text", "text": "before"}
        })),
    ));
    wait_sends(&fixture, 3).await;
    assert_eq!(fixture.sends()[2].messages[0]["quotedItemId"], 23);
    let request = model.requests().last().cloned().unwrap();
    assert!(has_content(&request, "before"), "{request}");
    // An admitted member author verifies the quote context.
    assert!(!has_content(&request, "\"unverified\":true"), "{request}");
    gateway.shutdown().await.unwrap();
}

#[tokio::test]
async fn restart_resumes_deferred_transfers_and_repairs_full_history_pages() {
    let root = tempfile::tempdir().unwrap();
    let exchange = tempfile::tempdir().unwrap();
    let fixture = Fixture::start().await;
    let model = Model::new().await.with_stock_adapter(crate::STOCK_ADAPTER);
    let gateway = model
        .gateway_with_audio(root.path(), vec![], Some(Arc::new(StubAudio)))
        .await;
    let settings = settings_for(&fixture, Some(exchange.path()), &["1"], &[]);
    enroll(&gateway, &fixture, "simplex-resume", settings).await;

    // A deferred voice transfer stays pending across the restart.
    let wav = mono_wav(320);
    std::fs::write(exchange.path().join("voice.wav"), &wav).unwrap();
    let wav_len = wav.len() as i64;
    fixture.emit_item(direct_item(
        1,
        30,
        "",
        Some(file_info(50, "voice.wav", wav_len, "rcvInvitation", None)),
        None,
    ));
    tokio::time::timeout(Duration::from_secs(10), async {
        while !fixture.receives().contains(&50) {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    fixture.push_descr_ready(direct_item(
        1,
        30,
        "",
        Some(file_info(50, "voice.wav", wav_len, "rcvInvitation", None)),
        None,
    ));
    wait_status(&gateway, |status| {
        status["verification"]["simplex-resume"]["pending_transfers"] == 1
    })
    .await;
    fixture.update_history(direct_item(
        1,
        30,
        "",
        Some(file_info(
            50,
            "voice.wav",
            wav_len,
            "rcvComplete",
            Some("voice.wav"),
        )),
        None,
    ));
    gateway.shutdown().await.unwrap();

    let resumed = model
        .gateway_with_audio(root.path(), vec![], Some(Arc::new(StubAudio)))
        .await;
    // Resume finds the completed item and finishes the voice transcription.
    let done = tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            if model
                .requests()
                .iter()
                .any(|request| has_content(request, "transcribed voice note"))
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await;
    if done.is_err() {
        let db = mercury_engine::db::open_current_read_only(root.path())
            .unwrap()
            .unwrap();
        let rows: Vec<(String, String)> = db
            .prepare("SELECT state, COALESCE(last_error,'') FROM messaging_simplex_transfers")
            .unwrap()
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        let status = resumed.messaging_status().await.unwrap();
        panic!(
            "no transcript: transfers={rows:?} commands={:?} status={status}",
            fixture.commands()
        );
    }
    wait_status(&resumed, |status| {
        status["verification"]["simplex-resume"]["ready"] == true
            && status["verification"]["simplex-resume"]["pending_transfers"] == 0
    })
    .await;

    // Repairs paginate past a full page of unseen history.
    for id in 100..=154 {
        fixture.add_history(direct_item(1, id, &format!("backlog {id}"), None, None));
    }
    fixture.close_socket();
    wait_status(&resumed, |status| {
        status["verification"]["simplex-resume"]["ready"] == true
            && status["input"].as_array().is_some_and(|rows| {
                rows.iter().any(|row| {
                    row["id"]
                        .as_str()
                        .is_some_and(|id| id.ends_with("-d-1-154"))
                        && row["state"] == "done"
                })
            })
    })
    .await;
    wait_status(&resumed, |status| status["connections"][0]["gap"] == false).await;
    let commands = fixture.commands();
    assert!(
        commands.iter().any(|command| command.contains("after=30")),
        "repair resumes from the persisted anchor: {commands:?}"
    );
    // The persisted anchor means the last-one baseline runs once per room at
    // most; a lost read would re-issue it for every repaired item.
    assert_eq!(
        commands
            .iter()
            .filter(|command| command.contains("count=1"))
            .count(),
        1,
        "{commands:?}"
    );
    resumed.shutdown().await.unwrap();
}

#[tokio::test]
async fn file_completion_bounds_offers_stages_zero_sizes_and_cleans_up() {
    let root = tempfile::tempdir().unwrap();
    let exchange = tempfile::tempdir().unwrap();
    let fixture = Fixture::start().await;
    let model = Model::new().await.with_stock_adapter(crate::STOCK_ADAPTER);
    let gateway = model.gateway(root.path(), vec![]).await;
    let mut settings = settings_for(&fixture, Some(exchange.path()), &["1"], &[]);
    settings["max_file_bytes"] = json!(16);
    settings["access"]["scope"] = json!({"direct": {"turn": {"approval": "off"}}});
    enroll(&gateway, &fixture, "simplex-bounds", settings).await;

    // A daemon error on a room's first read reports a gap instead of being
    // mistaken for a successful baseline.
    fixture.set_inaccessible("d:1", true);
    fixture.emit_item(direct_item(1, 39, "unreadable room", None, None));
    wait_status(&gateway, |status| status["connections"][0]["gap"] == true).await;
    fixture.set_inaccessible("d:1", false);
    fixture.close_socket();
    wait_status(&gateway, |status| {
        status["verification"]["simplex-bounds"]["ready"] == true
            && status["input"]
                .as_array()
                .is_some_and(|rows| rows.iter().all(|row| row["state"] == "done"))
    })
    .await;

    // Offers that fail validation never reach the receive pipeline.
    fixture.emit_item(direct_item(
        1,
        40,
        "bad offer",
        Some(file_info(
            60,
            "oversize.bin",
            i64::MAX / 2,
            "rcvInvitation",
            None,
        )),
        None,
    ));
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert!(fixture.receives().is_empty());
    wait_status(&gateway, |status| {
        status["verification"]["simplex-bounds"]["last_transfer_error"] == "transfer_forbidden"
    })
    .await;
    // The refused-offer event itself is still accepted by the model, so no
    // event may be marked refused.
    let db = mercury_engine::db::open_current_read_only(root.path())
        .unwrap()
        .unwrap();
    let refused: i64 = db
        .query_row(
            "SELECT count(*) FROM messaging_simplex_events WHERE state='refused'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(refused, 0);
    drop(db);

    // A completed file whose declared size is zero still stages: the declared
    // size is advisory, the exchange file is authoritative.
    std::fs::write(exchange.path().join("actual.txt"), "real bytes").unwrap();
    fixture.emit_item(direct_item(
        1,
        41,
        "declared zero",
        Some(file_info(
            61,
            "actual.txt",
            0,
            "rcvComplete",
            Some("actual.txt"),
        )),
        None,
    ));
    tokio::time::timeout(Duration::from_secs(10), async {
        while !model
            .requests()
            .iter()
            .any(|request| has_content(request, "real bytes"))
        {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("declared-zero completed file stages");
    wait_status(&gateway, |status| {
        find_input(status, "-d-1-41").is_some_and(|row| row["state"] == "done")
    })
    .await;

    // Two outbound artifact sends exercise exchange-directory reuse; each
    // daemon completion event removes its staged file.
    let file_sends = |fixture: &Fixture| -> usize {
        fixture
            .sends()
            .iter()
            .filter(|send| send.messages[0].get("fileSource").is_some())
            .count()
    };
    for (n, item_id) in [42, 43].into_iter().enumerate() {
        fixture.emit_item(direct_item(1, item_id, "write artifact", None, None));
        tokio::time::timeout(Duration::from_secs(20), async {
            while file_sends(&fixture) <= n {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("each artifact reply carries its staged file");
    }
    let staged: Vec<String> = fixture
        .sends()
        .iter()
        .filter(|send| send.messages[0].get("fileSource").is_some())
        .map(|send| {
            send.messages[0]["fileSource"]["filePath"]
                .as_str()
                .unwrap()
                .to_owned()
        })
        .collect();
    assert_eq!(staged.len(), 2);
    for path in &staged {
        assert!(std::path::Path::new(path).exists(), "{path}");
    }
    let ids = fixture.sent_file_item_ids("@1");
    assert_eq!(ids.len(), 2, "{ids:?}");
    for id in &ids {
        fixture.push_sent_file_event("@1", *id, "sndFileCompleteXFTP");
    }
    tokio::time::timeout(Duration::from_secs(10), async {
        while staged
            .iter()
            .any(|path| std::path::Path::new(path).exists())
        {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("sent-file completion removes staged files");

    // A deferred transfer whose exchange file sits exactly at the size limit
    // completes; one byte over would be rejected.
    std::fs::write(exchange.path().join("edge.bin"), vec![b'x'; 16]).unwrap();
    fixture.emit_item(direct_item(
        1,
        44,
        "edge",
        Some(file_info(62, "edge.bin", 16, "rcvInvitation", None)),
        None,
    ));
    tokio::time::timeout(Duration::from_secs(10), async {
        while !fixture.receives().contains(&62) {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    // Progress events move the transfer to receiving; a foreign completion
    // (wrong item id) does not touch it, and a name mismatch fails it.
    let user = fixture.service.lock().unwrap().user.clone();
    fixture.push_raw(json!({
        "type": "rcvFileStart",
        "user": user,
        "chatItem": direct_item(
            1,
            44,
            "edge",
            Some(file_info(62, "edge.bin", 16, "rcvAccepted", None)),
            None,
        )
    }));
    tokio::time::sleep(Duration::from_millis(300)).await;
    let db = mercury_engine::db::open_current_read_only(root.path())
        .unwrap()
        .unwrap();
    let state: String = db
        .query_row(
            "SELECT state FROM messaging_simplex_transfers WHERE file_id=62",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(state, "receiving");
    drop(db);
    fixture.push_file_error(
        direct_item(
            1,
            45,
            "wrong item",
            Some(file_info(62, "edge.bin", 16, "rcvError", None)),
            None,
        ),
        "rcvFileError",
    );
    tokio::time::sleep(Duration::from_millis(300)).await;
    let db = mercury_engine::db::open_current_read_only(root.path())
        .unwrap()
        .unwrap();
    let state: String = db
        .query_row(
            "SELECT state FROM messaging_simplex_transfers WHERE file_id=62",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(state, "receiving", "a mismatched file error is ignored");
    drop(db);
    fixture.complete_file_event(direct_item(
        1,
        44,
        "edge",
        Some(file_info(
            62,
            "edge.bin",
            16,
            "rcvComplete",
            Some("edge.bin"),
        )),
        None,
    ));
    tokio::time::timeout(Duration::from_secs(10), async {
        while !model
            .requests()
            .iter()
            .any(|request| has_content(request, "edge.bin"))
        {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("boundary-size transfer completes");
    let db = mercury_engine::db::open_current_read_only(root.path())
        .unwrap()
        .unwrap();
    let transfer_states: Vec<String> = db
        .prepare("SELECT state FROM messaging_simplex_transfers")
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert!(
        transfer_states.contains(&"completed".to_owned()),
        "{transfer_states:?}"
    );
    drop(db);
    gateway.shutdown().await.unwrap();
}

#[tokio::test]
async fn oversized_frames_still_reach_the_model() {
    // Text beyond a couple KiB must survive the daemon frame limit.
    let root = tempfile::tempdir().unwrap();
    let exchange = tempfile::tempdir().unwrap();
    let fixture = Fixture::start().await;
    let model = Model::new().await.with_stock_adapter(crate::STOCK_ADAPTER);
    let gateway = model.gateway(root.path(), vec![]).await;
    let settings = settings_for(&fixture, Some(exchange.path()), &["1"], &[]);
    enroll(&gateway, &fixture, "simplex-one", settings).await;

    let big = "b".repeat(64 * 1024);
    fixture.emit_item(direct_item(1, 10, &big, None, None));
    tokio::time::timeout(Duration::from_secs(20), async {
        while model.requests().is_empty() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the oversized inbound frame is delivered");
    wait_sends(&fixture, 1).await;
}
