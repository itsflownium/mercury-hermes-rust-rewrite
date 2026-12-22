use super::session_loop::LoopCommand;
use super::*;

/// The single-question answer inside a `request.answer` result: the native
/// `answer` string, or a one-entry stock `answers` map. Stock batches answers
/// by question id; Mercury questions carry no id, so a wider batch cannot
/// collapse to one answer honestly and is refused. The prompt limits match
/// `clarify.respond`.
fn clarification_answer(result: &Value) -> Result<String, RpcError> {
    let answer = match result.get("answer").and_then(Value::as_str) {
        Some(answer) => answer.to_owned(),
        None => {
            // The map must hold exactly one entry and it must be a string:
            // filtering to the string values would silently pick one answer
            // out of a wider (or mistyped) batch and settle the prompt with
            // an answer nobody sent for it alone.
            let answer = result
                .get("answers")
                .and_then(Value::as_object)
                .filter(|answers| answers.len() == 1)
                .and_then(|answers| answers.values().next())
                .and_then(Value::as_str);
            match answer {
                Some(answer) => answer.to_owned(),
                None => {
                    return Err(RpcError::invalid(
                        "result must carry the single clarification answer",
                    ));
                }
            }
        }
    };
    if !mercury_engine::text::valid_prompt(&answer) {
        return Err(RpcError::invalid(
            "Enter a clarification answer within the prompt limit",
        ));
    }
    Ok(answer)
}

/// The control revision a `goal.clear` was offered on, when the caller sent one. Only that action
/// acts on it, and a revision that is not a non-empty string is refused before it reaches state.
fn expected_control<'a>(action: &str, params: &'a Value) -> Result<Option<&'a str>, RpcError> {
    if action != "goal.clear" {
        return Ok(None);
    }
    match params["args"].get("revision") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(revision)) if !revision.trim().is_empty() => Ok(Some(revision.trim())),
        Some(_) => Err(RpcError::new(
            4004,
            "invalid_params",
            "args.revision must be a non-empty string",
        )),
    }
}

impl Shared {
    pub(super) async fn control_http_run(
        &self,
        session_id: &str,
        admission_id: &str,
        prompt_id: &str,
        generation: u64,
        response: &messaging::Response,
        settler: &EffectActor,
    ) -> RpcResult {
        if !matches!(
            response,
            messaging::Response::Approve
                | messaging::Response::Deny
                | messaging::Response::Clarify(_)
        ) {
            return Err(RpcError::invalid(
                "Only the offered once and deny choices are supported",
            ));
        }
        let session = self.session(session_id).await?;
        let _settlement = self.admitted_operations.token();
        let settings = lock(&session.settings);
        let mut view = lock(&session.view);
        if !view
            .authority
            .receipts
            .iter()
            .any(|receipt| receipt.id == admission_id)
        {
            return Err(RpcError::new(
                4004,
                "not_found",
                "Admission is not retained",
            ));
        }
        // The queued successor can become active as soon as this lock is released.
        Self::check_generation(&view, generation)?;
        if view.current_admission.as_deref() != Some(admission_id) {
            return Err(RpcError::fenced(
                "stale_generation",
                "This control belongs to a different turn",
                &view,
            ));
        }
        self.answer_prompt_locked(
            &session,
            session_id,
            &mut view,
            settings.cwd.as_deref(),
            prompt_id,
            response,
            settler,
            || Ok(()),
        )
    }

    pub(super) async fn native_turn_control(
        &self,
        method: &str,
        params: &Value,
        peer: &Peer,
    ) -> RpcResult {
        if !peer.canonical {
            return Err(RpcError::unsupported(
                "This turn control requires the native gateway protocol",
            ));
        }
        let session = self.attached(params, peer).await?;
        if method == "prompt.replace_queued" {
            return self.replace_queued_scoped(
                &session,
                Some(peer),
                required_string(params, "admission_id")?,
                required_string(params, "text")?,
            );
        }
        if method == "prompt.steer_queued" {
            return self.steer_queued_scoped(
                &session,
                Some(peer),
                required_string(params, "admission_id")?,
            );
        }
        let generation = params["execution_generation"]
            .as_u64()
            .ok_or_else(|| RpcError::invalid("execution_generation is required"))?;
        match method {
            "clarify.respond" => self.answer_prompt_checked(
                &session,
                required_string(params, "request_id")?,
                generation,
                &messaging::Response::Clarify(required_string(params, "answer")?.into()),
                Some(peer),
                &peer.effect_actor(),
                || Ok(()),
            ),
            "session.steer" | "session.redirect" => self.correct_turn_scoped(
                &session,
                Some(peer),
                generation,
                required_string(params, "text")?,
                method == "session.redirect",
                optional_string(params, "request_id")?,
            ),
            _ => Err(RpcError::unsupported("Unknown turn control")),
        }
    }

    /// Upstream `session.control.read`: the loop and goal snapshots mirror
    /// `_snapshot_control` (revision is a hash of the visible state);
    /// heartbeat has no local persisted state, so it reads as absent.
    pub(super) async fn session_control_read(&self, params: &Value, peer: &Peer) -> RpcResult {
        if !peer.canonical {
            return Err(RpcError::unsupported(
                "This session control read requires the native gateway protocol",
            ));
        }
        let session = self.attached(params, peer).await?;
        Ok(json!({"control": Self::session_control_snapshot(&session)}))
    }

    fn session_control_snapshot(session: &LiveSession) -> Value {
        let view = lock(&session.view);
        Self::control_snapshot_of(&view.authority)
    }

    /// The control snapshot of one authority record. `session_control_snapshot` reads it through
    /// the session lock; a mutation that must recheck an expected revision compares against the
    /// record it is about to change, under the same lock.
    pub(super) fn control_snapshot_of(authority: &authority::Authority) -> Value {
        let state = authority.session_loop.as_ref();
        let loop_snapshot = state.and_then(|state| state.control_snapshot());
        let goal_snapshot = state.and_then(|state| state.control_goal_snapshot());
        let updated_at = state
            .filter(|_| loop_snapshot.is_some())
            .map_or(0.0, |state| state.control_updated_at());
        let revision = if goal_snapshot.is_none() && loop_snapshot.is_none() {
            String::new()
        } else {
            let canonical = serde_json::to_string(
                &json!({"goal": goal_snapshot, "heartbeat": null, "loop": loop_snapshot}),
            )
            .unwrap_or_default();
            let digest = ring::digest::digest(&ring::digest::SHA256, canonical.as_bytes());
            digest
                .as_ref()
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect()
        };
        json!({"goal": goal_snapshot, "loop": loop_snapshot, "heartbeat": null,
               "revision": revision, "updated_at": updated_at})
    }

    /// Upstream `session.control`: loop and goal actions drive the `/loop`
    /// state the scheduler reads (a goal is that loop with criteria).
    /// Subgoal indexes count added criteria only, as upstream numbers
    /// them; Mercury criterion 1 is the goal itself, so they shift by one.
    /// Heartbeat actions are refused rather than faked.
    pub(super) async fn session_control(
        self: &Arc<Self>,
        params: &Value,
        peer: &Peer,
    ) -> RpcResult {
        const LOCAL: [&str; 10] = [
            "loop.pause",
            "loop.resume",
            "loop.stop",
            "goal.pause",
            "goal.resume",
            "goal.clear",
            "goal.unwait",
            "subgoal.add",
            "subgoal.remove",
            "subgoal.clear",
        ];
        const UNSUPPORTED: [&str; 3] = ["heartbeat.pause", "heartbeat.resume", "heartbeat.clear"];
        let action = params
            .get("action")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|action| !action.is_empty())
            .ok_or_else(|| RpcError::new(4004, "invalid_params", "action is required"))?;
        if action.starts_with("goal.gate") {
            return Err(RpcError::new(
                4004,
                "invalid_params",
                "gate actions are not allowed through session.control",
            ));
        }
        if !LOCAL.contains(&action) && !UNSUPPORTED.contains(&action) {
            return Err(RpcError::new(
                4004,
                "invalid_params",
                format!("unknown action: {action}"),
            ));
        }
        if let Some(args) = params.get("args")
            && !args.is_null()
            && !args.is_object()
        {
            return Err(RpcError::new(
                4004,
                "invalid_params",
                "args must be an object",
            ));
        }
        if action == "subgoal.add"
            && params["args"]["text"]
                .as_str()
                .is_none_or(|text| text.trim().is_empty())
        {
            return Err(RpcError::new(
                4004,
                "invalid_params",
                "subgoal text is required",
            ));
        }
        if action == "subgoal.remove"
            && params["args"]["index"]
                .as_i64()
                .is_none_or(|index| index < 1)
        {
            return Err(RpcError::new(
                4004,
                "invalid_params",
                "subgoal index must be an integer >= 1",
            ));
        }
        if !peer.canonical {
            return Err(RpcError::unsupported(
                "This session control requires the native gateway protocol",
            ));
        }
        // A dismissal carries the control revision it was offered on. Core rechecks it under the
        // session lock, so a delayed reply or a replacement goal never clears a different one.
        let expected = expected_control(action, params)?;
        let session = self.attached(params, peer).await?;
        if UNSUPPORTED.contains(&action) {
            return Err(RpcError::unsupported(format!(
                "{action} has no local equivalent in this gateway"
            )));
        }
        let command = match action {
            "loop.pause" => LoopCommand::Pause,
            "loop.resume" => LoopCommand::Resume,
            "loop.stop" => LoopCommand::Stop,
            "goal.pause" => LoopCommand::PauseGoal,
            "goal.resume" => LoopCommand::ResumeGoal,
            "goal.clear" => LoopCommand::ClearGoal,
            "goal.unwait" => LoopCommand::UnwaitGoal,
            "subgoal.add" => LoopCommand::AddCriterion(
                params["args"]["text"]
                    .as_str()
                    .map(str::trim)
                    .unwrap_or_default()
                    .to_owned(),
            ),
            "subgoal.remove" => LoopCommand::RemoveCriterion(
                params["args"]["index"]
                    .as_i64()
                    .map_or(usize::MAX, |index| (index as usize).saturating_add(1)),
            ),
            _ => LoopCommand::ClearCriteria,
        };
        let result = self
            .control_session_loop(session.clone(), command, None, expected)
            .await?;
        let control = Self::session_control_snapshot(&session);
        self.emit(
            &session,
            "session.control.update",
            json!({"control": control.clone()}),
        );
        Ok(json!({
            "control": control,
            "dispatch": {
                "type": "exec",
                "output": result["output"],
                "notice": null,
                "message": null,
                "display": null,
            },
        }))
    }

    pub(super) fn stop_active_turn(
        session: &LiveSession,
        view: &mut View,
        park: bool,
    ) -> Result<(), RpcError> {
        if park
            && view.running
            && view
                .authority
                .receipts
                .iter()
                .any(|receipt| receipt.status == "queued")
        {
            let mut next = view.authority.clone();
            next.park_queued();
            next.persist(&session.writer, None)
                .map_err(RpcError::internal)?;
            view.authority = next;
            view.revision += 1;
        }
        if let Some(cancel) = &view.cancel {
            cancel.cancel();
        }
        session
            .delegations
            .stop_automatic_resume()
            .map_err(RpcError::internal)?;
        Ok(())
    }

    /// An interrupting send stops the exact turn it named, and only while that turn is
    /// still the active one: its replacement is already stored, so a turn that finished
    /// first needs no interruption and a stale id never stops work it does not own.
    pub(super) fn stop_replaced_turn(session: &LiveSession, admission: &str) {
        let mut view = lock(&session.view);
        if !view.running || view.current_admission.as_deref() != Some(admission) {
            return;
        }
        let _ = Self::stop_active_turn(session, &mut view, false);
    }

    pub(super) fn interrupt_generation(&self, session: &LiveSession, generation: u64) -> RpcResult {
        let mut view = lock(&session.view);
        Self::check_generation(&view, generation)?;
        Self::stop_active_turn(session, &mut view, false)?;
        Ok(json!({"status":"interrupting"}))
    }

    pub(super) fn correct_turn(
        &self,
        session: &LiveSession,
        generation: u64,
        text: &str,
        redirect: bool,
        id: Option<&str>,
    ) -> RpcResult {
        self.correct_turn_scoped(session, None, generation, text, redirect, id)
    }

    fn correct_turn_scoped(
        &self,
        session: &LiveSession,
        peer: Option<&Peer>,
        generation: u64,
        text: &str,
        redirect: bool,
        id: Option<&str>,
    ) -> RpcResult {
        if !mercury_engine::text::valid_prompt(text) {
            return Err(RpcError::invalid(
                "Enter a correction within the prompt limit",
            ));
        }
        let mut view = lock(&session.view);
        if let Some(peer) = peer {
            peer.check_native_route(&view)?;
        }
        Self::check_generation(&view, generation)?;
        if view.authority.route.peer.is_some() {
            return Err(RpcError::new(
                4001,
                "stale_route",
                "Chat corrections require the native route",
            ));
        }
        if let Some(peer) = peer {
            Self::check_active_controller(&view, peer)?;
        }
        let result = json!({"status":"accepted","execution_generation":generation});
        let receipt = if let Some(id) = id {
            if id.is_empty() || id.len() > 256 {
                return Err(RpcError::invalid(
                    "Correction identity must contain 1-256 bytes",
                ));
            }
            let mut hash = ring::digest::Context::new(&ring::digest::SHA256);
            hash.update(&[u8::from(redirect)]);
            hash.update(text.as_bytes());
            let digest = hash.finish();
            if let Some((_, old)) = view.correction_receipts.iter().find(|(key, _)| key == id) {
                return if old.as_ref() == digest.as_ref() {
                    Ok(result)
                } else {
                    Err(RpcError::invalid("Correction identity was reused"))
                };
            }
            Some((id.to_owned(), digest))
        } else {
            None
        };
        let sender = view
            .corrections
            .as_ref()
            .map(|(sender, _)| sender)
            .ok_or_else(|| RpcError::invalid("The turn is no longer accepting corrections"))?;
        let correction = if redirect {
            mercury_engine::TurnCorrection::Redirect(text.to_owned())
        } else {
            mercury_engine::TurnCorrection::Steer(text.to_owned())
        };
        sender.try_send(correction).map_err(|_| {
            RpcError::new(
                4001,
                "correction_unavailable",
                "The turn cannot accept another correction yet",
            )
        })?;
        if let Some(receipt) = receipt {
            view.correction_receipts.push_back(receipt);
            if view.correction_receipts.len() > 256 {
                view.correction_receipts.pop_front();
            }
        }
        Ok(result)
    }

    pub(super) fn replace_queued(
        &self,
        session: &LiveSession,
        admission: &str,
        text: &str,
    ) -> RpcResult {
        self.replace_queued_scoped(session, None, admission, text)
    }

    fn replace_queued_scoped(
        &self,
        session: &LiveSession,
        peer: Option<&Peer>,
        admission: &str,
        text: &str,
    ) -> RpcResult {
        if !mercury_engine::text::valid_prompt(text) {
            return Err(RpcError::invalid(
                "Enter replacement text within the prompt limit",
            ));
        }
        let sid = lock(&session.summary).id.clone();
        let result = {
            let mut view = lock(&session.view);
            if let Some(peer) = peer {
                peer.check_native_route(&view)?;
            }
            let mut next = view.authority.clone();
            let receipt = next
                .receipts
                .iter_mut()
                .find(|receipt| receipt.id == admission)
                .ok_or_else(|| RpcError::new(4004, "not_found", "No such admission"))?;
            if let Some(peer) = peer {
                receipt.check_controller(peer)?;
            }
            if receipt.peer_admission.is_some() {
                return Err(RpcError::new(
                    4001,
                    "stale_route",
                    "Peer request text is fixed by its admission",
                ));
            }
            if receipt.loop_occurrence.is_some() {
                return Err(RpcError::new(
                    4001,
                    "loop_managed",
                    "Replace the loop definition to change a scheduled wakeup",
                ));
            }
            if !matches!(receipt.status.as_str(), "queued" | "parked") || receipt.group.is_some() {
                return Err(RpcError::fenced(
                    "already_claimed",
                    "Only queued single-session work can be edited",
                    &view,
                ));
            }
            receipt.replace_queued_text(text);
            let result = receipt.value(&self.profile_id, &sid, self.authority_epoch, false);
            next.persist(&session.writer, None)
                .map_err(RpcError::internal)?;
            view.authority = next;
            // Editing text keeps the same queued head and its pending retry.
            view.revision += 1;
            result
        };
        self.emit(session, "session.info", self.info(session));
        Ok(result)
    }

    /// Upstream `prompt.steer_queued`: hand a still-queued admission's own
    /// text to the running turn as a steer. The admission leaves the queue
    /// terminally `steered`, bound to the running generation, and never
    /// runs as its own turn; an exact retry replays the transfer. When
    /// the running turn cannot take the correction the admission is
    /// reverted to its queue place. Mercury has no per-admission delivery
    /// ticket, so a correction the turn never drains still settles
    /// `steered` here (upstream requeues it) — the text is in the running
    /// turn's correction channel either way.
    fn steer_queued_scoped(
        &self,
        session: &LiveSession,
        peer: Option<&Peer>,
        admission: &str,
    ) -> RpcResult {
        let sid = lock(&session.summary).id.clone();
        let result = {
            let settings = lock(&session.settings);
            let mut view = lock(&session.view);
            if let Some(peer) = peer {
                peer.check_native_route(&view)?;
            }
            let receipt = view
                .authority
                .receipts
                .iter()
                .find(|receipt| receipt.id == admission)
                .ok_or_else(|| RpcError::new(4004, "not_found", "No such admission"))?;
            if let Some(peer) = peer {
                receipt.check_controller(peer)?;
            }
            if receipt.status == "terminal" && receipt.outcome.as_deref() == Some("steered") {
                return Ok(receipt.value(&self.profile_id, &sid, self.authority_epoch, false));
            }
            if receipt.status != "queued" {
                return Err(RpcError::fenced(
                    "admission_started",
                    "Only a still-queued admission can be steered into the running turn",
                    &view,
                ));
            }
            if receipt.peer_admission.is_some()
                || receipt.loop_occurrence.is_some()
                || receipt.group.is_some()
                || receipt.member_turn.is_some()
                || receipt.channel.is_some()
                || !receipt.attachments.is_empty()
                || receipt.text.trim().is_empty()
            {
                return Err(RpcError::new(
                    4001,
                    "unsupported_control",
                    "Only a plain-text queued prompt can be steered into the running turn",
                ));
            }
            if !view.running || view.current_admission.is_none() {
                return Err(RpcError::fenced(
                    "session_idle",
                    "The session has no running turn to take the queued prompt",
                    &view,
                ));
            }
            if let Some(peer) = peer {
                Self::check_active_controller(&view, peer)?;
            }
            if !receipt.matches_workspace(settings.cwd.as_deref()) {
                return Err(authority::stale_workspace(&view));
            }
            let sender = view
                .corrections
                .as_ref()
                .map(|(sender, _)| sender.clone())
                .ok_or_else(|| {
                    RpcError::new(
                        4001,
                        "steer_unavailable",
                        "The running turn has no agent to take a steer yet",
                    )
                })?;
            let text = receipt.text.clone();
            let generation = view.generation;
            let mut next = view.authority.clone();
            let queued = next
                .receipts
                .iter_mut()
                .find(|receipt| receipt.id == admission)
                .expect("found admission");
            queued.mark_steered(generation, self.authority_epoch);
            let result = queued.value(&self.profile_id, &sid, self.authority_epoch, false);
            next.persist(&session.writer, None)
                .map_err(RpcError::internal)?;
            view.authority = next;
            view.clear_claim_failure_for(admission);
            view.revision += 1;
            if sender
                .try_send(mercury_engine::TurnCorrection::Steer(text))
                .is_err()
            {
                // Nothing reached the running turn: the admission goes
                // back to its queue place and runs in FIFO order.
                let mut next = view.authority.clone();
                next.receipts
                    .iter_mut()
                    .find(|receipt| receipt.id == admission)
                    .expect("found admission")
                    .revert_steer();
                next.persist(&session.writer, None)
                    .map_err(RpcError::internal)?;
                view.authority = next;
                view.revision += 1;
                return Err(RpcError::new(
                    4001,
                    "steer_unavailable",
                    "The running turn ended before the steer reached it",
                ));
            }
            result
        };
        self.emit(session, "session.info", self.info(session));
        Ok(result)
    }

    pub(super) fn check_active_controller(view: &View, peer: &Peer) -> Result<(), RpcError> {
        Self::check_active_actor(view, &peer.effect_actor())
    }

    fn check_active_actor(view: &View, actor: &EffectActor) -> Result<(), RpcError> {
        let active = view
            .authority
            .receipts
            .iter()
            .find(|receipt| Some(&receipt.id) == view.current_admission.as_ref())
            .ok_or_else(|| {
                RpcError::fenced("stale_generation", "The turn is no longer active", view)
            })?;
        active.check_actor(actor)
    }

    pub(super) fn check_prompt_identity(
        &self,
        id: &str,
        view: &View,
        workspace: Option<&std::path::Path>,
        identity: &EffectIdentity,
        settler: &EffectActor,
    ) -> Result<(), RpcError> {
        identity
            .admit_settlement(settler, &self.profile_id, id, view.generation)
            .map_err(|refusal| refusal_error(refusal, view))?;
        if identity.route_generation != Some(view.authority.route.generation) {
            return Err(authority::stale_route(view));
        }
        view.authority
            .route
            .check_hosted_execution(self.hosted_rooms)?;
        if workspace.is_none()
            || identity.workspace.as_deref().map(std::path::Path::new) != workspace
        {
            return Err(refusal_error(Refusal::StaleWorkspace, view));
        }
        self.check_current_prompt(view, id, identity)
    }

    pub(super) fn answer_prompt_checked(
        &self,
        session: &LiveSession,
        request: &str,
        generation: u64,
        response: &messaging::Response,
        peer: Option<&Peer>,
        settler: &EffectActor,
        before: impl FnOnce() -> Result<(), RpcError>,
    ) -> RpcResult {
        let id = lock(&session.summary).id.clone();
        let settings = lock(&session.settings);
        let mut view = lock(&session.view);
        if let Some(peer) = peer {
            peer.check_native_route(&view)?;
        }
        Self::check_generation(&view, generation)?;
        self.answer_prompt_locked(
            session,
            &id,
            &mut view,
            settings.cwd.as_deref(),
            request,
            response,
            settler,
            before,
        )
    }

    fn answer_prompt_locked(
        &self,
        session: &LiveSession,
        id: &str,
        view: &mut View,
        workspace: Option<&std::path::Path>,
        request: &str,
        response: &messaging::Response,
        settler: &EffectActor,
        before: impl FnOnce() -> Result<(), RpcError>,
    ) -> RpcResult {
        let settled = match response {
            messaging::Response::Clarify(answer) => {
                if !mercury_engine::text::valid_prompt(answer) {
                    return Err(RpcError::invalid(
                        "Enter a clarification answer within the prompt limit",
                    ));
                }
                let ask = view
                    .clarifications
                    .get(request)
                    .filter(|ask| ask.live())
                    .ok_or_else(|| {
                        RpcError::new(4001, "prompt_stale", "This prompt is no longer waiting")
                    })?;
                self.check_prompt(view, id, workspace, ask.identity.as_ref(), settler)?;
                before()?;
                let settled = ask.settle(answer.clone());
                if settled {
                    view.clarifications.remove(request);
                    self.emit_locked(
                        session,
                        id,
                        view,
                        "clarify.settled",
                        json!({"request_id":request,"prompt_id":request,"status":"resolved"}),
                    );
                }
                settled
            }
            _ => self.answer_tool_approval(
                session,
                id,
                view,
                workspace,
                request,
                !matches!(response, messaging::Response::Deny),
                settler,
                before,
            )?,
        };
        if !settled {
            return Err(RpcError::new(
                4001,
                "prompt_stale",
                "This prompt is no longer waiting",
            ));
        }
        Ok(json!({"status":"resolved"}))
    }

    /// Settle a live tool approval. The caller must speak for the actor, profile,
    /// session and generation that asked for the tool, or the approval stays
    /// pending and the tool never runs.
    pub(super) fn answer_tool_approval(
        &self,
        session: &LiveSession,
        id: &str,
        view: &mut View,
        workspace: Option<&std::path::Path>,
        request: &str,
        approve: bool,
        settler: &EffectActor,
        before: impl FnOnce() -> Result<(), RpcError>,
    ) -> Result<bool, RpcError> {
        let Some(live) = view
            .approvals
            .get(request)
            .filter(|approval| approval.tool_is_live())
        else {
            return Ok(false);
        };
        self.check_prompt(view, id, workspace, live.identity.as_ref(), settler)?;
        if approve
            && !live.payload["choices"]
                .as_array()
                .is_some_and(|options| options.iter().any(|c| c == "once"))
        {
            return Err(RpcError::invalid("This request only offers Deny"));
        }
        // Record the channel decision only after the actor and scope checks.
        before()?;
        // The engine can stop waiting while the adapter commits. Keep the
        // request for the expiry or turn-end handler if delivery lost that race.
        let ApprovalAction::Tool(answer) = &live.action else {
            return Ok(false);
        };
        if !live.tool_is_live() || answer.try_send(approve).is_err() {
            return Ok(false);
        }
        live.timeout.cancel();
        view.approvals.remove(request);
        self.emit_locked(
            session,
            id,
            view,
            "approval.settled",
            json!({"request_id":request,"prompt_id":request,"status":"resolved"}),
        );
        Ok(true)
    }

    /// Upstream `request.answer`: deliver a result to an open server request
    /// by id, for a client that never received the request frame. The lookup
    /// crosses sessions because the params carry no session: the live session
    /// holding the id checks the original prompt's scope and generation even
    /// though the client missed the frame that carried them. An unknown,
    /// settled, or expired id answers `expired` as a result, never an error.
    /// Owner-only: members are refused by classification (`UnscopedProfile`)
    /// before dispatch and scoped peers at the grant gate, and both are
    /// refused here as well, so no scoped caller settles another scope's
    /// prompt by guessing its id. Identity-review approvals stay bound to
    /// the peer that opened them (see `respond`): they are not open server
    /// requests and do not settle by id. A snapshot Arc the live table has
    /// since replaced (close + reopen) is stale and answers `expired`
    /// without settling, revalidated by identity before any settle.
    pub(super) async fn request_answer(&self, params: &Value, peer: &Peer) -> RpcResult {
        if !peer.canonical {
            return Err(RpcError::unsupported(
                "This turn control requires the native gateway protocol",
            ));
        }
        if peer.member.is_some() || peer.scoped() {
            return Err(RpcError::new(
                4403,
                "permission_denied",
                "Only the profile owner can answer requests by id",
            ));
        }
        let id = required_string(params, "id")?.to_owned();
        let result = params
            .get("result")
            .filter(|value| value.is_object())
            .ok_or_else(|| RpcError::invalid("result must be an object"))?;
        let settler = peer.effect_actor();
        let sessions: Vec<_> = self.sessions.lock().await.values().cloned().collect();
        for session in sessions {
            let sid = lock(&session.summary).id.clone();
            // Only a session still holding this id can settle it. The
            // snapshot can hold an Arc the live table has since replaced
            // (close + reopen); settling that Arc's prompt would answer a
            // session nobody can see any more, so the Arc is revalidated
            // against the live entry by identity before any settle. The
            // view lock is dropped for the revalidation (the sessions map
            // lock order is map -> view elsewhere) and the holder checks
            // below run again under the re-acquired lock.
            let holds = {
                let view = lock(&session.view);
                view.clarifications.contains_key(&id)
                    || view
                        .approvals
                        .get(&id)
                        .is_some_and(|approval| matches!(approval.action, ApprovalAction::Tool(_)))
            };
            if !holds {
                continue;
            }
            let current = self.sessions.lock().await.get(&sid).cloned();
            if !current.is_some_and(|current| Arc::ptr_eq(&current, &session)) {
                continue;
            }
            let settings = lock(&session.settings);
            let mut view = lock(&session.view);
            if view.clarifications.contains_key(&id) {
                peer.check_native_route(&view)?;
                let Some(ask) = view.clarifications.get(&id).filter(|q| q.live()) else {
                    return Ok(json!({"status": "expired"}));
                };
                self.check_prompt(
                    &view,
                    &sid,
                    settings.cwd.as_deref(),
                    ask.identity.as_ref(),
                    &settler,
                )?;
                let answer = clarification_answer(result)?;
                if ask.settle(answer) {
                    view.clarifications.remove(&id);
                    self.emit_locked(
                        &session,
                        &sid,
                        &mut view,
                        "clarify.settled",
                        json!({"request_id": id, "prompt_id": id, "status": "resolved"}),
                    );
                    return Ok(json!({"status": "ok"}));
                }
                return Ok(json!({"status": "expired"}));
            }
            if view
                .approvals
                .get(&id)
                .is_some_and(|approval| matches!(approval.action, ApprovalAction::Tool(_)))
            {
                peer.check_native_route(&view)?;
                if !view.approvals.get(&id).is_some_and(Approval::tool_is_live) {
                    return Ok(json!({"status": "expired"}));
                }
                let choice = result
                    .get("choice")
                    .and_then(Value::as_str)
                    .ok_or_else(|| RpcError::invalid("result.choice must be a string"))?;
                if !matches!(choice, "once" | "deny") {
                    return Err(RpcError::invalid(
                        "Only the offered once and deny choices are supported",
                    ));
                }
                let settled = self.answer_tool_approval(
                    &session,
                    &sid,
                    &mut view,
                    settings.cwd.as_deref(),
                    &id,
                    choice == "once",
                    &settler,
                    || Ok(()),
                )?;
                return Ok(json!({"status": if settled { "ok" } else { "expired" }}));
            }
        }
        Ok(json!({"status": "expired"}))
    }

    fn check_generation(view: &View, generation: u64) -> Result<(), RpcError> {
        if !view.running || view.generation != generation {
            return Err(RpcError::fenced(
                "stale_generation",
                "This control belongs to a different turn",
                view,
            ));
        }
        Ok(())
    }
}

/// Turn a settlement refusal into the error the refusing client is told. The
/// reason is stable and the message never repeats an account, a path or a key.
fn refusal_error(refusal: Refusal, view: &View) -> RpcError {
    match refusal {
        Refusal::StaleGeneration | Refusal::StaleWorkspace => {
            RpcError::fenced(refusal.reason(), refusal.message(), view)
        }
        _ => RpcError::new(4403, refusal.reason(), refusal.message()),
    }
}

impl PromptDeadline {
    fn new(until: tokio::time::Instant) -> Self {
        let remaining = until.saturating_duration_since(tokio::time::Instant::now());
        Self {
            until,
            expires_ms: chrono::Utc::now()
                .timestamp_millis()
                .saturating_add(i64::try_from(remaining.as_millis()).unwrap_or(i64::MAX)),
        }
    }

    pub(super) fn after(seconds: u64) -> Self {
        Self::new(tokio::time::Instant::now() + Duration::from_secs(seconds))
    }

    pub(super) fn live(self) -> bool {
        tokio::time::Instant::now() < self.until
    }

    fn seconds(self) -> u64 {
        let remaining = self
            .until
            .saturating_duration_since(tokio::time::Instant::now());
        remaining.as_secs() + u64::from(remaining.subsec_nanos() != 0)
    }
}

impl Clarification {
    pub(super) fn live(&self) -> bool {
        self.deadline.live() && !self.answer.is_closed()
    }

    fn settle(&self, text: String) -> bool {
        // Delivery may lose to the engine deadline while the channel persists
        // its claim. Leave the timer armed until delivery actually succeeds.
        if !self.deadline.live() || self.answer.try_send(text).is_err() {
            return false;
        }
        self.timeout.cancel();
        true
    }
}

impl Shared {
    /// The engine starts the clock. Transport delay, a second client and a
    /// delegated request must never grant a fresh timeout.
    fn arm_prompt_timer(
        self: &Arc<Self>,
        session: &Arc<LiveSession>,
        sid: String,
        request: String,
        deadline: PromptDeadline,
        timeout: CancellationToken,
        cancel: &CancellationToken,
    ) {
        let shared = self.clone();
        let session = session.clone();
        let cancel = cancel.clone();
        self.gateway_tasks.spawn(async move {
            tokio::select! {
                _ = timeout.cancelled() => return,
                _ = cancel.cancelled() => return,
                _ = tokio::time::sleep_until(deadline.until) => {},
            }
            let mut view = lock(&session.view);
            shared.expire_prompt(&session, &sid, &mut view, &request);
        });
    }

    pub(super) fn expire_prompt(
        &self,
        session: &LiveSession,
        sid: &str,
        view: &mut View,
        request: &str,
    ) {
        let event = if view
            .clarifications
            .get(request)
            .is_some_and(|q| !q.deadline.live())
        {
            if let Some(q) = view.clarifications.remove(request) {
                q.timeout.cancel();
            }
            "clarify.settled"
        } else if view
            .approvals
            .get(request)
            .is_some_and(|p| matches!(p.action, ApprovalAction::Tool(_)) && !p.deadline.live())
        {
            if let Some(p) = view.approvals.remove(request) {
                p.timeout.cancel();
                p.decline();
            }
            "approval.settled"
        } else {
            return;
        };
        self.emit_locked(
            session,
            sid,
            view,
            event,
            json!({"prompt_id":request,"request_id":request,"status":"expired"}),
        );
    }

    /// The engine can finish before the timer is polled. Remove under the
    /// same view lock so a timeout cannot turn into a second cancellation.
    pub(super) fn finish_prompts(
        &self,
        session: &LiveSession,
        sid: &str,
        view: &mut View,
        status: &Value,
    ) {
        let pending: Vec<_> = view
            .approvals
            .keys()
            .chain(view.clarifications.keys())
            .cloned()
            .collect();
        for request in pending {
            self.expire_prompt(session, sid, view, &request);
        }
        let questions = std::mem::take(&mut view.clarifications);
        for question in questions.values() {
            question.timeout.cancel();
        }
        self.messaging
            .close_requests(sid, &questions.into_keys().collect::<Vec<_>>());
        view.corrections = None;
        // Identity reviews remain live beyond the turn. Only pending tool
        // requests belong in the cancellation frame, never an expired prompt.
        let mut cancelled = Vec::new();
        view.approvals.retain(|request, approval| {
            if matches!(approval.action, ApprovalAction::Identity { .. }) {
                return true;
            }
            approval.timeout.cancel();
            approval.decline();
            cancelled.push(request.clone());
            false
        });
        if !cancelled.is_empty() {
            self.emit_locked(
                session,
                sid,
                view,
                "approval.cancelled",
                json!({
                    "session_id":sid,"stored_session_id":sid,"reason":status,
                    "cancelled_count":cancelled.len(),"request_ids":cancelled
                }),
            );
        }
    }

    pub(super) fn ask_clarification(
        self: &Arc<Self>,
        session: &Arc<LiveSession>,
        stream: &TurnStream,
        cancel: &CancellationToken,
        question: String,
        choices: Vec<String>,
        answer: async_channel::Sender<String>,
        until: tokio::time::Instant,
    ) {
        let deadline = PromptDeadline::new(until);
        if stream.unattended || !deadline.live() || answer.is_closed() {
            return;
        }
        let request = new_id();
        let sid = lock(&session.summary).id.clone();
        let timeout = CancellationToken::new();
        {
            let mut view = lock(&session.view);
            let payload = json!({"kind":"clarification","request_id":request,"execution_generation":view.generation,
                "question":question,"choices":choices,"timeout_s":deadline.seconds(),"expires_ms":deadline.expires_ms});
            let identity = self.prompt_identity(&view, &sid, stream);
            view.clarifications.insert(
                request.clone(),
                Clarification {
                    payload: payload.clone(),
                    deadline,
                    answer,
                    identity: Some(identity),
                    timeout: timeout.clone(),
                },
            );
            self.emit_locked(session, &sid, &mut view, "clarify.request", payload);
        }
        self.arm_prompt_timer(session, sid, request, deadline, timeout, cancel);
    }

    fn prompt_identity(&self, view: &View, sid: &str, stream: &TurnStream) -> EffectIdentity {
        view.authority
            .receipts
            .iter()
            .find(|receipt| receipt.id == stream.id)
            .and_then(|receipt| receipt.effect_identity(&self.profile_id, sid))
            .unwrap_or_else(|| EffectIdentity {
                profile: self.profile_id.clone(),
                session: sid.to_owned(),
                workspace: stream.workspace.clone(),
                actor: stream.actor.clone(),
                execution_generation: view.generation,
                route_generation: Some(view.authority.route.generation),
            })
    }

    pub(super) fn ask_approval(
        self: &Arc<Self>,
        session: &Arc<LiveSession>,
        stream: &TurnStream,
        cancel: &CancellationToken,
        (call, mut preview): (mercury_engine::ToolCall, Option<String>),
        answer: async_channel::Sender<bool>,
        deadline: PromptDeadline,
    ) {
        if stream.unattended || !deadline.live() || answer.is_closed() {
            let _ = answer.try_send(false);
            return;
        }
        let tool = messaging::tool_key(&call.name, &call.arguments).ok();
        let reusable = mercury_policy::current().is_ok_and(|p| !p.approval(&call.name))
            && stream
                .approval_context
                .as_ref()
                .zip(tool.as_ref())
                .is_some_and(|(context, tool)| context.authorized(tool));
        let request = new_id();
        let timeout = CancellationToken::new();
        let mut command = format!("{}({})", call.name, call.arguments);
        let key = lock(&session.config).api_key.clone();
        if !key.is_empty() {
            command = command.replace(&key, "[redacted]");
            preview = preview.map(|v| v.replace(&key, "[redacted]"));
        }
        let sid = lock(&session.summary).id.clone();
        {
            // Reusing a channel grant must pass the same current-workspace and
            // route checks as an explicit answer. Take settings before the view.
            let settings = reusable.then(|| lock(&session.settings));
            let mut view = lock(&session.view);
            let identity = self.prompt_identity(&view, &sid, stream);
            if let Some(settings) = settings {
                let current = identity.actor == EffectActor::producer("channel")
                    && identity.actor == stream.actor
                    && identity.workspace == stream.workspace
                    && self
                        .check_prompt_identity(
                            &sid,
                            &view,
                            settings.cwd.as_deref(),
                            &identity,
                            &EffectActor::operator(None),
                        )
                        .is_ok();
                let _ = answer.try_send(current && deadline.live() && !cancel.is_cancelled());
                return;
            }
            let payload = json!({"kind":"approval","prompt_id":request,"request_id":request,"execution_generation":view.generation,
                "choices":["once","deny"],"allow_session":false,"allow_permanent":false,"tool_name":call.name,"tool_id":call.id,
                "command":command,"edit_preview":preview,"description":"Approve this Rust tool call once?","timeout_s":deadline.seconds(),"expires_ms":deadline.expires_ms});
            view.approvals.insert(
                request.clone(),
                Approval {
                    payload: payload.clone(),
                    action: ApprovalAction::Tool(answer),
                    tool,
                    deadline,
                    timeout: timeout.clone(),
                    identity: Some(identity),
                },
            );
            self.emit_locked(session, &sid, &mut view, "approval.request", payload);
        }
        // Legacy Desktop refreshes pending approval cards on session.info.
        self.emit(session, "session.info", self.info(session));
        self.arm_prompt_timer(session, sid, request, deadline, timeout, cancel);
    }

    fn check_prompt(
        &self,
        view: &View,
        sid: &str,
        workspace: Option<&std::path::Path>,
        identity: Option<&EffectIdentity>,
        settler: &EffectActor,
    ) -> Result<(), RpcError> {
        let identity = identity.ok_or_else(|| refusal_error(Refusal::StaleGeneration, view))?;
        self.check_prompt_identity(sid, view, workspace, identity, settler)
    }

    // A previously granted channel permission has no new settling operator.
    // It must still belong to the currently executing receipt.
    fn check_current_prompt(
        &self,
        view: &View,
        sid: &str,
        identity: &EffectIdentity,
    ) -> Result<(), RpcError> {
        if identity.profile != self.profile_id || identity.session != sid {
            return Err(refusal_error(Refusal::OtherProfile, view));
        }
        let current = view
            .current_admission
            .as_ref()
            .and_then(|id| {
                view.authority
                    .receipts
                    .iter()
                    .find(|receipt| &receipt.id == id)
            })
            .filter(|receipt| {
                receipt.status == "started" && view.authority.route.matches_receipt(receipt)
            });
        if identity.execution_generation != view.generation
            || identity.route_generation != Some(view.authority.route.generation)
            || !view.running
            || view
                .cancel
                .as_ref()
                .is_some_and(CancellationToken::is_cancelled)
            || current.is_none_or(|receipt| {
                receipt.generation != identity.execution_generation
                    || receipt.workspace != identity.workspace
                    || receipt
                        .effect_actor()
                        .is_some_and(|actor| actor != &identity.actor)
            })
        {
            return Err(refusal_error(Refusal::StaleGeneration, view));
        }
        Ok(())
    }
}

/// An interrupting send's own admission: the running turn it names, and the one-time effect of
/// replacing it. Only a newly committed receipt reaches `committed`, so replaying a receipt
/// under the same submission identity stops neither the replacement nor any later turn.
#[derive(Default)]
pub(super) struct Interrupting {
    target: Option<String>,
}

impl Interrupting {
    /// `interrupt_admission_id` as the contract reads it: one named turn, never beside `queued`.
    pub(super) fn parse(params: &Value, queued: bool, canonical: bool) -> Result<Self, RpcError> {
        let target = optional_string(params, "interrupt_admission_id")?.map(str::to_owned);
        let refused = target.as_deref().is_some_and(|named| {
            queued || named.is_empty() || named.len() > 256 || named.chars().any(char::is_control)
        });
        if refused {
            return Err(RpcError::invalid(
                "An interrupting send cannot also be queued, and must name one admission",
            ));
        }
        // Only the native protocol has interrupting admissions; a legacy peer may not stop a turn.
        if target.is_some() && !canonical {
            return Err(RpcError::unsupported(
                "Interrupting a running turn requires the native gateway protocol",
            ));
        }
        Ok(Self { target })
    }

    /// A replacement needs both the ordinary submission grant and permission to stop a turn.
    pub(super) fn authorize(
        &self,
        shared: &Shared,
        peer: Option<&Peer>,
        params: &Value,
    ) -> Result<(), RpcError> {
        if !self.priority() {
            return Ok(());
        }
        let peer = peer
            .filter(|peer| shared.allows_method(peer, "session.interrupt"))
            .ok_or_else(|| RpcError::new(4403, "permission_denied", "Permission denied"))?;
        if let Some(member) = &peer.member {
            shared.authorize_member_rpc(member, "session.interrupt", params)?;
        }
        Ok(())
    }

    /// An interrupting admission takes the next slot ahead of older queued work and runs alone.
    pub(super) fn priority(&self) -> bool {
        self.target.is_some()
    }

    /// A replacement may pass queued work, but a failed claim must keep its slot
    /// until its controller retries it. Ordinary queued submissions can still wait.
    pub(super) fn waits_behind_pending(&self, pending: usize, queue: bool, view: &View) -> bool {
        pending > 0 && !queue && (!self.priority() || view.failed_queue_head().is_some())
    }

    /// A replay returns before this check. Only a live, named turn will be stopped.
    pub(super) fn check_controller(
        &self,
        view: &View,
        actor: &EffectActor,
    ) -> Result<(), RpcError> {
        if let Some(target) = &self.target
            && view.running
            && view.current_admission.as_ref() == Some(target)
        {
            Shared::check_active_actor(view, actor)?;
        }
        Ok(())
    }

    /// The effect of a newly committed replacement: stop the turn it names. The replay path in
    /// `admit` returns before this, which is what keeps a retry from stopping the replacement.
    pub(super) fn committed(&self, session: &LiveSession) {
        if let Some(target) = &self.target {
            Shared::stop_replaced_turn(session, target);
        }
    }
}
