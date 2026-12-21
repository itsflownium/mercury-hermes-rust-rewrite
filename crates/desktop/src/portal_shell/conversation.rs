use super::*;
use iced::widget::column;

impl Mercury {
    /// Chats under a stock agent, grouped by the workspace folder the gateway reports for each row
    /// (`picker: true`). A gateway that sends no picker fields, or a local library, keeps the flat
    /// list. Folders keep the gateway's recency order; chats with no folder stay above them.
    pub(super) fn portal_chat_list<'a>(
        &'a self,
        sessions: Vec<&'a SessionSummary>,
        now: i64,
        query: &str,
    ) -> Element<'a, Message> {
        let searching = !query.trim().is_empty();
        let groups = self.workspace_groups(&sessions);
        let mut list = column![].spacing(0);
        if groups.iter().all(|(folder, _)| folder.is_empty()) {
            for summary in sessions {
                list = list.push(self.portal_chat_row(summary, now));
            }
            return list.into();
        }
        for (folder, rows) in groups {
            if folder.is_empty() {
                for summary in rows {
                    list = list.push(self.portal_chat_row(summary, now));
                }
                continue;
            }
            let key = self.folder_fold_key(&folder);
            let open = searching || !self.folded_folders.contains(&key);
            list = list.push(self.folder_head(workspace_label(&folder), rows.len(), open, key));
            if open {
                for summary in rows {
                    list = list.push(container(self.portal_chat_row(summary, now)).padding([0, 2]));
                }
            }
        }
        list.into()
    }

    /// `(folder label, chats)` in first-seen order - the list is already sorted by recency - with the
    /// chats that report no workspace last, because they belong to no folder in particular.
    pub(super) fn workspace_groups<'a>(
        &self,
        sessions: &[&'a SessionSummary],
    ) -> Vec<(String, Vec<&'a SessionSummary>)> {
        let mut order: Vec<String> = Vec::new();
        let mut grouped: std::collections::HashMap<String, Vec<&'a SessionSummary>> =
            Default::default();
        for summary in sessions {
            // The full path is the group and the fold identity: two checkouts that end
            // in the same directory name are still two folders.
            let folder = self
                .chat
                .remote_workspaces
                .get(&summary.id)
                .map(|path| path.trim_end_matches(['/', '\\']))
                .unwrap_or_default()
                .to_owned();
            if !grouped.contains_key(&folder) {
                order.push(folder.clone());
            }
            grouped.entry(folder).or_default().push(summary);
        }
        order.sort_by_key(|folder| folder.is_empty());
        order
            .into_iter()
            .map(|folder| {
                let rows = grouped.remove(&folder).unwrap_or_default();
                (folder, rows)
            })
            .collect()
    }

    /// A folder row (the stock sidebar's project group): name, count, and a fold chevron.
    pub(super) fn folder_head(
        &self,
        folder: &str,
        count: usize,
        open: bool,
        key: String,
    ) -> Element<'_, Message> {
        let dark = self.dark;
        let muted = roles::ink(dark, 0.62);
        button(
            row![
                icon("folder", 13, roles::ink(dark, 0.5)),
                text(ui::short(folder, 20))
                    .size(13)
                    .color(muted)
                    .width(Fill),
                text(count.to_string())
                    .size(12)
                    .color(roles::ink(dark, 0.45)),
                icon(
                    if open {
                        "chevron-down"
                    } else {
                        "chevron-right"
                    },
                    12,
                    roles::ink(dark, 0.45)
                )
            ]
            .spacing(8)
            .align_y(Alignment::Center),
        )
        .height(30)
        .padding([0, 10])
        .width(Fill)
        .on_press(Message::ToggleFolder(key))
        .style(move |_, status| folder_style(dark, status))
        .into()
    }

    /// A folder fold belongs to the agent and gateway it was made on, like the agent's own fold.
    pub(super) fn folder_fold_key(&self, folder: &str) -> String {
        let agent = self.connections.stock_profile().to_owned();
        format!("{}\u{1f}{folder}", self.agent_fold_key(&agent))
    }

    /// A fold belongs to the agent on the connection it was made on: two gateways can each have an
    /// agent called `default`, and folding one must not hide the other's chats.
    pub(in super::super) fn agent_fold_key(&self, agent: &str) -> String {
        let config = &self.connections.config;
        format!(
            "{:?}\u{1f}{}\u{1f}{}@{}:{}\u{1f}{agent}",
            config.mode, config.url, config.ssh.user, config.ssh.host, config.ssh.port
        )
    }

    pub(super) fn agent_folded(&self, agent: &str) -> bool {
        self.agent_chats_folded.as_deref() == Some(self.agent_fold_key(agent).as_str())
    }

    /// An agent card (sidebar.css --portal-sidebar-agent-*): the selected one wears the brand ramp.
    pub(super) fn agent_card<'a>(
        &self,
        name: &str,
        detail: &str,
        selected: bool,
        open: Option<Message>,
    ) -> Element<'a, Message> {
        let dark = self.dark;
        let accent = shell_art::accent();
        let badge = avatar(name, 30.0);
        let ink = if selected {
            Color::WHITE
        } else {
            roles::ink(dark, 1.0)
        };
        let sub = if selected {
            Color {
                a: 0.72,
                ..Color::WHITE
            }
        } else {
            roles::ink(dark, 0.55)
        };
        let content = row![
            badge,
            column![
                text(name.to_owned()).size(14).font(medium()).color(ink),
                text(ui::short(detail, 30)).size(12).color(sub)
            ]
            .spacing(2)
            .width(Fill),
            icon(
                if !selected {
                    "chevron-right"
                } else if self.agent_folded(name) && self.search.trim().is_empty() {
                    "chevron-down"
                } else {
                    "chevron-up"
                },
                12,
                sub
            )
        ]
        .spacing(10)
        .align_y(Alignment::Center);
        button(content)
            .padding(Padding {
                top: 10.0,
                right: 14.0,
                bottom: 10.0,
                left: 8.0,
            })
            .width(Fill)
            .on_press_maybe(open)
            .style(move |_, status| {
                let hovered = matches!(status, button::Status::Hovered | button::Status::Pressed);
                let background = if selected {
                    iced::Background::Gradient(iced::Gradient::Linear(
                        iced::gradient::Linear::new(iced::Radians(std::f32::consts::FRAC_PI_2))
                            .add_stop(0.0, roles::over(dark, accent.fill(), 0.62))
                            .add_stop(1.0, roles::over(dark, accent.fill(), 0.30)),
                    ))
                } else {
                    roles::ink(dark, if hovered { 0.07 } else { 0.04 }).into()
                };
                button::Style {
                    background: Some(background),
                    text_color: ink,
                    border: Border {
                        radius: 9.0.into(),
                        ..Default::default()
                    },
                    ..Default::default()
                }
            })
            .into()
    }

    /// The strip under the last pinned chat during a drag: dropping on it moves the chat to the end.
    pub(super) fn pin_end_slot<'a>(&self) -> Element<'a, Message> {
        let over = self
            .pin_drag
            .as_ref()
            .is_some_and(|drag| drag.target == Some(PinSlot::End));
        let brand = shell_art::accent().fill();
        let line = container(Space::new().height(2))
            .width(Fill)
            .style(move |_| panel(if over { brand } else { Color::TRANSPARENT }, 1.0, None));
        mouse_area(container(line).height(12).center_y(12).width(Fill))
            .on_enter(Message::PinDrag(PinDrag::Over(PinSlot::End)))
            .on_exit(Message::PinDrag(PinDrag::Leave(PinSlot::End)))
            .interaction(iced::mouse::Interaction::Grabbing)
            .into()
    }

    /// A chat row: a state dot, the title in the row weight, its age in mono.
    pub(super) fn portal_chat_row<'a>(
        &self,
        summary: &'a SessionSummary,
        now: i64,
    ) -> Element<'a, Message> {
        let dark = self.dark;
        let p = ui::palette(dark);
        let selected = self.current.as_ref().is_some_and(|c| c.id == summary.id)
            && self.screen == Screen::Chat;
        let age = (now - date_groups::millis(summary.recency())).max(0) / 1000;
        let age = chat_age(age);
        // A pinned chat's pin is its grip (reorderable-list.tsx): press it and drag over the list.
        let dragging = self
            .pin_drag
            .as_ref()
            .is_some_and(|drag| drag.id == summary.id);
        let dot: Element<'_, Message> = if summary.pinned && !self.chat.is_remote() {
            tooltip(
                mouse_area(icon(
                    "pinned",
                    11,
                    if dragging {
                        shell_art::accent().ink(dark)
                    } else {
                        roles::ink(dark, 0.6)
                    },
                ))
                .on_press(Message::PinDrag(PinDrag::Start(summary.id.clone())))
                .interaction(iced::mouse::Interaction::Grab),
                text(tr("Drag to reorder")).size(11),
                tooltip::Position::Bottom,
            )
            .into()
        } else if summary.pinned {
            icon("pinned", 11, roles::ink(dark, 0.6)).into()
        } else {
            container(Space::new().width(5).height(5))
                .style(move |_| {
                    panel(
                        if selected {
                            roles::online(dark)
                        } else {
                            roles::ink(dark, 0.4)
                        },
                        3.0,
                        None,
                    )
                })
                .into()
        };
        let ink = if selected {
            p.foreground
        } else {
            roles::ink(dark, 0.82)
        };
        let mut chat = button(
            row![
                container(dot).width(12).center_x(12),
                text(ui::short(&summary.title, 30))
                    .size(14)
                    .font(medium())
                    .color(ink)
                    .width(Fill),
                text(age).size(12).color(roles::ink(dark, 0.45))
            ]
            .spacing(8)
            .align_y(Alignment::Center),
        )
        .height(36)
        .padding([0, 10])
        .width(Fill)
        .style(move |_, status| button::Style {
            background: (selected || matches!(status, button::Status::Hovered))
                .then(|| roles::ink(dark, if selected { 0.05 } else { 0.03 }).into()),
            text_color: ink,
            border: Border {
                radius: 6.0.into(),
                ..Default::default()
            },
            ..Default::default()
        });
        if !self.running || selected {
            chat = chat.on_press(Message::SelectChat(summary.id.clone()));
        }
        let mut row_area =
            mouse_area(chat).on_right_press(Message::SessionMenu(summary.id.clone()));
        if summary.pinned && self.pin_drag.is_some() {
            let slot = PinSlot::Before(summary.id.clone());
            row_area = row_area
                .on_enter(Message::PinDrag(PinDrag::Over(slot.clone())))
                .on_exit(Message::PinDrag(PinDrag::Leave(slot)))
                .interaction(iced::mouse::Interaction::Grabbing);
        }
        let mut rows = column![];
        // The drop line: where the dragged chat will land, above the row the pointer is on.
        if summary.pinned
            && let Some(drag) = &self.pin_drag
            && drag
                .target
                .as_ref()
                .is_some_and(|slot| matches!(slot, PinSlot::Before(over) if over == &summary.id))
            && drag.id != summary.id
        {
            let brand = shell_art::accent().fill();
            rows = rows.push(
                container(Space::new().height(2))
                    .width(Fill)
                    .style(move |_| panel(brand, 1.0, None)),
            );
        }
        let mut rows = rows.push(row_area);
        if self.session_menu.as_ref() == Some(&summary.id) {
            let mut menu = column![
                ui::menu_action(
                    "pinned",
                    if summary.pinned {
                        tr("Unpin")
                    } else {
                        tr("Pin")
                    },
                    Message::TogglePin(summary.id.clone()),
                    p
                ),
                ui::menu_action(
                    "edit",
                    tr("Rename"),
                    Message::RenameFor(summary.id.clone()),
                    p
                ),
                ui::menu_action(
                    "multiple-windows",
                    tr("Open in new window"),
                    Message::OpenInWindow(summary.id.clone()),
                    p
                ),
            ]
            .spacing(1);
            if self.connections.config.mode == connections::Mode::Local {
                menu = menu.push(ui::menu_action(
                    "archive",
                    if summary.archived {
                        tr("Unarchive")
                    } else {
                        tr("Archive")
                    },
                    Message::ArchiveSession(summary.id.clone(), !summary.archived),
                    p,
                ));
            }
            rows =
                rows.push(container(menu).padding(5).width(Fill).style(move |_| {
                    panel(roles::composer(dark), 8.0, Some(roles::ink(dark, 0.08)))
                }));
        }
        rows.into()
    }

    /// The chat bar over the stage (portal-conversation-header.tsx): session tabs as pills on the
    /// left, the machine // agent caption and the view controls on the right.
    pub(in super::super) fn portal_header(&self) -> Element<'_, Message> {
        let dark = self.dark;
        let p = ui::palette(dark);
        let muted = roles::ink(dark, 0.55);
        let mut strip = row![].spacing(6).align_y(Alignment::Center);
        for tab in &self.tabs.entries {
            let active = self.tabs.active.as_ref() == Some(&tab.id);
            let label = if tab.draft {
                tr("New chat").to_owned()
            } else {
                ui::short(&tab.title, 22)
            };
            let ring =
                container(Space::new().width(6).height(6)).style(move |_| container::Style {
                    border: Border {
                        color: if active { p.foreground } else { muted },
                        width: 1.0,
                        radius: 3.0.into(),
                    },
                    ..Default::default()
                });
            let mut pill = row![
                ring,
                text(label).size(13).font(medium()).color(if active {
                    p.foreground
                } else {
                    muted
                })
            ]
            .spacing(6)
            .align_y(Alignment::Center);
            if self.tabs.entries.len() > 1 && (active || self.tabs.hover.as_ref() == Some(&tab.id))
            {
                pill = pill.push(
                    button(icon("close", 11, muted))
                        .padding(1)
                        .style(quiet_button)
                        .on_press(Message::Tab(tabs::Action::Close(tab.id.clone()))),
                );
            }
            let pill = container(pill)
                .id(tabs::portal_tab_id(&tab.id))
                .padding([5, 10])
                .style(move |_| container::Style {
                    background: active.then(|| roles::ink(dark, 0.05).into()),
                    border: Border {
                        color: if active {
                            roles::ink(dark, 0.10)
                        } else {
                            Color::TRANSPARENT
                        },
                        width: 1.0,
                        radius: 6.0.into(),
                    },
                    ..Default::default()
                });
            strip = strip.push(
                mouse_area(pill)
                    .on_press(Message::Tab(tabs::Action::Press(tab.id.clone())))
                    .on_right_press(Message::Tab(tabs::Action::Menu(tab.id.clone())))
                    .on_enter(Message::Tab(tabs::Action::Hover(Some(tab.id.clone()))))
                    .on_exit(Message::Tab(tabs::Action::Hover(None))),
            );
        }
        strip = strip.push(
            button(icon("add", 13, muted))
                .padding(4)
                .style(quiet_button)
                .on_press(Message::NewChat),
        );
        let place = format!(
            "{} // {}",
            if self.connections.config.mode == connections::Mode::Local {
                tr("This device")
            } else {
                tr("Remote")
            },
            profiles::current_name()
        );
        let control =
            |glyph: &'static str, label: &'static str, message: Message| -> Element<'_, Message> {
                tooltip(
                    button(icon(glyph, 14, muted))
                        .padding(5)
                        .style(quiet_button)
                        .on_press(message),
                    text(label).size(11),
                    tooltip::Position::Bottom,
                )
                .into()
            };
        let view = button(
            row![
                text(tr("View")).size(13).color(muted),
                icon("chevron-down", 11, muted)
            ]
            .spacing(5)
            .align_y(Alignment::Center),
        )
        .padding([4, 8])
        .style(quiet_button)
        .on_press(Message::ToggleLayout);
        let right = row![
            text(caption(&place)).size(11).font(mono()).color(muted),
            control(
                "window",
                tr("Open in new window"),
                self.current
                    .as_ref()
                    .map_or(Message::NewChat, |c| Message::OpenInWindow(c.id.clone()))
            ),
            control(
                "settings",
                tr("Chat settings"),
                Message::SettingsView(settings::View::Chat)
            ),
            view,
        ]
        .spacing(10)
        .align_y(Alignment::Center);
        let tabs = scrollable(strip)
            .direction(scrollable::Direction::Horizontal(
                scrollable::Scrollbar::new().width(1).scroller_width(1),
            ))
            .on_scroll(|viewport| {
                Message::Tab(tabs::Action::PortalScroll(viewport.absolute_offset().x))
            })
            .width(Length::Fill);
        let bar = row![tabs, right].spacing(12).align_y(Alignment::Center);
        let bar = window_frame::drag_area(
            container(bar)
                .id(tabs::PORTAL_HEADER_ID)
                .padding([0.0, tabs::PORTAL_HEADER_PADDING_X])
                .height(44)
                .width(Fill)
                .center_y(44),
        );
        let mut header = column![
            bar,
            container(Space::new().height(1).width(Fill)).style(move |_| panel(
                roles::ink(dark, 0.06),
                0.0,
                None
            ))
        ];
        if let (Some(id), Some(offset)) = (&self.tabs.menu, self.tabs.portal_menu_offset)
            && let Some(index) = self.tabs.entries.iter().position(|tab| &tab.id == id)
        {
            header = header.push(ui::session_tab_menu(
                &self.tabs,
                id.clone(),
                index,
                offset,
                true,
                p,
            ));
        }
        header.into()
    }

    /// The redesigned composer (portal-composer.css, composer/controls.tsx ComposerModelRow): the
    /// approval mode, model and reasoning above the editor; attach, dictation and "Send ↵" under it;
    /// the spectrum edge along its foot.
    pub(in super::super) fn portal_composer<'a>(
        &'a self,
        editor: Element<'a, Message>,
        has_payload: bool,
        show_stop: bool,
    ) -> Element<'a, Message> {
        let dark = self.dark;
        let p = ui::palette(dark);
        let muted = roles::ink(dark, 0.6);
        let quiet = roles::ink(dark, 0.4);
        let pill = |label: String, message: Option<Message>, dot: bool| -> Element<'a, Message> {
            let mut content = row![text(label).size(13).color(roles::ink(dark, 0.82))]
                .spacing(5)
                .align_y(Alignment::Center);
            if dot {
                content = content.push(
                    container(Space::new().width(4).height(4))
                        .style(move |_| panel(shell_art::accent().ink(dark), 2.0, None)),
                );
            }
            button(content.push(icon("chevron-down", 10, quiet)))
                .padding([2, 4])
                .style(quiet_button)
                .on_press_maybe(message)
                .into()
        };
        let approval = self.approval_label();
        let shown = self.composer_config();
        let mut top = row![
            button(
                row![
                    icon("zap", 13, muted),
                    text(approval.to_owned()).size(13).color(muted),
                    icon("chevron-down", 10, quiet)
                ]
                .spacing(5)
                .align_y(Alignment::Center)
            )
            .padding([2, 4])
            .style(quiet_button)
            .on_press(Message::Statusbar(statusbar::Action::Approval)),
            Space::new().width(Fill),
            pill(
                ui::short(self.models.model_label(&shown), 28),
                Some(Message::Models(models::Action::Open)),
                self.ready()
            ),
        ]
        .spacing(6)
        .align_y(Alignment::Center);
        if reasoning::supports(self) {
            // The menu opens at the element carrying this id; without it the pill did nothing.
            top = top.push(
                container(pill(
                    reasoning::label(self).to_owned(),
                    Some(Message::Reasoning(reasoning::Action::Open)),
                    false,
                ))
                .id(reasoning::TRIGGER),
            );
        }
        let dictating = self.voice.recording && !self.voice.wake_listening;
        let microphone = button(icon(
            if dictating { "primitive-square" } else { "mic" },
            15,
            if dictating {
                shell_art::accent().ink(dark)
            } else {
                muted
            },
        ))
        .padding(4)
        .style(quiet_button)
        .on_press_maybe(if dictating {
            Some(Message::Voice(voice::Action::StopRecord))
        } else {
            self.voice
                .dictation_unavailable()
                .is_none()
                .then_some(Message::Voice(voice::Action::Record))
        });
        let send_ink = if has_payload || show_stop {
            p.foreground
        } else {
            quiet
        };
        let send_label = if show_stop {
            tr("Stop")
        } else if self.running {
            tr("Queue")
        } else {
            tr("Send")
        };
        let send = button(
            row![
                text(send_label).size(13).color(send_ink),
                icon(
                    if show_stop {
                        "primitive-square"
                    } else {
                        "newline"
                    },
                    13,
                    send_ink
                )
            ]
            .spacing(6)
            .align_y(Alignment::Center),
        )
        .padding([3, 6])
        .style(quiet_button)
        .on_press_maybe(if show_stop {
            Some(Message::Stop)
        } else if has_payload {
            Some(if self.running {
                Message::Submit(chat_view::Delivery::Queue)
            } else {
                Message::Send
            })
        } else {
            None
        });
        // An explicit interrupt: this message and its files run ahead of the waiting queue,
        // and the reply above keeps streaming until the gateway has stored it.
        let send_now = tooltip(
            button(
                row![
                    text(crate::tr_format!("Send now", "立即发送", "立即傳送"))
                        .size(13)
                        .color(p.foreground),
                    icon("newline", 13, muted)
                ]
                .spacing(6)
                .align_y(Alignment::Center),
            )
            .padding([3, 6])
            .style(quiet_button)
            .on_press(Message::Submit(chat_view::Delivery::Interrupt)),
            text(crate::tr_format!(
                "Send now · {}: the reply stops once this send is stored",
                "立即发送 · {}：发送保存后结束当前回复",
                "立即傳送 · {}：傳送儲存後結束目前回覆",
                shortcuts::format_combo("alt+enter")
            ))
            .size(11),
            tooltip::Position::Top,
        );
        let mut foot = row![
            button(icon("add", 16, muted))
                .padding(4)
                .style(quiet_button)
                .on_press(Message::ToggleAttach),
            microphone,
            Space::new().width(Fill),
        ];
        if self.can_interrupt() && has_payload {
            foot = foot.push(send_now);
        }
        let foot = foot.push(send).spacing(8).align_y(Alignment::Center);
        let card = container(column![top, editor, foot].spacing(8))
            .padding(Padding {
                top: 12.0,
                right: 14.0,
                bottom: 10.0,
                left: 14.0,
            })
            .width(Fill)
            .style(move |_| container::Style {
                background: Some(roles::composer(dark).into()),
                border: Border {
                    color: roles::ink(dark, 0.06),
                    width: 1.0,
                    radius: 4.0.into(),
                },
                ..Default::default()
            });
        let edge = container(Space::new().height(2).width(Fill))
            .width(Fill)
            .style(|_| container::Style {
                background: Some(iced::Background::Gradient(iced::Gradient::Linear(
                    iced::gradient::Linear::new(iced::Radians(std::f32::consts::FRAC_PI_2))
                        .add_stop(0.0, roles::SPECTRUM[0])
                        .add_stop(0.6, roles::SPECTRUM[1])
                        .add_stop(1.0, roles::SPECTRUM[2]),
                ))),
                ..Default::default()
            });
        column![card, edge].into()
    }
}
