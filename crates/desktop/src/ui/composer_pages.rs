use super::*;
use iced::widget::column;

impl Mercury {
    /// The provider settings the composer describes: a remote chat runs the gateway session's own
    /// model, not the one selected for this computer.
    pub(in super::super) fn composer_config(&self) -> std::borrow::Cow<'_, Config> {
        if let Some(channel) = self.channel_model() {
            return std::borrow::Cow::Owned(Config {
                model: channel.model.clone(),
                kind: channel.provider_kind.unwrap_or(self.config.kind),
                ..self.config.clone()
            });
        }
        match self
            .chat
            .remote_model
            .as_ref()
            .filter(|_| self.chat.is_remote())
        {
            Some(model) => std::borrow::Cow::Owned(Config {
                model: model.clone(),
                kind: self.chat.remote_provider_kind.unwrap_or(self.config.kind),
                ..self.config.clone()
            }),
            None => std::borrow::Cow::Borrowed(&self.config),
        }
    }

    /// The channel route's own model, when the messaging chat this window opened overrides
    /// the profile default. A local chat has no channel route to describe.
    pub(in super::super) fn channel_model(&self) -> Option<&chat_view::ChannelModel> {
        self.chat
            .remote_channel
            .as_ref()
            .filter(|_| self.chat.is_remote())
    }

    pub(in super::super) fn composer_options(&self) -> &mercury_engine::models::GenerationOptions {
        if self.chat.is_remote() {
            &self.chat.remote_options
        } else {
            &self.models.options
        }
    }

    pub(in super::super) fn composer_model(
        &self,
    ) -> Option<std::borrow::Cow<'_, mercury_engine::models::Model>> {
        let config = self.composer_config();
        // A channel route's model is looked up in the group it was picked under, and an
        // ungrouped pick stays ungrouped: the gateway cleared the group, so borrowing this
        // window's group would hand the route capabilities it was not picked for. Only a chat
        // with no channel route reads the profile's group.
        let group = match self.channel_model() {
            Some(channel) => channel.group.as_deref(),
            None => self.composer_options().provider_group.as_deref(),
        };
        self.models.model_for_group(&config.model, group)
    }

    pub(in super::super) fn context_window(&self) -> Option<u64> {
        self.composer_model()
            .and_then(|model| model.context_length)
            .filter(|window| *window > 0)
    }

    /// Whether Send has something to send: text, or a finished attachment, which the gateway
    /// accepts with an empty prompt.
    pub(in super::super) fn composer_has_payload(&self) -> bool {
        !self.composer.text().trim().is_empty() || !self.draft_files.files.is_empty()
    }

    /// Estimate retained context, including expanded references and attachments, after compaction.
    pub(in super::super) fn context_parts(&self) -> [(&'static str, u64); 4] {
        let (mut yours, mut replies, mut tools) = (0usize, 0usize, 0usize);
        let mut attachments = 0usize;
        let (through, summary) = self
            .history
            .active_summary()
            .map_or((0, 0), |summary| (summary.through, summary.text.len()));
        for turn in &self.history.turns[through..] {
            yours += turn.prompt.len() + turn.context.len();
            attachments += turn
                .attachments
                .iter()
                .map(mercury_engine::Attachment::estimated_tokens)
                .sum::<usize>();
            for entry in &turn.entries {
                match entry {
                    Entry::User { text } => yours += text.len(),
                    Entry::Assistant { text, .. } => replies += text.len(),
                    Entry::Tool { result, .. } => tools += result.len(),
                }
            }
        }
        [
            ("Your messages", (yours / 4 + attachments) as u64),
            ("Replies", replies as u64 / 4),
            ("Tool results", tools as u64 / 4),
            ("Summary", summary as u64 / 4),
        ]
    }

    pub(in super::super) fn banner_view<'a>(&self, banner: &'a Banner) -> Element<'a, Message> {
        let p = palette(self.dark);
        let mut actions = row![
            text(&banner.text)
                .size(12)
                .color(if banner.error { hex(0xcf222e) } else { p.muted })
                .width(Fill)
        ];
        if let Some(undo) = crate::archive_undo::available(self) {
            actions = actions.push(
                button(text(tr("Undo")).size(12))
                    .on_press(Message::UndoArchive(undo.token.clone()))
                    .style(quiet_button),
            );
        }
        container(
            actions
                .push(icon_button("close", tr("Dismiss"), Message::Dismiss, p))
                .spacing(10)
                .align_y(Alignment::Center),
        )
        .padding([8, 20])
        .width(Fill)
        .style(move |_| panel(p.background, 0.0, Some(p.border)))
        .into()
    }

    /// The one notice a previous unexpected exit left. It sits above every screen, apart from
    /// the generic banner, so a startup error and the notice can show together.
    pub(super) fn recovery_notice_view<'a>(&self, notice: &'a str) -> Element<'a, Message> {
        let p = palette(self.dark);
        container(
            row![
                text(notice).size(12).color(p.muted).width(Fill),
                icon_button("close", tr("Dismiss"), Message::DismissRecovery, p)
            ]
            .spacing(10)
            .align_y(Alignment::Center),
        )
        .padding([8, 20])
        .width(Fill)
        .style(move |_| panel(p.background, 0.0, Some(p.border)))
        .into()
    }

    /// HUD mode: a drag strip, the composer on top, the transcript hanging below.
    pub(in super::super) fn hud_view(&self) -> Element<'_, Message> {
        let p = palette(self.dark);
        let title = self
            .current
            .as_ref()
            .map_or(tr("New chat").to_owned(), |c| c.title.clone());
        let strip = mouse_area(
            container(
                row![
                    Space::new().width(10),
                    icon("comment-discussion", 12, p.muted),
                    text(short(&title, 48)).size(11).color(p.muted),
                    Space::new().width(Fill),
                    icon_button(
                        "screen-normal",
                        shortcut_tooltip(
                            tr("Leave HUD mode"),
                            self.shortcuts.shortcut_label(shortcuts::Action::Hud)
                        ),
                        Message::Hud(super::super::hud::Action::Toggle),
                        p,
                    )
                ]
                .spacing(6)
                .align_y(Alignment::Center),
            )
            .padding([0, 8])
            .height(30)
            .width(Fill),
        )
        .on_press(Message::Hud(super::super::hud::Action::Drag));
        let mut band = column![strip].spacing(4);
        if let Some(banner) = &self.banner {
            band = band.push(self.banner_view(banner));
        }
        band = band.push(container(self.composer_view()).padding([0, 10]));
        // The composer's + menu opens under it, as the main window's opens above it.
        if self.attach_menu {
            band = band.push(
                container(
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
                )
                .padding([0, 10]),
            );
        }
        if !self.draft_files.files.is_empty() || self.draft_files.pending > 0 {
            band = band
                .push(container(self.draft_files.view().map(Message::Attachment)).padding([2, 10]));
        }
        if self.running
            && let Some(output) = &self.tool_output
        {
            band = band.push(
                container(text(output).font(Font::MONOSPACE).color(p.muted).size(11))
                    .padding([3, 10]),
            );
        }
        for approval in &self.approvals {
            band = band.push(container(self.approval_view(approval)).padding([0, 10]));
        }
        if !self.history.turns.is_empty() || self.running {
            band = band.push(container(self.transcript(true)).height(Fill));
        }
        // Over the native frost the band is a uniform tint, not a slab (Electron's glass rule).
        let tint = if super::super::hud::FADES {
            Color {
                a: 0.78,
                ..p.background
            }
        } else {
            p.background
        };
        let band = container(band.padding(iced::Padding {
            bottom: 8.0,
            ..Default::default()
        }))
        .width(Fill)
        .height(Fill)
        .style(move |_| panel(tint, 12.0, Some(p.border)));
        // The composer's pickers live in this window while the HUD is up (the app window is hidden).
        let mut layers = stack![band];
        if self.commands.is_open() {
            layers = layers.push(
                self.commands
                    .view(self.dark, self.artwork.is_some())
                    .map(Message::Commands),
            );
        }
        if self.models.picker {
            layers = layers
                .push(container(Space::new().width(Fill).height(Fill)).style(|_| {
                    container::Style {
                        background: Some(
                            Color {
                                a: 0.22,
                                ..Color::BLACK
                            }
                            .into(),
                        ),
                        border: iced::Border {
                            radius: 12.0.into(),
                            ..Default::default()
                        },
                        ..Default::default()
                    }
                }))
                .push(
                    container(models::picker(self))
                        .width(Fill)
                        .height(Fill)
                        .center_x(Fill)
                        .padding(10),
                );
        }
        if let Some(anchor) = self.reasoning.anchor {
            layers = layers.push(reasoning::overlay(self, anchor, true));
        }
        layers.width(Fill).height(Fill).into()
    }

    pub(super) fn append_routine_status<'a>(
        &self,
        mut messages: widget::Column<'a, Message>,
        p: Palette,
    ) -> widget::Column<'a, Message> {
        // A routine's chat shows its run live while the scheduler executes it; the finished turn replaces this.
        if let (Some(current), Some(library)) = (&self.current, &self.library)
            && current.title.starts_with("Routine · ")
            && let Some(job) = super::super::routine_chats::job_of(library, &current.id)
            && let Some(secs) = self.scheduled.live(&job)
        {
            let status = crate::tr_format!(
                "Running now · {}:{:02}",
                "运行中 · {}:{:02}",
                "執行中 · {}:{:02}",
                secs / 60,
                secs % 60
            );
            messages = messages.push(
                container(
                    row![
                        icon("watch", 12, p.accent),
                        text(status).size(11).font(medium()).color(p.accent)
                    ]
                    .spacing(6)
                    .align_y(Alignment::Center),
                )
                .padding([0, 12]),
            );
        }
        messages
    }

    pub(super) fn history_button(
        &self,
        direction: Direction,
        label: &'static str,
    ) -> Element<'_, Message> {
        container(
            button(text(label).size(12))
                .style(quiet_button)
                .padding([6, 12])
                .on_press(Message::HistoryPage(self.run_id, direction)),
        )
        .center_x(Fill)
        .into()
    }

    pub(super) fn approval_view<'a>(&self, approval: &'a Approval) -> Element<'a, Message> {
        let p = palette(self.dark);
        let args = serde_json::from_str::<serde_json::Value>(&approval.call.arguments)
            .ok()
            .and_then(|v| serde_json::to_string_pretty(&v).ok())
            .unwrap_or_else(|| approval.call.arguments.clone());
        let mut details = column![].spacing(2);
        if let Some(preview) = &approval.preview {
            for line in preview.lines() {
                let color = match line.as_bytes().first() {
                    Some(b'+') => hex(0x23965c),
                    Some(b'-') => hex(0xd5524a),
                    Some(b'@') => p.accent,
                    _ => p.foreground,
                };
                details = details.push(text(line).size(12).font(Font::MONOSPACE).color(color));
            }
        }
        details = details.push(text(args).size(11).font(Font::MONOSPACE).color(p.muted));
        container(
            column![
                row![
                    icon("shield", 15, p.accent),
                    text(tr("Approval required")).size(13).font(medium())
                ]
                .spacing(8)
                .align_y(Alignment::Center),
                text(tool_label(&approval.call.name)).size(12),
                scrollable(details).height(if approval.preview.is_some() { 220 } else { 130 }),
                row![
                    Space::new().width(Fill),
                    button(text(tr("Deny")).size(12))
                        .on_press(Message::Approve(
                            approval.call.id.clone(),
                            approval.generation,
                            false
                        ))
                        .padding([6, 12])
                        .style(outline_button),
                    button(text(tr("Allow once")).size(12))
                        .on_press(Message::Approve(
                            approval.call.id.clone(),
                            approval.generation,
                            true
                        ))
                        .padding([6, 12])
                        .style(primary_button)
                ]
                .spacing(8),
            ]
            .spacing(10),
        )
        .padding(14)
        .width(Fill)
        .style(move |_| panel(p.background, 8.0, Some(p.border)))
        .into()
    }

    /// The dictation row: what the recorder is doing, how loud its input is and the words
    /// heard so far. The words are temporary until the recording's transcript arrives.
    pub(super) fn dictation_status(&self, p: Palette) -> Element<'_, Message> {
        let heard: &str = if self.voice.transcript.is_empty() {
            &self.voice.preview
        } else {
            &self.voice.transcript
        };
        let label = if self.voice.authorizing {
            tr("Waiting for microphone and speech permission…")
        } else if self.voice.finishing {
            tr("Finishing dictation…")
        } else if heard.is_empty() {
            tr("Listening…")
        } else {
            heard
        };
        let mut status = row![icon("mic", 12, p.accent)]
            .spacing(6)
            .align_y(Alignment::Center);
        if let Some(step) = self.voice.level.filter(|_| self.voice.recording) {
            status = status.push(
                container(
                    iced::widget::progress_bar(
                        0.0..=f32::from(voice::LEVEL_STEPS),
                        f32::from(step),
                    )
                    .girth(4),
                )
                .width(36),
            );
        }
        status
            .push(text(label).size(12).color(p.muted))
            .push(Space::new().width(Fill))
            .push(
                button(text(tr("Cancel")).size(11))
                    .on_press(Message::Voice(voice::Action::CancelRecord))
                    .padding([3, 6])
                    .style(quiet_button),
            )
            .into()
    }
    /// The composer's model pill. A chat whose channel route overrides the profile names that
    /// route's provider, so the model shown came from somewhere other than this window's picker.
    pub(super) fn model_pill<'a>(&'a self, label: &str, p: Palette) -> Element<'a, Message> {
        let pill = button(
            row![
                text(label.to_owned()).size(12).color(p.muted),
                icon("chevron-down", 11, p.muted)
            ]
            .spacing(4)
            .align_y(Alignment::Center),
        )
        .on_press(Message::Models(models::Action::Open))
        .padding([3, 7])
        .style(quiet_button);
        match self.channel_model() {
            Some(channel) => tooltip(
                pill,
                text(Self::channel_hint(channel)).size(11),
                tooltip::Position::Top,
            )
            .into(),
            None => pill.into(),
        }
    }

    /// The provider a channel route names on the composer's model pill.
    pub(in super::super) fn channel_hint(channel: &chat_view::ChannelModel) -> String {
        crate::tr_format!(
            "Channel route on {provider}",
            "渠道路由：{provider}",
            "通路路由：{provider}",
            provider = channel.provider
        )
    }

    /// A messaging chat keeps the name of a `/model` pick it can no longer run, so the composer
    /// says why that name is not the profile's model.
    pub(super) fn channel_notice(&self, p: Palette) -> Option<Element<'_, Message>> {
        let channel = self.channel_model()?;
        if channel.available {
            return None;
        }
        let reason = channel.reason.clone().unwrap_or_else(|| {
            crate::tr_format!(
                "This chat's saved model endpoint is unavailable.",
                "此聊天保存的模型端点已不可用。",
                "此聊天儲存的模型端點已無法使用。"
            )
            .into()
        });
        Some(
            row![
                icon("warning", 12, p.muted),
                text(reason).size(11).color(p.muted)
            ]
            .spacing(6)
            .align_y(Alignment::Center)
            .into(),
        )
    }
}
