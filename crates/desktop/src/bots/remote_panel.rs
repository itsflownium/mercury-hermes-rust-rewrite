use super::*;
use iced::widget::column;

pub(super) fn remote_sidebar(app: &Mercury) -> Element<'_, Message> {
    let state = &app.bots;
    let p = ui::palette(app.dark);
    let mut content = column![
        row![
            text(tr("GATEWAY BOTS"))
                .size(11)
                .font(ui::medium())
                .color(p.muted),
            Space::new().width(Fill),
            button(text(tr("Refresh")).size(11))
                .padding([4, 6])
                .style(ui::quiet_button)
                .on_press(Message::Bot(Action::RemoteRefresh)),
            button(text(tr("New group")).size(11))
                .padding([4, 6])
                .style(ui::quiet_button)
                .on_press(Message::Bot(Action::NewGroup))
        ]
        .align_y(Alignment::Center)
    ]
    .spacing(6);
    if let Some(error) = &state.error {
        content = content.push(text(error).size(12).color(Color::from_rgb8(220, 80, 80)));
    }
    for bot in &state.remote_bots {
        let label = if bot.emoji.is_empty() {
            bot.display_name.clone()
        } else {
            format!("{} {}", bot.emoji, bot.display_name)
        };
        let selected = matches!(&app.chat.roster_audience,Some(mercury_library::RosterAudience::Bot{registration_id,..}) if registration_id==&bot.id);
        content = content.push(
            button(text(label).size(13))
                .padding([6, 8])
                .width(Fill)
                .style(move |theme, status| {
                    let mut style = ui::quiet_button(theme, status);
                    if selected {
                        style.background = Some(
                            Color {
                                a: 0.08,
                                ..p.accent
                            }
                            .into(),
                        );
                    }
                    style
                })
                .on_press(Message::Bot(Action::Open(bot.id.clone()))),
        );
    }
    if !state.remote_groups.is_empty() {
        content = content.push(
            text(tr("GROUP CHATS"))
                .size(11)
                .font(ui::medium())
                .color(p.muted),
        );
    }
    if let Some(note) = unread_note(&state.remote_unread) {
        content = content.push(text(note).size(11).color(p.muted));
    }
    let active_profile = app
        .chat
        .connection()
        .and_then(|connection| connection.route.profile().map(str::to_owned));
    for group in &state.remote_groups {
        let selected = selected_group(group, &app.chat.roster_audience, active_profile.as_deref());
        let mut actions = row![
            button(text(group_label(group, active_profile.as_deref())).size(13))
                .padding([6, 8])
                .width(Fill)
                .style(move |theme, status| {
                    let mut style = ui::quiet_button(theme, status);
                    if selected {
                        style.background = Some(
                            Color {
                                a: 0.08,
                                ..p.accent
                            }
                            .into(),
                        );
                    }
                    style
                })
                .on_press(Message::Bot(Action::OpenGroup(
                    group.id.clone(),
                    group.profile.clone()
                )))
        ];
        if same_profile(group, active_profile.as_deref()) {
            actions = actions
                .push(
                    button(text(tr("Edit")).size(11))
                        .padding([4, 6])
                        .style(ui::quiet_button)
                        .on_press(Message::Bot(Action::EditGroup(
                            group.id.clone(),
                            group.profile.clone(),
                        ))),
                )
                .push(
                    button(text(tr("Delete")).size(11))
                        .padding([4, 6])
                        .style(ui::quiet_button)
                        .on_press(Message::Bot(Action::DeleteGroup(
                            group.id.clone(),
                            group.profile.clone(),
                        ))),
                );
        }
        content = content.push(actions.align_y(Alignment::Center));
    }
    if state.remote_bots.is_empty() && state.remote_groups.is_empty() && state.error.is_none() {
        content = content.push(
            text(tr("No accessible bots or groups."))
                .size(12)
                .color(p.muted),
        );
    }
    scrollable(container(content).padding([8, 10]))
        .height(Fill)
        .into()
}

pub(super) fn remote_view(app: &Mercury) -> Element<'_, Message> {
    let state = &app.bots;
    let p = ui::palette(app.dark);
    let mut body = column![].spacing(14).max_width(720);
    if let Some(error) = &state.error {
        body = body.push(text(error).size(12).color(Color::from_rgb8(220, 80, 80)));
    }
    if let Some((name, members)) = &state.group_form {
        body = body
            .push(
                text(if state.remote_editing.is_some() {
                    tr("Edit group")
                } else {
                    tr("New group")
                })
                .size(20)
                .font(ui::medium()),
            )
            .push(
                text_input(tr("Group name"), name)
                    .size(13)
                    .padding(8)
                    .on_input(|v| Message::Bot(Action::GroupName(v))),
            )
            .push(text(tr("Bot members")).size(12).font(ui::medium()));
        for bot in &state.remote_bots {
            let id = bot.id.clone();
            body = body.push(
                iced::widget::checkbox(members.contains(&id))
                    .label(bot.display_name.clone())
                    .on_toggle(move |on| Message::Bot(Action::GroupMember(id.clone(), on)))
                    .text_size(13),
            );
        }
        body = body.push(
            row![
                button(text(tr("Cancel")).size(12))
                    .style(ui::quiet_button)
                    .on_press(Message::Bot(Action::Cancel)),
                button(
                    text(if state.remote_busy {
                        tr("Saving…")
                    } else {
                        tr("Save group")
                    })
                    .size(12)
                )
                .padding([6, 12])
                .on_press_maybe(
                    (!state.remote_busy
                        && !name.trim().is_empty()
                        && (2..=32).contains(&members.len()))
                    .then_some(Message::Bot(Action::SaveGroup))
                )
            ]
            .spacing(8),
        );
    } else if let Some(key) = &state.remote_deleting {
        let name = state
            .remote_groups
            .iter()
            .find(|group| group.id == key.id && group.profile == key.profile)
            .map(|group| group.name.as_str())
            .unwrap_or(tr("group"));
        body = body
            .push(
                text(crate::tr_format!(
                    "Delete {name}?",
                    "确定删除{name}吗？",
                    "確定刪除{name}嗎？"
                ))
                .size(20)
                .font(ui::medium()),
            )
            .push(
                row![
                    button(text(tr("Cancel")).size(12))
                        .style(ui::quiet_button)
                        .on_press(Message::Bot(Action::Cancel)),
                    button(text(tr("Delete group")).size(12))
                        .padding([6, 12])
                        .on_press_maybe(
                            (!state.remote_busy).then_some(Message::Bot(Action::ConfirmDelete))
                        )
                ]
                .spacing(8),
            );
    } else {
        body = body.push(
            text(tr("Select a gateway bot or group from the roster."))
                .size(13)
                .color(p.muted),
        );
    }
    scrollable(container(body).padding([28, 40]).center_x(Fill))
        .height(Fill)
        .into()
}
