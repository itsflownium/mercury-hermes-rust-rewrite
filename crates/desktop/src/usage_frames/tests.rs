use super::*;
use serde_json::json;

fn install_id() -> String {
    "3f6b1c7e-2f2a-4a9d-9d55-8a8f4d5c1a10".to_owned()
}

/// A profile folder whose share answer is `answer` ("shared"/"declined"/absent).
fn scope(answer: Option<&str>) -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("usage-stats.json");
    let saved = match answer {
        Some(answer) => json!({ "answer": answer, "install_id": install_id() }),
        None => json!({}),
    };
    std::fs::write(&path, saved.to_string()).unwrap();
    (dir, path)
}

fn at(text: &str) -> DateTime<Utc> {
    text.parse::<DateTime<Utc>>().unwrap()
}

fn mine(day: &str, visible_ms: u64, frames: &[(&str, u64)]) -> Day {
    Day {
        day: day.to_owned(),
        package_id: uuid::Uuid::new_v4().to_string(),
        visible_ms,
        frames: frames
            .iter()
            .map(|(bucket, count)| ((*bucket).to_owned(), *count))
            .collect(),
    }
}

fn frame(ms: u64) -> (Instant, Instant) {
    let seen = Instant::now();
    (seen - Duration::from_millis(ms), seen)
}

#[test]
fn bucket_edges_are_the_contract_edges() {
    assert_eq!(bucket(0), None);
    assert_eq!(bucket(49), None);
    assert_eq!(
        bucket(50),
        Some("50ms_to_100ms"),
        "a frame the browser reports at all is a long frame"
    );
    assert_eq!(bucket(99), Some("50ms_to_100ms"));
    assert_eq!(bucket(100), Some("100ms_to_250ms"));
    assert_eq!(bucket(249), Some("100ms_to_250ms"));
    assert_eq!(bucket(250), Some("250ms_to_1s"));
    assert_eq!(bucket(999), Some("250ms_to_1s"));
    assert_eq!(bucket(1_000), Some("1s_to_5s"));
    assert_eq!(bucket(4_999), Some("1s_to_5s"));
    assert_eq!(bucket(5_000), Some("gte_5s"));
    assert_eq!(bucket(u64::MAX), Some("gte_5s"));
}

#[test]
fn visible_minutes_buckets_are_the_upstream_edges() {
    assert_eq!(visible_bucket(0), "0");
    assert_eq!(visible_bucket(1), "lt_5m");
    assert_eq!(visible_bucket(299_999), "lt_5m");
    assert_eq!(visible_bucket(300_000), "5m_to_30m");
    assert_eq!(visible_bucket(1_799_999), "5m_to_30m");
    assert_eq!(visible_bucket(1_800_000), "30m_to_2h");
    assert_eq!(visible_bucket(7_199_999), "30m_to_2h");
    assert_eq!(visible_bucket(7_200_000), "2h_to_6h");
    assert_eq!(visible_bucket(21_599_999), "2h_to_6h");
    assert_eq!(visible_bucket(21_600_000), "gte_6h");
}

#[test]
fn a_completed_utc_day_is_frozen_once_with_its_counts_and_visible_time() {
    let (_dir, path) = scope(Some("shared"));
    let mut state = State::open(Some(path.clone()), at("2026-12-05T20:00:00Z"));
    let (started, seen) = frame(120);
    state.observe(at("2026-12-05T20:00:01Z"), true, started, seen);
    let (started, seen) = frame(40);
    state.observe(at("2026-12-05T20:00:02Z"), true, started, seen);
    state.tick(at("2026-12-05T20:01:00Z"), true);

    // The first frame of the next UTC day completes 2026-12-05.
    let (started, seen) = frame(300);
    state.observe(at("2026-12-06T00:00:01Z"), true, started, seen);
    let journal = read(&journal_path(&path));
    assert_eq!(journal.pending.len(), 1, "{journal:?}");
    assert_eq!(journal.pending[0].day, "2026-12-05");
    assert_eq!(
        journal.pending[0].frames.get("100ms_to_250ms"),
        Some(&1),
        "the 40 ms frame is not long"
    );
    assert_eq!(
        journal.pending[0].visible_ms, 60_000,
        "the minute between the frame and the tick is credited"
    );
    assert_eq!(journal.today, None, "the finished day does not stay open");

    // The rest of the new day is not folded into the finished one.
    state.tick(at("2026-12-06T00:01:00Z"), true);
    let journal = read(&journal_path(&path));
    assert_eq!(journal.pending[0].day, "2026-12-05");
    assert_eq!(journal.pending[0].frames.get("250ms_to_1s"), None);
    assert_eq!(
        journal
            .today
            .as_ref()
            .and_then(|day| day.frames.get("250ms_to_1s")),
        Some(&1)
    );
    assert_eq!(
        journal.today.as_ref().map(|day| day.day.as_str()),
        Some("2026-12-06")
    );
}

#[test]
fn hidden_frames_and_suspended_spans_are_not_foreground_time() {
    let (_dir, path) = scope(Some("shared"));
    let mut state = State::open(Some(path.clone()), at("2026-12-05T10:00:00Z"));
    let (started, seen) = frame(400);
    state.observe(at("2026-12-05T10:00:01Z"), false, started, seen);
    assert!(
        state.live.frames.is_empty(),
        "a hidden window's frames are not counted"
    );

    // A tick that runs half an hour late means no beat ran, so the machine slept with the window
    // up: none of the span is credited as foreground time.
    let mut slept = State::open(Some(path), at("2026-12-05T12:00:00Z"));
    slept.tick(at("2026-12-05T12:00:00Z"), true);
    slept.tick(at("2026-12-05T12:30:00Z"), true);
    assert_eq!(slept.live.visible_ms, 0, "{:?}", slept.live);
}

#[test]
fn an_opted_out_profile_collects_nothing_and_keeps_no_journal() {
    let (_dir, path) = scope(Some("declined"));
    let mut state = State::open(Some(path.clone()), at("2026-12-05T10:00:00Z"));
    let (started, seen) = frame(900);
    state.observe(at("2026-12-05T10:00:01Z"), true, started, seen);
    state.tick(at("2026-12-05T10:01:00Z"), true);
    assert!(!state.sharing());
    assert_eq!(state.live, Day::default());
    assert!(
        !journal_path(&path).exists(),
        "nothing is written for an opted-out profile"
    );
    assert!(state.claim(at("2026-12-05T10:01:00Z")).is_none());
}

#[test]
fn restart_resumes_the_open_day_and_retries_a_frozen_one() {
    let (_dir, path) = scope(Some("shared"));
    let mut first = State::open(Some(path.clone()), at("2026-12-05T09:00:00Z"));
    let (started, seen) = frame(150);
    first.observe(at("2026-12-05T09:00:01Z"), true, started, seen);
    first.tick(at("2026-12-05T09:01:00Z"), true);
    // Freeze yesterday's remainder by opening a later day, then write it as pending.
    let finished = first.tick(at("2026-12-06T09:00:00Z"), true).unwrap();
    assert_eq!(finished.day, "2026-12-05");
    first.tick(at("2026-12-06T09:01:00Z"), true);

    let journal = read(&journal_path(&path));
    assert_eq!(journal.pending.len(), 1);
    let frozen = journal.pending[0].clone();
    assert!(!frozen.package_id.is_empty());

    // Restarting resumes the open day without duplicating the frozen one.
    let mut restarted = State::open(Some(path.clone()), at("2026-12-06T09:30:00Z"));
    assert_eq!(restarted.live.day, "2026-12-06");
    assert_eq!(read(&journal_path(&path)).pending.len(), 1);
    assert_eq!(
        read(&journal_path(&path)).pending[0].visible_ms,
        frozen.visible_ms,
        "a restart never re-freezes the same day"
    );

    // The retried package keeps the day's original id, so the backend sees the same day.
    let (day, attempt) = restarted.claim(at("2026-12-06T09:31:00Z")).unwrap();
    assert_eq!(day.package_id, frozen.package_id);
    let body = package(&install_id(), &day, at("2026-12-06T09:31:00Z")).unwrap();
    assert_eq!(body["package_id"], frozen.package_id);
    assert!(
        restarted.claim(at("2026-12-06T09:32:00Z")).is_none(),
        "a claimed day is not claimed again"
    );

    restarted.release(&day.day, &attempt).unwrap();
    assert!(
        restarted.claim(at("2026-12-06T09:33:00Z")).is_some(),
        "a failed attempt retries the same day"
    );
}

#[test]
fn a_reported_day_is_never_reported_twice() {
    let (_dir, path) = scope(Some("shared"));
    let mut state = State::open(Some(path.clone()), at("2026-12-05T10:00:00Z"));
    change(&journal_path(&path), |journal| {
        journal.freeze(mine("2026-12-05", 600_000, &[("50ms_to_100ms", 3)]))
    })
    .unwrap();

    let (day, attempt) = state.claim(at("2026-12-05T11:00:00Z")).unwrap();
    state
        .accept(&day.day, &attempt, at("2026-12-05T11:00:00Z"))
        .unwrap();
    assert!(
        state.claim(at("2026-12-05T12:00:00Z")).is_none(),
        "the day is latched after it is accepted"
    );

    // A second window that froze more of the same day cannot reopen it.
    change(&journal_path(&path), |journal| {
        journal.freeze(mine("2026-12-05", 60_000, &[("gte_5s", 1)]))
    })
    .unwrap();
    let journal = read(&journal_path(&path));
    assert!(journal.pending.is_empty(), "{journal:?}");
    assert!(journal.reported.contains_key("2026-12-05"));
}

#[test]
fn a_day_a_second_window_already_froze_is_merged_not_duplicated() {
    let (_dir, path) = scope(Some("shared"));
    change(&journal_path(&path), |journal| {
        journal.freeze(mine("2026-12-05", 600_000, &[("50ms_to_100ms", 2)]))
    })
    .unwrap();

    let mut state = State::open(Some(path.clone()), at("2026-12-05T23:00:00Z"));
    let mut finished = mine(
        "2026-12-05",
        60_000,
        &[("50ms_to_100ms", 1), ("1s_to_5s", 4)],
    );
    finished.package_id.clear();
    state.freeze(finished);

    let journal = read(&journal_path(&path));
    assert_eq!(journal.pending.len(), 1, "{journal:?}");
    assert_eq!(journal.pending[0].visible_ms, 660_000);
    assert_eq!(journal.pending[0].frames.get("50ms_to_100ms"), Some(&3));
    assert_eq!(journal.pending[0].frames.get("1s_to_5s"), Some(&4));
}

#[test]
fn revoking_consent_stops_collection_and_drops_the_kept_days() {
    let (_dir, path) = scope(Some("shared"));
    let mut state = State::open(Some(path.clone()), at("2026-12-05T10:00:00Z"));
    let (started, seen) = frame(200);
    state.observe(at("2026-12-05T10:00:01Z"), true, started, seen);
    state.tick(at("2026-12-05T10:01:00Z"), true);
    assert!(journal_path(&path).exists());

    std::fs::write(&path, json!({ "answer": "declined" }).to_string()).unwrap();
    state.reload_at(Some(path.clone()), at("2026-12-05T10:02:00Z"));
    assert!(!state.sharing());
    assert!(
        !journal_path(&path).exists(),
        "the journal of the withdrawn scope is removed"
    );
    assert_eq!(state.live, Day::default());

    // Nothing is counted or claimed for the old scope after the withdrawal.
    let (started, seen) = frame(200);
    state.observe(at("2026-12-05T10:03:00Z"), true, started, seen);
    assert_eq!(state.live, Day::default());
    assert!(state.claim(at("2026-12-05T10:04:00Z")).is_none());
}

#[test]
fn switching_profiles_keeps_the_old_scope_and_starts_the_new_one_empty() {
    let (_old_dir, old) = scope(Some("shared"));
    let (_new_dir, new) = scope(Some("shared"));
    let mut state = State::open(Some(old.clone()), at("2026-12-05T10:00:00Z"));
    let (started, seen) = frame(300);
    state.observe(at("2026-12-05T10:00:01Z"), true, started, seen);
    state.tick(at("2026-12-05T10:01:00Z"), true);
    change(&journal_path(&old), |journal| {
        journal.freeze(mine("2026-12-04", 60_000, &[("100ms_to_250ms", 1)]))
    })
    .unwrap();

    // `reload` reads the profile this window now answers to; the old journal is not touched.
    state.reload_at(Some(new.clone()), at("2026-12-05T10:02:00Z"));
    assert_eq!(state.live, Day::default());
    assert!(read(&journal_path(&new)).pending.is_empty());
    assert_eq!(read(&journal_path(&old)).pending.len(), 1);
}

#[test]
fn a_visible_day_without_long_frames_reports_none_and_an_invisible_day_reports_nothing() {
    let clean = package(
        &install_id(),
        &mine("2026-12-05", 600_000, &[]),
        at("2026-12-06T01:00:00Z"),
    )
    .unwrap();
    assert_eq!(clean["schema_version"], "hermes.shared_metrics.v4");
    assert_eq!(clean["period_start"], "2026-12-05T00:00:00Z");
    assert_eq!(clean["period_end"], "2026-12-06T00:00:00Z");
    assert_eq!(
        clean["metrics"],
        json!([{
            "name": METRIC, "type": "counter",
            "dimensions": { "frame_bucket": "none", "visible_minutes_bucket": "5m_to_30m" }, "value": 1,
        }])
    );
    if let Ok(path) = std::env::var("MERCURY_USAGE_FRAMES_NONE_OUT") {
        std::fs::write(path, clean.to_string()).unwrap();
    }

    assert!(
        package(
            &install_id(),
            &mine("2026-12-05", 0, &[]),
            at("2026-12-06T01:00:00Z")
        )
        .is_none()
    );
}

#[test]
fn a_days_counts_are_uncapped_and_every_row_carries_the_visible_time() {
    let day = mine(
        "2026-12-05",
        21_600_000,
        &[("50ms_to_100ms", 1), ("gte_5s", 12_000), ("bogus", 9)],
    );
    let body = package(&install_id(), &day, at("2026-12-06T01:00:00Z")).unwrap();
    let metrics = body["metrics"].as_array().unwrap();
    assert_eq!(metrics.len(), 2, "unknown buckets are dropped: {metrics:?}");
    assert_eq!(metrics[0]["dimensions"]["frame_bucket"], "50ms_to_100ms");
    assert_eq!(
        metrics[1]["value"], 12_000,
        "the day's count is never capped"
    );
    for row in metrics {
        assert_eq!(row["dimensions"]["visible_minutes_bucket"], "gte_6h");
    }
    assert_eq!(body["install_id"], install_id());
    assert_eq!(body["resource"], super::super::usage_stats::resource());
    if let Ok(path) = std::env::var("MERCURY_USAGE_FRAMES_OUT") {
        std::fs::write(path, body.to_string()).unwrap();
    }
}

#[test]
fn only_a_redraw_of_the_main_window_counts_as_one_of_this_desktops_frames() {
    crate::interaction_tests::isolated_ui_test(|| {
        let (mut app, _) = Mercury::new();
        let file = crate::usage_stats::path().unwrap();
        crate::usage_stats::change_saved(&file, |saved| {
            saved.answer = Some(crate::usage_stats::Answer::Shared)
        })
        .unwrap();
        app.usage_stats.refresh_consent();
        app.usage_frames = State::load();
        let main = iced::window::Id::unique();
        app.webview.window = Some(main);
        app.minimized = false;

        // iced hands the redraw to raw subscriptions after it has drawn the frame; the event
        // carries the frame's start and this window captures the moment it arrives.
        let (started, _seen) = frame(120);
        let event = iced::Event::Window(iced::window::Event::RedrawRequested(started));
        let message = frame_event(event, iced::event::Status::Ignored, main).unwrap();
        let _ = app.update(message);
        assert_eq!(
            app.usage_frames.live.frames.get("100ms_to_250ms"),
            Some(&1),
            "the main window's frame is counted once"
        );
        assert_eq!(
            app.usage_frames.live.frames.values().sum::<u64>(),
            1,
            "the 120 ms frame is in one bucket"
        );

        // The HUD, quick entry and pet windows are other windows, not the desktop being measured.
        let (started, seen) = frame(120);
        let _ = app.update(Message::UsageFrames(Action::Frame {
            window: iced::window::Id::unique(),
            started,
            seen,
        }));
        assert_eq!(app.usage_frames.live.frames.values().sum::<u64>(), 1);

        // A minimized window has no foreground frames, even while it redraws.
        app.minimized = true;
        let (started, seen) = frame(120);
        let _ = app.update(Message::UsageFrames(Action::Frame {
            window: main,
            started,
            seen,
        }));
        assert_eq!(app.usage_frames.live.frames.values().sum::<u64>(), 1);
    });
}

#[tokio::test(flavor = "current_thread")]
async fn a_backend_that_refuses_the_histogram_leaves_the_daily_package_alone() {
    use axum::{Json, Router, http::StatusCode, routing::post as route};

    let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::<Value>::new()));
    let record = seen.clone();
    let app = Router::new().route(
        "/v1/telemetry",
        route(move |Json(body): Json<Value>| {
            let record = record.clone();
            async move {
                let refused = body["schema_version"] == "hermes.shared_metrics.v4";
                record.lock().unwrap().push(body);
                // A backend that predates the v4 histogram refuses the whole package.
                if refused {
                    StatusCode::UNPROCESSABLE_ENTITY
                } else {
                    StatusCode::ACCEPTED
                }
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/v1/telemetry", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let now = at("2026-12-06T01:00:00Z");

    let (_dir, path) = scope(Some("shared"));
    let mut state = State::open(Some(path.clone()), now);
    change(&journal_path(&path), |journal| {
        journal.freeze(mine("2026-12-05", 600_000, &[("250ms_to_1s", 7)]))
    })
    .unwrap();

    let (claimed, attempt) = state.claim(now).unwrap();
    assert!(
        post(&path, &claimed, &attempt, &url, now).await.is_err(),
        "the histogram is refused"
    );
    state.release(&claimed.day, &attempt).unwrap();
    assert_eq!(
        read(&journal_path(&path)).pending.len(),
        1,
        "the day is kept for a later backend"
    );

    // The ordinary daily activity package still goes out to the same backend.
    let (saved, ()) = super::super::usage_stats::change_saved(&path, |saved| {
        saved.answer = Some(super::super::usage_stats::Answer::Shared);
        saved.package_id = Some("daily-package".into());
    })
    .unwrap();
    assert_eq!(
        saved.answer,
        Some(super::super::usage_stats::Answer::Shared)
    );
    let daily = super::super::usage_stats::package(&install_id(), "daily-package", now);
    super::super::usage_stats::send(&url, &daily)
        .await
        .expect("the daily package is accepted");
    let bodies = seen.lock().unwrap().clone();
    assert_eq!(bodies.len(), 2, "{bodies:?}");
    assert_eq!(bodies[0]["schema_version"], "hermes.shared_metrics.v4");
    assert_eq!(bodies[1]["schema_version"], "hermes.shared_metrics.v3");
}

#[test]
fn only_a_beat_no_longer_than_two_tick_periods_is_foreground_time() {
    let (_dir, path) = scope(Some("shared"));
    let mut state = State::open(Some(path.clone()), at("2026-12-05T10:00:00Z"));
    state.tick(at("2026-12-05T10:00:00Z"), true);
    // 90 s is longer than the tick period and shorter than the slack a beat without a sleep
    // covers, so the whole span was foreground time.
    state.tick(at("2026-12-05T10:01:30Z"), true);
    assert_eq!(state.live.visible_ms, 90_000, "{:?}", state.live);
    // 121 s with no beat in between means the machine slept: none of that span is credited.
    state.tick(at("2026-12-05T10:03:31Z"), true);
    assert_eq!(state.live.visible_ms, 90_000, "{:?}", state.live);
    // A span exactly at the limit still counts.
    state.tick(at("2026-12-05T10:03:31Z"), true);
    state.tick(at("2026-12-05T10:05:31Z"), true);
    assert_eq!(state.live.visible_ms, 210_000, "{:?}", state.live);
}

#[test]
fn a_clock_that_moved_backwards_credits_nothing() {
    let (_dir, path) = scope(Some("shared"));
    let mut state = State::open(Some(path.clone()), at("2026-12-05T10:00:00Z"));
    state.tick(at("2026-12-05T10:00:00Z"), true);
    state.tick(at("2026-12-05T09:00:00Z"), true);
    assert_eq!(state.live.visible_ms, 0, "{:?}", state.live);
}

#[test]
fn a_frame_started_before_a_sleep_is_not_one_the_person_sat_through() {
    let (_dir, path) = scope(Some("shared"));
    let mut state = State::open(Some(path.clone()), at("2026-12-05T10:00:00Z"));
    let (started, seen) = frame(200_000);
    state.observe(at("2026-12-05T10:00:05Z"), true, started, seen);
    assert_eq!(
        state.live.frames.get("gte_5s"),
        Some(&1),
        "a 200 s frame is inside the five minute limit"
    );
    let (started, seen) = frame(300_000);
    state.observe(at("2026-12-05T10:00:06Z"), true, started, seen);
    assert_eq!(
        state.live.frames.get("gte_5s"),
        Some(&2),
        "exactly five minutes still counts"
    );
    let (started, seen) = frame(300_001);
    state.observe(at("2026-12-05T10:00:07Z"), true, started, seen);
    assert_eq!(
        state.live.frames.get("gte_5s"),
        Some(&2),
        "five minutes and a millisecond started before a sleep"
    );
}

#[test]
fn one_redraw_reaching_the_window_twice_is_still_one_frame() {
    let (_dir, path) = scope(Some("shared"));
    let mut state = State::open(Some(path.clone()), at("2026-12-05T10:00:00Z"));
    let (started, seen) = frame(120);
    state.observe(at("2026-12-05T10:00:01Z"), true, started, seen);
    state.observe(at("2026-12-05T10:00:01Z"), true, started, seen);
    assert_eq!(
        state.live.frames.get("100ms_to_250ms"),
        Some(&1),
        "the same redraw is counted once"
    );
    assert_eq!(state.live.frames.values().sum::<u64>(), 1);
}

#[test]
fn prune_forgets_old_days_and_releases_a_claim_a_gone_window_left() {
    let now = at("2026-12-05T10:00:00Z").timestamp();
    let mut journal = Journal::default();
    journal.freeze(mine("2026-11-20", 60_000, &[("gte_5s", 1)]));
    journal.freeze(mine("2026-12-04", 60_000, &[("gte_5s", 1)]));
    journal.reported.insert("2026-11-21".to_owned(), now);
    journal.reported.insert("2026-12-04".to_owned(), now);
    journal.claims.insert(
        "2026-12-04".to_owned(),
        Claim {
            attempt: "live".to_owned(),
            at: now - 300,
        },
    );
    journal.claims.insert(
        "2026-11-20".to_owned(),
        Claim {
            attempt: "gone".to_owned(),
            at: now - 3_600,
        },
    );
    journal.prune(now);

    assert_eq!(journal.pending.len(), 1, "{journal:?}");
    assert_eq!(
        journal.pending[0].day, "2026-12-04",
        "a day older than the kept window is forgotten"
    );
    let reported: Vec<&String> = journal.reported.keys().collect();
    assert_eq!(
        reported,
        vec!["2026-12-04"],
        "a latch older than the kept window is forgotten"
    );
    assert!(
        journal.claims.contains_key("2026-12-04"),
        "a claim a window is still working on survives"
    );
    assert!(
        !journal.claims.contains_key("2026-11-20"),
        "a claim older than the claim window is released"
    );
}

#[test]
fn a_bucket_the_day_never_counted_is_not_a_row() {
    let day = mine(
        "2026-12-05",
        600_000,
        &[("50ms_to_100ms", 0), ("gte_5s", 2)],
    );
    let body = package(&install_id(), &day, at("2026-12-06T01:00:00Z")).unwrap();
    let metrics = body["metrics"].as_array().unwrap();
    assert_eq!(
        metrics.len(),
        1,
        "an empty bucket is not a row: {metrics:?}"
    );
    assert_eq!(metrics[0]["dimensions"]["frame_bucket"], "gte_5s");
}

#[test]
fn the_first_frame_after_midnight_opens_the_new_day() {
    let (_dir, path) = scope(Some("shared"));
    let mut state = State::open(Some(path.clone()), at("2026-12-05T23:59:00Z"));
    let (started, seen) = frame(120);
    state.observe(at("2026-12-06T00:00:01Z"), true, started, seen);
    assert_eq!(
        state.live.day, "2026-12-06",
        "the frame belongs to the new UTC day"
    );
    assert_eq!(state.live.frames.get("100ms_to_250ms"), Some(&1));
}

#[test]
fn a_day_a_stopped_window_left_open_is_frozen_on_the_next_start() {
    let (_dir, path) = scope(Some("shared"));
    change(&journal_path(&path), |journal| {
        journal.today = Some(mine("2026-12-04", 120_000, &[("gte_5s", 3)]));
    })
    .unwrap();
    let state = State::open(Some(path.clone()), at("2026-12-05T09:00:00Z"));
    let journal = read(&journal_path(&path));
    assert_eq!(
        journal.today, None,
        "the day the window stopped in is not collected again"
    );
    assert_eq!(journal.pending.len(), 1, "{journal:?}");
    assert_eq!(journal.pending[0].day, "2026-12-04");
    assert_eq!(state.live, Day::default(), "the new day starts empty");
}

#[test]
fn a_day_with_visible_time_or_long_frames_is_frozen_and_an_empty_one_is_not() {
    let (_dir, path) = scope(Some("shared"));
    let mut state = State::open(Some(path.clone()), at("2026-12-05T10:00:00Z"));
    state.freeze(mine("2026-12-04", 600_000, &[]));
    assert_eq!(
        read(&journal_path(&path)).pending.len(),
        1,
        "visible time alone is a day worth reporting"
    );
    state.freeze(mine("2026-12-03", 0, &[("gte_5s", 1)]));
    assert_eq!(
        read(&journal_path(&path)).pending.len(),
        2,
        "long frames alone are a day worth reporting"
    );
    state.freeze(Day::default());
    assert_eq!(
        read(&journal_path(&path)).pending.len(),
        2,
        "a day with nothing counted is not kept"
    );
}

#[test]
fn only_todays_day_with_something_to_report_is_written_as_the_open_slot() {
    let now = at("2026-12-05T10:00:00Z");

    // A live day from yesterday is never written back as today's open day.
    let (_a, stale) = scope(Some("shared"));
    let mut state = State::open(Some(stale.clone()), now);
    state.live = mine("2026-12-04", 60_000, &[("gte_5s", 1)]);
    state.save(now);
    assert_eq!(
        read(&journal_path(&stale)).today,
        None,
        "a finished day is not reopened"
    );

    // A day with nothing counted and no visible time is not written at all.
    let (_b, empty) = scope(Some("shared"));
    let mut state = State::open(Some(empty.clone()), now);
    state.save(now);
    assert!(
        !journal_path(&empty).exists(),
        "an empty day keeps no journal"
    );

    // Today with nothing counted and no visible time is not written either.
    let (_e, quiet) = scope(Some("shared"));
    let mut state = State::open(Some(quiet.clone()), now);
    state.live = mine("2026-12-05", 0, &[]);
    state.save(now);
    assert!(
        !journal_path(&quiet).exists(),
        "an empty today keeps no journal"
    );

    // Visible time alone is the open day's data, even with no long frames.
    let (_f, seen) = scope(Some("shared"));
    let mut state = State::open(Some(seen.clone()), now);
    state.live = mine("2026-12-05", 1_000, &[]);
    state.save(now);
    let kept = read(&journal_path(&seen)).today.map(|day| day.visible_ms);
    assert_eq!(kept, Some(1_000), "a credited span alone is saved");

    // Long frames without a credited span are still the open day's data.
    let (_c, framed) = scope(Some("shared"));
    let mut state = State::open(Some(framed.clone()), now);
    state.live = mine("2026-12-05", 0, &[("gte_5s", 2)]);
    state.save(now);
    let kept = read(&journal_path(&framed))
        .today
        .and_then(|day| day.frames.get("gte_5s").copied());
    assert_eq!(
        kept,
        Some(2),
        "frames without a credited span are still saved"
    );

    // A window with nothing of its own leaves the slot another window filled alone.
    let (_d, shared) = scope(Some("shared"));
    change(&journal_path(&shared), |journal| {
        journal
            .pending
            .push(mine("2026-12-04", 60_000, &[("gte_5s", 1)]));
        journal.today = Some(mine("2026-12-05", 60_000, &[("gte_5s", 1)]));
    })
    .unwrap();
    let mut state = State::open(Some(shared.clone()), now);
    state.live = Day::default();
    state.save(now);
    let journal = read(&journal_path(&shared));
    assert_eq!(
        journal.today.as_ref().map(|day| day.visible_ms),
        Some(60_000),
        "the slot is left alone"
    );
    assert_eq!(journal.pending.len(), 1, "the other window's day is kept");
}

#[test]
fn opening_the_next_day_closes_the_old_one_and_starts_the_new_one_under_its_own_date() {
    let (_dir, path) = scope(Some("shared"));
    let mut state = State::open(Some(path), at("2026-12-05T23:59:00Z"));
    state.live = mine("2026-12-05", 60_000, &[("gte_5s", 2)]);
    let finished = state.open_day(at("2026-12-06T00:00:30Z")).unwrap();
    assert_eq!(
        finished.day, "2026-12-05",
        "the day that just ended is handed back"
    );
    assert_eq!(finished.visible_ms, 60_000);
    assert_eq!(
        state.live.day, "2026-12-06",
        "the new day carries its own date"
    );
    assert!(
        state.live.frames.is_empty() && state.live.visible_ms == 0,
        "the new day starts with no counts"
    );
    assert!(
        state.open_day(at("2026-12-06T00:01:00Z")).is_none(),
        "the day it is already on is not closed again"
    );
}

#[test]
fn a_fresh_answer_starts_the_collector_and_a_withdrawal_drops_the_kept_day() {
    let (_dir, path) = scope(Some("declined"));
    let mut state = State::open(Some(path.clone()), at("2026-12-05T10:00:00Z"));
    assert!(!state.sharing());

    // Reading a declined answer again is not an answer: the profile stays uncollected.
    state.reload_at(Some(path.clone()), at("2026-12-05T10:00:30Z"));
    assert!(
        !state.sharing(),
        "a profile that declined is not started by re-reading the answer"
    );

    // The profile answered Share since this window read the file: collecting starts.
    std::fs::write(&path, json!({ "answer": "shared" }).to_string()).unwrap();
    state.reload_at(Some(path.clone()), at("2026-12-05T10:01:00Z"));
    assert!(state.sharing(), "a fresh Share answer starts the collector");

    // A second read of the same answer changes nothing: the journal and the open day survive.
    let (started, seen) = frame(200);
    state.observe(at("2026-12-05T10:01:30Z"), true, started, seen);
    state.tick(at("2026-12-05T10:02:00Z"), true);
    assert!(journal_path(&path).exists());
    state.reload_at(Some(path.clone()), at("2026-12-05T10:03:00Z"));
    assert!(
        state.sharing() && journal_path(&path).exists(),
        "the same answer keeps the kept day"
    );
    assert_eq!(state.live.frames.get("100ms_to_250ms"), Some(&1));

    // A withdrawal stops collection and drops this scope's journal.
    std::fs::write(&path, json!({ "answer": "declined" }).to_string()).unwrap();
    state.reload_at(Some(path.clone()), at("2026-12-05T10:04:00Z"));
    assert!(!state.sharing());
    assert!(
        !journal_path(&path).exists(),
        "the withdrawn scope's journal is removed"
    );
    assert_eq!(state.live, Day::default());
}

#[test]
fn reload_follows_the_profiles_saved_answer() {
    crate::interaction_tests::isolated_ui_test(|| {
        let (mut app, _) = Mercury::new();
        let file = crate::usage_stats::path().unwrap();
        crate::usage_stats::change_saved(&file, |saved| {
            saved.answer = Some(crate::usage_stats::Answer::Shared)
        })
        .unwrap();
        app.usage_frames.reload();
        assert!(
            app.usage_frames.sharing(),
            "a profile that answered Share starts collecting"
        );
        crate::usage_stats::change_saved(&file, |saved| {
            saved.answer = Some(crate::usage_stats::Answer::Declined)
        })
        .unwrap();
        app.usage_frames.reload();
        assert!(
            !app.usage_frames.sharing(),
            "a profile that withdrew stops collecting"
        );
    });
}

#[test]
fn only_a_sharing_profile_subscribes_to_frames() {
    crate::interaction_tests::isolated_ui_test(|| {
        let (mut app, _) = Mercury::new();
        let file = crate::usage_stats::path().unwrap();
        crate::usage_stats::change_saved(&file, |saved| {
            saved.answer = Some(crate::usage_stats::Answer::Declined)
        })
        .unwrap();
        app.usage_stats.refresh_consent();
        assert_eq!(
            subscription(&app).units(),
            0,
            "an opted-out profile runs no frame subscription"
        );
        crate::usage_stats::change_saved(&file, |saved| {
            saved.answer = Some(crate::usage_stats::Answer::Shared)
        })
        .unwrap();
        app.usage_stats.refresh_consent();
        assert_eq!(
            subscription(&app).units(),
            3,
            "the minute beat, the hourly beat and the redraw listener"
        );
    });
}

#[test]
fn the_minute_beat_credits_a_visible_window_and_asks_again_for_a_minimized_one() {
    crate::interaction_tests::isolated_ui_test(|| {
        let (mut app, _) = Mercury::new();
        let file = crate::usage_stats::path().unwrap();
        crate::usage_stats::change_saved(&file, |saved| {
            saved.answer = Some(crate::usage_stats::Answer::Shared)
        })
        .unwrap();
        app.usage_stats.refresh_consent();
        app.usage_frames = State::load();
        app.minimized = true;
        let _ = app.update(Message::UsageFrames(Action::Tick));
        assert!(
            app.usage_frames.since.is_none(),
            "a minimized window is not credited as visible"
        );

        app.minimized = false;
        let _ = app.update(Message::UsageFrames(Action::Tick));
        assert!(
            app.usage_frames.since.is_some(),
            "a visible window's next span is credited"
        );

        app.webview.window = Some(iced::window::Id::unique());
        app.visibility_revision = 7;
        let _ = app.update(Message::UsageFrames(Action::Tick));
        assert_eq!(
            app.visibility_revision, 8,
            "each beat asks the platform about minimization again"
        );
    });
}

#[test]
fn a_finished_day_is_not_delivered_from_a_test_build() {
    crate::interaction_tests::isolated_ui_test(|| {
        let (mut app, _) = Mercury::new();
        let file = crate::usage_stats::path().unwrap();
        crate::usage_stats::change_saved(&file, |saved| {
            saved.answer = Some(crate::usage_stats::Answer::Shared)
        })
        .unwrap();
        app.usage_stats.refresh_consent();
        change(&journal_path(&file), |journal| {
            journal.freeze(mine("2026-12-04", 60_000, &[("gte_5s", 1)]))
        })
        .unwrap();
        app.usage_frames = State::load();
        let _ = app.update(Message::UsageFrames(Action::Deliver));
        assert!(!app.usage_frames.sending, "no request leaves a test build");
        assert!(
            !read(&journal_path(&file)).claims.contains_key("2026-12-04"),
            "no day is claimed either"
        );
    });
}

#[test]
fn closing_a_minimized_window_credits_no_visible_time() {
    crate::interaction_tests::isolated_ui_test(|| {
        let (mut app, _) = Mercury::new();
        let file = crate::usage_stats::path().unwrap();
        crate::usage_stats::change_saved(&file, |saved| {
            saved.answer = Some(crate::usage_stats::Answer::Shared)
        })
        .unwrap();
        app.usage_stats.refresh_consent();
        app.usage_frames = State::load();
        app.minimized = true;
        let _ = app.update(Message::Close);
        assert!(
            app.usage_frames.since.is_none(),
            "a window closed while minimized was not visible"
        );
    });
}

#[test]
fn only_the_counts_a_window_added_survive_the_restored_copy() {
    let baseline = mine("2026-12-05", 1_000, &[("gte_5s", 3), ("1s_to_5s", 1)]);
    let live = mine("2026-12-05", 1_600, &[("gte_5s", 3), ("1s_to_5s", 2)]);
    let added = live.on_top_of(&baseline);
    assert_eq!(added.day, "2026-12-05");
    assert_eq!(added.visible_ms, 600);
    assert_eq!(
        added.frames.len(),
        1,
        "only the bucket this window added: {:?}",
        added.frames
    );
    assert_eq!(added.frames.get("1s_to_5s"), Some(&1));
    assert!(
        added.package_id.is_empty(),
        "a window's own counts mint no package id"
    );
    assert!(
        live.on_top_of(&live).is_empty(),
        "a copy of the baseline adds nothing"
    );
    let behind = mine("2026-12-05", 10, &[("gte_5s", 1)]);
    assert!(
        behind.on_top_of(&baseline).is_empty(),
        "a copy behind the baseline adds nothing"
    );
    let frames_only = mine("2026-12-05", 1_000, &[("gte_5s", 4)]);
    assert!(
        !frames_only.on_top_of(&baseline).is_empty(),
        "a frame without visible time is a measurement"
    );
    let yesterday = mine("2026-12-04", 60_000, &[("gte_5s", 9)]);
    assert_eq!(
        live.on_top_of(&yesterday).visible_ms,
        1_600,
        "a copy from another day is no baseline"
    );
    assert_eq!(live.on_top_of(&yesterday).frames.get("1s_to_5s"), Some(&2));
}

#[test]
fn the_open_slot_is_taken_only_for_the_day_that_asks_for_it() {
    let mut journal = Journal::default();
    journal.today = Some(mine("2026-12-05", 1_000, &[("gte_5s", 1)]));
    assert_eq!(
        journal.take_open("2026-12-06"),
        None,
        "a slot the next day already owns is left alone"
    );
    assert_eq!(
        journal.today.as_ref().map(|day| day.day.as_str()),
        Some("2026-12-05"),
        "{journal:?}"
    );
    assert_eq!(
        journal.take_open("2026-12-05").map(|day| day.visible_ms),
        Some(1_000)
    );
    assert_eq!(journal.today, None);
    assert_eq!(
        journal.take_open("2026-12-05"),
        None,
        "a slot is taken once"
    );
}

#[test]
fn a_deferred_tick_still_freezes_its_own_counts_at_the_rollover() {
    let (_dir, path) = scope(Some("shared"));
    change(&journal_path(&path), |journal| {
        journal.today = Some(mine("2026-12-06", 1_000, &[("100ms_to_250ms", 1)]));
    })
    .unwrap();
    let mut state = State::open(Some(path.clone()), at("2026-12-05T23:59:00Z"));
    state.live = mine("2026-12-05", 0, &[("250ms_to_1s", 1)]);
    state.save(at("2026-12-05T23:59:30Z"));

    // The tick that lands after midnight freezes day 1, which still carries the deferred frame.
    state.since = None;
    state.tick(at("2026-12-06T00:00:30Z"), true);
    let journal = read(&journal_path(&path));
    let pending = journal
        .pending
        .iter()
        .find(|day| day.day == "2026-12-05")
        .expect("day 1 is pending");
    assert_eq!(
        pending.frames.get("250ms_to_1s"),
        Some(&1),
        "the deferred frame is not lost: {journal:?}"
    );
    assert_eq!(
        journal.today.as_ref().map(|day| day.day.as_str()),
        Some("2026-12-06"),
        "and day 2's slot is kept"
    );
}

#[test]
fn a_tick_from_an_older_day_does_not_roll_the_slot_back() {
    let (_dir, path) = scope(Some("shared"));
    change(&journal_path(&path), |journal| {
        journal.today = Some(mine("2026-12-06", 1_000, &[("100ms_to_250ms", 1)]));
    })
    .unwrap();
    let mut state = State::open(Some(path.clone()), at("2026-12-05T23:59:00Z"));
    state.live = mine("2026-12-05", 0, &[("250ms_to_1s", 1)]);
    state.save(at("2026-12-05T23:59:30Z"));
    let slot = read(&journal_path(&path)).today.unwrap();
    assert_eq!(
        slot.day, "2026-12-06",
        "the newer day's slot is kept: {slot:?}"
    );
    assert_eq!(
        slot.frames.get("100ms_to_250ms"),
        Some(&1),
        "and its frame survives: {slot:?}"
    );
}

#[test]
fn a_resume_keeps_a_slot_another_window_already_moved_to_the_next_day() {
    let (_dir, path) = scope(Some("shared"));
    change(&journal_path(&path), |journal| {
        journal.today = Some(mine("2026-12-06", 1_000, &[("100ms_to_250ms", 1)]));
    })
    .unwrap();
    let state = State::open(Some(path.clone()), at("2026-12-05T23:59:00Z"));
    let journal = read(&journal_path(&path));
    assert_eq!(
        journal.today.as_ref().map(|day| day.day.as_str()),
        Some("2026-12-06"),
        "the newer slot is left alone"
    );
    assert_eq!(
        journal.pending.len(),
        0,
        "and it is not frozen as a finished day: {journal:?}"
    );
    assert!(
        state.live.day.is_empty(),
        "the window does not adopt another day's open day"
    );
}

#[test]
fn a_late_rollover_keeps_the_new_day_another_window_already_checkpointed() {
    let (_dir, path) = scope(Some("shared"));
    change(&journal_path(&path), |journal| {
        journal.today = Some(mine("2026-12-05", 60_000, &[("gte_5s", 1)]));
    })
    .unwrap();
    let before = at("2026-12-05T23:59:00Z");
    let after = at("2026-12-06T00:00:30Z");
    let mut first = State::open(Some(path.clone()), before);
    let mut second = State::open(Some(path.clone()), before);

    // The first window rolls over and checkpoints a frame for the new day.
    first.since = None;
    let (started, seen) = frame(120);
    first.observe(after, true, started, seen);
    first.tick(at("2026-12-06T00:01:00Z"), true);
    let slot = read(&journal_path(&path)).today.unwrap();
    assert_eq!(slot.day, "2026-12-06", "{slot:?}");
    assert_eq!(slot.frames.get("100ms_to_250ms"), Some(&1), "{slot:?}");

    // The second window rolls over late: freezing the old day must leave the new day's slot alone.
    second.since = None;
    let (started, seen) = frame(300);
    second.observe(at("2026-12-06T00:02:00Z"), true, started, seen);
    second.tick(at("2026-12-06T00:02:30Z"), true);
    let journal = read(&journal_path(&path));
    let slot = journal.today.clone().unwrap();
    assert_eq!(slot.day, "2026-12-06");
    assert_eq!(
        slot.frames.get("100ms_to_250ms"),
        Some(&1),
        "the earlier checkpoint survives: {slot:?}"
    );
    assert_eq!(
        slot.frames.get("250ms_to_1s"),
        Some(&1),
        "and the late one is added"
    );
    assert_eq!(
        journal.pending.len(),
        1,
        "the old day is still frozen once: {journal:?}"
    );
    assert_eq!(journal.pending[0].day, "2026-12-05");
}

#[test]
fn two_windows_saving_the_open_day_keep_each_others_counts() {
    let (_dir, path) = scope(Some("shared"));
    let now = at("2026-12-05T10:00:00Z");
    let mut first = State::open(Some(path.clone()), now);
    let mut second = State::open(Some(path.clone()), now);

    // The first window draws a 120 ms frame and checkpoints on close.
    let (started, seen) = frame(120);
    first.observe(at("2026-12-05T10:00:01Z"), true, started, seen);
    first.tick(at("2026-12-05T10:00:02Z"), true);
    let slot = read(&journal_path(&path)).today.unwrap();
    assert_eq!(slot.frames.get("100ms_to_250ms"), Some(&1), "{slot:?}");

    // The second window, still open, saves a 300 ms frame: the slot carries both frames.
    let (started, seen) = frame(300);
    second.observe(at("2026-12-05T10:00:03Z"), true, started, seen);
    second.tick(at("2026-12-05T10:00:04Z"), true);
    let slot = read(&journal_path(&path)).today.unwrap();
    assert_eq!(
        slot.frames.get("100ms_to_250ms"),
        Some(&1),
        "the closed window's frame survives: {slot:?}"
    );
    assert_eq!(
        slot.frames.get("250ms_to_1s"),
        Some(&1),
        "and the new one is added"
    );
    assert_eq!(
        slot.visible_ms, 6_000,
        "both windows' credited spans are kept: {slot:?}"
    );

    // A second checkpoint from the first window adds only the span since its last one (3 s), not
    // the frame it already wrote nor the counts it wrote the first time.
    first.tick(at("2026-12-05T10:00:05Z"), true);
    let slot = read(&journal_path(&path)).today.unwrap();
    assert_eq!(
        slot.frames.get("100ms_to_250ms"),
        Some(&1),
        "a repeated checkpoint does not double the frame"
    );
    assert_eq!(
        slot.visible_ms, 9_000,
        "only the new span is added: {slot:?}"
    );
}

#[test]
fn a_window_holding_a_stale_answer_cannot_recreate_a_revoked_journal() {
    let (_dir, path) = scope(Some("shared"));
    let now = at("2026-12-05T10:00:00Z");
    let mut first = State::open(Some(path.clone()), now);
    let mut second = State::open(Some(path.clone()), now);
    let (started, seen) = frame(120);
    first.observe(at("2026-12-05T10:00:30Z"), true, started, seen);
    first.tick(at("2026-12-05T10:01:00Z"), true);
    second.tick(at("2026-12-05T10:01:00Z"), true);
    assert!(
        journal_path(&path).exists(),
        "a sharing profile keeps its open day"
    );

    // The first window answers No thanks: the answer flips and that window drops the journal.
    crate::usage_stats::change_saved(&path, |saved| {
        saved.answer = Some(crate::usage_stats::Answer::Declined)
    })
    .unwrap();
    first.reload_at(Some(path.clone()), at("2026-12-05T10:02:00Z"));
    assert!(
        !journal_path(&path).exists(),
        "the withdrawal drops the journal"
    );

    // The second window still caches Share, and its next beat must not bring the journal back.
    second.tick(at("2026-12-05T10:02:30Z"), true);
    assert!(
        !journal_path(&path).exists(),
        "a stale window must not recreate the journal"
    );
    assert!(
        !second.sharing(),
        "and it stops collecting once it reads the answer"
    );
}

#[test]
fn a_delivery_that_finishes_after_the_withdrawal_latches_nothing_and_recreates_nothing() {
    let (_dir, path) = scope(Some("shared"));
    let now = at("2026-12-05T10:00:00Z");
    change(&journal_path(&path), |journal| {
        journal.freeze(mine("2026-12-04", 60_000, &[("gte_5s", 1)]))
    })
    .unwrap();
    let mut window = State::open(Some(path.clone()), now);
    let (day, attempt) = window.claim(now).unwrap();
    assert_eq!(day.day, "2026-12-04");

    // The profile withdraws while the package is in flight, and the journal goes with it.
    crate::usage_stats::change_saved(&path, |saved| {
        saved.answer = Some(crate::usage_stats::Answer::Declined)
    })
    .unwrap();
    std::fs::remove_file(journal_path(&path)).unwrap();

    // The acknowledgement lands afterwards: nothing to latch, nothing to recreate.
    window.accept(&day.day, &attempt, now).unwrap();
    assert!(
        !journal_path(&path).exists(),
        "a late acknowledgement must not recreate the journal"
    );
    assert!(!window.sharing());
    assert!(window.claim(now).is_none(), "and nothing is left to claim");
}

#[test]
fn two_windows_that_restore_the_same_day_freeze_it_once() {
    let (_dir, path) = scope(Some("shared"));
    change(&journal_path(&path), |journal| {
        journal.today = Some(mine("2026-12-05", 60_000, &[("gte_5s", 1)]));
    })
    .unwrap();
    let before = at("2026-12-05T23:59:00Z");
    let after = at("2026-12-06T00:00:30Z");
    let mut first = State::open(Some(path.clone()), before);
    let mut second = State::open(Some(path.clone()), before);
    first.since = None;
    second.since = None;
    first.tick(after, true);
    second.tick(after, true);

    let journal = read(&journal_path(&path));
    assert_eq!(
        journal.pending.len(),
        1,
        "one day, one pending package: {journal:?}"
    );
    assert_eq!(journal.pending[0].day, "2026-12-05");
    assert_eq!(
        journal.pending[0].visible_ms, 60_000,
        "the restored minute is kept once"
    );
    assert_eq!(
        journal.pending[0].frames.get("gte_5s"),
        Some(&1),
        "and its frame once"
    );
    assert_eq!(journal.today, None);
}

#[test]
fn a_window_freezes_its_own_counts_on_top_of_the_restored_day() {
    let (_dir, path) = scope(Some("shared"));
    change(&journal_path(&path), |journal| {
        journal.today = Some(mine("2026-12-05", 60_000, &[("gte_5s", 1)]));
    })
    .unwrap();
    let before = at("2026-12-05T23:59:00Z");
    let after = at("2026-12-06T00:00:30Z");
    let mut first = State::open(Some(path.clone()), before);
    let mut second = State::open(Some(path.clone()), before);
    // One window draws a frame and sits half a minute more; the other has nothing new.
    let (started, seen) = frame(120);
    first.observe(at("2026-12-05T23:59:30Z"), true, started, seen);
    first.since = None;
    second.since = None;
    first.tick(after, true);
    second.tick(after, true);

    let journal = read(&journal_path(&path));
    assert_eq!(journal.pending.len(), 1, "{journal:?}");
    let day = &journal.pending[0];
    assert_eq!(
        day.visible_ms, 90_000,
        "the restored minute plus this window's half minute"
    );
    assert_eq!(
        day.frames.get("gte_5s"),
        Some(&1),
        "the restored frame is counted once"
    );
    assert_eq!(
        day.frames.get("100ms_to_250ms"),
        Some(&1),
        "the frame this window drew is kept"
    );
}
