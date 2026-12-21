use super::*;

/// use-composer-placeholder.ts: a starter (new chat) or continuation (existing
/// chat), picked once per conversation and stable while it stays open.
pub(super) fn composer_placeholder(conversation: Option<&str>, fresh: bool) -> &'static str {
    const STARTERS: [&str; 7] = [
        "What are we building?",
        "Give Mercury a task",
        "What's on your mind?",
        "Describe what you need",
        "What should we tackle?",
        "Ask anything",
        "Start with a goal",
    ];
    const FOLLOW_UPS: [&str; 7] = [
        "Send a follow-up",
        "Add more context",
        "Refine the request",
        "What's next?",
        "Keep it going",
        "Push it further",
        "Adjust or continue",
    ];
    let list = if fresh { &STARTERS } else { &FOLLOW_UPS };
    let seed = conversation
        .unwrap_or_default()
        .bytes()
        .fold(5381u32, |h, b| h.wrapping_mul(33) ^ b as u32);
    tr(list[seed as usize % list.len()])
}
/// The composer editor's key decision: the slash popup and the host's own shortcuts answer first,
/// then Enter sends, queues, resumes or replaces, Insert pastes or copies, and every other key is
/// the editor's own. The widget calls this for each press, so it is also what the tests drive.
pub(super) fn composer_binding(
    press: text_editor::KeyPress,
    slash_open: bool,
    capturing_shortcut: bool,
    picking: bool,
    bindings: &shortcuts::Bindings,
) -> Option<text_editor::Binding<Message>> {
    use keyboard::key::Named;
    if picking || !matches!(press.status, text_editor::Status::Focused { .. }) {
        return None;
    }
    // While the slash popup is open it owns the arrows, Tab, Enter and Escape.
    if slash_open && !press.modifiers.command() && !press.modifiers.shift() {
        match press.key {
            keyboard::Key::Named(Named::ArrowUp) => {
                return Some(text_editor::Binding::Custom(Message::Slash(
                    slash::Action::Up,
                )));
            }
            keyboard::Key::Named(Named::ArrowDown) => {
                return Some(text_editor::Binding::Custom(Message::Slash(
                    slash::Action::Down,
                )));
            }
            keyboard::Key::Named(Named::Tab | Named::Enter) => {
                return Some(text_editor::Binding::Custom(Message::Slash(
                    slash::Action::Accept,
                )));
            }
            keyboard::Key::Named(Named::Escape) => {
                return Some(text_editor::Binding::Custom(Message::Slash(
                    slash::Action::Dismiss,
                )));
            }
            _ => {}
        }
    }
    // A key the host owns — pressed while a shortcut is being captured, or carrying a binding —
    // never reaches the composer's own Enter, Insert or native decision.
    if capturing_shortcut
        || bindings
            .action_for_key(&press.key, press.physical_key, press.modifiers, true)
            .is_some()
    {
        None
    } else if let Some(message) = composer_enter(&press.key, press.modifiers) {
        Some(text_editor::Binding::Custom(message))
    } else if matches!(press.status, text_editor::Status::Focused { .. })
        && press.key == keyboard::Key::Named(Named::Insert)
        && press.modifiers == keyboard::Modifiers::SHIFT
    {
        Some(text_editor::Binding::Paste)
    } else if matches!(press.status, text_editor::Status::Focused { .. })
        && press.key == keyboard::Key::Named(Named::Insert)
        && press.modifiers == keyboard::Modifiers::CTRL
    {
        Some(text_editor::Binding::Copy)
    } else {
        text_editor::Binding::from_key_press(press)
    }
}

/// What Enter does in the composer: Alt+Enter replaces the running reply with the draft,
/// Command/Ctrl+Enter queues (Shift resumes the queue), and plain Enter sends. Shift on its
/// own stays a newline for the editor, and every other key keeps its own binding.
pub(super) fn composer_enter(
    key: &keyboard::Key,
    modifiers: keyboard::Modifiers,
) -> Option<Message> {
    if !matches!(key, keyboard::Key::Named(keyboard::key::Named::Enter)) {
        return None;
    }
    if modifiers.alt() {
        Some(Message::Submit(chat_view::Delivery::Interrupt))
    } else if modifiers.command() && modifiers.shift() {
        Some(Message::QueueResume)
    } else if modifiers.command() {
        Some(Message::Submit(chat_view::Delivery::Queue))
    } else if modifiers.shift() {
        None
    } else {
        Some(Message::Send)
    }
}

/// One composer key press, focused, as the widget would report it.
#[cfg(test)]
pub(super) fn composer_press(
    key: keyboard::Key,
    code: keyboard::key::Code,
    modifiers: keyboard::Modifiers,
) -> text_editor::KeyPress {
    text_editor::KeyPress {
        key: key.clone(),
        modified_key: key,
        physical_key: keyboard::key::Physical::Code(code),
        modifiers,
        text: None,
        status: text_editor::Status::Focused { is_hovered: false },
    }
}
