use super::*;
use iced::widget::column;

impl Mercury {
    pub(in super::super) fn workspace_repair_bar(&self) -> Option<Element<'_, Message>> {
        use super::super::chat_view::listing::{recovery::Event, workspace};
        let state = self.workspace_repair()?;
        let epoch = state.epoch();
        let p = palette(self.dark);
        let remote = self.chat.is_remote();
        let enabled = self.can_repair(epoch);
        let title = if remote {
            tr("Chat folder missing on the selected gateway")
        } else {
            tr("Chat folder missing on this computer")
        };
        let mut body = column![
            text(title).size(14).font(medium()),
            text(&state.missing).size(12).color(p.muted),
        ]
        .spacing(6);
        if !state.choices.is_empty() {
            let mut choices = column![].spacing(2);
            for (name, path) in &state.choices {
                choices = choices.push(
                    button(text(format!("{name}  ·  {path}")).size(12))
                        .style(quiet_button)
                        .width(Fill)
                        .on_press_maybe(
                            enabled.then(|| workspace(Event::Path(epoch, path.clone()))),
                        ),
                );
            }
            body = body.push(container(scrollable(choices)).max_height(96));
        }
        let mut path = text_input(tr("Destination folder on the chat’s machine"), &state.path)
            .size(13)
            .padding(8)
            .style(field_input);
        if enabled {
            path = path.on_input(move |value| workspace(Event::Path(epoch, value)));
        }
        let mut actions = row![path].spacing(6).align_y(Alignment::Center);
        if !remote {
            actions = actions.push(
                button(text(tr("Browse…")).size(12))
                    .style(outline_button)
                    .on_press_maybe(enabled.then(|| workspace(Event::Browse(epoch)))),
            );
        }
        let apply = button(text(tr("Move chat")).size(12))
            .style(primary_button)
            .on_press_maybe(
                (enabled && !state.path.trim().is_empty()).then(|| workspace(Event::Move(epoch))),
            );
        let content = body.push(actions.push(apply));
        Some(
            container(content)
                .padding(12)
                .width(Fill)
                .style(move |_| panel(p.card, 8.0, Some(p.border)))
                .into(),
        )
    }

    pub(super) fn chat(&self) -> Element<'_, Message> {
        let mut content = column![].height(Fill);
        if let Some(banner) = &self.banner {
            content = content.push(self.banner_view(banner));
        }
        content = content.extend(self.workspace_repair_bar());
        #[cfg(feature = "onboarding-guide")]
        // Keep the editor at the same child index when a delayed guide reply arrives.
        {
            content = content.push(column![].extend(onboarding::guide_panel(self)));
        }
        let portal = self.artwork.is_some();
        // The redesign's new chat is the composer alone, centred on the artwork.
        let fresh = self.history.turns.is_empty() && !self.running;
        if !(portal && fresh) {
            content = content.push(if self.history.turns.is_empty() {
                welcome::view(self)
            } else {
                self.transcript(false)
            });
        } else {
            content = content.push(Space::new().height(Fill));
        }
        if self.attach_menu {
            let p = palette(self.dark);
            content = content.push(
                container(
                    column![
                        menu_action(
                            "files",
                            tr("Attach file…"),
                            Message::Attachment(attachments::Action::Choose),
                            p
                        ),
                        menu_action(
                            "folder",
                            tr("Folders"),
                            Message::Navigate(Screen::Workspaces),
                            p
                        ),
                        menu_action("files", tr("Files"), Message::Navigate(Screen::Files), p),
                        menu_action(
                            "symbol-misc",
                            tr("Skills & Tools"),
                            Message::Navigate(Screen::Tools),
                            p
                        ),
                    ]
                    .spacing(3),
                )
                .padding(6)
                .width(180)
                .style(move |_| panel(p.background, 8.0, Some(p.border))),
            );
        }
        if !self.follow_stream && self.running {
            content = content.push(
                container(
                    button(icon("arrow-down", 14, palette(self.dark).muted))
                        .on_press(Message::HistoryPage(self.run_id, Direction::Latest))
                        .padding(6)
                        .style(quiet_button),
                )
                .center_x(Fill),
            );
        }
        if !self.draft_files.files.is_empty() || self.draft_files.pending > 0 {
            content = content
                .push(container(self.draft_files.view().map(Message::Attachment)).padding([2, 16]));
        }
        content = self.archive_panel(content);
        if portal {
            let width = if fresh {
                portal_shell::COMPOSER_WIDTH
            } else {
                portal_shell::CONVERSATION_WIDTH
            };
            if fresh {
                match super::super::starter::greeting(self) {
                    Some(greeting) => content = content.push(greeting),
                    // An opened chat whose transcript has not landed yet says so instead of
                    // drawing the welcome screen over it.
                    None if self.current.is_some() && !self.fresh_draft && !self.chat.ready => {
                        content = content.push(
                            container(
                                text(tr("Opening conversation…"))
                                    .size(13)
                                    .color(palette(self.dark).muted),
                            )
                            .center_x(Fill),
                        )
                    }
                    None => {}
                }
            }
            content = content.push(
                container(container(self.composer_view()).max_width(width + 32.0)).center_x(Fill),
            );
            if fresh && let Some(ideas) = super::super::starter::ideas_view(self) {
                content = content.push(ideas);
            }
            if fresh {
                content = content.push(Space::new().height(iced::Length::FillPortion(1)));
            }
            return content.into();
        }
        content.push(self.composer_view()).into()
    }

    pub(super) fn archive_panel<'a>(
        &'a self,
        mut content: widget::Column<'a, Message>,
    ) -> widget::Column<'a, Message> {
        if let Some((scope, hits)) = &self.archive_results
            && self.archive_scope().as_ref() == Some(scope)
        {
            let p = palette(self.dark);
            let mut results = column![].spacing(10);
            for (rel, excerpt) in hits {
                results = results.push(
                    column![text(rel).size(12).font(medium()), text(excerpt).size(12)].spacing(3),
                );
            }
            content = content.push(
                container(
                    column![
                        row![
                            text(tr("Archive results")).size(13).font(medium()),
                            Space::new().width(Fill),
                            icon_button(
                                "close",
                                tr("Dismiss results"),
                                Message::DismissArchiveResults,
                                p
                            )
                        ]
                        .align_y(Alignment::Center),
                        scrollable(results).height(iced::Length::Shrink).width(Fill),
                    ]
                    .spacing(8),
                )
                .padding([8, 20])
                .max_height(230)
                .width(Fill)
                .style(move |_| panel(p.background, 0.0, Some(p.border))),
            );
        }
        content
    }
}
