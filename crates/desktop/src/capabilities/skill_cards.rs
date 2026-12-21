use super::*;
use iced::widget::column;

pub(super) fn skills(app: &Mercury) -> Element<'_, Message> {
    let state = &app.capabilities;
    let p = ui::palette(app.dark);
    if let Some(id) = &state.detail {
        return detail(app, id);
    }
    if review::is_open(app) {
        return review::detail(app);
    }
    let all_on = !state.status.installed.is_empty() && state.status.disabled.is_empty();
    let bulk = row![
        text(tr("All")).size(12).color(p.muted),
        toggler(all_on)
            .size(15)
            .on_toggle(|on| pressed(Action::EnableAll(on)))
    ]
    .spacing(6)
    .align_y(Alignment::Center);
    let mut col = column![search_bar(
        tr("Search skills…"),
        &state.search,
        p,
        bulk.into()
    )]
    .spacing(14);
    if let Some(shelf) = review::shelf(app) {
        col = col.push(shelf);
    }
    if !state.loaded {
        return col
            .push(
                container(
                    text(if state.loading {
                        tr("Loading the skills catalog…")
                    } else {
                        tr("The skills catalog is unavailable.")
                    })
                    .size(13)
                    .color(p.muted),
                )
                .padding(30)
                .center_x(Fill),
            )
            .into();
    }
    let sort_options = [Sort::Featured, Sort::Name, Sort::Installed];
    let selected_source = state
        .sources
        .iter()
        .find(|f| {
            f.value.as_deref() == state.source.as_deref()
                || (f.value.is_none() && state.source.is_none())
        })
        .cloned();
    let selected_category = state
        .categories
        .iter()
        .find(|f| f.value == state.category)
        .cloned();
    let filters = row![
        pick_list(state.sources.clone(), selected_source, |f| pressed(
            Action::Source(f)
        ))
        .text_size(12)
        .padding([5, 9]),
        pick_list(state.categories.clone(), selected_category, |f| pressed(
            Action::Category(f)
        ))
        .text_size(12)
        .padding([5, 9]),
        row![
            toggler(state.installed_only)
                .size(15)
                .on_toggle(|on| pressed(Action::InstalledOnly(on))),
            text(tr("Installed")).size(12)
        ]
        .spacing(6)
        .align_y(Alignment::Center),
        Space::new().width(Fill),
        pick_list(sort_options, Some(state.sort), |s| pressed(Action::SortBy(
            s
        )))
        .text_size(12)
        .padding([5, 9]),
    ]
    .spacing(10)
    .align_y(Alignment::Center);
    col = col.push(filters);
    if narrowed(state) {
        let rows = filtered(state);
        if rows.is_empty() {
            return col
                .push(
                    column![
                        text(tr("No skills match")).size(15),
                        text(tr("Try another search or clear the filters."))
                            .size(12)
                            .color(p.muted),
                        button(text(tr("Clear filters")).size(12))
                            .on_press(pressed(Action::ClearFilters))
                    ]
                    .spacing(8)
                    .align_x(Alignment::Center)
                    .width(Fill)
                    .padding(30),
                )
                .into();
        }
        col = col.push(
            text(crate::tr_format!(
                "{} skills",
                "{} 项技能",
                "{} 項技能",
                fmt_count(rows.len())
            ))
            .size(12)
            .color(p.muted),
        );
        col = col.push(grid(app, rows.iter().take(state.limit).copied().collect()));
        if rows.len() > state.limit {
            col = col.push(
                container(
                    button(text(tr("More")).size(12))
                        .on_press(pressed(Action::More))
                        .style(ui::quiet_button),
                )
                .center_x(Fill),
            );
        }
        return col.into();
    }
    // Discover: featured carousel, project skills, installed, then official shelves.
    let picks = featured();
    if !picks.is_empty() {
        col = col
            .push(text(tr("Discover Skills")).size(17).font(ui::medium()))
            .push(hero(app, picks[state.hero % picks.len()], picks.len()));
    }
    if !state.local.is_empty() {
        let mut list = column![section(
            tr("In this project"),
            tr("Skills found in the open project folder."),
            None,
            p
        )]
        .spacing(8);
        for skill in &state.local {
            list = list.push(
                container(
                    column![
                        text(skill["name"].as_str().unwrap_or_default().to_owned())
                            .size(14)
                            .font(ui::medium()),
                        text(skill["description"].as_str().unwrap_or_default().to_owned())
                            .size(12)
                            .color(p.muted)
                    ]
                    .spacing(3),
                )
                .padding(12)
                .width(Fill)
                .style(move |_| ui::panel(p.card, 10.0, Some(p.border))),
            );
        }
        col = col.push(list);
    }
    let installed_rows: Vec<&Entry> = skill_catalog::entries()
        .iter()
        .filter(|e| installed(state, e) && e.featured == 0)
        .collect();
    if !installed_rows.is_empty() {
        col = col
            .push(section(
                tr("Installed"),
                tr("Skills Mercury can use now. Switch one off to hide it from the agent."),
                Some(Action::InstalledOnly(true)),
                p,
            ))
            .push(grid(app, installed_rows.into_iter().take(SHELF).collect()));
    }
    let mut shelves: Vec<(&str, Vec<&Entry>)> = Vec::new();
    for e in skill_catalog::entries()
        .iter()
        .filter(|e| e.source == "optional")
    {
        match shelves.iter_mut().find(|(c, _)| *c == e.category) {
            Some((_, v)) => v.push(e),
            None => shelves.push((&e.category, vec![e])),
        }
    }
    shelves.sort_by(|a, b| b.1.len().cmp(&a.1.len()));
    for (category, items) in shelves.into_iter().take(6) {
        let facet = facet(category, items.len());
        col = col
            .push(section(
                category,
                &crate::tr_format!(
                    "Official skills for {}.",
                    "适用于 {} 的官方技能。",
                    "適用於 {} 的官方技能。",
                    category.to_lowercase()
                ),
                Some(Action::Category(facet)),
                p,
            ))
            .push(grid(app, items.into_iter().take(SHELF).collect()));
    }
    col = col.push(
        container(
            button(
                text(crate::tr_format!(
                    "Browse all {} skills",
                    "浏览全部 {} 项技能",
                    "瀏覽全部 {} 項技能",
                    fmt_count(skill_catalog::entries().len())
                ))
                .size(13),
            )
            .padding([8, 14])
            .on_press(pressed(Action::SortBy(Sort::Name))),
        )
        .center_x(Fill),
    );
    col.into()
}

pub(super) fn fmt_count(n: usize) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    out
}

pub(super) fn section<'a>(
    title: &str,
    blurb: &str,
    see_all: Option<Action>,
    p: ui::Palette,
) -> Element<'a, Message> {
    let mut head = row![
        column![
            text(title.to_owned()).size(16).font(ui::medium()),
            text(blurb.to_owned()).size(12).color(p.muted)
        ]
        .spacing(2),
        Space::new().width(Fill)
    ]
    .align_y(Alignment::End);
    if let Some(action) = see_all {
        head = head.push(
            button(
                row![
                    text(tr("See all")).size(12).color(p.accent),
                    ui::icon("chevron-right", 11, p.accent)
                ]
                .spacing(3)
                .align_y(Alignment::Center),
            )
            .on_press(pressed(action))
            .style(ui::quiet_button),
        );
    }
    container(head)
        .padding(iced::Padding {
            top: 10.0,
            ..Default::default()
        })
        .into()
}

pub(super) fn hero(
    app: &Mercury,
    entry: &'static Entry,
    count: usize,
) -> Element<'static, Message> {
    let state = &app.capabilities;
    let p = ui::palette(app.dark);
    let backdrop: Element<'static, Message> = match artwork(entry) {
        Some(handle) => image(handle)
            .content_fit(ContentFit::Fill)
            .width(Fill)
            .height(260)
            .into(),
        None => container(Space::new().width(Fill).height(260))
            .style(move |_| {
                ui::panel(
                    Color {
                        a: 0.85,
                        ..p.accent
                    },
                    0.0,
                    None,
                )
            })
            .into(),
    };
    let shade = container(Space::new().width(Fill).height(260)).style(|_| container::Style {
        background: Some(iced::Background::Gradient(iced::Gradient::Linear(
            iced::gradient::Linear::new(0.0)
                .add_stop(
                    0.0,
                    Color {
                        a: 0.78,
                        ..Color::BLACK
                    },
                )
                .add_stop(0.65, Color::TRANSPARENT),
        ))),
        ..Default::default()
    });
    let action: Element<'static, Message> = install_control(state, entry, true, p);
    let info = column![
        text(tr("FEATURED"))
            .size(10)
            .font(ui::medium())
            .color(Color {
                a: 0.8,
                ..Color::WHITE
            }),
        text(entry.name.clone())
            .size(26)
            .font(ui::medium())
            .color(Color::WHITE),
        text(clip(&entry.description, 140)).size(13).color(Color {
            a: 0.9,
            ..Color::WHITE
        }),
        row![
            action,
            button(text(tr("Details")).size(12).color(Color::WHITE))
                .padding([5, 12])
                .on_press(pressed(Action::Open(entry.id.clone())))
                .style(|_, _| button::Style {
                    background: Some(
                        Color {
                            a: 0.18,
                            ..Color::WHITE
                        }
                        .into()
                    ),
                    text_color: Color::WHITE,
                    border: Border {
                        radius: 6.0.into(),
                        ..Default::default()
                    },
                    ..Default::default()
                })
        ]
        .spacing(8),
    ]
    .spacing(6)
    .max_width(520);
    let arrow = |glyph: &'static str, step: isize| {
        button(ui::icon(glyph, 14, Color::WHITE))
            .padding(6)
            .on_press(pressed(Action::Hero(step)))
            .style(|_, _| button::Style {
                background: Some(
                    Color {
                        a: 0.25,
                        ..Color::BLACK
                    }
                    .into(),
                ),
                text_color: Color::WHITE,
                border: Border {
                    radius: 14.0.into(),
                    ..Default::default()
                },
                ..Default::default()
            })
    };
    let mut dots = row![].spacing(5);
    for i in 0..count {
        let on = i == state.hero % count;
        dots = dots.push(
            container(Space::new().width(if on { 16 } else { 6 }).height(6)).style(move |_| {
                ui::panel(
                    Color {
                        a: if on { 1.0 } else { 0.5 },
                        ..Color::WHITE
                    },
                    3.0,
                    None,
                )
            }),
        );
    }
    let overlay = column![
        row![
            Space::new().width(Fill),
            arrow("chevron-left", -1),
            arrow("chevron-right", 1)
        ]
        .spacing(6),
        Space::new().height(Fill),
        row![info, Space::new().width(Fill), dots].align_y(Alignment::End),
    ]
    .padding(20)
    .height(260);
    container(stack![backdrop, shade, overlay])
        .width(Fill)
        .height(260)
        .clip(true)
        .style(move |_| container::Style {
            border: Border {
                radius: 12.0.into(),
                width: 1.0,
                color: p.border,
            },
            ..Default::default()
        })
        .into()
}

pub(super) fn clip(value: &str, max: usize) -> String {
    let flat = value.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() <= max {
        flat
    } else {
        format!(
            "{}…",
            flat.chars().take(max - 1).collect::<String>().trim_end()
        )
    }
}

pub(super) fn install_control(
    state: &State,
    entry: &'static Entry,
    prominent: bool,
    p: ui::Palette,
) -> Element<'static, Message> {
    if installed(state, entry) {
        let on = enabled(state, entry);
        let id = entry.id.clone();
        return row![
            text(if on { tr("On") } else { tr("Off") })
                .size(11)
                .color(if prominent { Color::WHITE } else { p.muted }),
            toggler(on)
                .size(15)
                .on_toggle(move |v| pressed(Action::Enable(id.clone(), v)))
        ]
        .spacing(5)
        .align_y(Alignment::Center)
        .into();
    }
    if state.installing.contains(&entry.id) {
        return text(tr("Installing…"))
            .size(12)
            .color(if prominent { Color::WHITE } else { p.muted })
            .into();
    }
    if !skill_catalog::can_install(&entry.id) {
        return button(
            row![
                text(tr("Get")).size(12),
                ui::icon("link-external", 11, p.accent)
            ]
            .spacing(4),
        )
        .padding([4, 10])
        .on_press_maybe((!entry.docs.is_empty()).then(|| Message::Link(entry.docs.clone())))
        .style(ui::quiet_button)
        .into();
    }
    button(
        row![
            ui::icon("add", 12, Color::WHITE),
            text(tr("Install")).size(12).color(Color::WHITE)
        ]
        .spacing(4)
        .align_y(Alignment::Center),
    )
    .padding([4, 10])
    .on_press(pressed(Action::Install(entry.id.clone())))
    .style(move |_, status| button::Style {
        background: Some(
            Color {
                a: if status == button::Status::Hovered {
                    0.85
                } else {
                    1.0
                },
                ..p.accent
            }
            .into(),
        ),
        text_color: Color::WHITE,
        border: Border {
            radius: 6.0.into(),
            ..Default::default()
        },
        ..Default::default()
    })
    .into()
}

pub(super) fn card(app: &Mercury, entry: &'static Entry) -> Element<'static, Message> {
    let state = &app.capabilities;
    let p = ui::palette(app.dark);
    let chip = |label: String| {
        container(text(label).size(10).color(p.muted))
            .padding([2, 6])
            .style(move |_| ui::panel(p.secondary, 4.0, None))
    };
    let mut tags = row![chip(source_label(&entry.source).to_owned())].spacing(5);
    if !entry.category.is_empty() && entry.category != "Other" {
        tags = tags.push(chip(entry.category.clone()));
    }
    let byline = if entry.author.is_empty() {
        String::new()
    } else {
        format!(
            "{}{}",
            clip(&entry.author, 28),
            if entry.version.is_empty() {
                String::new()
            } else {
                format!(" · v{}", entry.version)
            }
        )
    };
    let content = column![
        tags,
        text(entry.name.clone()).size(14).font(ui::medium()),
        text(clip(&entry.description, 120))
            .size(12)
            .color(p.muted)
            .height(Length::Fixed(48.0)),
        row![
            text(byline).size(11).color(p.muted),
            Space::new().width(Fill),
            install_control(state, entry, false, p)
        ]
        .align_y(Alignment::Center),
    ]
    .spacing(7);
    button(content)
        .padding(14)
        .width(Fill)
        .on_press(pressed(Action::Open(entry.id.clone())))
        .style(move |_, status| button::Style {
            background: Some(p.card.into()),
            text_color: p.foreground,
            border: Border {
                radius: 10.0.into(),
                width: 1.0,
                color: if status == button::Status::Hovered {
                    Color { a: 0.5, ..p.accent }
                } else {
                    p.border
                },
            },
            ..Default::default()
        })
        .into()
}

pub(super) fn grid(app: &Mercury, entries: Vec<&'static Entry>) -> Element<'static, Message> {
    let mut rows = column![].spacing(12);
    for chunk in entries.chunks(3) {
        let mut line = row![].spacing(12);
        for entry in chunk {
            line = line.push(container(card(app, entry)).width(Fill));
        }
        for _ in chunk.len()..3 {
            line = line.push(Space::new().width(Fill));
        }
        rows = rows.push(line);
    }
    rows.into()
}

pub(super) fn detail<'a>(app: &'a Mercury, id: &'a str) -> Element<'a, Message> {
    let state = &app.capabilities;
    let p = ui::palette(app.dark);
    let back = button(
        row![
            ui::icon("chevron-left", 12, p.muted),
            text(tr("Skills")).size(12).color(p.muted)
        ]
        .spacing(4)
        .align_y(Alignment::Center),
    )
    .on_press(pressed(Action::CloseDetail))
    .style(ui::quiet_button);
    let Some(entry) = skill_catalog::entries().iter().find(|e| e.id == id) else {
        return column![
            back,
            text(tr("This skill is no longer in the catalog.")).size(13)
        ]
        .spacing(12)
        .into();
    };
    let mut meta = column![].spacing(4);
    for (label, value) in [
        (tr("Source"), source_label(&entry.source).to_owned()),
        (tr("Category"), entry.category.clone()),
        (tr("Author"), entry.author.clone()),
        (tr("Version"), entry.version.clone()),
        (tr("Platforms"), entry.platforms.join(", ")),
    ] {
        if !value.is_empty() {
            meta = meta.push(row![
                text(label).size(12).color(p.muted).width(90),
                text(value).size(12)
            ]);
        }
    }
    let mut actions = row![install_control(state, entry, false, p)]
        .spacing(8)
        .align_y(Alignment::Center);
    if installed(state, entry) && entry.source != "built-in" {
        actions = actions.push(
            button(text(tr("Remove")).size(12))
                .padding([4, 10])
                .on_press(pressed(Action::Remove(entry.id.clone())))
                .style(ui::quiet_button),
        );
    }
    if !entry.docs.is_empty() {
        actions = actions.push(
            button(
                row![
                    text(tr("Documentation")).size(12).color(p.accent),
                    ui::icon("link-external", 11, p.accent)
                ]
                .spacing(4),
            )
            .on_press(Message::Link(entry.docs.clone()))
            .style(ui::quiet_button),
        );
    }
    let doc: Element<'a, Message> = match &state.document {
        Some(doc) => container(text(doc.as_str()).size(12).font(iced::Font::MONOSPACE))
            .padding(14)
            .width(Fill)
            .style(move |_| ui::panel(p.secondary, 8.0, Some(p.border)))
            .into(),
        None => text(if installed(state, entry) {
            tr("The skill document is not stored locally.")
        } else {
            tr("Install this skill to read its full instructions here.")
        })
        .size(12)
        .color(p.muted)
        .into(),
    };
    let mut col = column![back];
    if let Some(art) = artwork(entry) {
        col = col.push(
            container(
                image(art)
                    .content_fit(ContentFit::Fill)
                    .width(Fill)
                    .height(220),
            )
            .clip(true)
            .style(|_| container::Style {
                border: Border {
                    radius: 10.0.into(),
                    ..Default::default()
                },
                ..Default::default()
            }),
        );
    }
    col.push(text(entry.name.clone()).size(24).font(ui::medium()))
        .push(text(entry.description.clone()).size(14).color(p.muted))
        .push(actions)
        .push(rule::horizontal(1))
        .push(meta)
        .push(doc)
        .spacing(14)
        .into()
}
