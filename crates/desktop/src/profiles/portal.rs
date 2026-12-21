use super::*;
use iced::widget::column;

/// The Agents page panel's list (directory.tsx AgentRows): "N AGENTS", then one row per agent
/// with its tile, name and a DEFAULT chip; creating a profile opens its name field here.
pub(in super::super) fn portal_list(app: &Mercury) -> Element<'_, Message> {
    use super::super::portal_shell::{caption, mono, roles};
    let state = &app.profiles;
    let dark = app.dark;
    let act = Message::Profile;
    if let (Some(section), Some(profile)) = (state.settings, state.selected_profile()) {
        return settings_menu(profile, section, dark);
    }
    let mut list = column![].spacing(2);
    if let Some(name) = &state.creating {
        list = list.push(
            column![
                text_input("new-agent", name)
                    .on_input(move |v| act(Action::NewName(v)))
                    .on_submit(act(Action::Create))
                    .size(13)
                    .padding([8, 10]),
                text(tr("Lowercase letters, digits, hyphens, and underscores."))
                    .size(11)
                    .color(roles::ink(dark, 0.5)),
                row![
                    Space::new().width(Fill),
                    button(text(tr("Cancel")).size(12))
                        .style(ui::quiet_button)
                        .on_press(act(Action::Cancel)),
                    button(text(tr("Create")).size(12))
                        .padding([5, 12])
                        .on_press(act(Action::Create))
                ]
                .spacing(6),
            ]
            .spacing(6)
            .padding(iced::Padding {
                bottom: 14.0,
                ..iced::Padding::ZERO
            }),
        );
    }
    if state.list.len() >= PORTAL_SEARCH_FROM {
        list = list.push(
            container(
                text_input(tr("Search agents"), &state.search)
                    .on_input(move |v| act(Action::Search(v)))
                    .size(13)
                    .padding([8, 10]),
            )
            .padding(iced::Padding {
                bottom: 10.0,
                ..iced::Padding::ZERO
            }),
        );
    }
    let q = state.search.to_lowercase();
    let shown: Vec<_> = state
        .list
        .iter()
        .filter(|p| q.is_empty() || p.name.contains(&q))
        .collect();
    let plural = crate::i18n::plural(shown.len());
    list = list.push(
        container(
            text(caption(&crate::tr_format!(
                "{} agent{plural}",
                "{} 个智能体",
                "{} 個代理程式",
                shown.len()
            )))
            .size(10)
            .font(mono())
            .color(roles::ink(dark, 0.45)),
        )
        .padding(iced::Padding {
            top: 0.0,
            right: 10.0,
            bottom: 6.0,
            left: 10.0,
        }),
    );
    for profile in shown {
        let selected = state.selected.as_deref() == Some(profile.name.as_str());
        let ink = roles::ink(dark, if selected { 1.0 } else { 0.78 });
        let mut row = row![
            agent_tile(&profile.name, 22.0, dark),
            text(profile.name.clone())
                .size(13)
                .font(if selected {
                    ui::medium()
                } else {
                    crate::appearance::font()
                })
                .color(ink)
                .width(Fill)
        ]
        .spacing(10)
        .align_y(Alignment::Center);
        if profile.is_default {
            row = row.push(default_chip(dark));
        }
        if profile.delete_incomplete {
            row = row.push(
                text(tr("Delete incomplete"))
                    .size(10)
                    .color(roles::danger(dark)),
            );
        }
        list = list.push(
            button(container(row).center_y(Fill))
                .height(40)
                .padding([0, 10])
                .width(Fill)
                .on_press(act(Action::Select(profile.name.clone())))
                .style(move |_, status| button::Style {
                    background: (selected || matches!(status, button::Status::Hovered))
                        .then(|| roles::ink(dark, if selected { 0.05 } else { 0.03 }).into()),
                    text_color: ink,
                    border: iced::Border {
                        radius: 3.0.into(),
                        ..Default::default()
                    },
                    ..Default::default()
                }),
        );
    }
    list.into()
}

/// The agent's Settings tab trades the panel's agent list for this agent's settings menu
/// (settings-panel.tsx): Back to agents, the agent, then its sections under their groups.
pub(super) fn settings_menu<'a>(
    profile: &Profile,
    section: Section,
    dark: bool,
) -> Element<'a, Message> {
    use super::super::portal_shell::{caption, mono, roles};
    let act = Message::Profile;
    let back = button(
        row![text("←").size(13), text(tr("Back to agents")).size(13)]
            .spacing(8)
            .align_y(Alignment::Center),
    )
    .padding([6, 10])
    .on_press(act(Action::Settings(None)))
    .style(move |_, status| button::Style {
        background: matches!(status, button::Status::Hovered)
            .then(|| roles::ink(dark, 0.04).into()),
        text_color: roles::ink(dark, 0.7),
        border: iced::Border {
            radius: 3.0.into(),
            ..Default::default()
        },
        ..Default::default()
    });
    let mut agent = row![
        agent_tile(&profile.name, 22.0, dark),
        text(profile.name.clone())
            .size(13)
            .font(ui::medium())
            .width(Fill)
    ]
    .spacing(10)
    .align_y(Alignment::Center);
    if profile.is_default {
        agent = agent.push(default_chip(dark));
    }
    let mut menu = column![back, container(agent).padding([8, 10])].spacing(4);
    for (group, sections) in GROUPS {
        menu = menu.push(
            container(
                text(caption(tr(group)))
                    .size(10)
                    .font(mono())
                    .color(roles::ink(dark, 0.45)),
            )
            .padding(iced::Padding {
                top: 14.0,
                right: 10.0,
                bottom: 4.0,
                left: 10.0,
            }),
        );
        for &item in sections {
            let selected = item == section;
            let ink = roles::ink(dark, if selected { 1.0 } else { 0.78 });
            let mut line = row![
                text(item.label())
                    .size(13)
                    .font(if selected {
                        ui::medium()
                    } else {
                        crate::appearance::font()
                    })
                    .width(Fill)
            ]
            .align_y(Alignment::Center);
            if item.page().is_none() && !matches!(item, Section::General | Section::Instructions) {
                line = line.push(ui::icon("link-external", 11, roles::ink(dark, 0.4)));
            }
            menu = menu.push(
                button(container(line).center_y(Fill))
                    .height(36)
                    .padding([0, 10])
                    .width(Fill)
                    .on_press(act(Action::Settings(Some(item))))
                    .style(move |_, status| button::Style {
                        background: (selected || matches!(status, button::Status::Hovered))
                            .then(|| roles::ink(dark, if selected { 0.05 } else { 0.03 }).into()),
                        text_color: ink,
                        border: iced::Border {
                            radius: 3.0.into(),
                            ..Default::default()
                        },
                        ..Default::default()
                    }),
            );
        }
    }
    menu.into()
}

/// The Agents stage (agent-settings/index.tsx): the header with the agent's tile, its machine and
/// folder, Open chat and the tab bar, then the overview: what it runs and its SOUL.md.
pub(in super::super) fn portal_stage<'a>(app: &'a Mercury) -> Element<'a, Message> {
    use super::super::portal_shell::{mono, page_tabs, roles};
    let state = &app.profiles;
    let dark = app.dark;
    let act = Message::Profile;
    let Some(profile) = state.selected_profile() else {
        return column![
            super::super::portal_shell::page_header(
                tr("Agents"),
                Some(tr("Each one is its own Mercury: own keys, own memory, own sessions.").into()),
                None,
                dark
            ),
            container(
                text(tr("Pick an agent"))
                    .size(15)
                    .color(roles::ink(dark, 0.6))
            )
            .center(Fill)
        ]
        .into();
    };
    let current = current_name();
    let this_window = profile.name == current;
    let connected = app.library.is_some() && app.chat.ready;
    let mut meta = row![
        container(Space::new().width(6).height(6)).style(move |_| ui::panel(
            if connected {
                roles::online(dark)
            } else {
                roles::ink(dark, 0.4)
            },
            3.0,
            None
        )),
        text(tr("This device"))
            .size(13)
            .color(roles::ink(dark, 0.7)),
        text(ui::short(&profile.path.display().to_string(), 56))
            .size(12)
            .font(mono())
            .color(roles::ink(dark, 0.45)),
    ]
    .spacing(8)
    .align_y(Alignment::Center);
    if profile.is_default {
        meta = meta.push(default_chip(dark));
    }
    if profile.is_bot {
        meta = meta.push(text(tr("Bot")).size(12).color(roles::ink(dark, 0.55)));
    }
    if profile.delete_incomplete {
        meta = meta.push(
            text(tr("Delete incomplete"))
                .size(12)
                .color(roles::danger(dark)),
        );
    }
    let open = if profile.delete_incomplete {
        None
    } else if this_window {
        Some(Message::Navigate(super::super::Screen::Chat))
    } else {
        Some(act(Action::Open(profile.name.clone())))
    };
    let brand = super::super::shell_art::accent().fill();
    let open_chat = button(
        container(
            text(if this_window {
                tr("Open chat")
            } else {
                tr("Open in its window")
            })
            .size(14)
            .font(ui::medium()),
        )
        .center_y(Fill),
    )
    .height(40)
    .padding([0, 16])
    .on_press_maybe(open)
    .style(move |_, status| button::Style {
        background: Some(
            (if matches!(status, button::Status::Hovered) {
                roles::over(dark, brand, 0.85)
            } else {
                brand
            })
            .into(),
        ),
        text_color: Color::WHITE,
        border: iced::Border {
            radius: 3.0.into(),
            ..Default::default()
        },
        ..Default::default()
    });
    let mut actions = row![open_chat].spacing(8).align_y(Alignment::Center);
    for (glyph, label, action) in stage_actions(profile) {
        actions = actions.push(icon_button(glyph, label, Some(act(action)), dark));
    }
    let titles = column![
        text(profile.name.clone())
            .size(40)
            .font(crate::appearance::DISPLAY_FONT)
            .line_height(1.1),
        meta
    ]
    .spacing(8)
    .width(Fill);
    let header = row![agent_tile(&profile.name, 56.0, dark), titles, actions]
        .spacing(18)
        .align_y(Alignment::Center);
    let tabs = page_tabs(
        vec![
            (
                tr("Overview"),
                None,
                Some(act(Action::Settings(None))),
                state.settings.is_none(),
            ),
            (
                tr("Settings"),
                None,
                Some(act(Action::Settings(Some(
                    state.settings.unwrap_or(Section::General),
                )))),
                state.settings.is_some(),
            ),
        ],
        dark,
    );
    let page = |body: Element<'a, Message>| -> Element<'a, Message> {
        column![
            container(header).padding(iced::Padding {
                top: 18.0,
                bottom: 24.0,
                ..iced::Padding::ZERO
            }),
            tabs,
            Space::new().height(28),
            body
        ]
        .into()
    };
    if let Some(section) = state.settings {
        return page(settings_body(app, profile, section, this_window));
    }

    let fact = |label: &'static str, value: String| {
        column![
            text(super::super::portal_shell::caption(label))
                .size(10)
                .font(mono())
                .color(roles::ink(dark, 0.45)),
            text(value).size(15)
        ]
        .spacing(6)
        .width(Fill)
    };
    let facts = row![
        fact(
            tr("Model"),
            if profile.model.is_empty() {
                tr("Not set").to_owned()
            } else {
                profile.model.clone()
            }
        ),
        fact(tr("Skills"), profile.skill_count.to_string()),
        fact(tr("Sessions"), profile.sessions.to_string()),
    ]
    .spacing(16);
    let facts = container(facts)
        .padding([16, 18])
        .width(Fill)
        .style(move |_| ui::panel(roles::ink(dark, 0.03), 9.0, Some(roles::ink(dark, 0.07))));
    let soul = soul_editor(app, dark);
    let mut body = column![facts].spacing(28);
    if profile.delete_incomplete {
        let (_, _, finish_label) = delete_copy(profile);
        body = body.push(
            row![
                text(crate::tr_format!(
                    "Deleting {} did not finish; its remaining files are preserved.",
                    "未能完全删除 {}，剩余文件已保留。",
                    "未能完全刪除 {}，剩余檔案已保留。",
                    profile.name
                ))
                .size(13)
                .color(roles::danger(dark))
                .width(Fill),
                button(text(finish_label).size(12))
                    .padding([4, 10])
                    .on_press(act(Action::Delete))
            ]
            .spacing(8)
            .align_y(Alignment::Center),
        );
    }
    if profile.is_bot {
        body = body.push(super::super::bot_screen::hero(
            app,
            &profile.name,
            &profile.path,
        ));
    }
    let mut body = body.push(soul);
    if let Some(name) = &state.renaming {
        body = body.push(
            row![
                text_input("new-name", name)
                    .on_input(move |v| act(Action::RenameValue(v)))
                    .on_submit(act(Action::RenameSave))
                    .size(13)
                    .padding([8, 10])
                    .width(240),
                button(text(tr("Rename")).size(12))
                    .padding([6, 12])
                    .on_press(act(Action::RenameSave)),
                button(text(tr("Cancel")).size(12))
                    .style(ui::quiet_button)
                    .on_press(act(Action::Cancel))
            ]
            .spacing(8)
            .align_y(Alignment::Center),
        );
    }
    if state.deleting {
        let (prompt, label, _) = delete_copy(profile);
        body = body.push(
            row![
                text(prompt)
                    .size(13)
                    .color(roles::ink(dark, 0.7))
                    .width(Fill),
                button(text(tr("Cancel")).size(12))
                    .style(ui::quiet_button)
                    .on_press(act(Action::Cancel)),
                button(text(label).size(12))
                    .padding([6, 12])
                    .style(button::danger)
                    .on_press(act(Action::ConfirmDelete))
            ]
            .spacing(8)
            .align_y(Alignment::Center),
        );
    }
    if let Some(e) = &state.error {
        body = body.push(text(e.clone()).size(13).color(roles::danger(dark)));
    } else if let Some(n) = &state.notice {
        body = body.push(text(n.clone()).size(13).color(roles::ink(dark, 0.55)));
    }
    page(scrollable(body).height(Fill).into())
}
