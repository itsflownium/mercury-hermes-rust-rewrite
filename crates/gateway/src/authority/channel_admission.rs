use super::*;

impl Shared {
    pub(in super::super) async fn submit_peer(
        self: &Arc<Self>,
        params: &Value,
        grant: &PeerRouteGrant,
    ) -> RpcResult {
        let session_id = required_string(params, "session_id")?;
        let identity: PeerIdentity =
            serde_json::from_value(params["peer"].clone()).map_err(|_| {
                RpcError::invalid("peer must identify the agent, tenant, actor, and context")
            })?;
        if session_id != grant.session_id.as_str() || identity != grant.identity {
            return Err(RpcError::new(
                4403,
                "permission_denied",
                "Peer request is outside the route grant",
            ));
        }
        let route_generation = params["route_generation"]
            .as_u64()
            .filter(|generation| *generation > 0)
            .ok_or_else(|| RpcError::invalid("route_generation must be a positive integer"))?;
        if route_generation != grant.generation {
            return Err(RpcError::new(
                4001,
                "stale_route",
                "The request generation must match the route grant",
            ));
        }
        let request_id = required_string(params, "request_id")?;
        if request_id.trim().is_empty()
            || request_id.len() > 256
            || request_id.chars().any(char::is_control)
        {
            return Err(RpcError::invalid(
                "request_id must contain 1-256 bytes without control characters",
            ));
        }
        let text = required_string(params, "text")?;
        if !mercury_engine::text::valid_prompt(text) {
            return Err(RpcError::invalid("Enter a message within the prompt limit"));
        }
        let session = self.session(session_id).await?;
        let origin = AdmissionOrigin::Peer {
            admission: PeerAdmission {
                identity: grant.identity.clone(),
                request_id: request_id.into(),
            },
            grant: grant.clone(),
        };
        self.admit(
            session,
            text.into(),
            Vec::new(),
            None,
            true,
            &Default::default(),
            origin,
            None,
        )
        .await
    }

    pub(in super::super) async fn submit_loop(
        self: &Arc<Self>,
        session: Arc<LiveSession>,
        occurrence: LoopOccurrence,
    ) -> RpcResult {
        self.admit(
            session,
            String::new(),
            Vec::new(),
            None,
            true,
            &Default::default(),
            AdmissionOrigin::Loop(occurrence),
            None,
        )
        .await
    }

    pub(in super::super) async fn submit_channel(
        self: &Arc<Self>,
        session: Arc<LiveSession>,
        text: String,
        attachments: Vec<Attachment>,
        id: String,
    ) -> RpcResult {
        Attachment::validate_set(&attachments)
            .map_err(|error| RpcError::invalid(error.to_string()))?;
        if (text.trim().is_empty() && attachments.is_empty()) || text.len() > MAX_PROMPT_BYTES {
            return Err(RpcError::invalid("Invalid channel input"));
        }
        self.admit(
            session,
            text,
            attachments,
            Some(id),
            true,
            &Default::default(),
            AdmissionOrigin::Channel,
            None,
        )
        .await
    }

    pub(in super::super) fn start_channel_turn(
        self: &Arc<Self>,
        session: Arc<LiveSession>,
        id: &str,
        permissions: ChannelExecution,
    ) -> Result<()> {
        let _admissions = lock(&self.admissions);
        if let Some(first) = self.claim_channel(&session, id, permissions)? {
            self.register_worker(session, first);
        }
        Ok(())
    }

    pub(in super::super) fn claim_channel(
        &self,
        session: &LiveSession,
        id: &str,
        permissions: ChannelExecution,
    ) -> Result<Option<Claim>> {
        ensure!(
            lock(&session.settings).channel_route.is_some(),
            "Expected a channel session"
        );
        self.claim_pending_locked(
            session,
            Some((id, permissions)),
            QueueClaimSource::Connector,
        )
    }

    /// Settle a withdrawn channel input without claiming a turn. A running
    /// receipt must settle through its own worker.
    pub(in super::super) fn retire_channel_submission(
        &self,
        session: &LiveSession,
        id: &str,
        reason: &str,
    ) -> Result<bool> {
        ensure!(
            lock(&session.settings).channel_route.is_some(),
            "Expected a channel session"
        );
        let mut view = lock(&session.view);
        let mut next = view.authority.clone();
        let Some(receipt) = next
            .receipts
            .iter_mut()
            .find(|receipt| receipt.input_id.as_deref() == Some(id))
        else {
            return Ok(true);
        };
        match receipt.status.as_str() {
            "queued" => {
                receipt.status = "terminal".into();
                receipt.outcome = Some("cancelled".into());
                receipt.result = Some(json!({"status":"cancelled","reason":reason}));
            }
            "terminal" => return Ok(true),
            _ => return Ok(false),
        }
        next.persist(&session.writer, None)?;
        view.authority = next;
        view.revision += 1;
        Ok(true)
    }

    pub(in super::super) async fn submit_telegram(
        self: &Arc<Self>,
        session: Arc<LiveSession>,
        text: String,
        submission_id: String,
    ) -> RpcResult {
        if !mercury_engine::text::valid_prompt(&text) {
            return Err(RpcError::invalid("Invalid Telegram submission"));
        }
        self.admit(
            session,
            text,
            Vec::new(),
            Some(submission_id),
            true,
            &Default::default(),
            AdmissionOrigin::Telegram,
            None,
        )
        .await
    }

    pub(in super::super) fn start_telegram_turn(
        self: &Arc<Self>,
        session: Arc<LiveSession>,
    ) -> Result<()> {
        let _admissions = lock(&self.admissions);
        if let Some(first) = self.claim_telegram_turn(&session)? {
            self.register_worker(session, first);
        }
        Ok(())
    }

    pub(in super::super) fn claim_telegram_turn(
        &self,
        session: &LiveSession,
    ) -> Result<Option<Claim>> {
        ensure!(
            lock(&session.settings).is_telegram_session(),
            "Expected a Telegram conversation"
        );
        self.claim_pending_locked(session, None, QueueClaimSource::Connector)
    }

    pub(crate) fn submission_receipt(
        &self,
        session: &LiveSession,
        submission_id: &str,
    ) -> Option<Value> {
        let sid = lock(&session.summary).id.clone();
        lock(&session.view)
            .authority
            .receipts
            .iter()
            .find(|r| r.input_id.as_deref() == Some(submission_id))
            .map(|r| r.value(&self.profile_id, &sid, self.authority_epoch, true))
    }
}
