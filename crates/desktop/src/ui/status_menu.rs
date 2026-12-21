use super::*;
use iced::widget::column;

impl Mercury {
    pub(super) fn status_backend_items(&self, p: Palette) -> widget::Column<'_, Message> {
        let mut content = column![].spacing(2);
        let heading = |label: &'static str| {
            container(text(label).size(11).font(medium()).color(p.muted)).padding([5, 8])
        };
        let route_origin = match self.chat.backend_route() {
            Some(remote::Route::Remote { origin, .. }) => Some(origin.as_str()),
            _ => None,
        };
        let (label, detail) = match self.connections.config.mode {
            connections::Mode::Ssh => (
                tr("SSH Rust backend"),
                self.connections.config.ssh.host.trim(),
            ),
            connections::Mode::Cloud => (
                tr("Hermes Cloud backend"),
                self.connections.config.url.trim(),
            ),
            connections::Mode::Remote => (
                tr("Remote Rust backend"),
                route_origin.unwrap_or_else(|| self.connections.config.url.trim()),
            ),
            connections::Mode::Local => match route_origin {
                Some(origin) => (tr("Remote Rust backend"), origin),
                None => (tr("Local Rust backend"), ""),
            },
        };
        content = content
            .push(heading(tr("Backend")))
            .push(rule::horizontal(1))
            .push(
                container(
                    row![
                        text(label).size(12),
                        Space::new().width(Fill),
                        text(if self.chat.ready {
                            tr("Ready")
                        } else {
                            tr("Unavailable")
                        })
                        .size(12)
                        .color(p.muted)
                    ]
                    .spacing(10),
                )
                .padding(8),
            );
        if !detail.is_empty() {
            content = content.push(container(text(detail).size(11).color(p.muted)).padding(
                Padding {
                    top: 0.0,
                    right: 8.0,
                    bottom: 6.0,
                    left: 8.0,
                },
            ));
        }
        content = content
            .push(menu_action(
                "settings-gear",
                tr("Provider settings"),
                Message::SettingsView(settings::View::Models),
                p,
            ))
            .push(menu_action(
                "folder",
                tr("Change workspace"),
                Message::Navigate(Screen::Workspaces),
                p,
            ));

        content
    }
    pub(super) fn status_approval_items(&self, p: Palette) -> widget::Column<'_, Message> {
        let mut content = column![].spacing(2);
        let heading = |label: &'static str| {
            container(text(label).size(11).font(medium()).color(p.muted)).padding([5, 8])
        };
        let current = self.approval_mode();
        let reason = self.approval_unavailable();
        content = content
            .push(heading(tr("Approval mode")))
            .push(rule::horizontal(1));
        if let Some(reason) = reason {
            content = content.push(text(reason).size(11).color(p.muted));
        }
        for (value, label, description) in statusbar::APPROVAL_MODES {
            let selected = current == value;
            content = content.push(
                button(
                    row![
                        container(if selected {
                            icon("circle-filled", 7, p.foreground)
                        } else {
                            text("")
                        })
                        .width(14)
                        .center_x(14)
                        .padding(iced::Padding {
                            top: 4.0,
                            ..Default::default()
                        }),
                        column![
                            text(tr(label)).size(12),
                            text(tr(description)).size(11).color(p.muted)
                        ]
                        .spacing(2)
                    ]
                    .spacing(6)
                    .align_y(Alignment::Start),
                )
                .on_press_maybe(
                    reason
                        .is_none()
                        .then_some(Message::Statusbar(statusbar::Action::SetApproval(value))),
                )
                .padding([6, 8])
                .width(Fill)
                .style(move |t, s| bar_button(t, s, false)),
            );
        }

        content
    }
    pub(super) fn status_context_items(&self, p: Palette) -> widget::Column<'_, Message> {
        let mut content = column![].spacing(2);
        let parts = self.context_parts();
        let used: u64 = parts.iter().map(|(_, tokens)| tokens).sum();
        let window = self.context_window();
        let percent = window.map(|w| (used * 100 / w).min(100));
        let colors = [
            Color::from_rgb8(0x60, 0x8b, 0xf6),
            Color::from_rgb8(0x2f, 0xb3, 0x80),
            Color::from_rgb8(0xe0, 0x9b, 0x3d),
            Color::from_rgb8(0x9b, 0x7b, 0xd8),
        ];
        let mut bar = row![].height(6).width(Fill);
        let total = used.max(1);
        for ((_, tokens), color) in parts.iter().zip(colors) {
            if *tokens == 0 {
                continue;
            }
            let share = ((*tokens * 1000 / total) as u16).max(1);
            bar = bar.push(
                container(Space::new().height(6))
                    .width(iced::Length::FillPortion(share))
                    .style(move |_| panel(color, 0.0, None)),
            );
        }
        if let (Some(w), true) = (window, used > 0) {
            let free = ((w - used.min(w)) * 1000 / total).min(u16::MAX as u64) as u16;
            if free > 0 {
                bar = bar.push(Space::new().width(iced::Length::FillPortion(free)));
            }
        }
        let mut panel_body = column![
            row![
                text(tr("Context")).size(12).font(medium()),
                Space::new().width(Fill),
                text(crate::tr_format!(
                    "~{} / {} tokens",
                    "约 {} / {} 词元",
                    "約 {} / {} 詞元",
                    statusbar::tokens(used),
                    window.map_or("—".into(), statusbar::tokens)
                ))
                .size(11)
                .color(p.muted)
            ]
            .align_y(Alignment::Center),
            text(percent.map_or(
                tr("Context window unknown for this model").into(),
                |pc| crate::tr_format!("~{pc}% full", "已用约 {pc}%", "已用約 {pc}%")
            ))
            .size(11),
            container(bar)
                .width(Fill)
                .height(6)
                .clip(true)
                .style(move |_| panel(p.border, 3.0, None)),
        ]
        .spacing(10);
        for ((label, tokens), color) in parts.iter().zip(colors) {
            if *label == "Summary" && *tokens == 0 {
                continue;
            }
            panel_body = panel_body.push(
                row![
                    container(Space::new().width(8).height(8))
                        .style(move |_| panel(color, 2.0, None)),
                    text(tr(label)).size(12).color(p.muted).width(Fill),
                    text(format!("~{}", statusbar::tokens(*tokens))).size(12)
                ]
                .spacing(8)
                .align_y(Alignment::Center),
            );
        }
        if used == 0 {
            panel_body = panel_body.push(
                text(tr("Nothing in this conversation yet."))
                    .size(11)
                    .color(p.muted),
            );
        }
        panel_body = panel_body
            .push(rule::horizontal(1))
            .push(
                text(if self.running {
                    tr("Compacting waits until this reply finishes.")
                } else {
                    tr("Summarise earlier turns to free up room.")
                })
                .size(11)
                .color(p.muted),
            )
            .push(
                button(
                    row![
                        icon("layers", 12, p.foreground),
                        text(tr("Compact conversation")).size(12)
                    ]
                    .spacing(6)
                    .align_y(Alignment::Center),
                )
                .on_press_maybe(
                    (!self.running && used > 0)
                        .then_some(Message::Statusbar(statusbar::Action::Compact)),
                )
                .padding([5, 8])
                .width(Fill)
                .style(move |t, s| bar_button(t, s, false)),
            );
        content = content.push(container(panel_body).padding(8));

        content
    }
    pub(super) fn status_resources_items(&self, p: Palette) -> widget::Column<'_, Message> {
        let mut content = column![].spacing(2);
        let meter = |label: &'static str, value: String, percent: Option<f32>| {
            let mut block = column![
                row![
                    text(label).size(12).color(p.muted).width(Fill),
                    text(value).size(12)
                ]
                .align_y(Alignment::Center)
            ]
            .spacing(4);
            if let Some(percent) = percent {
                let filled = ((percent.clamp(1.0, 100.0)) * 10.0) as u16;
                block = block.push(
                    container(row![
                        container(Space::new().height(6))
                            .width(iced::Length::FillPortion(filled))
                            .style(move |_| panel(p.accent, 3.0, None)),
                        Space::new().width(iced::Length::FillPortion(1000 - filled.min(999)))
                    ])
                    .height(6)
                    .width(Fill)
                    .style(move |_| panel(p.border, 3.0, None)),
                );
            }
            block
        };
        let (value, percent) =
            self.statusbar
                .memory
                .map_or(("—".to_owned(), None), |(used, total)| {
                    (
                        format!(
                            "{} / {}",
                            statusbar::gigabytes(used),
                            statusbar::gigabytes(total)
                        ),
                        (total > 0).then(|| used as f32 * 100.0 / total as f32),
                    )
                });
        let mut rows = column![
            text(tr("System resources")).size(12).font(medium()),
            meter(
                crate::i18n::language().select("Memory", "内存", "記憶體"),
                value,
                percent
            )
        ]
        .spacing(10);
        match self.statusbar.gpu {
            Some(gpu) => {
                rows = rows.push(meter(
                    "GPU",
                    format!("{}%", gpu.percent),
                    Some(gpu.percent as f32),
                ));
                let vram = match gpu.memory_total {
                    Some(total) if total > 0 => meter(
                        "VRAM",
                        format!(
                            "{:.1} GB / {:.1} GB",
                            gpu.memory_used as f64 / (1u64 << 30) as f64,
                            total as f64 / (1u64 << 30) as f64
                        ),
                        Some(gpu.memory_used as f32 * 100.0 / total as f32),
                    ),
                    _ => meter(
                        tr("GPU memory"),
                        format!("{:.1} GB", gpu.memory_used as f64 / (1u64 << 30) as f64),
                        None,
                    ),
                };
                rows = rows.push(vram);
            }
            None => rows = rows.push(meter("GPU", "—".into(), None)),
        }
        content = content.push(
            container(
                column![
                    rows,
                    text(tr(
                        "Sampled every few seconds while the status bar shows it."
                    ))
                    .size(11)
                    .color(p.muted)
                ]
                .spacing(10),
            )
            .padding(8),
        );

        content
    }
    pub(super) fn status_customize_items(&self, p: Palette) -> widget::Column<'_, Message> {
        let mut content = column![].spacing(2);
        let heading = |label: &'static str| {
            container(text(label).size(11).font(medium()).color(p.muted)).padding([5, 8])
        };
        content = content
            .push(heading(tr("Customize status bar")))
            .push(rule::horizontal(1));
        for (id, label) in statusbar::ITEMS {
            let on = self.statusbar.shows(id);
            content = content.push(
                button(
                    row![
                        container(if on {
                            icon("check", 12, p.foreground)
                        } else {
                            text("")
                        })
                        .width(16),
                        text(tr(label)).size(12)
                    ]
                    .spacing(6)
                    .align_y(Alignment::Center),
                )
                .on_press(Message::Statusbar(statusbar::Action::ToggleItem(id)))
                .padding([5, 8])
                .width(Fill)
                .style(move |t, s| bar_button(t, s, false)),
            );
        }
        content = content
            .push(rule::horizontal(1))
            .push(menu_action(
                "refresh",
                tr("Reset to default"),
                Message::Statusbar(statusbar::Action::Reset),
                p,
            ))
            .push(menu_action(
                "eye-closed",
                tr("Hide status bar"),
                Message::Statusbar(statusbar::Action::ToggleVisible),
                p,
            ));

        content
    }
}
