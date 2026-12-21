//! Window events and periodic work tied to the currently visible controls.
use super::*;

impl Mercury {
    pub(super) fn observe_profile(&mut self, observation: sync::Observation) {
        self.sync.observe(
            self.library.as_ref(),
            self.connections.config.mode == connections::Mode::Local,
            &mut self.notifications,
            observation,
        );
    }

    pub(super) fn flush_profile(&mut self) {
        if self.rename.is_none()
            && let Some(catalog) = self.sync.take_catalog(
                self.library.as_ref(),
                self.connections.config.mode == connections::Mode::Local,
            )
        {
            self.refresh_local_sessions(&catalog);
        }
    }

    fn status_subscriptions(&self) -> Subscription<Message> {
        let show_status = self.statusbar.preferences.visible && !self.minimized && !self.hud.on;
        let memory = if show_status && self.statusbar.shows("system-resources") {
            iced::time::every(std::time::Duration::from_secs(3))
                .map(|_| Message::Statusbar(statusbar::Action::Memory(None)))
        } else {
            Subscription::none()
        };
        let clock = if show_status
            && ((self.running && self.statusbar.shows("running-timer"))
                || self.statusbar.shows("session-timer"))
        {
            iced::time::every(std::time::Duration::from_secs(1))
                .map(|_| Message::Statusbar(statusbar::Action::Tick))
        } else {
            Subscription::none()
        };
        Subscription::batch([memory, clock])
    }

    pub(super) fn subscription(&self) -> Subscription<Message> {
        // A pin drag ends wherever the button comes up; it drops on the row under the pointer.
        let pin_drag = if self.pin_drag.is_some() {
            iced::event::listen_with(|event, _, _| {
                matches!(
                    event,
                    iced::Event::Mouse(iced::mouse::Event::ButtonReleased(
                        iced::mouse::Button::Left
                    ))
                )
                .then_some(Message::PinDrag(PinDrag::Drop))
            })
        } else {
            Subscription::none()
        };
        let tab_drag = if self.tabs.dragging.is_some() {
            iced::event::listen_with(|event, _, _| {
                matches!(
                    event,
                    iced::Event::Mouse(iced::mouse::Event::ButtonReleased(
                        iced::mouse::Button::Left
                    ))
                )
                .then_some(Message::Tab(tabs::Action::Release))
            })
        } else {
            Subscription::none()
        };
        let maintain = if self.profile_settings.saved.auto_archive {
            iced::time::every(std::time::Duration::from_secs(3600))
                .map(|_| Message::ProfileSetting(profile_settings::Action::Maintain))
        } else {
            Subscription::none()
        };
        // KDE's portal can stay stale for the whole session, so keep reading the
        // active scheme while the app follows the system appearance.
        let system_theme = if self.appearance.preferences.mode == appearance::Mode::System
            && appearance::kde_session()
        {
            iced::time::every(std::time::Duration::from_secs(5)).map(|_| Message::SystemThemePoll)
        } else {
            Subscription::none()
        };
        let preview = if self.screen == Screen::Artifacts && self.artifacts.html_preview().is_some()
        {
            iced::time::every(std::time::Duration::from_millis(500)).map(|_| Message::WebviewTick)
        } else {
            Subscription::none()
        };
        // Keep an idle goal's age current, so its dismissal appears while the window sits open.
        let goal = if self
            .chat
            .goal
            .wants_read(self.chat.session_id(), self.run_id)
        {
            iced::time::every(std::time::Duration::from_secs(60))
                .map(|_| Message::Goal(chat_view::approval_mode::goal::Action::Tick))
        } else {
            Subscription::none()
        };
        // The main window's id, for the native preview webview (window::latest can run before it opens).
        let window = iced::window::open_events().map(|id| Message::WindowId(Some(id)));
        let window = if window_frame::INTEGRATED {
            Subscription::batch([window, window_frame::subscription()])
        } else {
            window
        };
        Subscription::batch([
            self.voice.first_redraw().map(Message::Voice),
            if HANDOFF_PRIMARY.load(std::sync::atomic::Ordering::Relaxed) {
                handoff_ipc::subscription(self.library.as_ref())
                    .map(|(path, uri)| Message::Handoff(path, uri))
            } else {
                Subscription::none()
            },
            pin_drag,
            tab_drag,
            maintain,
            self.status_subscriptions(),
            preview,
            goal,
            window,
            iced::event::listen_with(notifications::focus),
            iced::event::listen_with(attachments::drop_event),
            iced::event::listen_with(paste_image_event),
            iced::event::listen_with(palette_keyboard_event),
            iced::window::close_requests().map(Message::WindowClose),
            self.quick_entry.subscription(),
            if self.voice.preferences.wake_word && !self.voice.wake_listening {
                iced::time::every(std::time::Duration::from_secs(5))
                    .map(|_| Message::Voice(voice::Action::WakeArm))
            } else {
                Subscription::none()
            },
            overlays::subscription(self),
            iced::event::listen_with(quick_entry_window_event),
            system_theme,
            iced::system::theme_changes().map(Message::SystemTheme),
            self.scheduled.subscription().map(Message::Scheduled),
            sync::subscription(
                self.library.as_ref(),
                self.connections.config.mode == connections::Mode::Local,
            )
            .map(Message::Sync),
            self.reveal.subscription().map(Message::Motion),
            self.hud
                .subscription(self.running || !self.approvals.is_empty())
                .map(Message::Hud),
            self.free_tier.subscription(self.running),
            if self.usage_stats.sharing() {
                iced::time::every(std::time::Duration::from_secs(3600))
                    .map(|_| Message::UsageStats(usage_stats::Action::Due))
            } else {
                Subscription::none()
            },
            usage_frames::subscription(self),
            if self.updates.at_startup && !self.secondary {
                iced::time::every(updates::RECHECK)
                    .map(|_| Message::Updates(updates::Action::Recheck))
            } else {
                Subscription::none()
            },
            bot_screen::subscription(self),
        ])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_timers_follow_visibility_and_running_state() {
        crate::interaction_tests::isolated_ui_test(|| {
            let (mut app, _) = Mercury::new();
            app.statusbar.preferences = statusbar::Preferences::default();
            app.minimized = false;
            app.running = false;
            assert_eq!(app.status_subscriptions().units(), 0);
            app.statusbar.preferences.hidden.remove("running-timer");
            assert_eq!(app.status_subscriptions().units(), 0);
            app.running = true;
            assert_eq!(app.status_subscriptions().units(), 1);
            app.statusbar.preferences.hidden.remove("system-resources");
            app.statusbar.preferences.hidden.remove("session-timer");
            app.running = false;
            assert_eq!(app.status_subscriptions().units(), 2);
            app.minimized = true;
            assert_eq!(app.status_subscriptions().units(), 0);
            app.minimized = false;
            app.hud.on = true;
            assert_eq!(app.status_subscriptions().units(), 0);
            app.hud.on = false;
            app.statusbar.preferences.visible = false;
            assert_eq!(app.status_subscriptions().units(), 0);
        });
    }
}
