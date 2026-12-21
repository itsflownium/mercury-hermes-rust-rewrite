use super::*;

impl Mercury {
    pub(super) fn cron_action(&mut self, action: CronUi) -> Task<Message> {
        let ui = &mut self.cron_ui;
        let scheduled = match action {
            CronUi::Toggle => {
                ui.open = !ui.open;
                None
            }
            CronUi::More => {
                ui.visible += 10;
                None
            }
            CronUi::Hover(id) => {
                ui.hover = id;
                None
            }
            CronUi::Peek(id) => {
                ui.menu = None;
                ui.peek = if ui.peek.as_ref() == Some(&id) {
                    None
                } else {
                    Some(id)
                };
                None
            }
            CronUi::Menu(id) => {
                ui.menu = if ui.menu.as_ref() == Some(&id) {
                    None
                } else {
                    Some(id)
                };
                None
            }
            CronUi::Trigger(id) => {
                ui.menu = None;
                Some(scheduled::Action::Trigger(id))
            }
            CronUi::Pause(id, pause) => {
                ui.menu = None;
                Some(if pause {
                    scheduled::Action::Pause(id)
                } else {
                    scheduled::Action::Resume(id)
                })
            }
            CronUi::Manage(id) => {
                ui.menu = None;
                self.screen = Screen::Cron;
                Some(scheduled::Action::Select(id))
            }
            CronUi::Delete(id) => {
                ui.menu = None;
                self.screen = Screen::Cron;
                Some(scheduled::Action::Delete(id))
            }
        };
        scheduled.map_or_else(Task::none, |action| self.update(Message::Scheduled(action)))
    }

    pub(super) fn inbox_action(&mut self, action: scheduled::RemoteAction) -> Task<Message> {
        if !self.remote_routines() {
            return Task::none();
        }
        let connection = self.inbox_connection();
        use scheduled::RemoteAction::{Chat, Located};
        let (token, id, found) = match action {
            Chat(token, id) => (token, id, None),
            Located(token, epoch, id, result) if epoch == self.run_id => (token, id, Some(result)),
            _ => {
                return self
                    .scheduled
                    .remote
                    .update(connection, action)
                    .map(|a| Message::Scheduled(scheduled::Action::Remote(a)));
            }
        };
        let Some(conn) = connection.filter(|c| self.scheduled.remote.matches(c)) else {
            return Task::none();
        };
        if self.screen != Screen::Cron || !self.scheduled.remote.chat(token, &id) {
            return Task::none();
        }
        if self.running {
            self.note(tr(
                "Stop the current response before opening another session.",
            ));
            return Task::none();
        }
        if self.draft_files.pending > 0 {
            self.note(tr(
                "Wait for the attachment to finish before opening another chat.",
            ));
            return Task::none();
        }
        let epoch = self.run_id;
        match found {
            None => {
                let request = self.scheduled.remote.start_lookup();
                return Task::perform(remote::inbox::locate(conn, id.clone()), move |result| {
                    Message::Scheduled(scheduled::Action::Remote(Located(
                        request,
                        epoch,
                        id.clone(),
                        result,
                    )))
                });
            }
            Some(Err(error)) => self.error(error),
            Some(Ok(page)) => self.open_inbox_chat(&conn, &id, &page),
        }
        Task::none()
    }

    pub(super) fn chat_mounted(&self) -> bool {
        matches!(
            self.screen,
            Screen::Chat
                | Screen::Workspaces
                | Screen::About
                | Screen::CommandCenter
                | Screen::Agents
                | Screen::Cron
        )
    }
    pub(super) fn chat_layout_key(
        &self,
    ) -> (
        Screen,
        bool,
        bool,
        Option<RightPane>,
        bool,
        bool,
        bool,
        Option<iced::window::Id>,
    ) {
        (
            self.screen,
            self.sidebar_open,
            self.flipped,
            self.right_pane,
            self.files.preview_view().is_some(),
            self.layout_menu,
            self.hud.on,
            self.hud.window,
        )
    }
    pub(super) fn hud_transcript_active(&self) -> bool {
        self.hud.on && self.hud.window.is_some()
    }
    pub(super) fn schedule_chat_scroll_restore(&mut self) -> Task<Message> {
        self.pending_scroll_restore = true;
        self.scroll_restore_epoch = self.scroll_restore_epoch.wrapping_add(1);
        let epoch = self.scroll_restore_epoch;
        Task::perform(
            async {
                tokio::task::yield_now().await;
            },
            move |_| Message::RestoreChatScroll(epoch),
        )
    }
    pub(super) fn finish_chat_scroll_restore(epoch: u64) -> Task<Message> {
        Task::perform(
            async {
                tokio::task::yield_now().await;
            },
            move |_| Message::FinishChatScrollRestore(epoch),
        )
    }
    pub(super) fn restore_chat_scroll(&mut self, epoch: u64) -> Task<Message> {
        if epoch != self.scroll_restore_epoch {
            return Task::none();
        }
        if !self.chat_mounted() {
            self.pending_scroll_restore = false;
            return Task::none();
        }
        let hud = self.hud_transcript_active();
        let scroll_id = chat_scroll::scroll_id(hud);
        if self.follow_stream {
            widget::operation::snap_to_end(scroll_id).chain(Self::finish_chat_scroll_restore(epoch))
        } else if let Some(anchor) = self.chat_anchor {
            chat_scroll::resolve_anchor(hud, anchor, self.chat_scroll)
                .map(move |offset| Message::ApplyChatScroll(epoch, hud, offset))
        } else if let Some(offset) = self.chat_scroll {
            widget::operation::scroll_to(scroll_id, offset)
                .chain(Self::finish_chat_scroll_restore(epoch))
        } else {
            self.pending_scroll_restore = false;
            Task::none()
        }
    }
    pub(super) fn update_inner(&mut self, message: Message) -> Task<Message> {
        let before_layout = self.chat_layout_key();
        let task = self.update_message(message);
        if self.screen != Screen::Provider || self.settings_view != settings::View::Vault {
            self.vault.dismiss();
        }
        if self.commands.is_open() {
            self.refresh_palette_context();
        }
        if self.chat_mounted() && self.chat_layout_key() != before_layout {
            let restore = self.schedule_chat_scroll_restore();
            return Task::batch([task, restore]);
        }
        task
    }
    pub(super) fn focus_commands(&mut self) -> Task<Message> {
        if self.commands.is_open() {
            self.commands.focus().map(Message::Commands)
        } else {
            Task::none()
        }
    }
}
