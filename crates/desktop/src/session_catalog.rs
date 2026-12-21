//! All local lists for one refresh come from the same validated catalog.
use super::*;
use iced::keyboard::{Key, Modifiers, key::Named};
use mercury_library::CatalogSnapshot;

impl Mercury {
    fn read_catalog(&mut self) -> Option<CatalogSnapshot> {
        let started = std::time::Instant::now();
        match self.library.as_ref()?.catalog_snapshot() {
            Ok(catalog) => {
                // Never apply an older background snapshot over a local edit.
                self.sync.last_read = Some(started);
                Some(catalog)
            }
            Err(error) => {
                self.error(crate::tr_format!(
                    "Could not list chats: {error:#}",
                    "无法列出聊天：{error:#}",
                    "無法列出聊天：{error:#}"
                ));
                None
            }
        }
    }

    pub(super) fn startup_catalog(&mut self, requested: Option<&str>) -> Option<SessionSummary> {
        let catalog = self.read_catalog()?;
        let had_chats = catalog
            .has_sessions(&SessionQuery {
                hide_empty: true,
                ..Default::default()
            })
            .unwrap_or(false);
        self.onboarding = onboarding::State::load(catalog.root(), had_chats);
        self.project = catalog.selected_project().cloned();
        self.projects = catalog.projects().to_vec();
        if self.connections.config.mode != connections::Mode::Local {
            // A remote route restores its own tabs and reads its own last-session marker.
            return None;
        }
        self.tabs = tabs::State::load(&catalog);
        self.refresh_local_sessions(&catalog);
        // An explicit second window takes precedence over the reopen preference.
        if let Some(chat) = requested.and_then(|id| catalog.session(id)) {
            return Some(chat);
        }
        if !self.appearance.preferences.reopen_last_chat {
            return None;
        }
        self.tabs
            .active
            .as_deref()
            .and_then(|id| catalog.session(id))
            .or_else(|| catalog.active_session())
    }

    pub(super) fn restore_local_sidebar(
        &mut self,
        requested: Option<&SessionSummary>,
    ) -> Option<SessionSummary> {
        let catalog = self.read_catalog()?;
        if let Some(summary) = requested {
            self.projects = catalog.projects().to_vec();
            self.project = self
                .projects
                .iter()
                .find(|p| Some(&p.id) == summary.project_id.as_ref())
                .cloned();
        }
        self.tabs = tabs::State::load(&catalog);
        self.refresh_local_sessions(&catalog);
        catalog.active_session()
    }

    fn needs_archive_hint(&self) -> bool {
        self.connections.config.mode == connections::Mode::Local
            && self.archive_filter == ArchiveFilter::Active
            && self.sessions.iter().all(|s| !self.visible_session(s))
    }

    fn has_archived(&self, catalog: &CatalogSnapshot) -> bool {
        catalog
            .has_sessions(&SessionQuery {
                project_id: self.project.as_ref().map(|p| p.id.clone()),
                archive: ArchiveFilter::Archived,
                hide_empty: true,
                ..Default::default()
            })
            .unwrap_or(false)
    }

    pub(super) fn refresh_archived_availability(&mut self) {
        self.has_archived_sessions = self.needs_archive_hint()
            && self
                .library
                .as_ref()
                .and_then(|lib| lib.catalog_snapshot().ok())
                .is_some_and(|catalog| self.has_archived(&catalog));
    }

    pub(super) fn refresh_sessions(&mut self) {
        if self.connections.config.mode != connections::Mode::Local {
            self.has_archived_sessions = false;
            self.list_gateway_chats();
        } else if let Some(catalog) = self.read_catalog() {
            self.refresh_local_sessions(&catalog);
        } else {
            self.has_archived_sessions = false;
        }
    }

    pub(super) fn refresh_local_sessions(&mut self, catalog: &CatalogSnapshot) {
        match catalog.list_sessions(&SessionQuery {
            project_id: self.project.as_ref().map(|p| p.id.clone()),
            archive: self.archive_filter,
            pinned: None,
            search: self.search.clone(),
            hide_empty: true,
            include_hidden: false,
        }) {
            Ok(sessions) => self.sessions = sessions,
            Err(error) => self.error(crate::tr_format!(
                "Could not list chats: {error:#}",
                "无法列出聊天：{error:#}",
                "無法列出聊天：{error:#}"
            )),
        }
        self.has_archived_sessions = self.needs_archive_hint() && self.has_archived(catalog);
        for summary in &self.sessions {
            self.tabs.summary(summary);
        }
        if let Some(current) = &self.current {
            self.tabs.summary(current);
        }
        if matches!(self.screen, Screen::CommandCenter | Screen::Agents) {
            self.command_sessions_from(catalog);
        }
    }

    pub(super) fn refresh_command_center(&mut self) {
        if self.chat.is_remote() {
            self.command_sessions.clear();
            self.command_error = None;
            return;
        }
        let Some(library) = &self.library else {
            self.command_error = Some(tr("Local library is unavailable").into());
            return;
        };
        match library.catalog_snapshot() {
            Ok(catalog) => self.command_sessions_from(&catalog),
            Err(error) => {
                self.command_error = Some(crate::tr_format!(
                    "Could not list local sessions: {error:#}",
                    "无法列出本地会话：{error:#}",
                    "無法列出本機工作階段：{error:#}"
                ))
            }
        }
    }

    fn command_sessions_from(&mut self, catalog: &CatalogSnapshot) {
        match catalog.list_sessions(&SessionQuery {
            archive: ArchiveFilter::All,
            ..Default::default()
        }) {
            Ok(sessions) => {
                self.command_sessions = sessions;
                self.command_error = None;
            }
            Err(error) => {
                self.command_error = Some(crate::tr_format!(
                    "Could not list local sessions: {error:#}",
                    "无法列出本地会话：{error:#}",
                    "無法列出本機工作階段：{error:#}"
                ))
            }
        }
    }
}

// Both keyboard and drag moves use the catalog insert-before operation.
impl Mercury {
    pub(super) fn pin_drag_action(&mut self, action: PinDrag) -> Task<Message> {
        match action {
            PinDrag::Start(id) => {
                if !self.chat.is_remote() {
                    self.pin_drag = Some(PinReorder {
                        id,
                        target: None,
                        epoch: self.run_id,
                    });
                }
            }
            PinDrag::Over(target) => {
                if let Some(drag) = &mut self.pin_drag {
                    drag.target = Some(target);
                }
            }
            PinDrag::Leave(target) => {
                if let Some(drag) = &mut self.pin_drag
                    && drag.target.as_ref() == Some(&target)
                {
                    drag.target = None;
                }
            }
            PinDrag::Drop => {
                let Some(PinReorder {
                    id,
                    target: Some(slot),
                    epoch,
                }) = self.pin_drag.take()
                else {
                    return Task::none();
                };
                if epoch != self.run_id || self.chat.is_remote() {
                    return Task::none();
                }

                return self.move_pin(id, slot);
            }
        }
        Task::none()
    }

    fn pin_list_active(&self) -> bool {
        self.screen == Screen::Chat
            && self.sidebar_open
            && !self.pinned_collapsed
            && !self.chat.is_remote()
            && self.pin_drag.is_none()
            && !self.chat_search
            && self.search.trim().is_empty()
            && !onboarding::blocks_chat_shortcuts(self)
            && self.session_menu.is_none()
            && !self.layout_menu
            && !self.attach_menu
            && !self.agents_menu
            && !self.composer_menu
            && self.message_menu.is_none()
    }

    pub(super) fn pin_shortcut(&mut self, event: &keyboard::Event) -> Option<Task<Message>> {
        let keyboard::Event::KeyPressed {
            key: Key::Named(direction @ (Named::ArrowUp | Named::ArrowDown)),
            modifiers,
            repeat: false,
            ..
        } = event
        else {
            return None;
        };
        if *modifiers != Modifiers::ALT || !self.pin_list_active() {
            return None;
        }
        let current = &self.current.as_ref()?.id;
        let mut pins = self
            .sessions
            .iter()
            .filter(|s| s.pinned && self.visible_session(s));
        let mut previous = None;
        while let Some(row) = pins.next() {
            if row.id == *current {
                let slot = if *direction == Named::ArrowUp {
                    PinSlot::Before(previous?)
                } else {
                    pins.next()?;
                    pins.next()
                        .map_or(PinSlot::End, |s| PinSlot::Before(s.id.clone()))
                };
                return Some(self.move_pin(row.id.clone(), slot));
            }
            previous = Some(row.id.clone());
        }
        None
    }

    fn move_pin(&mut self, id: String, slot: PinSlot) -> Task<Message> {
        let epoch = self.run_id;
        let before = match slot {
            PinSlot::Before(before) if before == id => return Task::none(),
            PinSlot::Before(before) => Some(before),
            PinSlot::End => None,
        };
        let native = self
            .find_chat(&id)
            .is_some_and(|summary| summary.source == SessionSource::Native);
        if native {
            match self.chat_connection() {
                Ok(conn) => {
                    return Task::perform(
                        async move {
                            conn.request(
                                "catalog.session.move_pin",
                                serde_json::json!({"session_id": id, "before_session_id": before}),
                            )
                            .await
                        },
                        move |result| Message::PinMoved(epoch, result),
                    );
                }
                Err(error) => self.error(error),
            }
        } else if let Some(library) = &self.library {
            match library.move_pinned(&id, before.as_deref()) {
                Ok(()) => self.refresh_sessions(),
                Err(error) => self.error(crate::tr_format!(
                    "Could not move the pin: {error:#}",
                    "无法移动置顶项：{error:#}",
                    "無法移動釘選項目：{error:#}"
                )),
            }
        }

        Task::none()
    }
}

#[cfg(test)]
mod pin_tests;
#[cfg(test)]
mod tests;
