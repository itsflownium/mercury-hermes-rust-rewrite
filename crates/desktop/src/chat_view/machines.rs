//! Browse connected machines without changing the selected chat's owner.
//! A row is addressed by its exact connection and session id, never by the
//! displayed machine/profile name or an index into a page.
use super::*;
use crate::{appearance::text, ui::quiet_button};
use iced::{
    Alignment, Fill,
    widget::{Space, button, column, container, row},
};
use std::{collections::HashSet, sync::Weak, time::Duration};

mod actions;
#[cfg(test)]
mod tests;

const PAGE: usize = 8;
const MAX_REMOTE: usize = 1_000;

#[derive(Default)]
pub(crate) struct List {
    sections: Vec<Section>,
    order: Vec<(usize, usize)>,
    page: usize,
    query: String,
}

struct Section {
    owner: Arc<Owner>,
    rows: Vec<SessionSummary>,
    loading: bool,
    failed: bool,
}

/// Weak handles keep a disconnected account's credentials out of pending UI
/// events. The owning profile root also fences a switch between local profiles.
#[derive(Clone)]
pub(crate) struct Owner {
    root: PathBuf,
    label: String,
    profile: String,
    socket: Option<Weak<remote::Connection>>,
    saved_id: Option<String>,
}

#[derive(Clone)]
pub(crate) struct Loaded {
    profile: String,
    rows: Vec<SessionSummary>,
}

#[derive(Clone)]
pub(crate) enum Event {
    Toggle,
    Refresh,
    Retry(Arc<Owner>),
    Loaded(Arc<Owner>, Result<Arc<Loaded>, ()>),
    Search(String),
    Page(usize),
    Open(Arc<Owner>, String),
    Stop(Arc<Owner>, String, u64),
}

// Apply the same rule when listing a local chat and revalidating it on open.
fn personal_chat(row: &SessionSummary) -> bool {
    row.roster_audience.is_none() && row.bot.is_none()
}

impl Owner {
    fn display_label(&self) -> &str {
        // Saved names are user input, even when identical to a catalog key.
        if self.saved_id.is_some() { &self.label } else { tr(&self.label) }
    }

    fn local(root: &Path) -> Self {
        Self {
            root: root.into(),
            label: "This device".into(),
            profile: mercury_library::profiles::name_for_home(root).to_owned(),
            socket: None,
            saved_id: None,
        }
    }

    fn remote(app: &Mercury, root: &Path, conn: &Arc<remote::Connection>) -> Option<Self> {
        let origin = conn.route.auth_origin()?;
        if !conn.matches(root, &conn.route) {
            return None;
        }
        let saved = app
            .connections
            .config
            .registry
            .gateways
            .iter()
            .find(|entry| {
                matches!(
                    entry.mode,
                    connections::Mode::Remote | connections::Mode::Cloud
                ) && entry.url.trim().trim_end_matches('/') == origin
            });
        if saved.is_none()
            && !app
                .chat
                .connection
                .as_ref()
                .is_some_and(|live| Arc::ptr_eq(live, conn))
        {
            return None;
        }
        let label = saved
            .map(|row| row.label.clone())
            .unwrap_or_else(|| "Selected gateway".into());
        Some(Self {
            root: root.into(),
            label,
            profile: conn.route.profile().unwrap_or("default").to_owned(),
            socket: Some(Arc::downgrade(conn)),
            saved_id: saved.map(|row| row.id.clone()),
        })
    }

    fn present(&self, app: &Mercury) -> bool {
        if !app
            .library
            .as_ref()
            .is_some_and(|lib| lib.root() == self.root)
        {
            return false;
        }
        let Some(handle) = &self.socket else {
            return true;
        };
        let Some(conn) = handle.upgrade() else {
            return false;
        };
        app.gateway_pool
            .get(&conn.route)
            .is_some_and(|live| Arc::ptr_eq(live, &conn))
    }

    fn selected(&self, app: &Mercury) -> bool {
        if !self.present(app) {
            return false;
        }
        let Some(active) = &app.chat.connection else {
            return false;
        };
        match &self.socket {
            Some(socket) => socket.ptr_eq(&Arc::downgrade(active)),
            None => matches!(active.route, remote::Route::Local),
        }
    }

    /// Never retry a saved gateway with a previous sign-in after its URL,
    /// credentials or TLS pin have changed, even if the label is unchanged.
    fn connection(&self, app: &Mercury) -> Option<Arc<remote::Connection>> {
        if !self.present(app) {
            return None;
        }
        let conn = self.socket.as_ref()?.upgrade()?;
        let expected = if self.selected(app) {
            remote::Route::selected(&self.root, &app.connections).ok()?
        } else {
            let entry = app
                .connections
                .config
                .registry
                .get(self.saved_id.as_deref()?)?;
            if !matches!(
                entry.mode,
                connections::Mode::Remote | connections::Mode::Cloud
            ) {
                return None;
            }
            remote::Route::remote(&self.root, &entry.url, &entry.tls_ca)
                .ok()?
                .for_stock_profile(&self.profile)
                .ok()?
        };
        conn.matches(&self.root, &expected).then_some(conn)
    }

    fn remote_rows(&self, conn: &remote::Connection, reply: Value) -> Result<Loaded, ()> {
        let key = conn.route.view_key().ok_or(())?;
        let profile = reply["profile_name"].as_str().unwrap_or(&self.profile);
        if profile.trim().is_empty()
            || profile.len() > 64
            || profile.chars().any(char::is_control)
            || (conn.is_stock() && profile != self.profile)
        {
            return Err(());
        }
        let rows = reply["sessions"].as_array().ok_or(())?;
        let (audience, projects) = scope_flags(&reply);
        let mut seen = HashSet::new();
        let rows = rows
            .iter()
            .take(MAX_REMOTE)
            .filter(|row| row["roster_audience"].is_null() && row["bot"].is_null())
            .filter(|row| row["profile"].as_str().is_none_or(|name| name == profile))
            .filter(|row| {
                !audience
                    || remote::in_project_scope(row, None)
                    || (projects
                        && row["project_id"]
                            .as_str()
                            .is_some_and(|id| remote::in_project_scope(row, Some(id))))
            })
            .filter_map(|row| remote::remote_summary(&self.root, &key, row))
            .filter(|row| !row.archived && seen.insert(row.id.clone()))
            .collect();
        Ok(Loaded {
            profile: profile.to_owned(),
            rows,
        })
    }

    fn load(self: &Arc<Self>, app: &Mercury) -> Task<Message> {
        let local = self.socket.is_none().then(|| app.library.clone()).flatten();
        let connection = self.connection(app);
        let owner = self.clone();
        let reply = self.clone();
        Task::perform(
            async move {
                if let Some(library) = local {
                    return tokio::task::spawn_blocking(move || {
                        library
                            .list_sessions(&SessionQuery {
                                hide_empty: true,
                                ..Default::default()
                            })
                            .map(|rows| Loaded {
                                profile: owner.profile.clone(),
                                rows: rows.into_iter().filter(personal_chat).collect(),
                            })
                            .map_err(|_| ())
                    })
                    .await
                    .map_err(|_| ())?;
                }
                let conn = connection.ok_or(())?;
                let result = tokio::time::timeout(
                    Duration::from_secs(12),
                    conn.request(
                        "session.list",
                        json!({"scope":"stored","archive":"active","limit":MAX_REMOTE}),
                    ),
                )
                .await
                .map_err(|_| ())?
                .map_err(|_| ())?;
                owner.remote_rows(&conn, result)
            },
            move |result| Message::MachineChats(Event::Loaded(reply.clone(), result.map(Arc::new))),
        )
    }
}

impl List {
    /// Hide previously visible titles on access changes. Replace the handle to
    /// discard any in-flight response that used the previous permissions.
    pub(crate) fn invalidate(&mut self, route: &remote::Route) {
        for section in &mut self.sections {
            let connection = section.owner.socket.as_ref().and_then(Weak::upgrade);
            if connection.is_some_and(|c| &c.route == route) {
                section.owner = Arc::new((*section.owner).clone());
                section.rows.clear();
                section.failed = true;
                section.loading = false;
            }
        }
        self.index();
    }

    fn contains(&self, owner: &Arc<Owner>) -> bool {
        self.sections.iter().any(|s| Arc::ptr_eq(&s.owner, owner))
    }
    // Build the order once per response. Drawing and paging should not
    // reparse or sort thousands of timestamps.
    fn index(&mut self) {
        let sections = &self.sections;
        self.order = sections
            .iter()
            .enumerate()
            .flat_map(|(index, section)| (0..section.rows.len()).map(move |row| (index, row)))
            .collect();
        self.order.sort_by_cached_key(|&(index, row)| {
            let owner = &sections[index].owner;
            let row = &sections[index].rows[row];
            let stamp = row.last_active.as_ref().unwrap_or(&row.updated_at);
            let time = chrono::DateTime::parse_from_rfc3339(stamp)
                .ok()
                .map(|date| date.timestamp_millis());
            (
                std::cmp::Reverse(time),
                &owner.label,
                &owner.profile,
                &row.id,
            )
        });
    }

    fn filtered_rows<'a>(&'a self, app: &Mercury) -> Vec<(&'a Arc<Owner>, &'a SessionSummary)> {
        let query = self.query.trim().to_lowercase();
        let present: Vec<_> = self
            .sections
            .iter()
            .map(|section| section.owner.present(app))
            .collect();
        self.order
            .iter()
            .filter(|(index, _)| present[*index])
            .map(|&(index, row)| {
                let section = &self.sections[index];
                (&section.owner, &section.rows[row])
            })
            .filter(|(owner, row)| {
                query.is_empty()
                    || [row.title.as_str(), &owner.label, owner.display_label(), &owner.profile]
                        .iter()
                        .any(|s| s.to_lowercase().contains(&query))
            })
            .collect()
    }
}

/// Composer strip copy while this chat's machine cannot answer. A saved machine name is shown
/// when the route has one; otherwise the copy stays generic.
fn machine_unreachable(machine: Option<&str>) -> String {
    match machine {
        Some(machine) => crate::tr_format!("{machine} is unreachable", "{machine} 无法连接", "{machine} 無法連線"),
        None => crate::tr_format!("Machine unreachable", "机器无法连接", "機器無法連線"),
    }
}

impl Mercury {
    pub(crate) fn gateway_offline(&mut self, source: std::sync::Weak<remote::Connection>) -> Task<Message> {
        let Some(conn) = source.upgrade() else { return Task::none() };
        let route = &conn.route;
        if !self.gateway_pool.get(route).is_some_and(|live| Arc::ptr_eq(live, &conn)) {
            return Task::none();
        }
        // Retire outstanding rows, but keep the pooled connection for Retry.
        self.machines.invalidate(route);
        if self.chat.connection().as_ref().is_some_and(|active| Arc::ptr_eq(active, &conn)) {
            self.bots.clear_remote(); teams::disconnected(self,route);
            return self.gateway_update(remote::Update::Offline(tr("Gateway disconnected").into()));
        }
        Task::none()
    }

    /// This chat's own machine is offline/unreachable: its painted transcript and draft stay, but
    /// Send and its controls are held until the same machine answers again.
    pub(crate) fn connection_lost(&self) -> bool {
        let Some(connection) = &self.chat.connection else { return false };
        self.chat.sign_in.is_some() || self.chat.offline || matches!(connection.state(), mercury_gateway::client::ConnectionState::Closed | mercury_gateway::client::ConnectionState::Error)
    }
    /// Saved name of this chat's machine, when its route names a saved gateway.
    fn chat_machine_name(&self) -> Option<String> {
        let origin = self.chat.connection.as_ref()?.route.auth_origin()?;
        self.connections.config.registry.gateways.iter()
            .find(|entry| matches!(entry.mode, connections::Mode::Remote | connections::Mode::Cloud)
                && entry.url.trim().trim_end_matches('/') == origin)
            .map(|entry| entry.label.trim().to_owned())
            .filter(|label| !label.is_empty())
    }
    /// Compact strip copy while this chat's machine is unreachable; `None` when it can send.
    pub(crate) fn connection_notice(&self) -> Option<String> {
        if self.chat.sign_in.is_some() {
            return Some(tr("Sign in again to reconnect. Your chats and settings are safe.").to_owned());
        }
        self.connection_lost().then(|| machine_unreachable(self.chat_machine_name().as_deref()))
    }
    /// Re-arm the open chat's resume after its machine dropped: one click redials and resumes the
    /// same session. The notice stays until the machine actually answers and sends a snapshot.
    pub(crate) fn retry_chat_connection(&mut self) -> Task<Message> {
        if self.chat.sign_in.is_some() { return self.sign_in_again(); }
        if !self.connection_lost() { return Task::none(); }
        self.refresh_gateway_chat()
    }

    pub(crate) fn show_machine_chats(&self) -> bool {
        !self.machines.sections.is_empty()
    }
    pub(crate) fn has_other_machines(&self) -> bool {
        self.show_machine_chats()
            || self
                .gateway_pool
                .keys()
                .any(|route| route.auth_origin().is_some())
    }
    pub(crate) fn machine_toggle(&self) -> Element<'_, Message> {
        let label = if self.show_machine_chats() {
            tr("Back to this machine")
        } else {
            tr("All connected machines")
        };
        button(text(label).size(12))
            .style(quiet_button)
            .padding([5, 8])
            .width(Fill)
            .on_press(Message::MachineChats(Event::Toggle))
            .into()
    }
    pub(crate) fn machine_chats(&self) -> Element<'_, Message> {
        use iced::widget::text_input;
        let list = &self.machines;
        let rows = list.filtered_rows(self);
        let pages = rows.len().div_ceil(PAGE).max(1);
        let page = list.page.min(pages - 1);
        let mut body = column![
            row![
                text(tr("Connected chats")).size(14),
                Space::new().width(Fill),
                button(text(tr("Refresh")).size(12))
                    .style(quiet_button)
                    .on_press(Message::MachineChats(Event::Refresh))
            ]
            .align_y(Alignment::Center),
            text_input(tr("Search chats or machines"), &list.query)
                .size(12)
                .on_input(|q| Message::MachineChats(Event::Search(q))),
        ]
        .spacing(5);
        for section in &list.sections {
            let owner = &section.owner;
            if section.failed || !owner.present(self) {
                body = body.push(
                    row![
                        text(crate::tr_format!("{} · {} unavailable", "{} · {} 不可用", "{} · {} 無法使用",
                            owner.display_label(), owner.profile))
                            .size(11)
                            .width(Fill),
                        button(text(tr("Retry")).size(11))
                            .style(quiet_button)
                            .on_press(Message::MachineChats(Event::Retry(owner.clone())))
                    ]
                    .align_y(Alignment::Center),
                );
            } else if section.loading {
                body = body.push(text(crate::tr_format!("Loading {}…", "正在加载 {}…", "正在載入 {}…", owner.display_label())).size(11));
            }
        }
        if rows.is_empty() && !list.sections.iter().any(|s| s.loading) {
            body = body.push(text(tr("No matching chats")).size(12));
        }
        for &(owner, chat) in rows.iter().skip(page * PAGE).take(PAGE) {
            let label = column![
                text(chat.title.chars().take(50).collect::<String>()).size(13),
                text(format!("{} · {}", owner.display_label(), owner.profile)).size(11),
            ]
            .spacing(2);
            let mut line = row![
                button(label)
                    .padding([5, 6])
                    .width(Fill)
                    .style(quiet_button)
                    .on_press(Message::MachineChats(Event::Open(
                        owner.clone(),
                        chat.id.clone()
                    )))
            ]
            .align_y(Alignment::Center);
            if owner.selected(self)
                && self.running
                && self.chat.ready
                && self
                    .current
                    .as_ref()
                    .is_some_and(|row| row.directory == chat.directory && row.id == chat.id)
            {
                line = line.push(
                    button(text(tr("Stop")).size(11))
                        .style(quiet_button)
                        .on_press_maybe((!self.stopping).then(|| {
                            Message::MachineChats(Event::Stop(
                                owner.clone(),
                                chat.id.clone(),
                                self.chat.generation,
                            ))
                        })),
                );
            }
            body = body.push(line);
        }
        if pages > 1 {
            let go = |next| Message::MachineChats(Event::Page(next));
            body = body.push(
                row![
                    button(text(tr("Previous")).size(11))
                        .style(quiet_button)
                        .on_press_maybe(page.checked_sub(1).map(go)),
                    text(format!("{} / {pages}", page + 1)).size(11),
                    button(text(tr("Next")).size(11))
                        .style(quiet_button)
                        .on_press_maybe((page + 1 < pages).then(|| go(page + 1))),
                ]
                .spacing(7)
                .align_y(Alignment::Center),
            );
        }
        container(body).padding([5, 8]).width(Fill).into()
    }
}

/// A selected chat's history read refused for an expired gateway sign-in stays painted,
/// parks the ordinary retry loop and offers one explicit browser sign-in for the same owner.
pub(crate) mod sign_in {
    use super::super::*;
    use crate::{gateway_oauth, ui};
    use iced::{Alignment, Fill, widget::{Space, button, column, container, row, text}};

    #[derive(Default)]
    pub(crate) struct Pending {
        pub(in crate::chat_view) busy: bool,
    }

    /// The OAuth-managed route this chat belongs to, when its gateway can sign in with the browser.
    fn oauth_origin(app: &Mercury) -> Option<(PathBuf, String)> {
        let root = app.library.as_ref()?.root().to_owned();
        let connection = app.chat.connection.clone()?;
        if !matches!(&connection.route, remote::Route::Remote { token, .. } if token.is_empty()) {
            return None;
        }
        let origin = connection.route.auth_origin()?.to_owned();
        // A connection edited after the refusal must not supply a different sign-in target.
        (remote::Route::selected(&root, &app.connections).ok().as_ref() == Some(&connection.route))
            .then_some((root, origin))
    }

    /// The saved sign-in stays until the browser approves a new one. Without it the route no longer
    /// matches this chat, so a cancelled attempt could not be tried again.
    async fn replace_sign_in(root: PathBuf, origin: String) -> Result<(), String> {
        gateway_oauth::browser_sign_in(root.clone(), origin.clone(), crate::open_url).await
            .and_then(|pending| pending.save(&root, &origin))
    }

    pub(crate) fn strip<'a>(app: &'a Mercury, notice: String, p: ui::Palette) -> Option<Element<'a, Message>> {
        let mut line = row![ui::icon("warning", 12, p.muted), text(notice).size(11).color(p.muted)]
            .spacing(6).align_y(Alignment::Center);
        if let Some(state) = &app.chat.sign_in {
            line = line.push(button(text(tr("Sign in again")).size(11))
                .on_press_maybe((!state.busy).then_some(Message::RetryConnection))
                .padding([3, 8]).style(ui::quiet_button));
        } else if app.chat.is_remote() && app.chat.session_id().is_some() {
            line = line.push(button(text(crate::tr_format!("Retry", "重试", "重試")).size(11))
                .on_press(Message::RetryConnection).padding([3, 8]).style(ui::quiet_button));
        }
        Some(line.into())
    }

    /// A chat with no painted transcript clears the pane with the sign-in prompt instead of a welcome.
    pub(crate) fn overlay(app: &Mercury) -> Option<Element<'_, Message>> {
        let state = app.chat.sign_in.as_ref()?;
        if !app.history.turns.is_empty() { return None; }
        let p = ui::palette(app.dark);
        let sign_in = button(text(tr("Sign in again")).size(12))
            .on_press_maybe((!state.busy).then_some(Message::RetryConnection))
            .padding([6, 12]).style(ui::quiet_button);
        Some(container(column![
            text(tr("Your gateway signed you out")).size(15).font(ui::medium()).color(p.foreground),
            text(tr("Sign in again to reconnect. Your chats and settings are safe.")).size(12).color(p.muted),
            Space::new().height(4),
            row![sign_in].align_y(Alignment::Center),
        ].spacing(10).width(Fill).align_x(Alignment::Center)).padding(20).center_x(Fill).into())
    }

    impl Mercury {
        /// Remove what this computer saved of a gateway that withdrew its access.
        pub(in crate::chat_view) fn forget_withdrawn_view(&mut self) -> Option<String> {
            let key = self.chat.connection.as_ref().and_then(|connection| connection.route.view_key())?;
            let path = remote::cache(&self.library.as_ref()?.root().join("gateway-views"), &key);
            self.draft_outbox.retire_under(&path);
            remote::remove_cache(&path).err()
        }

        pub(in crate::chat_view) fn require_gateway_sign_in(&mut self) -> Task<Message> {
            self.chat.sign_in = Some(Pending::default());
            self.approvals.clear();
            self.subagents.clear();
            self.chat.pending_queue.clear();
            self.chat.pending_plugin = None;
            self.chat.quick_prompt = None;
            self.running = false;
            self.stopping = false;
            self.chat.mark_unready();
            Task::none()
        }

        /// One click runs one browser sign-in for the refused chat's own gateway.
        pub(in crate::chat_view) fn sign_in_again(&mut self) -> Task<Message> {
            let Some((root, origin)) = oauth_origin(self) else { return Task::none(); };
            let state = self.chat.sign_in.get_or_insert_with(Pending::default);
            if state.busy { return Task::none(); }
            state.busy = true;
            let epoch = self.run_id;
            Task::perform(replace_sign_in(root, origin), move |result| Message::Gateway(epoch, remote::Update::Reauthenticated(result)))
        }

        pub(in crate::chat_view) fn finish_sign_in(&mut self, result: Result<(), String>) -> Task<Message> {
            let Some(state) = self.chat.sign_in.as_mut() else { return Task::none(); };
            state.busy = false;
            match result {
                Ok(()) => self.resume_after_sign_in(),
                Err(error) => {
                    self.error(crate::tr_format!("Sign in failed: {error}", "登录失败：{error}", "登入失敗：{error}"));
                    Task::none()
                }
            }
        }

        /// Resume the same stored session on the same owner under the fresh sign-in.
        fn resume_after_sign_in(&mut self) -> Task<Message> {
            let Some(root) = self.library.as_ref().map(|library| library.root().to_owned()) else { return Task::none(); };
            let route = match remote::Route::selected(&root, &self.connections) {
                Ok(route @ remote::Route::Remote { .. }) => route,
                Ok(_) => return Task::none(),
                Err(error) => { self.error(error); return Task::none(); }
            };
            let sid = self.chat.sid.clone();
            let previous = self.chat.connection.as_ref().map(|connection| connection.route.clone());
            self.chat.sign_in = None;
            self.chat.offline = false;
            if previous.as_ref() != Some(&route) {
                if let Some(old) = previous && let Some(connection) = self.gateway_pool.remove(&old) { connection.close(); }
                let connection = self.pooled_gateway(root, route.clone());
                self.chat.connection = Some(connection);
            }
            if let (Some(library), Some(key)) = (&self.library, route.view_key()) && let Some(id) = &sid {
                let dir = remote::cache(&library.root().join("gateway-views"), &key);
                if let Err(error) = std::fs::create_dir_all(&dir).and_then(|()| std::fs::write(dir.join("last-general-session"), id)) {
                    self.error(error.to_string());
                }
            }
            // A new login may be another account: replace cached sidebar rows with its listing.
            self.sessions.clear();
            let refresh = if sid.is_some() { self.refresh_gateway_chat() } else { Task::none() };
            self.list_gateway_chats();
            refresh
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use crate::interaction_tests::{click_label, element_texts, isolated_ui_test};

        fn oauth_chat(app: &mut Mercury) -> (PathBuf, SessionSummary) {
            let root = app.library.as_ref().unwrap().root().to_owned();
            let origin = "https://history-reauth.example".to_owned();
            gateway_oauth::save_stock_fixture_login(&root, &origin);
            app.connections.config.mode = crate::connections::Mode::Remote;
            app.connections.config.url.clone_from(&origin);
            app.refresh_gateway_route();
            let key = app.chat.connection.as_ref().unwrap().route.view_key().unwrap();
            let summary = remote::remote_summary(&root, &key, &json!({"id":"remote-a","title":"Saved chat"})).unwrap();
            app.sessions = vec![summary.clone()];
            app.open_gateway_chat(summary.clone());
            app.chat.tasks.clear();
            app.chat.ready = true;
            app.chat.draft_loaded = true;
            (root, summary)
        }

        #[test]
        fn a_refused_history_read_keeps_the_painted_chat_and_offers_sign_in() {
            isolated_ui_test(|| {
                let (mut app, _boot) = Mercury::new();
                let (_root, summary) = oauth_chat(&mut app);
                app.history.turns.push(mercury_engine::Turn {
                    message_times: vec![], prompt: "hello".into(), model: "remote-model".into(),
                    context: String::new(), attachments: vec![], entries: vec![],
                    status: mercury_engine::Status::Complete,
                });
                app.rebuild_markdown();
                app.composer = text_editor::Content::with_text("still typing");
                let _ = app.gateway_update(remote::Update::SignInRequired);

                assert_eq!(app.current.as_ref().map(|current| current.id.as_str()), Some(summary.id.as_str()));
                assert_eq!(app.history.turns.len(), 1, "the painted transcript stays");
                assert_eq!(app.composer.text().trim(), "still typing", "the draft stays editable");
                assert_eq!(app.chat.sid.as_deref(), Some("remote-a"), "the resume target stays");
                assert!(app.connection_lost(), "Send is held while the sign-in is required");
                assert_eq!(app.connection_notice().as_deref(),
                    Some("Sign in again to reconnect. Your chats and settings are safe."));
                let shown = element_texts(app.composer_view());
                assert!(shown.iter().any(|text| text == "Sign in again"), "the strip offers sign in: {shown:?}");
                assert!(!shown.iter().any(|text| text == "Retry"), "no dead retry on a refused sign-in");
                let clicks = click_label(app.composer_view(), "Sign in again");
                assert!(clicks.iter().any(|message| matches!(message, Message::RetryConnection)));
                assert!(super::overlay(&app).is_none(), "a painted chat keeps its transcript");
                let send = app.update_inner(Message::Send);
                assert!(iced_runtime::task::into_stream(send).is_none(), "Send is held");
                assert!(app.chat.pending.is_none());
            });
        }

        #[test]
        fn an_unpainted_refused_chat_shows_the_sign_in_pane() {
            isolated_ui_test(|| {
                let (mut app, _boot) = Mercury::new();
                oauth_chat(&mut app);
                let _ = app.gateway_update(remote::Update::SignInRequired);
                let pane = super::overlay(&app).expect("the refused empty chat has a pane");
                let labels = element_texts(pane);
                assert!(labels.iter().any(|label| label == "Your gateway signed you out"), "{labels:?}");
                assert!(labels.iter().any(|label| label == "Sign in again"), "{labels:?}");
            });
        }

        #[test]
        fn a_failed_sign_in_keeps_the_prompt_and_an_unrelated_chat_ignores_the_result() {
            isolated_ui_test(|| {
                let (mut app, _boot) = Mercury::new();
                oauth_chat(&mut app);
                let _ = app.gateway_update(remote::Update::Reauthenticated(Ok(())));
                assert!(app.chat.sign_in.is_none(), "an unsolicited completion changes nothing");

                let _ = app.gateway_update(remote::Update::SignInRequired);
                let run = app.run_id;
                let _ = app.gateway_update(remote::Update::Reauthenticated(Err("browser closed".into())));
                assert!(app.chat.sign_in.is_some(), "the prompt stays after a failed sign-in");
                assert!(!app.chat.sign_in.as_ref().unwrap().busy, "the button can be pressed again");
                assert_eq!(app.run_id, run, "nothing was resumed");
                assert_eq!(app.chat.sid.as_deref(), Some("remote-a"));
                let banner = app.banner.as_ref().expect("the failure is reported");
                assert!(banner.error && banner.text.contains("Sign in failed: browser closed"), "{}", banner.text);
                let clicks = click_label(app.composer_view(), "Sign in again");
                assert!(clicks.iter().any(|message| matches!(message, Message::RetryConnection)));
            });
        }

        #[test]
        fn sign_in_resumes_the_same_session_on_the_new_login_and_stays_single_flight() {
            isolated_ui_test(|| {
                let (mut app, _boot) = Mercury::new();
                let (root, _summary) = oauth_chat(&mut app);
                let origin = app.chat.connection.as_ref().unwrap().route.auth_origin().unwrap().to_owned();
                let old_route = app.chat.connection.as_ref().unwrap().route.clone();
                let _ = app.gateway_update(remote::Update::SignInRequired);

                let first = app.retry_chat_connection();
                assert!(app.chat.sign_in.as_ref().unwrap().busy, "the click owns the sign-in");
                let second = app.retry_chat_connection();
                assert!(iced_runtime::task::into_stream(second).is_none(), "a second click starts nothing");
                assert!(!iced_runtime::task::into_stream(first).is_none(), "the first click runs the sign-in");
                let clicks = click_label(app.composer_view(), "Sign in again");
                assert!(!clicks.iter().any(|message| matches!(message, Message::RetryConnection)),
                    "the busy control is disabled");

                // The browser sign-in stores a fresh login with a new view binding.
                gateway_oauth::PendingSignIn::fixture(&root, &origin).save(&root, &origin).unwrap();
                let run = app.run_id;
                let _ = app.gateway_update(remote::Update::Reauthenticated(Ok(())));
                assert!(app.chat.sign_in.is_none(), "the prompt clears after sign-in");
                assert_eq!(app.chat.sid.as_deref(), Some("remote-a"), "the same stored session is resumed");
                assert_ne!(app.run_id, run, "the watcher is restarted on the same owner");
                let current = app.chat.connection.as_ref().unwrap().route.clone();
                assert!(current != old_route, "the new login's view binding owns the chat");
                assert!(remote::Route::selected(&root, &app.connections).ok().as_ref() == Some(&current));
                assert!(!app.gateway_pool.contains_key(&old_route), "the refused login leaves the pool");
                let key = current.view_key().unwrap();
                let dir = remote::cache(&root.join("gateway-views"), &key);
                assert_eq!(std::fs::read_to_string(std::path::Path::new(&dir).join("last-general-session")).unwrap(), "remote-a");
                app.chat.tasks.clear();
            });
        }

        #[test]
        fn a_failed_browser_sign_in_can_be_tried_again() {
            isolated_ui_test(|| {
                let (mut app, _boot) = Mercury::new();
                let root = app.library.as_ref().unwrap().root().to_owned();
                // Nothing listens on port 1, so the attempt ends before a browser opens.
                let origin = "http://127.0.0.1:1".to_owned();
                gateway_oauth::save_stock_fixture_login(&root, &origin);
                app.connections.config.mode = crate::connections::Mode::Remote;
                app.connections.config.url.clone_from(&origin);
                app.refresh_gateway_route();
                let _ = app.gateway_update(remote::Update::SignInRequired);
                let _first = app.retry_chat_connection();
                let runtime = tokio::runtime::Runtime::new().unwrap();
                let result = runtime.block_on(replace_sign_in(root.clone(), origin.clone()));
                assert!(result.is_err());
                let _ = app.gateway_update(remote::Update::Reauthenticated(result));
                assert_eq!(gateway_oauth::status(&root, &origin), gateway_oauth::Status::SignedIn);
                let again = app.retry_chat_connection();
                assert!(iced_runtime::task::into_stream(again).is_some(), "the button still works");
                assert!(app.chat.sign_in.as_ref().unwrap().busy);
            });
        }

        #[test]
        fn a_token_gateway_never_starts_an_oauth_sign_in() {
            isolated_ui_test(|| {
                let (mut app, _boot) = Mercury::new();
                let root = app.library.as_ref().unwrap().root().to_owned();
                let origin = "https://token-owner.example";
                app.connections.config.mode = crate::connections::Mode::Remote;
                app.connections.config.url = origin.into();
                crate::connections::save_test_token(&root, origin, "fixture-token").unwrap();
                app.refresh_gateway_route();
                let key = app.chat.connection.as_ref().unwrap().route.view_key().unwrap();
                let summary = remote::remote_summary(&root, &key, &json!({"id":"token-chat"})).unwrap();
                app.open_gateway_chat(summary);
                app.chat.tasks.clear();
                app.chat.sign_in = Some(Pending::default());
                let task = app.retry_chat_connection();
                assert!(iced_runtime::task::into_stream(task).is_none(), "a pasted token has no browser sign-in");
                assert!(!app.chat.sign_in.as_ref().unwrap().busy);
            });
        }
    }
}
