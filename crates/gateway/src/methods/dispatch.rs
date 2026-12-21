use super::*;

mod configuration;
mod profile_settings;
mod project_settings;
mod relay;
mod server_probes;
mod session_queries;
mod spawn_trees;
mod tool_settings;

use crate::profile_registry::{self, Access, Method, PluginAction, access};

impl Peer {
    fn profile_write_allowed(&self, method: &str) -> bool {
        self.local_native || (self.member.is_some() && access(method) == Some(Access::Member))
    }

    /// A method with a permitted read and restricted actions stays visible.
    /// Dispatch still checks the action, profile, session and current grants.
    pub(crate) fn advertises(&self, method: &str) -> bool {
        match method {
            "provider.set" | "model.save_key" | "model.disconnect" => self.provider_admin,
            "cron.chat"
            | "cron.trigger"
            | "prompt.resume_queue"
            | "prompt.resume_parked"
            | "prompt.resolve_unknown" => self.canonical,
            "shell.exec" | "memory.providers" | "memory.provider.set" | "plugins.memory.sync" => {
                self.local_native
            }
            name if name.starts_with("messaging.") || name.starts_with("telegram.") => {
                self.local_native
            }
            name if access(name).is_none() => true,
            name if !self.canonical => Shared::legacy_profile_read(name, &Value::Null, self),
            name if access(name).is_some_and(Access::restricted) => {
                self.profile_write_allowed(name)
            }
            _ => true,
        }
    }
}

fn mutates_plugins(method: &str, params: &Value) -> bool {
    method == "plugins.manage" && PluginAction::parse(params).is_some_and(PluginAction::writes)
}

/// Which stored sessions one `session.prune` request selects.
#[derive(Clone, Copy)]
pub(super) enum PruneMode {
    /// `ids`: the named chats, whatever their state.
    Named,
    /// `filters.older_than_days`: archived chats last used before the cutoff.
    OlderThan(chrono::DateTime<chrono::Utc>),
    /// `never_active_days`: never-used chats created before the cutoff.
    NeverActive(chrono::DateTime<chrono::Utc>),
    /// `empty`: native drafts nobody has sent a message in.
    Empty,
}

impl PruneMode {
    /// Whether the stored row is still one this mode deletes. Asked for the
    /// listing and again inside the catalog writes of each deletion.
    fn selects(self, summary: &mercury_library::SessionSummary) -> bool {
        let before = |stamp: &str, cutoff| {
            chrono::DateTime::parse_from_rfc3339(stamp)
                .is_ok_and(|time| time.with_timezone(&chrono::Utc) < cutoff)
        };
        match self {
            Self::Named => true,
            Self::OlderThan(cutoff) => {
                summary.archived && !summary.pinned && before(summary.recency(), cutoff)
            }
            Self::NeverActive(cutoff) => {
                summary.last_active.is_none()
                    && !summary.pinned
                    && before(&summary.created_at, cutoff)
            }
            Self::Empty => summary.is_empty_draft() && !summary.pinned,
        }
    }
}

/// What a prune did to its candidates, in order.
#[derive(Default)]
pub(super) struct Pruned {
    pub(super) deleted: Vec<String>,
    /// Candidates that stopped being eligible before their deletion.
    pub(super) spared: Vec<String>,
}

impl Shared {
    async fn model_catalog_options(&self, params: &Value, peer: &Peer) -> RpcResult {
        use futures_util::{StreamExt, stream};
        let member = peer.member.is_some();
        let refresh = params["refresh"].as_bool().unwrap_or(false);
        let current = self.profile_model();
        let default_model = current.config.model.clone();
        let current = provider_catalog::Entry {
            id: "current".into(),
            name: String::new(),
            config: current.config,
        };
        let root = self.library.root().to_owned();
        let mut entries = vec![current];
        if peer.local_native && !member {
            entries.extend(blocking(move || provider_catalog::entries(&root)).await?);
        }
        let mut selected_group = None;
        let endpoint_ids: std::collections::HashSet<_> =
            entries.iter().map(|entry| entry.id.clone()).collect();
        if let Some(selected) = optional_string(params, "provider")? {
            if member && !matches!(selected, "" | "current") {
                return Err(RpcError::unsupported(
                    "Only the current provider is available",
                ));
            }
            let route = self.select_model_provider(selected, peer.local_native && !member)?;
            selected_group = route.group;
            let is_current = selected.is_empty()
                || matches!(selected, "current" | "cpa-current")
                || selected.starts_with("cpa-current-")
                || selected == provider_label(&entries[0].config);
            let id = route
                .endpoint
                .as_ref()
                .filter(|_| !is_current)
                .and_then(|endpoint| endpoint.id.as_deref())
                .unwrap_or("current");
            entries.retain(|entry| entry.id == id);
        }
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(32);
        let selection = selected_group.as_deref();
        let endpoint_ids = &endpoint_ids;
        let mut providers: Vec<_> = stream::iter(entries.into_iter().enumerate()).map(|(index, entry)| async move {
            let config = entry.config;
            let current = entry.id == "current";
            let discovery = tokio::time::timeout_at(deadline, listed_models(config.clone(), refresh)).await;
            let (catalog, warning, authenticated) = match discovery {
                Ok(Ok(catalog)) => (Some(catalog), None, Some(true)),
                result => {
                    let error = match result {
                        Ok(Err(error)) => format!("{error:#}"),
                        Err(_) => "Model discovery timed out".into(),
                        Ok(Ok(_)) => unreachable!(),
                    };
                    let cached = config.clone();
                    let models = tokio::task::spawn_blocking(move || mercury_engine::models::cached_catalog(&cached)).await.ok().flatten();
                    let refused = ["HTTP 401", "HTTP 403"].iter().any(|status| error.contains(status));
                    (models, Some(error), refused.then_some(false))
                }
            };
            let listed: Vec<_> = catalog.as_ref().map_or_else(
                || (!config.model.is_empty()).then_some(config.model.as_str()).into_iter().collect(),
                |models| models.iter().filter(|model| match selection {
                    Some(group) => model.provider_groups.iter().any(|id| id == group),
                    None => !model.group_only,
                }).map(|model| model.id.as_str()).collect(),
            );
            let name = if member {
                "Current provider".into()
            } else if !entry.name.is_empty() && !config.contains_credential(&entry.name) {
                entry.name
            } else if config.kind == mercury_engine::ProviderKind::CliProxyApi {
                "CLIProxyAPI".into()
            } else {
                config.base_url.clone()
            };
            let mut validation = config.clone();
            if validation.model.is_empty() {
                validation.model = "catalog".into();
            }
            let validation = validation.validate_model_route(selection);
            let warning = warning.or_else(|| validation.as_ref().err().map(ToString::to_string));
            let warning = warning.map(|warning| if member { "Model discovery is unavailable".into() } else { warning });
            let authenticated = if validation.is_ok() { authenticated } else { Some(false) };
            let mut provider = json!({
                "slug":entry.id,"name":name,"total_models":listed.len(),"models":listed,
                "is_current":current,"api_url":(!member).then_some(&config.base_url),"authenticated":authenticated,"warning":warning,
            });
            if !member && config.kind == mercury_engine::ProviderKind::CliProxyApi {
                let mut groups = std::collections::BTreeMap::<_, Vec<_>>::new();
                for model in catalog.iter().flatten() {
                    for group in &model.provider_groups {
                        groups.entry(group.as_str()).or_default().push(&model.id);
                    }
                }
                let slug = if current { "cpa-current" } else { &entry.id };
                provider["groups"] = json!(groups.into_iter().map(|(group, models)| {
                    let name = config.cliproxyapi.as_ref().map_or_else(
                        || mercury_engine::models::provider_group_label(group),
                        |settings| settings.group_label(group),
                    );
                    let alias = format!("{slug}-{group}");
                    let provider = if current || !endpoint_ids.contains(&alias) {
                        alias
                    } else {
                        format!("endpoint:{}:{group}", entry.id)
                    };
                    json!({"slug":group,"provider":provider,"name":name,"models":models})
                }).collect::<Vec<_>>());
                let details = catalog.into_iter().flatten().filter(|model| {
                    selection.is_none_or(|group| model.provider_groups.iter().any(|id| id == group))
                }).map(|model| model.for_provider_group(selection)).collect::<Vec<_>>();
                provider["model_details"] = json!(details);
            }
            (index, provider)
        }).buffer_unordered(8).collect().await;
        providers.sort_by_key(|(index, _)| *index);
        let mut aliases = std::collections::BTreeMap::<String, usize>::new();
        for (_, provider) in &providers {
            for group in provider["groups"].as_array().into_iter().flatten() {
                if let Some(alias) = group["provider"].as_str() {
                    *aliases.entry(alias.to_owned()).or_default() += 1;
                }
            }
        }
        for (_, provider) in &mut providers {
            let id = provider["slug"].as_str().unwrap_or_default().to_owned();
            if id == "current" {
                continue;
            }
            for group in provider["groups"].as_array_mut().into_iter().flatten() {
                if group["provider"]
                    .as_str()
                    .is_some_and(|alias| aliases.get(alias).copied().unwrap_or_default() > 1)
                    && let Some(group_id) = group["slug"].as_str()
                {
                    group["provider"] = json!(format!("endpoint:{id}:{group_id}"));
                }
            }
        }
        Ok(
            json!({"providers":providers.into_iter().map(|(_, provider)| provider).collect::<Vec<_>>(),
            "model":default_model,"provider":"current"}),
        )
    }

    /// Best known verification evidence for a cwd/session (contract
    /// `verification.status`). Read-only: never runs checks. Mercury has no
    /// verification ledger, so evidence is the latest terminal run already
    /// recorded in the session transcript and edits are the checkpoint
    /// store's recorded writes; with checkpoints off, `changed_paths` is
    /// null (not checked) rather than an empty list. Read failures fail open
    /// to `unknown`, as upstream's handler does.
    async fn verification_status(self: &Arc<Self>, params: &Value, peer: &Peer) -> RpcResult {
        let _profile = optional_string(params, "profile")?;
        let sid = optional_string(params, "session_id")?
            .or(optional_string(params, "session_key")?)
            .map(str::trim)
            .filter(|sid| !sid.is_empty())
            .map(str::to_owned);
        let cwd = optional_string(params, "cwd")?
            .map(str::trim)
            .filter(|cwd| !cwd.is_empty())
            .map(PathBuf::from);
        // A member only ever sees evidence from sessions it may view.
        let sid = match (&sid, &peer.member) {
            (Some(sid), Some(actor)) => match self.library.session(sid) {
                Ok(summary) if self.member_views_session(actor, &summary) => Some(sid.clone()),
                _ => None,
            },
            _ => sid,
        };
        let mut live_turns: Option<Vec<mercury_engine::Turn>> = None;
        let mut live_cwd = None;
        if let Some(sid) = &sid
            && let Some(session) = self.sessions.lock().await.get(sid).cloned()
        {
            // Settings before view, matching `info`: nested guards in the
            // opposite order deadlock concurrent verification/info calls.
            live_cwd = lock(&session.settings).cwd.clone();
            let view = lock(&session.view);
            live_turns = Some(view.history.turns.clone());
        }
        let turns: Result<Option<Vec<mercury_engine::Turn>>, anyhow::Error> = match live_turns {
            Some(turns) => Ok(Some(turns)),
            None => {
                let library = self.library.clone();
                let history_sid = sid.clone();
                match blocking(
                    move || -> anyhow::Result<Option<Vec<mercury_engine::Turn>>> {
                        let Some(sid) = &history_sid else {
                            return Ok(None);
                        };
                        let Ok(dir) = library.session_dir(sid) else {
                            return Ok(None);
                        };
                        Ok(Some(read_history(&dir)?.turns))
                    },
                )
                .await
                {
                    Ok(turns) => Ok(turns),
                    Err(error) => Err(anyhow::anyhow!("{error:?}")),
                }
            }
        };
        let workspace = match &sid {
            Some(sid) => self.library.workspace_for_session(sid).ok().flatten(),
            None => None,
        };
        let candidate = cwd.or(live_cwd).or(workspace).or(self
            .library
            .selected_project()
            .ok()
            .flatten()
            .map(|project| project.path));
        let root = candidate.map(|path| path.canonicalize().unwrap_or(path));
        let profile_root = self.library.root().to_path_buf();
        blocking(move || Ok(verification_document(root, sid, turns, profile_root))).await
    }

    /// Delete the candidates in order and stop at the first failure. Earlier
    /// deletions are permanent, so the error carries exactly what committed.
    pub(super) async fn prune_each(
        self: &Arc<Self>,
        candidates: &[String],
        mode: PruneMode,
        peer: &Peer,
    ) -> std::result::Result<Pruned, RpcError> {
        let eligible: Arc<mercury_library::DeletionGuard> =
            Arc::new(move |summary| mode.selects(summary));
        let mut pruned = Pruned::default();
        for (index, id) in candidates.iter().enumerate() {
            let failure = match self.delete_if(id, eligible.clone(), peer).await {
                Ok(true) => {
                    pruned.deleted.push(id.clone());
                    continue;
                }
                Ok(false) => {
                    pruned.spared.push(id.clone());
                    continue;
                }
                Err(failure) => failure,
            };
            if failure.committed {
                pruned.deleted.push(id.clone());
            }
            let mut error = failure.error;
            error.message = format!("Session prune stopped at {id}: {}", error.message);
            if !error.data.is_object() {
                error.data = json!({});
            }
            error.data["prune"] = json!({
                "deleted":pruned.deleted.len(),"deleted_ids":pruned.deleted,"skipped_ids":pruned.spared,"failed_id":id,
                "left_archived":failure.left_archived,"not_attempted":candidates.len() - index - 1,
            });
            return Err(error);
        }
        Ok(pruned)
    }

    /// `session.prune`: delete stored sessions in exactly one upstream mode
    /// (`filters`, `never_active_days`, `ids`, or `empty`), never a live or
    /// running one. The PRIVATE gate in `profile_method` (the private local
    /// client) is Mercury's analogue of upstream's native-owner +
    /// `session:operator` check. `dry_run` is a Mercury extension upstream
    /// does not carry: it reports the counts without deleting.
    pub(crate) async fn prune_sessions(self: &Arc<Self>, params: &Value, peer: &Peer) -> RpcResult {
        fn days(value: Option<&Value>, field: &str) -> std::result::Result<f64, RpcError> {
            value
                .and_then(Value::as_f64)
                .filter(|days| days.is_finite() && *days >= 0.0 && *days <= 365_000.0)
                .ok_or_else(|| {
                    RpcError::invalid(format!("{field} must be a nonnegative number of days"))
                })
        }
        fn cutoff(days: f64) -> chrono::DateTime<chrono::Utc> {
            chrono::Utc::now() - chrono::Duration::seconds((days * 86_400.0) as i64)
        }
        if params.as_object().is_none_or(|object| {
            object.keys().any(|key| {
                !matches!(
                    key.as_str(),
                    "filters" | "never_active_days" | "ids" | "empty" | "dry_run"
                )
            })
        }) {
            return Err(RpcError::invalid(
                "session.prune accepts only filters, never_active_days, ids, empty, or dry_run",
            ));
        }
        let dry_run = match params.get("dry_run").filter(|value| !value.is_null()) {
            None => false,
            Some(value) => value
                .as_bool()
                .ok_or_else(|| RpcError::invalid("dry_run must be a boolean"))?,
        };
        let present = |key: &str| params.get(key).filter(|value| !value.is_null());
        let (filters, never_active, ids, empty) = (
            present("filters"),
            present("never_active_days"),
            present("ids"),
            present("empty"),
        );
        if empty.is_some_and(|value| value.as_bool().is_none()) {
            return Err(RpcError::invalid("empty must be a boolean"));
        }
        let modes = filters.is_some() as u32
            + never_active.is_some() as u32
            + ids.is_some() as u32
            + empty.is_some_and(|value| value.as_bool() == Some(true)) as u32;
        if modes != 1 {
            return Err(RpcError::invalid(
                "session.prune requires exactly one of filters, never_active_days, ids, or empty",
            ));
        }
        // Snapshot routes without touching unrelated sessions. Catalog deletion
        // rechecks the selected writer and evicts it only if still detached and idle.
        use std::collections::HashSet;
        let (busy, idle): (HashSet<_>, HashSet<_>) = {
            let sessions = self.sessions.lock().await;
            sessions.keys().cloned().partition(|id| {
                let session = &sessions[id];
                Arc::strong_count(session) > 1 || !Self::detached_idle(session)
            })
        };
        let library = self.library.clone();
        let (mut summaries, active_id) = blocking(move || {
            // ArchiveFilter::All: the default Active view hides prune's targets.
            let summaries = library.list_sessions(&mercury_library::SessionQuery {
                archive: mercury_library::ArchiveFilter::All,
                ..Default::default()
            })?;
            let active = library.active_session()?.map(|summary| summary.id);
            Ok((summaries, active))
        })
        .await?;
        let mut requested: Vec<&str> = Vec::new();
        let mode = if let Some(ids) = ids {
            let named = ids
                .as_array()
                .ok_or_else(|| RpcError::invalid("ids must be an array"))?;
            if named.len() > 500
                || named
                    .iter()
                    .any(|id| !id.as_str().is_some_and(|id| !id.is_empty()))
            {
                return Err(RpcError::invalid(
                    "ids must hold at most 500 nonempty session ids",
                ));
            }
            for id in named.iter().filter_map(Value::as_str) {
                if !requested.contains(&id) {
                    requested.push(id);
                }
            }
            // Deletion follows the request's order, not the catalog's.
            let place = |id: &str| requested.iter().position(|named| *named == id);
            summaries.retain(|summary| place(&summary.id).is_some());
            summaries.sort_by_key(|summary| place(&summary.id));
            PruneMode::Named
        } else if let Some(filters) = filters {
            let filters = filters
                .as_object()
                .ok_or_else(|| RpcError::invalid("filters must be an object"))?;
            if filters.keys().any(|key| key != "older_than_days") {
                return Err(RpcError::invalid(
                    "session.prune filters accepts only older_than_days in the Rust gateway",
                ));
            }
            PruneMode::OlderThan(cutoff(days(
                filters.get("older_than_days"),
                "filters.older_than_days",
            )?))
        } else if let Some(never_active) = never_active {
            PruneMode::NeverActive(cutoff(days(Some(never_active), "never_active_days")?))
        } else {
            PruneMode::Empty
        };
        // The active chat is nobody's candidate. A running or attached match is skipped.
        let (waiting, candidates): (Vec<String>, Vec<String>) = summaries
            .iter()
            .filter(|summary| {
                active_id.as_deref() != Some(summary.id.as_str()) && mode.selects(summary)
            })
            .map(|summary| summary.id.clone())
            .partition(|id| busy.contains(id));
        let named = matches!(mode, PruneMode::Named);
        let pruned = if dry_run {
            Pruned {
                deleted: candidates,
                spared: Vec::new(),
            }
        } else {
            self.prune_each(&candidates, mode, peer).await?
        };
        let deleted = pruned.deleted.len();
        let mut result = if named {
            // Every named chat that was not deleted: unknown, active, busy, or spared.
            requested.retain(|id| !pruned.deleted.iter().any(|deleted| deleted == id));
            json!({"deleted":deleted,"skipped_ids":requested})
        } else {
            let skipped = waiting.len() + pruned.spared.len();
            match mode {
                PruneMode::NeverActive(_) => {
                    let evicted = pruned
                        .deleted
                        .iter()
                        .filter(|id| idle.contains(*id))
                        .count();
                    json!({"deleted":deleted,"routing_deleted":evicted,"skipped":skipped})
                }
                _ => json!({"deleted":deleted,"skipped":skipped}),
            }
        };
        if dry_run {
            result["dry_run"] = json!(true);
        }
        Ok(result)
    }

    fn legacy_profile_read(method: &str, params: &Value, peer: &Peer) -> bool {
        if crate::slash_commands::legacy_chat_commands(peer)
            && (matches!(
                method,
                "complete.slash" | "command.complete" | "command.resolve" | "command.dispatch"
            ) || (method == "session.compress" && params["action"].is_null()))
        {
            return true;
        }
        // Stock Desktop probes readiness on its legacy connection before opening a chat.
        let startup_read = access(method) == Some(Access::Probe);
        // Token-authenticated stock clients open the agent and its saved
        // sessions before they have a native chat. Keep writes native-only.
        let stock_read = peer.stock_profile_reader()
            && (access(method) == Some(Access::StockRead)
                || (matches!(method, "plugins.manage" | "cron.manage")
                    && (params["action"].is_null() || params["action"] == "list")));
        let discovery = method == "profiles.list"
            && peer.legacy_owner(crate::permissions::SocketAuth::DirectLocalToken);
        startup_read || stock_read || discovery
    }

    fn check_profile_control(method: &str, params: &Value, peer: &Peer) -> Result<(), RpcError> {
        if !peer.canonical && !Self::legacy_profile_read(method, params, peer) {
            return Err(RpcError::unsupported("A native session is required"));
        }
        // Writes need the private local client, like `cron.manage` changes. Upstream
        // `cron.status` and the observatory form of `cron.recover` only read admitted
        // work, so they stay open to any canonical peer; the boot scan settles runs.
        let changes = (method == "cron.manage"
            && params["action"]
                .as_str()
                .is_some_and(|action| action != "list"))
            || mutates_plugins(method, params)
            || (method == "pdf.attach" && profile_registry::host_pdf_path(params))
            || (method == "cron.recover" && !profile_registry::observes_recovery(params));
        if (changes || access(method).is_some_and(Access::restricted))
            && !peer.profile_write_allowed(method)
        {
            return Err(RpcError::new(
                4403,
                "permission_denied",
                "This needs the private profile client",
            ));
        }
        Ok(())
    }

    pub(crate) async fn profile_method(
        self: &Arc<Self>,
        method: &str,
        params: &Value,
        peer: &Peer,
    ) -> RpcResult {
        // A missing method has the same error on every transport.
        let (operation, _) = profile_registry::resolve(method)
            .filter(|(method, _)| *method != Method::PdfAttach || self.document_plugin.is_some())
            .ok_or_else(|| {
                RpcError::new(
                    -32601,
                    "method_not_found",
                    format!("Method not implemented by the Rust gateway: {method}"),
                )
            })?;
        Self::check_profile_control(method, params, peer)?;
        match operation {
            Method::PdfAttach => self.native_pdf_attach(params, peer).await,
            Method::SessionSearch => session_queries::search(self.library.clone(), params).await,
            Method::SessionSearchRebuild => {
                session_queries::search_rebuild(self.library.clone(), params).await
            }
            Method::SessionArchive => {
                let id = optional_string(params, "session_id")?
                    .or(optional_string(params, "session_key")?)
                    .ok_or_else(|| RpcError::invalid("session_id is required"))?;
                let archived = params["archived"].as_bool().unwrap_or(true);
                self.catalog_edit(
                    "catalog.session.set",
                    &json!({"session_id":id,"archived":archived}),
                    peer,
                )
                .await?;
                Ok(json!({"archived":archived,"session_key":id}))
            }
            Method::SessionDelete => {
                let id = required_string(params, "session_id")?;
                // The library deletes only archived chats, so memory providers see both steps.
                if self
                    .library
                    .session(id)
                    .is_ok_and(|summary| !summary.archived)
                {
                    self.catalog_edit(
                        "catalog.session.set",
                        &json!({"session_id":id,"archived":true}),
                        peer,
                    )
                    .await?;
                }
                self.catalog_edit("catalog.session.delete", &json!({"session_id":id}), peer)
                    .await?;
                Ok(json!({"deleted":id}))
            }
            Method::SessionBranchStored => self.session_branch_stored(params, peer).await,
            Method::SessionSetHidden => self.session_set_hidden(params, peer).await,
            Method::SessionSave => self.session_save(params).await,
            Method::SessionWorkspaceMove => self.session_workspace_move(params, peer).await,
            Method::SessionUndo => self.session_undo(params, peer).await,
            Method::SessionPrune => self.prune_sessions(params, peer).await,
            Method::TerminalResize => self.terminal_resize(params).await,
            Method::SessionMostRecent => {
                let library = self.library.clone();
                let sessions = blocking(move || library.sessions(None)).await?;
                let latest = sessions
                    .into_iter()
                    .filter(|s| {
                        !s.archived
                            && s.bot.is_none()
                            && peer
                                .member
                                .is_none_or(|actor| self.member_views_session(&actor, s))
                    })
                    .max_by(|a, b| a.recency().cmp(b.recency()))
                    .ok_or_else(|| {
                        RpcError::new(4004, "not_found", "There are no conversations")
                    })?;
                Ok(
                    json!({"session_id":latest.id,"title":latest.title,"started_at":epoch(&latest.created_at),"source":"rust"}),
                )
            }
            Method::SessionCompress if params["action"] == "keep_alive" => {
                self.keep_cache_alive(params, peer).await
            }
            Method::SessionCompress => self.compress_session(params, peer).await,
            Method::SessionContextRefresh => self.refresh_session_context(params, peer).await,
            Method::SessionUsage | Method::SessionContextBreakdown => {
                session_queries::usage(self, params, operation == Method::SessionUsage).await
            }
            Method::ProfilesList => profile_settings::list(self, peer).await,
            Method::ProfilesCreate => profile_settings::create(self.library.clone(), params).await,
            Method::ProfilesDescribe => profile_settings::describe(self, params, peer).await,
            Method::ProfilesGetAsset => profile_settings::get_asset(self, params).await,
            Method::ProfilesSetAsset => profile_settings::set_asset(self, params).await,
            // Editor save (upstream tui_gateway/methods_profiles.py `profiles.configure`):
            // `name` plus any subset of sections; sections are independent, `applied`
            // reports each one, and `ok` is their conjunction (true when none carried).
            Method::ProfilesConfigure => profile_settings::configure(self, params).await,
            Method::ProjectsList => self.projects_list(params, peer).await,
            Method::ProjectsGet => project_settings::get(self.library.clone(), params).await,
            Method::ProjectsCreate => project_settings::create(self.library.clone(), params).await,
            Method::ProjectsTree => self.projects_tree(params, peer).await,
            Method::ProjectsDiscoverRepos => self.projects_discover_repos(params, peer).await,
            Method::ProjectsRecordRepos => self.projects_record_repos(params).await,
            Method::ProjectsAddFolder
            | Method::ProjectsRemoveFolder
            | Method::ProjectsSetPrimary => self.projects_folder_mutator(method, params).await,
            Method::ProjectsUpdate => project_settings::update(self.library.clone(), params).await,
            Method::ProjectsSetActive => {
                project_settings::set_active(self.library.clone(), params).await
            }
            Method::ProjectsForCwd => project_settings::for_cwd(self, params, peer).await,
            Method::ProjectsArchive => project_settings::archive(self, params, peer).await,
            Method::ProjectsDelete => project_settings::delete(self, params, peer).await,
            Method::ProjectsProjectSessions => project_settings::sessions(self, params, peer).await,
            Method::ToolsList | Method::ToolsetsList => {
                tool_settings::list(self.library.clone()).await
            }
            Method::ToolsShow => tool_settings::show(self.library.clone(), params).await,
            // Upstream tools.configure (tui_gateway/methods_tools.py): persist a
            // toolset / MCP enable-disable change; a live session_id is rebuilt.
            Method::ToolsConfigure => tool_settings::configure(self, params, peer).await,
            Method::PluginsList => {
                let library = self.library.clone();
                let installed = blocking(move || plugin_records(library.root())).await?;
                let inventory = self.plugins.inventory().await;
                Ok(
                    json!({"plugins":installed.iter().map(|(plugin, provenance)| {
                    let live = inventory.iter().find(|status| status.id == plugin.name);
                    json!({"name":plugin.name,"version":plugin.version,"enabled":plugin.enabled,"key":plugin.name,
                        "commands":if provenance.state == plugins::ProvenanceState::Trusted { live.map_or(0, |status| status.commands.len()) } else { 0 },
                        "contributions":if provenance.state == plugins::ProvenanceState::Trusted {
                            live.map_or_else(Vec::new, |status| status.contribution_catalog())
                        } else { Vec::new() },
                        "unsupported":live.map_or_else(Vec::new, |status| status.unsupported.clone()),
                        "error":provenance.reason.clone().or_else(|| live.and_then(|status| status.issue.clone())),
                        "source_pin":plugin.provenance.as_ref().map(|evidence| &evidence.source),
                        "provenance":provenance})
                }).collect::<Vec<_>>(),"contract":plugins::contract::table(),"toolsets":[],"portable_mcp_servers":installed.iter()
                    .filter(|(plugin, status)| plugin.enabled && status.state == plugins::ProvenanceState::Trusted)
                    .flat_map(|(plugin, _)| plugin.servers.iter()).filter(|kind| *kind != "python").collect::<Vec<_>>()}),
                )
            }
            Method::McpCatalog => Ok(mcp::catalog()),
            Method::McpServersAdd => mcp::add(self.library.clone(), params).await,
            Method::McpServersRemove => mcp::remove(self.library.clone(), params).await,
            Method::McpServersSetApiKey => mcp::set_api_key(self.library.clone(), params).await,
            Method::McpServersOauthStart => server_probes::oauth_start(self, params).await,
            Method::McpServersOauthPoll => {
                mcp::oauth_poll(self.mcp_oauth_flows.clone(), params).await
            }
            Method::McpServersOauthCallback => server_probes::oauth_callback(self, params).await,
            Method::McpServersOauthCancel => {
                mcp::oauth_cancel(self.mcp_oauth_flows.clone(), params).await
            }
            Method::PluginsCatalogLookup => self.rpc_plugins_catalog_lookup(params).await,
            Method::PluginsManage => self.rpc_plugins_manage(params).await,
            Method::McpServersList => server_probes::list(self.library.clone()).await,
            Method::McpServersStatus => server_probes::status(self.library.clone()).await,
            Method::McpServersTest => server_probes::test(self.library.clone(), params).await,
            Method::ConnectorsCatalog => self.connectors_catalog(params, peer).await,
            Method::ConnectorsList => self.connectors_list(params, peer).await,
            // Keep the large connector probe off every profile RPC's stack.
            Method::ConnectorsTools => Box::pin(self.connectors_tools(params, peer)).await,
            Method::ConnectorsPolicyGet => self.connectors_policy_get(params, peer).await,
            Method::ConnectorsPolicySet => self.connectors_policy_set(params, peer).await,
            Method::ModelOptions => self.model_catalog_options(params, peer).await,
            // Bot Desktop (tui_gateway/methods_display.py): this profile's own screen.
            Method::DisplayStatus => {
                let desktop = self.desktop();
                let private = peer.local_native;
                blocking(move || Ok(display_status(&desktop, private))).await
            }
            Method::DisplayStart => {
                let desktop = self.desktop();
                blocking(move || {
                    desktop
                        .start(std::time::Duration::from_secs(30))
                        .map(|_| display_status(&desktop, true))
                })
                .await
            }
            Method::DisplayStop => {
                let desktop = self.desktop();
                blocking(move || desktop.stop().map(|_| display_status(&desktop, true))).await
            }
            Method::DisplayThumbnail => {
                let desktop = self.desktop();
                let jpeg = blocking(move || thumbnail(&desktop)).await?;
                Ok(match jpeg {
                    Some(bytes) => {
                        json!({"available":true,"mime":"image/jpeg","data":base64::Engine::encode(&base64::engine::general_purpose::STANDARD, bytes)})
                    }
                    None => json!({"available":false}),
                })
            }
            Method::DisplayLeaseAcquire => {
                let library = self.library.clone();
                let viewer = required_string(params, "viewer_id")?.to_owned();
                let reason = optional_string(params, "reason")?
                    .unwrap_or("take over")
                    .to_owned();
                let home = library.root().to_owned();
                let lease =
                    blocking(move || bot_desktop::lease::acquire(&home, &viewer, &reason)).await?;
                Ok(json!({"lease":bot_desktop::lease::public_view(&lease)}))
            }
            Method::DisplayLeaseRelease => {
                let library = self.library.clone();
                let viewer = optional_string(params, "viewer_id")?
                    .unwrap_or_default()
                    .to_owned();
                let force = params["force"].as_bool().unwrap_or(false);
                let home = library.root().to_owned();
                let lease =
                    blocking(move || bot_desktop::lease::release(&home, &viewer, force)).await?;
                Ok(json!({"lease":bot_desktop::lease::public_view(&lease)}))
            }
            // Installing needs root on the host, which the person grants there: the command to run.
            Method::DisplayInstall => Ok(
                json!({"installed":bot_desktop::missing_binaries().is_empty() && bot_desktop::supported_host(),
                "supported":bot_desktop::supported_host(),"command":bot_desktop::install_command()}),
            ),
            // Nous free tier (tui_gateway/methods_free_tier.py): status is a pure local read.
            Method::FreeTierStatus => {
                let install = self.free_tier_install();
                let private = peer.local_native;
                blocking(move || {
                    let mut status = FreeTier::local()?.status(install);
                    // Only the private profile client can complete an active browser challenge.
                    if !private {
                        status.challenge = None;
                    }
                    Ok(status.to_json())
                })
                .await
            }
            Method::FreeTierProvision => {
                let install = self.free_tier_install();
                let tier = FreeTier::local().map_err(RpcError::internal)?;
                let mut status = match tier.claim(install, true).await {
                    Ok(status) => status,
                    Err(error) => match error.downcast::<free_tier::Failure>() {
                        Ok(failure) => free_tier::Status {
                            failure: Some(failure),
                            ..tier.status(install)
                        },
                        Err(error) => return Err(RpcError::internal(error)),
                    },
                };
                status.challenge = None;
                let full = status.to_json();
                let mut out = json!({"has_guest":status.has_guest,"enabled":status.enabled});
                for key in ["error", "error_code", "retryable", "retry_after"] {
                    if let Some(value) = full.get(key) {
                        out[key] = value.clone();
                    }
                }
                Ok(out)
            }
            Method::FreeTierAckNotice => {
                Ok(json!({"acked": blocking(|| FreeTier::local()?.ack_notice()).await?}))
            }
            Method::FreeTierChallengeResult => {
                let url = required_string(params, "url")?;
                let outcome = required_string(params, "outcome")?;
                let attempt = params
                    .get("attempt")
                    .and_then(Value::as_u64)
                    .unwrap_or(0)
                    .min(u64::from(u32::MAX)) as u32;
                Ok(json!({"accepted": free_tier::record_challenge_outcome(url, attempt, outcome)}))
            }
            Method::OnboardingState => Ok(json!({"run":false,"eligible":false})),
            Method::MachineFacts => self.rpc_machine_facts(params).await,
            Method::ProjectFacts => self.rpc_project_facts(params).await,
            Method::SetupStatus => {
                let library = self.library.clone();
                let ready = self.provider().validate().is_ok();
                let credentials =
                    blocking(move || Ok(mercury_engine::secret::policy(library.root()))).await?;
                Ok(
                    json!({"provider_configured":ready,"ready":ready,"profile":self.profile_name,"ok":true,"credentials":credentials}),
                )
            }
            Method::VerificationStatus => self.verification_status(params, peer).await,
            Method::SetupRuntimeCheck => {
                let provider = self.provider();
                Ok(match provider.validate() {
                    Ok(()) => {
                        json!({"ok":true,"model":provider.model,"source":"profile","profile":self.profile_name})
                    }
                    Err(error) => {
                        json!({"ok":false,"error":error.to_string(),"error_code":"provider_unconfigured","profile":self.profile_name})
                    }
                })
            }
            Method::ConfigGet => configuration::get(self, params, peer).await,
            Method::ConfigSet => configuration::set(self.library.clone(), params).await,
            Method::ConfigShow => configuration::show(self.library.clone(), peer).await,
            Method::LlmOneshot => {
                let input = optional_string(params, "input")?
                    .unwrap_or_default()
                    .to_owned();
                let instructions = optional_string(params, "instructions")?
                    .unwrap_or("Answer the request.")
                    .to_owned();
                if input.is_empty() || input.len() + instructions.len() > 256 * 1024 {
                    return Err(RpcError::invalid("Enter up to 256 KiB of input"));
                }
                let _foreground = self.skill_foreground();
                let selection = self.profile_model();
                let route = mercury_engine::inference::ProviderRoute::new(
                    selection.config,
                    selection.group,
                )
                .with_native(self.provider_route());
                let (text, route) = mercury_engine::oneshot_on_route(route, &instructions, &input)
                    .await
                    .map_err(RpcError::internal)?;
                if peer.member.is_some() {
                    Ok(json!({"text":text}))
                } else {
                    Ok(json!({"text":text,"route":route}))
                }
            }
            Method::PromptBtw => self.prompt_btw(params, peer).await,
            Method::CronManage => self.manage_cron(params).await,
            Method::InboxList => self.inbox_list(params).await,
            Method::InboxRead => self.inbox_read(params).await,
            Method::CronSubmit => self.native_cron_submit(params).await,
            Method::CronStatus => self.native_cron_status(params).await,
            Method::CronCancel => self.native_cron_cancel(params).await,
            Method::CronRecover => self.native_cron_recover(params).await,
            Method::DelegationStatus => self.delegation_status(params, peer).await,
            Method::DelegationPause => self.delegation_pause(params, peer).await,
            Method::SubagentList => self.subagent_list(params, peer).await,
            Method::SubagentRoster => self.subagent_roster(params, peer).await,
            Method::SubagentInterrupt => self.subagent_interrupt(params, peer).await,
            Method::SubagentSteer => self.subagent_steer(params, peer).await,
            Method::SubagentTail => self.subagent_tail(params, peer).await,
            Method::ImageAttach
            | Method::ImageAttachBytes
            | Method::ImageDetach
            | Method::MediaAttach
            | Method::MediaAttachBytes => self.staging_method(method, params, peer).await,
            Method::RollbackList
            | Method::RollbackDiff
            | Method::RollbackRestore
            | Method::RollbackSessionDiff => self.workspace_recovery(method, params, peer).await,
            Method::CompletePath => {
                let library = self.library.clone();
                let word = optional_string(params, "word")?
                    .unwrap_or_default()
                    .to_owned();
                let base = match optional_string(params, "cwd")? {
                    Some(cwd) => PathBuf::from(cwd),
                    None => library
                        .selected_project()
                        .map_err(RpcError::internal)?
                        .map(|p| p.path)
                        .unwrap_or_else(|| library.root().to_owned()),
                };
                let items = blocking(move || Ok(complete_path(&base, &word))).await?;
                Ok(json!({"items":items}))
            }
            Method::CommandComplete => self.command_complete(params, peer).await,
            Method::CompleteSlash => self.complete_slash(params, peer).await,
            Method::CommandDispatch => self.command_dispatch(params, peer).await,
            Method::CommandResolve => self.command_resolve(params, peer).await,
            Method::MemoryNotes => self.manage_notes(params).await,
            Method::SkillCuratorConsolidate => self.consolidate_skills(params).await,
            Method::SkillProtect
            | Method::SkillReviewApprove
            | Method::SkillReviewGet
            | Method::SkillReviewList
            | Method::SkillReviewReject
            | Method::SkillRollback
            | Method::SkillCuratorConfigure
            | Method::SkillCuratorPause
            | Method::SkillCuratorPin
            | Method::SkillCuratorRestore
            | Method::SkillCuratorResume
            | Method::SkillCuratorStatus
            | Method::SkillLearningGraph => self.skill_review(method, params).await,
            Method::SkillsReload => {
                let library = self.library.clone();
                let status = blocking(move || skill_catalog::status(library.root())).await?;
                // Skills are read for every turn, so there is nothing cached to drop.
                Ok(
                    json!({"output":format!("{} skills installed", status.installed.len()),"result":{"added":[],"removed":[],"total":status.installed.len()}}),
                )
            }
            Method::ReloadEnv => {
                let library = self.library.clone();
                if params.as_object().is_none_or(|object| {
                    object
                        .keys()
                        .any(|key| !matches!(key.as_str(), "session_id" | "profile"))
                }) {
                    return Err(RpcError::invalid(
                        "reload.env accepts only session_id and profile",
                    ));
                }
                // dispatch already checked the profile label. A session must also belong here.
                if let Some(id) = optional_string(params, "session_id")?
                    && !library.session(id).is_ok_and(|session| {
                        peer.member
                            .as_ref()
                            .is_none_or(|actor| self.member_views_session(actor, &session))
                    })
                {
                    return Err(RpcError::new(4004, "not_found", "Session not found"));
                }
                let mut previous = self.dotenv_fingerprints.lock().await;
                let current = blocking(move || Ok(dotenv_fingerprints(library.root()))).await?;
                let updated = current
                    .iter()
                    .filter(|(key, value)| {
                        previous
                            .get(*key)
                            .is_none_or(|old| old.as_ref() != value.as_ref())
                    })
                    .count();
                *previous = current;
                Ok(json!({"updated":updated}))
            }
            Method::ReloadMcp => {
                self.reload_mcp(self.library.root().to_owned(), params, peer)
                    .await
            }
            Method::SpawnTreeSave => spawn_trees::save(self.library.clone(), params).await,
            Method::SpawnTreeList => spawn_trees::list(self, params, peer).await,
            Method::SpawnTreeLoad => spawn_trees::load(self, params, peer).await,
            Method::AgentsList => {
                let live: Vec<_> = self.sessions.lock().await.values().cloned().collect();
                let mut rows = Vec::new();
                for session in live {
                    for row in session.processes.list().await.map_err(RpcError::internal)? {
                        // A terminal from an earlier start reports no uptime: null, not "just started".
                        rows.push(json!({"session_id":row["session_id"],"command":row["command"],"status":row["status"],"uptime":row["uptime"]}));
                    }
                }
                Ok(json!({"processes":rows}))
            }
            Method::InsightsGet => {
                let library = self.library.clone();
                let days = params["days"].as_u64().unwrap_or(30).clamp(1, 3650);
                blocking(move || insights_counts(&library, days)
                    .map(|(sessions, messages)| json!({"days":days,"sessions":sessions,"messages":messages}))).await
            }
            Method::UsageBars => {
                let library = self.library.clone();
                // Contract ProfileParams: this gateway serves its own profile
                // library, as insights.get does. `days` mirrors insights.get.
                let _profile = optional_string(params, "profile")?;
                let days = params["days"].as_u64().unwrap_or(30).clamp(1, 3650);
                match blocking(move || insights_counts(&library, days)).await {
                    Ok((sessions, messages)) => Ok(usage_bars_model(sessions, messages)),
                    // Fail-open to unavailable, like upstream _billing_view.
                    Err(_) => Ok(json!({"ok":true,"available":false})),
                }
            }
            Method::I18nLanguages => Ok(
                json!({"languages":LANGUAGES.iter().map(|(id, name)| json!({"id":id,"endonym":name,"rtl":false,"source":"bundled","surfaces":["desktop"]})).collect::<Vec<_>>()}),
            ),
            // Mercury supplies no pack or user-overlay catalog layer, so the
            // merged layer is empty; an unknown id resolves to en with an
            // empty layer, exactly as the contract describes.
            Method::I18nCatalog => {
                required_string(params, "lang")?;
                let surface = match params.get("surface") {
                    None | Some(Value::Null) => "core",
                    Some(value) => value
                        .as_str()
                        .filter(|s| matches!(*s, "core" | "tui" | "desktop"))
                        .ok_or_else(|| {
                            RpcError::invalid("surface must be core, tui, or desktop")
                        })?,
                };
                Ok(json!({"lang":"en","surface":surface,"messages":{}}))
            }
            Method::SystemBattery => Ok(blocking(|| Ok(battery()))
                .await?
                .unwrap_or_else(|| json!({"available":false}))),
            // Bot-relay doors: see the bot_relay helpers above for the subset
            // contract. None is PRIVATE-listed, so a canonical non-local peer
            // (the Desktop socket upstream serves) may call them all.
            Method::BotRelayRosterSync => relay::roster_sync(self.library.clone(), params).await,
            Method::BotRelayOutboxDrain => relay::outbox_drain(self.library.clone()).await,
            Method::BotRelayReply => relay::reply(self.library.clone(), params).await,
            Method::BotRelayDeliver => relay::deliver(self.library.clone(), params).await,
            Method::BotRelayCancel => relay::cancel(self.library.clone(), params).await,
            Method::BotRelaySettle => relay::settle(self.library.clone(), params).await,
            Method::WorkerRegister => self.worker_register(params, peer).await,
            Method::WorkerAdopt => self.worker_adopt(params, peer).await,
            Method::WorkerPersist => self.worker_persist(params, peer).await,
            Method::BotDeliveryList => relay::deliveries(self.library.clone(), params).await,
        }
    }

    pub(super) async fn refresh_session_context(
        self: &Arc<Self>,
        params: &Value,
        peer: &Peer,
    ) -> RpcResult {
        let session = self.attached(params, peer).await?;
        let mut engine = session
            .engine
            .try_lock()
            .map_err(|_| RpcError::new(4001, "session_busy", "Wait for the current response"))?;
        let _catalog_order = self.catalog_edits.lock().await;
        let _admissions = lock(&self.admissions);
        let summary = lock(&session.summary);
        if summary.archived {
            return Err(RpcError::new(
                4001,
                "session_archived",
                "Restore the conversation before refreshing its context",
            ));
        }
        let view = lock(&session.view);
        require_idle_context(&view)?;
        let cleared = session
            .writer
            .clear_prompt_snapshots()
            .map_err(RpcError::internal)?;
        engine.clear_prompt_cache();
        Ok(json!({"status":"refresh_pending","session_id":summary.id,"cleared":cleared}))
    }

    async fn compress_session(self: &Arc<Self>, params: &Value, peer: &Peer) -> RpcResult {
        let session = if peer.canonical {
            self.attached(params, peer).await?
        } else {
            self.command_chat(params, peer).await?
        };
        let _foreground = self.skill_foreground();
        let mut engine = session
            .engine
            .try_lock()
            .map_err(|_| RpcError::new(4001, "session_busy", "Wait for the current response"))?;
        let (revision, generation, route) = {
            let view = lock(&session.view);
            view.authority.route.require_unhosted_maintenance()?;
            require_idle_context(&view)?;
            (view.revision, view.generation, view.authority.route.clone())
        };
        let config = lock(&session.config).clone();
        let before = engine.history().turns.len();
        let mut history = engine.history().clone();
        // Compaction runs on the chat's own provider route and `x-opencode-session`, not a
        // generic Chat Completions fallback with a new identity. Only the route travels:
        // temperature and output limits stay the summarizer's own.
        let current_route = || {
            let settings = lock(&session.settings);
            let options = &settings.generation_options;
            (options.provider_group.clone(), options.native_route())
        };
        let selected = current_route();
        let mut options = mercury_engine::models::GenerationOptions::default();
        options.provider_group.clone_from(&selected.0);
        options.fill_native_route(&selected.1);
        options.session_id = engine.opencode_session_id();
        // An opted-in subscription seals the conversation itself. Every other route, and any
        // sealing failure, keeps the local summary.
        let sealed = engine
            .seal_history(&mut history, config.clone(), options.clone())
            .await
            .unwrap_or(false);
        let changed = sealed
            || mercury_engine::compress_history_with_plugin(
                &mut history,
                config.clone(),
                self.library.root(),
                &session.dir,
                options,
                self.optimization_plugin,
            )
            .await
            .map_err(RpcError::internal)?;
        if changed {
            let _catalog_order = self.catalog_edits.lock().await;
            let _admissions = lock(&self.admissions);
            let refresh_prompt = peer.local_native && !lock(&session.summary).archived;
            let same_config = *lock(&session.config) == config && current_route() == selected;
            let mut view = lock(&session.view);
            view.authority.route.require_unhosted_maintenance()?;
            // The engine lock prevents an admitted worker from writing a new turn.
            // Preserve the latest receipts when the only new work is waiting on us.
            let waiting = archived_tools::waiting_for_engine(&view, generation, before);
            if !same_config
                || view.authority.route != route
                || &view.history != engine.history()
                || ((view.revision != revision || view.generation != generation) && !waiting)
            {
                return Err(RpcError::fenced(
                    "session_busy",
                    "The conversation changed while it was being summarized",
                    &view,
                ));
            }
            if refresh_prompt {
                let authority =
                    serde_json::to_value(&view.authority).map_err(RpcError::internal)?;
                session
                    .writer
                    .commit_refreshing_prompt(Some(&history), &authority)
                    .map_err(RpcError::internal)?;
            } else {
                view.authority
                    .persist(&session.writer, Some(&history))
                    .map_err(RpcError::internal)?;
            }
            engine.accept_committed_history(history.clone());
            view.history = history.clone();
            view.revision += 1;
        }
        let through = history
            .active_summary()
            .map_or(0, |summary| summary.through);
        let headline = match (sealed, changed) {
            (true, _) => "Saved a subscription checkpoint".into(),
            (false, true) => format!("Summarized {through} earlier messages"),
            (false, false) => "Nothing to summarize".into(),
        };
        Ok(
            json!({"status":if changed {"compressed"} else {"noop"},"compressed":changed,"checkpoint":sealed,"removed":0,"before_messages":before,"after_messages":before - through,
            "summary":{"noop":!changed,"headline":headline}}),
        )
    }
}
