use super::*;
use iced::futures::StreamExt;
use mercury_engine::cron::Outcome;
use serde_json::json;

fn config() -> Config {
    Config {
        kind: Default::default(),
        commandcode_env_zdr: None,
        cliproxyapi: None,
        base_url: "http://127.0.0.1:1/v1".into(),
        model: "fixture".into(),
        api_key: String::new(),
    }
}

#[test]
fn chinese_template_choices_keep_schedule_ids_when_opening_the_editor() {
    use crate::i18n::{Language, activate};
    let i = crate::routines::TEMPLATES
        .iter()
        .position(|t| t.key == "custom-reminder")
        .unwrap();
    activate(Some(Language::Traditional));
    let mut scheduled = Scheduled::new();
    let _ = scheduled.update(Action::TemplatePick(i), config());
    let labels = crate::interaction_tests::element_texts(
        scheduled.templates_view().map(crate::Message::Scheduled),
    );
    assert!(
        labels
            .iter()
            .any(|s| s == "本機時間，24 小時制，例如 08:00")
    );
    let days = Choice("weekdays".into());
    assert_eq!(days.to_string(), "工作日");
    for (key, value) in [
        ("recurrence", days.0),
        ("time", "09:00".into()),
        ("what", "Review 週報".into()),
    ] {
        let _ = scheduled.update(Action::TemplateSlot(key.into(), value), config());
    }
    let _ = scheduled.update(Action::TemplateUse, config());
    let editor = scheduled.editor.as_ref().unwrap();
    assert_eq!(editor.draft.name, "自訂提醒");
    assert_eq!(editor.draft.schedule, "0 9 * * 1-5");
    assert_eq!(editor.frequency, Frequency::Weekdays);
    assert!(editor.draft.prompt.contains("Review 週報"));
    activate(None);
}

async fn apply(scheduled: &mut Scheduled, action: Action) {
    let task = scheduled.update(action, config());
    let mut actions = iced_runtime::task::into_stream(task).unwrap();
    while let Some(action) = actions.next().await {
        if let iced_runtime::Action::Output(action) = action {
            let _ = scheduled.update(action, config());
        }
    }
}

async fn apply_task(scheduled: &mut Scheduled, start: impl FnOnce(&mut Scheduled) -> Task<Action>) {
    let task = start(scheduled);
    let mut actions = iced_runtime::task::into_stream(task).unwrap();
    while let Some(action) = actions.next().await {
        if let iced_runtime::Action::Output(action) = action {
            let _ = scheduled.update(action, config());
        }
    }
}

async fn refresh(scheduled: &mut Scheduled) {
    apply(scheduled, Action::Refresh).await;
}

#[tokio::test]
async fn activating_an_import_uses_the_reviewed_revision_and_local_profile_model() {
    let directory = tempfile::tempdir().unwrap();
    let store = Store::open_gateway(directory.path()).unwrap();
    let job = store
        .stage_import(
            Draft {
                prompt: "Summarize".into(),
                model: Some("old".into()),
                provider: Some("prior".into()),
                schedule: "every 30m".into(),
                ..Draft::default()
            },
            Utc::now(),
        )
        .unwrap();
    let mut scheduled = Scheduled::new();
    scheduled.profile = Some(directory.path().to_owned());
    scheduled.store = Some(Store::open_view(directory.path()).unwrap());
    refresh(&mut scheduled).await;
    assert!(scheduled.jobs[0].import_review_pending());
    let action = Action::ActivateLocal(job.id, job.definition_revision);
    apply(&mut scheduled, action).await;
    refresh(&mut scheduled).await;
    let saved = &scheduled.jobs[0];
    assert!(saved.enabled && saved.next_run_at.is_some());
    assert_eq!(saved.deliver, "local");
    assert!(saved.model.is_none() && saved.provider.is_none());
}

#[tokio::test]
async fn sidebar_history_keeps_each_routines_runs_when_another_is_selected() {
    let directory = tempfile::tempdir().unwrap();
    let store = Store::open_gateway(directory.path()).unwrap();
    let now = cron::instant("2026-12-01T09:00:00Z").unwrap();
    let first = store
        .create(
            Draft {
                prompt: "First routine".into(),
                ..Draft::default()
            },
            now,
        )
        .unwrap();
    let second = store
        .create(
            Draft {
                prompt: "Second routine".into(),
                ..Draft::default()
            },
            now,
        )
        .unwrap();
    let first_run = store
        .claim_gateway_now(&first.id, "first-run", now)
        .unwrap();
    store
        .finish(
            &first_run,
            Outcome::Completed {
                output: "first result".into(),
            },
            now,
        )
        .unwrap();
    let second_run = store
        .claim_gateway_now(&second.id, "second-run", now)
        .unwrap();
    store
        .finish(
            &second_run,
            Outcome::Completed {
                output: "second result".into(),
            },
            now,
        )
        .unwrap();

    let mut scheduled = Scheduled::new();
    scheduled.store = Some(Store::open_view(directory.path()).unwrap());
    apply(&mut scheduled, Action::Select(first.id.clone())).await;
    assert_eq!(scheduled.selected.as_deref(), Some(first.id.as_str()));
    assert_eq!(
        scheduled.recent_runs(&first.id, 5),
        vec![(first_run.run.id.clone(), cron::stamp(now))]
    );
    assert_eq!(
        scheduled.recent_runs(&second.id, 5),
        vec![(second_run.run.id.clone(), cron::stamp(now))]
    );
    assert_eq!(scheduled.runs_for(&first.id).len(), 1);
    assert_eq!(scheduled.runs_for(&second.id).len(), 1);

    let later = now + chrono::Duration::minutes(1);
    let latest = store
        .claim_gateway_now(&second.id, "second-again", later)
        .unwrap();
    store
        .finish(
            &latest,
            Outcome::Completed {
                output: "new result".into(),
            },
            later,
        )
        .unwrap();
    apply(&mut scheduled, Action::Tick).await;
    assert_eq!(scheduled.selected.as_deref(), Some(first.id.as_str()));
    assert_eq!(
        scheduled.recent_runs(&second.id, 1),
        vec![(latest.run.id.clone(), cron::stamp(later))]
    );
    assert_eq!(
        scheduled.recent_runs(&second.id, 5),
        vec![
            (latest.run.id, cron::stamp(later)),
            (second_run.run.id, cron::stamp(now))
        ]
    );

    apply(&mut scheduled, Action::Select(second.id.clone())).await;
    assert_eq!(
        scheduled.recent_runs(&first.id, 5),
        vec![(first_run.run.id, cron::stamp(now))]
    );
    assert_eq!(scheduled.runs_for(&first.id).len(), 1);
    assert_eq!(scheduled.runs_for(&second.id).len(), 2);
}

#[tokio::test]
async fn morning_briefing_checks_the_current_profiles_optional_skill_at_save_time() {
    use mercury_engine::skill_catalog::{self, WORKSPACE_ID};
    let home = tempfile::tempdir().unwrap();
    let root = home.path();
    let other = tempfile::tempdir().unwrap();
    let store = Store::open_gateway(root).unwrap();
    let mut scheduled = Scheduled::new();
    scheduled.store = Some(Store::open_view(root).unwrap());
    scheduled.profile = Some(root.to_owned());
    let i = crate::routines::TEMPLATES
        .iter()
        .position(|t| t.key == "morning-brief")
        .unwrap();
    let _ = scheduled.update(Action::New, config());
    let _ = scheduled.update(Action::TemplatePick(i), config());
    let _ = scheduled.update(Action::TemplateUse, config());
    let prompt = scheduled.editor.as_ref().unwrap().prompt.text();
    assert!(prompt.contains(WORKSPACE_ID));
    assert!(!prompt.contains("references/daily-brief.md"));
    skill_catalog::install(other.path(), WORKSPACE_ID)
        .await
        .unwrap();
    let [current, previous] = skill_catalog::workspace_ids();
    assert_ne!(current, previous);
    assert_eq!(
        scheduled.editor.as_ref().unwrap().draft.required_skills,
        [current]
    );
    for expected in ["Install ", "disabled"] {
        for id in [current, previous] {
            scheduled.editor.as_mut().unwrap().draft.required_skills = vec![id.to_owned()];
            let draft = "Review today's calendar";
            scheduled.editor.as_mut().unwrap().prompt = text_editor::Content::with_text(&draft);
            apply(&mut scheduled, Action::Save).await;
            assert!(scheduled.error.as_deref().unwrap().contains(expected));
            assert!(store.jobs().unwrap().is_empty());
            assert_eq!(scheduled.editor.as_ref().unwrap().prompt.text(), draft);
        }
        if expected == "Install " {
            // An older profile keeps the document under its original catalog key.
            let saved =
                serde_json::json!({"installed":{(previous):"Legacy briefing instructions"}});
            std::fs::write(root.join("desktop-skills.json"), saved.to_string()).unwrap();
            skill_catalog::enable(root, WORKSPACE_ID, false).unwrap();
        }
    }
    skill_catalog::enable(root, WORKSPACE_ID, true).unwrap();
    apply(&mut scheduled, Action::Save).await;
    assert!(scheduled.error.is_none(), "{:?}", scheduled.error);
    assert!(scheduled.editor.is_none());
    let jobs = store.jobs().unwrap();
    assert_eq!(jobs.len(), 1);
    assert_eq!(jobs[0].prompt, "Review today's calendar");
    let required = jobs[0].draft().required_skills;
    assert_eq!(required, [previous]);
    assert!(crate::routines::check_setup(Some(root), &required).is_ok());
    skill_catalog::remove(root, WORKSPACE_ID).unwrap();
    assert!(crate::routines::check_setup(Some(root), &required).is_err());
    assert!(crate::routines::check_setup(None, &required).is_err());
    assert!(crate::routines::check_setup(None, &[]).is_ok());
    assert!(crate::routines::check_setup(Some(root), &["other/skill".into()]).is_err());

    let _ = scheduled.update(Action::Scratch, config());
    let unrelated = format!("Write about Google Workspace and catalog:{current}");
    scheduled.editor.as_mut().unwrap().prompt = text_editor::Content::with_text(&unrelated);
    apply(&mut scheduled, Action::Save).await;
    assert!(scheduled.error.is_none(), "{:?}", scheduled.error);
    let jobs = store.jobs().unwrap();
    let scratch = jobs.iter().find(|j| j.prompt == unrelated).unwrap();
    assert!(scratch.draft().required_skills.is_empty());
}

#[tokio::test]
async fn save_paused_creates_one_waiting_routine_and_keeps_a_failed_draft() {
    let directory = tempfile::tempdir().unwrap();
    let store = Store::open_gateway(directory.path()).unwrap();
    let mut scheduled = Scheduled::new();
    scheduled.profile = Some(directory.path().to_owned());
    scheduled.store = Some(Store::open_view(directory.path()).unwrap());
    let _ = scheduled.update(Action::Scratch, config());

    // A save that fails keeps the editor, its text and its draft key.
    apply(&mut scheduled, Action::SavePaused).await;
    assert!(scheduled.error.is_some(), "an empty prompt is refused");
    let key = scheduled
        .editor
        .as_ref()
        .unwrap()
        .draft_key
        .clone()
        .expect("the first attempt names the draft");
    assert!(store.jobs().unwrap().is_empty());
    scheduled.editor.as_mut().unwrap().prompt =
        text_editor::Content::with_text("Summarize the inbox");
    scheduled.editor.as_mut().unwrap().draft.schedule = "* * * * *".into();

    // The reply to the first save is lost: the editor is still open when the user saves again.
    let lost = scheduled.update(Action::SavePaused, config());
    let mut replies = iced_runtime::task::into_stream(lost).unwrap();
    let Some(iced_runtime::Action::Output(Action::Saved(_, Ok(first)))) = replies.next().await
    else {
        panic!("the first save commits");
    };
    scheduled.busy = false;
    assert_eq!(
        scheduled.editor.as_ref().unwrap().draft_key.as_deref(),
        Some(key.as_str())
    );
    apply(&mut scheduled, Action::SavePaused).await;
    assert!(scheduled.error.is_none(), "{:?}", scheduled.error);
    assert!(scheduled.editor.is_none());
    assert_eq!(scheduled.selected.as_deref(), Some(first.id.as_str()));

    let jobs = store.jobs().unwrap();
    assert_eq!(
        jobs.len(),
        1,
        "the retry returned the routine the first attempt saved"
    );
    assert_eq!(
        (
            jobs[0].enabled,
            jobs[0].state.as_str(),
            jobs[0].next_run_at.as_deref()
        ),
        (false, "paused", None)
    );
    assert!(
        store
            .claim_due(Utc::now() + chrono::Duration::minutes(5))
            .unwrap()
            .is_empty(),
        "it waits for Resume"
    );

    // Create still schedules, and an existing routine has no paused save.
    let _ = scheduled.update(Action::Scratch, config());
    scheduled.editor.as_mut().unwrap().prompt = text_editor::Content::with_text("Check the build");
    scheduled.editor.as_mut().unwrap().model = " routine-model ".into();
    apply(&mut scheduled, Action::Save).await;
    let created = store
        .jobs()
        .unwrap()
        .into_iter()
        .find(|job| job.prompt == "Check the build")
        .unwrap();
    assert!(created.enabled && created.next_run_at.is_some());
    assert_eq!(
        created.model.as_deref(),
        Some("routine-model"),
        "a typed model is saved trimmed"
    );
    assert_eq!(jobs[0].model, None, "an empty model field saves none");
    scheduled.jobs = store.jobs().unwrap();
    let _ = scheduled.update(Action::Edit(created.id.clone()), config());
    apply(&mut scheduled, Action::SavePaused).await;
    let edited = store
        .jobs()
        .unwrap()
        .into_iter()
        .find(|job| job.id == created.id)
        .unwrap();
    assert!(
        edited.enabled,
        "saving an existing routine keeps it scheduled"
    );
    assert_eq!(store.jobs().unwrap().len(), 2);

    // A draft held for more than a day says so once, and the next save starts a new one.
    let _ = scheduled.update(Action::Scratch, config());
    let editor = scheduled.editor.as_mut().unwrap();
    editor.prompt = text_editor::Content::with_text("Read the news");
    let made = (Utc::now() - chrono::Duration::hours(25)).timestamp_millis();
    editor.draft_key = Some(format!(
        "{:08x}-{:04x}-7a52-8a0e-9c1d3f2a6b7c",
        made >> 16,
        made & 0xffff
    ));
    let _ = scheduled.update(Action::SavePaused, config());
    assert!(
        scheduled
            .error
            .as_deref()
            .is_some_and(|error| error.contains("waited too long")),
        "{:?}",
        scheduled.error
    );
    assert!(scheduled.editor.as_ref().unwrap().draft_key.is_none());
    assert_eq!(store.jobs().unwrap().len(), 2);
    apply(&mut scheduled, Action::SavePaused).await;
    assert!(scheduled.error.is_none(), "{:?}", scheduled.error);
    assert_eq!(
        store
            .jobs()
            .unwrap()
            .iter()
            .filter(|job| job.prompt == "Read the news" && !job.enabled)
            .count(),
        1
    );

    // The missed-run choice is part of the draft that is saved.
    let _ = scheduled.update(Action::Scratch, config());
    let choice = |scheduled: &Scheduled| scheduled.editor.as_ref().unwrap().draft.catch_up;
    for (picked, saved) in [
        (CatchUp::Run, Some(true)),
        (CatchUp::Skip, Some(false)),
        (CatchUp::Default, None),
        (CatchUp::Skip, Some(false)),
    ] {
        let _ = scheduled.update(Action::CatchUp(picked), config());
        assert_eq!(choice(&scheduled), saved);
    }

    // While another change is in flight, neither save starts a second one.
    let _ = scheduled.update(Action::Scratch, config());
    scheduled.editor.as_mut().unwrap().prompt = text_editor::Content::with_text("Sent twice");
    scheduled.busy = true;
    for save in [Action::Save, Action::SavePaused] {
        let ignored = scheduled.update(save, config());
        assert!(
            iced_runtime::task::into_stream(ignored).is_none(),
            "a busy screen starts no save"
        );
    }
    assert!(scheduled.editor.as_ref().unwrap().draft_key.is_none());
    assert!(
        store
            .jobs()
            .unwrap()
            .iter()
            .all(|job| job.prompt != "Sent twice")
    );
}

#[tokio::test]
async fn a_profile_switch_during_a_paused_save_changes_only_the_first_profile() {
    let (first, second) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let mut scheduled = Scheduled::new();
    scheduled.profile = Some(first.path().to_owned());
    scheduled.store = Some(Store::open_view(first.path()).unwrap());
    let _ = scheduled.update(Action::Scratch, config());
    scheduled.editor.as_mut().unwrap().prompt =
        text_editor::Content::with_text("Summarize the inbox");
    let saving = scheduled.update(Action::SavePaused, config());

    // The user switches profile and starts another routine before the save answers.
    apply_task(&mut scheduled, |scheduled| {
        scheduled.reset(Some(second.path().to_owned()), None)
    })
    .await;
    let _ = scheduled.update(Action::Scratch, config());
    scheduled.editor.as_mut().unwrap().prompt =
        text_editor::Content::with_text("Second profile draft");

    let mut replies = iced_runtime::task::into_stream(saving).unwrap();
    while let Some(reply) = replies.next().await {
        if let iced_runtime::Action::Output(action) = reply {
            let _ = scheduled.update(action, config());
        }
    }
    assert_eq!(
        scheduled.editor.as_ref().unwrap().prompt.text(),
        "Second profile draft",
        "the late reply leaves the new editor open"
    );
    assert!(scheduled.selected.is_none() && !scheduled.busy);
    assert_eq!(
        Store::open_gateway(first.path())
            .unwrap()
            .jobs()
            .unwrap()
            .len(),
        1
    );
    assert!(
        Store::open_gateway(second.path())
            .unwrap()
            .jobs()
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn choosing_local_delivery_changes_where_the_saved_job_sends_results() {
    let directory = tempfile::tempdir().unwrap();
    let store = Store::open_gateway(directory.path()).unwrap();
    let channel = format!("channel:route-{}", "a".repeat(64));
    let job = store
        .create(
            Draft {
                prompt: "Summarize".into(),
                deliver: channel.clone(),
                ..Draft::default()
            },
            Utc::now(),
        )
        .unwrap();
    let mut scheduled = Scheduled::new();
    scheduled.store = Some(Store::open_view(directory.path()).unwrap());
    scheduled.jobs = vec![job.clone()];
    let _ = scheduled.update(Action::Edit(job.id), config());
    assert_eq!(scheduled.editor.as_ref().unwrap().draft.deliver, channel);
    let _ = scheduled.update(Action::Delivery("local".into()), config());
    let save = scheduled.update(Action::Save, config());
    let mut actions = iced_runtime::task::into_stream(save).unwrap();
    assert!(matches!(
        actions.next().await,
        Some(iced_runtime::Action::Output(Action::Saved(_, Ok(job)))) if job.deliver == "local"
    ));
    assert_eq!(store.jobs().unwrap()[0].deliver, "local");
}

#[tokio::test]
async fn a_routine_the_gateway_runs_shows_as_running_until_it_finishes() {
    let directory = tempfile::tempdir().unwrap();
    let store = Store::open_gateway(directory.path()).unwrap();
    let now = Utc::now();
    let job = store
        .create(
            Draft {
                name: "Long check".into(),
                script: "check.py".into(),
                no_agent: true,
                ..Draft::default()
            },
            now,
        )
        .unwrap();
    let mut scheduled = Scheduled::new();
    scheduled.profile = Some(directory.path().to_owned());
    scheduled.store = Some(Store::open_view(directory.path()).unwrap());
    refresh(&mut scheduled).await;
    assert_eq!(scheduled.running_for(&job.id), None);
    let claim = store
        .claim_gateway_now(&job.id, "request", now - chrono::Duration::seconds(90))
        .unwrap();
    refresh(&mut scheduled).await;
    assert!(
        scheduled
            .running_for(&job.id)
            .is_some_and(|secs| secs >= 90),
        "{:?}",
        scheduled.running_for(&job.id)
    );
    assert!(scheduled.live(&job.id).is_some());
    assert_eq!(
        super::super::routines::classify(
            &scheduled.jobs[0],
            scheduled.running_for(&job.id).is_some(),
            now
        )
        .1,
        "Running"
    );
    store
        .finish(
            &claim,
            Outcome::Completed {
                output: "done".into(),
            },
            now,
        )
        .unwrap();
    refresh(&mut scheduled).await;
    assert_eq!(scheduled.running_for(&job.id), None);
    assert_eq!(scheduled.live(&job.id), None);
}

#[tokio::test]
async fn completed_script_trigger_clears_request_and_shows_saved_output() {
    let directory = tempfile::tempdir().unwrap();
    let store = Store::open_gateway(directory.path()).unwrap();
    let now = Utc::now();
    let job = store
        .create(
            Draft {
                name: "Script check".into(),
                script: "check.py".into(),
                no_agent: true,
                ..Draft::default()
            },
            now,
        )
        .unwrap();
    let mut scheduled = Scheduled::new();
    scheduled.profile = Some(directory.path().to_owned());
    scheduled.store = Some(Store::open_view(directory.path()).unwrap());
    let request = scheduled.trigger_identity(&job.id).unwrap();
    let claim = store.claim_gateway_now(&job.id, &request, now).unwrap();
    store
        .finish(
            &claim,
            Outcome::Completed {
                output: "disk ok".into(),
            },
            now,
        )
        .unwrap();
    let result = TriggerResult::from_reply(
        &json!({"run_id":claim.run.id,"session_id":null,"status":"completed","error":null}),
    )
    .unwrap();
    assert_eq!(
        scheduled
            .acknowledge_trigger(&job.id, &request, Ok(result))
            .unwrap(),
        TriggerResult::Completed {
            run_id: claim.run.id.clone()
        }
    );
    assert_ne!(
        scheduled.trigger_identity(&job.id).unwrap(),
        request,
        "another click must start a new run"
    );
    let task = scheduled.update(Action::Refresh, config());
    let mut actions = iced_runtime::task::into_stream(task).unwrap();
    while let Some(action) = actions.next().await {
        if let iced_runtime::Action::Output(action) = action {
            let _ = scheduled.update(action, config());
        }
    }
    assert_eq!(scheduled.selected.as_deref(), Some(job.id.as_str()));
    assert_eq!(scheduled.shown_run.as_deref(), Some(claim.run.id.as_str()));
    let shown = scheduled
        .runs_for(&job.id)
        .iter()
        .find(|run| Some(run.id.as_str()) == scheduled.shown_run.as_deref())
        .unwrap();
    assert_eq!(shown.output, "disk ok");
    assert!(shown.gateway_session.is_none());
}

#[test]
fn failed_trigger_keeps_retry_identity_and_chat_reply_keeps_its_target() {
    let directory = tempfile::tempdir().unwrap();
    let mut scheduled = Scheduled::new();
    scheduled.profile = Some(directory.path().to_owned());
    let request = scheduled.trigger_identity("job").unwrap();
    let failed = TriggerResult::from_reply(
        &json!({"run_id":"failed-run","session_id":null,"status":"failed","error":"script failed"}),
    );
    assert_eq!(
        scheduled.acknowledge_trigger("job", &request, failed),
        Err("script failed".into())
    );
    assert_eq!(scheduled.trigger_identity("job").unwrap(), request);
    assert!(
        scheduled
            .acknowledge_trigger("job", &request, Err("connection lost".into()))
            .is_err()
    );
    assert_eq!(scheduled.trigger_identity("job").unwrap(), request);
    let chat = TriggerResult::from_reply(
        &json!({"run_id":"chat-run","session_id":"run-chat","status":"running"}),
    )
    .unwrap();
    assert_eq!(
        scheduled
            .acknowledge_trigger("job", &request, Ok(chat))
            .unwrap(),
        TriggerResult::Chat("run-chat".into())
    );
    assert_ne!(scheduled.trigger_identity("job").unwrap(), request);
    assert!(scheduled.shown_run.is_none());
    assert!(TriggerResult::from_reply(&json!({"session_id":null,"status":"completed"})).is_err());
}

fn inbox_scheduled(root: &std::path::Path) -> Scheduled {
    let mut scheduled = Scheduled::new();
    scheduled.profile = Some(root.to_owned());
    scheduled.store = Some(Store::open_view(root).unwrap());
    scheduled
}

#[tokio::test]
async fn inbox_lists_delivered_results_and_opens_their_run_and_routine_chats() {
    let directory = tempfile::tempdir().unwrap();
    let store = Store::open_gateway(directory.path()).unwrap();
    let now = Utc::now();
    let job = store
        .create(
            Draft {
                name: "Morning brief".into(),
                prompt: "summarize".into(),
                deliver: "inbox".into(),
                paused: true,
                ..Draft::default()
            },
            now,
        )
        .unwrap();
    let claim = store.claim_gateway_now(&job.id, "inbox-run", now).unwrap();
    store
        .bind_gateway_session(&claim.run.id, "run-chat")
        .unwrap();
    store
        .bind_gateway_routine(&claim.run.id, "routine-chat")
        .unwrap();
    store.begin(&claim, now).unwrap();
    store
        .finish_gateway_inbox(&claim, "the brief".into(), now)
        .unwrap();
    let item = store.inbox_items(10).unwrap().0.remove(0);
    let texts = |element: Element<'_, Action>| {
        crate::interaction_tests::element_texts(element.map(crate::Message::Scheduled))
    };
    let mut scheduled = inbox_scheduled(directory.path());
    refresh(&mut scheduled).await;
    assert!(
        scheduled.inbox.len() == 1
            && scheduled.inbox_unread == 1
            && scheduled.unread_badge().as_deref() == Some("1")
            && !scheduled.inbox_open
    );
    let _ = scheduled.update(Action::InboxView(true), config());
    let rows = texts(scheduled.portal_list(true));
    assert!(
        scheduled.inbox_open
            && rows.iter().any(|l| l == "Morning brief")
            && rows.iter().any(|l| l == "the brief"),
        "{rows:?}"
    );
    assert!(
        texts(scheduled.portal_stage(true))
            .iter()
            .any(|l| l == "Pick a result")
    );
    apply(&mut scheduled, Action::InboxSelect(item.id.clone())).await;
    refresh(&mut scheduled).await;
    assert!(
        scheduled.inbox_open
            && scheduled.inbox_selected.as_deref() == Some(item.id.as_str())
            && scheduled.inbox_unread == 0
            && !store.inbox_items(10).unwrap().0[0].unread
    );
    let detail = texts(scheduled.inbox_stage_body(true));
    for expected in [
        "Morning brief",
        "the brief",
        "Open result chat",
        "Routine chat",
        "Show run",
    ] {
        assert!(
            detail.iter().any(|l| l == expected),
            "{expected}: {detail:?}"
        );
    }
    let _ = scheduled.update(Action::InboxRun("missing".into(), "run".into()), config());
    assert!(
        scheduled.inbox_open,
        "an unknown routine leaves the Inbox open"
    );
    scheduled.templates = true;
    scheduled.template = Some((0, BTreeMap::new()));
    scheduled.template_query = "stale".into();
    apply(
        &mut scheduled,
        Action::InboxRun(job.id.clone(), claim.run.id.clone()),
    )
    .await;
    assert!(
        !scheduled.inbox_open
            && scheduled.selected.as_deref() == Some(job.id.as_str())
            && scheduled.shown_run.as_deref() == Some(claim.run.id.as_str())
    );
    assert!(
        !scheduled.templates && scheduled.template.is_none() && scheduled.template_query.is_empty(),
        "following a run drops a stale template overlay"
    );
    let _ = scheduled.update(Action::InboxView(true), config());
    apply(&mut scheduled, Action::InboxSelect(item.id.clone())).await;
    let _ = scheduled.update(Action::InboxView(false), config());
    assert!(
        !scheduled.inbox_open && scheduled.inbox_selected.is_none(),
        "closing the page drops the open item"
    );
    store.set_inbox_read(&item.id, true, now).unwrap();
    scheduled.inbox_selected = Some("gone".into());
    refresh(&mut scheduled).await;
    assert!(scheduled.inbox_selected.is_none() && scheduled.unread_badge().is_none());

    // The page says what it is showing: an empty Inbox, the loaded state, its header and the New-routine tab switch.
    let blank = tempfile::tempdir().unwrap();
    let mut empty = inbox_scheduled(blank.path());
    refresh(&mut empty).await;
    let _ = empty.update(Action::InboxView(true), config());
    let none = texts(empty.inbox_stage_body(true));
    assert!(
        none.iter().any(|l| l == "No results yet")
            && none
                .iter()
                .any(|l| l.contains("deliver to the profile Inbox")),
        "{none:?}"
    );
    scheduled.inbox_selected = None;
    scheduled.loading = true;
    assert!(
        texts(scheduled.inbox_stage_body(true))
            .iter()
            .any(|l| l == "Pick a result"),
        "a loaded page does not read as loading"
    );
    scheduled.loading = false;
    scheduled.selected = Some(job.id.clone());
    let _ = scheduled.update(Action::InboxView(true), config());
    let stage = texts(scheduled.portal_stage(true));
    assert_eq!(
        stage.iter().filter(|l| *l == "Inbox").count(),
        2,
        "the Inbox header and its tab name it: {stage:?}"
    );
    assert!(
        stage.iter().any(|l| l.contains("1 result ·")),
        "the heading counts Inbox results: {stage:?}"
    );
    let _ = scheduled.update(Action::New, config());
    assert!(
        !scheduled.inbox_open && scheduled.templates,
        "New routine leaves the Inbox for the template picker"
    );
    let _ = scheduled.update(Action::TemplatesClose, config());
    let closed = texts(scheduled.portal_stage(true));
    assert!(
        closed.iter().any(|l| l == "Morning brief"),
        "a selected routine keeps its detail header: {closed:?}"
    );

    // Another routine's delete confirmation or unsaved edit owns the stage: following a result must not replace it.
    let evening = store
        .create(
            Draft {
                name: "Evening digest".into(),
                prompt: "digest".into(),
                paused: true,
                ..Draft::default()
            },
            now,
        )
        .unwrap();
    refresh(&mut scheduled).await;
    scheduled.selected = Some(evening.id.clone());
    let _ = scheduled.update(Action::Delete(evening.id.clone()), config());
    let _ = scheduled.update(Action::InboxView(true), config());
    apply(&mut scheduled, Action::InboxSelect(item.id.clone())).await;
    assert!(
        !texts(scheduled.inbox_stage_body(true))
            .iter()
            .any(|l| l == "Show run"),
        "follow is withheld while a delete confirmation is open"
    );
    let _ = scheduled.update(
        Action::InboxRun(job.id.clone(), claim.run.id.clone()),
        config(),
    );
    assert!(
        scheduled.inbox_open && scheduled.delete.as_deref() == Some(evening.id.as_str()),
        "a delete confirmation blocks following a run"
    );
    let _ = scheduled.update(Action::DeleteCancel, config());
    apply(
        &mut scheduled,
        Action::InboxRun(job.id.clone(), claim.run.id.clone()),
    )
    .await;
    let shown = texts(scheduled.portal_stage(true));
    assert!(
        shown.iter().any(|l| l == "Morning brief") && !shown.iter().any(|l| l == "Delete routine?"),
        "the detail matches the header after the confirmation closes: {shown:?}"
    );
    let _ = scheduled.update(Action::InboxView(true), config());
    apply(&mut scheduled, Action::InboxSelect(item.id.clone())).await;
    let _ = scheduled.update(Action::Edit(evening.id.clone()), config());
    scheduled.editor.as_mut().unwrap().prompt =
        text_editor::Content::with_text("unsaved evening edit");
    let _ = scheduled.update(
        Action::InboxRun(job.id.clone(), claim.run.id.clone()),
        config(),
    );
    assert!(
        scheduled.inbox_open
            && scheduled.editor.as_ref().unwrap().prompt.text() == "unsaved evening edit",
        "an open editor blocks following a run and keeps its draft"
    );
    assert!(
        !texts(scheduled.inbox_stage_body(true))
            .iter()
            .any(|l| l == "Show run"),
        "follow is withheld while an edit is open"
    );
    let _ = scheduled.update(Action::EditorClose, config());
    apply(
        &mut scheduled,
        Action::InboxRun(job.id.clone(), claim.run.id.clone()),
    )
    .await;
    let shown = texts(scheduled.portal_stage(true));
    assert!(
        shown.iter().any(|l| l == "Morning brief")
            && !shown.iter().any(|l| l.contains("Evening digest")),
        "the detail follows the result once the editor closes: {shown:?}"
    );
}

#[tokio::test]
async fn inbox_loads_older_pages_and_keeps_a_result_beyond_the_first_page_across_refresh() {
    let directory = tempfile::tempdir().unwrap();
    let store = Store::open_gateway(directory.path()).unwrap();
    let now = Utc::now();
    let job = store
        .create(
            Draft {
                name: "Digest".into(),
                prompt: "summarize".into(),
                deliver: "inbox".into(),
                paused: true,
                ..Draft::default()
            },
            now,
        )
        .unwrap();
    for i in 0..51i64 {
        let at = now + chrono::Duration::seconds(i);
        let claim = store
            .claim_gateway_now(&job.id, &format!("digest-{i:02}"), at)
            .unwrap();
        store.begin(&claim, at).unwrap();
        store
            .finish_gateway_inbox(&claim, format!("output {i:02}"), at)
            .unwrap();
    }
    let texts = |element: Element<'_, Action>| {
        crate::interaction_tests::element_texts(element.map(crate::Message::Scheduled))
    };
    let mut scheduled = inbox_scheduled(directory.path());
    refresh(&mut scheduled).await;
    assert_eq!(
        (
            scheduled.inbox.len(),
            scheduled.inbox_total,
            scheduled.inbox_next
        ),
        (50, 51, Some(50)),
        "the first page names the next one"
    );
    for item in store.inbox_items(51).unwrap().0.iter().take(50) {
        store.set_inbox_read(&item.id, true, now).unwrap();
    }
    refresh(&mut scheduled).await;
    assert_eq!(
        (
            scheduled.inbox.len(),
            scheduled.inbox_unread,
            scheduled.unread_badge().as_deref()
        ),
        (50, 1, Some("1")),
        "the unread result sits beyond the first page"
    );
    let _ = scheduled.update(Action::InboxView(true), config());
    assert!(
        texts(scheduled.portal_list(true))
            .iter()
            .any(|l| l == "Load older results")
    );
    apply(&mut scheduled, Action::InboxMore).await;
    refresh(&mut scheduled).await;
    assert_eq!(
        (
            scheduled.inbox.len(),
            scheduled.inbox_total,
            scheduled.inbox_next
        ),
        (51, 51, None),
        "the older page arrives"
    );
    assert!(
        !texts(scheduled.portal_list(true))
            .iter()
            .any(|l| l == "Load older results")
    );
    let oldest = scheduled.inbox.last().unwrap().clone();
    assert!(
        oldest.output == "output 00" && oldest.unread,
        "the oldest result is the one that was hidden"
    );
    assert!(
        texts(scheduled.portal_stage(true))
            .iter()
            .any(|l| l.contains("51 results ·")),
        "the heading counts Inbox results, not routines"
    );
    apply(&mut scheduled, Action::InboxSelect(oldest.id.clone())).await;
    refresh(&mut scheduled).await;
    assert!(
        scheduled.inbox_selected.as_deref() == Some(oldest.id.as_str())
            && scheduled.inbox_unread == 0
    );
    assert!(
        !store
            .inbox_items(60)
            .unwrap()
            .0
            .iter()
            .find(|i| i.id == oldest.id)
            .unwrap()
            .unread,
        "reading the older result persists"
    );
    assert!(
        texts(scheduled.inbox_stage_body(true))
            .iter()
            .any(|l| l == "output 00"),
        "the older result stays open after refreshing"
    );
    assert_eq!(
        scheduled.inbox.len(),
        51,
        "a refresh keeps the loaded window"
    );
}
