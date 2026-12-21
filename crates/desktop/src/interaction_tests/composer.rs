use super::*;

#[test]
fn the_composers_effort_pill_is_where_the_reasoning_menu_opens() {
    isolated_ui_test(|| {
        use iced_core::{
            Event, Rectangle, clipboard, mouse,
            renderer::Headless,
            widget::{Id, Operation},
        };
        struct Trigger(Option<Rectangle>);
        impl Operation for Trigger {
            fn traverse(&mut self, operate: &mut dyn FnMut(&mut dyn Operation<()>)) {
                operate(self)
            }
            fn container(&mut self, id: Option<&Id>, bounds: Rectangle) {
                if id == Some(&Id::new(reasoning::TRIGGER)) {
                    self.0 = Some(bounds);
                }
            }
        }
        let (mut app, _boot) = Mercury::new();
        app.artwork = None;
        let _ = app.update(Message::Onboarding(onboarding::Action::Close));
        app.models.catalog = vec![mercury_engine::models::Model {
            id: app.config.model.clone(),
            name: "Reasoner".into(),
            context_length: None,
            max_output_tokens: None,
            supported_parameters: vec!["reasoning".into()],
            free: true,
            ..Default::default()
        }];
        let mut renderer = iced::futures::executor::block_on(<iced::Renderer as Headless>::new(
            appearance::UI_FONT,
            16.into(),
            None,
        ))
        .unwrap();
        let click = |app: &Mercury, renderer: &mut iced::Renderer| {
            let mut ui = iced_runtime::UserInterface::build(
                app.view(),
                iced::Size::new(1220.0, 800.0),
                iced_runtime::user_interface::Cache::new(),
                renderer,
            );
            let mut found = Trigger(None);
            ui.operate(renderer, &mut found);
            let bounds = found.0.expect("the pill carries the menu's anchor");
            let mut messages = Vec::new();
            let _ = ui.update(
                &[
                    Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)),
                    Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)),
                ],
                mouse::Cursor::Available(bounds.center()),
                renderer,
                &mut clipboard::Null,
                &mut messages,
            );
            (
                bounds,
                messages
                    .iter()
                    .any(|message| matches!(message, Message::Reasoning(reasoning::Action::Open))),
            )
        };
        let (bounds, opened) = click(&app, &mut renderer);
        assert!(opened);
        // The menu also opens during a reply; the choice applies to the next turn.
        app.running = true;
        assert!(click(&app, &mut renderer).1);
        app.running = false;
        app.artwork = Some(shell_art::Artwork::Ascend);
        assert!(click(&app, &mut renderer).1);
        app.running = true;
        assert!(click(&app, &mut renderer).1);
        app.running = false;
        app.artwork = None;
        let _ = app.update(Message::Reasoning(reasoning::Action::Anchor(
            reasoning::key(&app),
            Some(bounds),
        )));
        let _ = app.update(Message::Reasoning(reasoning::Action::Pick("high")));
        assert_eq!(
            app.models.reasoning_label(app.config.kind),
            "High",
            "a pick from the opened menu sticks"
        );
    });
}

#[test]
fn the_reasoning_menu_marks_the_current_effort_and_explains_the_ultra_fallback() {
    isolated_ui_test(|| {
        let (mut app, _boot) = Mercury::new();
        app.config.kind = mercury_engine::ProviderKind::Auto;
        app.models.catalog = vec![mercury_engine::models::Model {
            id: app.config.model.clone(),
            reasoning_efforts: vec!["high".into(), "max".into(), "ultra".into()],
            ..Default::default()
        }];
        let menu = |app: &Mercury| {
            element_texts(reasoning::overlay(app, iced::Rectangle::default(), true))
        };
        for (kind, effort, title) in [
            (
                mercury_engine::ProviderKind::Auto,
                "ultra",
                "Ultra (sends Max on this route)",
            ),
            (mercury_engine::ProviderKind::Auto, "high", "High"),
            (mercury_engine::ProviderKind::CliProxyApi, "ultra", "Ultra"),
        ] {
            app.config.kind = kind;
            app.models.options.reasoning_effort = Some(effort.into());
            let shown = menu(&app);
            assert_eq!(
                shown.iter().filter(|label| label.as_str() == "●").count(),
                1,
                "{shown:?}"
            );
            assert!(shown.windows(2).any(|row| row == ["●", title]), "{shown:?}");
            if title == "High" {
                assert!(shown.iter().any(|label| label == "Ultra"), "{shown:?}");
            }
        }
    });
}

#[test]
fn keys_reach_the_screen_as_x_keysyms() {
    use iced::keyboard::{Key, key::Named};
    assert_eq!(bot_screen::keysym(&Key::Named(Named::Enter)), Some(0xff0d));
    assert_eq!(bot_screen::keysym(&Key::Character("a".into())), Some(0x61));
    assert_eq!(bot_screen::keysym(&Key::Character("é".into())), Some(0xe9));
    assert_eq!(
        bot_screen::keysym(&Key::Character("€".into())),
        Some(0x0100_20ac)
    );
}

/// A delayed action from the previous chat leaves the current message menu alone.
#[tokio::test]
async fn message_context_menu_toggles_and_ignores_stale_actions() {
    if !crate::interaction_tests::in_isolated_profile() {
        return;
    }
    let _root = test_root();
    let mut window = Window::new();
    window.until(|app| app.library.is_some()).await;
    let epoch = window.app.run_id;
    window.dispatch(Message::MessageMenu(epoch, 0, usize::MAX));
    assert_eq!(window.app.message_menu, Some((epoch, 0, usize::MAX)));
    window.dispatch(Message::MessageMenu(epoch, 0, usize::MAX));
    assert_eq!(window.app.message_menu, None);
    window.dispatch(Message::MessageMenu(epoch, 0, 0));
    window.dispatch(Message::Resend(epoch.wrapping_sub(1), 0));
    assert_eq!(window.app.message_menu, Some((epoch, 0, 0)));
    window.dispatch(Message::Resend(epoch, 0));
    assert_eq!(window.app.message_menu, None);
}

#[test]
fn the_transcript_marks_failed_mcp_results_without_treating_tool_data_as_status() {
    isolated_ui_test(|| {
        let (mut app, _boot) = Mercury::new();
        app.artwork = None;
        let saved_turn = json!({
            "prompt": "Use the tool", "context": "", "model": "fixture",
            "entries": [], "status": mercury_engine::Status::Complete
        });
        app.history
            .turns
            .push(serde_json::from_value(saved_turn).unwrap());
        // This is the envelope returned by the Python host's `broken` fixture.
        let failure = json!({"content":[{"type":"text","text":"boom"}],"isError":true});
        let success = json!({"content":[{"type":"text","text":"{\"error\":\"example data\"}"}],"isError":false});
        for (name, result, failed) in [
            ("mcp_shout__broken", failure.clone(), true),
            ("mcp__broken", failure.clone(), true),
            ("mcp_shout__greet", success, false),
            ("mcp_shout__data", json!({"isError":true}), false),
            (
                "mcp_shout__data",
                json!({"content":[],"isError":"true"}),
                false,
            ),
            ("read_file", failure, false),
            (
                "write_file",
                json!({"error":"Could not write the file"}),
                true,
            ),
        ] {
            app.history.turns[0].entries = vec![Entry::Tool {
                id: "tool-call".into(),
                name: name.into(),
                approved: true,
                result: result.to_string(),
                content: None,
            }];
            let shown = texts(&app);
            assert_eq!(
                shown.iter().any(|text| text == "Failed"),
                failed,
                "{name}: {result}"
            );
        }
    });
}

/// The composer context menu toggles, Select all selects the buffer, and Cut
/// removes the selection (the text side; the clipboard write is fire-and-forget).
#[tokio::test]
async fn composer_context_menu_actions() {
    if !crate::interaction_tests::in_isolated_profile() {
        return;
    }
    let root = test_root();
    let mut window = Window::new();
    window.until(|app| app.library.is_some()).await;

    window.app.composer = text_editor::Content::with_text("hello world");
    assert!(!window.app.composer_menu, "menu starts closed");
    window.dispatch(Message::ComposerMenu);
    assert!(window.app.composer_menu, "right-click opens the menu");
    window.dispatch(Message::ComposerMenu);
    assert!(!window.app.composer_menu, "second right-click closes it");

    window.dispatch(Message::ComposerSelectAll);
    assert!(!window.app.composer_menu, "action closes the menu");
    assert_eq!(
        window.app.composer.selection().as_deref(),
        Some("hello world"),
        "select all covers the buffer"
    );

    window.dispatch(Message::ComposerCut);
    assert!(
        window.app.composer.text().is_empty(),
        "cut removes the selection"
    );

    let epoch = window.app.run_id;
    window.dispatch(Message::PasteIntoComposer(
        epoch.wrapping_sub(1),
        window.app.draft_epoch,
        Some("old chat".into()),
    ));
    assert!(
        window.app.composer.text().is_empty(),
        "a stale clipboard result leaves the new chat alone"
    );
    window.dispatch(Message::PasteIntoComposer(
        epoch,
        window.app.draft_epoch,
        Some("current chat".into()),
    ));
    assert_eq!(window.app.composer.text().trim_end(), "current chat");

    let _ = root;
}

#[test]
fn transcript_text_is_paced_for_voice_and_hidden_windows() {
    use stream_pacing::Mode;
    isolated_ui_test(|| {
        let (mut app, _boot) = Mercury::new();
        let _ = app.update(Message::Onboarding(onboarding::Action::Close));
        let mode = |app: &mut Mercury| {
            let _ = app.update_synced(Message::Motion(motion::Event::Frame(
                std::time::Instant::now(),
            )));
            *app.stream_mode.borrow()
        };
        assert_eq!(mode(&mut app), Mode::Visible);
        let current = app.visibility_revision;
        let _ = app.update(Message::WindowMinimized(current, Some(true)));
        assert!(app.minimized);
        let _ = app.update(Message::WindowMinimized(
            current.wrapping_sub(1),
            Some(false),
        ));
        assert!(app.minimized, "a stale minimize probe is ignored");
        assert_eq!(mode(&mut app), Mode::Hidden);
        app.voice.recording = true;
        assert_eq!(mode(&mut app), Mode::LiveVoice, "dictation streams at once");
        app.voice.wake_listening = true;
        assert_eq!(
            mode(&mut app),
            Mode::Hidden,
            "a wake listener is not dictation"
        );
        app.voice.recording = false;
        app.voice.wake_listening = false;
        app.minimized = false;
        assert_eq!(mode(&mut app), Mode::Visible);
    });
}

/// The widget operations a task yields, drained while the runtime keeps running. A blocking drain
/// (a nested `futures::executor::block_on`) parks this single-threaded test's only worker, so the
/// first task that awaits runtime I/O never completes: on Linux, OS notification delivery opens a
/// D-Bus connection. The bound covers a task that never answers at all: it is not a widget
/// operation, and the mutation shards rerun this suite once per broken line.
async fn widget_operations(task: Task<Message>) -> Vec<Box<dyn iced_core::widget::Operation>> {
    let Some(mut stream) = iced_runtime::task::into_stream(task) else {
        return vec![];
    };
    let mut operations = vec![];
    while let Ok(Some(action)) = tokio::time::timeout(Duration::from_secs(5), stream.next()).await {
        if let iced_runtime::Action::Widget(operation) = action {
            operations.push(operation)
        }
    }
    operations
}

/// Pins the drain above: this task only finishes if the runtime advances while the stream is
/// drained, so a blocking drain hangs here instead of in the focus fixture that a mutation shard
/// reruns.
#[tokio::test]
async fn draining_a_task_that_awaits_runtime_io_does_not_deadlock() {
    let task = Task::perform(
        async { tokio::time::sleep(Duration::from_millis(20)).await },
        |_| Message::Motion(motion::Event::Frame(std::time::Instant::now())),
    );
    assert!(
        widget_operations(task).await.is_empty(),
        "a pending task is not a widget operation"
    );
}

#[tokio::test]
async fn the_composer_takes_focus_only_after_the_main_window_opens() {
    if !in_isolated_profile() {
        return;
    }
    let (mut app, boot) = Mercury::new();
    let main = app
        .webview
        .window
        .expect("startup reserves the main window");
    // The boot batch runs every startup task in parallel, so walk it only up to
    // the window-open acknowledgement.
    let mut stream = iced_runtime::task::into_stream(boot).expect("boot runs tasks");
    let mut opened = false;
    while !opened {
        let Some(action) = tokio::time::timeout(Duration::from_secs(30), stream.next())
            .await
            .transpose()
        else {
            panic!(
                "the startup batch never opened the window. Last banner: {:?}",
                app.banner.as_ref().map(|b| &b.text)
            );
        };
        let action = action.expect("the startup batch opened the window");
        match action {
            iced_runtime::Action::Widget(_) => {
                panic!("a widget operation ran before the window opened")
            }
            iced_runtime::Action::Window(iced_runtime::window::Action::Open(..)) => opened = true,
            _ => {}
        }
    }
    drop(stream);

    assert!(!app.main_window_ready);
    assert!(
        widget_operations(app.update(Message::WindowId(Some(iced::window::Id::unique()))))
            .await
            .is_empty(),
        "another window does not acknowledge the main window"
    );
    let mut focus = widget_operations(app.update(Message::WindowId(Some(main)))).await;
    assert_eq!(
        focus.len(),
        1,
        "the open acknowledgement focuses the composer"
    );
    assert!(
        focuses_composer(&mut focus[0]),
        "and the operation targets {COMPOSER_ID}"
    );
    assert!(
        widget_operations(app.update(Message::WindowId(Some(main))))
            .await
            .is_empty(),
        "a later window event does not steal focus"
    );

    use iced_core::widget::{Id, Operation, operation::Focusable};
    struct Probe {
        focused: bool,
        unfocused: bool,
    }
    impl Focusable for Probe {
        fn is_focused(&self) -> bool {
            self.focused
        }
        fn focus(&mut self) {
            self.focused = true;
        }
        fn unfocus(&mut self) {
            self.unfocused = true;
        }
    }
    fn focuses_composer(operation: &mut Box<dyn Operation>) -> bool {
        let mut probe = Probe {
            focused: false,
            unfocused: false,
        };
        operation.focusable(
            Some(&Id::new(COMPOSER_ID)),
            iced::Rectangle::default(),
            &mut probe,
        );
        probe.focused && !probe.unfocused
    }
}

#[test]
fn the_portal_theme_returns_when_the_kde_scheme_disappears() {
    isolated_ui_test(|| {
        let home = tempfile::tempdir().unwrap();
        std::fs::create_dir(home.path().join(".config")).unwrap();
        let scheme = home.path().join(".config/kdeglobals");
        std::fs::write(&scheme, "[Colors:Window]\nBackgroundNormal=0,0,0\n").unwrap();
        // SAFETY: Only this synchronous theme test runs in the isolated child, with no concurrent environment readers.
        unsafe {
            std::env::set_var("XDG_CURRENT_DESKTOP", "KDE");
            std::env::set_var("HOME", home.path());
            std::env::remove_var("KDE_FULL_SESSION");
            std::env::remove_var("XDG_CONFIG_HOME");
        }
        let (mut app, _boot) = Mercury::new();
        app.appearance.preferences.mode = appearance::Mode::System;
        let _ = app.update(Message::SystemTheme(iced::theme::Mode::Light));
        assert!(
            app.system_dark,
            "the KDE scheme overrides the light portal event"
        );
        assert!(app.dark);

        std::fs::remove_file(&scheme).unwrap();
        let _ = app.update(Message::SystemThemePoll);
        assert!(
            !app.system_dark,
            "the poll falls back to the retained portal mode"
        );
        assert!(!app.dark);

        std::fs::write(&scheme, "[General]\nColorScheme=BreezeDark\n").unwrap();
        let _ = app.update(Message::SystemTheme(iced::theme::Mode::Light));
        std::fs::remove_file(&scheme).unwrap();
        let _ = app.update(Message::SystemTheme(iced::theme::Mode::Dark));
        assert!(app.portal_dark, "the latest portal event is retained");
        assert!(app.system_dark, "and is used once the file is gone");
    });
}

#[test]
fn a_focus_change_probes_the_window_with_a_new_revision_and_only_real_windows_are_ready() {
    isolated_ui_test(|| {
        let (mut app, _boot) = Mercury::new();
        let _ = app.update(Message::WindowId(None));
        assert!(!app.main_window_ready);
        let main = app
            .webview
            .window
            .expect("startup reserves the main window");
        let _ = app.update(Message::WindowId(Some(iced::window::Id::unique())));
        assert!(
            !app.main_window_ready,
            "another window cannot stand in for the main window"
        );
        let _ = app.update(Message::WindowId(Some(main)));
        assert!(app.main_window_ready);
        let before = app.visibility_revision;
        let _ = app.update(Message::Notification(notifications::Action::Focus(false)));
        let _ = app.update(Message::Notification(notifications::Action::Focus(false)));
        assert_eq!(
            app.visibility_revision,
            before + 2,
            "each focus change is a new probe"
        );
    });
}

#[test]
fn a_paused_reply_reads_as_continuing_and_lets_drafts_queue() {
    isolated_ui_test(|| {
        let (mut app, _boot) = Mercury::new();
        let _ = app.update(Message::Onboarding(onboarding::Action::Close));
        app.history.turns.push(mercury_engine::Turn {
            message_times: vec![],
            attachments: vec![],
            prompt: "Write a long answer".into(),
            context: String::new(),
            model: "m".into(),
            entries: vec![Entry::Assistant {
                continuation: None,
                text: "Partial".into(),
                calls: vec![],
            }],
            status: mercury_engine::Status::Interrupted,
        });
        app.rebuild_markdown();
        let shown = texts(&app);
        assert!(
            shown
                .iter()
                .any(|t| t == "Stopped. Partial response saved.")
                && !shown.iter().any(|t| t == "Continuing…"),
            "{shown:?}"
        );
        assert!(
            !app.offers_queue(true),
            "an idle chat sends instead of queueing"
        );
        app.chat.pause.completed(true, Some(1));
        assert!(texts(&app).iter().any(|t| t == "Continuing…"));
        assert!(app.offers_queue(true));
        assert!(
            !app.offers_queue(false),
            "an empty draft has nothing to queue"
        );
        app.chat.pause = Default::default();
        app.running = true;
        assert!(app.offers_queue(true));
    });
}

#[test]
fn a_redirected_remote_reply_streams_into_its_own_entry() {
    isolated_ui_test(|| {
        let (mut app, _boot) = Mercury::new();
        app.history.turns.push(mercury_engine::Turn {
            message_times: vec![],
            attachments: vec![],
            prompt: "Write a long answer".into(),
            context: String::new(),
            model: "m".into(),
            entries: vec![Entry::Assistant {
                continuation: None,
                text: "The old partial answer".into(),
                calls: vec![],
            }],
            status: mercury_engine::Status::Running,
        });
        app.rebuild_markdown();
        let event = |kind: &str, payload: Value| {
            remote::Update::Event(json!({"type": kind, "payload": payload}))
        };
        let _ = app.gateway_update(event(
            "message.correction",
            json!({"text": "Keep it short", "segment": 0}),
        ));
        let _ = app.gateway_update(event(
            "message.delta",
            json!({"text": "Short.", "segment": 1, "offset": 0}),
        ));
        let entries = &app.history.turns[0].entries;
        assert!(
            matches!(&entries[1], Entry::User { text } if text == "Keep it short"),
            "{entries:?}"
        );
        assert!(
            matches!(&entries[2], Entry::Assistant { text, .. } if text == "Short."),
            "{entries:?}"
        );
        assert_eq!(app.rendered[0].len(), entries.len());
    });
}

fn compacted_history(app: &mut Mercury, summary: &str) {
    let turn = |prompt: String, reply: &str| mercury_engine::Turn {
        message_times: vec![],
        attachments: vec![],
        prompt,
        context: String::new(),
        model: "m".into(),
        entries: vec![
            Entry::Tool {
                id: "t".into(),
                name: "clock".into(),
                approved: true,
                result: "12345678".into(),
                content: None,
            },
            Entry::Assistant {
                continuation: None,
                text: reply.into(),
                calls: vec![],
            },
        ],
        status: mercury_engine::Status::Complete,
    };
    app.history.turns = vec![
        turn("a".repeat(4000), &"b".repeat(4000)),
        turn("p".repeat(1000), "done"),
    ];
    if !summary.is_empty() {
        let mut saved = serde_json::to_value(&app.history).unwrap();
        saved["summary"] = json!({"through": 1, "text": summary});
        app.history = serde_json::from_value(saved).unwrap();
    }
}

#[test]
fn the_context_gauge_counts_the_summary_in_place_of_compacted_turns() {
    isolated_ui_test(|| {
        let (mut app, _boot) = Mercury::new();
        compacted_history(&mut app, &"s".repeat(400));
        assert_eq!(
            app.context_parts(),
            [
                ("Your messages", 250),
                ("Replies", 1),
                ("Tool results", 2),
                ("Summary", 100)
            ]
        );
    });
}

#[test]
fn the_context_gauge_counts_retained_references_and_attachments() {
    isolated_ui_test(|| {
        let (mut app, _boot) = Mercury::new();
        let session = tempfile::tempdir().unwrap();
        let text = mercury_engine::Attachment::capture_bytes(
            session.path(),
            "notes.txt".into(),
            &vec![b'a'; 120_000],
        )
        .unwrap();
        let image = mercury_engine::Attachment::capture_bytes(
            session.path(),
            "image.png".into(),
            b"\x89PNG\r\n\x1a\nfixture",
        )
        .unwrap();
        compacted_history(&mut app, &"s".repeat(400));
        // Compacted source material is represented by the summary, not counted twice.
        app.history.turns[0].context = "old reference".repeat(10_000);
        app.history.turns[0].attachments = vec![text.clone(), image.clone()];
        app.history.turns[1].context = "r".repeat(4_000);
        app.history.turns[1].attachments = vec![text, image];
        assert_eq!(
            app.context_parts(),
            [
                ("Your messages", 32_850),
                ("Replies", 1),
                ("Tool results", 2),
                ("Summary", 100)
            ]
        );
    });
}

#[test]
fn the_context_popup_reports_the_share_used_and_lists_a_summary_only_when_there_is_one() {
    isolated_ui_test(|| {
        let (mut app, _boot) = Mercury::new();
        app.artwork = None;
        app.statusbar.preferences.hidden.remove("context-usage");
        // 2,251 tokens of 9,004: exactly a quarter.
        app.models.catalog = vec![mercury_engine::models::Model {
            id: app.config.model.clone(),
            name: "Fixture".into(),
            context_length: Some(9004),
            ..Default::default()
        }];
        app.statusbar.menu = Some(statusbar::Menu::Context);
        compacted_history(&mut app, "");
        for turn in &mut app.history.turns {
            turn.entries
                .retain(|entry| !matches!(entry, Entry::Tool { .. }));
        }
        let shown = texts(&app);
        assert!(
            shown.iter().any(|text| text == "2.3k / 9.0k · 25%"),
            "{shown:?}"
        );
        assert!(shown.iter().any(|text| text == "~25% full"), "{shown:?}");
        assert!(
            shown.iter().any(|text| text == "Tool results"),
            "a kind with nothing in it still has its row"
        );
        assert!(!shown.iter().any(|text| text == "Summary"));
        compacted_history(&mut app, &"s".repeat(400));
        assert!(texts(&app).iter().any(|text| text == "Summary"));
    });
}

#[test]
fn the_composer_offers_reasoning_for_a_model_that_supports_either_parameter() {
    isolated_ui_test(|| {
        let (mut app, _boot) = Mercury::new();
        app.artwork = None;
        let label = app.models.reasoning_label(app.config.kind).to_owned();
        let count = |app: &Mercury| texts(app).iter().filter(|text| **text == label).count();
        let model = |parameter: &str| mercury_engine::models::Model {
            id: app.config.model.clone(),
            name: "Fixture".into(),
            supported_parameters: vec![parameter.into()],
            ..Default::default()
        };
        app.models.catalog = vec![model("temperature")];
        let without = count(&app);
        for parameter in ["reasoning", "reasoning_effort"] {
            app.models.catalog = vec![model(parameter)];
            assert_eq!(count(&app), without + 1, "{parameter}");
        }
    });
}

#[test]
fn scrolling_back_to_the_bottom_reanchors_once() {
    isolated_ui_test(|| {
        let (mut app, _boot) = Mercury::new();
        let offset = widget::scrollable::AbsoluteOffset { x: 0.0, y: 400.0 };
        app.follow_stream = false;
        let resumed = app.update_inner(Message::Scrolled(false, true, offset));
        assert!(app.follow_stream);
        assert!(
            iced_runtime::task::into_stream(resumed).is_some(),
            "the view snaps to the end"
        );
        let following = app.update_inner(Message::Scrolled(false, true, offset));
        assert!(
            iced_runtime::task::into_stream(following).is_none(),
            "already anchored"
        );
    });
}

#[test]
fn a_finished_reply_is_read_while_the_wake_listener_holds_the_microphone() {
    isolated_ui_test(|| {
        let (mut app, _boot) = Mercury::new();
        app.voice.install_voices(vec![voice::Voice {
            id: "v".into(),
            name: "Fixture".into(),
            locale: String::new(),
        }]);
        let reads = |app: &mut Mercury, edit: &dyn Fn(&mut voice::State)| {
            let voice = &mut app.voice;
            (
                voice.preferences.auto_read,
                voice.conversation,
                voice.recording,
                voice.authorizing,
                voice.finishing,
                voice.wake_listening,
            ) = (false, false, false, false, false, false);
            edit(voice);
            app.reads_replies_now()
        };
        assert!(reads(&mut app, &|v| v.preferences.auto_read = true));
        assert!(reads(&mut app, &|v| v.conversation = true));
        assert!(!reads(&mut app, &|_| {}));
        assert!(
            !reads(&mut app, &|v| {
                v.preferences.auto_read = true;
                v.recording = true;
            }),
            "dictation is not talked over"
        );
        assert!(!reads(&mut app, &|v| {
            v.preferences.auto_read = true;
            v.authorizing = true;
        }));
        assert!(!reads(&mut app, &|v| {
            v.preferences.auto_read = true;
            v.finishing = true;
        }));
        assert!(reads(&mut app, &|v| {
            v.preferences.auto_read = true;
            v.recording = true;
            v.wake_listening = true;
        }));
    });
}

#[test]
fn a_new_window_carries_the_remote_scope_of_the_chat_it_opens() {
    isolated_ui_test(|| {
        let (mut app, _boot) = Mercury::new();
        app.chat.scope = Some("p1".into());
        assert_eq!(
            app.window_scope("chat"),
            WindowScope::default(),
            "a local chat has no remote scope"
        );
        let root = app.library.as_ref().unwrap().root().to_owned();
        app.connections.config.mode = connections::Mode::Remote;
        let origin = "http://127.0.0.1:1";
        app.connections.config.url = origin.into();
        connections::save_test_token(&root, origin, "test-token").unwrap();
        app.refresh_gateway_route();
        let view_key = remote::Route::remote(&root, origin, "")
            .unwrap()
            .view_key()
            .unwrap();
        let summary = remote::remote_summary(&root, &view_key, &json!({"id":"remote-a"})).unwrap();
        app.open_gateway_chat(summary.clone());
        app.chat.scope = Some("p1".into());
        let group = mercury_library::RosterAudience::Group {
            group_id: "g1".into(),
        };
        app.sessions = vec![SessionSummary {
            id: "group-chat".into(),
            roster_audience: Some(group.clone()),
            ..summary
        }];
        assert_eq!(
            app.window_scope("group-chat"),
            WindowScope {
                project: None,
                roster: Some(group)
            }
        );
        let project = app.window_scope("remote-a");
        assert_eq!(
            project,
            WindowScope {
                project: Some("p1".into()),
                roster: None
            }
        );
        assert_eq!(WindowScope::default().args("s1"), ["--open-session", "s1"]);
        assert_eq!(project.args("s1")[2], "--open-scope");
    });
}
#[test]
fn a_prompt_is_not_queued_without_its_loading_attachment() {
    isolated_ui_test(|| {
        let (mut app, _boot) = Mercury::new();
        app.running = true;
        app.draft_files.pending = 1;
        app.composer = text_editor::Content::with_text("What is in this file?");
        let _task = app.update(Message::Submit(chat_view::Delivery::Queue));
        assert_eq!(app.composer.text().trim(), "What is in this file?");
        assert!(app.chat.pending_queue.is_empty() && !app.chat.submitting);
        assert!(
            app.banner
                .as_ref()
                .is_some_and(|banner| banner.text.contains("attachment"))
        );
        app.banner = None;
        app.draft_files.pending = 0;
        let _task = app.update(Message::Submit(chat_view::Delivery::Queue));
        assert!(
            !app.banner
                .as_ref()
                .is_some_and(|banner| banner.text.contains("Wait for the attachment"))
        );
    });
}

#[test]
fn a_draft_with_only_a_finished_file_can_be_sent_from_the_button() {
    isolated_ui_test(|| {
        let (mut app, _boot) = Mercury::new();
        assert!(!app.composer_has_payload());
        let dir = tempfile::tempdir().unwrap();
        let file = mercury_engine::Attachment::capture_bytes(
            dir.path(),
            "notes.txt".into(),
            b"fixture notes",
        )
        .unwrap();
        app.draft_files.files.push(file);
        assert!(app.composer_has_payload());
    });
}

#[test]
fn a_new_window_starts_in_the_scope_of_the_chat_it_opens() {
    let group = WindowScope {
        project: None,
        roster: Some(mercury_library::RosterAudience::Group {
            group_id: "g1".into(),
        }),
    };
    let project = WindowScope {
        project: Some("p1".into()),
        roster: None,
    };
    for scope in [group, project] {
        let args = ["mercury", "--open-session", "s1", "--open-scope"]
            .map(String::from)
            .into_iter()
            .chain([serde_json::to_string(&scope).unwrap()]);
        assert_eq!(WindowScope::from_args(args), scope);
    }
    assert_eq!(
        WindowScope::from_args(["mercury", "--open-session", "s1"].map(String::from)),
        WindowScope::default()
    );
}

/// Agents is a rail destination in the portal shell (a page, nothing floating over it) and a card
/// over the chat in the classic shell. Either way its view is drawn once.
#[test]
fn the_agents_destination_is_a_page_in_the_portal_and_an_overlay_in_the_classic_shell() {
    isolated_ui_test(|| {
        let (mut app, _boot) = Mercury::new();
        let count = |app: &Mercury| {
            element_texts(app.view())
                .iter()
                .filter(|text| *text == "Provider")
                .count()
        };
        for (artwork, floating) in [
            (Some(shell_art::Artwork::Ascend), None),
            (None, Some("Agents".to_owned())),
        ] {
            app.artwork = artwork;
            app.screen = Screen::Chat;
            let without = count(&app);
            app.screen = Screen::Agents;
            assert_eq!(
                count(&app),
                without + 1,
                "the agents view is drawn exactly once (portal: {})",
                artwork.is_some()
            );
            assert_eq!(
                app.floating_surface(),
                floating,
                "portal: {}",
                artwork.is_some()
            );
        }
    });
}

#[test]
fn the_cache_item_shows_what_the_gateway_reported_about_the_prompt_cache() {
    isolated_ui_test(|| {
        let (mut app, _boot) = Mercury::new();
        app.artwork = None;
        app.statusbar.preferences.hidden.remove("cache-hit-rate");
        let event = |usage: Value| {
            remote::Update::Event(json!({"type": "session.usage", "payload": {"usage": usage}}))
        };
        assert!(
            texts(&app).iter().any(|text| text == "—"),
            "nothing reported yet"
        );
        let _ = app.gateway_update(event(
            json!({"prompt": 400, "cache_read": 300, "cache_hit_pct": 75}),
        ));
        assert!(
            texts(&app).iter().any(|text| text == "75%"),
            "{:?}",
            texts(&app)
        );
        // The stock gateway leaves the share out when nothing was read from the cache.
        let _ = app.gateway_update(event(json!({"prompt": 400, "cache_read": 0})));
        assert_eq!(app.statusbar.cache, statusbar::Cache::Missed);
        assert!(!texts(&app).iter().any(|text| text == "75%"));
        // A report that counts no prompt says nothing about the cache.
        let _ = app.gateway_update(event(json!({"model": "m"})));
        assert_eq!(app.statusbar.cache, statusbar::Cache::Missed);
        let _ = app.gateway_update(event(
            json!({"prompt": 400, "cache_read": 100, "cache_hit_pct": 25}),
        ));
        let _ = app.gateway_update(event(json!({"prompt": 0, "cache_read": 0})));
        assert_eq!(
            app.statusbar.cache,
            statusbar::Cache::Hit(25),
            "a zero-prompt report keeps the last share"
        );
        assert_eq!(
            statusbar::Cache::Unreported.tooltip(),
            "Prompt cache hit rate (not reported by this provider)"
        );
        assert_eq!(
            statusbar::Cache::Missed.tooltip(),
            "Nothing was read from the prompt cache"
        );
        assert_eq!(
            statusbar::Cache::Hit(75).tooltip(),
            "Share of the prompt read from the prompt cache"
        );
    });
}
