use super::*;
use iced::widget::column;

impl Mercury {
    pub(super) fn sidebar_chats(
        &self,
        p: Palette,
    ) -> (widget::Column<'_, Message>, widget::Column<'_, Message>) {
        let mut pinned = column![section_label(tr("PINNED"), None, p)].spacing(2);
        let mut chats = column![].spacing(1);
        let query = self.search.to_lowercase();
        let visible: Vec<_> = self
            .sessions
            .iter()
            .filter(|s| self.visible_session(s))
            .collect();
        if visible.is_empty() {
            let empty = if !query.is_empty() {
                tr("No sessions match this search.")
            } else if self.archive_filter == ArchiveFilter::Active && self.has_archived_sessions {
                tr("No active sessions")
            } else {
                tr("No sessions yet")
            };
            chats = chats.push(container(text(empty).size(12).color(p.muted)).padding([10, 8]));
            if query.is_empty()
                && self.archive_filter == ArchiveFilter::Active
                && self.has_archived_sessions
            {
                chats = chats.push(
                    container(
                        button(
                            row![
                                icon("archive", 12, p.muted),
                                text(tr("View archived sessions")).size(12).color(p.muted)
                            ]
                            .spacing(6)
                            .align_y(Alignment::Center),
                        )
                        .on_press(Message::ArchiveFilter(ArchiveFilter::Archived))
                        .padding([5, 8])
                        .style(quiet_button),
                    )
                    .padding([0, 4]),
                );
            }
        }
        // Date dividers apply to the flat recents list in a time ordering, not to pins or search results.
        let order = self.session_order;
        let mut recents: Vec<_> = visible.iter().filter(|s| !s.pinned).copied().collect();
        order.sort(&mut recents);
        let times: Option<Vec<_>> = recents
            .iter()
            .map(|s| order.time(s).map(date_groups::millis))
            .collect();
        let labels = match times {
            Some(times) if query.is_empty() => {
                date_groups::dividers(&times, chrono::Utc::now().timestamp_millis())
            }
            _ => vec![None; recents.len()],
        };
        for summary in visible.iter().filter(|s| s.pinned) {
            pinned = pinned.push(self.session_row(summary));
        }
        for (summary, label) in recents.into_iter().zip(labels) {
            if let Some(label) = label {
                chats = chats.push(container(text(label).size(11).color(p.muted)).padding(
                    Padding {
                        top: 10.0,
                        right: 8.0,
                        bottom: 3.0,
                        left: 8.0,
                    },
                ));
            }
            chats = chats.push(self.session_row(summary));
        }
        if !self.sessions.iter().any(|summary| summary.pinned) {
            pinned = pinned.push(
                container(
                    row![
                        icon("pinned", 11, p.muted),
                        text(tr("Shift-click a chat to pin"))
                            .size(12)
                            .color(p.muted)
                    ]
                    .spacing(7),
                )
                .padding([4, 8]),
            );
        }
        (pinned, chats)
    }
    pub(super) fn sidebar_tabs(&self, p: Palette, roster: bool) -> widget::Row<'_, Message> {
        let tab = |label: &'static str, active: bool, message: Message| {
            button(
                column![
                    container(
                        text(spaced(label))
                            .size(11)
                            .font(medium())
                            .color(if active { p.foreground } else { p.muted })
                    )
                    .padding([0, 8])
                    .height(26)
                    .center_y(26),
                    container(Space::new().height(2))
                        .width(Fill)
                        .style(move |_| panel(
                            if active { p.accent } else { Color::TRANSPARENT },
                            0.0,
                            None
                        ))
                ]
                .spacing(0),
            )
            .on_press(message)
            .padding(0)
            .width(Length::Shrink)
            .style(quiet_button)
        };
        let tabs = row![
            tab(
                tr("SESSIONS"),
                !roster,
                Message::Bot(bots::Action::Roster(false))
            ),
            tab(tr("BOTS"), roster, Message::Bot(bots::Action::Roster(true)))
        ]
        .height(28)
        .spacing(0)
        .align_y(Alignment::Start);
        tabs
    }
}
