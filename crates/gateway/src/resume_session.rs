use super::*;

impl Shared {
    pub(super) async fn resume(&self, params: &Value, peer: &Peer) -> RpcResult {
        let id = required_string(params, "session_id")?;
        let supplied_cursor = params["last_sequence"]
            .as_u64()
            .or_else(|| params["last_seen"].as_u64());
        let supplied_epoch = optional_string(params, "replay_epoch")?;
        let group_round = optional_string(params, "group_round_id")?;
        let omit = params["omit_messages"].as_bool().unwrap_or(false);
        let detach_others = params["detach_others"] == true;
        // The table stays locked while the destination and any reclaimed slot
        // change ownership. Request validation is complete before opening either.
        let mut sessions = self.sessions.lock().await;
        let (session, staged_slot) = self
            .open_session_locked(&mut sessions, id, detach_others.then_some(peer))
            .await?;
        let configured_approval_mode = session.configured_approval_mode();
        let snapshot = {
            let summary = lock(&session.summary);
            if let Some(actor) = peer.member {
                self.authorize_member_session(&actor, &summary, &["view_session"])?;
            }
            let can_view_requests = self.can_view_replay_approvals(peer, &summary);
            let settings = lock(&session.settings);
            let config = lock(&session.config);
            let view = lock(&session.view);
            let already_live = peer.events.is_live(id);
            let (remembered, missing_cutoff) = peer.events.take_replay(id);
            let (cursor, epoch, gap) = match (supplied_cursor, remembered.as_ref()) {
                (Some(cursor), _) => (Some(cursor), supplied_epoch, false),
                (None, _) if already_live => (None, None, false),
                (None, Some(position)) => (
                    Some(position.sequence),
                    Some(position.epoch.as_str()),
                    position.snapshot_required,
                ),
                (None, None) => (None, None, missing_cutoff || peer.events.has_gap(id)),
            };
            let mut snapshot_required =
                gap || cursor.is_some_and(|cursor| view.replay_requires_snapshot(cursor, epoch));
            let mut snapshot = self.snapshot_locked(
                peer,
                omit,
                &configured_approval_mode,
                &summary,
                &settings,
                &config,
                &view,
            );
            if peer.canonical
                && let Some(round) = group_round.or_else(|| {
                    view.authority.implicit_group_round(
                        view.current_admission.as_deref().filter(|_| view.running),
                    )
                })
                && let Some(outcome) = view.authority.group_round(round, view.running)
            {
                snapshot["group_round"] = outcome.value(round);
                snapshot["group_round_members"] = json!(view.round_members(round));
            }
            if peer.canonical
                && peer.check_native_route(&view).is_ok()
                && let Some(failure) = view.queued_claim_failure()
            {
                snapshot["queued_claim_failure"] = failure.clone();
            }
            if !already_live {
                let frames = match cursor {
                    Some(cursor) if !snapshot_required => view
                        .replay_after(cursor)
                        .map(|event| {
                            let mut event = project_event(
                                &visible_replay_event(event, can_view_requests),
                                peer.scoped(),
                            );
                            event["replayed"] = json!(true);
                            json!({"jsonrpc":"2.0","method":"event","params":event})
                                .to_string()
                                .into()
                        })
                        .collect::<Vec<Arc<str>>>(),
                    _ => Vec::new(),
                };
                let has_tail = !frames.is_empty();
                // Publication takes the same view lock. The writer releases
                // the new lane only after it sends the snapshot response.
                peer.subscribe(&session, id);
                if !peer.events.attach(id, frames) {
                    snapshot_required = true;
                } else if has_tail {
                    snapshot["replay_from_sequence"] = json!(cursor);
                }
            }
            if snapshot_required {
                snapshot["snapshot_required"] = json!(true);
                snapshot["truncated"] = json!(true);
            }
            delegation_snapshot(&session, peer, &mut snapshot);
            snapshot
        };

        if detach_others {
            for (previous, other) in sessions
                .iter()
                .filter(|(previous, _)| previous.as_str() != id)
            {
                peer.unsubscribe(other, previous);
            }
            if let Some(staged) = staged_slot {
                sessions.remove(&staged);
            }
        }
        Ok(snapshot)
    }

    pub(super) async fn attached(
        &self,
        params: &Value,
        peer: &Peer,
    ) -> std::result::Result<Arc<LiveSession>, RpcError> {
        let session = self.resolve(params).await?;
        if peer.canonical && !peer.allow_unattached && !lock(&session.peers).contains_key(&peer.id)
        {
            return Err(RpcError::new(
                4001,
                "not_attached",
                "Resume the session on this socket before controlling it",
            ));
        }
        Ok(session)
    }

    /// The staged upload a request names, resolved under the identity that submitted it.
    ///
    /// A member's descriptor resolves under that member's scope; every other caller
    /// resolves against the profile's own staging area. Resolution happens before the
    /// preview so a refused or unavailable source writes no blob.
    pub(super) fn staged_source(
        &self,
        session: &LiveSession,
        peer: &Peer,
        params: &Value,
    ) -> std::result::Result<Option<PathBuf>, RpcError> {
        Ok(
            match params.get("staged_upload").filter(|value| !value.is_null()) {
                Some(descriptor) => Some(
                    if let Some(member) = peer.member {
                        upload::resolve_scoped(&session.dir, member.member(), descriptor)
                    } else {
                        upload::resolve_staged(self.library.root(), descriptor)
                    }
                    .map_err(|_| RpcError::invalid("Invalid or unavailable staged upload"))?,
                ),
                None => None,
            },
        )
    }

    /// `session.detach {session_id, subscription_id, end_reason?}`: this peer hands the
    /// session back without closing it. A subscription this peer does not hold answers
    /// `detached:false` (upstream's mismatch verdict, never an error); a held one is
    /// dropped, so the peer can no longer submit, while the session keeps running for
    /// its other viewers or the next peer to resume it. With `end_reason` (a short
    /// snake_case label, as upstream stamps on the row) and no viewer left, an idle
    /// session is evicted like `session.close` — its stored row stays resumable.
    pub(super) async fn detach_session(&self, params: &Value, peer: &Peer) -> RpcResult {
        let id = required_string(params, "session_id")?.to_owned();
        let subscription_id = required_string(params, "subscription_id")?.to_owned();
        let end_reason = optional_string(params, "end_reason")?;
        if let Some(reason) = end_reason {
            let valid = reason.len() <= 32
                && reason
                    .chars()
                    .next()
                    .is_some_and(|c| c.is_ascii_lowercase())
                && reason.chars().all(|c| c.is_ascii_lowercase() || c == '_');
            if !valid {
                return Err(RpcError::invalid(
                    "end_reason must be a short snake_case label",
                ));
            }
        }
        let refused = json!({"session_id":id,"subscription_id":subscription_id,"detached":false});
        // Hold the session-table lock across the subscription check, the
        // unsubscribe, and the idle check + removal (as `session.close`
        // does). `session.resume` opens sessions under the same lock, so
        // another client cannot resume the session between the idle check
        // and the removal and then lose its live object to the eviction.
        let mut sessions = self.sessions.lock().await;
        let Some(session) = sessions.get(&id).cloned() else {
            return Ok(refused);
        };
        if subscription_id != format!("{}:{id}", peer.id)
            || !lock(&session.peers).contains_key(&peer.id)
        {
            return Ok(refused);
        }
        peer.unsubscribe(&session, &id);
        if end_reason.is_some() && Arc::strong_count(&session) == 2 && Self::detached_idle(&session)
        {
            sessions.remove(&id);
        }
        Ok(json!({"session_id":id,"subscription_id":subscription_id,"detached":true}))
    }
}
