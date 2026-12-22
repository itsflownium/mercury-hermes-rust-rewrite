//! Native projection of the official desktop shell (apps/desktop/src).
//! Palette: shared/src/theme-presets.ts; geometry: shell/titlebar.ts and styles.css.
use super::chat_scroll::Direction;
use super::*;
use crate::appearance::text;
use crate::i18n::tr;
use iced::{
    Alignment, Background, Border, Color, Fill, Font, Length, Padding,
    widget::{
        Space, button, column, container, mouse_area, responsive, row, rule, scrollable, stack,
        text_input, tooltip,
    },
};
use mercury_engine::Status;

mod visuals;
use visuals::hex;
pub(super) use visuals::{Palette, icon, palette, theme_for};
pub(super) mod code_blocks;
mod composer_pages;
mod gateway_controls;
pub(super) use gateway_controls::gateway_controls;
mod navigation;
mod page_controls;
mod windows;
use page_controls::{
    SIDEBAR_WIDTH, hairline, icon_button, keycap, page_stage, page_title, section_label,
    shortcut_tooltip, spaced, tab_dot,
};
pub(super) use page_controls::{medium, menu_action, panel, session_tab_menu, short, tool_label};
mod styles;
use styles::{
    bar_button, bar_item, field_input, nav_button, outline_button, primary_button, search_input,
    send_button,
};
pub(super) use styles::{cached_svg, quiet_button, static_image};
mod bindings;
use bindings::{composer_binding, composer_placeholder};
#[cfg(test)]
use bindings::{composer_enter, composer_press};
mod controls;
#[cfg(test)]
mod keyboard_tests;
use controls::user_bubble;
mod chat_surface;
mod composer_dock;
mod layout;
mod sidebar_lists;
mod status_menu;
mod status_metrics;

mod remote_inbox;

fn agent_pty_session_id(
    turn: &mercury_engine::Turn,
    tool_id: &str,
    name: &str,
    result: &str,
) -> Option<String> {
    if name != "terminal" {
        return None;
    }
    let requested_pty = turn.entries.iter().any(|entry| {
        let mercury_engine::Entry::Assistant { calls, .. } = entry else {
            return false;
        };
        calls.iter().any(|call| {
            if call.id != tool_id || call.name != "terminal" {
                return false;
            }
            serde_json::from_str::<serde_json::Value>(&call.arguments)
                .is_ok_and(|args| args["background"] == true && args["pty"] == true)
        })
    });
    if !requested_pty {
        return None;
    }
    let id = serde_json::from_str::<serde_json::Value>(result)
        .ok()?
        .get("session_id")?
        .as_str()?
        .to_owned();
    mercury_engine::herdr::valid_id(&id).then_some(id)
}

pub(super) fn tool_failed(name: &str, result: &str) -> bool {
    serde_json::from_str::<serde_json::Value>(result).is_ok_and(|value| {
        value.get("error").is_some()
            // MCP names come from the client, and `isError` belongs to its result
            // envelope. A native tool's arbitrary JSON is not an MCP status.
            || (name.starts_with("mcp_") && name.contains("__")
                && value["content"].is_array() && value["isError"] == true)
    })
}

#[cfg(test)]
mod agent_pty_tests;

impl Mercury {
    pub(super) fn view(&self) -> Element<'_, Message> {
        let p = palette(self.dark);
        let portal_page = self.portal_page();
        // Agents is a list→detail page: in the portal its roster rides the frame's leading panel.
        let portal_list_page =
            self.artwork.is_some() && matches!(self.screen, Screen::Profiles | Screen::Cron);
        let overlay = !portal_page
            && matches!(
                self.screen,
                Screen::Provider
                    | Screen::Import
                    | Screen::Workspaces
                    | Screen::About
                    | Screen::CommandCenter
                    | Screen::Agents
                    | Screen::Cron
            );
        let body = self.screen_body(portal_page, portal_list_page);
        let body = if self.backdrop
            && let Some(handle) = &self.backdrop_image
        {
            let background = widget::image(handle.clone())
                .width(Fill)
                .height(Fill)
                .content_fit(iced::ContentFit::Cover)
                .opacity(0.025_f32);
            stack![background, body].width(Fill).height(Fill).into()
        } else {
            body
        };
        let portal = self.artwork.is_some();
        let dark = self.dark;
        // The portal frame paints the stage veil under this column (portal_shell.rs).
        // In the portal shell only the chat stage has a chat bar; a page brings its own header.
        let chat_stage = matches!(
            self.screen,
            Screen::Chat | Screen::Files | Screen::Git | Screen::Terminal
        );
        let chat: Element<'_, Message> = if portal && !overlay && !chat_stage {
            body
        } else {
            container(
                column![
                    if portal {
                        self.portal_header()
                    } else {
                        self.header(overlay)
                    },
                    body
                ]
                .width(Fill)
                .height(Fill),
            )
            .into()
        };
        let main: Element<'_, Message> = if let Some(preview) = self.files.preview_view() {
            row![
                container(chat).width(iced::Length::FillPortion(1)),
                hairline(p),
                container(preview.map(Message::Files)).width(iced::Length::FillPortion(1))
            ]
            .height(Fill)
            .into()
        } else {
            chat
        };
        // Settings is a page in the redesign: its nav panel and column replace the chat columns.
        let settings_page = matches!(self.screen, Screen::Provider | Screen::Import);
        let mut panes = row![].height(Fill);
        if portal {
            let stage = if !settings_page {
                main
            } else if self.screen == Screen::Import {
                settings::imports(self)
            } else {
                settings::provider(self)
            };
            // A list→detail page carries its list in the frame's leading panel, as Chats does.
            let page_panel = match self.screen {
                Screen::Cron => Some(self.routine_list(dark)),
                Screen::Profiles => Some(self.page_panel(
                    tr("Agents"),
                    (
                        "add",
                        tr("New agent"),
                        Some(Message::Profile(super::profiles::Action::New)),
                    ),
                    super::profiles::portal_list(self),
                )),
                Screen::Artifacts => Some(self.page_panel_with(
                    tr("Library"),
                    Some(self.artifacts.portal_summary()),
                    Some(super::artifacts::Artifacts::portal_search(dark).map(Message::Artifacts)),
                    None,
                    self.artifacts.portal_panel(dark).map(Message::Artifacts),
                )),
                _ => None,
            };
            panes = panes.push(self.portal_frame(
                stage,
                chat_stage || (overlay && !settings_page),
                page_panel,
            ));
        } else if settings_page {
            panes = panes.push(if self.screen == Screen::Import {
                settings::imports(self)
            } else {
                settings::provider(self)
            });
        } else {
            if !self.flipped && self.sidebar_open {
                panes = panes.push(self.sidebar()).push(hairline(p));
            }
            if self.flipped
                && let Some(pane) = self.right_pane
            {
                panes = panes.push(self.right_sidebar(pane)).push(hairline(p));
            }
            panes = panes.push(main);
            if !self.flipped
                && let Some(pane) = self.right_pane
            {
                panes = panes.push(hairline(p)).push(self.right_sidebar(pane));
            }
            if self.flipped && self.sidebar_open {
                panes = panes.push(hairline(p)).push(self.sidebar());
            }
        }
        // Above the panes of every screen, so a window that opens on a settings page shows it too.
        let mut parts: Vec<Element<'_, Message>> = self
            .recovery_notice
            .as_deref()
            .map(|notice| self.recovery_notice_view(notice))
            .into_iter()
            .collect();
        parts.push(panes.into());
        if !portal {
            parts.push(self.statusbar());
        }
        let base = container(iced::widget::Column::with_children(parts))
            .width(Fill)
            .height(Fill)
            .style(move |_| container::Style {
                background: (!portal).then(|| p.background.into()),
                text_color: Some(p.foreground),
                ..Default::default()
            });
        let mut layers = stack![];
        if portal && let Some(artwork) = self.artwork {
            layers = layers.push(shell_art::layer(shell_art::for_mode(artwork, dark), dark));
        }
        let mut layers = layers.push(base);
        layers = self.layout_overlay(layers, overlay && !settings_page, p);
        if !overlay && let Some(menu) = self.statusbar.menu {
            layers = layers.push(
                mouse_area(
                    container(
                        self.reveal
                            .surface(self.statusbar_popup(menu), p.background, 6.0),
                    )
                    .width(Fill)
                    .height(Fill)
                    .align_right(Fill)
                    .align_bottom(Fill)
                    .padding(Padding {
                        top: 0.0,
                        right: 6.0,
                        bottom: 22.0 - self.reveal.rise(),
                        left: 6.0,
                    }),
                )
                .on_press(Message::Statusbar(statusbar::Action::Close)),
            );
        }
        if self.onboarding.open {
            layers = layers.push(onboarding::view(self));
        }
        if self.commands.is_open() {
            layers = layers.push(self.commands.view(self.dark, portal).map(Message::Commands));
        }
        if self.models.picker {
            let scrim = self.reveal.scrim(0.22);
            layers = layers
                .push(
                    container(Space::new().width(Fill).height(Fill)).style(move |_| {
                        container::Style {
                            background: Some(
                                Color {
                                    a: scrim,
                                    ..Color::BLACK
                                }
                                .into(),
                            ),
                            ..Default::default()
                        }
                    }),
                )
                .push(
                    container(self.reveal.surface(models::picker(self), p.background, 8.0))
                        .width(Fill)
                        .height(Fill)
                        .center_x(Fill)
                        .center_y(Fill)
                        .padding(Padding {
                            top: 24.0 + 2.0 * self.reveal.rise(),
                            right: 24.0,
                            bottom: 24.0,
                            left: 24.0,
                        }),
                );
        }
        if let Some(anchor) = self.reasoning.anchor
            && self.screen == Screen::Chat
        {
            layers = layers.push(reasoning::overlay(self, anchor, false));
        }
        if portal
            && let Some(tray) = {
                let (left, bottom) = Self::tray_anchor();
                super::tray::popover(self, left, bottom)
            }
        {
            layers = layers.push(tray);
        }
        if let Some(dialog) = super::usage_stats::dialog(self) {
            layers = layers.push(dialog);
        }
        if let Some(pane) = super::bot_screen::pane(self) {
            layers = layers.push(pane);
        }
        // The Library's full-window image view covers the whole window, rails included.
        if portal
            && self.screen == Screen::Artifacts
            && let Some(lightbox) = self.artifacts.portal_lightbox()
        {
            layers = layers.push(lightbox.map(Message::Artifacts));
        }
        if self.tls_prompt.is_some() {
            layers = layers.push(super::tls_prompt::view(self));
        }
        if super::window_frame::INTEGRATED {
            layers = layers.push(self.window_frame.layer(self.dark, portal));
        }
        layers.width(Fill).height(Fill).into()
    }

    /// Sidebar › Cron jobs (app/chat/sidebar/cron-jobs-section.tsx): soonest
    /// first, a state dot and countdown per job, Run now / Manage on hover, the
    /// full menu on right-click, and a peek at the last five runs.
    pub(super) fn cron_section(&self) -> Element<'_, Message> {
        let p = palette(self.dark);
        let ui_state = &self.cron_ui;
        let now = chrono::Utc::now();
        let next = |j: &mercury_engine::cron::Job| {
            j.next_run_at
                .as_deref()
                .and_then(|t| chrono::DateTime::parse_from_rfc3339(t).ok())
                .map(|t| t.with_timezone(&chrono::Utc))
        };
        let mut jobs: Vec<&mercury_engine::cron::Job> = self.scheduled.jobs().iter().collect();
        jobs.sort_by(|a, b| match (next(a), next(b)) {
            (Some(x), Some(y)) if x != y => x.cmp(&y),
            (None, Some(_)) => std::cmp::Ordering::Greater,
            (Some(_), None) => std::cmp::Ordering::Less,
            _ => a.title().cmp(b.title()),
        });
        let header = button(
            row![
                text(spaced(tr("CRON JOBS")))
                    .size(10)
                    .font(medium())
                    .color(p.accent),
                text(jobs.len().to_string()).size(10).color(p.muted),
                icon(
                    if ui_state.open {
                        "chevron-down"
                    } else {
                        "chevron-right"
                    },
                    10,
                    p.muted
                )
            ]
            .spacing(6)
            .align_y(Alignment::Center),
        )
        .padding([6, 4])
        .style(button::text)
        .on_press(Message::Cron(CronUi::Toggle));
        let mut col = column![header].spacing(1);
        if !ui_state.open {
            return col.into();
        }
        let relative = |secs: i64| {
            let a = secs.abs();
            if a < 60 {
                "now".to_owned()
            } else if a < 3600 {
                format!("{}m", a / 60)
            } else if a < 86_400 {
                format!("{}h", a / 3600)
            } else {
                format!("{}d", a / 86_400)
            }
        };
        for job in jobs.iter().take(ui_state.visible) {
            let id = job.id.clone();
            let running = self.scheduled.running_for(&id);
            let paused = job.state == "paused" || !job.enabled;
            let failed = job
                .last_status
                .as_deref()
                .is_some_and(|s| matches!(s, "error" | "failed"))
                || job.state == "error";
            let (dot, meta) = if let Some(secs) = running {
                (
                    p.accent,
                    crate::tr_format!(
                        "Running · {}",
                        "运行中 · {}",
                        "執行中 · {}",
                        if secs >= 60 {
                            format!("{}m", secs / 60)
                        } else {
                            format!("{secs}s")
                        }
                    ),
                )
            } else if job.state == "completed" {
                (p.muted, tr("Completed").into())
            } else if paused {
                (Color::from_rgb8(0xc2, 0x7c, 0x0e), tr("Paused").into())
            } else if failed {
                (Color::from_rgb8(0xd1, 0x43, 0x43), tr("Failed").into())
            } else if let Some(t) = next(job) {
                let d = (t - now).num_seconds();
                if d < -60 {
                    (
                        Color::from_rgb8(0xd1, 0x43, 0x43),
                        crate::tr_format!("Overdue {}", "已逾期 {}", "已逾期 {}", relative(d)),
                    )
                } else {
                    (
                        Color::from_rgb8(0x1f, 0x8a, 0x65),
                        crate::tr_format!("in {}", "{} 后", "{} 後", relative(d)),
                    )
                }
            } else {
                (p.muted, "—".into())
            };
            let hovered = ui_state.hover.as_deref() == Some(id.as_str());
            let peeking = ui_state.peek.as_deref() == Some(id.as_str());
            let trailing: Element<'_, Message> = if job.import_review_pending() {
                button(text(tr("Review")).size(11))
                    .padding(3)
                    .style(quiet_button)
                    .on_press(Message::Cron(CronUi::Manage(id.clone())))
                    .into()
            } else if hovered {
                row![
                    tooltip(
                        button(icon("zap", 11, p.muted))
                            .padding(3)
                            .style(quiet_button)
                            .on_press_maybe(
                                running
                                    .is_none()
                                    .then(|| Message::Cron(CronUi::Trigger(id.clone())))
                            ),
                        text(tr("Trigger now")).size(11),
                        tooltip::Position::Top
                    ),
                    tooltip(
                        button(icon("watch", 11, p.muted))
                            .padding(3)
                            .style(quiet_button)
                            .on_press(Message::Cron(CronUi::Manage(id.clone()))),
                        text(tr("Manage")).size(11),
                        tooltip::Position::Top
                    )
                ]
                .spacing(1)
                .into()
            } else {
                text(meta).size(10).color(p.muted).into()
            };
            let dot_size = if running.is_some() { 7.0 } else { 5.0 };
            let body = button(
                row![
                    container(Space::new().width(dot_size).height(dot_size))
                        .style(move |_| panel(dot, 4.0, None)),
                    text(short(job.title(), 22)).size(13).width(Fill),
                    icon(
                        if peeking {
                            "chevron-down"
                        } else {
                            "chevron-right"
                        },
                        10,
                        if hovered || peeking {
                            p.muted
                        } else {
                            Color::TRANSPARENT
                        }
                    )
                ]
                .spacing(8)
                .align_y(Alignment::Center),
            )
            .padding([4, 6])
            .width(Fill)
            .style(button::text)
            .on_press(Message::Cron(CronUi::Peek(id.clone())));
            let line = row![body, trailing]
                .spacing(4)
                .align_y(Alignment::Center)
                .height(27);
            col = col.push(
                mouse_area(container(line).style(move |_| {
                    panel(
                        if hovered {
                            p.ink(0.05)
                        } else {
                            Color::TRANSPARENT
                        },
                        5.0,
                        None,
                    )
                }))
                .on_enter(Message::Cron(CronUi::Hover(Some(id.clone()))))
                .on_exit(Message::Cron(CronUi::Hover(None)))
                .on_right_press(Message::Cron(CronUi::Menu(id.clone()))),
            );
            if ui_state.menu.as_deref() == Some(id.as_str()) {
                let mut menu = column![].spacing(1);
                if !job.import_review_pending() {
                    menu = menu
                        .push(menu_action(
                            "zap",
                            tr("Trigger now"),
                            Message::Cron(CronUi::Trigger(id.clone())),
                            p,
                        ))
                        .push(menu_action(
                            if paused { "play" } else { "debug-pause" },
                            if paused { tr("Resume") } else { tr("Pause") },
                            Message::Cron(CronUi::Pause(id.clone(), !paused)),
                            p,
                        ));
                }
                menu = menu
                    .push(menu_action(
                        "watch",
                        tr("Manage"),
                        Message::Cron(CronUi::Manage(id.clone())),
                        p,
                    ))
                    .push(menu_action(
                        "trash",
                        tr("Delete"),
                        Message::Cron(CronUi::Delete(id.clone())),
                        p,
                    ));
                col = col.push(
                    container(menu)
                        .padding(5)
                        .width(Fill)
                        .style(move |_| panel(p.background, 5.0, Some(p.border))),
                );
            }
            if peeking {
                let runs = self.scheduled.recent_runs(&id, 5);
                let mut peek = column![].spacing(1).padding(Padding {
                    top: 0.0,
                    right: 0.0,
                    bottom: 4.0,
                    left: 22.0,
                });
                if runs.is_empty() {
                    peek = peek.push(text(tr("No runs yet")).size(11).color(p.muted));
                }
                for (_, at) in runs {
                    let when = chrono::DateTime::parse_from_rfc3339(&at)
                        .map(|t| {
                            t.with_timezone(&chrono::Local)
                                .format(tr("%a %b %-d, %H:%M"))
                                .to_string()
                        })
                        .unwrap_or(at);
                    peek = peek.push(
                        button(text(when).size(11).color(p.muted))
                            .padding([2, 6])
                            .width(Fill)
                            .style(quiet_button)
                            .on_press(Message::OpenRoutineChat(id.clone())),
                    );
                }
                col = col.push(peek);
            }
        }
        if jobs.len() > ui_state.visible {
            col = col.push(
                button(
                    text(crate::tr_format!(
                        "Show {} more",
                        "再显示 {} 项",
                        "再顯示 {} 項",
                        (jobs.len() - ui_state.visible).min(10)
                    ))
                    .size(11)
                    .color(p.muted),
                )
                .padding([3, 6])
                .style(button::text)
                .on_press(Message::Cron(CronUi::More)),
            );
        }
        container(col)
            .padding(Padding {
                top: 10.0,
                right: 0.0,
                bottom: 6.0,
                left: 0.0,
            })
            .into()
    }

    fn sidebar(&self) -> Element<'_, Message> {
        let p = palette(self.dark);
        let top = row![
            Space::new().width(75),
            icon_button(
                "layout-sidebar-left",
                tr("Hide sidebar"),
                Message::ToggleSidebar,
                p
            ),
            Space::new().width(Fill)
        ]
        .height(34)
        .align_y(Alignment::Center);
        let mut new_label = row![
            icon("robot", 16, p.muted),
            text(tr("New session")).size(13),
            Space::new().width(Fill),
        ]
        .spacing(8)
        .align_y(Alignment::Center);
        if let Some(shortcut) = self.shortcuts.shortcut_label(shortcuts::Action::NewSession) {
            new_label = new_label.push(keycap(shortcut, p));
        }
        let mut new_session = button(new_label)
            .height(28)
            .padding([0, 8])
            .width(Fill)
            .style(quiet_button);
        if !self.running {
            new_session = new_session.on_press(Message::NewChat);
        }
        let nav = column![
            new_session,
            self.nav("symbol-misc", tr("Capabilities"), Screen::Tools),
            self.nav("comment", tr("Messaging"), Screen::Messaging),
            self.nav("files", tr("Artifacts"), Screen::Artifacts),
            self.nav("watch", tr("Routines"), Screen::Cron),
            self.nav("plug", tr("Webhooks"), Screen::Webhooks),
            self.nav("account", tr("Profiles"), Screen::Profiles),
            self.nav("sparkle", tr("Star map"), Screen::Starmap),
        ]
        .spacing(1);
        let search = row![
            icon("search", 14, p.muted),
            text_input(tr("Search sessions…"), &self.search)
                .id("mercury-session-search")
                .on_input(Message::Search)
                .size(13)
                .padding([5, 0])
                .style(search_input)
        ]
        .spacing(7)
        .align_y(Alignment::Center);
        let (pinned, chats) = self.sidebar_chats(p);
        let count = format!(
            "{}",
            self.sessions
                .iter()
                .filter(|s| !s.pinned && self.visible_session(s))
                .count()
        );
        let projects_label = if self.chat.is_remote() {
            tr("Gateway scopes")
        } else {
            tr("New project")
        };
        let sessions_header = row![
            section_label(
                if self.search.is_empty() {
                    tr("SESSIONS")
                } else {
                    tr("RESULTS")
                },
                Some(count),
                p
            ),
            Space::new().width(Fill),
            icon_button(
                "add",
                projects_label,
                Message::Navigate(Screen::Workspaces),
                p
            ),
            icon_button(
                "list-filter",
                tr("Session filters"),
                Message::ToggleSessionFilter,
                p
            )
        ]
        .align_y(Alignment::Center);
        let rail = row![
            button(icon("home", 14, p.foreground))
                .on_press(
                    if self.connections.config.mode == super::connections::Mode::Local {
                        Message::SelectWorkspace(None)
                    } else {
                        Message::GatewayScope(None)
                    }
                )
                .padding(4)
                .style(move |theme, status| nav_button(theme, status, true)),
            Space::new().width(Fill),
            icon_button(
                "add",
                projects_label,
                Message::Navigate(Screen::Workspaces),
                p
            ),
            icon_button(
                "cloud",
                tr("Gateways"),
                Message::SettingsView(settings::View::Gateways),
                p
            ),
            icon_button(
                "ellipsis",
                tr("Import sessions"),
                Message::Navigate(Screen::Import),
                p
            ),
            icon_button(
                "plug",
                tr("Backend"),
                Message::Statusbar(statusbar::Action::Backend),
                p
            ),
        ]
        .spacing(2)
        .align_y(Alignment::Center)
        .height(29);
        let roster = self.bots.roster;
        let tabs = self.sidebar_tabs(p, roster);
        if roster {
            let body = column![
                top,
                tabs,
                bots::sidebar(self),
                container(rail).padding([2, 12])
            ];
            return container(body)
                .width(SIDEBAR_WIDTH)
                .height(Fill)
                .style(move |_| panel(p.sidebar, 0.0, None))
                .into();
        }
        let no_sessions = self.connections.config.mode == connections::Mode::Local
            && !self.has_archived_sessions
            && self.search.is_empty()
            && self.archive_filter == ArchiveFilter::Active
            && self.sessions.iter().all(|s| !self.visible_session(s));
        let mut body = column![
            top,
            tabs,
            container(nav).padding(Padding {
                top: 4.0,
                right: 10.0,
                bottom: 8.0,
                left: 10.0
            })
        ];
        if self.has_other_machines() {
            body = body.push(container(self.machine_toggle()).padding([0, 10]));
        }
        if self.show_machine_chats() {
            body = body.push(scrollable(self.machine_chats()).height(Fill));
        } else if no_sessions {
            body = body.push(
                container(
                    column![
                        icon("root-folder", 20, p.ink(0.36)),
                        text(tr("No sessions yet")).size(12).color(p.ink(0.54)),
                        button(
                            row![
                                icon("add", 12, p.muted),
                                text(tr("New project")).size(12).color(p.muted)
                            ]
                            .spacing(5)
                            .align_y(Alignment::Center)
                        )
                        .on_press(Message::Navigate(Screen::Workspaces))
                        .padding([6, 9])
                        .style(quiet_button),
                    ]
                    .spacing(8)
                    .align_x(Alignment::Center),
                )
                .center_x(Fill)
                .center_y(Fill)
                .height(Fill),
            );
        } else {
            body = body
                .push(container(search).padding([6, 18]))
                .push(container(pinned).padding([4, 10]))
                .push(Space::new().height(8))
                .push(container(sessions_header).padding([0, 10]));
            if self.session_filter_menu {
                let current = self.archive_filter;
                let show = |name: &'static str, label: &'static str, filter: ArchiveFilter| {
                    menu_action(
                        if current == filter { "check" } else { name },
                        label,
                        Message::ArchiveFilter(filter),
                        p,
                    )
                };
                let mut menu = column![
                    container(text(tr("Show")).size(11).color(p.muted)).padding([4, 8]),
                    show(
                        "circle-filled",
                        tr("Active sessions"),
                        ArchiveFilter::Active
                    ),
                    show("archive", tr("Archived sessions"), ArchiveFilter::Archived),
                    show("list-unordered", tr("All sessions"), ArchiveFilter::All),
                    container(text(tr("Order by")).size(11).color(p.muted)).padding([4, 8]),
                ]
                .spacing(1);
                for order in session_order::SessionOrder::ALL {
                    let icon = if order == self.session_order {
                        "check"
                    } else {
                        order.icon()
                    };
                    menu = menu.push(menu_action(
                        icon,
                        order.label(),
                        Message::SessionOrder(order),
                        p,
                    ));
                }
                body = body.push(container(menu).padding([3, 10]));
            }
            // Cron jobs sit at the bottom of the list, as in the redesign; hidden while searching.
            let chats = if self.search.trim().is_empty() && self.has_local_jobs() {
                chats.push(self.cron_section())
            } else {
                chats
            };
            body = body.push(scrollable(container(chats).padding([0, 10])).height(Fill));
        }
        container(body.push(container(rail).padding([2, 12])))
            .width(SIDEBAR_WIDTH)
            .height(Fill)
            .style(move |_| panel(p.sidebar, 0.0, None))
            .into()
    }

    pub(super) fn statusbar(&self) -> Element<'_, Message> {
        let p = palette(self.dark);
        if !self.statusbar.preferences.visible {
            return Space::new().height(0).width(Fill).into();
        }
        let sb = &self.statusbar;
        let backend_ready = self.library.is_some() && self.chat.ready;
        // Left: command center, backend health, workspace, agents, scheduled jobs.
        let command = tooltip(
            button(
                container(icon("terminal", 12, p.muted))
                    .center_x(Fill)
                    .center_y(Fill),
            )
            .on_press(Message::Navigate(Screen::CommandCenter))
            .padding(0)
            .width(28)
            .height(20)
            .style(move |t, s| bar_button(t, s, self.screen == Screen::CommandCenter)),
            text(tr("Open Command Center")).size(11),
            tooltip::Position::Top,
        );
        let mut left = row![command]
            .spacing(2)
            .height(20)
            .align_y(Alignment::Center);
        if sb.shows("gateway-health") {
            left = left.push(bar_item(
                if backend_ready { "pulse" } else { "warning" },
                if backend_ready {
                    tr("Backend ready")
                } else {
                    tr("Backend unavailable")
                }
                .into(),
                tr("Backend"),
                Message::Statusbar(statusbar::Action::Backend),
                false,
                p,
            ));
        }
        if sb.shows("workspace-cwd")
            && let Some((label, cwd)) = self.statusbar_workspace()
        {
            left = left.push(bar_item(
                "folder-opened",
                label,
                &cwd,
                Message::Navigate(Screen::Workspaces),
                false,
                p,
            ));
        }
        if sb.shows("agents") {
            left = left.push(bar_item(
                "robot",
                tr("Agents").into(),
                tr("Open agents"),
                Message::Navigate(Screen::Agents),
                self.screen == Screen::Agents,
                p,
            ));
        }
        if sb.shows("cron") {
            left = left.push(bar_item(
                "watch",
                tr("Scheduled").into(),
                tr("Scheduled jobs"),
                Message::Navigate(Screen::Cron),
                self.screen == Screen::Cron,
                p,
            ));
        }
        let right = self.status_metrics(p);
        let bar = container(
            row![left, Space::new().width(Fill), right]
                .height(20)
                .align_y(Alignment::Center),
        )
        .height(20)
        .padding([0, 4])
        .width(Fill)
        .style(move |_| {
            if self.artwork.is_some() {
                container::Style::default()
            } else {
                panel(p.sidebar, 0.0, None)
            }
        });
        mouse_area(bar)
            .on_right_press(Message::Statusbar(statusbar::Action::Customize))
            .into()
    }
    fn statusbar_popup(&self, menu: statusbar::Menu) -> Element<'_, Message> {
        let p = palette(self.dark);
        let content = match menu {
            statusbar::Menu::Backend => self.status_backend_items(p),
            statusbar::Menu::Approval => self.status_approval_items(p),
            statusbar::Menu::Context => self.status_context_items(p),
            statusbar::Menu::Resources => self.status_resources_items(p),
            statusbar::Menu::Customize => self.status_customize_items(p),
        };
        let width = if menu == statusbar::Menu::Customize {
            208
        } else {
            288
        };
        container(content)
            .padding(4)
            .width(width)
            .style(move |_| panel(p.card, 6.0, Some(p.border)))
            .into()
    }

    fn transcript(&self, hud: bool) -> Element<'_, Message> {
        let portal = self.artwork.is_some();
        let p = palette(self.dark);
        let imported = self
            .current
            .as_ref()
            .is_some_and(|s| matches!(s.source, mercury_library::SessionSource::Upstream { .. }));
        let tool_key = super::tool_summary::local_key(self, imported);
        let mut messages = column![].spacing(18).padding([20, 24]);
        if imported {
            messages = messages.push(text(tr("Imported session · Historical tool records do not establish approval in this app.")).size(11).color(p.muted));
        }
        let visible_turns = self.visible_turns();
        if visible_turns.start > 0 {
            messages =
                messages.push(self.history_button(Direction::Earlier, tr("Show earlier messages")));
        }
        let mut settings =
            markdown::Settings::with_text_size(appearance::chat_size(13.0), theme_for(self.dark));
        settings.style.font = appearance::font();
        settings.style.inline_code_font = Font::with_name("JetBrains Mono");
        settings.style.code_block_font = Font::with_name("JetBrains Mono");
        for turn_index in visible_turns.clone() {
            let turn = &self.history.turns[turn_index];
            let mut turn_block = column![].spacing(18).width(Fill);
            let (visible, speaker) = super::group_prompt(&turn.prompt);
            if !visible.is_empty() || !turn.attachments.is_empty() {
                let mut user_content = column![
                    text(visible)
                        .size(appearance::chat_size(13.0))
                        .line_height(1.4)
                ]
                .spacing(3);
                for file in &turn.attachments {
                    user_content = user_content.push(text(&file.name).size(12).color(p.muted));
                }
                let user = user_bubble(user_content.into(), portal, p);
                let mut user_block =
                    column![mouse_area(user).on_right_press(Message::MessageMenu(
                        self.run_id,
                        turn_index,
                        usize::MAX
                    ))]
                    .spacing(4);
                if self.message_menu == Some((self.run_id, turn_index, usize::MAX)) {
                    let mut menu = column![];
                    if !visible.is_empty() {
                        menu = menu.push(menu_action(
                            "copy",
                            tr("Copy"),
                            Message::Copy(visible.to_owned()),
                            p,
                        ));
                    }
                    menu = menu.push(menu_action(
                        "arrow-up",
                        tr("Resend"),
                        Message::Resend(self.run_id, turn_index),
                        p,
                    ));
                    user_block = user_block.push(
                        container(menu)
                            .padding(5)
                            .width(Fill)
                            .style(move |_| panel(p.background, 5.0, Some(p.border))),
                    );
                }
                turn_block = turn_block.push(user_block);
            }
            if let Some(name) = speaker {
                turn_block = turn_block.push(
                    row![
                        icon("hubot", 12, p.accent),
                        text(name).size(12).font(medium()).color(p.accent)
                    ]
                    .spacing(6)
                    .align_y(Alignment::Center),
                );
            }
            let mut run_open = false;
            for (entry_index, entry) in turn.entries.iter().enumerate() {
                match entry {
                    Entry::User { text: body } => {
                        turn_block = turn_block.push(user_bubble(
                            text(body)
                                .size(appearance::chat_size(13.0))
                                .line_height(1.4)
                                .into(),
                            portal,
                            p,
                        ));
                    }
                    Entry::Assistant {
                        text: body, calls, ..
                    } => {
                        let mut assistant = column![].spacing(12);
                        if let Some(thinking) = self
                            .chat
                            .thinking
                            .get(&(turn_index, entry_index))
                            .filter(|thinking| !thinking.trim().is_empty())
                        {
                            let open = self.thinking_open.contains(&(turn_index, entry_index));
                            assistant = assistant.push(
                                button(
                                    row![
                                        icon("brain", 12, p.muted),
                                        text(if open {
                                            tr("Hide thinking")
                                        } else {
                                            tr("Thinking")
                                        })
                                        .size(11)
                                        .color(p.muted),
                                        icon(
                                            if open { "chevron-up" } else { "chevron-down" },
                                            10,
                                            p.muted
                                        )
                                    ]
                                    .spacing(5)
                                    .align_y(Alignment::Center),
                                )
                                .padding([2, 0])
                                .style(quiet_button)
                                .on_press(Message::ToggleThinking(turn_index, entry_index)),
                            );
                            if open {
                                assistant = assistant.push(
                                    container(
                                        scrollable(
                                            text(thinking.clone())
                                                .size(12)
                                                .color(p.muted)
                                                .line_height(1.35),
                                        )
                                        .height(Length::Fixed(220.0)),
                                    )
                                    .padding(Padding {
                                        top: 2.0,
                                        right: 8.0,
                                        bottom: 6.0,
                                        left: 10.0,
                                    })
                                    .width(Fill)
                                    .style(move |_| panel(p.background, 4.0, Some(p.border))),
                                );
                            }
                        }
                        if body.is_empty() && calls.is_empty() {
                            assistant = assistant.push(
                                text(if turn.status == Status::Running {
                                    tr("Thinking…")
                                } else {
                                    tr("No text response.")
                                })
                                .size(12)
                                .color(p.muted),
                            );
                        } else if let Some(Some(content)) = self
                            .rendered
                            .get(turn_index - visible_turns.start)
                            .and_then(|r| r.get(entry_index))
                        {
                            assistant = assistant.push(markdown::view_with(
                                content.items(),
                                settings,
                                &Reply {
                                    app: self,
                                    turn: turn_index,
                                    entry: entry_index,
                                    ordinal: std::cell::Cell::new(0),
                                },
                            ));
                        }
                        // Completed calls are represented by the result group. Keep unanswered
                        // declarations visible while we wait for their own results.
                        let results = turn.entries[entry_index + 1..]
                            .iter()
                            .take_while(|entry| matches!(entry, Entry::Tool { .. }));
                        for call in calls.iter().filter(|call| {
                            !results.clone().any(
                                |entry| matches!(entry, Entry::Tool { id, .. } if *id == call.id),
                            )
                        }) {
                            assistant = assistant.push(
                                row![
                                    icon("chevron-right", 11, p.muted),
                                    icon("tools", 12, p.muted),
                                    text(super::tool_summary::call_label(
                                        call, tool_label, tool_key
                                    ))
                                    .size(11)
                                    .color(p.muted)
                                ]
                                .spacing(5)
                                .align_y(Alignment::Center),
                            );
                        }
                        if !body.is_empty() && turn.status != Status::Running {
                            let mut actions = row![tooltip(
                                button(icon("copy", 12, p.muted))
                                    .on_press(Message::Copy(body.clone()))
                                    .padding(3)
                                    .style(quiet_button),
                                text(tr("Copy")).size(11),
                                tooltip::Position::Bottom
                            )]
                            .spacing(5);
                            if self.voice.speech_unavailable().is_none() {
                                let id = format!("{turn_index}:{entry_index}");
                                let speaking = self.voice.speaking.as_ref() == Some(&id);
                                actions = actions.push(icon_button(
                                    if speaking {
                                        "primitive-square"
                                    } else {
                                        "unmute"
                                    },
                                    if speaking {
                                        tr("Stop speaking")
                                    } else {
                                        tr("Read aloud")
                                    },
                                    Message::Voice(if speaking {
                                        voice::Action::StopSpeaking
                                    } else {
                                        voice::Action::Speak(id, body.clone())
                                    }),
                                    p,
                                ));
                            }
                            assistant = assistant.push(actions);
                        }
                        let mut assistant_block = column![
                            mouse_area(container(assistant).padding([0, 12]).width(Fill))
                                .on_right_press(Message::MessageMenu(
                                    self.run_id,
                                    turn_index,
                                    entry_index
                                ))
                        ]
                        .spacing(4);
                        if self.message_menu == Some((self.run_id, turn_index, entry_index)) {
                            let mut menu = column![];
                            if !body.is_empty() {
                                menu = menu.push(menu_action(
                                    "copy",
                                    tr("Copy"),
                                    Message::Copy(body.clone()),
                                    p,
                                ));
                            }
                            menu = menu.push(menu_action(
                                "arrow-up",
                                tr("Resend prompt"),
                                Message::Resend(self.run_id, turn_index),
                                p,
                            ));
                            assistant_block = assistant_block.push(
                                container(menu)
                                    .padding(5)
                                    .width(Fill)
                                    .style(move |_| panel(p.background, 5.0, Some(p.border))),
                            );
                        }
                        turn_block = turn_block.push(assistant_block);
                    }
                    Entry::Tool {
                        id,
                        name,
                        approved,
                        result,
                        ..
                    } => {
                        // The run's summary is computed once, at its first call; the rest follow its fold.
                        if super::tool_summary::starts_run(&turn.entries, entry_index) {
                            let run = super::tool_summary::Run::of(turn, entry_index);
                            // A failed run starts open unless the user chose otherwise.
                            run_open = self
                                .tool_runs_open
                                .get(&(self.run_id, turn_index, entry_index))
                                .copied()
                                .unwrap_or_else(|| run.starts_open());
                            let toggle = Message::ToggleToolRun(
                                self.run_id,
                                turn_index,
                                entry_index,
                                !run_open,
                            );
                            turn_block = turn_block.push(
                                container(super::tool_summary::pill(
                                    &run,
                                    run.label(tool_label, tool_key),
                                    run_open,
                                    toggle,
                                    p,
                                ))
                                .padding([0, 12]),
                            );
                        }
                        if !run_open {
                            continue;
                        }
                        let failed = tool_failed(name, result);
                        let state = if failed && *approved {
                            tr("Failed")
                        } else if *approved {
                            ""
                        } else if imported {
                            "Historical record"
                        } else {
                            "Denied / not run"
                        };
                        let mut header = row![
                            icon("chevron-right", 11, p.muted),
                            icon(if *approved { "check" } else { "close" }, 11, p.muted),
                            text(tool_label(name)).size(11).color(p.muted),
                            text(state).size(10).color(p.muted),
                            Space::new().width(Fill),
                            button(icon("copy", 11, p.muted))
                                .on_press(Message::Copy(super::tool_summary::readable(result)))
                                .padding(2)
                                .style(quiet_button)
                        ]
                        .spacing(5)
                        .align_y(Alignment::Center);
                        if *approved && !failed {
                            if let Some(session_id) = agent_pty_session_id(turn, id, name, result) {
                                header = header.push(
                                    button(text(tr("Open terminal")).size(10))
                                        .on_press(Message::OpenAgentTerminal(session_id))
                                        .padding([3, 7])
                                        .style(quiet_button),
                                );
                            }
                        }
                        turn_block = turn_block.push(
                            container(
                                column![
                                    header,
                                    text(short(&super::tool_summary::readable(result), 1600))
                                        .size(11)
                                        .font(Font::MONOSPACE)
                                        .color(p.muted)
                                ]
                                .spacing(5),
                            )
                            .padding([4, 12]),
                        );
                    }
                }
            }
            match &turn.status {
                Status::Interrupted
                    if turn_index + 1 == self.history.turns.len() && self.chat.pause.active() =>
                {
                    turn_block = turn_block.push(text(tr("Continuing…")).size(11).color(p.muted));
                }
                Status::Interrupted => {
                    turn_block = turn_block.push(
                        text(tr("Stopped. Partial response saved."))
                            .size(11)
                            .color(p.muted),
                    )
                }
                Status::Failed(reason) => {
                    turn_block = turn_block.push(
                        container(
                            column![
                                text(reason).size(12).color(hex(0xcf222e)),
                                text(tr("Send a follow-up to try again."))
                                    .size(11)
                                    .color(p.muted)
                            ]
                            .spacing(5),
                        )
                        .padding([8, 12]),
                    )
                }
                _ => {}
            }
            messages = messages.push(
                container(turn_block)
                    .id(super::chat_scroll::turn_id(hud, turn_index))
                    .width(Fill),
            );
        }
        if visible_turns.end < self.history.turns.len() {
            messages = messages.push(
                row![
                    self.history_button(Direction::Newer, tr("Show newer messages")),
                    self.history_button(Direction::Latest, tr("Jump to latest")),
                ]
                .spacing(8),
            );
        }
        messages = self.append_routine_status(messages, p);
        for approval in &self.approvals {
            messages = messages.push(self.approval_view(approval));
        }
        // The portal stage reads as one centred column (--portal conversation width), like the composer.
        let column: Element<'_, Message> = if self.artwork.is_some() && !hud {
            container(container(messages).max_width(portal_shell::CONVERSATION_WIDTH + 48.0))
                .center_x(Fill)
                .into()
        } else {
            container(messages).width(Fill).into()
        };
        scrollable(column)
            .id(super::chat_scroll::scroll_id(hud))
            .height(Fill)
            .on_scroll(move |viewport| {
                Message::Scrolled(
                    hud,
                    viewport.absolute_offset_reversed().y < 48.0,
                    viewport.absolute_offset(),
                )
            })
            .into()
    }

    pub(super) fn composer_view(&self) -> Element<'_, Message> {
        let p = palette(self.dark);
        let bindings = self.shortcuts.bindings();
        let picking = self.picking_file();
        let slash_open = !slash::items(self).is_empty();
        let capturing_shortcut = self.shortcuts.is_capturing();
        let lines = self.composer.line_count().clamp(1, 7) as f32;
        let height =
            (lines * appearance::chat_size(18.0) + 8.0).clamp(26.0, appearance::chat_size(150.0));
        let editor = widget::text_editor(&self.composer)
            .id(COMPOSER_ID)
            .on_action(Message::Edit)
            .placeholder(composer_placeholder(
                self.current.as_ref().map(|c| c.id.as_str()),
                self.history.turns.is_empty(),
            ))
            .font(appearance::font())
            .size(appearance::chat_size(13.0))
            .line_height(1.38)
            .padding([4, 3])
            .height(height)
            .key_binding(move |press| {
                composer_binding(press, slash_open, capturing_shortcut, picking, &bindings)
            })
            .style(move |_, _| text_editor::Style {
                background: Background::Color(Color::TRANSPARENT),
                border: Border::default(),
                placeholder: p.muted,
                value: p.foreground,
                selection: p.secondary,
            });
        let has_payload = self.composer_has_payload();
        let show_stop = self.running && !has_payload;
        let mut action = button(icon(
            if show_stop {
                "primitive-square"
            } else {
                "arrow-up"
            },
            14,
            p.background,
        ))
        .width(26)
        .height(26)
        .padding(6)
        .style(send_button);
        if show_stop {
            action = action.on_press(Message::Stop);
        } else if has_payload {
            action = action.on_press(Message::Send);
        }
        let shown = self.composer_config();
        let model = self.models.model_label(&shown);
        let pill = self.model_pill(&short(model, 24), p);
        let mut controls = row![pill].spacing(4).align_y(Alignment::Center);
        if reasoning::supports(self) {
            controls = controls.push(
                container(
                    button(
                        row![
                            text(reasoning::label(self)).size(12).color(p.muted),
                            icon("chevron-down", 11, p.muted)
                        ]
                        .spacing(4),
                    )
                    .on_press(Message::Reasoning(reasoning::Action::Open))
                    .padding([3, 7])
                    .style(quiet_button),
                )
                .id(reasoning::TRIGGER),
            );
        }
        if self.offers_queue(has_payload) {
            controls = controls.push(icon_button(
                "layers",
                crate::tr_format!(
                    "Queue message · {}",
                    "消息加入队列 · {}",
                    "將訊息加入佇列 · {}",
                    shortcuts::format_combo("mod+enter")
                ),
                Message::Submit(chat_view::Delivery::Queue),
                p,
            ));
        }
        // Wake-word listening keeps the mic open but is not dictation.
        let dictation_busy = (self.voice.recording && !self.voice.wake_listening)
            || (self.voice.authorizing && !self.voice.wake_listening)
            || self.voice.finishing;
        let dictation_label = if self.voice.recording {
            tr("Finish dictation")
        } else if self.voice.authorizing || self.voice.finishing {
            tr("Cancel dictation")
        } else {
            self.voice.dictation_unavailable().unwrap_or(tr("Dictate"))
        };
        let dictation_action = if self.voice.recording && !self.voice.wake_listening {
            voice::Action::StopRecord
        } else if dictation_busy {
            voice::Action::CancelRecord
        } else {
            voice::Action::Record
        };
        let microphone = button(icon(
            if self.voice.recording {
                "primitive-square"
            } else {
                "mic"
            },
            13,
            if dictation_busy { p.accent } else { p.muted },
        ))
        .padding(5)
        .style(quiet_button)
        .on_press_maybe(
            (dictation_busy || self.voice.dictation_unavailable().is_none())
                .then_some(Message::Voice(dictation_action)),
        );
        controls = controls.push(tooltip(
            microphone,
            text(dictation_label).size(11),
            tooltip::Position::Top,
        ));
        // Empty and idle, the action is the voice-conversation button (the round waveform).
        if !has_payload && !self.running && self.voice.dictation_unavailable().is_none() {
            let on = self.voice.conversation;
            let voice = button(icon(
                "pulse",
                14,
                if on {
                    shell_art::accent().on()
                } else {
                    p.background
                },
            ))
            .width(26)
            .height(26)
            .padding(6)
            .on_press(Message::Voice(voice::Action::Conversation(!on)))
            .style(move |theme, status| {
                let mut s = send_button(theme, status);
                if on {
                    s.background = Some(shell_art::accent().fill().into());
                }
                s
            });
            controls = controls.push(tooltip(
                voice,
                text(if on {
                    tr("End voice conversation")
                } else {
                    tr("Start voice conversation")
                })
                .size(11),
                tooltip::Position::Top,
            ));
        } else {
            controls = controls.push(tooltip(
                action,
                text(if show_stop {
                    tr("Stop")
                } else if self.running {
                    tr("Queue message")
                } else {
                    tr("Send")
                })
                .size(11),
                tooltip::Position::Top,
            ));
        }
        let has_selection = self.composer.selection().is_some();
        let editor = mouse_area(crate::wayland::composer_input(editor))
            .on_right_press(Message::ComposerMenu);
        let surface: Element<'_, Message> = if self.artwork.is_some() {
            self.portal_composer(editor.into(), has_payload, show_stop)
        } else {
            container(
                row![
                    icon_button("add", tr("Attach"), Message::ToggleAttach, p),
                    editor,
                    controls,
                ]
                .spacing(4)
                .align_y(Alignment::Center),
            )
            .padding([8, 10])
            .width(Fill)
            .style(move |_| {
                panel(
                    p.card,
                    4.0,
                    Some(if has_payload || self.running {
                        p.accent
                    } else if self.dark {
                        Color { a: 0.4, ..p.accent }
                    } else {
                        p.border
                    }),
                )
            })
            .into()
        };
        let dock = self.composer_dock(p, dictation_busy, has_selection);
        // Keep the editor at a stable tree position as menus, suggestions and queued turns change.
        let dock = column![dock, surface].spacing(6);
        container(dock)
            .padding(Padding {
                top: 8.0,
                right: 16.0,
                bottom: 10.0,
                left: 16.0,
            })
            .width(Fill)
            .into()
    }
}

impl Mercury {
    /// A draft can be queued behind a running reply or one that is continuing after a pause.
    pub(super) fn offers_queue(&self, has_payload: bool) -> bool {
        (self.running || self.chat.pause.active()) && has_payload && !self.chat.held.blocks_queue()
    }
}

#[cfg(test)]
#[path = "composer_focus_tests.rs"]
mod composer_focus_tests;

const CONVERSATION_BUBBLE: f32 = 560.0;

/// Replies in the bundled faces. iced draws **strong** at `Weight::Bold`, which Mona Sans does not
/// ship (Regular, Medium, SemiBold), and cosmic-text's fallback then takes another family's bold:
/// a monospace face mid-sentence. Strong spans take SemiBold, the heaviest face Mercury bundles.
struct Reply<'a> {
    app: &'a Mercury,
    turn: usize,
    entry: usize,
    ordinal: std::cell::Cell<usize>,
}

impl<'a> markdown::Viewer<'a, Message> for Reply<'a> {
    fn code_block(
        &self,
        settings: markdown::Settings,
        language: Option<&'a str>,
        code: &'a str,
        _lines: &'a [markdown::Text],
    ) -> Element<'a, Message> {
        let ordinal = self.ordinal.get();
        self.ordinal.set(ordinal + 1);
        let key = code_blocks::Block {
            epoch: self.app.run_id,
            turn: self.turn,
            entry: self.entry,
            ordinal,
        };
        code_blocks::view(
            &self.app.code_blocks,
            key,
            settings,
            language,
            code,
            palette(self.app.dark),
            self.app.dark,
        )
    }

    fn on_link_click(url: markdown::Uri) -> Message {
        Message::Link(url)
    }

    fn paragraph(
        &self,
        settings: markdown::Settings,
        text: &markdown::Text,
    ) -> Element<'a, Message> {
        let mut spans = text.spans(settings.style);
        if spans.iter().any(|span| {
            span.font
                .is_some_and(|font| font.weight == iced::font::Weight::Bold)
        }) {
            for span in std::sync::Arc::make_mut(&mut spans) {
                if let Some(font) = span.font.as_mut()
                    && font.weight == iced::font::Weight::Bold
                {
                    font.weight = iced::font::Weight::Semibold;
                }
            }
        }
        widget::rich_text(spans)
            .size(settings.text_size)
            .on_link_click(Message::Link)
            .into()
    }
}

#[cfg(test)]
#[path = "tool_summary_view_tests.rs"]
mod tool_summary_view_tests;

#[cfg(test)]
#[path = "transcript_tests.rs"]
mod transcript_tests;
