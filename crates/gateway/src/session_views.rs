use super::*;

impl Shared {
    pub(super) fn session_audience(&self, summary: &SessionSummary) -> Value {
        if summary.member_readable == Some(false) {
            return json!({"kind":"retired"});
        }
        match self.library.active_roster_audience(summary) {
            Ok(Some(audience)) => json!(audience),
            Err(_) => json!({"kind":"retired"}),
            Ok(None) => match &summary.project_id {
                Some(project) => json!({"kind":"project","project_id":project}),
                None => json!({"kind":"general"}),
            },
        }
    }

    pub(super) fn info(&self, session: &LiveSession) -> Value {
        self.info_for(session, None)
    }

    pub(super) fn info_for(&self, session: &LiveSession, peer: Option<&Peer>) -> Value {
        let configured_approval_mode = session.configured_approval_mode();
        let summary = lock(&session.summary);
        let settings = lock(&session.settings);
        let config = lock(&session.config);
        let view = lock(&session.view);
        let mut info = self.session_info(&summary, &settings, &config, &view);
        if let Some(peer) = peer {
            approval_hint(&mut info, peer, &summary, &settings);
        }
        with_approval_mode(info, &view, &configured_approval_mode)
    }

    pub(super) fn session_info(
        &self,
        summary: &SessionSummary,
        settings: &Settings,
        config: &Config,
        view: &View,
    ) -> Value {
        let provider = provider_name(
            config,
            settings
                .model_endpoint
                .as_ref()
                .and_then(|endpoint| endpoint.id.as_deref()),
            settings.generation_options.provider_group.as_deref(),
        );
        let provider_changed = config
            .cliproxyapi
            .as_ref()
            .and_then(|options| options.imported.as_ref())
            .and_then(|profile| profile.error.as_deref())
            == Some(provider_catalog::PROVIDER_CHANGED);
        let mut info = json!({ "desktop_protocol":PROTOCOL,"version":concat!(env!("CARGO_PKG_VERSION"),"-rust"),
            "model":config.model,"provider":provider,"provider_kind":config.kind,"profile_id":self.profile_id,"profile_name":self.profile_name,
            "title":summary.title,"source":settings.source,"stored_session_id":summary.id,"hidden":summary.hidden,"archived":summary.archived,
            "project_id":summary.project_id,"generation_options":settings.generation_options,"cwd":settings.cwd.as_ref().map(|p|p.to_string_lossy().to_string()).unwrap_or_default(),
            "running":view.running,"pending":view.authority.pending(&self.profile_id, &summary.id, self.authority_epoch),"execution_generation":view.generation,"revision":view.revision,
            "turn_started_at":view.started,"started_at":epoch_time(&summary.created_at),
            "yolo":false,"tools":{"rust":if settings.is_telegram_session() { vec![] } else { tool_names() }},"skills":{},"mcp_servers":[],
            "terminal_backend":"rust","replay_epoch":view.replay_epoch,"last_sequence":view.sequence,
            "credential_warning": if provider_changed {
                Some(provider_catalog::PROVIDER_CHANGED)
            } else if config.api_key.is_empty() && config.base_url.contains("openrouter.ai") {
                Some("Set MERCURY_API_KEY or OPENROUTER_API_KEY before starting the gateway")
            } else { None }
        });
        // A messaging chat's own route can override the profile's model, so a viewer that
        // opened the chat reads what its next turn runs instead of the profile default.
        if let Some(route) = settings.channel_route.as_deref()
            && let Some(model) = self.messaging.channel_model(self, route)
        {
            info["channel_model"] = model;
        }
        info
    }

    pub(super) fn snapshot(&self, session: &LiveSession, peer: &Peer, omit: bool) -> Value {
        let configured_approval_mode = session.configured_approval_mode();
        let summary = lock(&session.summary);
        let settings = lock(&session.settings);
        let config = lock(&session.config);
        let view = lock(&session.view);
        let mut snapshot = self.snapshot_locked(
            peer,
            omit,
            &configured_approval_mode,
            &summary,
            &settings,
            &config,
            &view,
        );
        delegation_snapshot(session, peer, &mut snapshot);
        snapshot
    }

    /// The resume path already owns the locks through `view`; do not reacquire
    /// them between choosing a replay cut and registering the subscription. The saved
    /// approval mode is read before those locks are taken.
    pub(super) fn snapshot_locked(
        &self,
        peer: &Peer,
        omit: bool,
        configured_approval_mode: &str,
        summary: &SessionSummary,
        settings: &Settings,
        config: &Config,
        view: &View,
    ) -> Value {
        let mut info = self.session_info(summary, settings, config, view);
        approval_hint(&mut info, peer, summary, settings);
        let info = with_approval_mode(info, view, configured_approval_mode);
        let id = summary.id.clone();
        let messages = transcript(&id, &view.history, Some(&view.authority));
        let can_view_requests = self.can_view_replay_approvals(peer, summary);
        let prompts: Vec<_> = view
            .approvals
            .values()
            .filter(|approval| {
                can_view_requests
                    && (!peer.scoped()
                        || !matches!(&approval.action, ApprovalAction::Identity { .. }))
            })
            .map(|approval| approval.payload.clone())
            .collect();
        let pending = can_view_requests
            .then(|| {
                live_tool_approvals(&view.approvals)
                    .next()
                    .map(|(_, approval)| &approval.payload)
            })
            .flatten();
        let mut result = json!({"session_id":id,"stored_session_id":id,"message_count":messages.len(),
        "messages":if omit {vec![]} else {messages},"info":info,"running":view.running,
        "messages_omitted":omit,"open_requests":view.clarifications.values().filter(|_| can_view_requests).map(|question|&question.payload).collect::<Vec<_>>(),"pending_approval":pending,
        "turn_started_at":view.started});
        if peer.canonical {
            result["authority_epoch"] = json!(self.authority_epoch);
            result["project_id"] = json!(summary.project_id);
            result["audience"] = self.session_audience(&summary);
            result["roster_audience"] = json!(summary.roster_audience);
            if let Some(actor) = peer.member {
                result["scope_id"] =
                    json!(self.member_session_scope(actor.profile(), &summary).ok());
            }
            result["replay_epoch"] = json!(view.replay_epoch);
            result["last_sequence"] = json!(view.sequence);
            result["subscription_id"] = json!(format!("{}:{id}", peer.id));
            result["revision"] = json!(view.revision);
            result["execution_generation"] = json!(view.generation);
            result["pending"] = view
                .authority
                .pending(&self.profile_id, &id, self.authority_epoch);
            result["latest_receipt"] = json!(
                view.authority
                    .receipts
                    .iter()
                    .rev()
                    .find(|r| r.status == "terminal")
                    .map(|r| r.value(&self.profile_id, &id, self.authority_epoch, true))
            );
            if !omit {
                let mut history = view.history.clone();
                history.clear_provider_continuations();
                for turn in &mut history.turns {
                    turn.context.clear();
                }
                result["native_history"] = json!(history);
            }
            result["prompts"] = json!(prompts);
        }
        result
    }

    pub(super) async fn list(
        self: &Arc<Self>,
        params: &Value,
        peer: &Peer,
        active: bool,
    ) -> RpcResult {
        if params["cursor"].is_string() {
            return Err(RpcError::unsupported(
                "Cursor pagination is not implemented; use limit",
            ));
        }
        let limit = params["limit"].as_u64().unwrap_or(200).min(1000) as usize;
        let title = optional_string(params, "title")?;
        let query = optional_string(params, "query")?.map(str::to_lowercase);
        let workspace = optional_string(params, "workspace")?.map(PathBuf::from);
        let scope = optional_string(params, "scope")?.unwrap_or(if peer.canonical {
            "live"
        } else {
            "stored"
        });
        if !matches!(scope, "live" | "stored") {
            return Err(RpcError::invalid("scope must be live or stored"));
        }
        let archive = match optional_string(params, "archive")? {
            None | Some("active") => mercury_library::ArchiveFilter::Active,
            Some("archived") => mercury_library::ArchiveFilter::Archived,
            Some("all") => mercury_library::ArchiveFilter::All,
            Some(_) => {
                return Err(RpcError::invalid(
                    "archive must be active, archived, or all",
                ));
            }
        };
        let filter = ListFilter {
            limit,
            title: title.map(str::to_owned),
            query,
            workspace,
            archive,
            include_hidden: params["include_hidden"].as_bool().unwrap_or(false),
            live_only: active || (peer.canonical && scope == "live"),
            canonical: peer.canonical,
            compact: active && !peer.canonical,
            scoped_sessions: peer
                .principal
                .as_ref()
                .and_then(|p| p.grant.as_ref())
                .map(|g| g.sessions.clone()),
        };
        // Snapshot the live table so disk reads never hold the gateway-wide session lock.
        let sessions: HashMap<String, Arc<LiveSession>> = self.sessions.lock().await.clone();
        let shared = Arc::clone(self);
        let member = peer.member;
        let rows = tokio::task::spawn_blocking(move || {
            shared.list_rows(&sessions, &filter, member.as_ref())
        })
        .await
        .map_err(RpcError::internal)??;
        if peer.canonical {
            Ok(
                json!({"sessions":rows,"scope":scope,"profile_name":self.profile_name,
            "next_cursor":null,"project_scope_available":true,"audience_available":true}),
            )
        } else {
            Ok(json!({"sessions":rows}))
        }
    }

    /// One unreadable conversation is left out rather than hiding every other row.
    pub(super) fn list_rows(
        &self,
        sessions: &HashMap<String, Arc<LiveSession>>,
        filter: &ListFilter,
        member: Option<&teams::PolicyActor>,
    ) -> Result<Vec<Value>, RpcError> {
        let mut rows = Vec::new();
        for summary in self
            .library
            .list_sessions(&mercury_library::SessionQuery {
                archive: filter.archive,
                include_hidden: filter.include_hidden,
                ..Default::default()
            })
            .map_err(RpcError::internal)?
        {
            if filter
                .scoped_sessions
                .as_ref()
                .is_some_and(|ids| !ids.contains(&summary.id))
            {
                continue;
            }
            if rows.len() >= filter.limit {
                break;
            }
            if member.is_some_and(|actor| !self.member_views_session(actor, &summary)) {
                continue;
            }
            if filter.live_only && !sessions.contains_key(&summary.id) {
                continue;
            }
            if filter.title.as_ref().is_some_and(|t| t != &summary.title) {
                continue;
            }
            if filter.query.as_ref().is_some_and(|q| {
                !summary.title.to_lowercase().contains(q) && !summary.id.contains(q)
            }) {
                continue;
            }
            let Ok(settings) = Settings::read(&summary.directory) else {
                eprintln!(
                    "Skipped conversation {} with unreadable gateway settings",
                    summary.id
                );
                continue;
            };
            let cwd = self
                .library
                .workspace_for_session(&summary.id)
                .map_err(RpcError::internal)?
                .or(settings.cwd);
            if filter
                .workspace
                .as_ref()
                .is_some_and(|w| cwd.as_ref().is_none_or(|c| !c.starts_with(w)))
            {
                continue;
            }
            if filter.scoped_sessions.is_some() {
                rows.push(json!({"id":summary.id,"session_id":summary.id,"title":summary.title,"archived":summary.archived}));
                continue;
            }
            let (history, running, authority) = if let Some(session) = sessions.get(&summary.id) {
                let view = lock(&session.view);
                (
                    view.history.clone(),
                    view.running,
                    Some(view.authority.clone()),
                )
            } else {
                match read_record(&summary.directory) {
                    Ok(record) => (record.history, false, record.authority),
                    Err(_) => {
                        eprintln!(
                            "Skipped conversation {} with an unreadable transcript",
                            summary.id
                        );
                        continue;
                    }
                }
            };
            let message_count = message_count(&history);
            let model = settings
                .model
                .unwrap_or_else(|| self.provider().model.clone());
            let preview = history
                .turns
                .first()
                .map(|t| shorten(&t.prompt, 160))
                .unwrap_or_default();
            let last_reply = visible_last_reply(&history, authority.as_ref());
            if filter.compact {
                rows.push(json!({"current":false,"id":summary.id,"last_active":epoch_time(&summary.updated_at),
                "message_count":message_count,"model":model,"preview":preview,"session_key":summary.id,
                "source":settings.source,"started_at":epoch_time(&summary.created_at),"status":if running {"running"} else {"idle"},"title":summary.title}));
            } else {
                let mut row = json!({"id":summary.id,"title":summary.title,"preview":preview,"started_at":epoch_time(&summary.created_at),"message_count":message_count,"source":settings.source,"archived":summary.archived,"hidden":summary.hidden,"pinned":summary.pinned});
                if filter.canonical {
                    row["session_id"] = json!(summary.id);
                    row["project_id"] = json!(summary.project_id);
                    row["audience"] = self.session_audience(&summary);
                    row["roster_audience"] = json!(summary.roster_audience);
                    if let Some(actor) = member {
                        row["scope_id"] =
                            json!(self.member_session_scope(actor.profile(), &summary).ok());
                    }
                    row["running"] = json!(running);
                    row["model"] = json!(model);
                    row["last_reply"] = json!(last_reply);
                    row["cwd"] = json!(cwd);
                    row["workspace"] = row["cwd"].clone();
                    // Conversation activity, as the library orders chats: a rename or a pin changes
                    // `updated_at` but is not activity.
                    row["last_active_at"] = json!(epoch_time(summary.recency()));
                }
                rows.push(row);
            }
        }
        Ok(rows)
    }

    pub(super) fn can_view_replay_approvals(&self, peer: &Peer, summary: &SessionSummary) -> bool {
        peer.member.is_none_or(|actor| {
            self.authorize_member_session(&actor, summary, &["view_approvals"])
                .is_ok()
        })
    }
    pub(super) async fn events_stats(&self) -> RpcResult {
        // Stock ``event_replay.replay_stats``: process-wide replay-buffer
        // occupancy. Mercury has no separate process cap; the process bound
        // is the per-session cap times the session cap.
        let sessions: Vec<_> = self.sessions.lock().await.values().cloned().collect();
        let (mut counted, mut events, mut bytes) = (0usize, 0usize, 0usize);
        for session in &sessions {
            let view = lock(&session.view);
            if view.sequence > 0 {
                counted += 1;
            }
            events += view.replay.len();
            bytes += view.replay_bytes;
        }
        Ok(json!({"sessions":counted,"events":events,"bytes":bytes,
        "max_per_session":MAX_REPLAY_EVENTS,"max_bytes_per_session":MAX_REPLAY_BYTES,
        "max_bytes_process":MAX_SESSIONS * MAX_REPLAY_BYTES}))
    }
}
