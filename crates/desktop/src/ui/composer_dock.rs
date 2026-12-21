use super::*;
use iced::widget::column;

impl Mercury {
    pub(super) fn composer_dock(
        &self,
        p: Palette,
        dictation_busy: bool,
        has_selection: bool,
    ) -> widget::Column<'_, Message> {
        let mut dock = column![].spacing(6);
        if self.voice.conversation {
            let state = if self.voice.speaking.is_some() {
                tr("Speaking…")
            } else if self.running {
                tr("Thinking…")
            } else if self.voice.recording {
                tr("Listening… pause to send")
            } else {
                tr("Voice conversation")
            };
            dock = dock.push(
                row![
                    icon("pulse", 12, p.accent),
                    text(state).size(12).color(p.muted),
                    Space::new().width(Fill),
                    button(text(tr("End")).size(11))
                        .on_press(Message::Voice(voice::Action::Conversation(false)))
                        .padding([3, 8])
                        .style(quiet_button)
                ]
                .spacing(6)
                .align_y(Alignment::Center),
            );
        }
        if dictation_busy {
            dock = dock.push(self.dictation_status(p));
        }
        if let Some(error) = &self.voice.error {
            dock = dock.push(text(error).size(11).color(p.muted));
        }
        dock = dock.extend(self.channel_notice(p));
        if let Some(current) = &self.current {
            for entry in &self.chat.pending_queue {
                let mut item = row![
                    text(format!("{} · {}", entry.status, short(&entry.text, 100)))
                        .size(12)
                        .color(p.muted),
                    Space::new().width(Fill)
                ]
                .spacing(6);
                if entry.status == "parked" {
                    item = item.push(
                        button(text(tr("Resume")).size(11))
                            .on_press(Message::GatewayQueue(
                                current.id.clone(),
                                entry.id.clone(),
                                super::super::chat_view::QueueAction::Resume,
                            ))
                            .style(quiet_button),
                    );
                }
                if matches!(entry.status.as_str(), "queued" | "parked") {
                    item = item.push(icon_button(
                        "close",
                        tr("Cancel queued message"),
                        Message::GatewayQueue(
                            current.id.clone(),
                            entry.id.clone(),
                            super::super::chat_view::QueueAction::Cancel,
                        ),
                        p,
                    ));
                }
                if entry.status == "unknown" {
                    item = item.push(
                        button(text(tr("Mark interrupted and resume queue")).size(11))
                            .on_press(Message::GatewayQueue(
                                current.id.clone(),
                                entry.id.clone(),
                                super::super::chat_view::QueueAction::MarkInterrupted(
                                    entry.generation,
                                ),
                            ))
                            .style(quiet_button),
                    );
                }
                dock = dock.push(item);
            }
        }
        if self.chat_project().is_some() {
            let branch = self.git.branch_label().unwrap_or(
                self.chat_project()
                    .map(|p| p.name.as_str())
                    .unwrap_or(tr("No workspace")),
            );
            dock = dock.push(
                button(
                    row![
                        icon("git-branch", 12, hex(0x1f8a65)),
                        text(branch).size(11).color(p.muted)
                    ]
                    .spacing(5)
                    .align_y(Alignment::Center),
                )
                .on_press(Message::Navigate(Screen::Git))
                .padding([2, 6])
                .style(quiet_button),
            );
        }
        dock = dock.extend(self.goal_row());
        if let Some(popup) = slash::popup(self) {
            dock = dock.push(popup);
        }
        if self.composer_menu {
            let has_text = !self.composer.is_empty();
            let mut menu = column![];
            if has_selection {
                menu = menu.push(menu_action(
                    "content-cut",
                    tr("Cut"),
                    Message::ComposerCut,
                    p,
                ));
            }
            if has_selection {
                menu = menu.push(menu_action("copy", tr("Copy"), Message::ComposerCopy, p));
            }
            menu = menu.push(menu_action(
                "clipboard",
                tr("Paste"),
                Message::ComposerPaste,
                p,
            ));
            if has_text {
                menu = menu.push(menu_action(
                    "select-all",
                    tr("Select all"),
                    Message::ComposerSelectAll,
                    p,
                ));
            }
            dock = dock.push(
                container(menu)
                    .padding(5)
                    .width(Fill)
                    .style(move |_| panel(p.background, 5.0, Some(p.border))),
            );
        }
        dock
    }
}
