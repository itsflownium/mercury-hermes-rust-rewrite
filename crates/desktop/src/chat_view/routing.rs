use super::*;

impl Mercury {
    /// A Quick Entry retry sends its capture under the submission it was first sent with, even
    /// after opening the chat again cleared the pending one.
    pub(in super::super) fn restore_capture_submission(&mut self, id: String, params: Value) {
        self.chat.pending = Some(PendingSubmission {
            id,
            params,
            origin: Origin::QuickEntry,
        });
    }

    pub(in super::super) fn disconnect_gateway(
        &mut self,
        route: &remote::Route,
    ) -> Result<(), String> {
        if self
            .chat
            .connection
            .as_ref()
            .is_some_and(|connection| &connection.route == route)
        {
            self.save_draft()?;
            self.voice.stop_all();
            self.bots.clear_remote();
            self.chat = View::default();
            self.run_id = self.run_id.wrapping_add(1);
            self.current = None;
            self.session = None;
            self.sessions.clear();
            self.tabs = tabs::State::default();
            self.history = History::default();
            self.composer = text_editor::Content::new();
            self.draft_files = attachments::DraftFiles::default();
            self.approvals.clear();
            self.subagents.clear();
            self.running = false;
            self.stopping = false;
            self.rebuild_markdown();
            self.terminal.clear_context();
            self.slash.invalidate();
        }
        self.machines.invalidate(route);
        if let Some(connection) = self.gateway_pool.remove(route) {
            connection.close();
        }
        Ok(())
    }
    pub(in super::super) fn discard_signed_out(&mut self, route: &remote::Route) {
        if self
            .chat
            .connection
            .as_ref()
            .is_some_and(|connection| &connection.route == route)
        {
            let _ = self.gateway_update(remote::Update::SignedOut);
        }
    }
    pub(in super::super) fn select_gateway_scope(
        &mut self,
        scope: Option<String>,
    ) -> Task<Message> {
        if (!self.chat.scopes_available && self.chat.roster_audience.is_none())
            || (self.chat.scope == scope && self.chat.roster_audience.is_none())
        {
            return Task::none();
        }
        if scope.as_ref().is_some_and(|id| {
            !self
                .chat
                .remote_projects
                .iter()
                .any(|(known, _)| known == id)
        }) {
            return Task::none();
        }
        if self.running {
            self.note(tr("Wait for the current turn before changing scope."));
            return Task::none();
        }
        if let Err(error) = self.save_draft() {
            self.error(error);
            return Task::none();
        }
        self.voice.stop_all();
        if let Some(detach) = self.chat.detach.take() {
            detach.cancel();
        }
        self.run_id = self.run_id.wrapping_add(1);
        self.bots.roster = false;
        self.chat.held = Default::default();
        self.chat.scope = scope;
        self.chat.roster_audience = None;
        self.chat.sid = None;
        self.chat.mark_unready();
        self.chat.draft_loaded = false;
        self.chat.creating = false;
        self.chat.create_params = None;
        self.chat.pending = None;
        self.chat.pending_plugin = None;
        self.chat.pending_queue.clear();
        self.chat.submitting = false;
        self.chat.generation = 0;
        self.chat.terminal_status = None;
        self.chat.pause = Default::default();
        self.chat.quick_prompt = None;
        self.current = None;
        self.session = None;
        self.sessions.clear();
        self.tabs = tabs::State::default();
        self.fresh_draft = false;
        self.history = History::default();
        self.composer = text_editor::Content::new();
        self.draft_files = attachments::DraftFiles::default();
        self.approvals.clear();
        self.rebuild_markdown();
        self.terminal.clear_context();
        self.slash.invalidate();
        self.list_gateway_chats();
        self.screen = Screen::Chat;
        Task::none()
    }
    pub(in super::super) fn gateway_policy(
        &mut self,
        route: remote::Route,
        withdrawn: bool,
    ) -> Task<Message> {
        if !self.gateway_pool.contains_key(&route) {
            return Task::none();
        }
        let selected = self
            .chat
            .connection
            .as_ref()
            .is_some_and(|connection| connection.route == route);
        if !selected {
            self.machines.invalidate(&route);
        }
        if withdrawn {
            if let (
                Some(library),
                remote::Route::Remote {
                    origin,
                    stock_base,
                    binding,
                    token,
                    ..
                },
            ) = (&self.library, &route)
                && token.is_empty()
            {
                if let Err(error) = gateway_oauth::forget_withdrawn(
                    library.root(),
                    stock_base.as_deref().unwrap_or(origin),
                    binding,
                ) {
                    self.error(error);
                }
            }
            if let Some(connection) = self.gateway_pool.remove(&route) {
                connection.close();
            }
        }
        if selected {
            return self.gateway_update(if withdrawn {
                remote::Update::AccessWithdrawn
            } else {
                remote::Update::PolicyChanged
            });
        }
        if withdrawn && let (Some(library), Some(key)) = (&self.library, route.view_key()) {
            let path = remote::cache(&library.root().join("gateway-views"), &key);
            if let Err(error) = std::fs::remove_dir_all(path)
                && error.kind() != std::io::ErrorKind::NotFound
            {
                self.error(crate::tr_format!(
                    "Could not remove the revoked gateway cache: {error}",
                    "无法删除已撤销访问权限的网关缓存：{error}",
                    "無法刪除已撤銷存取權限的閘道快取：{error}"
                ));
            }
        }
        Task::none()
    }
    pub(in super::super) fn sync_selected_settings(
        &mut self,
        remote_changes: Option<serde_json::Map<String, Value>>,
    ) -> Task<Message> {
        self.chat.settings_explicit = true;
        let remote = self.chat.is_remote();
        if self.chat.submitting
            || (remote
                && remote_changes
                    .as_ref()
                    .is_none_or(serde_json::Map::is_empty))
            || (!remote && self.connections.config.mode != connections::Mode::Local)
        {
            return Task::none();
        }
        let Some(sid) = self.chat.sid.clone() else {
            return Task::none();
        };
        let conn = match self.chat_connection() {
            Ok(conn) => conn,
            Err(error) => {
                self.error(error);
                return Task::none();
            }
        };
        self.chat.settings_revision = self.chat.settings_revision.wrapping_add(1);
        let revision = self.chat.settings_revision;
        if let Some(changes) = remote_changes.filter(|_| remote) {
            let epoch = self.run_id;
            self.note(tr("Applying chat settings…"));
            return Task::perform(
                async move { conn.configure_remote_options(&sid, &changes).await },
                move |result| Message::Gateway(epoch, remote::Update::Configured(revision, result)),
            );
        }
        let selection = conn.select_settings();
        let provider = self.config.clone();
        let options = self.models.options.clone();
        let epoch = self.run_id;
        self.note(tr("Applying chat settings…"));
        Task::perform(
            async move {
                conn.configure_session(&sid, &provider, &options, selection)
                    .await
            },
            move |result| Message::Gateway(epoch, remote::Update::Configured(revision, result)),
        )
    }
    pub fn restore_gateway_chat(&mut self, existing: Option<SessionSummary>) {
        let conn = match self.chat_connection() {
            Ok(c) => c,
            Err(e) => {
                self.error(e);
                return;
            }
        };
        if let remote::Route::Remote { .. } = &conn.route {
            let view_key = conn.route.view_key().expect("remote view key");
            let Some(library) = &self.library else {
                return;
            };
            let root = library.root();
            let dir = remote::cache(&root.join("gateway-views"), &view_key);
            let selected = secondary_session().or_else(|| {
                self.appearance
                    .preferences
                    .reopen_last_chat
                    .then(|| std::fs::read_to_string(dir.join("last-general-session")).ok())
                    .flatten()
            });
            self.tabs = tabs::State::default();
            self.sessions.clear();
            let scope = if secondary_session().is_some() {
                super::super::WindowScope::from_args(std::env::args())
            } else {
                super::super::WindowScope::default()
            };
            if let Some(mut summary) =
                selected.and_then(|id| remote::remote_summary(root, &view_key, &json!({"id":id})))
            {
                summary.project_id = scope.project;
                summary.roster_audience = scope.roster;
                self.chat.scope = summary.project_id.clone();
                self.chat.roster_audience = summary.roster_audience.clone();
                self.open_gateway_chat(summary);
            } else {
                self.list_gateway_chats();
            }
        } else if let Some(summary) = existing {
            self.open_gateway_chat(summary);
        } else {
            self.create_chat();
        }
    }
    /// Re-open the current remote session so its model label reflects a
    /// provider change saved from Settings. The route itself is unchanged.
    /// Drop the current remote connection so the selected route is rebuilt
    /// with the newly accepted certificate pin.
    pub fn reset_gateway_connection(&mut self) {
        if let Some(detach) = self.chat.detach.take() {
            detach.cancel();
        }
        self.chat.connection = None;
        self.chat.mark_unready();
    }
    pub fn refresh_gateway_chat(&mut self) -> Task<Message> {
        let (Some(conn), Some(sid)) = (self.chat.connection.clone(), self.chat.sid.clone()) else {
            return Task::none();
        };
        if !matches!(conn.route, remote::Route::Remote { .. }) {
            return Task::none();
        }
        if let Some(detach) = self.chat.detach.take() {
            detach.cancel();
        }
        self.run_id = self.run_id.wrapping_add(1);
        // Old-run picker and capture callbacks will now be discarded.
        self.advance_draft_epoch();
        self.chat.mark_unready();
        self.chat.held.applying = false;
        let detach = CancellationToken::new();
        self.chat.detach = Some(detach.clone());
        self.chat
            .tasks
            .push(conn.watch(sid, self.run_id, detach, self.stream_mode.subscribe()));
        Task::none()
    }
    pub fn refresh_gateway_route(&mut self) {
        self.route_to_chat(None);
    }

    pub(super) fn route_to_chat(&mut self, requested: Option<SessionSummary>) {
        let Some(root) = self.library.as_ref().map(|l| l.root().to_owned()) else {
            return;
        };
        let route = remote::Route::selected(&root, &self.connections);
        if requested.is_none()
            && let Ok(route) = &route
            && self
                .chat
                .connection
                .as_ref()
                .is_some_and(|c| c.matches(&root, route))
        {
            return;
        }
        if requested.is_none()
            && let Err(e) = self.save_draft()
        {
            self.error(e);
            return;
        }
        if let Some(detach) = self.chat.detach.take() {
            detach.cancel();
        }
        self.machines = machines::List::default();
        self.bots.clear_remote();
        self.chat = View::default();
        self.slash.invalidate();
        self.run_id = self.run_id.wrapping_add(1);
        self.message_menu = None;
        self.composer_menu = false;
        self.voice.stop_all();
        self.current = None;
        self.session = None;
        self.sessions.clear();
        self.tabs = tabs::State::default();
        self.composer = text_editor::Content::new();
        self.draft_files = attachments::DraftFiles::default();
        self.approvals.clear();
        self.subagents.clear();
        self.running = false;
        self.history = History::default();
        self.rebuild_markdown();
        self.sync_terminal_context();
        if let Err(e) = route {
            self.error(e);
            return;
        }
        let prior = if self.connections.config.mode == connections::Mode::Local {
            self.restore_local_sidebar(requested.as_ref())
        } else {
            None
        };
        if let Some(summary) = requested {
            if self.connections.config.mode != connections::Mode::Local {
                self.chat.scope = summary.project_id.clone();
                self.chat.scopes_available = self.chat.scope.is_some();
                self.chat.roster_audience = summary.roster_audience.clone();
            }
            self.open_gateway_chat(summary);
        } else {
            self.restore_gateway_chat(prior);
        }
        if self.bots.roster && self.chat.is_remote() {
            let task =
                super::super::bots::update_remote(self, super::super::bots::Action::RemoteRefresh);
            self.chat.tasks.push(task);
        }
    }
    pub fn quick_chat(&mut self, prompt: String, new: bool) -> Task<Message> {
        if new && self.chat.roster_audience.is_some() {
            self.note(tr("Return to General or a project to create a new chat."));
            return Task::none();
        }
        if new || self.current.is_none() {
            self.create_chat();
        }
        if self.chat.creating || !self.chat.ready {
            self.chat.quick_prompt = Some(prompt);
            return Task::none();
        }
        self.send_prompt(prompt, false)
    }
    pub(in super::super) fn pooled_gateway(
        &mut self,
        root: PathBuf,
        route: remote::Route,
    ) -> Arc<remote::Connection> {
        if let remote::Route::Remote {
            origin,
            binding,
            tls_ca,
            tls_pin,
            ..
        } = &route
        {
            let stale: Vec<_> = self.gateway_pool.keys().filter(|key| {
            key.auth_origin() == route.auth_origin() && **key != route && matches!(
                key, remote::Route::Remote { profile: None, origin: old, binding: old_binding, tls_ca: old_ca, tls_pin: old_pin, .. }
                    if old == origin || old_binding != binding || old_ca != tls_ca || old_pin != tls_pin
            )
        }).cloned().collect();
            for key in stale {
                if let Some(connection) = self.gateway_pool.remove(&key) {
                    connection.close();
                }
            }
        }
        // A saved URL and even a binding can be identical in two profile
        // stores. Reuse requires the owner of the watch tasks to match too.
        if let Some(connection) = self.gateway_pool.get(&route) {
            if connection.matches(&root, &route) {
                return connection.clone();
            }
            connection.close();
        }
        let connection = remote::Connection::new(root, route.clone(), self.config.clone());
        self.chat.tasks.push(connection.clone().watch_policy());
        self.chat.tasks.push(connection.clone().watch_catalog());
        self.gateway_pool.insert(route, connection.clone());
        connection
    }
    pub(in super::super) fn chat_connection(&mut self) -> Result<Arc<remote::Connection>, String> {
        let root = self
            .library
            .as_ref()
            .ok_or(tr("Open a profile first"))?
            .root()
            .to_owned();
        let route = remote::Route::selected(&root, &self.connections)?;
        if let Some(conn) = &self.chat.connection
            && conn.matches(&root, &route)
        {
            return Ok(conn.clone());
        }
        if let Some(detach) = self.chat.detach.take() {
            detach.cancel();
        }
        let conn = self.pooled_gateway(root, route);
        if self
            .chat
            .pending_plugin
            .as_ref()
            .is_some_and(|pending| !Arc::ptr_eq(&pending.connection, &conn))
        {
            self.chat.pending_plugin = None;
        }
        self.chat.connection = Some(conn.clone());
        self.chat.mark_unready();
        self.chat.draft_loaded = false;
        Ok(conn)
    }
}
