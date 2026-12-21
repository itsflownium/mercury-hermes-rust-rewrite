use super::*;
use iced::widget::column;

/// Whether a row's gateway is live in this window. One tunnel exists at a time,
/// so only the SSH row it was opened for reads as connected; Remote rows ask the
/// pool.
pub(super) fn row_connected(
    gateway: &Gateway,
    tunnel_open: bool,
    live: (Mode, &Ssh),
    remote_open: bool,
) -> bool {
    match gateway.mode {
        Mode::Remote => remote_open,
        Mode::Ssh => tunnel_open && live.0 == Mode::Ssh && live.1 == &gateway.ssh,
        Mode::Cloud | Mode::Local => false,
    }
}

pub(super) fn row_in_use(active: Option<&str>, id: &str) -> bool {
    active == Some(id)
}

/// `connection-display.ts` shows the filter at eight rows, and keeps it while it
/// narrows the list so a person can always clear it.
pub(super) fn shows_gateway_search(rows: usize, filter: &str) -> bool {
    rows >= SEARCH_THRESHOLD || !filter.trim().is_empty()
}

/// Upstream keeps Local anchored first and every other gateway in one stable,
/// human-readable order (`connection-display.ts`). The filter matches every word
/// against what a row shows, so "box 22" finds this row without its label.
pub(super) fn ordered_rows(registry: &Registry, filter: &str) -> Vec<Gateway> {
    let needles: Vec<String> = filter.split_whitespace().map(str::to_lowercase).collect();
    let mut rows: Vec<Gateway> = registry
        .gateways
        .iter()
        .filter(|gateway| {
            if needles.is_empty() {
                return true;
            }
            let kind = match gateway.mode {
                Mode::Local => "local",
                Mode::Remote => "remote",
                Mode::Cloud => "cloud",
                Mode::Ssh => "ssh",
            };
            let haystack = format!(
                "{} {} {kind} {} {} {}",
                gateway.label,
                gateway.target(),
                gateway.ssh.user,
                gateway.ssh.key,
                gateway.url
            )
            .to_lowercase();
            needles
                .iter()
                .all(|needle| haystack.contains(needle.as_str()))
        })
        .cloned()
        .collect();
    rows.sort_by(|left, right| {
        (left.mode != Mode::Local)
            .cmp(&(right.mode != Mode::Local))
            .then_with(|| left.label.to_lowercase().cmp(&right.label.to_lowercase()))
            .then_with(|| left.id.cmp(&right.id))
    });
    rows
}

pub(super) fn segment<'a>(
    label: &'static str,
    active: bool,
    message: Message,
    p: ui::Palette,
) -> Element<'a, Message> {
    button(container(text(label).size(13)).center_x(Fill))
        .width(Fill)
        .padding([7, 10])
        .on_press(message)
        .style(move |_, status| button::Style {
            background: Some(
                if active {
                    p.ink(0.10)
                } else if status == button::Status::Hovered {
                    p.ink(0.04)
                } else {
                    Color::TRANSPARENT
                }
                .into(),
            ),
            text_color: if active { p.foreground } else { p.muted },
            border: iced::Border {
                radius: 3.0.into(),
                ..Default::default()
            },
            ..Default::default()
        })
        .into()
}

pub(super) fn provider_card(state: &State, dark: bool) -> Element<'_, Message> {
    let p = ui::palette(dark);
    let form = &state.provider;
    let key_hint = if form.has_key {
        tr("saved · paste to replace")
    } else {
        tr("Paste API key")
    };
    let field = |placeholder: &'static str,
                 value: &str,
                 action: fn(String) -> Action|
     -> Element<'_, Message> {
        text_input(placeholder, value)
            .size(13)
            .padding([7, 10])
            .width(280)
            .style(settings::field_style(dark))
            .on_input(move |v| Message::Connection(action(v)))
            .into()
    };
    let rows = vec![
        settings::card_row(
            tr("Provider base URL"),
            tr("The endpoint the remote gateway uses for model calls. HTTPS, or HTTP on loopback."),
            field(
                "https://api.example.com/v1",
                &form.base_url,
                Action::ProviderBaseUrl,
            ),
            dark,
        ),
        settings::card_row(
            tr("Model"),
            tr("The default model for new and idle remote sessions."),
            field("model-id", &form.model, Action::ProviderModel),
            dark,
        ),
        settings::card_row(
            tr("API key"),
            tr(
                "Stored on the remote gateway and never returned. Leave blank to keep the saved key.",
            ),
            text_input(key_hint, &form.api_key)
                .secure(true)
                .size(13)
                .padding([7, 10])
                .width(280)
                .style(settings::field_style(dark))
                .on_input(|v| Message::Connection(Action::ProviderApiKey(v)))
                .into(),
            dark,
        ),
    ];
    let busy = form.loading || form.saving;
    let controls = row![
        button(
            text(if form.loading {
                tr("Loading…")
            } else {
                tr("Load")
            })
            .size(12)
        )
        .padding([5, 10])
        .style(ui::quiet_button)
        .on_press_maybe((!busy).then_some(Message::Connection(Action::ProviderLoad))),
        button(
            text(if form.saving {
                tr("Saving…")
            } else {
                tr("Save provider")
            })
            .size(12)
        )
        .padding([5, 12])
        .on_press_maybe((!busy).then_some(Message::Connection(Action::ProviderSave))),
    ]
    .spacing(8)
    .align_y(Alignment::Center);
    let mut card = column![
        settings::section_title(tr("Remote provider"), dark),
        settings::card(rows, dark),
        controls,
    ]
    .spacing(8);
    if let Some(result) = &form.result {
        card = card.push(
            text(match result {
                Ok(message) | Err(message) => message.as_str(),
            })
            .size(12)
            .color(if result.is_ok() {
                p.accent
            } else {
                Color::from_rgb8(232, 98, 98)
            }),
        );
    } else if !form.source.is_empty() {
        let source = if form.source == "profile" {
            tr("saved profile")
        } else {
            &form.source
        };
        card = card.push(
            text(crate::tr_format!(
                "Loaded from {source}. The key is not shown.",
                "已从{source}加载。不显示密钥。",
                "已從{source}載入。不顯示金鑰。"
            ))
            .size(12)
            .color(p.muted),
        );
    } else {
        card = card.push(
            text(tr("Load the current provider or enter one and save it."))
                .size(12)
                .color(p.muted),
        );
    }
    card.into()
}

/// Show each saved gateway under its own identity, including which one is active.
pub(super) fn saved_connections(app: &Mercury) -> Element<'_, Message> {
    let state = &app.connections;
    let dark = app.dark;
    let active_row = state.config.registry.active.clone();
    let mut saved_rows: Vec<Element<'_, Message>> = Vec::new();
    for entry in ordered_rows(&state.config.registry, &state.filter) {
        let entry = &entry;
        let id = entry.id.clone();
        let remote_open = app
            .gateway_pool
            .iter()
            .filter(|(route, _)| saved_route_matches(route, &entry.url))
            .any(|(_, connection)| connection.is_open());
        let connected = row_connected(
            entry,
            state.tunnel.is_some(),
            (state.config.mode, &state.config.ssh),
            remote_open,
        );
        if state
            .renaming
            .as_ref()
            .is_some_and(|(renaming, _)| *renaming == id)
        {
            let draft = state
                .renaming
                .as_ref()
                .map(|(_, draft)| draft.clone())
                .unwrap_or_default();
            saved_rows.push(
                container(
                    row![
                        text_input(tr("Name this connection"), &draft)
                            .size(13)
                            .padding([7, 10])
                            .width(Length::Fill)
                            .style(settings::field_style(dark))
                            .on_input(|v| Message::Connection(Action::RenameInput(v))),
                        button(text(tr("Rename")).size(13))
                            .padding([7, 12])
                            .on_press(Message::Connection(Action::RenameCommit)),
                        button(text(tr("Cancel")).size(13))
                            .padding([7, 12])
                            .style(ui::quiet_button)
                            .on_press(Message::Connection(Action::RenameCancel)),
                    ]
                    .spacing(8)
                    .align_y(Alignment::Center),
                )
                .padding([10, 16])
                .into(),
            );
            continue;
        }
        let mut detail = format!(
            "{} · {}",
            match entry.mode {
                Mode::Local => tr("Local"),
                Mode::Remote => tr("Remote"),
                Mode::Cloud => tr("Cloud"),
                Mode::Ssh => "SSH",
            },
            entry.target()
        );
        if row_in_use(active_row.as_deref(), &id) {
            detail.push_str(tr(" · In use"));
        }
        detail.push_str(if connected {
            tr(" · Connected")
        } else {
            tr(" · Disconnected")
        });
        let dial = |label: &'static str, action: Action| {
            button(text(label).size(12))
                .padding([5, 10])
                .on_press(Message::Connection(action))
        };
        let mut controls = row![].spacing(6);
        match entry.mode {
            Mode::Remote | Mode::Ssh => {
                controls = controls
                    .push(
                        button(text(tr("Test")).size(12))
                            .padding([5, 10])
                            .style(ui::quiet_button)
                            .on_press(Message::Connection(Action::TestSaved(id.clone()))),
                    )
                    .push(dial(
                        if connected {
                            tr("Disconnect")
                        } else {
                            tr("Connect")
                        },
                        if connected {
                            Action::DisconnectSaved(id.clone())
                        } else {
                            Action::ConnectSaved(id.clone())
                        },
                    ));
            }
            Mode::Cloud | Mode::Local => {}
        }
        if !row_in_use(active_row.as_deref(), &id) {
            controls = controls.push(dial(tr("Use"), Action::UseSaved(id.clone())));
        }
        controls = controls
            .push(
                button(text(tr("Rename")).size(12))
                    .padding([5, 10])
                    .style(ui::quiet_button)
                    .on_press(Message::Connection(Action::RenameStart(id.clone()))),
            )
            .push(
                button(text(tr("Remove")).size(12))
                    .padding([5, 10])
                    .style(ui::quiet_button)
                    .on_press(Message::Connection(Action::RemoveSaved(id.clone()))),
            );
        saved_rows.push(settings::card_row_owned(
            entry.label.clone(),
            detail,
            controls.into(),
            dark,
        ));
    }
    saved_rows.push(
        container(
            row![
                text_input(
                    tr("Name this connection (blank names it after its host)"),
                    &state.name
                )
                .size(13)
                .padding([7, 10])
                .width(Length::Fill)
                .style(settings::field_style(dark))
                .on_input(|v| Message::Connection(Action::SaveAs(v))),
                button(text(tr("Save connection")).size(13))
                    .padding([7, 12])
                    .on_press(Message::Connection(Action::SaveNamed)),
            ]
            .spacing(8)
            .align_y(Alignment::Center),
        )
        .padding([12, 16])
        .into(),
    );
    if shows_gateway_search(state.config.registry.gateways.len(), &state.filter) {
        // Keep the field while it narrows the list, even if a removal drops the
        // count below the threshold, or the filter would apply with no way to
        // clear it.
        saved_rows.insert(
            0,
            container(
                text_input(tr("Search gateways"), &state.filter)
                    .size(13)
                    .padding([7, 10])
                    .width(Length::Fill)
                    .style(settings::field_style(dark))
                    .on_input(|v| Message::Connection(Action::Filter(v))),
            )
            .padding([12, 16])
            .into(),
        );
    }
    settings::card(saved_rows, dark)
}

pub(super) fn diagnostics_card(
    connection: Mode,
    ready: bool,
    dark: bool,
) -> Element<'static, Message> {
    let copy = button(text(tr("Copy")).size(13))
        .padding([7, 12])
        .on_press_with(move || Message::Copy(diagnostic_snapshot(connection, ready)));
    let open = button(text(tr("Open logs")).size(13))
        .padding([7, 12])
        .on_press(Message::Connection(Action::OpenLogs));
    settings::card(
        vec![
            settings::card_row(
                tr("Copy diagnostics"),
                tr(
                    "Copy the app version, system type, connection mode, chat readiness and startup timings.",
                ),
                copy.into(),
                dark,
            ),
            settings::card_row(
                tr("Open logs"),
                tr(
                    "Reveal the desktop data folder in your file manager — useful when the gateway fails to start.",
                ),
                open.into(),
                dark,
            ),
        ],
        dark,
    )
}

/// Build the export solely from in-memory, typed fields. Never copy a file
/// from a writable profile or pass a free-form error through to the clipboard.
pub(super) fn diagnostic_snapshot(connection: Mode, chat_ready: bool) -> String {
    use std::env::consts::{ARCH, OS};
    serde_json::json!({
        "version": crate::updates::current(),
        "os": OS,
        "arch": ARCH,
        "connection": connection,
        "chat_ready": chat_ready,
        "startup_ms": crate::startup::milestones(),
    })
    .to_string()
}

/// Settings › Gateways › Hermes Cloud: "Your agents".
pub(super) fn cloud_agents(state: &State, dark: bool) -> Element<'_, Message> {
    use mercury_engine::portal::CloudDiscovery;
    let p = super::super::ui::palette(dark);
    let mut header = row![
        text(tr("Your agents"))
            .size(13)
            .font(super::super::ui::medium()),
        Space::new().width(Fill)
    ]
    .spacing(6)
    .align_y(iced::Alignment::Center);
    if state.cloud_org.is_some() {
        header = header.push(
            button(text(tr("Change org")).size(12))
                .padding([3, 8])
                .style(super::super::ui::quiet_button)
                .on_press(Message::Connection(Action::CloudDiscover(None))),
        );
    }
    header = header.push(
        button(
            text(if state.cloud_loading {
                tr("Loading…")
            } else {
                tr("Refresh")
            })
            .size(12),
        )
        .padding([3, 8])
        .style(super::super::ui::quiet_button)
        .on_press_maybe(
            (!state.cloud_loading)
                .then(|| Message::Connection(Action::CloudDiscover(state.cloud_org.clone()))),
        ),
    );
    let mut col = column![header].spacing(8);
    match &state.cloud {
        _ if state.cloud_loading => {
            col = col.push(text(tr("Loading your agents…")).size(12).color(p.muted))
        }
        None => {}
        Some(Err(e)) => col = col.push(text(e.clone()).size(12).color(p.muted)),
        Some(Ok(CloudDiscovery::PickOrg(orgs))) => {
            col = col.push(text(tr("Choose an organization")).size(12).color(p.muted));
            let rows = orgs
                .iter()
                .map(|o| {
                    settings::card_row_owned(
                        o.name.clone(),
                        crate::tr_format!("Role: {}", "角色：{}", "角色：{}", o.role),
                        button(text(tr("Select")).size(12))
                            .padding([5, 12])
                            .on_press(Message::Connection(Action::CloudDiscover(Some(
                                o.slug.clone().unwrap_or(o.id.clone()),
                            ))))
                            .into(),
                        dark,
                    )
                })
                .collect();
            col = col.push(settings::card(rows, dark));
        }
        Some(Ok(CloudDiscovery::Agents { agents, .. })) if agents.is_empty() => {
            col = col.push(
                row![
                    text(tr("No agents found on this account. Create one in the "))
                        .size(12)
                        .color(p.muted),
                    button(text(tr("Nous portal")).size(12))
                        .padding(0)
                        .style(super::super::ui::quiet_button)
                        .on_press(Message::Link(
                            "https://portal.nousresearch.com/agents".into()
                        )),
                    text(tr(", then refresh.")).size(12).color(p.muted)
                ]
                .align_y(iced::Alignment::Center),
            );
        }
        Some(Ok(CloudDiscovery::Agents { agents, .. })) => {
            let rows = agents
                .iter()
                .map(|a| {
                    let active = a.dashboard_url.as_deref().is_some_and(|u| {
                        u.trim_end_matches('/') == state.config.url.trim().trim_end_matches('/')
                            && state.config.mode == Mode::Remote
                    });
                    let action: Element<'_, Message> = if active {
                        text(tr("Active in this window"))
                            .size(12)
                            .color(p.accent)
                            .into()
                    } else {
                        button(
                            text(if a.dashboard_url.is_some() {
                                tr("Connect")
                            } else {
                                tr("Provisioning…")
                            })
                            .size(12),
                        )
                        .padding([5, 12])
                        .on_press_maybe(
                            a.dashboard_url
                                .clone()
                                .map(|u| Message::Connection(Action::CloudConnect(u))),
                        )
                        .into()
                    };
                    let known = !a.gateway_state.trim().is_empty()
                        && !a.gateway_state.eq_ignore_ascii_case("unknown");
                    settings::card_row_owned(
                        a.name.clone(),
                        if known {
                            crate::tr_format!("Status: {}", "状态：{}", "狀態：{}", a.gateway_state)
                        } else {
                            String::new()
                        },
                        action,
                        dark,
                    )
                })
                .collect();
            col = col.push(settings::card(rows, dark));
        }
    }
    col.into()
}
