use super::*;
use iced::widget::column;

pub(super) fn can_discover(state: &State) -> bool {
    !state.busy && !state.url.is_empty() && state.url == state.saved_url && state.token.is_empty()
}

pub(super) fn connectors(app: &Mercury) -> Element<'_, Message> {
    let state = &app.capabilities;
    let p = ui::palette(app.dark);
    let configured = app.library.is_some() && !state.url.is_empty();
    let token_hint = if state.has_token {
        tr("Saved token · enter a replacement")
    } else {
        tr("Bearer token (optional)")
    };
    let input =
        |placeholder: &str, value: &str| text_input(placeholder, value).size(13).padding([7, 10]);
    let mut card = column![
        row![ui::icon("plug", 16, p.accent), column![text(tr("MCP server")).size(15).font(ui::medium()),
            text(tr("Connect a Streamable HTTP MCP server for this profile.")).size(12).color(p.muted)].spacing(2)].spacing(10),
        input("https://example.com/mcp", &state.url).on_input(|s| pressed(Action::Url(s))),
        input(token_hint, &state.token).secure(true).on_input(|s| pressed(Action::Token(s))),
        row![toggler(app.profile_settings.saved.external_memory_connector).size(15)
            .on_toggle(|on| pressed(Action::Toolset("external_memory_connector", on))),
            column![text(tr("Use as external memory provider")).size(13),
                text(tr("Offer this server’s tools only when External (MCP) is selected in Memory & Context.")).size(12).color(p.muted)
            ].spacing(2)].spacing(8).align_y(Alignment::Center),
        row![button(text(tr("Save")).size(12)).padding([5, 12]).on_press(pressed(Action::Save(false))),
            button(text(tr("Discover tools")).size(12)).padding([5, 12]).on_press_maybe((configured && can_discover(state)).then_some(pressed(Action::DiscoverTools))),
            Space::new().width(Fill),
            button(text(tr("Disconnect")).size(12)).padding([5, 12]).style(ui::quiet_button).on_press_maybe(configured.then_some(pressed(Action::Save(true))))].spacing(8),
    ].spacing(12);
    if state.environment && configured {
        card = card.push(
            text(tr("Using the endpoint from MERCURY_MCP_URL."))
                .size(12)
                .color(p.muted),
        );
    }
    if state.busy {
        card = card.push(text(tr("Discovering tools…")).size(12).color(p.muted));
    }
    if !state.tools.is_empty() {
        let mut list = column![
            text(crate::tr_format!(
                "{} tools",
                "{} 个工具",
                "{} 個工具",
                state.tools.len()
            ))
            .size(12)
            .color(p.muted)
        ]
        .spacing(4);
        for name in &state.tools {
            list = list.push(
                row![ui::icon("tools", 12, p.muted), text(name.as_str()).size(13)].spacing(6),
            );
        }
        card = card.push(list);
    }
    let enabled = app.profile_settings.saved.mcp_tools;
    column![
        container(card)
            .padding(18)
            .width(Fill)
            .style(move |_| ui::panel(p.card, 10.0, Some(p.border))),
        row![
            toggler(enabled)
                .size(15)
                .on_toggle(|on| pressed(Action::Toolset("mcp_tools", on))),
            text(tr("Offer MCP tools to Mercury")).size(13)
        ]
        .spacing(8)
        .align_y(Alignment::Center),
    ]
    .spacing(14)
    .into()
}

pub(super) const TOOLSETS: [(&str, &str, &str); 5] = [
    (
        "clock_tools",
        "System clock",
        "Read the local date and time.",
    ),
    (
        "file_tools",
        "Files",
        "List, search, read and write files in the open project.",
    ),
    (
        "skill_tools",
        "Skills",
        "Discover and read installed skills.",
    ),
    (
        "memory_tool",
        "Memory",
        "Use the selected provider’s memory tools.",
    ),
    ("mcp_tools", "MCP", "Tools from the connected MCP server."),
];

pub(super) fn toolsets(app: &Mercury) -> Element<'_, Message> {
    let p = ui::palette(app.dark);
    let saved = &app.profile_settings.saved;
    let specs = tools::tool_specs();
    let mut col = column![text(tr("Switch a toolset off to stop Mercury from requesting its tools. Changes apply to the next message.")).size(12).color(p.muted)].spacing(12);
    for (key, title, blurb) in TOOLSETS {
        let on = serde_json::to_value(saved)
            .ok()
            .and_then(|v| v[key].as_bool())
            .unwrap_or(false);
        let members: Vec<String> = specs
            .iter()
            .filter_map(|s| s["function"]["name"].as_str())
            .filter(|name| {
                let mut probe = serde_json::to_value(saved).unwrap_or_default();
                for (k, _, _) in TOOLSETS {
                    probe[k] = json!(k == key);
                }
                serde_json::from_value::<ProfileSettings>(probe).is_ok_and(|s| s.tool_enabled(name))
            })
            .map(str::to_owned)
            .collect();
        let tools_line = if members.is_empty() {
            String::new()
        } else {
            members.join(" · ")
        };
        col = col.push(
            container(
                row![
                    column![
                        text(tr(title)).size(14).font(ui::medium()),
                        text(tr(blurb)).size(12).color(p.muted),
                        text(tools_line)
                            .size(11)
                            .color(p.muted)
                            .font(iced::Font::MONOSPACE)
                    ]
                    .spacing(3)
                    .width(Fill),
                    toggler(on)
                        .size(16)
                        .on_toggle(move |v| pressed(Action::Toolset(key, v))),
                ]
                .align_y(Alignment::Center),
            )
            .padding(14)
            .width(Fill)
            .style(move |_| ui::panel(p.card, 10.0, Some(p.border))),
        );
    }
    #[cfg(feature = "warlock")]
    {
        let state = &app.capabilities;
        let enabled = saved.warlock.as_ref().is_some_and(|config| config.enabled);
        let mut warlock = column![
            row![
                column![
                    text("Warlock").size(14).font(ui::medium()),
                    text(tr(
                        "Repository indexing, graph queries, and architecture policy"
                    ))
                    .size(12)
                    .color(p.muted)
                ]
                .width(Fill),
                toggler(enabled)
                    .size(16)
                    .on_toggle(|on| pressed(Action::WarlockEnable(on))),
            ]
            .align_y(Alignment::Center),
            row![
                toggler(saved.warlock.as_ref().is_some_and(|config| config.use_mcp))
                    .size(15)
                    .on_toggle(|on| pressed(Action::WarlockUseMcp(on))),
                text(tr("Use MCP for Warlock")).size(13),
            ]
            .spacing(8)
            .align_y(Alignment::Center),
            row![
                text_input(tr("Absolute path to Warlock bundle"), &state.warlock_bundle)
                    .on_input(|value| pressed(Action::WarlockBundle(value)))
                    .size(13)
                    .padding([7, 10])
                    .width(Fill),
                button(text(tr("Save bundle")).size(13))
                    .on_press(pressed(Action::WarlockSaveBundle)),
                button(
                    text(if state.warlock_manual {
                        tr("Hide manual")
                    } else {
                        tr("Manual")
                    })
                    .size(13)
                )
                .on_press(pressed(Action::WarlockManual)),
            ]
            .spacing(8)
            .align_y(Alignment::Center),
        ]
        .spacing(8);
        if state.warlock_manual {
            let manual = mercury_engine::warlock_help(&json!({"topic":"manual"}));
            warlock =
                warlock.push(text(manual["text"].as_str().unwrap_or_default().to_owned()).size(13));
        }
        col = col.push(
            container(warlock)
                .padding(14)
                .width(Fill)
                .style(move |_| ui::panel(p.card, 10.0, Some(p.border))),
        );
    }
    col.into()
}
