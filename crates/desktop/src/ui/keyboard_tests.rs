use super::*;

#[cfg(test)]
#[test]
fn a_captured_or_bound_key_never_reaches_the_composer() {
    use keyboard::{Modifiers, key::Named};
    let bindings = shortcuts::Bindings::default();
    let enter = || {
        composer_press(
            keyboard::Key::Named(Named::Enter),
            keyboard::key::Code::Enter,
            Modifiers::empty(),
        )
    };
    let debug = |press: text_editor::KeyPress| {
        format!(
            "{:?}",
            composer_binding(press, false, false, false, &bindings)
        )
    };

    // Capturing a shortcut owns every key, including the one the composer would send with.
    assert_eq!(
        format!(
            "{:?}",
            composer_binding(enter(), false, true, false, &bindings)
        ),
        "None",
        "a shortcut being captured swallows Enter"
    );
    // A key that already has a binding is the host's, so it never types into the composer.
    let bound = composer_press(
        keyboard::Key::Character("k".into()),
        keyboard::key::Code::KeyK,
        Modifiers::COMMAND,
    );
    assert!(
        bindings
            .action_for_key(&bound.key, bound.physical_key, bound.modifiers, true)
            .is_some(),
        "test premise: mod+K is bound, and allowed inside the composer"
    );
    assert_eq!(
        format!(
            "{:?}",
            composer_binding(bound, false, false, false, &bindings)
        ),
        "None",
        "a bound shortcut is the host's"
    );
    // A file picker owns the keys while it is open.
    assert_eq!(
        format!(
            "{:?}",
            composer_binding(enter(), false, false, true, &bindings)
        ),
        "None",
        "a file picker swallows Enter"
    );
    // Control: with neither capture nor a binding, Enter is the composer's to send.
    assert_eq!(debug(enter()), "Some(Custom(Send))");
    // The slash popup still owns Enter while it is open.
    assert_eq!(
        format!(
            "{:?}",
            composer_binding(enter(), true, false, false, &bindings)
        ),
        "Some(Custom(Slash))"
    );
}

#[cfg(test)]
#[test]
fn the_slash_popup_owns_its_keys_and_insert_pastes_or_copies() {
    use keyboard::{
        Key, Modifiers,
        key::{Code, Named},
    };
    let bindings = shortcuts::Bindings::default();
    let named = |key: Named, code: Code, modifiers: Modifiers| {
        composer_press(Key::Named(key), code, modifiers)
    };

    // The open popup owns the arrows, Tab and Escape.
    assert!(matches!(
        composer_binding(
            named(Named::ArrowUp, Code::ArrowUp, Modifiers::empty()),
            true,
            false,
            false,
            &bindings
        ),
        Some(text_editor::Binding::Custom(Message::Slash(
            slash::Action::Up
        )))
    ));
    assert!(matches!(
        composer_binding(
            named(Named::ArrowDown, Code::ArrowDown, Modifiers::empty()),
            true,
            false,
            false,
            &bindings
        ),
        Some(text_editor::Binding::Custom(Message::Slash(
            slash::Action::Down
        )))
    ));
    assert!(matches!(
        composer_binding(
            named(Named::Tab, Code::Tab, Modifiers::empty()),
            true,
            false,
            false,
            &bindings
        ),
        Some(text_editor::Binding::Custom(Message::Slash(
            slash::Action::Accept
        )))
    ));
    assert!(matches!(
        composer_binding(
            named(Named::Escape, Code::Escape, Modifiers::empty()),
            true,
            false,
            false,
            &bindings
        ),
        Some(text_editor::Binding::Custom(Message::Slash(
            slash::Action::Dismiss
        )))
    ));
    // A Command chord is not the popup's: Enter still queues.
    assert_eq!(
        format!(
            "{:?}",
            composer_binding(
                named(Named::Enter, Code::Enter, Modifiers::COMMAND),
                true,
                false,
                false,
                &bindings
            )
        ),
        "Some(Custom(Submit(Queue)))"
    );

    // Shift+Enter is the editor's own newline, never a paste: only Insert pastes or copies.
    assert!(matches!(
        composer_binding(
            named(Named::Enter, Code::Enter, Modifiers::SHIFT),
            false,
            false,
            false,
            &bindings
        ),
        Some(text_editor::Binding::Enter)
    ));
    assert!(matches!(
        composer_binding(
            named(Named::Insert, Code::Insert, Modifiers::SHIFT),
            false,
            false,
            false,
            &bindings
        ),
        Some(text_editor::Binding::Paste)
    ));
    assert!(matches!(
        composer_binding(
            named(Named::Insert, Code::Insert, Modifiers::CTRL),
            false,
            false,
            false,
            &bindings
        ),
        Some(text_editor::Binding::Copy)
    ));
    assert!(
        composer_binding(
            named(Named::Insert, Code::Insert, Modifiers::empty()),
            false,
            false,
            false,
            &bindings
        )
        .is_none(),
        "a plain Insert is neither a paste nor a copy"
    );

    // Command with an ordinary key stays the editor's own Select All, never a copy. `COMMAND` is
    // Command on macOS and Ctrl elsewhere; the pinned iced_widget 0.14.2 reads a literal Ctrl+A as
    // Home on macOS, so the chord has to be spelled the way the editor spells it.
    assert!(matches!(
        composer_binding(
            composer_press(Key::Character("a".into()), Code::KeyA, Modifiers::COMMAND),
            false,
            false,
            false,
            &bindings
        ),
        Some(text_editor::Binding::SelectAll)
    ));
}

#[cfg(test)]
#[test]
fn the_composers_enter_bindings_stay_apart() {
    use keyboard::{Key, Modifiers, key::Named};
    let enter = Key::Named(Named::Enter);
    let debug = |key: &Key, modifiers: Modifiers| format!("{:?}", composer_enter(key, modifiers));
    assert_eq!(
        debug(&enter, Modifiers::ALT),
        "Some(Submit(Interrupt))",
        "alt+enter replaces the reply"
    );
    // `COMMAND` is Command on macOS and Ctrl on Windows and Linux, which is what the handler reads.
    assert_eq!(debug(&enter, Modifiers::COMMAND), "Some(Submit(Queue))");
    assert_eq!(
        debug(&enter, Modifiers::COMMAND | Modifiers::SHIFT),
        "Some(QueueResume)"
    );
    assert_eq!(
        debug(&enter, Modifiers::SHIFT),
        "None",
        "shift+enter is a newline"
    );
    assert_eq!(debug(&enter, Modifiers::empty()), "Some(Send)");
    assert_eq!(
        debug(&Key::Character("a".into()), Modifiers::ALT),
        "None",
        "other keys keep their binding"
    );
}
