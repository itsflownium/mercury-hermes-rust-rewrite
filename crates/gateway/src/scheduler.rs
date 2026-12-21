//! Gateway-owned scheduler. Durable claim, authority admission and publication
//! are separately reconciled by the run identity after an owner restart.
use super::*;
use mercury_engine::cron::{self, Claim, DeliveryStatus, Outcome, RunDelivery, RunStatus, Store};
use std::collections::{BTreeMap, HashSet};
use tokio::sync::mpsc;

pub(super) fn start(shared: Arc<Shared>, store: Store) -> JoinHandle<()> {
    let settlement = shared.admitted_operations.token();
    tokio::spawn(async move {
        let _settlement = settlement;
        let mut interval = tokio::time::interval(Duration::from_secs(15));
        let (done_tx, mut done_rx) = mpsc::unbounded_channel::<(String, bool)>();
        let mut active = HashSet::new();
        let mut workers: Vec<JoinHandle<()>> = Vec::new();
        let mut loop_checked_through = i64::MIN;
        let mut checked_at = chrono::Utc::now();
        loop {
            let now = chrono::Utc::now();
            let cron_wait = deadline_wait(&store, checked_at, now);
            let loop_wait = next_loop_deadline(
                loop_deadlines(&shared).unwrap_or_default(),
                loop_checked_through,
            )
            .map(|at| (at - now).to_std().unwrap_or_default())
            .filter(|wait| *wait < Duration::from_secs(15));
            let soonest = cron_wait.into_iter().chain(loop_wait).min();
            let due = async {
                match soonest {
                    Some(wait) => tokio::time::sleep(wait).await,
                    None => std::future::pending().await,
                }
            };
            tokio::select! {
                biased;
                _ = shared.shutdown.cancelled() => break,
                _ = shared.admission_paused.cancelled() => break,
                // A finished run frees its job and a slot. Recheck deadlines
                // which were already due while that slot was occupied.
                Some((id, succeeded)) = done_rx.recv() => {
                    active.remove(&id);
                    if !succeeded { continue; }
                },
                _ = shared.scheduler_notify.notified() => {},
                _ = interval.tick() => {},
                _ = due => {},
            };
            checked_at = chrono::Utc::now();
            // Keep the scan's cutoff. A wakeup that comes due between this scan and the next
            // timer calculation is still eligible for an immediate wake.
            loop_checked_through = checked_at.timestamp_millis();
            if let Err(error) = service_session_loops(&shared, loop_checked_through).await {
                eprintln!("scheduler session loops: {error:#}");
            }
            let claims = claim_due(&shared, &store, checked_at);
            for claim in claims {
                if !active.insert(claim.run.id.clone()) {
                    continue;
                }
                let shared = shared.clone();
                let store = store.clone();
                let done = done_tx.clone();
                workers.retain(|worker| !worker.is_finished());
                workers.push(tokio::spawn(async move {
                    let id = claim.run.id.clone();
                    let result = run(shared, store, claim).await;
                    if let Err(error) = &result {
                        eprintln!("scheduler {id}: {error:#}");
                    }
                    let _ = done.send((id, result.is_ok()));
                }));
            }
        }
        for worker in workers {
            let _ = worker.await;
        }
    })
}

fn next_loop_deadline(
    deadlines: Vec<(String, Option<i64>)>,
    checked_through: i64,
) -> Option<chrono::DateTime<chrono::Utc>> {
    deadlines
        .into_iter()
        .filter_map(|(_, at)| at)
        .filter(|at| *at > checked_through)
        .min()
        .and_then(chrono::DateTime::from_timestamp_millis)
}

fn loop_deadlines(shared: &Shared) -> Result<Vec<(String, Option<i64>)>> {
    let mut deadlines = ConversationWriter::session_loop_deadlines(shared.library.root())?;
    if !deadlines.is_empty() {
        let sessions = shared.library.authority_sessions()?;
        let eligible: HashSet<_> = sessions
            .iter()
            .filter(|summary| session_loop::eligible(summary))
            .map(|summary| summary.id.as_str())
            .collect();
        deadlines.retain(|(id, _)| eligible.contains(id.as_str()));
    }
    Ok(deadlines)
}

pub(super) async fn service_session_loops(
    shared: &Arc<Shared>,
    checked_through: i64,
) -> Result<()> {
    for (id, deadline) in loop_deadlines(shared)? {
        if deadline.is_some_and(|at| at > checked_through) {
            continue;
        }
        let _catalog = tokio::select! {
            biased;
            _ = shared.shutdown.cancelled() => break,
            _ = shared.admission_paused.cancelled() => break,
            guard = shared.catalog_edits.lock() => guard,
        };
        if !shared
            .library
            .session(&id)
            .is_ok_and(|summary| !summary.archived)
        {
            continue;
        }
        let Ok(session) = shared.session(&id).await else {
            continue;
        };
        if let Some(check) = shared.claim_goal_check(&session, checked_through)? {
            drop(_catalog);
            shared.verify_goal_check(&session, check).await?;
            continue;
        }
        let (occurrence, queued) = {
            let view = lock(&session.view);
            if !view.authority.allows_background() {
                continue;
            }
            let Some(state) = &view.authority.session_loop else {
                continue;
            };
            let queued = !view.running
                && state.active.as_ref().is_some_and(|active| {
                    view.authority
                        .receipts
                        .iter()
                        .find(|receipt| receipt.status != "terminal")
                        .is_some_and(|head| {
                            head.status == "queued" && head.loop_occurrence.as_ref() == Some(active)
                        })
                });
            (state.due_for(&session, checked_through), queued)
        };
        if let Some(occurrence) = occurrence {
            // Capacity and provider errors leave the occurrence due for the next poll.
            let _ = shared.submit_loop(session, occurrence).await;
        } else if queued {
            drop(_catalog);
            shared.start_next(session)?;
        }
    }
    Ok(())
}

fn deadline_wait(
    store: &Store,
    checked_at: chrono::DateTime<chrono::Utc>,
    now: chrono::DateTime<chrono::Utc>,
) -> Option<Duration> {
    // Keep a deadline that passed after the last sweep. Already-inspected
    // overdue jobs retry on a poll, notification, or freed slot.
    store
        .next_due_after(checked_at)
        .ok()
        .flatten()
        .map(|at| (at - now).to_std().unwrap_or_default())
        .filter(|wait| *wait < Duration::from_secs(15))
}

fn claim_due(shared: &Shared, store: &Store, now: chrono::DateTime<chrono::Utc>) -> Vec<Claim> {
    let mut claims = match store.gateway_claims() {
        Ok(claims) => claims,
        Err(error) => {
            eprintln!("scheduler recovery: {error:#}");
            vec![]
        }
    };
    let _admissions = lock(&shared.admissions);
    if shared.is_accepting_work() {
        // Script-only jobs never call a model, so a broken model setting must not stop them.
        let model_ready = shared.provider().validate().is_ok();
        let due = store.claim_due_matching(now, |job| model_ready || job.no_agent());
        match due {
            Ok(due) => claims.extend(due),
            Err(error) => eprintln!("scheduler claim: {error:#}"),
        }
    }
    claims
}

async fn session_for(
    shared: &Arc<Shared>,
    store: &Store,
    claim: &Claim,
    workspace: &Path,
    route: &provider_catalog::Selection,
) -> Result<Arc<LiveSession>> {
    let _guard = shared.creates.lock().await;
    // Freeze the selection that passed prepare_job. The profile default may
    // already have changed while waiting for the session creation lock.
    let pinned = if claim.job.provider_pinned() {
        Some(route.admission_endpoint()?)
    } else {
        None
    };
    let id = if let Some(id) = &claim.run.gateway_session {
        id.clone()
    } else {
        let _admissions = lock(&shared.admissions);
        shared
            .require_admission()
            .map_err(|error| anyhow::anyhow!(error.message))?;
        // A background chat: it never takes over the user's open "New chat" or the profile's
        // default project, and a retry after a crash finds the same chat by its run.
        let mut settings = Settings {
            source: "scheduled".into(),
            cwd: Some(workspace.to_owned()),
            model: Some(route.config.model.clone()),
            model_endpoint: pinned.clone(),
            ..Default::default()
        };
        if pinned.is_some() {
            settings
                .generation_options
                .provider_group
                .clone_from(&route.group);
        }
        let summary = shared.library.create_background_session(
            &format!("Run · {}", claim.job.title()),
            &format!("scheduled-run:{}", claim.run.id),
            |summary| settings.save(&summary.directory),
        )?;
        store.bind_gateway_session(&claim.run.id, &summary.id)?;
        summary.id
    };
    let session = shared
        .session(&id)
        .await
        .map_err(|error| anyhow::anyhow!(error.message))?;
    if let Some(expected) = pinned {
        let _admissions = lock(&shared.admissions);
        let mut settings = lock(&session.settings);
        let config = lock(&session.config);
        ensure!(
            settings.generation_options.provider_group == route.group
                && config.model == route.config.model
                && provider_catalog::ModelEndpoint::new(expected.id.clone(), &config)? == expected,
            "The scheduled provider changed after preparation"
        );
        if let Some(saved) = &settings.model_endpoint {
            ensure!(
                saved == &expected,
                "The scheduled provider changed after preparation"
            );
        } else {
            // Older gateways could bind the chat before saving a provider
            // endpoint. Only upgrade the untouched chat for this occurrence.
            let view = lock(&session.view);
            ensure!(
                settings.source == "scheduled"
                    && settings.cwd.as_deref() == Some(workspace)
                    && settings.model.as_ref() == Some(&route.config.model)
                    && view.authority.receipts.is_empty()
                    && view.history.turns.is_empty(),
                "Cannot recover the original scheduled chat"
            );
            let mut upgraded = settings.clone();
            upgraded.model_endpoint = Some(expected);
            upgraded.save(&session.dir)?;
            *settings = upgraded;
        }
    }
    Ok(session)
}

fn prepare_workspace(store: &Store, claim: &Claim, config: &mut Config) -> Result<PathBuf> {
    let workspace = cron::prepare_job(store, claim, config)?;
    let workspace = workspace
        .canonicalize()
        .context("Could not open the scheduled working directory")?;
    ensure!(
        workspace.is_dir(),
        "Scheduled working directory must be a folder"
    );
    Ok(workspace)
}

struct SavedAdmission {
    receipt: Receipt,
    turn: Option<mercury_engine::Turn>,
}

fn saved_admission(
    shared: &Shared,
    claim: &Claim,
    submission: &str,
) -> Result<Option<SavedAdmission>> {
    let Some(id) = &claim.run.gateway_session else {
        return Ok(None);
    };
    let record = read_record(&shared.library.session_dir(id)?)?;
    Ok(record.authority.as_ref().and_then(|authority| {
        authority
            .receipts
            .iter()
            .find(|receipt| receipt.input_id.as_deref() == Some(submission))
            .map(|receipt| SavedAdmission {
                receipt: receipt.clone(),
                turn: receipt
                    .turn_index
                    .and_then(|index| record.history.turns.get(index).cloned()),
            })
    }))
}

impl Shared {
    pub(super) fn drain_scheduler_pending(&self) -> Result<bool> {
        for claim in self.scheduler.gateway_claims()? {
            let submission = format!("cron:{}", claim.run.id);
            if saved_admission(self, &claim, &submission)?.is_some_and(|saved| {
                matches!(saved.receipt.status.as_str(), "started" | "terminal")
            }) {
                return Ok(true);
            }
        }
        Ok(false)
    }
}

fn fail_unadmitted(store: &Store, claim: &Claim, error: impl std::fmt::Display) -> Result<()> {
    let outcome = if store.cancellation_requested(&claim.run.id)? {
        Outcome::Cancelled {
            reason: "Stopped by the user".into(),
        }
    } else {
        Outcome::Failed {
            error: error.to_string(),
        }
    };
    store.finish(claim, outcome, chrono::Utc::now())
}

async fn wait_for_turn(
    shared: &Arc<Shared>,
    store: &Store,
    claim: &Claim,
    session: &Arc<LiveSession>,
    submission: &str,
) -> Result<Option<SavedAdmission>> {
    loop {
        if shared.shutdown.is_cancelled() {
            return Ok(None);
        }
        let cancellation_requested = store.cancellation_requested(&claim.run.id).unwrap_or(true);
        let (finished, cancelled_queued, deferred) = {
            let mut view = lock(&session.view);
            let index = view
                .authority
                .receipts
                .iter()
                .position(|receipt| receipt.input_id.as_deref() == Some(submission))
                .context("Scheduled admission is missing")?;
            let receipt = &view.authority.receipts[index];
            // A completed run can share its chat with later user work. Its
            // cancellation flag must never reach that work's token.
            let mut cancelled_queued = false;
            if cancellation_requested && matches!(receipt.status.as_str(), "queued" | "parked") {
                let mut next = view.authority.clone();
                next.receipts[index].status = "terminal".into();
                next.receipts[index].outcome = Some("cancelled".into());
                next.persist(&session.writer, None)?;
                view.authority = next;
                view.revision += 1;
                cancelled_queued = true;
            } else if cancellation_requested
                && receipt.status == "started"
                && view.current_admission.as_deref() == Some(receipt.id.as_str())
            {
                if let Some(cancel) = &view.cancel {
                    cancel.cancel();
                }
            }
            let receipt = &view.authority.receipts[index];
            let finished = (receipt.status == "terminal").then(|| SavedAdmission {
                receipt: receipt.clone(),
                turn: receipt
                    .turn_index
                    .and_then(|index| view.history.turns.get(index).cloned()),
            });
            let deferred = !shared.is_accepting_work() && receipt.status != "started";
            (finished, cancelled_queued, deferred)
        };
        if cancelled_queued {
            shared.emit(session, "session.info", shared.info(session));
            shared.start_next(session.clone())?;
        }
        if finished.is_some() || deferred {
            return Ok(finished);
        }
        // Unknown external effects remain fenced until explicitly resolved.
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

pub(super) async fn routine_for(
    shared: &Arc<Shared>,
    job_id: &str,
    title: &str,
) -> Result<Arc<LiveSession>> {
    let _guard = shared.creates.lock().await;
    let path = shared.library.root().join("routine-chats.json");
    let mut index: BTreeMap<String, String> = match fs::read(&path) {
        Ok(bytes) => serde_json::from_slice(&bytes)?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => BTreeMap::new(),
        Err(error) => return Err(error.into()),
    };
    let summary = match index
        .get(job_id)
        .and_then(|id| shared.library.session(id).ok())
        .filter(|s| !s.archived)
    {
        Some(summary) => summary,
        None => {
            // Derive each successor from its predecessor so a retry finds the same replacement.
            let mut predecessor = index.get(job_id).cloned();
            let title = format!("Routine · {title}");
            let summary = loop {
                let key = match &predecessor {
                    Some(id) => format!("routine-chat:{job_id}:after:{id}"),
                    None => format!("routine-chat:{job_id}"),
                };
                let summary = shared
                    .library
                    .create_background_session(&title, &key, |_| Ok(()))?;
                if !summary.archived {
                    break summary;
                }
                predecessor = Some(summary.id);
            };
            index.insert(job_id.to_owned(), summary.id.clone());
            let mut temp = NamedTempFile::new_in(shared.library.root())?;
            serde_json::to_writer_pretty(&mut temp, &index)?;
            temp.as_file().sync_all()?;
            temp.persist(&path)?;
            summary
        }
    };
    shared
        .session(&summary.id)
        .await
        .map_err(|error| anyhow::anyhow!(error.message))
}

enum RoutinePublication {
    Deferred,
    Settled(Option<RunDelivery>),
    DeliveryHeld(&'static str),
}

fn delivery_checkpoint(
    route: &str,
    notification: messaging::RouteNotification,
) -> Result<RunDelivery> {
    let (status, intent_id) = match notification {
        messaging::RouteNotification::Queued { intent_id } => {
            (DeliveryStatus::Queued, Some(intent_id))
        }
        messaging::RouteNotification::Held { intent_id } => (DeliveryStatus::Held, Some(intent_id)),
        messaging::RouteNotification::MissingRoute => (DeliveryStatus::MissingRoute, None),
        messaging::RouteNotification::NoOutput => {
            anyhow::bail!("Scheduled publication has no saved output")
        }
    };
    Ok(RunDelivery {
        route: route.to_owned(),
        status,
        intent_id,
    })
}

async fn publish_routine_turn(
    shared: &Arc<Shared>,
    store: &Store,
    claim: &Claim,
    turn: &mercury_engine::Turn,
    notification: Option<(&str, &str)>,
) -> Result<RoutinePublication> {
    let producer = ("cron", &claim.run.id);
    let source = format!("cron:{}", claim.run.id);
    loop {
        if shared.shutdown.is_cancelled() {
            return Ok(RoutinePublication::Deferred);
        }
        {
            // Select and publish together with respect to catalog archive and delete operations.
            let _catalog = shared.catalog_edits.lock().await;
            let routine = if let Some(id) = &claim.run.gateway_routine_session {
                match shared.session(id).await {
                    Ok(session) => session,
                    Err(error) if error.data["reason"] == "not_found" => {
                        let Some((route, _)) = notification else {
                            return Ok(RoutinePublication::Settled(None));
                        };
                        let Some(saved) = shared
                            .messaging
                            .existing_route_notification(route, &producer)?
                        else {
                            return Ok(RoutinePublication::DeliveryHeld(
                                "The result remains in the run conversation. Channel delivery was held because the routine conversation is unavailable.",
                            ));
                        };
                        return Ok(RoutinePublication::Settled(Some(delivery_checkpoint(
                            route, saved,
                        )?)));
                    }
                    Err(error) => anyhow::bail!(error.message),
                }
            } else {
                routine_for(shared, &claim.job.id, claim.job.title()).await?
            };
            let id = lock(&routine.summary).id.clone();
            if shared.try_publish_background_turn(&routine, &source, turn, || {
                // Save the chosen destination before writing the receipt so recovery follows it.
                if claim.run.gateway_routine_session.is_none() {
                    store.bind_gateway_routine(&claim.run.id, &id)?;
                }
                Ok(())
            })? {
                let delivery = if let Some((route, output)) = notification {
                    // Handoff uses this same lock. Once it wins, any existing
                    // outbox intent can drain but this run cannot create one.
                    let view = lock(&routine.view);
                    let sent = if view.authority.allows_background() {
                        Some(
                            shared
                                .messaging
                                .notify_route(route, &producer, output.to_owned())?,
                        )
                    } else {
                        shared
                            .messaging
                            .existing_route_notification(route, &producer)?
                    };
                    let Some(sent) = sent else {
                        return Ok(RoutinePublication::DeliveryHeld(
                            "The routine result was saved. Channel delivery was held because the routine conversation changed ownership.",
                        ));
                    };
                    Some(delivery_checkpoint(route, sent)?)
                } else {
                    None
                };
                shared.emit(&routine, "session.info", shared.info(&routine));
                return Ok(RoutinePublication::Settled(delivery));
            }
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

/// Whether the chat a run was bound to is gone from the catalog, as opposed to briefly unreadable.
fn chat_removed(shared: &Shared, id: &str) -> Result<bool> {
    if shared.library.session(id).is_ok() {
        return Ok(false);
    }
    Ok(!shared
        .library
        .authority_sessions()?
        .iter()
        .any(|summary| summary.id == id))
}

/// Marks a cron run as owned by a live scheduler task for its whole
/// execution, so `cron.recover` never settles healthy in-flight work (a
/// script job begins before its chat binds and looks abandoned).
struct ActiveRunGuard {
    shared: Arc<Shared>,
    id: String,
}

impl ActiveRunGuard {
    fn register(shared: Arc<Shared>, id: String) -> Self {
        lock(&shared.active_cron_runs).insert(id.clone());
        Self { shared, id }
    }
}

impl Drop for ActiveRunGuard {
    fn drop(&mut self) {
        lock(&self.shared.active_cron_runs).remove(&self.id);
    }
}

async fn run(shared: Arc<Shared>, store: Store, claim: Claim) -> Result<()> {
    let _active = ActiveRunGuard::register(shared.clone(), claim.run.id.clone());
    if let Some(delivery) = claim
        .run
        .delivery
        .as_ref()
        .filter(|delivery| delivery.status == DeliveryStatus::Pending)
    {
        if shared.shutdown.is_cancelled() {
            return Ok(());
        }
        if delivery.route == "inbox" {
            store.publish_inbox_delivery(&claim.run.id, chrono::Utc::now())?;
            return Ok(());
        }
        let notification = shared.messaging.notify_route(
            &delivery.route,
            &("cron", &claim.run.id),
            claim.run.output.clone(),
        )?;
        let checkpoint = delivery_checkpoint(&delivery.route, notification)?;
        return store.record_gateway_delivery(
            &claim.run.id,
            checkpoint.status,
            checkpoint.intent_id,
        );
    }

    let submission = format!("cron:{}", claim.run.id);
    // A run whose chat was deleted can neither be watched nor safely submitted again: it ends,
    // as stopped if the user asked for that, so it no longer holds a scheduler slot.
    if let Some(id) = &claim.run.gateway_session
        && chat_removed(&shared, id)?
    {
        let outcome = if store.cancellation_requested(&claim.run.id)? {
            Outcome::Cancelled {
                reason: "Stopped by the user".into(),
            }
        } else {
            Outcome::Failed {
                error: "This run's chat was deleted, so how it ended is unknown".into(),
            }
        };
        return store.finish(&claim, outcome, chrono::Utc::now());
    }
    // Once admitted, the durable receipt is authoritative even if the job or
    // provider configuration or working directory has changed before recovery.
    let saved = saved_admission(&shared, &claim, &submission)?;
    let finished = if saved
        .as_ref()
        .is_some_and(|saved| saved.receipt.status == "terminal")
    {
        saved.expect("terminal admission")
    } else {
        let session = if saved.is_some() {
            // Opening a claimed admission may fail, but that is never permission
            // to resubmit or settle an uncertain external effect.
            shared
                .session(claim.run.gateway_session.as_deref().expect("saved session"))
                .await
                .map_err(|error| anyhow::anyhow!(error.message))?
        } else {
            let outside_agent = cron::has_preflight(&claim.job);
            if outside_agent && claim.run.status != RunStatus::Claimed {
                if let Some(route) = claim.job.deliver.strip_prefix("channel:")
                    && let Some(output) = shared
                        .messaging
                        .notification_text(route, &("cron", &claim.run.id))?
                {
                    return store.finish_gateway_output(&claim, output, chrono::Utc::now());
                }
                // A started script can have effects without an agent receipt.
                // Preserve its run identity and never execute it again after recovery.
                fail_unadmitted(
                    &store,
                    &claim,
                    "Mercury restarted while this job's script was running",
                )?;
                return Ok(());
            }
            if store.cancellation_requested(&claim.run.id)? {
                store.finish(
                    &claim,
                    Outcome::Cancelled {
                        reason: "Stopped by the user".into(),
                    },
                    chrono::Utc::now(),
                )?;
                return Ok(());
            }
            if !shared.is_accepting_work() {
                return Ok(());
            }
            let mut prompt = claim.job.prompt.clone();
            if outside_agent {
                let started = {
                    let _admissions = lock(&shared.admissions);
                    if !shared.is_accepting_work() {
                        return Ok(());
                    }
                    store.begin(&claim, chrono::Utc::now())
                };
                if let Err(error) = started {
                    fail_unadmitted(&store, &claim, format!("{error:#}"))?;
                    return Ok(());
                }
                match cron::preflight_with_cancel(&store, &claim, &shared.admission_paused).await {
                    Ok(cron::Preflight::Agent(text)) => prompt = text,
                    // The monitor's source is as it was: the run is recorded, and nothing is sent.
                    Ok(cron::Preflight::Unchanged) => {
                        store.finish(
                            &claim,
                            Outcome::Completed {
                                output: "No change.".into(),
                            },
                            chrono::Utc::now(),
                        )?;
                        return Ok(());
                    }
                    Ok(cron::Preflight::Done(output)) => {
                        return store.finish_gateway_output(&claim, output, chrono::Utc::now());
                    }
                    Err(error) => {
                        if !shared.is_accepting_work() {
                            return Ok(());
                        }
                        fail_unadmitted(&store, &claim, format!("{error:#}"))?;
                        return Ok(());
                    }
                }
            }
            let mut route = shared.profile_model();
            let workspace = {
                let _admissions = lock(&shared.admissions);
                if !shared.is_accepting_work() {
                    return Ok(());
                }
                prepare_workspace(&store, &claim, &mut route.config)
            };
            let workspace = match workspace {
                Ok(workspace) => workspace,
                Err(error) => {
                    fail_unadmitted(&store, &claim, format!("{error:#}"))?;
                    return Ok(());
                }
            };
            let session = match session_for(&shared, &store, &claim, &workspace, &route).await {
                Ok(session) => session,
                Err(_) if !shared.is_accepting_work() => return Ok(()),
                Err(error) => {
                    fail_unadmitted(&store, &claim, format!("{error:#}"))?;
                    return Ok(());
                }
            };
            if claim.run.status == RunStatus::Claimed && !outside_agent {
                let started = {
                    let _admissions = lock(&shared.admissions);
                    if !shared.is_accepting_work() {
                        return Ok(());
                    }
                    store.begin(&claim, chrono::Utc::now())
                };
                if let Err(error) = started {
                    fail_unadmitted(&store, &claim, format!("{error:#}"))?;
                    return Ok(());
                }
            }
            if let Err(error) = shared
                .submit_background(
                    session.clone(),
                    prompt,
                    submission.clone(),
                    !claim.run.manual,
                    claim.job.provider_pinned().then_some(&route),
                    None,
                )
                .await
            {
                if error.data["reason"] == "owner_draining" {
                    return Ok(());
                }
                // A failed directory sync can follow a successful atomic write.
                // Re-read the receipt before declaring that no work was admitted.
                let record = read_record(&session.dir)?;
                if record.authority.is_some_and(|authority| {
                    authority
                        .receipts
                        .iter()
                        .any(|receipt| receipt.input_id.as_deref() == Some(&submission))
                }) {
                    return Err(anyhow::anyhow!(error.message));
                }
                fail_unadmitted(&store, &claim, error.message)?;
                return Ok(());
            }
            session
        };
        let Some(finished) = wait_for_turn(&shared, &store, &claim, &session, &submission).await?
        else {
            return Ok(());
        };
        finished
    };
    let turn = finished.turn;
    let mut outcome = match &turn {
        Some(turn) => match &turn.status {
            mercury_engine::Status::Complete => Outcome::Completed {
                output: cron::assistant_output(turn),
            },
            mercury_engine::Status::Interrupted => Outcome::Cancelled {
                reason: "Stopped by the user".into(),
            },
            mercury_engine::Status::Failed(error) => Outcome::Failed {
                error: error.clone(),
            },
            mercury_engine::Status::Running => Outcome::Failed {
                error: "Run ended without a terminal status".into(),
            },
        },
        None if finished.receipt.outcome.as_deref() == Some("cancelled") => Outcome::Cancelled {
            reason: "Stopped by the user".into(),
        },
        None => Outcome::Failed {
            error: "Run ended without a conversation turn".into(),
        },
    };
    let notification = match &outcome {
        Outcome::Completed { output } if !output.trim().is_empty() => claim
            .job
            .deliver
            .strip_prefix("channel:")
            .filter(|route| !route.is_empty())
            .map(|route| (route, output.as_str())),
        _ => None,
    };
    let delivery = if let Some(turn) = &turn {
        match publish_routine_turn(&shared, &store, &claim, turn, notification).await {
            Ok(RoutinePublication::Settled(delivery)) => delivery,
            Ok(RoutinePublication::Deferred) => return Ok(()),
            Ok(RoutinePublication::DeliveryHeld(reason)) => {
                outcome = Outcome::Failed {
                    error: reason.into(),
                };
                None
            }
            Err(error) if error.is::<crate::peer_routes::BackgroundRouteChanged>() => {
                outcome = Outcome::Failed {
                    error: "The routine conversation changed ownership before the result could be published".into(),
                };
                None
            }
            Err(error) => return Err(error),
        }
    } else {
        None
    };
    let now = chrono::Utc::now();
    match (outcome, delivery) {
        (Outcome::Completed { output }, Some(delivery)) => {
            store.finish_gateway_publication(&claim, output, delivery, now)
        }
        (Outcome::Completed { output }, None)
            if claim.job.delivers_to_inbox() && !output.trim().is_empty() =>
        {
            store.finish_gateway_inbox(&claim, output, now).map(|_| ())
        }
        (outcome, _) => store.finish(&claim, outcome, now),
    }
}

/// What a boot-time stuck-run scan settled and deliberately left alone.
pub(super) struct StuckRecovery {
    pub scanned: usize,
    pub settled: Vec<String>,
    pub skipped_uncertain: Vec<String>,
    pub skipped_active: Vec<String>,
}

/// Settle Running gateway runs whose chat is missing or deleted, for `cron.recover`.
/// A run with a non-terminal saved admission is uncertain in exactly the sense `run`
/// refuses to resubmit or settle it, so it is skipped untouched; a run whose chat is
/// still present is left for the scheduler loop, which owns its admission.
pub(super) fn recover_stuck_runs(shared: &Shared, store: &Store) -> Result<StuckRecovery> {
    let mut recovery = StuckRecovery {
        scanned: 0,
        settled: Vec::new(),
        skipped_uncertain: Vec::new(),
        skipped_active: Vec::new(),
    };
    for claim in store.gateway_claims()? {
        if claim.run.status != RunStatus::Running {
            continue;
        }
        // Owned by a live scheduler task in this process (e.g. a script job
        // in preflight before its chat binds): healthy work, not abandoned.
        if lock(&shared.active_cron_runs).contains(&claim.run.id) {
            recovery.scanned += 1;
            recovery.skipped_active.push(claim.run.id.clone());
            continue;
        }
        recovery.scanned += 1;
        let submission = format!("cron:{}", claim.run.id);
        // Deleted-chat first, as in `run`: its saved admission can no longer be read.
        let dead = match &claim.run.gateway_session {
            None => true,
            Some(id) => match chat_removed(shared, id) {
                Ok(true) => true,
                Ok(false) => match saved_admission(shared, &claim, &submission) {
                    Ok(Some(saved)) if saved.receipt.status != "terminal" => {
                        recovery.skipped_uncertain.push(claim.run.id.clone());
                        continue;
                    }
                    Ok(_) => false,
                    Err(_) => {
                        recovery.skipped_uncertain.push(claim.run.id.clone());
                        continue;
                    }
                },
                Err(_) => {
                    recovery.skipped_uncertain.push(claim.run.id.clone());
                    continue;
                }
            },
        };
        if !dead {
            continue;
        }
        let error = if claim.run.gateway_session.is_none() {
            "Gateway restarted before this run's chat was bound; how it ended is unknown"
        } else {
            "This run's chat was deleted, so how it ended is unknown"
        };
        let outcome = if store.cancellation_requested(&claim.run.id)? {
            Outcome::Cancelled {
                reason: "Stopped by the user".into(),
            }
        } else {
            Outcome::Failed {
                error: error.into(),
            }
        };
        store.finish(&claim, outcome, chrono::Utc::now())?;
        recovery.settled.push(claim.run.id.clone());
    }
    Ok(recovery)
}

/// The local management surface accepts exact IDs. Never fall back to a
/// similarly named job, or expose script paths and destination credentials.
fn public_job_row(job: &cron::Job) -> Value {
    json!({"id":job.id,"job_id":job.id,"name":job.name,"prompt":job.prompt,"schedule":job.draft().schedule,
        "timezone":job.timezone(),"enabled":job.enabled,"state":job.state,"repeat":job.repeat.times,
        "last_run_at":job.last_run_at,"last_status":job.last_status,"next_run_at":job.next_run_at,
        "import_review_pending":job.import_review_pending()})
}

fn find(store: &cron::Store, id: &str) -> Result<cron::Job, RpcError> {
    store
        .jobs()
        .map_err(RpcError::internal)?
        .into_iter()
        .find(|job| job.id == id)
        .ok_or_else(|| RpcError::new(4004, "not_found", "Scheduled job not found"))
}

pub(super) async fn public_jobs(shared: Arc<Shared>, id: Option<String>) -> RpcResult {
    tokio::task::spawn_blocking(move || {
        if let Some(id) = id {
            let job = find(&shared.scheduler, &id)?;
            return Ok(public_job_row(&job));
        }
        let jobs = shared.scheduler.jobs().map_err(RpcError::internal)?;
        Ok(json!({"jobs":jobs.iter().map(public_job_row).collect::<Vec<_>>(),"count":jobs.len()}))
    })
    .await
    .map_err(RpcError::internal)?
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct PublicJobDraft {
    #[serde(default)]
    name: String,
    prompt: String,
    schedule: String,
    timezone: Option<String>,
    repeat: Option<u32>,
    #[serde(default)]
    paused: bool,
}

pub(super) enum JobOperation {
    Create(PublicJobDraft),
    CreateInbox {
        key: String,
        name: String,
        prompt: String,
        schedule: String,
    },
    Pause(String),
    Resume(String),
    Remove(String),
    Trigger(String, String),
}

fn apply_public_job(shared: &Shared, operation: JobOperation) -> RpcResult {
    let store = &shared.scheduler;
    let now = chrono::Utc::now();
    let refused = |error: anyhow::Error| RpcError::new(4001, "job_conflict", error.to_string());
    let id = match operation {
        JobOperation::Create(draft) => {
            let new = cron::Draft {
                name: draft.name,
                prompt: draft.prompt,
                schedule: draft.schedule,
                timezone: draft.timezone.unwrap_or_else(|| "UTC".into()),
                repeat: draft.repeat,
                paused: draft.paused,
                ..Default::default()
            };
            let job = store
                .create(new, now)
                .map_err(|error| RpcError::invalid(error.to_string()))?;
            return Ok(public_job_row(&job));
        }
        JobOperation::CreateInbox {
            key,
            name,
            prompt,
            schedule,
        } => {
            let id = store.create_inbox_routine(&key, name, prompt, schedule, now)
                .map_err(|error| {
                    if error.is::<cron::DraftConflict>() || error.is::<cron::DraftExpired>() {
                        refused(error)
                    } else {
                        RpcError::invalid("Could not save the Inbox routine. Check the schedule, prompt and request ID.")
                    }
                })?;
            return Ok(json!({"job_id":id,"deliver":"inbox"}));
        }
        JobOperation::Pause(id) => {
            find(store, &id)?;
            store.pause(&id, now).map_err(refused)?;
            id
        }
        JobOperation::Resume(id) => {
            find(store, &id)?;
            store.resume(&id, now).map_err(refused)?;
            id
        }
        JobOperation::Remove(id) => {
            find(store, &id)?;
            store.remove(&id).map_err(refused)?;
            return Ok(json!({"job_id":id,"deleted":true}));
        }
        JobOperation::Trigger(id, key) => {
            find(store, &id)?;
            let _admission = lock(&shared.admissions);
            shared.require_admission()?;
            let claim = store.claim_gateway_now(&id, &key, now).map_err(refused)?;
            return Ok(json!({"job_id":id,"run_id":claim.run.id,"status":claim.run.status}));
        }
    };
    Ok(public_job_row(&find(store, &id)?))
}

pub(super) async fn change_job(shared: Arc<Shared>, op: JobOperation) -> RpcResult {
    let permit = shared.admit_operation()?;
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        let value = apply_public_job(&shared, op)?;
        shared.scheduler_notify.notify_one();
        Ok(value)
    })
    .await
    .map_err(RpcError::internal)?
}

#[cfg(test)]
mod tests;
