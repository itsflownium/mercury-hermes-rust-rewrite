use super::*;

impl Shared {
    pub(super) fn queue_parked_receipt(
        &self,
        next: &mut Authority,
        index: usize,
        peer: &Peer,
        summary: &SessionSummary,
        cwd: Option<&Path>,
        view: &View,
    ) -> Result<Receipt, RpcError> {
        let mut root = next.receipts[index].clone();
        if next.unverified_background(&root) {
            return Err(teams::denied());
        }
        root.check_parked_scope(cwd, peer, &self.profile_id, &summary.id, view)?;
        root.member_turn = self.refresh_member_turn(root.member_turn.as_ref(), peer, summary)?;
        if let Some(login) = peer.verified_identity.as_ref()
            && root
                .verified_login
                .as_ref()
                .is_some_and(|prior| prior.identity() == login.identity())
        {
            root.verified_login = Some(login.clone());
        }
        if let Some(member) = &root.group {
            member
                .check_owner(&self.library, summary.bot.as_deref())
                .map_err(|_| {
                    RpcError::invalid(
                        "The original group member is unavailable. The prompt remains parked",
                    )
                })?;
        }
        root.status = "queued".into();
        if root.model.is_empty() {
            root.model = self.provider().model.clone();
        }
        let mut children = Vec::new();
        if let Some(group_id) = summary
            .bot
            .as_deref()
            .and_then(|bot| bot.strip_prefix("group:"))
            && root.group.is_none()
        {
            let group = self
                .library
                .groups()
                .map_err(RpcError::internal)?
                .into_iter()
                .find(|group| group.id == group_id)
                .ok_or_else(|| {
                    RpcError::new(
                        4004,
                        "not_found",
                        "Group no longer exists; the prompt remains parked",
                    )
                })?;
            if group.members.is_empty() {
                return Err(RpcError::invalid(
                    "Group has no members; the prompt remains parked",
                ));
            }
            let bots = self.library.registered_bots().map_err(RpcError::internal)?;
            let members = GroupMember::capture(&group, &bots, &root.id, &summary.title)
                .ok_or_else(|| {
                    RpcError::invalid("Group member no longer exists; the prompt remains parked")
                })?;
            let pending = next
                .receipts
                .iter()
                .filter(|receipt| receipt.status != "terminal")
                .count();
            if pending + members.len() - 1 > 51 {
                return Err(RpcError::new(
                    4001,
                    "queue_full",
                    "Group round exceeds the queue limit; the prompt remains parked",
                ));
            }
            if next
                .receipts
                .iter()
                .skip(index + 1)
                .any(|receipt| receipt.status == "terminal")
            {
                return Err(RpcError::unsupported(
                    "Cannot expand this legacy group prompt without changing completed receipts; the prompt remains parked",
                ));
            }
            root.group = members.first().cloned();
            for (offset, member) in members.into_iter().skip(1).enumerate() {
                let display = &member.display;
                let mut child = root.clone();
                child.id = new_id();
                child.input_id = Some(format!("group-child:{}:legacy-{}", root.id, offset + 1));
                child.text = format!(
                    "\u{2063}{display}\u{2063}@{display} — your turn. Reply to the group's last message in your own voice; the earlier replies above are from the other members."
                );
                child.original_text_digest = None;
                child.rewound_attachments_digest = None;
                child.attachments.clear();
                child.group = Some(member);
                children.push(child);
            }
        }
        next.receipts[index] = root.clone();
        let expanded = !children.is_empty();
        for (offset, child) in children.into_iter().enumerate() {
            next.receipts.insert(index + 1 + offset, child);
        }
        // Pending positions may shift; completed receipt sequences stay fixed.
        if expanded {
            let mut sequence = root.sequence;
            for receipt in next.receipts.iter_mut().skip(index + 1) {
                sequence += 1;
                receipt.sequence = sequence;
            }
        }
        Authority::release_parked_claims(next, index);
        Ok(root)
    }

    pub(in super::super) async fn resume_parked(
        self: &Arc<Self>,
        params: &Value,
        peer: &Peer,
    ) -> RpcResult {
        if !peer.canonical {
            return Err(RpcError::unsupported("A native session is required"));
        }
        let session = self.attached(params, peer).await?;
        let summary = lock(&session.summary).clone();
        let _roster = self
            .lock_admission_roster(
                &summary,
                "This bot no longer exists; the prompt remains parked",
            )
            .await?;
        let sid = summary.id.clone();
        let id = required_string(params, "admission_id")?;
        let result = {
            let _admissions = lock(&self.admissions);
            let settings = lock(&session.settings);
            let cwd = &settings.cwd;
            let mut view = lock(&session.view);
            peer.check_native_route(&view)?;
            if view.authority.route.hosted_room.is_some() {
                return Err(stale_route(&view));
            }
            let mut next = view.authority.clone();
            let index = next
                .receipts
                .iter()
                .position(|receipt| receipt.id == id)
                .ok_or_else(|| RpcError::new(4004, "not_found", "No such admission"))?;
            if !next.route.matches_receipt(&next.receipts[index]) {
                return Err(stale_route(&view));
            }
            next.receipts[index].check_controller(peer)?;
            if next.receipts[index].status != "parked" {
                return Ok(next.receipts[index].value(
                    &self.profile_id,
                    &sid,
                    self.authority_epoch,
                    false,
                ));
            }
            self.require_admission()?;
            let root =
                self.queue_parked_receipt(&mut next, index, peer, &summary, cwd.as_deref(), &view)?;
            let result = root.value(&self.profile_id, &sid, self.authority_epoch, false);
            if peer.member.is_some() {
                let actions: &[&str] = if root.attachments.is_empty() {
                    &["resume_parked_turn", "use_session"]
                } else {
                    &["resume_parked_turn", "use_session", "attach_files"]
                };
                self.member_session_publication(peer.member, &summary, actions, || {
                    next.persist(&session.writer, None)
                        .map_err(RpcError::internal)
                })?;
            } else {
                self.publish_member_turn(root.member_turn.as_ref(), || {
                    next.persist(&session.writer, None)
                })
                .map_err(|_| teams::denied())?
                .map_err(RpcError::internal)?;
            }
            view.authority = next;
            view.revision += 1;
            result
        };
        self.start_next_for(session.clone(), Some(peer))
            .map_err(RpcError::internal)?;
        self.emit(&session, "session.info", self.info(&session));
        Ok(result)
    }

    /// `prompt.resume_queue`: release every admission `session.interrupt`
    /// parked when it held the queue, then let the FIFO run through the
    /// same claim path `resume_parked` wakes. A no-op answering the
    /// current handle when nothing is parked; the canonical handle is
    /// the `session.interrupt` result shape. Member turns in the
    /// released set are refreshed and re-published exactly as the
    /// per-admission twin does before the write lands.
    pub(in super::super) async fn resume_queue(
        self: &Arc<Self>,
        params: &Value,
        peer: &Peer,
    ) -> RpcResult {
        if !peer.canonical {
            return Err(RpcError::unsupported("A native session is required"));
        }
        let session = self.attached(params, peer).await?;
        let summary = lock(&session.summary).clone();
        let _roster = self
            .lock_admission_roster(
                &summary,
                "This bot no longer exists; the queue remains parked",
            )
            .await?;
        let sid = summary.id.clone();
        let should_wake = {
            let _admissions = lock(&self.admissions);
            let settings = lock(&session.settings);
            let cwd = &settings.cwd;
            let mut view = lock(&session.view);
            peer.check_native_route(&view)?;
            if view.authority.route.hosted_room.is_some() {
                return Err(stale_route(&view));
            }
            let retry_claim = view.failed_queue_head().is_some();
            if let Some(head) = view.failed_queue_head() {
                head.check_controller(peer)?;
                if !head.matches_workspace(cwd.as_deref()) {
                    return Err(stale_workspace(&view));
                }
            }
            let parked: Vec<String> = view
                .authority
                .receipts
                .iter()
                .filter(|receipt| receipt.status == "parked")
                .map(|receipt| receipt.id.clone())
                .collect();
            if parked.is_empty() {
                if retry_claim {
                    self.require_admission()?;
                }
                retry_claim
            } else {
                self.require_admission()?;
                let mut next = view.authority.clone();
                if next
                    .next_receipt()
                    .is_some_and(|head| !next.route.matches_receipt(head))
                    || next.receipts.iter().any(|receipt| {
                        receipt.status == "parked" && !next.route.matches_receipt(receipt)
                    })
                {
                    return Err(stale_route(&view));
                }
                let mut actions: Vec<&str> = vec!["resume_parked_turn", "use_session"];
                for id in &parked {
                    // A legacy group root can insert members and shift the following indices.
                    let index = next
                        .receipts
                        .iter()
                        .position(|receipt| &receipt.id == id)
                        .expect("expanding a parked round retains the other parked receipts");
                    next.receipts[index].check_controller(peer)?;
                    let receipt = self.queue_parked_receipt(
                        &mut next,
                        index,
                        peer,
                        &summary,
                        cwd.as_deref(),
                        &view,
                    )?;
                    if !receipt.attachments.is_empty() && !actions.contains(&"attach_files") {
                        actions.push("attach_files");
                    }
                }
                if peer.member.is_some() {
                    self.member_session_publication(peer.member, &summary, &actions, || {
                        next.persist(&session.writer, None)
                            .map_err(RpcError::internal)
                    })?;
                } else {
                    // Every released member turn must still publish under
                    // the current policy revision before the write lands;
                    // the claim path rechecks each turn again as it runs.
                    for id in &parked {
                        let member = next
                            .receipts
                            .iter()
                            .find(|receipt| &receipt.id == id)
                            .and_then(|receipt| receipt.member_turn.clone());
                        self.publish_member_turn(member.as_ref(), || ())
                            .map_err(|_| teams::denied())?;
                    }
                    next.persist(&session.writer, None)
                        .map_err(RpcError::internal)?;
                }
                view.authority = next;
                view.revision += 1;
                true
            }
        };
        if should_wake {
            self.start_next_for(session.clone(), Some(peer))
                .map_err(RpcError::internal)?;
            self.emit(&session, "session.info", self.info(&session));
        }
        let view = lock(&session.view);
        let state = if view.running {
            "running"
        } else if view
            .authority
            .receipts
            .iter()
            .any(|receipt| receipt.status != "terminal")
        {
            "waiting"
        } else {
            "idle"
        };
        Ok(
            json!({"ref":{"profile_id":self.profile_id,"session_id":sid},"instance_id":self.instance_id,"authority_epoch":self.authority_epoch,
        "revision":view.revision,"execution_generation":view.generation,"execution_state":state}),
        )
    }

    pub(in super::super) async fn resolve_unknown(
        self: &Arc<Self>,
        params: &Value,
        peer: &Peer,
    ) -> RpcResult {
        if !peer.canonical {
            return Err(RpcError::unsupported(
                "Resolving unknown work requires a native session",
            ));
        }
        let session = self.attached(params, peer).await?;
        let summary = lock(&session.summary).clone();
        let sid = summary.id.clone();
        let id = required_string(params, "admission_id")?;
        let generation = params["execution_generation"]
            .as_u64()
            .ok_or_else(|| RpcError::invalid("execution_generation is required"))?;
        let result = {
            let mut view = lock(&session.view);
            if view.authority.route.hosted_room.is_some() {
                if !peer.local_native {
                    return Err(stale_route(&view));
                }
            } else {
                peer.check_native_route(&view)?;
            }
            let mut next = view.authority.clone();
            let receipt = next
                .receipts
                .iter()
                .find(|r| r.id == id)
                .cloned()
                .ok_or_else(|| RpcError::new(4004, "not_found", "No such admission"))?;
            if !next.route.matches_receipt(&receipt) {
                return Err(stale_route(&view));
            }
            receipt.check_recovery_actor(peer, &self.profile_id, &sid)?;
            if receipt.generation != generation {
                return Err(RpcError::fenced(
                    "stale_generation",
                    "Admission generation has changed",
                    &view,
                ));
            }
            receipt.check_controller(peer)?;
            if receipt.status == "terminal"
                && receipt
                    .result
                    .as_ref()
                    .is_some_and(|v| v["unknown_execution"] == true)
            {
                return Ok(receipt.value(&self.profile_id, &sid, self.authority_epoch, true));
            }
            if receipt.status != "unknown" {
                return Err(RpcError::new(
                    4001,
                    "invalid_state",
                    "The admission is not unknown",
                ));
            }
            let mut engine = session.engine.try_lock().map_err(|_| {
                RpcError::fenced("session_busy", "Owner is still using the engine", &view)
            })?;
            let mut history = engine.history().clone();
            if let Some(turn) = receipt.turn_index.and_then(|n| history.turns.get_mut(n))
                && turn.status == Status::Running
            {
                turn.status = Status::Interrupted;
            }
            // Every unknown member of the one execution resolves together; the answer
            // is the member the client asked about.
            let result = next
                .resolve_unknown_execution(&receipt.id)
                .expect("the requested unknown member resolves")
                .value(&self.profile_id, &sid, self.authority_epoch, true);
            let round = receipt.group.as_ref().map(|group| group.round.clone());
            let occurrence = receipt.loop_occurrence.clone();
            if let Some(round) = round {
                next.cancel_group(&round);
            }
            if let Some(occurrence) = occurrence
                && let Some(state) = next.session_loop.as_mut()
            {
                state.settle(
                    &occurrence,
                    "unknown",
                    "",
                    None,
                    chrono::Utc::now().timestamp_millis(),
                );
            }
            self.member_session_publication(
                peer.member,
                &summary,
                &["resolve_unknown_turn"],
                || {
                    next.persist(&session.writer, Some(&history))
                        .map_err(RpcError::internal)
                },
            )?;
            engine.accept_committed_history(history.clone());
            view.history = history;
            view.authority = next;
            view.revision += 1;
            result
        };
        self.emit(&session, "session.info", self.info(&session));
        self.start_next_for(session, Some(peer))
            .map_err(RpcError::internal)?;
        Ok(result)
    }
}
