use super::*;
use iced::widget::column;

impl Mercury {
    pub(super) fn session_row<'a>(&self, summary: &'a SessionSummary) -> Element<'a, Message> {
        let p = palette(self.dark);
        let selected = self
            .current
            .as_ref()
            .is_some_and(|current| current.id == summary.id)
            && self.screen == Screen::Chat;
        let mut chat = button(
            row![
                icon(
                    if summary.pinned {
                        "pinned"
                    } else {
                        "circle-filled"
                    },
                    if summary.pinned { 11 } else { 5 },
                    if selected { p.accent } else { p.muted }
                ),
                text(short(&summary.title, 28)).size(13),
                Space::new().width(Fill)
            ]
            .spacing(8)
            .align_y(Alignment::Center),
        )
        .height(27)
        .padding([0, 8])
        .width(Fill)
        .style(move |theme, status| nav_button(theme, status, selected));
        if !self.running || selected {
            chat = chat.on_press(Message::SelectChat(summary.id.clone()));
        }
        let mut row =
            column![mouse_area(chat).on_right_press(Message::SessionMenu(summary.id.clone()))];
        if self.session_menu.as_ref() == Some(&summary.id) {
            let mut menu = column![
                menu_action(
                    "pinned",
                    if summary.pinned {
                        tr("Unpin")
                    } else {
                        tr("Pin")
                    },
                    Message::TogglePin(summary.id.clone()),
                    p
                ),
                menu_action(
                    "edit",
                    tr("Rename"),
                    Message::RenameFor(summary.id.clone()),
                    p
                ),
                menu_action(
                    "multiple-windows",
                    tr("Open in new window"),
                    Message::OpenInWindow(summary.id.clone()),
                    p
                ),
            ]
            .spacing(1);
            if self.connections.config.mode == connections::Mode::Local {
                menu = menu.push(menu_action(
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
            row = row.push(
                container(menu)
                    .padding(5)
                    .width(Fill)
                    .style(move |_| panel(p.background, 5.0, Some(p.border))),
            );
        }
        row.into()
    }

    pub(super) fn nav<'a>(
        &self,
        glyph: &'a str,
        label: &'a str,
        screen: Screen,
    ) -> Element<'a, Message> {
        let p = palette(self.dark);
        let selected = self.screen == screen;
        button(
            row![icon(glyph, 16, p.muted), text(label).size(13)]
                .spacing(8)
                .align_y(Alignment::Center),
        )
        .on_press(Message::Navigate(screen))
        .height(28)
        .padding([0, 8])
        .width(Fill)
        .style(move |theme, status| nav_button(theme, status, selected))
        .into()
    }

    pub(super) fn header(&self, overlay: bool) -> Element<'_, Message> {
        let p = palette(self.dark);
        let mut tab_menu_target: Option<(String, usize)> = None;
        let title: Element<'_, Message> = if self.screen == Screen::Tools {
            Space::new().width(Fill).into()
        } else if let Some(rename) = &self.rename {
            row![
                text_input(tr("Session title"), rename)
                    .on_input(Message::RenameChanged)
                    .on_submit(Message::RenameSave)
                    .width(180),
                button(tr("Save")).on_press(Message::RenameSave)
            ]
            .into()
        } else {
            let mut strip = row![].align_y(Alignment::Center);
            for tab in &self.tabs.entries {
                let active = self.tabs.active.as_ref() == Some(&tab.id);
                let label = spaced(&if tab.draft {
                    tr("NEW SESSION").to_owned()
                } else {
                    short(&tab.title, 19).to_uppercase()
                });
                // Pressing selects the tab and starts a drag; ⌘-press closes it.
                let label = mouse_area(
                    container(
                        row![
                            tab_dot(active, p),
                            text(label).size(11).font(medium()).color(if active {
                                p.foreground
                            } else {
                                p.muted
                            })
                        ]
                        .spacing(6)
                        .align_y(Alignment::Center),
                    )
                    .width(Fill)
                    .height(30)
                    .padding([0, 5])
                    .align_y(Alignment::Center),
                )
                .on_press(Message::Tab(tabs::Action::Press(tab.id.clone())));
                let mut line = row![label].height(30).align_y(Alignment::Center);
                if self.tabs.entries.len() > 1 {
                    line = line.push(icon_button(
                        "close",
                        tr("Close tab"),
                        Message::Tab(tabs::Action::Close(tab.id.clone())),
                        p,
                    ));
                }
                let underline = container(Space::new().width(Fill).height(2))
                    .style(move |_| panel(if active { p.accent } else { p.background }, 0., None));
                strip = strip.push(
                    mouse_area(container(column![line, underline]).width(tabs::tab_width(tab)))
                        .on_right_press(Message::Tab(tabs::Action::Menu(tab.id.clone())))
                        .on_enter(Message::Tab(tabs::Action::Hover(Some(tab.id.clone()))))
                        .on_exit(Message::Tab(tabs::Action::Hover(None))),
                );
            }
            let visible = self
                .tabs
                .entries
                .iter()
                .map(tabs::tab_width)
                .sum::<f32>()
                .clamp(112., 640.);
            let tabs_row = row![
                scrollable(strip)
                    .id("mercury-session-tabs")
                    .direction(scrollable::Direction::Horizontal(
                        scrollable::Scrollbar::new().width(1)
                    ))
                    .on_scroll(|viewport| Message::Tab(tabs::Action::Scroll(
                        viewport.absolute_offset().x
                    )))
                    .width(visible),
                icon_button("add", tr("New session"), Message::NewChat, p)
            ]
            .align_y(Alignment::Center);
            tab_menu_target = self.tabs.menu.as_ref().and_then(|id| {
                self.tabs
                    .entries
                    .iter()
                    .position(|tab| &tab.id == id)
                    .map(|index| (id.clone(), index))
            });
            tabs_row.into()
        };
        let mut controls = row![].spacing(0).align_y(Alignment::Center);
        if !overlay {
            if !self.sidebar_open {
                controls = controls.push(icon_button(
                    "layout-sidebar-left",
                    tr("Show sidebar"),
                    Message::ToggleSidebar,
                    p,
                ));
            }
            controls = controls
                .push(icon_button(
                    "settings-gear",
                    tr("Settings"),
                    Message::Navigate(Screen::Provider),
                    p,
                ))
                .push(icon_button(
                    "layout",
                    tr("Layout"),
                    Message::ToggleLayout,
                    p,
                ))
                .push(icon_button(
                    "arrow-swap",
                    tr("Flip panes"),
                    Message::FlipPanes,
                    p,
                ))
                .push(icon_button(
                    "layout-sidebar-right",
                    tr("Files"),
                    Message::Navigate(Screen::Files),
                    p,
                ))
                .push(icon_button(
                    "comment-discussion",
                    shortcut_tooltip(
                        tr("Enter HUD mode"),
                        self.shortcuts.shortcut_label(shortcuts::Action::Hud),
                    ),
                    Message::Hud(super::super::hud::Action::Toggle),
                    p,
                ));
        }
        let top = super::super::window_frame::drag_area(
            container(
                row![
                    title,
                    Space::new().width(Fill),
                    controls,
                    Space::new().width(super::super::window_frame::CLASSIC_HEADER_END)
                ]
                .align_y(Alignment::Center),
            )
            .padding([0.0, tabs::HEADER_PADDING_X])
            .height(34)
            .width(Fill),
        );
        if let Some((menu_id, menu_index)) = tab_menu_target {
            let offset = tabs::tab_offset(&self.tabs.entries, menu_index);
            column![
                top,
                session_tab_menu(&self.tabs, menu_id, menu_index, offset, false, p)
            ]
            .into()
        } else {
            top.into()
        }
    }

    pub(super) fn right_sidebar(&self, pane: RightPane) -> Element<'_, Message> {
        let p = palette(self.dark);
        let content = match pane {
            RightPane::Files => self.files.view(self.run_id).map(Message::Files),
            RightPane::Review => self.git.view(self.dark).map(Message::Git),
            RightPane::Terminal => self
                .terminal
                .view(self.shortcuts.bindings(), self.shortcuts.is_capturing())
                .map(Message::Terminal),
        };
        container(column![Space::new().height(34), content].height(Fill))
            .width(237)
            .height(Fill)
            .style(move |_| panel(p.sidebar, 0.0, None))
            .into()
    }

    /// The selected chat's standing goal: its state and progress, and a dismiss affordance only
    /// while a fresh snapshot says it is idle. The decision is `chat_view::goal`'s; this draws it.
    pub(super) fn goal_row(&self) -> Option<Element<'_, Message>> {
        use crate::chat_view::approval_mode::goal::{self, Status};
        let now = goal::now_ms();
        let snapshot = self
            .chat
            .goal
            .current(self.chat.session_id(), self.run_id)?;
        let goal = snapshot.goal.as_ref()?;
        let p = palette(self.dark);
        let color = match goal.status {
            Status::Active => p.accent,
            Status::Paused => p.muted,
            Status::Done => p.muted,
        };
        let mut line = row![
            icon("zap", 12, color),
            text(short(&goal.title, 60)).size(12).color(p.foreground),
            text(goal::summary(snapshot, self.running, now).unwrap_or_default())
                .size(11)
                .color(p.muted),
            Space::new().width(Fill),
        ]
        .spacing(6)
        .align_y(Alignment::Center);
        if self
            .chat
            .goal
            .can_dismiss(self.chat.session_id(), self.run_id, now, self.running)
        {
            line = line.push(icon_button(
                "close",
                crate::tr_format!("Dismiss goal", "关闭目标", "關閉目標"),
                Message::Goal(goal::Action::Dismiss),
                p,
            ));
        }
        Some(line.into())
    }

    pub(super) fn capabilities(&self) -> Element<'_, Message> {
        capabilities::view(self)
    }

    pub(super) fn artifacts(&self) -> Element<'_, Message> {
        // The portal shell shows the redesign's Library page instead (artifacts/portal.rs).
        let library = self
            .artifacts
            .view(self.dark, false, self.running, self.webview.offered_link())
            .map(Message::Artifacts);
        column![page_title(tr("Library")), library]
            .height(Fill)
            .into()
    }

    pub(super) fn workspaces(&self) -> Element<'_, Message> {
        let p = palette(self.dark);
        if self.connections.config.mode != super::super::connections::Mode::Local {
            let mut scopes = column![text(tr("Gateway scopes")).size(18).font(medium())].spacing(8);
            if self.chat.scopes_available {
                scopes = scopes.push(
                    button(
                        text(if self.chat.scope.is_none() {
                            tr("General · selected")
                        } else {
                            tr("General")
                        })
                        .size(13),
                    )
                    .padding(10)
                    .width(Fill)
                    .style(quiet_button)
                    .on_press_maybe((!self.running).then_some(Message::GatewayScope(None))),
                );
                for (id, name) in &self.chat.remote_projects {
                    let label = if self.chat.scope.as_ref() == Some(id) {
                        crate::tr_format!("{name} · selected", "{name} · 已选中", "{name} · 已選取")
                    } else {
                        name.clone()
                    };
                    scopes = scopes.push(
                        button(text(label).size(13))
                            .padding(10)
                            .width(Fill)
                            .style(quiet_button)
                            .on_press_maybe(
                                (!self.running).then(|| Message::GatewayScope(Some(id.clone()))),
                            ),
                    );
                }
            } else {
                scopes = scopes.push(
                    text(tr(
                        "This gateway does not advertise project-scoped chat lists.",
                    ))
                    .size(13)
                    .color(p.muted),
                );
            }
            scopes = scopes.push(
                button(text(tr("Close")).size(12))
                    .style(quiet_button)
                    .on_press(Message::Navigate(Screen::Chat)),
            );
            return container(
                container(scopes)
                    .padding(24)
                    .width(560)
                    .style(move |_| panel(p.background, 9.0, Some(p.border))),
            )
            .center_x(Fill)
            .center_y(Fill)
            .height(Fill)
            .into();
        }
        let mut list = column![].spacing(6);
        let last = self.projects.len().saturating_sub(1);
        for (index, project) in self.projects.iter().enumerate() {
            if let Some((id, name)) = &self.workspace_rename
                && id == &project.id
            {
                list = list.push(
                    row![
                        text_input(tr("Project name"), name)
                            .size(13)
                            .padding(9)
                            .style(field_input)
                            .on_input(Message::WorkspaceName)
                            .on_submit(Message::SaveWorkspaceName),
                        button(text(tr("Save")).size(12))
                            .style(primary_button)
                            .on_press(Message::SaveWorkspaceName),
                        button(text(tr("Cancel")).size(12))
                            .style(quiet_button)
                            .on_press(Message::CancelWorkspaceRename),
                    ]
                    .spacing(8)
                    .align_y(Alignment::Center),
                );
                continue;
            }
            let mut item = button(
                row![
                    icon("folder", 15, p.muted),
                    column![
                        text(&project.name).size(13),
                        text(project.path.to_string_lossy().into_owned())
                            .size(11)
                            .color(p.muted)
                    ]
                    .spacing(3)
                ]
                .spacing(10)
                .align_y(Alignment::Center),
            )
            .padding(10)
            .width(Fill)
            .style(quiet_button);
            if !self.running {
                item = item.on_press(Message::SelectWorkspace(Some(project.id.clone())));
            }
            let mut actions = row![item].align_y(Alignment::Center);
            if index > 0 {
                actions = actions.push(icon_button(
                    "arrow-up",
                    tr("Move up"),
                    Message::MoveWorkspace(project.id.clone(), true),
                    p,
                ));
            }
            if index < last {
                actions = actions.push(icon_button(
                    "arrow-down",
                    tr("Move down"),
                    Message::MoveWorkspace(project.id.clone(), false),
                    p,
                ));
            }
            list = list.push(actions.push(icon_button(
                "edit",
                tr("Rename project"),
                Message::RenameWorkspace(project.id.clone()),
                p,
            )));
        }
        let mut path = text_input(tr("Project folder"), &self.workspace_path)
            .padding(9)
            .size(13)
            .style(field_input);
        let mut browse = button(text(tr("Browse…")).size(12))
            .padding([8, 12])
            .style(outline_button);
        let mut add = button(text(tr("Add project")).size(12))
            .padding([8, 12])
            .style(primary_button);
        if !self.running {
            path = path
                .on_input(Message::WorkspacePath)
                .on_submit(Message::AddWorkspace);
            browse = browse.on_press(Message::BrowseWorkspace);
            if !self.workspace_path.trim().is_empty() {
                add = add.on_press(Message::AddWorkspace);
            }
        }
        let content = container(scrollable(
            column![
                row![
                    text(tr("Projects")).size(18).font(medium()),
                    Space::new().width(Fill),
                    icon_button("close", tr("Close"), Message::Navigate(Screen::Chat), p)
                ]
                .align_y(Alignment::Center),
                list,
                text(tr("Project folder")).size(12),
                path,
                row![browse, Space::new().width(Fill), add].spacing(8),
                super::super::project_discovery::suggestions(self),
            ]
            .spacing(16),
        ))
        .padding(24)
        .width(560)
        .max_height(640)
        .style(move |_| panel(p.background, 9.0, Some(p.border)));
        container(content)
            .center_x(Fill)
            .center_y(Fill)
            .height(Fill)
            .into()
    }

    pub(super) fn about(&self) -> Element<'_, Message> {
        let p = palette(self.dark);
        let data = mercury_engine::native_root::default_dir()
            .map(|p| p.display().to_string())
            .unwrap_or_default();
        container(
            container(
                column![
                    row![
                        text(tr("About Mercury")).size(20).font(medium()),
                        Space::new().width(Fill),
                        icon_button("close", tr("Close"), Message::Navigate(Screen::Chat), p)
                    ]
                    .align_y(Alignment::Center),
                    text(format!("Mercury {}", crate::updates::current())).size(13),
                    text(crate::tr_format!(
                        "Local profile: {}",
                        "本地配置文件：{}",
                        "本機設定檔：{}",
                        super::super::profiles::current_name()
                    ))
                    .size(13),
                    text(data).size(11).font(Font::MONOSPACE).color(p.muted),
                    button(text(tr("Import sessions")).size(12))
                        .on_press(Message::Navigate(Screen::Import))
                        .padding([7, 10])
                        .style(outline_button),
                ]
                .spacing(18),
            )
            .padding(26)
            .width(600)
            .style(move |_| panel(p.background, 9.0, Some(p.border))),
        )
        .center_x(Fill)
        .center_y(Fill)
        .height(Fill)
        .into()
    }
}
