use super::*;
use iced::widget::column;

pub(super) fn picker_title() -> iced::widget::Text<'static> {
    text(tr("Select a model")).size(16).font(ui::medium())
}

pub(in super::super) fn picker(app: &Mercury) -> Element<'_, Message> {
    let p = ui::palette(app.dark);
    let head = row![
        picker_title(),
        Space::new().width(Fill),
        button(text("×").size(20))
            .on_press(Message::Models(Action::Close))
            .padding(4)
            .style(button::text)
    ]
    .align_y(Alignment::Center);
    let search = text_input(tr("Search models…"), &app.models.query)
        .id(SEARCH_INPUT)
        .on_input(|value| Message::Models(Action::Query(value)))
        .size(13)
        .padding(9);
    let header = row![
        search,
        button(
            text(if app.models.loading {
                tr("Loading…")
            } else {
                tr("Refresh")
            })
            .size(12)
        )
        .on_press_maybe((!app.models.loading).then_some(Message::Models(Action::Refresh)))
        .padding([8, 10])
        .style(button::text)
    ]
    .spacing(6);
    let mut list = column![].spacing(2);
    if app.is_portal() {
        list = list.push(model_button(
            app,
            portal::AUTO_MODEL,
            tr("Auto"),
            None,
            None,
        ));
    }
    let query = normalize(&app.models.query);
    let mut count = 0;
    for (group, models) in catalog_groups(app) {
        let label = group.map_or(tr("Default route"), |name| group_label(&app.config, name));
        let mut matches = models
            .into_iter()
            .filter(|model| {
                query.is_empty()
                    || normalize(&format!("{} {} {label}", model.id, model.name)).contains(&query)
            })
            .take(150 - count)
            .peekable();
        if matches.peek().is_some() && app.config.kind == ProviderKind::CliProxyApi {
            list = list.push(
                container(
                    text(label.to_owned())
                        .size(12)
                        .font(ui::medium())
                        .color(p.muted),
                )
                .padding([6, 8]),
            );
        }
        for model in matches {
            count += 1;
            list = list.push(model_button(
                app,
                &model.id,
                &model.name,
                Some(model),
                group,
            ));
        }
        if count == 150 {
            break;
        }
    }
    if let Some(error) = &app.models.error {
        list = list.push(text(error).size(12).color(p.muted));
    } else if app.models.loading && app.models.catalog.is_empty() {
        list = list.push(text(tr("Loading models…")).size(12).color(p.muted));
    } else if count == 0 {
        list = list.push(text(tr("No matching models.")).size(12).color(p.muted));
    }
    let mut footer = row![text(provider_label(app)).size(11).color(p.muted),].spacing(6);
    if app.config.kind.is_commandcode() {
        footer = footer.push(zdr_badge(app));
    }
    footer = footer.push(Space::new().width(Fill)).push(
        button(text(tr("Manage providers")).size(11))
            .on_press(Message::SettingsView(settings::View::Accounts))
            .padding(5)
            .style(button::text),
    );
    let footer = footer.align_y(Alignment::Center);
    container(column![head, header, scrollable(list).height(360), footer].spacing(12))
        .id(crate::keyboard_focus::MODELS)
        .padding(18)
        .width(680)
        .max_width(680)
        .style(move |_| container::Style {
            background: Some(p.background.into()),
            text_color: Some(p.foreground),
            border: Border {
                color: p.border,
                width: 1.0,
                radius: 10.0.into(),
            },
            ..Default::default()
        })
        .into()
}

pub(super) fn model_detail_lines(model: &Model) -> Vec<String> {
    let mut lines = Vec::new();
    if let Some(limit) = model.context_length {
        lines.push(crate::tr_format!(
            "Context: {limit} tokens",
            "上下文：{limit} 个词元",
            "上下文：{limit} 個Token"
        ));
    }
    if let Some(limit) = model.max_output_tokens {
        lines.push(crate::tr_format!(
            "Output limit · {limit} tokens",
            "输出上限 · {limit} 个词元",
            "輸出上限 · {limit} 個Token"
        ));
    }
    if let Some(go) = &model.go {
        if let Some(usage) = go.monthly_usage.get("go") {
            lines.push(crate::tr_format!(
                "OpenCode Go monthly usage weight · {usage}",
                "OpenCode Go 每月用量权重 · {usage}",
                "OpenCode Go 每月用量權重 · {usage}"
            ));
        }
        if go.training == Some(true) {
            lines.push(tr("Data handling: this model may train on requests").into());
        }
        if go.zdr == Some(false) {
            lines.push(tr("Data handling: zero data retention is unavailable").into());
        }
        if go.limited_regions == Some(true) {
            lines.push(tr("Availability: limited regions").into());
        }
    }
    lines
}

pub(super) fn shows_opencode_go_usage(kind: ProviderKind) -> bool {
    kind == ProviderKind::OpenCodeGo
}

/// Command Code has no usage/balance API; billing lives in Command Code Studio.
pub(super) fn shows_commandcode_studio_note(kind: ProviderKind) -> bool {
    kind.is_commandcode()
}

/// The visible ZDR posture beside the provider label: "ZDR enforced" (accent) or "ZDR off".
pub(super) fn zdr_badge<'a>(app: &'a Mercury) -> Element<'a, Message> {
    let p = ui::palette(app.dark);
    if app.models.options.zdr {
        text(tr("ZDR enforced")).size(11).color(p.accent).into()
    } else {
        text(tr("ZDR off")).size(11).color(p.muted).into()
    }
}

/// The Command Code Zero Data Retention switch. Default on; a labeled control rather than a raw
/// `x-cmd-zdr` header field, with the plain-language guarantee, cost note, and fail-closed warning.
pub(super) fn zdr_control<'a>(app: &'a Mercury) -> Element<'a, Message> {
    let p = ui::palette(app.dark);
    let on = app.models.options.zdr;
    let badge = if on {
        text(tr("ZDR enforced")).size(11).color(p.accent)
    } else {
        text(tr("ZDR off")).size(11).color(p.muted)
    };
    let toggle = if app.running {
        toggler(on).size(17)
    } else {
        toggler(on)
            .size(17)
            .on_toggle(|_| Message::Models(Action::ToggleZdr))
    };
    column![
        row![
            text(tr("Zero Data Retention")).size(12),
            Space::new().width(Fill),
            badge,
            toggle,
        ]
        .spacing(8)
        .align_y(Alignment::Center),
        text(
            "Only route this provider's requests through upstreams that store nothing and never \
             train on your prompts. Some models cost more under ZDR, and a model with no ZDR \
             upstream will refuse the request."
        )
        .size(11)
        .color(p.muted),
    ]
    .spacing(4)
    .into()
}
