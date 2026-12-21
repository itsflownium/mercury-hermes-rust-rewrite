use super::*;

#[test]
fn only_a_local_open_draft_hides_its_own_row() {
    assert!(
        hides_as_draft(true, false, true),
        "a local draft hides its own row"
    );
    assert!(
        !hides_as_draft(true, true, true),
        "a remote chat exists on the host, so opening it never hides its row"
    );
    assert!(
        !hides_as_draft(true, false, false),
        "another chat's row is never hidden"
    );
    assert!(!hides_as_draft(false, false, true), "no draft, no hiding");
}

#[test]
fn opening_a_local_chat_adds_no_row_of_its_own() {
    crate::interaction_tests::isolated_ui_test(|| {
        let (mut app, _boot) = Mercury::new();
        let summary = app
            .library
            .as_ref()
            .unwrap()
            .create_session(None, Some("Local"))
            .unwrap();
        app.sessions.clear();
        app.open_gateway_chat(summary);
        assert!(
            app.sessions.is_empty(),
            "a local chat's row comes from the library: {:?}",
            app.sessions
                .iter()
                .map(|row| row.id.as_str())
                .collect::<Vec<_>>()
        );
    });
}

#[test]
fn an_opened_chat_says_it_is_opening_instead_of_greeting() {
    crate::interaction_tests::isolated_ui_test(|| {
        use crate::interaction_tests::element_texts;
        let (mut app, _boot) = Mercury::new();
        let summary = app
            .library
            .as_ref()
            .unwrap()
            .create_session(None, Some("Opening"))
            .unwrap();
        app.current = Some(summary);
        app.screen = Screen::Chat;
        app.fresh_draft = false;
        app.chat.ready = false;

        let shown = element_texts(app.view());
        assert!(
            shown.iter().any(|text| text == "Opening conversation…"),
            "an opened chat that has no transcript yet says so: {shown:?}"
        );

        app.chat.ready = true;
        let shown = element_texts(app.view());
        assert!(
            !shown.iter().any(|text| text == "Opening conversation…"),
            "a ready chat never says it is opening: {shown:?}"
        );

        // With no chat open there is nothing to open: the welcome screen stays.
        app.current = None;
        app.chat.ready = false;
        app.fresh_draft = false;
        let shown = element_texts(app.view());
        assert!(
            !shown.iter().any(|text| text == "Opening conversation…"),
            "no open chat means no opening line: {shown:?}"
        );
    });
}

#[test]
fn only_thinking_with_text_draws_a_pane() {
    crate::interaction_tests::isolated_ui_test(|| {
        use crate::interaction_tests::element_texts;
        let (mut app, _boot) = Mercury::new();
        let summary = app
            .library
            .as_ref()
            .unwrap()
            .create_session(None, Some("Thinking"))
            .unwrap();
        app.open_gateway_chat(summary);
        app.chat.ready = true;
        app.history.turns.push(mercury_engine::Turn {
            attachments: vec![],
            message_times: vec![],
            prompt: "p".into(),
            context: String::new(),
            model: "m".into(),
            status: mercury_engine::Status::Complete,
            entries: vec![mercury_engine::Entry::Assistant {
                text: "the answer".into(),
                calls: vec![],
                continuation: None,
            }],
        });
        app.rendered = vec![vec![None]];

        app.chat.thinking.insert((0, 0), "   \n".into());
        let shown = element_texts(app.view());
        assert!(
            !shown.iter().any(|text| text == "Thinking"),
            "blank reasoning draws no pane: {shown:?}"
        );

        app.chat
            .thinking
            .insert((0, 0), "planning the answer".into());
        let shown = element_texts(app.view());
        assert!(
            shown.iter().any(|text| text == "Thinking"),
            "reasoning with text draws its fold: {shown:?}"
        );
    });
}

#[test]
fn a_thinking_fold_toggles_open_and_closed() {
    crate::interaction_tests::isolated_ui_test(|| {
        let (mut app, _boot) = Mercury::new();
        let _ = app.update_inner(Message::ToggleThinking(0, 1));
        assert!(
            app.thinking_open.contains(&(0, 1)),
            "the first click opens the fold"
        );
        let _ = app.update_inner(Message::ToggleThinking(0, 1));
        assert!(!app.thinking_open.contains(&(0, 1)), "the second closes it");
    });
}

#[test]
fn a_stale_menu_paste_reads_no_text() {
    crate::interaction_tests::isolated_ui_test(|| {
        let (mut app, _boot) = Mercury::new();
        let stale = app.run_id.wrapping_add(1);
        let out = app.update_inner(Message::PastedImage(stale, app.draft_epoch, true, Ok(None)));
        assert!(
            iced_runtime::task::into_stream(out).is_none(),
            "a paste from another chat does not insert its text here"
        );
    });
}

#[test]
fn the_agents_menu_toggles_and_a_pick_switches_the_agent() {
    crate::interaction_tests::isolated_ui_test(|| {
        let (mut app, _boot) = Mercury::new();
        app.connections.config.mode = connections::Mode::Cloud;
        app.connections.stock_profiles = vec![
            crate::remote::StockProfile {
                name: "worker".into(),
                model: None,
            },
            crate::remote::StockProfile {
                name: "other".into(),
                model: None,
            },
        ];

        let _ = app.update_inner(Message::ToggleAgentsMenu);
        assert!(app.agents_menu, "the control opens the menu");
        let _ = app.update_inner(Message::ToggleAgentsMenu);
        assert!(!app.agents_menu, "and closes it again");

        let _ = app.update_inner(Message::PickAgent("worker".into()));
        assert_eq!(
            app.connections.stock_profile(),
            "worker",
            "a pick switches the agent"
        );
        assert!(!app.agents_menu, "and closes the menu");

        app.draft_files.pending = 1;
        let epoch = app.run_id;
        let _ = app.update_inner(Message::PickAgent("other".into()));
        assert_eq!(app.connections.stock_profile(), "worker");
        assert_eq!(app.run_id, epoch);
        assert_eq!(app.draft_files.pending, 1);
        app.draft_files.pending = 0;

        // Picking the agent that is already selected changes nothing.
        let _ = app.update_inner(Message::PickAgent("worker".into()));
        assert_eq!(
            app.connections.stock_profile(),
            "worker",
            "a second pick keeps the selection"
        );
    });
}

#[test]
fn a_fresh_local_draft_hides_only_its_own_row() {
    crate::interaction_tests::isolated_ui_test(|| {
        let (mut app, _boot) = Mercury::new();
        let draft = app
            .library
            .as_ref()
            .unwrap()
            .create_session(None, Some("Draft"))
            .unwrap();
        let other = app
            .library
            .as_ref()
            .unwrap()
            .create_session(None, Some("Other"))
            .unwrap();
        app.current = Some(draft.clone());
        app.fresh_draft = true;
        assert!(
            !app.visible_session(&draft),
            "the open draft's own row is hidden"
        );
        assert!(
            app.visible_session(&other),
            "another chat's row is never hidden"
        );
        app.fresh_draft = false;
        assert!(
            app.visible_session(&draft),
            "a chat that is not a draft keeps its row"
        );
    });
}

#[test]
fn a_paste_aimed_at_another_input_does_not_read_the_clipboard() {
    crate::interaction_tests::isolated_ui_test(|| {
        let (mut app, _boot) = Mercury::new();
        let summary = app
            .library
            .as_ref()
            .unwrap()
            .create_session(None, Some("Paste"))
            .unwrap();
        app.open_gateway_chat(summary);
        app.screen = Screen::Chat;
        let main = iced::window::Id::unique();
        app.webview.window = Some(main);
        app.composer_menu = true;

        let other = app.update_inner(Message::PasteImageCheck(iced::window::Id::unique()));
        assert!(
            iced_runtime::task::into_stream(other).is_none(),
            "a second window keeps its own paste"
        );

        app.screen = Screen::Provider;
        let out = app.update_inner(Message::PasteImageCheck(main));
        assert!(
            iced_runtime::task::into_stream(out).is_none(),
            "a different screen keeps its paste even with a chat open"
        );
        app.screen = Screen::Chat;

        let current = app.current.take();
        let out = app.update_inner(Message::PasteImageCheck(main));
        assert!(
            iced_runtime::task::into_stream(out).is_none(),
            "an empty chat screen stays idle"
        );
        app.current = current;

        app.chat_search = true;
        let out = app.update_inner(Message::PasteImageCheck(main));
        assert!(
            iced_runtime::task::into_stream(out).is_none(),
            "the sidebar's search keeps the paste"
        );
        assert!(app.composer_menu, "and leaves the composer's menu alone");

        app.chat_search = false;
        app.rename = Some("Renaming".into());
        let out = app.update_inner(Message::PasteImageCheck(main));
        assert!(
            iced_runtime::task::into_stream(out).is_none(),
            "a rename keeps the paste"
        );

        app.rename = None;
        let out = app.update_inner(Message::PasteImageCheck(main));
        assert!(
            iced_runtime::task::into_stream(out).is_some(),
            "the composer's paste reads the clipboard"
        );
        assert!(!app.composer_menu, "the composer's own menu closes for it");
    });
}

#[test]
fn a_menu_paste_falls_back_to_the_clipboard_text_only_for_the_menu() {
    crate::interaction_tests::isolated_ui_test(|| {
        let (mut app, _boot) = Mercury::new();
        let epoch = app.run_id;

        // The menu's Paste asks for the text when the clipboard holds no image ...
        let out = app.update_inner(Message::PastedImage(epoch, app.draft_epoch, true, Ok(None)));
        assert!(
            iced_runtime::task::into_stream(out).is_some(),
            "the menu's paste reads the clipboard text"
        );

        // ... the composer's Ctrl+V does not: there is nothing to insert, so nothing is read.
        let out = app.update_inner(Message::PastedImage(
            epoch,
            app.draft_epoch,
            false,
            Ok(None),
        ));
        assert!(
            iced_runtime::task::into_stream(out).is_none(),
            "a composer paste with no image does nothing"
        );
    });
}

#[test]
fn a_current_paste_keeps_its_copy_for_the_capture() {
    crate::interaction_tests::isolated_ui_test(|| {
        let (mut app, _boot) = Mercury::new();
        let summary = app
            .library
            .as_ref()
            .unwrap()
            .create_session(None, Some("Paste"))
            .unwrap();
        app.open_gateway_chat(summary);
        app.screen = Screen::Chat;
        app.chat.ready = true;
        let source = tempfile::tempdir().unwrap();
        let path = source.path().join("paste.png");
        std::fs::write(&path, b"png").unwrap();

        let epoch = app.run_id;
        let _ = app.update_inner(Message::PastedImage(
            epoch,
            app.draft_epoch,
            true,
            Ok(Some(path.clone())),
        ));
        assert!(path.exists(), "the capture still has its file");
        assert_eq!(app.draft_files.pending, 1, "and the capture is counted");
    });
}

#[test]
fn a_paste_that_missed_its_chat_removes_its_copy() {
    crate::interaction_tests::isolated_ui_test(|| {
        let (mut app, _boot) = Mercury::new();
        let library = app.library.as_ref().unwrap();
        let old = library.create_session(None, Some("Old draft")).unwrap();
        let new = library.create_session(None, Some("New draft")).unwrap();
        let new_id = new.id.clone();
        app.open_gateway_chat(old);
        let stale = app.run_id;
        app.open_gateway_chat(new);
        assert_ne!(stale, app.run_id);
        assert_eq!(app.current.as_ref().unwrap().id, new_id);
        app.chat.ready = true;

        let source = tempfile::tempdir().unwrap();
        let path = source.path().join("paste.png");
        std::fs::write(&path, b"png").unwrap();
        let out = app.update_inner(Message::PastedImage(
            stale,
            app.draft_epoch,
            true,
            Ok(Some(path.clone())),
        ));
        assert!(
            iced_runtime::task::into_stream(out).is_none(),
            "the new draft starts no capture"
        );
        assert_eq!(app.draft_files.pending, 0);
        assert!(
            !path.exists(),
            "the copy leaves with the chat it was pasted into"
        );
        app.current = None;
        std::fs::write(&path, b"png").unwrap();
        let _ = app.update_inner(Message::PastedImage(
            app.run_id,
            app.draft_epoch,
            true,
            Ok(Some(path.clone())),
        ));
        assert!(
            !path.exists(),
            "a paste without a chat also releases its copy"
        );
    });
}

#[test]
fn ctrl_v_with_an_image_asks_for_the_clipboard_and_other_keys_do_not() {
    let press = |key: iced::keyboard::Key, modifiers: iced::keyboard::Modifiers| {
        iced::Event::Keyboard(iced::keyboard::Event::KeyPressed {
            key: key.clone(),
            modified_key: key,
            physical_key: iced::keyboard::key::Physical::Unidentified(
                iced::keyboard::key::NativeCode::Unidentified,
            ),
            location: iced::keyboard::Location::Standard,
            modifiers,
            text: None,
            repeat: false,
        })
    };
    let command = iced::keyboard::Modifiers::COMMAND;
    let source = iced::window::Id::unique();
    assert!(matches!(
        paste_image_event(press(iced::keyboard::Key::Character("v".into()), command), iced::event::Status::Ignored, source),
        Some(Message::PasteImageCheck(window)) if window == source
    ));
    assert!(
        paste_image_event(
            press(iced::keyboard::Key::Character("c".into()), command),
            iced::event::Status::Ignored,
            iced::window::Id::unique()
        )
        .is_none(),
        "copy is not a paste"
    );
    assert!(
        paste_image_event(
            press(
                iced::keyboard::Key::Character("v".into()),
                iced::keyboard::Modifiers::SHIFT
            ),
            iced::event::Status::Ignored,
            iced::window::Id::unique()
        )
        .is_none(),
        "a bare v is typing"
    );
    assert!(
        paste_image_event(
            press(
                iced::keyboard::Key::Character("v".into()),
                command | iced::keyboard::Modifiers::ALT
            ),
            iced::event::Status::Ignored,
            iced::window::Id::unique()
        )
        .is_none(),
        "AltGr-less alt+v is not a paste"
    );
}
