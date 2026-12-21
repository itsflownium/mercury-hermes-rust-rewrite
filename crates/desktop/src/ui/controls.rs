use super::*;

/// A user prompt: a full-width card in the classic shell; in portal, a right-aligned bubble
/// that hugs its text up to most of the column, like the redesign's message-user.
pub(super) fn user_bubble<'a>(
    content: Element<'a, Message>,
    portal: bool,
    p: Palette,
) -> Element<'a, Message> {
    if !portal {
        return container(content)
            .padding([9, 12])
            .width(Fill)
            .style(move |_| panel(p.card, 4.0, Some(Color { a: 0.5, ..p.border })))
            .into();
    }
    let bubble = container(content)
        .padding([10, 14])
        .max_width(CONVERSATION_BUBBLE)
        .style(move |_| panel(p.ink(0.07), 12.0, None));
    container(bubble)
        .width(Fill)
        .align_x(iced::alignment::Horizontal::Right)
        .into()
}
