use super::*;
#[test]
fn workspace_picker_requests_directories_and_forwards_the_result() {
    for result in [
        Ok(Some(PathBuf::from("work space"))),
        Ok(None),
        Err("unavailable".to_owned()),
    ] {
        let selected = choose_folder(|title, directories| {
            assert_eq!(title, "Choose a Mercury workspace");
            assert!(directories);
            result.clone()
        });
        assert_eq!(selected, result);
    }
}
#[cfg(test)]
fn isolated(run: impl FnOnce()) {
    if interaction_tests::in_isolated_profile() {
        run();
    }
}
#[test]
fn the_system_theme_poll_follows_the_kde_scheme_only_in_system_mode() {
    isolated(|| {
        let config = tempfile::tempdir().unwrap();
        std::fs::write(
            config.path().join("kdeglobals"),
            "[Colors:Window]\nBackgroundNormal=0,0,0\n",
        )
        .unwrap();
        // SAFETY: Only this synchronous theme test runs in the isolated child, with no concurrent environment readers.
        unsafe {
            std::env::set_var("XDG_CONFIG_HOME", config.path());
            std::env::set_var("XDG_CURRENT_DESKTOP", "KDE");
            std::env::remove_var("KDE_FULL_SESSION");
        }
        let (mut app, _boot) = Mercury::new();
        app.appearance.preferences.mode = appearance::Mode::System;
        app.system_dark = false;
        app.dark = false;
        let _ = app.update(Message::SystemThemePoll);
        assert!(
            app.system_dark && app.dark,
            "a dark KDE scheme applies while following the system"
        );

        std::fs::write(
            config.path().join("kdeglobals"),
            "[Colors:Window]\nBackgroundNormal=255,255,255\n",
        )
        .unwrap();
        let _ = app.update(Message::SystemThemePoll);
        assert!(
            !app.system_dark && !app.dark,
            "a light KDE scheme replaces the dark one"
        );

        app.appearance.preferences.mode = appearance::Mode::Light;
        std::fs::write(
            config.path().join("kdeglobals"),
            "[Colors:Window]\nBackgroundNormal=0,0,0\n",
        )
        .unwrap();
        let _ = app.update(Message::SystemThemePoll);
        assert!(!app.system_dark, "a fixed preference ignores KDE's scheme");
    });
}
#[test]
fn subscriptions_follow_the_system_theme_only_on_kde_in_system_mode() {
    isolated(|| {
        // SAFETY: Only this synchronous theme test runs in the isolated child, with no concurrent environment readers.
        unsafe {
            std::env::set_var("XDG_CURRENT_DESKTOP", "KDE");
            std::env::remove_var("KDE_FULL_SESSION");
        }
        let (mut app, _boot) = Mercury::new();
        app.appearance.preferences.mode = appearance::Mode::System;
        let system = app.subscription().units();
        app.appearance.preferences.mode = appearance::Mode::Light;
        let light = app.subscription().units();
        assert_eq!(system, light + 1, "following the system adds the KDE poll");

        // SAFETY: Only this synchronous theme test runs in the isolated child, with no concurrent environment readers.
        unsafe { std::env::set_var("XDG_CURRENT_DESKTOP", "GNOME") };
        app.appearance.preferences.mode = appearance::Mode::System;
        let other_system = app.subscription().units();
        app.appearance.preferences.mode = appearance::Mode::Light;
        let other_light = app.subscription().units();
        assert_eq!(other_system, other_light, "only KDE needs the poll");
    });
}
#[test]
fn subscriptions_start_and_stop_with_the_wake_word_and_automatic_update_checking() {
    isolated(|| {
        let (mut app, _boot) = Mercury::new();
        let units = |app: &Mercury| app.subscription().units();

        app.voice.preferences.wake_word = false;
        app.voice.wake_listening = false;
        let quiet = units(&app);
        app.voice.preferences.wake_word = true;
        assert_eq!(units(&app), quiet + 1, "the wake word adds the rearm poll");
        app.voice.wake_listening = true;
        assert_eq!(
            units(&app),
            quiet,
            "an armed listener does not add another poll"
        );
        app.voice.preferences.wake_word = false;
        assert_eq!(
            units(&app),
            quiet,
            "turning the wake word off stops the poll"
        );

        app.updates.at_startup = false;
        app.secondary = false;
        let quiet = units(&app);
        app.updates.at_startup = true;
        assert_eq!(
            units(&app),
            quiet + 1,
            "automatic checking adds the recheck timer"
        );
        app.secondary = true;
        assert_eq!(
            units(&app),
            quiet,
            "a secondary window does not check for updates"
        );
        app.updates.at_startup = false;
        app.secondary = false;
        assert_eq!(
            units(&app),
            quiet,
            "turning automatic checking off stops the timer"
        );
    });
}
/// The child is this test again, started as `<tests> gateway <this test> --exact`: `run` then
/// reads a gateway command whose first option is the test's name, which the gateway refuses.
#[test]
fn the_entry_point_hands_a_gateway_command_to_the_gateway_before_it_opens_a_window() {
    const NAME: &str =
        "tests::the_entry_point_hands_a_gateway_command_to_the_gateway_before_it_opens_a_window";
    if std::env::args().nth(1).as_deref() == Some("gateway") {
        let _ = run();
        return;
    }
    let profile = tempfile::tempdir().unwrap();
    for (locale, prefix) in [
        ("en", "Gateway startup failed: "),
        ("zh-CN", "网关启动失败："),
        ("zh-Hant", "閘道啟動失敗："),
    ] {
        let child = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["gateway", NAME, "--exact", "--nocapture"])
            .env("MERCURY_LANGUAGE", locale)
            .env("MERCURY_DATA_DIR", profile.path().join("data"))
            .env("HERMES_HOME", profile.path().join("home"))
            .output()
            .unwrap();
        assert_eq!(
            child.status.code(),
            Some(1),
            "the gateway's refusal ends the process"
        );
        assert!(
            String::from_utf8_lossy(&child.stderr)
                .contains(&format!("{prefix}Unknown option: {NAME}"))
        );
    }
}
#[cfg(target_os = "linux")]
#[test]
fn the_main_window_is_identified_as_the_packaged_desktop_entry() {
    let id = window_settings(1.0).platform_specific.application_id;
    let entry = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../packaging/linux")
        .join(format!("{id}.desktop"));
    let entry = std::fs::read_to_string(entry)
        .expect("the package installs a desktop entry named after the window's id");
    assert!(
        entry
            .lines()
            .any(|line| line == format!("StartupWMClass={id}")),
        "X11 matches the window to the entry by its class"
    );
}
#[test]
fn only_linux_opens_the_main_window_without_the_desktops_title_bar() {
    assert_eq!(window_settings(1.0).decorations, !cfg!(target_os = "linux"));
}
#[test]
fn preferences_have_no_credential_field() {
    let value = serde_json::to_value(Preferences {
        base_url: "https://example.test/v1".into(),
        model: "example".into(),
        kind: ProviderKind::Auto,
        endpoint: Some("endpoint-1".into()),
        ..Default::default()
    })
    .unwrap();
    assert_eq!(value.as_object().unwrap().len(), 3);
    assert!(value.get("api_key").is_none());
    assert_eq!(
        value["endpoint"], "endpoint-1",
        "the endpoint is named by its id, never its key"
    );
}
