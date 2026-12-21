use crate::Mercury;

pub(crate) fn tick(app: &mut Mercury) {
    if let Some(source) = super::Source::new(
        app.library.as_ref(),
        app.connections.config.mode == crate::connections::Mode::Local,
    ) && let Some(observation) = super::Seen::default().read(&source)
    {
        app.observe_profile(observation);
        app.flush_profile();
    }
}

#[test]
fn unchanged_reads_stay_silent_and_a_rename_defers_publication() {
    crate::interaction_tests::isolated_ui_test(|| {
        let (mut app, _) = Mercury::new();
        let source = super::Source::new(app.library.as_ref(), true).unwrap();
        let mut seen = super::Seen::default();
        let observation = seen.read(&source).unwrap();
        assert!(seen.read(&source).is_none());
        app.rename = Some("draft".into());
        app.observe_profile(observation);
        app.flush_profile();
        assert!(app.sync.pending.is_some());
        app.rename = None;
        app.flush_profile();
        assert!(app.sync.pending.is_none());
        assert!(app.sync.last_read.is_some());
        let mut stale = super::Seen::default().read(&source).unwrap();
        stale.source.local = !source.local;
        app.observe_profile(stale);
        assert!(app.sync.pending.is_none());
    });
}

#[test]
fn a_late_read_cannot_displace_a_newer_snapshot_waiting_for_a_rename() {
    crate::interaction_tests::isolated_ui_test(|| {
        let (mut app, _) = Mercury::new();
        let source = super::Source::new(app.library.as_ref(), true).unwrap();
        let other = mercury_library::Library::open(source.library.root()).unwrap();
        let made = other.create_session(None, None).unwrap();
        let mut seen = super::Seen::default();
        let early = seen.read(&source).unwrap();

        app.refresh_sessions();
        app.rename = Some("draft".into());
        other
            .rename_session(&made.id, "Newer in another window")
            .unwrap();
        let latest = seen.read(&source).unwrap();
        app.observe_profile(latest);
        app.observe_profile(early);
        app.flush_profile();
        let snapshot = app.sync.take_catalog(app.library.as_ref(), true).unwrap();
        assert_eq!(
            snapshot.session(&made.id).unwrap().title,
            "Newer in another window"
        );
        assert!(seen.read(&source).is_none());
    });
}

#[test]
fn a_chat_made_in_another_window_shows_up_here() {
    if !crate::interaction_tests::in_isolated_profile() {
        return;
    }
    let (mut app, _) = Mercury::new();
    let root = app.library.as_ref().unwrap().root().to_owned();
    // This window holds no chat, so the other process may reuse the empty one it made at launch.
    app.current = None;
    app.session = None;
    app.refresh_sessions();
    tick(&mut app);
    // Another process opens the same library and makes a chat.
    std::thread::sleep(std::time::Duration::from_millis(20));
    let other = mercury_library::Library::open(&root).unwrap();
    let made = other.create_session(None, None).unwrap();
    other.rename_session(&made.id, "Made elsewhere").unwrap();
    mercury_engine::Session::open(&made.directory)
        .unwrap()
        .record_turn(mercury_engine::Turn {
            message_times: vec![],
            context: String::new(),
            attachments: vec![],
            prompt: "Hi".into(),
            model: "m".into(),
            entries: vec![mercury_engine::Entry::Assistant {
                continuation: None,
                text: "Hello".into(),
                calls: vec![],
            }],
            status: mercury_engine::Status::Complete,
        })
        .unwrap();
    other.touch_session(&made.id).unwrap();
    assert!(!app.sessions.iter().any(|s| s.id == made.id));
    tick(&mut app);
    assert!(
        app.sessions
            .iter()
            .any(|s| s.id == made.id && s.title == "Made elsewhere"),
        "the other window's chat is listed"
    );
}
