use super::*;

fn spec(interval_ms: Option<u64>, limit: Option<u64>, later: bool) -> LoopSpec {
    LoopSpec {
        prompt: "Check the fixture".into(),
        interval_ms,
        run_limit: limit,
        pause_at_limit: false,
        until: None,
        later,
        goal: false,
    }
}

#[test]
fn delayed_fixed_loops_offer_one_occurrence_and_stop_at_the_explicit_limit() {
    let mut state = LoopState::new(spec(Some(1_000), Some(2), true), 0);
    assert!(state.due(999).is_none());
    let first = state.due(1_000).unwrap();
    state.reserve(&first);
    assert!(state.due(30_000).is_none());
    state.settle(&first, "complete", "still waiting", None, 2_000);
    assert_eq!(state.next_due_ms, Some(3_000));
    let second = state.due(3_000).unwrap();
    state.reserve(&second);
    state.settle(&first, "complete", "LOOP_COMPLETE", None, 3_100);
    assert_eq!(state.active.as_ref(), Some(&second));
    state.settle(&second, "complete", "still waiting", None, 4_000);
    assert_eq!(state.status, LoopStatus::Completed);
    assert_eq!(state.runs, 2);
    assert!(state.due(30_000).is_none());
}

#[test]
fn self_paced_loops_back_off_for_unchanged_replies_and_honor_the_final_marker() {
    let mut state = LoopState::new(spec(None, None, false), 0);
    let first = state.due(0).unwrap();
    state.reserve(&first);
    state.settle(&first, "complete", "No change at 12:01", None, 1_000);
    let second = state.due(61_000).unwrap();
    state.reserve(&second);
    state.settle(&second, "complete", "No change at 12:02", None, 62_000);
    assert_eq!(state.next_due_ms, Some(182_000));
    let third = state.due(182_000).unwrap();
    state.reserve(&third);
    state.settle(
        &third,
        "complete",
        "Finished\nLOOP_COMPLETE\n",
        None,
        183_000,
    );
    assert_eq!(state.status, LoopStatus::Completed);
    assert!(state.due(900_000).is_none());
}

#[test]
fn a_blocked_judgment_pauses_and_the_default_budget_can_be_resumed() {
    let mut settings = spec(Some(1_000), Some(1), false);
    settings.pause_at_limit = true;
    let mut state = LoopState::new(settings, 0);
    let first = state.due(0).unwrap();
    state.reserve(&first);
    state.settle(&first, "complete", "still waiting", None, 1_000);
    assert_eq!(state.status, LoopStatus::Paused);
    state.resume(2_000).unwrap();
    let second = state.due(2_000).unwrap();
    state.reserve(&second);
    state.settle(
        &second,
        "complete",
        "blocked",
        Some(
            UntilVerdict::Blocked {
                reason: Some("Fixture unavailable".into()),
            }
            .into(),
        ),
        3_000,
    );
    assert_eq!(state.reason.as_deref(), Some("Fixture unavailable"));
    assert_eq!(state.status, LoopStatus::Paused);
}

fn judged(verdict: &str, revision: u64, met: &[(usize, &str)]) -> Option<Judgment> {
    judged_in(0, verdict, revision, met)
}

fn judged_in(round: u64, verdict: &str, revision: u64, met: &[(usize, &str)]) -> Option<Judgment> {
    let met: Vec<_> = met
        .iter()
        .map(|(criterion, evidence)| json!({"criterion": criterion, "evidence": evidence}))
        .collect();
    Some(
        serde_json::from_value(
            json!({"verdict": verdict, "revision": revision, "round": round, "met": met, "reason": "fixture", "seconds": 120}),
        )
        .unwrap(),
    )
}

fn wake(state: &mut LoopState, now_ms: i64) -> LoopOccurrence {
    let occurrence = state.due(now_ms).expect("a due goal wakeup");
    state.reserve(&occurrence);
    occurrence
}

#[test]
fn a_goal_completes_only_when_every_criterion_has_evidence() {
    let mut state = LoopState::new(LoopSpec::goal("Ship the fixture".into()), 0);
    state
        .edit_criteria(&LoopCommand::AddCriterion("Tests pass".into()), 0)
        .unwrap();
    let revision = state.goal.as_ref().unwrap().revision;
    let first = wake(&mut state, 0);
    assert!(state.wake_prompt(&first).contains("2. [open] Tests pass"));
    state.settle(
        &first,
        "complete",
        "Shipped.\nLOOP_COMPLETE",
        judged("complete", revision, &[(1, "Release page is live")]),
        1_000,
    );
    assert_eq!(
        state.status,
        LoopStatus::Running,
        "an open criterion keeps the goal running"
    );
    assert_eq!(state.next_due_ms, Some(1_000));
    let goal = state.goal.as_ref().unwrap();
    assert_eq!(goal.criteria[0].evidence.as_ref().unwrap().wakeup, 1);
    assert!(goal.criteria[1].evidence.is_none());

    let second = wake(&mut state, 1_000);
    state.settle(
        &second,
        "complete",
        "All green",
        judged(
            "continue",
            revision,
            &[(2, "cargo test: 12 passed"), (9, "no such criterion")],
        ),
        2_000,
    );
    assert_eq!(state.status, LoopStatus::Completed);
    assert_eq!(state.goal.as_ref().unwrap().met(), 2);
    assert!(state.due(10_000).is_none());
}

#[test]
fn a_judgment_on_old_criteria_or_a_replaced_goal_records_nothing() {
    let mut state = LoopState::new(LoopSpec::goal("Ship the fixture".into()), 0);
    let stale_revision = state.goal.as_ref().unwrap().revision;
    let first = wake(&mut state, 0);
    state
        .edit_criteria(&LoopCommand::AddCriterion("Docs updated".into()), 0)
        .unwrap();
    state.settle(
        &first,
        "complete",
        "Done",
        judged("complete", stale_revision, &[(1, "shipped")]),
        1_000,
    );
    assert_eq!(state.status, LoopStatus::Running);
    assert_eq!(state.goal.as_ref().unwrap().met(), 0);

    let replaced = LoopState::new(LoopSpec::goal("Another goal".into()), 1_000);
    let mut replacement = replaced.clone();
    let revision = replacement.goal.as_ref().unwrap().revision;
    replacement.settle(
        &first,
        "complete",
        "Done",
        judged("complete", revision, &[(1, "shipped")]),
        2_000,
    );
    assert_eq!(
        replacement.goal, replaced.goal,
        "an old goal's wakeup cannot complete its replacement"
    );
    assert_eq!(replacement.status, LoopStatus::Running);
}

#[test]
fn a_goal_parks_pauses_on_a_block_and_stops_at_its_budget() {
    let mut state = LoopState::new(LoopSpec::goal("Wait for CI".into()), 0);
    let revision = state.goal.as_ref().unwrap().revision;
    let first = wake(&mut state, 0);
    state.settle(
        &first,
        "complete",
        "CI is running",
        judged("wait", revision, &[]),
        1_000,
    );
    assert_eq!(
        state.goal.as_ref().unwrap().parked.as_deref(),
        Some("fixture")
    );
    assert_eq!(state.next_due_ms, Some(121_000));
    assert!(state.due(120_999).is_none());
    let second = wake(&mut state, 121_000);
    assert!(state.goal.as_ref().unwrap().parked.is_some());
    state.settle(
        &second,
        "complete",
        "Needs a key",
        judged("blocked", revision, &[]),
        122_000,
    );
    assert_eq!(state.status, LoopStatus::Paused);
    assert!(state.goal.as_ref().unwrap().parked.is_none());

    state.resume(123_000).unwrap();
    // Wakeups 1 and 2 count toward the budget of 20; the 20th pauses.
    for ordinal in 3..GOAL_TURN_BUDGET {
        let wakeup = wake(&mut state, i64::try_from(ordinal).unwrap() * 1_000_000);
        state.settle(
            &wakeup,
            "complete",
            "Still going",
            judged("continue", revision, &[]),
            0,
        );
        assert_eq!(state.status, LoopStatus::Running, "turn {ordinal}");
    }
    let last = wake(&mut state, 99_000_000);
    state.settle(&last, "complete", "Still going", None, 0);
    assert_eq!(state.status, LoopStatus::Paused);
    assert_eq!(
        state.reason.as_deref(),
        Some("The wakeup budget was reached")
    );
}

fn receipt(status: &str, loop_id: Option<&str>) -> Receipt {
    serde_json::from_value(json!({
        "id":"receipt","text":"fixture","model":"fixture","options":{},"status":status,
        "outcome":"complete","generation":1,"turn_index":0,"sequence":1,"attachments":[],
        "admitted_ns":0,"committed_ns":1,
        "loop_occurrence": loop_id.map(|id| json!({"loop_id":id,"ordinal":1})),
    }))
    .unwrap()
}

#[test]
fn only_an_unknown_wakeup_of_this_loop_blocks_a_continuation() {
    let receipts = |rows: Vec<Receipt>| rows.into_iter().collect::<std::collections::VecDeque<_>>();
    assert!(unknown_wakeup(
        &receipts(vec![receipt("unknown", Some("goal-a"))]),
        "goal-a"
    ));
    assert!(!unknown_wakeup(
        &receipts(vec![receipt("terminal", Some("goal-a"))]),
        "goal-a"
    ));
    assert!(!unknown_wakeup(
        &receipts(vec![receipt("unknown", Some("goal-b"))]),
        "goal-a"
    ));
    assert!(!unknown_wakeup(
        &receipts(vec![receipt("unknown", None)]),
        "goal-a"
    ));
    assert!(!unknown_wakeup(&receipts(vec![]), "goal-a"));
}

#[test]
fn a_continue_keeps_the_goal_and_ignores_a_judgment_from_the_old_round() {
    let mut state = LoopState::new(LoopSpec::goal("Ship the fixture".into()), 0);
    state
        .edit_criteria(&LoopCommand::AddCriterion("Tests pass".into()), 0)
        .unwrap();
    let revision = state.goal.as_ref().unwrap().revision;
    let id = state.id.clone();
    state.spec.run_limit = Some(1);
    let first = wake(&mut state, 0);
    state.settle(
        &first,
        "complete",
        "Shipped",
        judged_in(0, "continue", revision, &[(1, "Release page is live")]),
        1_000,
    );
    assert_eq!(state.status, LoopStatus::Paused, "the budget is spent");
    assert_eq!(state.goal.as_ref().unwrap().met(), 1);

    state.continue_goal(Some(5), 2_000).unwrap();
    assert_eq!(state.id, id, "continuation keeps the goal's identity");
    assert_eq!(state.spec.run_limit, Some(5));
    assert_eq!(state.runs.saturating_sub(state.window_start), 0);
    assert_eq!(state.goal.as_ref().unwrap().round, 1);
    assert_eq!(state.goal.as_ref().unwrap().criteria.len(), 2);
    assert_eq!(state.goal.as_ref().unwrap().met(), 1, "evidence is kept");
    assert_eq!(state.status, LoopStatus::Running);

    // A slow judge that read the previous round records nothing.
    let stale = wake(&mut state, 2_000);
    state.settle(
        &stale,
        "complete",
        "Done",
        judged_in(0, "complete", revision, &[(2, "cargo test passed")]),
        3_000,
    );
    assert_eq!(
        state.goal.as_ref().unwrap().met(),
        1,
        "a judgment from the old round is ignored"
    );
    assert_eq!(state.status, LoopStatus::Running);

    // Four more wakeups spend the five-turn round.
    for turn in 1..5 {
        let wakeup = wake(&mut state, 4_000 + turn);
        state.settle(
            &wakeup,
            "complete",
            "Still going",
            judged_in(1, "continue", revision, &[]),
            0,
        );
    }
    assert_eq!(state.status, LoopStatus::Paused);
    // The allowance survives a reconnect or restart.
    let restored: LoopState =
        serde_json::from_value(serde_json::to_value(&state).unwrap()).unwrap();
    let snapshot = restored.control_goal_snapshot().unwrap();
    assert_eq!(snapshot["max_turns"], 5);
    assert_eq!(snapshot["turns_used"], 5);
    assert!(
        goal_reply(&restored, restored.goal.as_ref().unwrap())
            .contains("/goal continue for 5 more turns"),
        "the exhausted round shows its remaining allowance"
    );

    // The default continuation keeps the goal's own budget.
    state.continue_goal(None, 30_000).unwrap();
    assert_eq!(state.spec.run_limit, Some(5));
    assert_eq!(state.goal.as_ref().unwrap().round, 2);
}

#[test]
fn the_continue_hint_shows_only_for_a_paused_goal_whose_round_is_spent() {
    let mut state = LoopState::new(LoopSpec::goal("Ship".into()), 0);
    let reply = |state: &LoopState| goal_reply(state, state.goal.as_ref().unwrap());
    assert!(
        !reply(&state).contains("Use /goal continue"),
        "a running goal still has allowance"
    );
    state.close(LoopStatus::Paused, "waiting for a key");
    assert!(
        !reply(&state).contains("Use /goal continue"),
        "a pause with allowance left is not exhausted"
    );
    state.runs = state.spec.run_limit.unwrap();
    assert!(reply(&state).contains("Use /goal continue for 20 more turns"));
}

#[test]
fn a_continue_on_a_running_goal_is_a_no_op_while_an_explicit_N_extends_the_budget() {
    let mut state = LoopState::new(LoopSpec::goal("Ship".into()), 0);
    let id = state.id.clone();
    let round = state.goal.as_ref().unwrap().round;
    let window = state.window_start;
    // Bare continuation on a running goal does nothing.
    state.continue_goal(None, 0).unwrap();
    assert_eq!(state.goal.as_ref().unwrap().round, round, "round unchanged");
    assert_eq!(state.window_start, window, "window_start unchanged");
    assert_eq!(state.id, id);
    assert_eq!(state.status, LoopStatus::Running);
    // Explicit N adds N usable turns to the current budget.
    state.continue_goal(Some(50), 0).unwrap();
    // 0 used + 50 = limit 50
    assert_eq!(state.spec.run_limit, Some(50));
    assert_eq!(
        state.goal.as_ref().unwrap().round,
        round,
        "round still unchanged"
    );
    // After using 6 turns, continue 5 adds 5 to the 6 used: limit 11.
    state.runs = 6;
    state.window_start = 0;
    state.continue_goal(Some(5), 1_000).unwrap();
    assert_eq!(
        state.spec.run_limit,
        Some(11),
        "5 more turns from 6 used -> 11 limit"
    );
    assert!(
        !state.budget_spent(),
        "11 limit with 6 runs -> 5 left, not spent"
    );
    assert_eq!(
        state.goal.as_ref().unwrap().round,
        round,
        "round still unchanged"
    );
    // Exhaust the budget, then continue advances the round.
    state.runs = 11;
    assert!(state.budget_spent());
    state.continue_goal(Some(5), 2_000).unwrap();
    assert_eq!(
        state.goal.as_ref().unwrap().round,
        round + 1,
        "round advanced after exhaustion"
    );
    assert_eq!(state.window_start, state.runs, "window_start reset");
}

#[test]
fn a_continue_on_a_parked_goal_resumes_the_goal() {
    let mut state = LoopState::new(LoopSpec::goal("Wait".into()), 0);
    let revision = state.goal.as_ref().unwrap().revision;
    let first = wake(&mut state, 0);
    state.settle(
        &first,
        "complete",
        "Waiting",
        judged("wait", revision, &[]),
        1_000,
    );
    assert!(
        state.goal.as_ref().unwrap().parked.is_some(),
        "the goal is parked"
    );
    assert_eq!(state.status, LoopStatus::Running, "parked is still Running");
    assert_eq!(state.next_due_ms, Some(121_000));
    // Bare /goal continue on a parked goal should resume (clear wait).
    state.continue_goal(None, 2_000).unwrap();
    assert!(
        state.goal.as_ref().unwrap().parked.is_none(),
        "wait cleared"
    );
    assert_eq!(
        state.next_due_ms,
        Some(2_000),
        "due immediately after resume"
    );
}

#[test]
fn a_continue_needs_a_goal_that_can_run_again() {
    let mut plain = LoopState::new(spec(Some(1_000), None, false), 0);
    assert!(
        plain.continue_goal(Some(3), 0).is_err(),
        "a plain loop has no goal"
    );
    let mut done = LoopState::new(LoopSpec::goal("Ship".into()), 0);
    done.close(LoopStatus::Completed, "achieved");
    assert!(
        done.continue_goal(None, 0).is_err(),
        "a completed goal stays achieved"
    );
}

#[test]
fn an_unknown_wakeup_pauses_a_goal_without_recording_evidence() {
    let mut state = LoopState::new(LoopSpec::goal("Deploy".into()), 0);
    let revision = state.goal.as_ref().unwrap().revision;
    let first = wake(&mut state, 0);
    state.settle(
        &first,
        "unknown",
        "",
        judged("complete", revision, &[(1, "deployed")]),
        1_000,
    );
    assert_eq!(state.status, LoopStatus::Paused);
    assert_eq!(state.goal.as_ref().unwrap().met(), 0);
}

#[test]
fn criteria_edits_keep_the_objective_and_reopen_an_achieved_goal() {
    let mut state = LoopState::new(LoopSpec::goal("Ship".into()), 0);
    let first = wake(&mut state, 0);
    state.settle(
        &first,
        "complete",
        "Shipped",
        judged("complete", 1, &[(1, "live")]),
        1_000,
    );
    assert_eq!(state.status, LoopStatus::Completed);
    assert!(
        state
            .edit_criteria(&LoopCommand::RemoveCriterion(1), 2_000)
            .is_err()
    );
    state
        .edit_criteria(&LoopCommand::AddCriterion("Announce it".into()), 2_000)
        .unwrap();
    assert_eq!(state.status, LoopStatus::Running);
    assert_eq!(state.next_due_ms, Some(2_000));
    assert_eq!(state.goal.as_ref().unwrap().revision, 2);
    assert!(
        state
            .edit_criteria(&LoopCommand::RemoveCriterion(3), 2_000)
            .is_err()
    );
    state
        .edit_criteria(&LoopCommand::RemoveCriterion(2), 2_000)
        .unwrap();
    state
        .edit_criteria(&LoopCommand::AddCriterion("Again".into()), 2_000)
        .unwrap();
    state
        .edit_criteria(&LoopCommand::ClearCriteria, 2_000)
        .unwrap();
    let goal = state.goal.as_ref().unwrap();
    assert_eq!(goal.criteria.len(), 1);
    assert_eq!(goal.revision, 5);

    let mut plain = LoopState::new(spec(Some(1_000), None, false), 0);
    let error = plain
        .edit_criteria(&LoopCommand::AddCriterion("x".into()), 0)
        .unwrap_err();
    assert_eq!(error.data["reason"], "goal_inactive");
    state.close(LoopStatus::Stopped, "cleared");
    assert!(state.edit_criteria(&LoopCommand::ClearCriteria, 0).is_err());
}

#[test]
fn a_waiting_goal_still_stops_at_its_budget() {
    let mut state = LoopState::new(LoopSpec::goal("Watch CI".into()), 0);
    let revision = state.goal.as_ref().unwrap().revision;
    let mut now = 0;
    for _ in 1..GOAL_TURN_BUDGET {
        let wakeup = wake(&mut state, now);
        state.settle(
            &wakeup,
            "complete",
            "CI still running",
            judged("wait", revision, &[]),
            now,
        );
        assert!(state.goal.as_ref().unwrap().parked.is_some());
        now = state.next_due_ms.unwrap();
    }
    let last = wake(&mut state, now);
    state.settle(
        &last,
        "complete",
        "CI still running",
        judged("wait", revision, &[]),
        now,
    );
    assert_eq!(state.status, LoopStatus::Paused);
    assert_eq!(
        state.reason.as_deref(),
        Some("The wakeup budget was reached")
    );
    assert!(state.due(i64::MAX).is_none());
}

#[test]
fn removing_the_last_open_criterion_achieves_the_goal() {
    for verdict in ["blocked", "continue"] {
        let mut state = LoopState::new(LoopSpec::goal("Ship".into()), 0);
        state
            .edit_criteria(&LoopCommand::AddCriterion("Announce".into()), 0)
            .unwrap();
        let first = wake(&mut state, 0);
        state.settle(
            &first,
            "complete",
            "Shipped",
            judged(verdict, 2, &[(1, "release is live")]),
            1_000,
        );
        assert_ne!(state.status, LoopStatus::Completed, "{verdict}");
        state
            .edit_criteria(&LoopCommand::RemoveCriterion(2), 2_000)
            .unwrap();
        assert_eq!(state.status, LoopStatus::Completed, "{verdict}");
        assert!(state.due(i64::MAX).is_none());
    }
}

#[test]
fn goal_status_shows_each_criterions_evidence() {
    let mut state = LoopState::new(LoopSpec::goal("Ship".into()), 0);
    state
        .edit_criteria(&LoopCommand::AddCriterion("Announce".into()), 0)
        .unwrap();
    let first = wake(&mut state, 0);
    state.settle(
        &first,
        "complete",
        "Shipped",
        judged("continue", 2, &[(1, "release page is live")]),
        1_000,
    );
    let output = loop_reply(Some(&state))["output"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(
        output.contains("✓ 1. Ship — release page is live (wakeup #1)"),
        "{output}"
    );
    assert!(
        output.contains("· 2. Announce\n") || output.ends_with("· 2. Announce"),
        "{output}"
    );
    assert!(
        output.starts_with("Goal running · 1/2 criteria met · 1/20 turns"),
        "{output}"
    );
}

#[test]
fn goal_snapshot_maps_the_tracked_criteria_and_wait_barrier() {
    let now = chrono::Utc::now().timestamp_millis();
    let mut state = LoopState::new(LoopSpec::goal("Ship".into()), now);
    state
        .edit_criteria(&LoopCommand::AddCriterion("Tests pass".into()), now)
        .unwrap();
    let snapshot = state.control_goal_snapshot().expect("a goal snapshot");
    assert_eq!(snapshot["title"], "Ship");
    assert_eq!(snapshot["status"], "active");
    assert_eq!(snapshot["turns_used"], 0);
    assert_eq!(snapshot["max_turns"], GOAL_TURN_BUDGET);
    assert_eq!(snapshot["subgoals"], json!(["Tests pass"]));
    assert_eq!(snapshot["gates"], json!([]));
    assert_eq!(snapshot["contract"]["outcome"], "");
    assert_eq!(snapshot["criteria"].as_array().unwrap().len(), 2);
    assert_eq!(snapshot["criteria"][0]["text"], "Ship");
    assert_eq!(snapshot["criteria"][0]["evidence"], Value::Null);
    assert_eq!(snapshot["criteria"][1]["text"], "Tests pass");
    assert_eq!(snapshot["revision"], 2);
    assert_eq!(snapshot["parked"], Value::Null);
    assert!(snapshot.get("wait_barrier").is_none());

    let revision = state.goal.as_ref().unwrap().revision;
    let occurrence = wake(&mut state, now);
    state.settle(
        &occurrence,
        "complete",
        "CI is running",
        judged("wait", revision, &[]),
        now,
    );
    let snapshot = state.control_goal_snapshot().expect("a parked goal");
    assert_eq!(snapshot["parked"], json!("fixture"));
    assert_eq!(snapshot["wait_barrier"]["type"], "until");
    assert_eq!(snapshot["wait_barrier"]["reason"], "fixture");
    assert!(
        snapshot["wait_barrier"]["until_at"]
            .as_f64()
            .is_some_and(|until| until > now as f64 / 1000.0)
    );

    state.pause_goal(now);
    let snapshot = state.control_goal_snapshot().expect("a paused goal");
    assert_eq!(snapshot["status"], "paused");
    assert_eq!(snapshot["paused_reason"], "Paused by the operator");
    assert_eq!(snapshot["parked"], Value::Null);
    assert!(snapshot.get("wait_barrier").is_none());

    let mut plain = LoopState::new(spec(Some(1_000), None, false), now);
    assert!(plain.control_goal_snapshot().is_none());
    plain.close(LoopStatus::Stopped, "cleared");
    assert!(plain.control_goal_snapshot().is_none());
}

#[test]
fn goal_controls_pause_resume_unwait_and_clear_over_the_goal_state() {
    let now = chrono::Utc::now().timestamp_millis();
    let mut state = LoopState::new(LoopSpec::goal("Ship".into()), now);
    let revision = state.goal.as_ref().unwrap().revision;
    let occurrence = wake(&mut state, now);
    state.settle(
        &occurrence,
        "complete",
        "CI is running",
        judged("wait", revision, &[]),
        now,
    );
    assert!(state.goal.as_ref().unwrap().parked.is_some());

    state.unwait_goal(now);
    assert!(state.goal.as_ref().unwrap().parked.is_none());
    assert_eq!(state.next_due_ms, Some(now));

    state.pause_goal(now);
    assert_eq!(state.status, LoopStatus::Paused);
    assert!(state.goal.as_ref().unwrap().parked.is_none());

    state.resume_goal(now).unwrap();
    assert_eq!(state.status, LoopStatus::Running);

    state.clear_goal(now);
    assert!(state.goal.is_none());
    assert_eq!(state.status, LoopStatus::Stopped);
    assert!(state.control_goal_snapshot().is_none());

    // Goal controls leave a plain loop alone.
    let mut plain = LoopState::new(spec(Some(1_000), None, false), now);
    plain.pause_goal(now);
    plain.unwait_goal(now);
    plain.resume_goal(now).unwrap();
    plain.clear_goal(now);
    assert_eq!(plain.status, LoopStatus::Running);
    assert!(plain.goal.is_none());
}
