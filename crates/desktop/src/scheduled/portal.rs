use super::*;
use crate::ui;
use iced::widget::column;

impl Scheduled {
    /// The page panel's body in the portal shell (routines-panel.tsx): each state's caption with
    /// its count, then the routines as Chats lists chats; a search once the list is long.
    pub fn portal_list(&self, dark: bool) -> Element<'_, Action> {
        use super::super::portal_shell::{caption, mono, roles};
        if self.inbox_open {
            let mut list = column![].spacing(2);
            for item in &self.inbox {
                list = list.push(Self::inbox_row(
                    item,
                    super::super::routines::inbox_row_selected(
                        self.inbox_selected.as_deref(),
                        &item.id,
                    ),
                    dark,
                ));
            }
            if self.inbox.is_empty() {
                list = list.push(
                    container(
                        text(tr("No Inbox results yet"))
                            .size(13)
                            .color(roles::ink(dark, 0.5)),
                    )
                    .padding([8, 10]),
                );
            }
            if self.inbox_next.is_some() {
                list = list.push(
                    button(text(tr("Load older results")).size(12))
                        .padding([6, 10])
                        .width(Fill)
                        .on_press(Action::InboxMore)
                        .style(move |_, _| super::super::routines::inbox_more_style(dark)),
                );
            }
            return list.into();
        }
        let mut list = column![].spacing(2);
        if self.jobs.len() >= PORTAL_SEARCH_FROM {
            list = list.push(
                container(
                    text_input(tr("Search routines"), &self.search)
                        .on_input(Action::Search)
                        .size(13)
                        .padding([8, 10])
                        .style(move |theme, status| {
                            let mut style = text_input::default(theme, status);
                            style.background = roles::ink(dark, 0.04).into();
                            style.border = Border {
                                radius: 3.0.into(),
                                color: roles::ink(dark, 0.08),
                                width: 1.0,
                            };
                            style
                        }),
                )
                .padding(iced::Padding {
                    bottom: 10.0,
                    ..iced::Padding::ZERO
                }),
            );
        }
        if self.loading && self.jobs.is_empty() {
            for width in [160.0, 120.0, 150.0, 100.0] {
                list = list.push(
                    container(
                        container(Space::new().width(width).height(12))
                            .style(move |_| ui::panel(roles::ink(dark, 0.06), 3.0, None)),
                    )
                    .padding([12, 10]),
                );
            }
            return list.into();
        }
        let shown = self.grouped();
        if shown.is_empty() && !self.search.is_empty() {
            list = list.push(
                container(
                    text(tr("No routines match this search"))
                        .size(13)
                        .color(roles::ink(dark, 0.5)),
                )
                .padding([8, 10]),
            );
        }
        let mut last = None;
        for (job, group, chip) in &shown {
            if last != Some(*group) {
                last = Some(*group);
                let count = shown.iter().filter(|(_, other, _)| other == group).count();
                list = list.push(
                    container(
                        text(caption(&format!("{} · {count}", group.label())))
                            .size(10)
                            .font(mono())
                            .color(roles::ink(dark, 0.45)),
                    )
                    .padding(iced::Padding {
                        top: if list_is_first(*group, &shown) {
                            0.0
                        } else {
                            14.0
                        },
                        right: 10.0,
                        bottom: 6.0,
                        left: 10.0,
                    }),
                );
            }
            let selected = self.selected.as_ref() == Some(&job.id);
            let chip_ink = tone(chip, dark);
            let dot = container(Space::new().width(7).height(7))
                .style(move |_| ui::panel(chip_ink, 4.0, None));
            let ink = if selected {
                roles::ink(dark, 1.0)
            } else {
                roles::ink(dark, 0.78)
            };
            let title = text(short(job.title(), 30)).size(13).color(ink).width(Fill);
            let title = if selected {
                title.font(ui::medium())
            } else {
                title
            };
            list = list.push(
                button(
                    container(
                        row![
                            dot,
                            title,
                            text(tr(chip)).size(11).font(mono()).color(chip_ink)
                        ]
                        .spacing(10)
                        .align_y(Alignment::Center),
                    )
                    .center_y(Fill),
                )
                .height(40)
                .padding([0, 10])
                .width(Fill)
                .on_press(Action::Select(job.id.clone()))
                .style(move |_, status| button::Style {
                    background: (selected || matches!(status, button::Status::Hovered))
                        .then(|| roles::ink(dark, if selected { 0.05 } else { 0.03 }).into()),
                    text_color: ink,
                    border: Border {
                        radius: 3.0.into(),
                        ..Default::default()
                    },
                    ..Default::default()
                }),
            );
        }
        list.into()
    }

    /// Shows `jobs` as if the store had just loaded them (screenshot captures).
    #[cfg(test)]
    pub fn show_jobs(&mut self, jobs: Vec<Job>) {
        self.jobs = jobs;
        self.loading = false;
        self.selected = None;
    }

    /// Whether the panel can start a routine right now (its start row's action).
    pub fn can_create(&self) -> bool {
        self.store.is_some() && !self.busy
    }

    /// The stage beside the panel (routines-page.tsx): the page header, then the open routine, an
    /// editor or the empty state.
    pub fn portal_stage(&self, dark: bool) -> Element<'_, Action> {
        use super::super::portal_shell::roles;
        let selected = self
            .jobs
            .iter()
            .find(|job| !self.inbox_open && self.selected.as_ref() == Some(&job.id));
        let header = match selected {
            Some(job) if self.editor.is_none() && !self.templates => {
                self.portal_detail_header(job, dark)
            }
            _ => {
                let count = if self.inbox_open {
                    self.inbox_total
                } else {
                    self.jobs.len()
                };
                let description = if self.inbox_open {
                    crate::tr_format!(
                        "{count} {} · Results delivered to the profile Inbox",
                        "{count} {} · 推送到此个人资料收件箱的结果",
                        "{count} {} · 傳送到此設定檔收件匣的結果",
                        if count == 1 {
                            tr("result")
                        } else {
                            tr("results")
                        }
                    )
                } else {
                    crate::tr_format!(
                        "{count} {} · Runs while the profile gateway is active; unattended approvals are denied",
                        "{count} {} · 个人资料的网关运行时生效，无人处理的审批请求将被拒绝",
                        "{count} {} · 設定檔的閘道執行時生效，無人處理的核准請求將被拒絕",
                        if count == 1 {
                            tr("routine")
                        } else {
                            tr("routines")
                        }
                    )
                };
                super::super::portal_shell::page_header(
                    if self.inbox_open {
                        tr("Inbox")
                    } else {
                        tr("Routines")
                    },
                    Some(description),
                    Some(portal_icon_button(
                        "\u{eb37}",
                        (!self.loading).then_some(Action::Refresh),
                        dark,
                    )),
                    dark,
                )
            }
        };
        let mut stage = column![header].spacing(0).height(Fill);
        if let Some(error) = &self.error {
            stage = stage.push(
                container(text(error).size(13).color(roles::danger(dark))).padding(iced::Padding {
                    bottom: 16.0,
                    ..iced::Padding::ZERO
                }),
            );
        }
        stage = stage.push(
            container(super::super::portal_shell::page_tabs(
                vec![
                    (
                        tr("Routines"),
                        Some(self.jobs.len().to_string()),
                        Some(Action::InboxView(false)),
                        !self.inbox_open,
                    ),
                    (
                        tr("Inbox"),
                        self.unread_badge(),
                        Some(Action::InboxView(true)),
                        self.inbox_open,
                    ),
                ],
                dark,
            ))
            .padding(super::super::routines::inbox_tabs_padding()),
        );
        let body = if self.inbox_open {
            self.inbox_stage_body(dark)
        } else {
            match (self.overlay_body(), selected) {
                (Some(body), _) => body,
                (None, Some(job)) => scrollable(self.detail(job, true)).height(Fill).into(),
                (None, None) => {
                    let (title, description, start) = match (self.loading, self.jobs.is_empty()) {
                        (true, _) => (tr("Loading routines..."), "", false),
                        (false, true) => (
                            tr("No routines yet"),
                            tr(
                                "Let an agent do something on its own at the times you choose, and send you the results.",
                            ),
                            true,
                        ),
                        (false, false) => (
                            tr("Pick a routine"),
                            tr("Its schedule, prompt and runs open here."),
                            false,
                        ),
                    };
                    let mut empty = column![
                        text(title)
                            .size(18)
                            .font(ui::medium())
                            .color(roles::ink(dark, 0.92))
                    ]
                    .spacing(8)
                    .align_x(Alignment::Center)
                    .max_width(380);
                    if !description.is_empty() {
                        empty = empty.push(
                            text(description)
                                .size(13)
                                .color(roles::ink(dark, 0.55))
                                .align_x(iced::alignment::Horizontal::Center),
                        );
                    }
                    if start {
                        empty = empty.push(Space::new().height(10)).push(
                            button(
                                row![
                                    text("\u{ea60}")
                                        .font(iced::Font::with_name("codicon"))
                                        .size(14),
                                    text(tr("New routine")).size(13).font(ui::medium())
                                ]
                                .spacing(8)
                                .align_y(Alignment::Center),
                            )
                            .padding([9, 14])
                            .on_press_maybe(self.can_create().then_some(Action::New))
                            .style(move |_, status| button::Style {
                                background: Some(
                                    roles::ink(
                                        dark,
                                        if matches!(status, button::Status::Hovered) {
                                            0.10
                                        } else {
                                            0.07
                                        },
                                    )
                                    .into(),
                                ),
                                text_color: roles::ink(dark, 1.0),
                                border: Border {
                                    radius: 3.0.into(),
                                    ..Default::default()
                                },
                                ..Default::default()
                            }),
                        );
                    }
                    container(empty)
                        .center_x(Fill)
                        .center_y(Fill)
                        .height(Fill)
                        .into()
                }
            }
        };
        stage.push(body).into()
    }

    /// An open routine's header (routine-detail.tsx): the breadcrumb, its title with the status
    /// chip, then Run now (Stop while a run is live), Pause or Resume, Edit and Delete.
    pub(super) fn portal_detail_header<'a>(
        &'a self,
        job: &'a Job,
        dark: bool,
    ) -> Element<'a, Action> {
        use super::super::portal_shell::{caption, mono, roles};
        let (_, chip) =
            super::super::routines::classify(job, self.running_for(&job.id).is_some(), Utc::now());
        let tone = tone(chip, dark);
        let chip = container(text(caption(tr(chip))).size(10).font(mono()).color(tone))
            .padding([3, 8])
            .style(move |_| ui::panel(roles::over(dark, tone, 0.14), 3.0, None));
        let title = row![
            text(short(job.title(), 48))
                .size(40)
                .font(crate::appearance::DISPLAY_FONT)
                .line_height(1.1),
            chip
        ]
        .spacing(14)
        .align_y(Alignment::Center);
        let live = self.runs_for(&job.id).iter().find(|run| run.status.live());
        let run: Element<'_, Action> = match live {
            Some(run) => portal_text_button(
                "\u{ead7}",
                tr("Stop"),
                Some(Action::Stop(run.id.clone())),
                false,
                dark,
            ),
            None if job.import_review_pending() => portal_text_button(
                "\u{eb2c}",
                tr("Activate locally"),
                (!self.busy)
                    .then(|| Action::ActivateLocal(job.id.clone(), job.definition_revision)),
                true,
                dark,
            ),
            None => portal_text_button(
                "\u{eb2c}",
                if job.enabled {
                    tr("Run now")
                } else {
                    tr("Run routine")
                },
                (!self.busy).then(|| Action::Trigger(job.id.clone())),
                true,
                dark,
            ),
        };
        let toggle = if job.enabled {
            Action::Pause(job.id.clone())
        } else {
            Action::Resume(job.id.clone())
        };
        let mut actions = row![run].spacing(8).align_y(Alignment::Center);
        if !job.import_review_pending() {
            actions = actions.push(portal_icon_button(
                if job.enabled { "\u{ead1}" } else { "\u{eb2c}" },
                (!self.busy).then_some(toggle),
                dark,
            ));
        }
        let actions = actions
            .push(portal_icon_button(
                "\u{ea73}",
                (!self.busy).then(|| Action::Edit(job.id.clone())),
                dark,
            ))
            .push(portal_icon_button(
                "\u{ea81}",
                (!self.busy).then(|| Action::Delete(job.id.clone())),
                dark,
            ));
        let crumb = row![
            text(tr("Routines")).size(13).color(roles::ink(dark, 0.5)),
            text("\u{eab6}")
                .font(iced::Font::with_name("codicon"))
                .size(12)
                .color(roles::ink(dark, 0.4)),
            text(super::super::profiles::current_name())
                .size(13)
                .color(roles::ink(dark, 0.75))
        ]
        .spacing(6)
        .align_y(Alignment::Center);
        column![
            crumb,
            container(
                row![container(title).width(Fill), actions]
                    .spacing(16)
                    .align_y(Alignment::Center)
            )
            .padding(iced::Padding {
                top: 12.0,
                bottom: 28.0,
                ..iced::Padding::ZERO
            })
        ]
        .into()
    }
}
