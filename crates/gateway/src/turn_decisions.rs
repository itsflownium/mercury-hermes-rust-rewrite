use super::*;

impl Shared {
    pub(super) async fn interrupt(
        self: &Arc<Self>,
        params: &Value,
        peer: &Peer,
        admission: bool,
    ) -> RpcResult {
        let session = self.attached(params, peer).await?;
        let summary = lock(&session.summary).clone();
        let id = summary.id.clone();
        let action = if admission {
            "cancel_turn"
        } else {
            "interrupt_turn"
        };
        let mut view = lock(&session.view);
        peer.check_native_route(&view)?;
        let mut requested = None;
        if admission {
            let admission_id = required_string(params, "admission_id")?;
            requested = Some(admission_id.to_owned());
            let receipt = view
                .authority
                .receipts
                .iter()
                .find(|r| r.id == admission_id)
                .cloned()
                .ok_or_else(|| RpcError::new(4004, "not_found", "Admission is not retained"))?;
            receipt.check_controller(peer)?;
            if receipt.status == "terminal" {
                return Ok(receipt.value(&self.profile_id, &id, self.authority_epoch, false));
            }
            if matches!(receipt.status.as_str(), "queued" | "parked") {
                let mut next = view.authority.clone();
                let pending = next
                    .receipts
                    .iter_mut()
                    .find(|r| r.id == admission_id)
                    .expect("found admission");
                pending.status = "terminal".into();
                pending.outcome = Some("cancelled".into());
                let result = pending.value(&self.profile_id, &id, self.authority_epoch, false);
                let round = pending.group.as_ref().map(|group| group.round.clone());
                let open_round = view.open_group_round(round.as_deref());
                let occurrence = pending.loop_occurrence.clone();
                if let Some(round) = &round {
                    next.cancel_group(round);
                }
                if let Some(occurrence) = occurrence
                    && let Some(state) = next.session_loop.as_mut()
                {
                    state.settle(
                        &occurrence,
                        "cancelled",
                        "",
                        None,
                        chrono::Utc::now().timestamp_millis(),
                    );
                }
                self.member_session_publication(peer.member, &summary, &[action], || {
                    next.persist(&session.writer, None)
                        .map_err(RpcError::internal)
                })?;
                view.authority = next;
                view.clear_claim_failure_for(admission_id);
                view.revision += 1;
                self.emit_group_round_settlement_locked(&session, &id, &mut view, open_round);
                drop(view);
                self.scheduler_notify.notify_one();
                self.emit(&session, "session.info", self.info(&session));
                if let Err(error) = self.start_next_for(session.clone(), Some(peer)) {
                    self.emit(&session, "error", json!({"message":error.to_string()}));
                }
                return Ok(result);
            }
            // A member the running claim started answers for that one execution: a
            // cancel addressed to it stops the turn and reports this member's receipt.
            if !Self::answers_for_active_turn(&view, &receipt) {
                return Err(RpcError::new(
                    4001,
                    "admission_started",
                    "The requested admission is not the active turn",
                ));
            }
        } else if peer.canonical {
            let generation = params["execution_generation"].as_u64().ok_or_else(|| {
                RpcError::invalid("execution_generation is required on native controls")
            })?;
            if generation != view.generation {
                return Err(RpcError::fenced(
                    "stale_generation",
                    "This control refers to an older turn",
                    &view,
                ));
            }
        }
        let interrupted = view.running;
        if interrupted && !admission {
            Self::check_active_controller(&view, peer)?;
            // A session interrupt also parks queued work; a scoped actor may not
            // park a different actor's admissions as a side effect.
            for queued in view
                .authority
                .receipts
                .iter()
                .filter(|r| r.status == "queued")
            {
                queued.check_controller(peer)?;
            }
        }
        self.member_session_publication(peer.member, &summary, &[action], || {
            Self::stop_active_turn(&session, &mut view, !admission)
        })?;
        if admission {
            // The requested member answers for itself, whether it headed the claimed
            // snapshot or followed it in the same execution.
            let requested = requested
                .as_deref()
                .expect("the admission branch names the receipt");
            let receipt = view
                .authority
                .receipts
                .iter()
                .find(|r| r.id == requested)
                .expect("the requested admission is retained");
            return Ok(receipt.value(&self.profile_id, &id, self.authority_epoch, false));
        }
        if peer.canonical {
            Ok(
                json!({"ref":{"profile_id":self.profile_id,"session_id":id},"instance_id":self.instance_id,"authority_epoch":self.authority_epoch,
            "revision":view.revision,"execution_generation":view.generation,"execution_state":if view.running {"running"} else {"idle"}}),
            )
        } else {
            Ok(
                json!({"status":if interrupted {"interrupted"} else {"not_interrupted"},"interrupted":interrupted}),
            )
        }
    }

    /// Whether `receipt` is the receipt the running turn answers for: the claimed head,
    /// or a member that same claim started. Independent, later input is neither, so it
    /// keeps waiting for the next claim.
    pub(super) fn answers_for_active_turn(view: &View, receipt: &Receipt) -> bool {
        let Some(active) = view.current_admission.as_ref() else {
            return false;
        };
        if &receipt.id == active {
            return true;
        }
        matches!(receipt.status.as_str(), "started" | "unknown")
            && view
                .authority
                .receipts
                .iter()
                .any(|row| &row.id == active && row.same_execution(receipt))
    }

    pub(super) async fn respond(&self, params: &Value, peer: &Peer) -> RpcResult {
        let session = self.attached(params, peer).await?;
        let _settlement = self.admitted_operations.token();
        let choice = optional_string(params, "choice")?.unwrap_or("deny");
        if !matches!(choice, "once" | "deny") {
            return Err(RpcError::invalid(
                "Only the offered once and deny choices are supported",
            ));
        }
        let requested =
            optional_string(params, "prompt_id")?.or(optional_string(params, "request_id")?);
        if peer.canonical && requested.is_none() {
            return Err(RpcError::invalid("prompt_id is required"));
        }
        let all = params["all"].as_bool() == Some(true);
        let session_id = lock(&session.summary).id.clone();
        let settler = peer.effect_actor();
        let mut resolved = 0;
        let mut identity = Vec::new();
        {
            let settings = lock(&session.settings);
            let mut view = lock(&session.view);
            peer.check_native_route(&view)?;
            if peer.canonical {
                let generation = params["execution_generation"]
                    .as_u64()
                    .ok_or_else(|| RpcError::invalid("execution_generation is required"))?;
                // A draft review belongs to the chat, not a turn: it is fenced by the
                // generation it was opened at, so a turn started meanwhile does not strand it.
                let fence = requested
                    .filter(|_| !all)
                    .and_then(|id| view.approvals.get(id))
                    .filter(|approval| matches!(approval.action, ApprovalAction::Identity { .. }))
                    .and_then(|approval| approval.payload["execution_generation"].as_u64())
                    .unwrap_or(view.generation);
                if generation != fence {
                    return Err(RpcError::fenced(
                        "stale_generation",
                        "This approval belongs to an older turn",
                        &view,
                    ));
                }
            }
            let ids: Vec<_> = if all {
                live_tool_approvals(&view.approvals)
                    .map(|(id, _)| id.clone())
                    .collect()
            } else if let Some(id) = requested {
                vec![id.to_owned()]
            } else {
                // "The pending approval" means this actor's live tool approval; a draft
                // review and another actor's request are answered only by id.
                live_tool_approvals(&view.approvals)
                    .find(|(_, approval)| {
                        approval.identity.as_ref().is_some_and(|identity| {
                            self.check_prompt_identity(
                                &session_id,
                                &view,
                                settings.cwd.as_deref(),
                                identity,
                                &settler,
                            )
                            .is_ok()
                        })
                    })
                    .map(|(id, _)| id.clone())
                    .into_iter()
                    .collect()
            };
            for id in ids {
                if self.answer_tool_approval(
                    &session,
                    &session_id,
                    &mut view,
                    settings.cwd.as_deref(),
                    &id,
                    choice == "once",
                    &settler,
                    || Ok(()),
                )? {
                    resolved += 1;
                    continue;
                }
                let can_review = view.approvals.get(&id).is_some_and(|approval| {
                    matches!(&approval.action, ApprovalAction::Identity { peer: actor, .. }
                    if actor == &peer.id && requested == Some(id.as_str()) && peer.local_native
                        && approval.deadline.live())
                });
                if can_review
                    && let Some(Approval {
                        action: ApprovalAction::Identity { apply, .. },
                        timeout,
                        ..
                    }) = view.approvals.remove(&id)
                {
                    timeout.cancel();
                    if choice == "once" {
                        identity.push((id, apply));
                    } else {
                        resolved += 1;
                        self.emit_scoped_locked(
                            &session,
                            &session_id,
                            &mut view,
                            "approval.settled",
                            json!({"prompt_id":id,"request_id":id,"status":"resolved"}),
                            EventScope::Session,
                        );
                    }
                }
            }
        }
        let mut identity_failed = false;
        for (id, apply) in identity {
            let settlement = self.admitted_operations.token();
            let apply = tokio::task::spawn_blocking(move || {
                let _settlement = settlement;
                apply()
            });
            let status = if apply.await.is_ok_and(|result| result.is_ok()) {
                resolved += 1;
                "resolved"
            } else {
                identity_failed = true;
                "failed"
            };
            self.emit_scoped_locked(
                &session,
                &session_id,
                &mut lock(&session.view),
                "approval.settled",
                json!({"prompt_id":id,"request_id":id,"status":status}),
                EventScope::Session,
            );
        }
        if identity_failed {
            return Err(RpcError::new(
                4001,
                "ego_identity_stale",
                "The Identity draft could not be saved. Review it again.",
            ));
        }
        if peer.canonical && resolved == 0 {
            return Err(RpcError::new(
                4001,
                "prompt_stale",
                "Approval is no longer waiting; resume to refresh",
            ));
        }
        if peer.canonical {
            Ok(json!({"status":"resolved"}))
        } else {
            Ok(json!({"resolved":resolved}))
        }
    }
}
