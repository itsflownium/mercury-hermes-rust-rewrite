use super::*;

impl Mercury {
    pub(super) fn palette_context(&self) -> commands::Context {
        commands::Context {
            can_attach: self.can_attach_file(),
            running: self.running,
            composer_has_text: !self.composer.text().trim().is_empty(),
            queued: self
                .chat
                .pending_queue
                .iter()
                .any(|entry| entry.status == "parked"),
            terminal_visible: self.right_pane == Some(RightPane::Terminal),
        }
    }
    pub(super) fn refresh_palette_context(&mut self) {
        let context = self.palette_context();
        self.commands.set_context(context);
        self.commands
            .set_bindings(self.shortcuts.palette_bindings());
    }
    pub(super) fn palette_command(&mut self, command: commands::Command) -> Task<Message> {
        use commands::Command;
        match command {
            Command::NewSession => self.update(Message::NewChat),
            Command::Settings => self.update(Message::Navigate(Screen::Provider)),
            Command::Capabilities => self.update(Message::Navigate(Screen::Tools)),
            Command::Artifacts => self.update(Message::Navigate(Screen::Artifacts)),
            Command::Navigate(screen) => self.update(Message::Navigate(screen)),
            Command::OpenFolder => self.open_folder_as_project(),
            Command::AttachFile => widget::operation::focus(COMPOSER_ID)
                .chain(self.attachment_action(attachments::Action::Choose)),
            Command::Models => self.update(Message::SettingsView(settings::View::Models)),
            Command::Accounts => self.update(Message::SettingsView(settings::View::Accounts)),
            Command::About => self.update(Message::Navigate(Screen::About)),
            Command::ToggleSidebar => self.update(Message::ToggleSidebar),
            Command::ToggleStatusbar => {
                self.update(Message::Statusbar(statusbar::Action::ToggleVisible))
            }
            Command::ToggleHud => self.update(Message::Hud(hud::Action::Toggle)),
            Command::TogglePet => self.update(Message::Overlay(overlays::Action::TogglePet)),
            Command::FlipPanes => self.update(Message::FlipPanes),
            Command::Files => self.update(Message::Navigate(Screen::Files)),
            Command::Review => self.update(Message::Navigate(Screen::Git)),
            Command::Terminal => self.update(Message::Navigate(Screen::Terminal)),
            Command::NewTerminal => {
                self.screen = Screen::Chat;
                self.right_pane = Some(RightPane::Terminal);
                self.sync_terminal_context();
                self.terminal
                    .update(terminal::Action::New)
                    .map(Message::Terminal)
            }
            Command::Stop => self.update(Message::Stop),
            Command::QueueCurrent => self.update(Message::Submit(chat_view::Delivery::Queue)),
            Command::ResumeQueue => self.update(Message::QueueResume),
            Command::Shortcuts => self.update(Message::SettingsView(settings::View::Shortcuts)),
            Command::Welcome => {
                self.onboarding.open = true;
                Task::none()
            }
        }
    }
}
