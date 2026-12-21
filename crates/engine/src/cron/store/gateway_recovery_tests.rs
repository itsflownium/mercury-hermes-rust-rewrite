use super::*;

#[test]
fn routine_skill_metadata_distinguishes_new_drafts_from_legacy_jobs() {
    let now = Utc::now();
    let [current, previous] = crate::skill_catalog::workspace_ids();
    let draft = Draft {
        prompt: format!("Write about catalog:{previous}"),
        ..Default::default()
    };
    let mut job = build(draft, now, None).unwrap();
    assert!(job.draft().required_skills.is_empty());
    job.extra.remove("required_skills");
    let mut migrated = job.draft();
    assert_eq!(migrated.required_skills, [current]);
    migrated.prompt = "Summarize my day".into();
    let edited = build(migrated, now, Some(&job)).unwrap();
    assert_eq!(edited.draft().required_skills, [current]);
    assert_eq!(edited.prompt, "Summarize my day");
}

fn channel() -> String {
    format!("channel:route-{}", "a".repeat(64))
}

#[test]
fn enabling_an_unchanged_schedule_or_adding_repeats_gives_it_a_next_run() {
    let temp = tempfile::tempdir().unwrap();
    let store = Store::open(temp.path()).unwrap();
    let now = instant("2026-12-01T10:00:00Z").unwrap();
    let draft = || Draft {
        prompt: "example".into(),
        schedule: "every 30 minutes".into(),
        ..Default::default()
    };
    let paused = store
        .create(
            Draft {
                paused: true,
                ..draft()
            },
            now,
        )
        .unwrap();
    let enabled = store.update(&paused.id, draft(), now).unwrap();
    assert_eq!(
        (enabled.state.as_str(), enabled.next_run_at.as_deref()),
        ("scheduled", Some("2026-12-01T10:30:00Z"))
    );
    let finite = store
        .create(
            Draft {
                repeat: Some(1),
                ..draft()
            },
            now,
        )
        .unwrap();
    let now = now + Duration::minutes(30);
    let claim = store
        .claim_due(now)
        .unwrap()
        .into_iter()
        .find(|claim| claim.job.id == finite.id)
        .unwrap();
    store.begin(&claim, now).unwrap();
    store
        .finish(
            &claim,
            Outcome::Completed {
                output: "done".into(),
            },
            now,
        )
        .unwrap();
    let finished = store
        .jobs()
        .unwrap()
        .into_iter()
        .find(|job| job.id == finite.id)
        .unwrap();
    assert_eq!(finished.state, "completed");
    let more = store
        .update(
            &finite.id,
            Draft {
                repeat: Some(3),
                ..finished.draft()
            },
            now,
        )
        .unwrap();
    assert_eq!(
        (more.state.as_str(), more.next_run_at.as_deref()),
        ("scheduled", Some("2026-12-01T11:00:00Z"))
    );
}

#[test]
fn a_one_shot_made_recurring_has_no_hidden_limit() {
    let temp = tempfile::tempdir().unwrap();
    let store = Store::open(temp.path()).unwrap();
    let now = instant("2026-12-01T10:00:00Z").unwrap();
    let once = || Draft {
        prompt: "once".into(),
        schedule: "2026-12-01T12:00:00Z".into(),
        ..Default::default()
    };
    let pending = store.create(once(), now).unwrap();
    let recurring = store
        .update(
            &pending.id,
            Draft {
                schedule: "every 1m".into(),
                ..pending.draft()
            },
            now,
        )
        .unwrap();
    assert_eq!((recurring.repeat.times, recurring.enabled), (None, true));
    let done = store.create(once(), now).unwrap();
    let now = now + Duration::hours(2);
    let claim = store
        .claim_due(now)
        .unwrap()
        .into_iter()
        .find(|claim| claim.job.id == done.id)
        .unwrap();
    store.begin(&claim, now).unwrap();
    store
        .finish(
            &claim,
            Outcome::Completed {
                output: "ran".into(),
            },
            now,
        )
        .unwrap();
    let done = store
        .jobs()
        .unwrap()
        .into_iter()
        .find(|job| job.id == done.id)
        .unwrap();
    assert_eq!(done.repeat.completed, 1);
    let recurring = store
        .update(
            &done.id,
            Draft {
                schedule: "every 1m".into(),
                ..done.draft()
            },
            now,
        )
        .unwrap();
    assert_eq!(
        (
            recurring.repeat.times,
            recurring.repeat.completed,
            recurring.enabled
        ),
        (None, 0, true)
    );
}

#[test]
fn resuming_an_enabled_job_keeps_its_next_run_and_capitals_parse() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let now = instant("2026-12-01T10:00:00Z").unwrap();
    let job = store
        .create(
            Draft {
                prompt: "reminder".into(),
                schedule: "every 1h".into(),
                ..Default::default()
            },
            now,
        )
        .unwrap();
    store.resume(&job.id, now + Duration::minutes(30)).unwrap();
    assert_eq!(
        store.jobs().unwrap()[0].next_run_at.as_deref(),
        Some("2026-12-01T11:00:00Z")
    );
    assert_eq!(
        Schedule::parse("EVERY 30 MINUTES", now, "UTC").unwrap(),
        Schedule::parse("every 30 minutes", now, "UTC").unwrap()
    );
    let fast = store
        .create(
            Draft {
                prompt: "tick".into(),
                schedule: "* * * * * */5".into(),
                ..Default::default()
            },
            now,
        )
        .unwrap();
    assert_eq!(
        store.next_due_after(now).unwrap(),
        Some(instant(fast.next_run_at.as_deref().unwrap()).unwrap()),
        "the scheduler wakes for it"
    );
}

#[test]
fn a_pending_gateway_output_survives_history_byte_eviction() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open_gateway(dir.path()).unwrap();
    let now = Utc::now();
    let job = store
        .create(
            Draft {
                prompt: "report".into(),
                deliver: channel(),
                ..Default::default()
            },
            now,
        )
        .unwrap();
    let claim = store.claim_gateway_now(&job.id, "current", now).unwrap();
    store.begin(&claim, now).unwrap();
    store
        .transaction(|doc| {
            for i in 0..128 {
                let mut run = claim.run.clone();
                run.id = format!("past-{i}");
                run.status = RunStatus::Completed;
                run.gateway_request_id = None;
                run.output = "x".repeat(260_550);
                doc.runs.push(run);
            }
            Ok(())
        })
        .unwrap();
    store
        .finish_gateway_output(&claim, "y".repeat(262_144), now)
        .unwrap();
    let runs = store.runs(&job.id).unwrap();
    let finished = runs.iter().find(|run| run.id == claim.run.id).unwrap();
    assert_eq!(finished.status, RunStatus::Completed);
    assert_eq!(finished.output.len(), 262_144);
    assert!(finished.has_pending_delivery());
    assert!(runs.len() < 129, "the oldest runs made room");
}

#[test]
fn gateway_output_uses_the_frozen_route_and_is_adopted_for_publication() {
    let dir = tempfile::tempdir().unwrap();
    let now = Utc::now();
    let store = Store::open_gateway(dir.path()).unwrap();
    let job = store
        .create(
            Draft {
                prompt: "report".into(),
                deliver: channel(),
                paused: true,
                ..Default::default()
            },
            now,
        )
        .unwrap();
    let claim = store.claim_gateway_now(&job.id, "once", now).unwrap();
    store.begin(&claim, now).unwrap();
    let mut changed = job.draft();
    changed.deliver = "local".into();
    store.update(&job.id, changed, now).unwrap();
    store
        .finish_gateway_output(&claim, "saved output".into(), now)
        .unwrap();

    let saved = store.runs(&job.id).unwrap().remove(0);
    assert_eq!(saved.status, RunStatus::Completed);
    assert_eq!(saved.output, "saved output");
    let expected_route = channel();
    assert_eq!(
        saved
            .delivery
            .as_ref()
            .map(|delivery| delivery.route.as_str()),
        Some(&expected_route[8..])
    );
    assert!(saved.has_pending_delivery());
    assert!(
        store.claim_gateway_now(&job.id, "another", now).is_err(),
        "pending publication keeps the job exclusive"
    );
    drop(store);

    let restarted = Store::open_gateway(dir.path()).unwrap();
    let recovered = restarted.gateway_claims().unwrap();
    assert_eq!(recovered.len(), 1);
    assert_eq!(recovered[0].run.id, claim.run.id);
    assert!(recovered[0].run.has_pending_delivery());
    restarted
        .record_gateway_delivery(
            &claim.run.id,
            DeliveryStatus::Queued,
            Some("intent-1".into()),
        )
        .unwrap();
    restarted
        .record_gateway_delivery(
            &claim.run.id,
            DeliveryStatus::Queued,
            Some("intent-1".into()),
        )
        .unwrap();
    assert!(
        restarted
            .record_gateway_delivery(&claim.run.id, DeliveryStatus::Held, Some("intent-1".into()))
            .is_err()
    );
    assert!(restarted.gateway_claims().unwrap().is_empty());
    assert!(restarted.claim_gateway_now(&job.id, "another", now).is_ok());
}

#[test]
fn gateway_extra_prompt_is_baked_into_the_frozen_run_prompt_only() {
    let dir = tempfile::tempdir().unwrap();
    let now = Utc::now();
    let store = Store::open_gateway(dir.path()).unwrap();
    let job = store
        .create(
            Draft {
                prompt: "report".into(),
                paused: true,
                ..Default::default()
            },
            now,
        )
        .unwrap();
    let claim = store
        .claim_gateway_now_with_extra(&job.id, "extra-1", now, Some("EXTRA_ONE"))
        .unwrap();
    assert_eq!(claim.job.prompt, "report\n\nEXTRA_ONE");
    assert_eq!(claim.run.gateway_extra_prompt.as_deref(), Some("EXTRA_ONE"));
    assert_eq!(
        store.jobs().unwrap()[0].prompt,
        "report",
        "the job definition is untouched"
    );
    drop(store);

    // The frozen prompt and the recorded extra survive a reopen, and
    // a retry under the same identity returns the original claim even
    // when it presents a different extra.
    let restarted = Store::open_gateway(dir.path()).unwrap();
    let adopted = restarted.gateway_claims().unwrap();
    assert_eq!(adopted.len(), 1);
    assert_eq!(adopted[0].job.prompt, "report\n\nEXTRA_ONE");
    assert_eq!(
        adopted[0].run.gateway_extra_prompt.as_deref(),
        Some("EXTRA_ONE")
    );
    let again = restarted
        .claim_gateway_now_with_extra(&job.id, "extra-1", now, Some("EXTRA_TWO"))
        .unwrap();
    assert_eq!(again.run.id, claim.run.id);
    assert_eq!(again.job.prompt, "report\n\nEXTRA_ONE");

    // No extra (or an empty one) leaves the prompt unchanged and
    // records nothing.
    let plain_job = restarted
        .create(
            Draft {
                prompt: "plain".into(),
                paused: true,
                ..Default::default()
            },
            now,
        )
        .unwrap();
    let plain = restarted
        .claim_gateway_now_with_extra(&plain_job.id, "plain-1", now, Some(""))
        .unwrap();
    assert_eq!(plain.job.prompt, "plain");
    assert!(plain.run.gateway_extra_prompt.is_none());
}

#[test]
fn delivery_receipt_validates_terminal_shape_and_old_runs_stay_final() {
    let dir = tempfile::tempdir().unwrap();
    let now = Utc::now();
    let store = Store::open_gateway(dir.path()).unwrap();
    let job = store
        .create(
            Draft {
                prompt: "report".into(),
                deliver: channel(),
                paused: true,
                ..Default::default()
            },
            now,
        )
        .unwrap();
    let claim = store.claim_gateway_now(&job.id, "once", now).unwrap();
    store.begin(&claim, now).unwrap();
    store
        .finish_gateway_output(&claim, "saved output".into(), now)
        .unwrap();
    assert!(
        store
            .record_gateway_delivery(&claim.run.id, DeliveryStatus::Queued, None)
            .is_err()
    );
    assert!(
        store
            .record_gateway_delivery(
                &claim.run.id,
                DeliveryStatus::MissingRoute,
                Some("intent-1".into())
            )
            .is_err()
    );
    store
        .record_gateway_delivery(&claim.run.id, DeliveryStatus::MissingRoute, None)
        .unwrap();
    let saved = store.runs(&job.id).unwrap().remove(0);
    assert_eq!(
        saved.delivery.as_ref().map(|delivery| &delivery.status),
        Some(&DeliveryStatus::MissingRoute)
    );

    let mut legacy = serde_json::to_value(&saved).unwrap();
    legacy.as_object_mut().unwrap().remove("delivery");
    let legacy: Run = serde_json::from_value(legacy).unwrap();
    assert!(legacy.delivery.is_none());
    assert!(!legacy.has_pending_delivery());
}
#[test]
fn routines_move_from_their_file_once_with_their_runs() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let job = store
        .create(
            Draft {
                name: "Fixture".into(),
                prompt: "hello".into(),
                schedule: "every 1h".into(),
                ..Default::default()
            },
            Utc::now(),
        )
        .unwrap();
    store.claim_now(&job.id, Utc::now()).unwrap();
    drop(store);
    // As an earlier version left it, with a field this one does not know.
    let mut saved: serde_json::Value =
        serde_json::from_slice(&export(dir.path()).unwrap().unwrap()).unwrap();
    saved["future"] = serde_json::json!({"kept": true});
    db::open(dir.path())
        .unwrap()
        .execute("DELETE FROM documents", [])
        .unwrap();
    let file = dir.path().join("cron").join(LEGACY);
    let bytes = serde_json::to_vec_pretty(&saved).unwrap();
    fs::write(&file, &bytes).unwrap();

    // Looking does not move it.
    assert_eq!(
        Store::open_view(dir.path()).unwrap().jobs().unwrap()[0].id,
        job.id
    );
    assert!(file.is_file());
    let store = Store::open(dir.path()).unwrap();
    store.pause(&job.id, Utc::now()).unwrap();
    assert!(!file.exists());
    assert_eq!(
        fs::read(dir.path().join("cron/jobs.json.before-sqlite")).unwrap(),
        bytes
    );
    assert_eq!(store.runs(&job.id).unwrap().len(), 1);
    let now: serde_json::Value =
        serde_json::from_slice(&export(dir.path()).unwrap().unwrap()).unwrap();
    assert_eq!(now["future"], saved["future"]);
    // A damaged file is reported and kept.
    let other = tempfile::tempdir().unwrap();
    fs::create_dir(other.path().join("cron")).unwrap();
    fs::write(other.path().join("cron").join(LEGACY), b"{").unwrap();
    assert!(Store::open(other.path()).is_err());
    assert_eq!(
        fs::read(other.path().join("cron").join(LEGACY)).unwrap(),
        b"{"
    );
}

#[test]
fn gateway_adopts_claim_with_frozen_definition_and_bound_session() {
    let dir = tempfile::tempdir().unwrap();
    let now = Utc::now();
    let store = Store::open_gateway(dir.path()).unwrap();
    let job = store
        .create(
            Draft {
                name: "original".into(),
                prompt: "first".into(),
                ..Draft::default()
            },
            now,
        )
        .unwrap();
    let claim = store.claim_now(&job.id, now).unwrap();
    store.bind_gateway_session(&claim.run.id, "chat-1").unwrap();
    store.begin(&claim, now).unwrap();
    store
        .update(
            &job.id,
            Draft {
                name: "edited".into(),
                prompt: "second".into(),
                ..Draft::default()
            },
            now,
        )
        .unwrap();
    let view = Store::open_view(dir.path()).unwrap();
    assert!(!view.owns_scheduler());
    assert_eq!(view.runs(&job.id).unwrap()[0].status, RunStatus::Running);
    drop(view);
    drop(store);
    let restarted = Store::open_gateway(dir.path()).unwrap();
    let claims = restarted.gateway_claims().unwrap();
    assert_eq!(claims.len(), 1);
    assert_eq!(claims[0].run.id, claim.run.id);
    assert_eq!(claims[0].run.gateway_session.as_deref(), Some("chat-1"));
    assert_eq!(claims[0].job.prompt, "first");
    assert_eq!(claims[0].run.status, RunStatus::Running);
    assert!(
        restarted
            .bind_gateway_session(&claim.run.id, "other")
            .is_err()
    );
    restarted
        .finish(
            &claims[0],
            Outcome::Completed {
                output: "done".into(),
            },
            now,
        )
        .unwrap();
    assert!(restarted.gateway_claims().unwrap().is_empty());
}

fn one_shot(store: &Store, at: DateTime<Utc>, now: DateTime<Utc>) -> Job {
    store
        .create(
            Draft {
                prompt: "remind me".into(),
                schedule: stamp(at),
                ..Default::default()
            },
            now,
        )
        .unwrap()
}
fn job(store: &Store, id: &str) -> Job {
    store
        .jobs()
        .unwrap()
        .into_iter()
        .find(|job| job.id == id)
        .unwrap()
}

#[test]
fn one_shot_edits_keep_pauses_and_new_times() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let now = Utc::now();
    let at = now + Duration::minutes(5);
    let later = at + Duration::days(1);

    // 41: moved to a new time while its old occurrence runs.
    let moved = one_shot(&store, at, now);
    let claim = store.claim_due(at).unwrap().remove(0);
    store.begin(&claim, at).unwrap();
    let mut draft = job(&store, &moved.id).draft();
    draft.schedule = stamp(later);
    store.update(&moved.id, draft, at).unwrap();
    store
        .finish(
            &claim,
            Outcome::Completed {
                output: "done".into(),
            },
            at,
        )
        .unwrap();
    let after = job(&store, &moved.id);
    assert_eq!(
        (after.enabled, after.next_run_at.clone()),
        (true, Some(stamp(later))),
        "the new occurrence survives"
    );

    // 43: paused while it ran, then given a new time.
    let paused = one_shot(&store, at, now);
    let claim = store
        .claim_due(at)
        .unwrap()
        .into_iter()
        .find(|c| c.job.id == paused.id)
        .unwrap();
    store.begin(&claim, at).unwrap();
    store.pause(&paused.id, at).unwrap();
    store
        .finish(
            &claim,
            Outcome::Completed {
                output: "done".into(),
            },
            at,
        )
        .unwrap();
    let mut draft = job(&store, &paused.id).draft();
    draft.schedule = stamp(later);
    let edited = store.update(&paused.id, draft, at).unwrap();
    assert!(
        !edited.enabled && edited.next_run_at.is_none(),
        "the pause holds"
    );

    // 44: an extra manual run of a finished one-shot, then a new time.
    let finished = one_shot(&store, at, now);
    let claim = store
        .claim_due(at)
        .unwrap()
        .into_iter()
        .find(|c| c.job.id == finished.id)
        .unwrap();
    store.begin(&claim, at).unwrap();
    store
        .finish(
            &claim,
            Outcome::Completed {
                output: "done".into(),
            },
            at,
        )
        .unwrap();
    let extra = store.claim_now(&finished.id, at).unwrap();
    store.begin(&extra, at).unwrap();
    store
        .finish(
            &extra,
            Outcome::Completed {
                output: "again".into(),
            },
            at,
        )
        .unwrap();
    assert_eq!(
        job(&store, &finished.id).state,
        "completed",
        "a manual run does not pause it"
    );
    let mut draft = job(&store, &finished.id).draft();
    draft.schedule = stamp(later);
    assert!(
        store.update(&finished.id, draft, at).unwrap().enabled,
        "it can be rescheduled"
    );

    // 57: a finished one-shot whose timezone alone changes, well after it ran.
    let done = one_shot(&store, at, now);
    let claim = store
        .claim_due(at)
        .unwrap()
        .into_iter()
        .find(|c| c.job.id == done.id)
        .unwrap();
    store.begin(&claim, at).unwrap();
    store
        .finish(
            &claim,
            Outcome::Completed {
                output: "done".into(),
            },
            at,
        )
        .unwrap();
    let mut draft = job(&store, &done.id).draft();
    draft.timezone = "America/New_York".into();
    let kept = store.update(&done.id, draft, later).unwrap();
    assert_eq!(kept.state, "completed");
}

#[test]
fn a_skipped_one_shot_stays_finished_when_renamed() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let now = Utc::now();
    let at = now + Duration::minutes(5);
    let missed = one_shot(&store, at, now);
    assert!(
        store.claim_due(at + Duration::hours(3)).unwrap().is_empty(),
        "outside the catch-up window"
    );
    let mut draft = job(&store, &missed.id).draft();
    draft.name = "Renamed".into();
    let renamed = store
        .update(&missed.id, draft, at + Duration::hours(3))
        .unwrap();
    assert_eq!(
        (renamed.enabled, renamed.state.as_str(), renamed.next_run_at),
        (false, "completed", None)
    );
}

#[test]
fn the_longest_waiting_due_job_is_claimed_first() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let now = Utc::now();
    let jobs: Vec<_> = (0..3)
        .map(|n| {
            store
                .create(
                    Draft {
                        prompt: format!("job {n}"),
                        schedule: "every 1m".into(),
                        catch_up: Some(true),
                        ..Default::default()
                    },
                    now,
                )
                .unwrap()
        })
        .collect();
    // The third job has waited longest.
    for (job, minutes) in jobs.iter().zip([1, 1, 30]) {
        store
            .transaction(|document| {
                find(document, &job.id)?.next_run_at =
                    Some(stamp(now - Duration::minutes(minutes)));
                Ok(())
            })
            .unwrap();
    }
    let claimed: Vec<_> = store
        .claim_due(now)
        .unwrap()
        .into_iter()
        .map(|claim| claim.job.id)
        .collect();
    assert!(claimed.contains(&jobs[2].id), "{claimed:?}");
}

#[test]
fn a_finished_one_shot_given_a_new_time_runs_again() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let now = Utc::now();
    let at = now + Duration::minutes(5);
    let job = store
        .create(
            Draft {
                prompt: "remind me".into(),
                schedule: stamp(at),
                ..Default::default()
            },
            now,
        )
        .unwrap();
    let claims = store.claim_due(at).unwrap();
    store.begin(&claims[0], at).unwrap();
    store
        .finish(
            &claims[0],
            Outcome::Completed {
                output: "done".into(),
            },
            at,
        )
        .unwrap();
    let done = store.jobs().unwrap().remove(0);
    assert_eq!((done.enabled, done.state.as_str()), (false, "completed"));

    // Renaming it leaves it finished.
    let mut renamed = done.draft();
    renamed.name = "Reminder".into();
    let kept = store.update(&job.id, renamed, at).unwrap();
    assert_eq!((kept.enabled, kept.next_run_at.as_deref()), (false, None));

    let later = at + Duration::days(1);
    let mut moved = kept.draft();
    moved.schedule = stamp(later);
    let rescheduled = store.update(&job.id, moved, at).unwrap();
    assert_eq!(
        (rescheduled.enabled, rescheduled.state.as_str()),
        (true, "scheduled")
    );
    assert_eq!(rescheduled.next_run_at, Some(stamp(later)));
    assert_eq!(store.claim_due(later).unwrap().len(), 1);

    // A paused job stays paused through an edit.
    let paused = store
        .create(
            Draft {
                prompt: "later".into(),
                schedule: "every 1h".into(),
                ..Default::default()
            },
            now,
        )
        .unwrap();
    store.pause(&paused.id, now).unwrap();
    let paused = store
        .jobs()
        .unwrap()
        .into_iter()
        .find(|j| j.id == paused.id)
        .unwrap();
    let mut edited = paused.draft();
    edited.schedule = "every 2h".into();
    let edited = store.update(&paused.id, edited, now).unwrap();
    assert_eq!(
        (edited.enabled, edited.next_run_at.as_deref()),
        (false, None)
    );
}

#[test]
fn reading_an_item_at_capacity_preserves_both_results() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let now = Utc::now();
    let job = store
        .create(
            Draft {
                name: "Fixture".into(),
                prompt: "Summarize".into(),
                paused: true,
                ..Default::default()
            },
            now,
        )
        .unwrap();
    store
        .transaction(|doc| {
            upsert_inbox_item(
                &mut doc.inbox,
                "old-result",
                &job,
                None,
                None,
                "Earlier output",
                now,
            );
            upsert_inbox_item(
                &mut doc.inbox,
                "new-run",
                &job,
                None,
                None,
                "Latest output",
                now,
            );
            doc.inbox.last_mut().unwrap().id = "new-result".into();
            doc.extra
                .insert("fixture_padding".into(), serde_json::json!(""));
            let remaining = MAX_BYTES as usize - saved_size(&doc.to_saved()?);
            doc.extra.insert(
                "fixture_padding".into(),
                serde_json::json!("x".repeat(remaining)),
            );
            Ok(())
        })
        .unwrap();

    let marked = store
        .set_inbox_read("new-result", true, now)
        .unwrap()
        .expect("the item ID identifies the result independently of its run ID");
    assert!(!marked.unread && marked.read_at.is_some());
    drop(store);
    let store = Store::open(dir.path()).unwrap();
    let page = store.inbox_page(2, 0).unwrap();
    assert_eq!((page.total_count, page.unread_count), (2, 1));
    assert!(
        page.items
            .iter()
            .any(|item| item.id == "old-result" && item.unread && item.output == "Earlier output")
    );
    assert!(
        page.items
            .iter()
            .any(|item| item.id == "new-result" && !item.unread && item.output == "Latest output")
    );
    assert_eq!(store.inbox_page(1, 1).unwrap().next_offset, None);
    let unmarked = store
        .set_inbox_read("new-run", false, now)
        .unwrap()
        .unwrap();
    assert_eq!(unmarked.id, "new-result");
    assert!(unmarked.unread && unmarked.read_at.is_none());
}

#[test]
fn inbox_keeps_items_at_its_exact_budget_and_separates_read_receipts() {
    let now = Utc::now();
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let job = store
        .create(
            Draft {
                prompt: "Summarize".into(),
                paused: true,
                ..Default::default()
            },
            now,
        )
        .unwrap();
    let mut inbox = Vec::new();
    upsert_inbox_item(&mut inbox, "first", &job, None, None, "Earlier", now);
    upsert_inbox_item(&mut inbox, "second", &job, None, None, "Latest", now);
    let budget = inbox.iter().map(inbox_item_bytes).sum();
    assert_eq!(inbox_read_state_bytes(&inbox[0]), 0);
    let unread = serde_json::to_string(&inbox[0]).unwrap().len();
    inbox[0].unread = false;
    inbox[0].read_at = Some(stamp(now));
    let read = serde_json::to_string(&inbox[0]).unwrap().len();
    assert_eq!(inbox_read_state_bytes(&inbox[0]), read - unread);
    retain_inbox_within_budget(&mut inbox, 2, budget);
    assert_eq!(inbox.len(), 2);
    upsert_inbox_item(&mut inbox, "third", &job, None, None, "Newest", now);
    retain_inbox_within_budget(&mut inbox, 1, usize::MAX);
    assert_eq!(inbox.len(), 1);
    retain_inbox_within_budget(&mut inbox, 1, 0);
    assert_eq!(
        inbox.len(),
        1,
        "the newest item survives an exhausted byte budget"
    );
    assert_eq!(inbox[0].id, "third");
}

#[test]
fn scheduled_channel_delivery_requires_a_complete_route_id() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let now = Utc::now();
    for invalid in ["a".repeat(63), "z".repeat(64)] {
        let draft = Draft {
            prompt: "Summarize".into(),
            paused: true,
            deliver: format!("channel:route-{invalid}"),
            ..Default::default()
        };
        assert!(store.create(draft, now).is_err());
    }
}

#[test]
fn shared_inbox_quota_evicts_prior_results_before_shortening_a_new_result() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let now = Utc::now();
    let job = store
        .create(
            Draft {
                prompt: "Summarize".into(),
                paused: true,
                ..Default::default()
            },
            now,
        )
        .unwrap();
    assert!(!job.delivers_to_inbox());
    store
        .transaction(|doc| {
            upsert_inbox_item(
                &mut doc.inbox,
                "older",
                &job,
                None,
                None,
                &"first".repeat(3000),
                now,
            );
            upsert_inbox_item(
                &mut doc.inbox,
                "retained",
                &job,
                None,
                None,
                "Retained result",
                now + Duration::seconds(1),
            );
            doc.extra
                .insert("fixture_padding".into(), serde_json::json!(""));
            let remaining = MAX_BYTES as usize - saved_size(&doc.to_saved()?);
            doc.extra.insert(
                "fixture_padding".into(),
                serde_json::json!("x".repeat(remaining)),
            );
            Ok(())
        })
        .unwrap();
    store
        .transaction(|doc| {
            upsert_inbox_item(
                &mut doc.inbox,
                "latest",
                &job,
                None,
                None,
                "Complete result",
                now + Duration::seconds(2),
            );
            Ok(())
        })
        .unwrap();
    let items = store.inbox_items(10).unwrap().0;
    assert_eq!(items.len(), 2, "eviction stops after freeing enough space");
    assert_eq!(items[0].id, "latest");
    assert_eq!(items[0].output, "Complete result");
    assert_eq!(items[1].id, "retained");
    assert_eq!(items[1].output, "Retained result");
}

#[test]
fn shared_inbox_quota_keeps_a_shortened_result_when_history_cannot_make_room() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let now = Utc::now();
    let job = store
        .create(
            Draft {
                prompt: "Summarize".into(),
                paused: true,
                ..Default::default()
            },
            now,
        )
        .unwrap();
    let cutoff_result = format!("{}{}", "x".repeat(4064), "\"".repeat(32));
    let full = store.transaction(|doc| {
        upsert_inbox_item(
            &mut doc.inbox,
            "at-cutoff",
            &job,
            None,
            None,
            &cutoff_result,
            now,
        );
        doc.extra
            .insert("fixture_padding".into(), serde_json::json!(""));
        let remaining = MAX_BYTES as usize + 1 - saved_size(&doc.to_saved()?);
        doc.extra.insert(
            "fixture_padding".into(),
            serde_json::json!("x".repeat(remaining)),
        );
        Ok(())
    });
    assert!(
        full.is_err(),
        "an output at the compaction cutoff remains intact"
    );
    assert!(store.inbox_items(10).unwrap().0.is_empty());
    store
        .transaction(|doc| {
            doc.extra
                .insert("fixture_padding".into(), serde_json::json!(""));
            let remaining = MAX_BYTES as usize - 6144 - saved_size(&doc.to_saved()?);
            doc.extra.insert(
                "fixture_padding".into(),
                serde_json::json!("x".repeat(remaining)),
            );
            Ok(())
        })
        .unwrap();
    store
        .transaction(|doc| {
            upsert_inbox_item(
                &mut doc.inbox,
                "large-result",
                &job,
                None,
                None,
                &"内容".repeat(2000),
                now,
            );
            Ok(())
        })
        .unwrap();
    let item = store.inbox_items(10).unwrap().0.pop().unwrap();
    assert_eq!(item.id, "large-result");
    assert!(item.output.starts_with("内容"));
    assert!(item.output.ends_with("… (output shortened)"));
    assert!((4092..=4096).contains(&item.output.len()));
}

#[test]
fn tight_store_compacts_a_completing_channel_run_and_keeps_its_receipt() {
    let dir = tempfile::tempdir().unwrap();
    let now = Utc::now();
    let store = Store::open_gateway(dir.path()).unwrap();
    let job = store
        .create(
            Draft {
                prompt: "report".into(),
                deliver: channel(),
                ..Default::default()
            },
            now,
        )
        .unwrap();
    let claim = store
        .claim_gateway_now(&job.id, "script-report", now)
        .unwrap();
    store.begin(&claim, now).unwrap();
    store
        .transaction(|doc| {
            doc.extra
                .insert("fixture_padding".into(), serde_json::json!(""));
            let remaining =
                MAX_BYTES as usize - RUN_COMPLETION_RESERVE - saved_size(&doc.to_saved()?);
            doc.extra.insert(
                "fixture_padding".into(),
                serde_json::json!("x".repeat(remaining)),
            );
            Ok(())
        })
        .unwrap();

    store
        .finish_gateway_output(&claim, "result".repeat(20_000), now)
        .unwrap();
    let run = store.runs(&job.id).unwrap().pop().unwrap();
    assert_eq!(run.status, RunStatus::Completed);
    assert!(run.has_pending_delivery());
    assert!(run.output.starts_with("result") && run.output.ends_with("… (output shortened)"));
}

#[test]
fn pending_inbox_receipts_keep_space_for_their_output() {
    let dir = tempfile::tempdir().unwrap();
    let now = Utc::now();
    let store = Store::open_gateway(dir.path()).unwrap();
    let job = store
        .create(
            Draft {
                prompt: "report".into(),
                deliver: "inbox".into(),
                ..Default::default()
            },
            now,
        )
        .unwrap();
    let claim = store
        .claim_gateway_now(&job.id, "script-report", now)
        .unwrap();
    store.begin(&claim, now).unwrap();
    let output = "a".repeat(8192);
    let fill = |headroom| {
        store.transaction(|doc| {
            doc.extra
                .insert("fixture_padding".into(), serde_json::json!(""));
            let remaining = MAX_BYTES as usize - headroom - saved_size(&doc.to_saved()?);
            doc.extra.insert(
                "fixture_padding".into(),
                serde_json::json!("x".repeat(remaining)),
            );
            Ok(())
        })
    };
    assert!(fill(96 * 1024).is_err());
    fill(128 * 1024).unwrap();
    store
        .finish_gateway_output(&claim, output.clone(), now)
        .unwrap();
    assert!(fill(1024).is_err());
    fill(64 * 1024).unwrap();
    store.publish_inbox_delivery(&claim.run.id, now).unwrap();
    assert_eq!(store.inbox_items(10).unwrap().0[0].output, output);
}

#[test]
fn inbox_delivery_publishes_once_recovers_after_restart_and_tracks_read_state() {
    let dir = tempfile::tempdir().unwrap();
    let now = Utc::now();
    let store = Store::open_gateway(dir.path()).unwrap();
    let job = store
        .create(
            Draft {
                name: "Morning brief".into(),
                prompt: "summarize".into(),
                deliver: "inbox".into(),
                paused: true,
                ..Default::default()
            },
            now,
        )
        .unwrap();
    assert!(job.delivers_to_inbox());

    // Interrupt after committing run output and before Inbox publication.
    let claim = store
        .claim_gateway_now(&job.id, "pending-inbox", now)
        .unwrap();
    store
        .bind_gateway_session(&claim.run.id, "run-chat-1")
        .unwrap();
    store
        .bind_gateway_routine(&claim.run.id, "routine-chat-1")
        .unwrap();
    store.begin(&claim, now).unwrap();
    store
        .finish_gateway_output(&claim, "a".repeat(320), now)
        .unwrap();
    assert!(store.inbox_items(10).unwrap().0.is_empty());
    drop(store);

    // Restart recovers the pending Inbox publication idempotently.
    let restarted = Store::open_gateway(dir.path()).unwrap();
    let claims = restarted.gateway_claims().unwrap();
    assert_eq!(claims.len(), 1);
    assert_eq!(
        claims[0]
            .run
            .delivery
            .as_ref()
            .map(|d| (d.route.as_str(), d.status)),
        Some(("inbox", DeliveryStatus::Pending))
    );
    let item = restarted
        .publish_inbox_delivery(&claim.run.id, now + Duration::seconds(1))
        .unwrap();
    assert_eq!(item.run_id, claim.run.id);
    assert_eq!(item.job_id, job.id);
    assert_eq!(item.job_name, "Morning brief");
    assert_eq!(item.session_id.as_deref(), Some("run-chat-1"));
    assert_eq!(item.routine_session_id.as_deref(), Some("routine-chat-1"));
    assert_eq!(item.preview.len(), INBOX_PREVIEW_CHARS);
    assert_eq!(item.output.len(), 320);
    assert!(item.unread);
    assert!(restarted.gateway_claims().unwrap().is_empty());

    // Read/unread transitions work by item ID or linked session ID; unknown ID returns None.
    let read = restarted
        .set_inbox_read(&item.id, true, now + Duration::seconds(2))
        .unwrap()
        .unwrap();
    assert!(!read.unread && read.read_at.is_some());
    assert_eq!(restarted.inbox_items(10).unwrap().1, 0);
    // Retrying publication after read never duplicates the item or resets read state.
    let retried = restarted
        .publish_inbox_delivery(&claim.run.id, now + Duration::seconds(3))
        .unwrap();
    assert_eq!(retried.id, item.id);
    assert!(!retried.unread);
    assert_eq!(restarted.inbox_items(10).unwrap().0.len(), 1);

    let unread = restarted
        .set_inbox_read("run-chat-1", false, now + Duration::seconds(4))
        .unwrap()
        .unwrap();
    assert!(unread.unread && unread.read_at.is_none());
    assert_eq!(restarted.inbox_items(10).unwrap().1, 1);
    assert!(
        restarted
            .set_inbox_read("unknown-id", true, now)
            .unwrap()
            .is_none()
    );

    // Atomic agent finish_gateway_inbox links chats and marks Delivered.
    let claim2 = restarted
        .claim_gateway_now(&job.id, "agent-inbox", now + Duration::seconds(5))
        .unwrap();
    restarted
        .bind_gateway_session(&claim2.run.id, "run-chat-2")
        .unwrap();
    restarted
        .bind_gateway_routine(&claim2.run.id, "routine-chat-1")
        .unwrap();
    restarted
        .begin(&claim2, now + Duration::seconds(5))
        .unwrap();
    let item2 = restarted
        .finish_gateway_inbox(&claim2, "second brief".into(), now + Duration::seconds(6))
        .unwrap();
    let (page, unread_total) = restarted.inbox_items(1).unwrap();
    assert_eq!(page.len(), 1);
    assert_eq!(page[0].id, item2.id, "newest item first");
    assert_eq!(unread_total, 2, "unread_count covers the full inbox");
    assert!(
        restarted
            .set_inbox_read("routine-chat-1", true, now)
            .unwrap()
            .is_none()
    );
    assert_eq!(
        restarted.inbox_items(10).unwrap().1,
        2,
        "the shared routine ID cannot acknowledge either run"
    );
    let read = restarted
        .set_inbox_read("run-chat-2", true, now)
        .unwrap()
        .unwrap();
    assert_eq!(read.id, item2.id);
    assert!(!read.unread);
    assert!(validate_gateway_delivery(DeliveryStatus::Delivered, None).is_err());
    assert!(validate_gateway_delivery(DeliveryStatus::Delivered, Some("id")).is_ok());
}

#[test]
fn inbox_byte_retention_and_offset_pagination_keep_store_healthy_and_items_reachable() {
    let dir = tempfile::tempdir().unwrap();
    let now = Utc::now();
    let store = Store::open_gateway(dir.path()).unwrap();
    let job = store
        .create(
            Draft {
                name: "Bulk Digest".into(),
                prompt: "digest".into(),
                deliver: "inbox".into(),
                paused: true,
                ..Default::default()
            },
            now,
        )
        .unwrap();

    // Insert 205 retained items (> INBOX_LIST_MAX=200) and verify every item is reachable via offset.
    store
        .transaction(|doc| {
            for i in 0..205usize {
                upsert_inbox_item(
                    &mut doc.inbox,
                    &format!("run-{i:03}"),
                    &job,
                    None,
                    None,
                    &format!("item {i}"),
                    now + Duration::seconds(i as i64),
                );
            }
            Ok(())
        })
        .unwrap();
    let first = store.inbox_page(INBOX_LIST_MAX, 0).unwrap();
    assert_eq!(
        (
            first.items.len(),
            first.total_count,
            first.unread_count,
            first.offset,
            first.next_offset
        ),
        (200, 205, 205, 0, Some(200))
    );
    assert_eq!(first.items[0].id, "run-204");
    let second = store.inbox_page(INBOX_LIST_MAX, 200).unwrap();
    assert_eq!(
        (
            second.items.len(),
            second.total_count,
            second.offset,
            second.next_offset
        ),
        (5, 205, 200, None)
    );
    assert_eq!(
        second.items.last().unwrap().id,
        "run-000",
        "oldest retained item is reachable"
    );

    // Large 256 KiB results evict older Inbox items within MAX_INBOX_BYTES so deliveries never block.
    let large = "x".repeat(256 * 1024);
    store
        .transaction(|doc| {
            doc.inbox.clear();
            for i in 0..40usize {
                upsert_inbox_item(
                    &mut doc.inbox,
                    &format!("big-{i:03}"),
                    &job,
                    None,
                    None,
                    &large,
                    now + Duration::seconds(1000 + i as i64),
                );
            }
            Ok(())
        })
        .unwrap();
    let big_page = store.inbox_page(INBOX_LIST_MAX, 0).unwrap();
    assert_eq!(
        big_page.total_count, 31,
        "the 8 MiB Inbox keeps 31 full 256 KiB results"
    );
    assert_eq!(
        big_page.items[0].id, "big-039",
        "newest large delivery is retained"
    );
    let total_bytes: usize = big_page.items.iter().map(inbox_item_bytes).sum();
    assert!(
        total_bytes <= MAX_INBOX_BYTES,
        "inbox stays within byte budget: {total_bytes}"
    );
}
