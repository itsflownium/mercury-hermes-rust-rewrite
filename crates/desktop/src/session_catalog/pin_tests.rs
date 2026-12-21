use super::*;

async fn press(
    app: &mut Mercury,
    direction: Named,
    status: iced::event::Status,
    modifiers: Modifiers,
) {
    let key = Key::Named(direction);
    let task = app.dispatch_keyboard(
        keyboard::Event::KeyPressed {
            key: key.clone(),
            modified_key: key,
            physical_key: keyboard::key::Physical::Unidentified(
                keyboard::key::NativeCode::Unidentified,
            ),
            location: keyboard::Location::Standard,
            modifiers,
            text: None,
            repeat: false,
        },
        status,
    );
    use iced::futures::StreamExt;
    if let Some(mut messages) = iced_runtime::task::into_stream(task) {
        let result = tokio::time::timeout(std::time::Duration::from_secs(30), messages.next())
            .await
            .unwrap();
        let Some(iced_runtime::Action::Output(Message::PinMoved(epoch, status))) = result else {
            panic!("the keyboard move must finish with a pin acknowledgement")
        };
        status.as_ref().unwrap();
        let _ = app.update(Message::PinMoved(epoch, status));
    }
}

#[tokio::test]
async fn alt_arrows_move_one_visible_pin_and_respect_focus_and_bounds() {
    use iced::event::Status::{Captured, Ignored};
    if !interaction_tests::in_isolated_profile() {
        return;
    }
    let root = PathBuf::from(std::env::var_os("MERCURY_DATA_DIR").unwrap());
    let config = mercury_engine::Config {
        base_url: "http://127.0.0.1:1/v1".into(),
        model: "pin-fixture".into(),
        api_key: String::new(),
        ..Default::default()
    };
    Preferences::save(&config, None).unwrap();
    let host = mercury_gateway::GatewayHost::bind(([127, 0, 0, 1], 0).into())
        .await
        .unwrap();
    let _owner = host
        .start_profile(mercury_gateway::GatewayConfig::new(&root, config))
        .await
        .unwrap();
    let (mut app, _) = Mercury::new();
    app.onboarding.open = false;
    app.screen = Screen::Chat;
    app.fresh_draft = false;
    app.sidebar_open = true;
    app.pinned_collapsed = false;
    let library = app.library.clone().unwrap();
    for title in ["First", "Second", "Third"] {
        let session = super::tests::saved(&library, None, title);
        library.set_pinned(&session.id, true).unwrap();
    }
    let list = || {
        library
            .list_sessions(&SessionQuery {
                pinned: Some(true),
                ..Default::default()
            })
            .unwrap()
    };
    let order = || list().into_iter().map(|s| s.id).collect::<Vec<_>>();
    let mut expected = order();
    app.sessions = list();
    app.current = Some(app.sessions[1].clone());
    press(&mut app, Named::ArrowUp, Captured, Modifiers::ALT).await;
    press(
        &mut app,
        Named::ArrowUp,
        Ignored,
        Modifiers::ALT | Modifiers::SHIFT,
    )
    .await;
    app.models.picker = true;
    press(&mut app, Named::ArrowUp, Ignored, Modifiers::ALT).await;
    app.models.picker = false;
    app.pinned_collapsed = true;
    press(&mut app, Named::ArrowUp, Ignored, Modifiers::ALT).await;
    app.pinned_collapsed = false;
    assert_eq!(order(), expected);
    for (direction, from, to) in [
        (Named::ArrowUp, 1, 0),
        (Named::ArrowUp, 0, 0),
        (Named::ArrowDown, 0, 1),
        (Named::ArrowDown, 1, 2),
        (Named::ArrowDown, 2, 2),
    ] {
        app.sessions = list();
        press(&mut app, direction, Ignored, Modifiers::ALT).await;
        expected.swap(from, to);
        assert_eq!(order(), expected);
    }
}
