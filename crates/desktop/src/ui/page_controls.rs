use super::*;
use iced::widget::column;

pub(in super::super) fn medium() -> Font {
    Font {
        weight: iced::font::Weight::Medium,
        ..appearance::font()
    }
}
/// Fit a label to display columns without splitting a grapheme or its variation selector.
pub(in super::super) fn short(value: &str, limit: usize) -> String {
    use unicode_segmentation::UnicodeSegmentation;
    use unicode_width::UnicodeWidthStr;

    if limit == 0 {
        return String::new();
    }
    let mut columns = 0;
    let mut cut = 0;
    for (offset, cluster) in value.grapheme_indices(true) {
        columns += cluster.width();
        if columns > limit {
            return format!("{}…", &value[..cut]);
        }
        if columns < limit {
            cut = offset + cluster.len();
        }
    }
    value.into()
}
pub(in super::super) fn tool_label(name: &str) -> &str {
    match name {
        "get_current_time" => tr("Read system clock"),
        "read_file" => tr("Read file"),
        "list_directory" => tr("List directory"),
        "search_files" => tr("Search files"),
        "write_file" => tr("Write file"),
        "skills_list" => tr("Skills"),
        "skill_view" => tr("Read skill"),
        _ => name,
    }
}
pub(super) fn section_label(
    label: &str,
    count: Option<String>,
    p: Palette,
) -> Element<'_, Message> {
    // sidebar-label.tsx: an 8px dithered square in the theme primary, not a glyph.
    let dot = container(Space::new().width(8).height(8)).style(move |_| container::Style {
        background: Some(
            Color {
                a: 0.55,
                ..p.accent
            }
            .into(),
        ),
        border: Border {
            radius: 1.0.into(),
            width: 1.0,
            color: p.accent,
        },
        ..Default::default()
    });
    row![
        dot,
        text(label).size(10).font(medium()).color(p.accent),
        text(count.unwrap_or_default()).size(11).color(p.muted)
    ]
    .spacing(7)
    .align_y(Alignment::Center)
    .padding([7, 8])
    .into()
}
pub(super) fn shortcut_tooltip(label: &str, shortcut: Option<String>) -> String {
    match shortcut {
        Some(shortcut) => format!("{label} · {shortcut}"),
        None => label.to_owned(),
    }
}
pub(super) fn icon_button<'a>(
    name: &str,
    label: impl iced::widget::text::IntoFragment<'a>,
    message: Message,
    p: Palette,
) -> Element<'a, Message> {
    tooltip(
        button(icon(name, 14, p.muted))
            .on_press(message)
            .width(24)
            .height(24)
            .padding(5)
            .style(quiet_button),
        text(label).size(11),
        tooltip::Position::Bottom,
    )
    .into()
}
pub(in super::super) fn session_tab_menu<'a>(
    state: &tabs::State,
    id: String,
    index: usize,
    offset: f32,
    portal: bool,
    p: Palette,
) -> Element<'a, Message> {
    let has_others = state.entries.len() > 1;
    let has_right = index + 1 < state.entries.len();
    let (scroll, inset) = if portal {
        (state.portal_scroll_x, tabs::PORTAL_HEADER_PADDING_X)
    } else {
        (state.scroll_x, tabs::HEADER_PADDING_X)
    };
    responsive(move |size| {
        let (left, width) = tabs::menu_layout(offset, scroll, size.width, inset);
        let mut menu = column![menu_action(
            "close",
            tr("Close"),
            Message::Tab(tabs::Action::Close(id.clone())),
            p
        )]
        .spacing(1);
        if has_others {
            menu = menu.push(menu_action(
                "close",
                tr("Close others"),
                Message::Tab(tabs::Action::CloseOthers(id.clone())),
                p,
            ));
        }
        if has_right {
            menu = menu.push(menu_action(
                "chevron-right",
                tr("Close to the right"),
                Message::Tab(tabs::Action::CloseToRight(id.clone())),
                p,
            ));
        }
        menu = menu
            .push(menu_action(
                "close",
                tr("Close all"),
                Message::Tab(tabs::Action::CloseAll),
                p,
            ))
            .push(menu_action(
                "close",
                tr("Dismiss"),
                Message::Tab(tabs::Action::Dismiss),
                p,
            ));
        let card = container(menu)
            .width(width)
            .padding(4)
            .style(move |_| panel(p.background, 5.0, Some(p.border)));
        container(card)
            .padding(Padding {
                top: 2.0,
                right: inset,
                bottom: 4.0,
                left,
            })
            .width(Fill)
            .into()
    })
    .height(Length::Shrink)
    .into()
}

pub(in super::super) fn menu_action<'a>(
    name: &str,
    label: &'a str,
    message: Message,
    p: Palette,
) -> Element<'a, Message> {
    button(
        row![icon(name, 14, p.muted), text(label).size(12)]
            .spacing(8)
            .align_y(Alignment::Center),
    )
    .on_press(message)
    .padding([7, 8])
    .width(Fill)
    .style(quiet_button)
    .into()
}
pub(in super::super) fn panel(
    background: Color,
    radius: f32,
    border: Option<Color>,
) -> container::Style {
    container::Style {
        background: Some(background.into()),
        border: Border {
            color: border.unwrap_or(Color::TRANSPARENT),
            width: if border.is_some() { 1.0 } else { 0.0 },
            radius: radius.into(),
        },
        ..Default::default()
    }
}
/// PageHeader H1: the display face at 40px on the page's 60px top.
/// A portal page's stage: its column centred at the page width, the page's own top inset.
pub(super) fn page_stage(content: Element<'_, Message>) -> Element<'_, Message> {
    container(
        container(content)
            .max_width(super::super::portal_shell::PAGE_COLUMN)
            .height(Fill),
    )
    .center_x(Fill)
    .height(Fill)
    .padding(Padding {
        top: 18.0,
        right: 40.0,
        bottom: 24.0,
        left: 40.0,
    })
    .into()
}

pub(super) fn page_title<'a>(title: &'a str) -> Element<'a, Message> {
    container(
        text(title)
            .size(40)
            .font(appearance::DISPLAY_FONT)
            .line_height(1.1),
    )
    .padding(Padding {
        top: 60.0,
        right: 40.0,
        bottom: 12.0,
        left: 40.0,
    })
    .into()
}
/// The session status dot before a tab label: a hollow ring while idle.
pub(super) fn tab_dot<'a>(active: bool, p: Palette) -> Element<'a, Message> {
    container(Space::new().width(6).height(6))
        .style(move |_| container::Style {
            border: Border {
                color: if active { p.foreground } else { p.muted },
                width: 1.0,
                radius: 3.0.into(),
            },
            ..Default::default()
        })
        .into()
}
/// Left sidebar width of the original layout (260 logical px).
pub(super) const SIDEBAR_WIDTH: f32 = 260.0;
/// Uppercase tab labels. Iced has no letter-spacing, and the UI font lacks
/// hair spaces, so labels are drawn as-is.
pub(super) fn spaced(label: &str) -> String {
    label.to_owned()
}
pub(super) fn keycap<'a>(label: String, p: Palette) -> Element<'a, Message> {
    container(text(label).size(10).color(p.ink(0.8)))
        .padding([0, 5])
        .center_y(18)
        .style(move |_| {
            panel(
                Color {
                    a: 0.5,
                    ..p.secondary
                },
                4.0,
                Some(p.border),
            )
        })
        .into()
}
/// Pane divider: a single hairline in the border ink (flat, not boxed).
pub(super) fn hairline<'a>(p: Palette) -> rule::Rule<'a, Theme> {
    rule::vertical(1).style(move |theme| rule::Style {
        color: p.border,
        ..rule::default(theme)
    })
}
