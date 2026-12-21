use super::*;
use iced::widget::column;

impl Mercury {
    /// A plugin's own page. The webview covers the pane (webview.rs).
    pub(super) fn plugin_page_view(&self) -> Element<'_, Message> {
        let p = palette(self.dark);
        let title = self
            .plugin_page
            .as_ref()
            .map_or(tr("Plugin"), |(id, _)| id.as_str());
        let mut body = column![
            row![
                text(title).size(18).font(medium()),
                Space::new().width(Fill),
                button(text(tr("Back to plugins")).size(12))
                    .style(quiet_button)
                    .on_press(Message::Navigate(Screen::Tools))
            ]
            .align_y(Alignment::Center)
        ]
        .spacing(8)
        .padding(16)
        .height(Fill);
        if let Some(link) = self.webview.offered_link() {
            body = body.push(
                row![
                    text(tr("This page wants to open")).size(12).color(p.muted),
                    text(link.chars().take(80).collect::<String>()).size(12),
                    Space::new().width(Fill),
                    button(text(tr("Open in browser")).size(12))
                        .padding([4, 10])
                        .on_press(Message::OpenPluginLink(link.clone()))
                ]
                .spacing(6)
                .align_y(Alignment::Center),
            );
        }
        body.push(
            container(Space::new().width(Fill).height(Fill))
                .id(super::super::webview::PANE)
                .width(Fill)
                .height(Fill)
                .style(move |_| container::Style {
                    background: Some(p.background.into()),
                    ..Default::default()
                }),
        )
        .push(
            text(tr(
                "This page runs without network access or access to your chats and files.",
            ))
            .size(11)
            .color(p.muted),
        )
        .into()
    }
    pub(in super::super) fn view_window(&self, window: iced::window::Id) -> Element<'_, Message> {
        appearance::begin_text_frame();
        if self.overlays.pet == Some(window) {
            return super::super::overlays::pet_view(self);
        }
        if self.overlays.wake == Some(window) {
            return super::super::overlays::wake_view(self);
        }
        // The HUD paints its own (translucent) band over the native frost.
        if self.hud.window == Some(window) && super::super::hud::FADES {
            return self.hud_view();
        }
        let p = palette(self.dark);
        let page = if self.quick_entry.window == Some(window) {
            super::super::quick_entry::view(self)
        } else if self.hud.window == Some(window) {
            self.hud_view()
        } else {
            self.view()
        };
        container(page)
            .width(Fill)
            .height(Fill)
            .style(move |_| container::Style {
                background: Some(p.background.into()),
                ..Default::default()
            })
            .into()
    }
    pub(in super::super) fn has_local_jobs(&self) -> bool {
        !self.remote_routines() && !self.scheduled.jobs().is_empty()
    }

    pub(super) fn inbox_current(&self) -> bool {
        self.inbox_connection()
            .is_some_and(|c| self.scheduled.remote.matches(&c))
    }

    pub(super) fn routine_list(&self, dark: bool) -> Element<'_, Message> {
        if self.remote_routines() {
            let list = self.scheduled.remote.list(self.inbox_current());
            return self.page_panel_with(
                tr("Inbox"),
                None,
                None,
                None,
                list.map(|a| Message::Scheduled(scheduled::Action::Remote(a))),
            );
        }
        self.page_panel(
            tr("Routines"),
            (
                "add",
                tr("New routine"),
                self.scheduled
                    .can_create()
                    .then_some(Message::Scheduled(scheduled::Action::New)),
            ),
            self.scheduled.portal_list(dark).map(Message::Scheduled),
        )
    }

    pub(super) fn routine_stage(&self, portal: bool) -> Element<'_, Message> {
        if self.remote_routines() {
            let inbox = &self.scheduled.remote;
            let current = self.inbox_current();
            let stage = if portal {
                inbox.detail(current)
            } else {
                inbox.view(current)
            };
            return stage.map(|a| Message::Scheduled(scheduled::Action::Remote(a)));
        }
        let stage = if portal {
            self.scheduled.portal_stage(self.dark)
        } else {
            self.scheduled.view()
        };
        stage.map(Message::Scheduled)
    }

    /// In the portal shell Routines and the agents overview are rail destinations: pages, not
    /// cards floating over the chat. The view and the reveal (`floating_surface`) both ask here.
    pub(super) fn portal_page(&self) -> bool {
        self.artwork.is_some() && matches!(self.screen, Screen::Cron | Screen::Agents)
    }

    /// The floating surface on screen, if any: an overlay card, a menu or the model picker. A new
    /// one starts its reveal (motion.rs).
    pub(in super::super) fn floating_surface(&self) -> Option<String> {
        let portal_page = self.portal_page();
        let overlay = !portal_page
            && matches!(
                self.screen,
                Screen::Workspaces
                    | Screen::About
                    | Screen::CommandCenter
                    | Screen::Agents
                    | Screen::Cron
            );
        if self.models.picker {
            return Some("models".into());
        }
        if overlay {
            return Some(format!("{:?}", self.screen));
        }
        if self.layout_menu {
            return Some("layout".into());
        }
        self.statusbar.menu.map(|menu| format!("{menu:?}"))
    }
}
