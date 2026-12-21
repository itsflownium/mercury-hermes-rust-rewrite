use super::*;

/// STATUSBAR_ACTION_CLASS: full-height, 11px, tertiary text, hover tint; `active` is the bg-accent/55 state.
pub(super) fn bar_button(theme: &Theme, status: button::Status, active: bool) -> button::Style {
    let p = theme.palette();
    let hover = matches!(status, button::Status::Hovered | button::Status::Pressed);
    button::Style {
        background: (active || hover).then_some(
            Color {
                a: if active { 0.10 } else { 0.06 },
                ..p.text
            }
            .into(),
        ),
        text_color: p.text,
        border: Border::default(),
        ..Default::default()
    }
}
pub(super) fn bar_item<'a>(
    glyph: &str,
    label: String,
    title: &str,
    message: Message,
    active: bool,
    p: Palette,
) -> Element<'a, Message> {
    let tint = if active { p.foreground } else { p.muted };
    let mut content = row![icon(glyph, 12, tint)]
        .spacing(4)
        .height(20)
        .align_y(Alignment::Center);
    if !label.is_empty() {
        content = content.push(text(label).size(11).color(tint));
    }
    tooltip(
        button(content)
            .on_press(message)
            .height(20)
            .padding([0, 6])
            .style(move |t, s| bar_button(t, s, active)),
        text(title.to_owned()).size(11),
        tooltip::Position::Top,
    )
    .into()
}
pub(in super::super) fn quiet_button(theme: &Theme, status: button::Status) -> button::Style {
    let p = theme.palette();
    button::Style {
        background: (status == button::Status::Hovered)
            .then_some(appearance::srgb_mix(p.background, p.text, 0.06).into()),
        text_color: p.text,
        border: Border {
            radius: 3.0.into(),
            ..Default::default()
        },
        ..Default::default()
    }
}
pub(super) fn nav_button(theme: &Theme, status: button::Status, selected: bool) -> button::Style {
    let p = theme.palette();
    button::Style {
        background: (selected || status == button::Status::Hovered).then_some(
            appearance::srgb_mix(p.background, p.text, if selected { 0.08 } else { 0.04 }).into(),
        ),
        text_color: p.text,
        border: Border {
            radius: 3.0.into(),
            ..Default::default()
        },
        ..Default::default()
    }
}
pub(super) fn primary_button(theme: &Theme, status: button::Status) -> button::Style {
    button::Style {
        background: Some(
            Color {
                a: if status == button::Status::Disabled {
                    0.4
                } else {
                    1.0
                },
                ..theme.palette().primary
            }
            .into(),
        ),
        text_color: Color::WHITE,
        border: Border {
            radius: 4.0.into(),
            ..Default::default()
        },
        ..Default::default()
    }
}
pub(super) fn send_button(theme: &Theme, status: button::Status) -> button::Style {
    button::Style {
        background: Some(
            Color {
                a: if status == button::Status::Disabled {
                    0.3
                } else {
                    1.0
                },
                ..theme.palette().text
            }
            .into(),
        ),
        text_color: theme.palette().background,
        border: Border {
            radius: 99.0.into(),
            ..Default::default()
        },
        ..Default::default()
    }
}
pub(super) fn outline_button(theme: &Theme, status: button::Status) -> button::Style {
    let mut style = quiet_button(theme, status);
    style.border.width = 1.0;
    style.border.color = Color {
        a: 0.18,
        ..theme.palette().text
    };
    style
}
pub(super) fn field_input(theme: &Theme, status: text_input::Status) -> text_input::Style {
    let mut style = text_input::default(theme, status);
    style.background = theme.palette().background.into();
    style.border.radius = 4.0.into();
    style
}
pub(super) fn search_input(theme: &Theme, status: text_input::Status) -> text_input::Style {
    let mut style = field_input(theme, status);
    style.background = Color::TRANSPARENT.into();
    style.border = Border::default();
    style
}

/// Image and SVG handles built once per source. A handle created inside `view` gets a fresh id on
/// every redraw, so iced would decode and upload the same picture again each frame.
pub(in super::super) fn static_image(bytes: &'static [u8]) -> iced::widget::image::Handle {
    static CACHE: std::sync::LazyLock<
        std::sync::Mutex<std::collections::HashMap<usize, iced::widget::image::Handle>>,
    > = std::sync::LazyLock::new(Default::default);
    let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    cache
        .entry(bytes.as_ptr() as usize)
        .or_insert_with(|| iced::widget::image::Handle::from_bytes(bytes))
        .clone()
}
pub(in super::super) fn cached_svg(source: String) -> iced::widget::svg::Handle {
    static CACHE: std::sync::LazyLock<
        std::sync::Mutex<std::collections::HashMap<String, iced::widget::svg::Handle>>,
    > = std::sync::LazyLock::new(Default::default);
    let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(handle) = cache.get(&source) {
        return handle.clone();
    }
    let handle = iced::widget::svg::Handle::from_memory(source.clone().into_bytes());
    cache.insert(source, handle.clone());
    handle
}
