use super::*;
use iced::widget::column;

pub(in super::super) fn endpoint_rows(app: &Mercury) -> Element<'_, Message> {
    let p = ui::palette(app.dark);
    let mut list = column![].spacing(8);
    for endpoint in &app.models.endpoints {
        list =
            list.push(
                row![
                    button(
                        column![
                            text(&endpoint.name).size(13),
                            text(&endpoint.base_url).size(11).color(p.muted)
                        ]
                        .spacing(4)
                    )
                    .on_press_maybe(
                        (!app.running)
                            .then_some(Message::Models(Action::UseEndpoint(endpoint.id.clone())))
                    )
                    .padding([8, 0])
                    .width(Fill)
                    .style(button::text),
                    text(
                        // What is known about the row without asking the server: whether it is
                        // the endpoint in use, and whether a key is stored for it.
                        if app.models.selected_endpoint.as_deref() == Some(&endpoint.id) {
                            tr("In use")
                        } else if endpoint.has_key {
                            tr("Key saved")
                        } else {
                            tr("No key")
                        }
                    )
                    .size(11)
                    .color(p.muted),
                    button(text(tr("Remove")).size(11))
                        .on_press_maybe((!app.running).then_some(Message::Models(
                            Action::RemoveEndpoint(endpoint.id.clone())
                        )))
                        .padding(6)
                        .style(button::text)
                ]
                .spacing(8)
                .align_y(Alignment::Center),
            );
    }
    list.into()
}
pub(in super::super) fn provider_label(app: &Mercury) -> &str {
    app.models
        .endpoints
        .iter()
        .find(|endpoint| app.models.selected_endpoint.as_deref() == Some(&endpoint.id))
        .map(|endpoint| endpoint.name.as_str())
        .unwrap_or(if app.config.kind == ProviderKind::CliProxyApi {
            "CLIProxyAPI"
        } else if app.config.kind == ProviderKind::OpenCodeGo {
            "OpenCode Go"
        } else if app.config.kind.is_commandcode() {
            "Command Code"
        } else if app.is_portal() {
            "Nous Portal"
        } else if app.config.base_url.contains("openrouter.ai") {
            "OpenRouter"
        } else if app.config.base_url.contains("api.openai.com") {
            "OpenAI"
        } else if app.config.base_url.contains("api.anthropic.com") {
            "Anthropic"
        } else {
            tr("Custom endpoint")
        })
}
pub(super) fn model_button<'a>(
    app: &Mercury,
    id: &str,
    name: &str,
    model: Option<&Model>,
    group: Option<&str>,
) -> Element<'a, Message> {
    let p = ui::palette(app.dark);
    let selected = app.config.model == id && app.models.options.provider_group.as_deref() == group;
    let mut title = row![text(name.to_owned()).size(13), Space::new().width(Fill)].spacing(8);
    if model.is_some_and(|model| model.free) {
        title = title.push(text(tr("Free")).size(10).color(p.accent));
    }
    if let Some(api) = model.and_then(|model| model.recommended_api.as_deref()) {
        title = title.push(
            text(crate::tr_format!(
                "native: {api}",
                "原生：{api}",
                "原生：{api}"
            ))
            .size(10)
            .color(p.muted),
        );
    }
    if selected {
        title = title.push(text("✓").size(13).color(p.accent));
    }
    let details = model
        .map(|model| {
            let mut details = model.id.clone();
            if let Some(limit) = model.context_length {
                details.push_str(&crate::tr_format!(
                    " · {limit} context",
                    " · 上下文 {limit}",
                    " · 上下文 {limit}"
                ));
            }
            if let Some(limit) = model.max_output_tokens {
                details.push_str(&crate::tr_format!(
                    " · {limit} output",
                    " · 输出 {limit}",
                    " · 輸出 {limit}"
                ));
            }
            if let Some(usage) = model.go.as_ref().and_then(|go| go.monthly_usage.get("go")) {
                details.push_str(&crate::tr_format!(
                    " · Go usage weight {usage}",
                    " · Go 用量权重 {usage}",
                    " · Go 用量權重 {usage}"
                ));
            }
            details
        })
        .unwrap_or_else(|| id.to_owned());
    button(column![title, text(details).size(10).color(p.muted)].spacing(4))
        .on_press(Message::Models(Action::Select(
            id.to_owned(),
            group.map(str::to_owned),
        )))
        .padding([9, 10])
        .width(Fill)
        .style(move |_, status| button::Style {
            background: (selected || status == button::Status::Hovered)
                .then_some(if selected { p.secondary } else { p.card }.into()),
            text_color: p.foreground,
            border: Border {
                radius: 4.0.into(),
                ..Default::default()
            },
            ..Default::default()
        })
        .into()
}
pub(super) fn setting_input<'a>(
    id: &'static str,
    label: &'static str,
    placeholder: &'static str,
    value: &'a str,
    action: fn(String) -> Action,
    running: bool,
) -> Element<'a, Message> {
    let mut field = text_input(placeholder, value)
        .id(id)
        .size(12)
        .padding(7)
        .width(150);
    if !running {
        field = field.on_input(move |value| Message::Models(action(value)));
    }
    row![text(label).size(12), Space::new().width(Fill), field]
        .spacing(12)
        .align_y(Alignment::Center)
        .into()
}
