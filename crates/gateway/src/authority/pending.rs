use super::*;

impl Shared {
    pub(in super::super) fn admission_value(&self, receipt: &Receipt, sid: &str) -> Value {
        if receipt.peer_admission.is_some() {
            receipt.peer_value(&self.profile_id, sid, self.authority_epoch)
        } else {
            receipt.value(&self.profile_id, sid, self.authority_epoch, false)
        }
    }

    pub(super) fn begin(view: &mut View, receipt: &Receipt, cancel: CancellationToken) {
        view.generation = receipt.generation;
        view.running = true;
        view.queued_claim_failure = None;
        view.started = Some(now());
        view.cancel = Some(cancel);
        view.current_admission = Some(receipt.id.clone());
        view.turn_approval_mode = None;
        view.corrections = Some(async_channel::bounded(16));
        view.correction_receipts.clear();
    }

    pub(in super::super) fn start_after_loop_control(
        self: &Arc<Self>,
        session: Arc<LiveSession>,
    ) -> Result<()> {
        self.start_next(session.clone())?;
        self.emit(&session, "session.info", self.info(&session));
        self.scheduler_notify.notify_one();
        Ok(())
    }

    pub(super) fn claim_next(
        &self,
        session: &LiveSession,
        source: QueueClaimSource<'_>,
    ) -> Result<Option<Claim>> {
        let connector_owned = {
            let settings = lock(&session.settings);
            settings.channel_route.is_some() || settings.is_telegram_session()
        };
        if connector_owned {
            return Ok(None);
        }
        self.claim_pending_locked(session, None, source)
    }

    pub(in super::super) fn start_next(self: &Arc<Self>, session: Arc<LiveSession>) -> Result<()> {
        self.start_next_for(session, None)
    }

    pub(in super::super) fn start_next_for(
        self: &Arc<Self>,
        session: Arc<LiveSession>,
        peer: Option<&Peer>,
    ) -> Result<()> {
        let _admissions = lock(&self.admissions);
        if let Some(first) = self.claim_next(&session, QueueClaimSource::NativeWake(peer))? {
            self.register_worker(session, first);
        }
        Ok(())
    }

    pub(in super::super) fn settle_unavailable_hosted_queue(
        &self,
        session: &LiveSession,
        view: &mut View,
    ) -> Result<()> {
        if view
            .authority
            .route
            .check_hosted_execution(self.hosted_rooms)
            .is_ok()
        {
            return Ok(());
        }
        let mut next = view.authority.clone();
        if next.cancel_unavailable_hosted_queue(self.hosted_rooms) {
            next.persist(&session.writer, None)?;
            view.authority = next;
            view.revision += 1;
        }
        Ok(())
    }

    pub(super) fn claim_pending_locked(
        &self,
        session: &LiveSession,
        channel: Option<(&str, ChannelExecution)>,
        source: QueueClaimSource<'_>,
    ) -> Result<Option<Claim>> {
        // Summary preparation and session reads take summary before view. Snapshot
        // it once so neither queue settlement nor the claim reverses that order.
        let summary = lock(&session.summary).clone();
        let sid = &summary.id;
        let settings = lock(&session.settings);
        let mut view = lock(&session.view);
        let report_failure = matches!(source, QueueClaimSource::Worker);
        self.settle_unavailable_hosted_queue(session, &mut view)
            .inspect_err(|error| {
                if report_failure {
                    self.emit_locked(
                        session,
                        sid,
                        &mut view,
                        "error",
                        json!({"message":format!("Could not claim queued turn: {error:#}")}),
                    );
                }
            })?;
        if let Some(head) = view.failed_queue_head()
            && !matches!(source, QueueClaimSource::NativeWake(Some(peer)) if head.check_controller(peer).is_ok())
        {
            return Ok(None);
        }
        if view.running || !self.is_accepting_work() {
            return Ok(None);
        }
        let admits = |receipt: &Receipt| self.submitter_admits(&summary, receipt);
        Self::settle_unadmitted_queue(&session.writer, &mut view, &admits)?;
        let mut next = view.authority.clone();
        if let Some((key, permissions)) = channel {
            let Some(head) = next
                .next_execution()
                .and_then(|index| next.receipts.get_mut(index))
            else {
                return Ok(None);
            };
            if head.status != "queued" || head.input_id.as_deref() != Some(key) {
                return Ok(None);
            }
            if let Some(model) = &permissions.model {
                head.model.clone_from(model);
                head.options
                    .provider_group
                    .clone_from(&permissions.provider_group);
            }
            head.channel = Some(permissions);
        }
        let mut catalog = None;
        let drain = !matches!(source, QueueClaimSource::Connector);
        let attempt = next.claim(
            view.history.turns.len(),
            self.authority_epoch,
            self.hosted_rooms,
            &settings,
            drain,
            || {
                if !view.authority.loop_ready(session) {
                    return false;
                }
                // Archive takes the opposite lock order. A busy catalog leaves the
                // loop queued for the scheduler to retry.
                catalog = self.catalog_edits.try_lock().ok();
                catalog.is_some()
                    && self
                        .library
                        .session(sid)
                        .is_ok_and(|summary| !summary.archived)
            },
            &admits,
        );
        let retain_failure =
            !matches!(source, QueueClaimSource::Connector) && view.authority.route.is_native();
        let mut failed = |claim: &Receipt, message: std::fmt::Arguments<'_>| {
            if report_failure || retain_failure {
                // The claim is not published, so use its identity from the
                // attempted transaction, not the preceding turn or a later head.
                let mut payload = json!({
                    "reason":"queued_claim_failed","admission_id":claim.id,
                    "message":format!("Could not claim queued turn: {message}"),
                });
                if let Some(group) = &claim.group {
                    payload["group_round_id"] = json!(group.round);
                }
                if report_failure {
                    self.emit_scoped_locked(
                        session,
                        sid,
                        &mut view,
                        "error",
                        payload.clone(),
                        EventScope::Session,
                    );
                }
                if retain_failure {
                    view.queued_claim_failure = Some(payload);
                }
            }
        };
        let claim = match attempt {
            Ok(Some(claim)) => claim,
            Ok(None) => return Ok(None),
            Err(index) => {
                failed(
                    &next.receipts[index],
                    format_args!("{}", Refusal::StaleWorkspace.message()),
                );
                return Ok(None);
            }
        };
        next.persist(&session.writer, None)
            .inspect_err(|error| failed(&claim.head, format_args!("{error:#}")))?;
        view.authority = next;
        view.revision += 1;
        self.skill_curator.note_activity();
        Self::begin(&mut view, &claim.head, self.shutdown.child_token());
        Ok(Some(claim))
    }

    #[cfg(test)]
    pub(in super::super) async fn spawn_worker(
        self: &Arc<Self>,
        session: Arc<LiveSession>,
        first: Claim,
    ) {
        self.register_worker(session, first);
    }

    pub(super) fn register_worker(self: &Arc<Self>, session: Arc<LiveSession>, first: Claim) {
        let mut tasks = lock(&self.turns);
        tasks.retain(|t| !t.is_finished());
        let owner = self.clone();
        let mut trace = mercury_operations::Trace::capture();
        tasks.push(tokio::spawn(async move {
            let mut claim = first;
            loop {
                let config = if let Some(provider) = claim
                    .head
                    .channel
                    .as_ref()
                    .and_then(|channel| channel.provider.clone())
                {
                    provider
                } else {
                    let current = lock(&session.config).clone();
                    claim
                        .head
                        .bound_route(owner.library.root(), current)
                        .map(|route| route.config)
                        .unwrap_or_else(|_| {
                            provider_catalog::changed_provider(claim.head.model.clone())
                        })
                };
                let cancel = lock(&session.view)
                    .cancel
                    .clone()
                    .expect("claimed turn has cancellation token");
                let cont = trace
                    .scope(
                        owner
                            .clone()
                            .run_turn(session.clone(), config, claim, cancel),
                    )
                    .await;
                // A later queued claim may belong to a different caller.
                trace = mercury_operations::Trace::incoming(None);
                // The turn ended: a key rotation deferred while it ran
                // applies now, ahead of claiming the next receipt.
                owner.apply_pending_rotation(&session);
                if !cont {
                    break;
                }
                let claimed = {
                    let _admissions = lock(&owner.admissions);
                    owner.claim_next(&session, QueueClaimSource::Worker)
                };
                match claimed {
                    Ok(Some(next)) => claim = next,
                    Ok(None) | Err(_) => break,
                }
            }
        }));
    }
}
