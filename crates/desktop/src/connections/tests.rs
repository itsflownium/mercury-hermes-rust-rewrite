use super::*;

#[test]
fn clipboard_has_only_build_platform_connection_and_timing_fields() {
    use std::env::consts::{ARCH, OS};
    let data: serde_json::Value =
        serde_json::from_str(&diagnostic_snapshot(Mode::Ssh, false)).unwrap();
    let object = data.as_object().unwrap();
    assert_eq!(object.len(), 6);
    assert_eq!(data["connection"], "ssh");
    assert_eq!(data["chat_ready"], false);
    assert_eq!(data["version"], crate::updates::current());
    assert_eq!(data["os"], OS);
    assert_eq!(data["arch"], ARCH);
    assert!(
        data["startup_ms"]
            .as_object()
            .unwrap()
            .values()
            .all(|v| v.is_u64() || v.is_null())
    );
}

#[test]
fn ssh_aliases_are_distinct_from_the_manual_choice_in_every_language() {
    use crate::i18n::{Language, activate};
    crate::interaction_tests::isolated_ui_test(|| {
        let (mut app, _) = Mercury::new();
        app.connections = State::default();
        assert_eq!(app.connections.host_choice(), None);
        app.connections.draft_ssh.host = "user@host".into();
        assert_eq!(app.connections.host_choice(), Some(HostChoice::Manual));
        for (language, label) in [
            (Language::English, "Custom (enter manually)…"),
            (Language::Simplified, "自定义（手动输入）…"),
            (Language::Traditional, "自訂（手動輸入）…"),
        ] {
            activate(Some(language));
            app.connections.aliases.push(label.into());
            let alias = HostChoice::Alias(label.into());
            assert_eq!(HostChoice::Manual.to_string(), label);
            assert_eq!(alias.to_string(), label);
            let _ = update(&mut app, Action::ChooseHost(HostChoice::Manual));
            assert!(app.connections.draft_ssh.host.is_empty());
            assert_eq!(app.connections.host_choice(), Some(HostChoice::Manual));
            let _ = update(&mut app, Action::Host(label.into()));
            assert_eq!(app.connections.host_choice(), Some(HostChoice::Manual));
            let _ = update(&mut app, Action::ChooseHost(alias.clone()));
            assert_eq!(app.connections.draft_ssh.host, label);
            assert_eq!(app.connections.host_choice(), Some(alias));
        }
        activate(None);
    });
}

#[test]
fn legacy_connection_probes_the_saved_agent_and_writes_only_agent_path() {
    let config: Config =
        serde_json::from_str(r#"{"ssh":{"hermes_path":"/opt/My Tools/agent"}}"#).unwrap();
    assert_eq!(
        probe_script(&config.ssh),
        "uname -sm; '/opt/My Tools/agent' --version 2>&1 | head -1"
    );
    let saved = serde_json::to_value(config).unwrap();
    assert_eq!(saved["ssh"]["agent_path"], "/opt/My Tools/agent");
    assert!(saved["ssh"].get("hermes_path").is_none());
    let reloaded: Config = serde_json::from_value(saved).unwrap();
    assert_eq!(reloaded.ssh.agent_path, "/opt/My Tools/agent");
}

#[test]
fn selecting_an_agent_keeps_the_one_the_host_serves() {
    let directory = tempfile::tempdir().unwrap();
    let mut state = State::load(directory.path());
    state.stock_profiles = vec![super::super::remote::StockProfile {
        name: "worker".into(),
        model: None,
    }];

    state.select_agent("worker");
    assert_eq!(
        state.stock_profile(),
        "worker",
        "a served agent becomes the selection"
    );
    state.select_agent("absent");
    assert_eq!(
        state.stock_profile(),
        "worker",
        "an agent the host does not serve is not selected"
    );
}

#[test]
fn changing_the_mode_address_or_credential_resets_stock_profile_selection() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    let mut state = State::load(root);
    let configured = Config {
        mode: Mode::Remote,
        url: "https://first.example".into(),
        ..state.config.clone()
    };
    let profile = super::super::remote::StockProfile {
        name: "worker".into(),
        model: None,
    };
    state.install_config(root, configured.clone()).unwrap();
    for config in [
        Config {
            mode: Mode::Cloud,
            ..configured.clone()
        },
        Config {
            url: "https://second.example".into(),
            ..configured.clone()
        },
    ] {
        state.install_config(root, configured.clone()).unwrap();
        state.stock_profiles.push(profile.clone());
        state.stock_profile = Some(profile.name.clone());
        state.install_config(root, configured.clone()).unwrap();
        assert_eq!(state.stock_profile(), "worker");
        state.install_config(root, config).unwrap();
        assert!(state.stock_profiles.is_empty());
        assert_eq!(state.stock_profile(), "default");
    }
    state.install_config(root, configured.clone()).unwrap();
    state.stock_profiles.push(profile);
    state.stock_profile = Some("worker".into());
    state.selected_mode = configured.mode;
    state.draft_url = configured.url;
    state.token = "fixture-token".into();
    state.save_selected(root).unwrap();
    assert!(state.stock_profiles.is_empty());
    assert_eq!(state.stock_profile(), "default");
    assert!(
        !super::super::remote::Route::selected(root, &state)
            .unwrap()
            .is_stock()
    );
}
#[test]
fn pasted_credentials_are_bound_to_their_gateway() {
    let dir = tempfile::tempdir().unwrap();
    save_token(dir.path(), "https://a.example", "first").unwrap();
    save_token(dir.path(), "https://b.example", "second").unwrap();
    assert_eq!(
        saved_token(dir.path(), "https://a.example/").unwrap(),
        "first"
    );
    assert_eq!(
        saved_token(dir.path(), "https://b.example").unwrap(),
        "second"
    );
    let first = super::super::remote::Route::remote(dir.path(), "https://a.example", "")
        .unwrap()
        .view_key()
        .unwrap();
    save_token(dir.path(), "https://a.example", "other-member").unwrap();
    let second = super::super::remote::Route::remote(dir.path(), "https://a.example", "")
        .unwrap()
        .view_key()
        .unwrap();
    assert_ne!(first, second);
    delete_token(dir.path(), "https://a.example").unwrap();
    assert_eq!(
        saved_token(dir.path(), "https://b.example").unwrap(),
        "second"
    );
}
#[test]
fn handoff_links_are_read_in_the_shapes_browsers_and_chat_clients_produce() {
    let link =
        "mercury://gateway-sign-in?gateway=https%3A%2F%2Fexample.com%2Fmercury&request=abcdefgh123";
    for uri in [
        link,
        " \nmercury://gateway-sign-in/?gateway=https%3A%2F%2Fexample.com%2Fmercury&request=abcdefgh123\n",
        "mercury://gateway-sign-in?request=abcdefgh123&gateway=https://example.com/mercury/#",
    ] {
        let handoff = parse_handoff(uri).unwrap();
        assert_eq!(handoff.gateway, "https://example.com/mercury", "{uri}");
        assert_eq!(handoff.request, "abcdefgh123");
    }
    let handoff = parse_handoff(link).unwrap();
    assert!(handoff.is_for(" https://example.com/mercury/ "));
    assert!(!handoff.is_for("https://example.com"));
    for address in [
        "http://localhost:3000",
        "http://127.0.0.1:3000",
        "http://[::1]:3000",
    ] {
        let uri = format!("mercury://gateway-sign-in?gateway={address}&request=ab-cd_12");
        let handoff = parse_handoff(&uri).unwrap();
        assert_eq!(handoff.gateway, address);
        assert_eq!(handoff.request, "ab-cd_12");
    }
    for uri in [
        "https://example.com/mercury/login",
        "mercury://gateway-sign-in?gateway=https%3A%2F%2Fexample.com&request=abc",
        "mercury://gateway-sign-in?gateway=https%3A%2F%2Fexample.com&request=abcdefgh&request=other",
        "mercury://gateway-sign-in?gateway=https%3A%2F%2Fexample.com&request=abcdefgh123&extra=1",
        "mercury://gateway-sign-in?gateway=http%3A%2F%2Fexample.com&request=abcdefgh123",
        "https://gateway-sign-in?gateway=https://example.com&request=abcdefgh123",
        "mercury://launch?gateway=https://example.com&request=abcdefgh123",
        "mercury://gateway-sign-in/pending?gateway=https://example.com&request=abcdefgh123",
        "mercury://gateway-sign-in?gateway=https://example.com&request=abcdefgh123#bookmark",
        "mercury://gateway-sign-in?gateway=https://example.com&request=abcd%2Bxyz",
    ] {
        assert!(parse_handoff(uri).is_err(), "{uri}");
    }
}
#[test]
fn handoff_panel_shows_the_code_and_the_gateway_for_a_pasted_link() {
    use crate::interaction_tests::{element_texts, isolated_ui_test};

    isolated_ui_test(|| {
        let (mut app, _) = Mercury::new();
        let waiting = "Browser sign-in is waiting. Open Remote to approve it.";
        let code = "Compare this code with the browser: abcdefgh";
        let other_gateway = "This link approves a browser sign-in to https://example.com/mercury.";
        let shows = |app: &Mercury, text: &str| {
            element_texts(view(app))
                .iter()
                .any(|line| line.starts_with(text))
        };

        app.connections.selected_mode = Mode::Local;
        assert!(!shows(&app, waiting));
        app.connections.handoff_uri =
            "mercury://gateway-sign-in?gateway=https://example.com/mercury&request=abcdefgh123"
                .into();
        assert!(shows(&app, waiting));

        app.connections.selected_mode = Mode::Remote;
        app.connections.draft_url = "https://example.com".into();
        assert!(!shows(&app, waiting));
        assert!(shows(&app, code));
        assert!(shows(&app, other_gateway));
        app.connections.draft_url = "https://example.com/mercury/".into();
        assert!(shows(&app, code));
        assert!(!shows(&app, other_gateway));

        app.connections.handoff_uri.clear();
        assert!(!shows(&app, code));
        assert!(!shows(&app, NOT_A_SIGN_IN_LINK));
    });
}

#[test]
fn named_ssh_save_refuses_an_invalid_profile_without_replacing_the_saved_row() {
    crate::interaction_tests::isolated_ui_test(|| {
        let (mut app, _) = Mercury::new();
        let root = app.library.as_ref().unwrap().root().to_owned();
        app.connections.selected_mode = Mode::Ssh;
        app.connections.draft_ssh.host = "box".into();
        app.connections.name = "Office".into();
        app.connections.draft_ssh.profile = "work-2".into();
        let _ = update(&mut app, Action::SaveNamed);
        let saved = || State::load(&root).config.registry.gateways;
        assert!(
            saved()
                .iter()
                .any(|row| row.label == "Office" && row.ssh.profile == "work-2")
        );
        app.connections.name = "Other".into();
        app.connections.draft_ssh.profile = "team.eu".into();
        let _ = update(&mut app, Action::SaveNamed);
        assert!(
            app.connections
                .result
                .as_ref()
                .unwrap()
                .as_ref()
                .unwrap_err()
                .contains("not a profile name")
        );
        assert_eq!(app.connections.config.registry.gateways, saved());
        assert!(!saved().iter().any(|row| row.label == "Other"));
        app.connections.selected_mode = Mode::Remote;
        app.connections.draft_url = "https://work.example".into();
        let _ = update(&mut app, Action::SaveNamed);
        assert!(
            saved()
                .iter()
                .any(|row| row.label == "Other" && row.mode == Mode::Remote)
        );
        app.connections.selected_mode = Mode::Ssh;
        app.connections.draft_url = "https://private.example".into();
        app.connections.name = "Automatic".into();
        app.connections.draft_ssh.profile.clear();
        let _ = update(&mut app, Action::SaveNamed);
        let rows = saved();
        let automatic = rows.iter().find(|row| row.label == "Automatic").unwrap();
        assert_eq!(automatic.ssh.profile, "");
        assert_eq!(automatic.target(), "box:22");
        assert!(rows.iter().any(|row| row.target() == "box:22 / work-2"));
        app.connections.name = "Duplicate".into();
        app.connections.draft_ssh.profile = " WORK-2 ".into();
        let _ = update(&mut app, Action::SaveNamed);
        assert!(app.connections.result.as_ref().unwrap().is_err());
        assert_eq!(saved(), rows);
        save_token(&root, "https://private.example", "stay").unwrap();
        let _ = update(&mut app, Action::RemoveSaved(automatic.id.clone()));
        assert_eq!(
            saved_token(&root, "https://private.example").unwrap(),
            "stay"
        );
    });
}

#[test]
fn a_remote_profile_is_validated_before_saving() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    let mut state = State::default();
    state.selected_mode = Mode::Ssh;
    state.draft_ssh = Ssh {
        host: "box".into(),
        profile: "work/other".into(),
        ..Default::default()
    };
    let error = state.save_selected(root).unwrap_err();
    assert!(error.contains("not a profile name"), "{error}");
    state.draft_ssh.profile = "work-2".into();
    state.save_selected(root).unwrap();
    state.draft_ssh.profile = String::new();
    state.save_selected(root).unwrap();
    // A profile is an SSH detail: a remote row keeps one in its draft and
    // still saves, which is what the check must not reject.
    state.selected_mode = Mode::Remote;
    state.draft_url = "https://work.example".into();
    state.draft_ssh.profile = "not/a/profile".into();
    state.save_selected(root).unwrap();
}

#[test]
fn config_round_trips_and_token_is_private() {
    let dir = tempfile::tempdir().unwrap();
    let mut state = State::load(dir.path());
    assert_eq!(state.config.mode, Mode::Local);
    state.selected_mode = Mode::Ssh;
    state.draft_ssh.host = "box".into();
    state.draft_url = "https://test.example".into();
    state.token = "secret".into();
    state.save_selected(dir.path()).unwrap();
    let reopened = State::load(dir.path());
    assert_eq!(reopened.config.mode, Mode::Ssh);
    assert_eq!(reopened.config.ssh.host, "box");
    assert!(reopened.has_token);
    assert!(
        !std::fs::read_to_string(dir.path().join("connection.json"))
            .unwrap()
            .contains("secret"),
        "the token is not in the config file"
    );
}
#[test]
fn startup_waits_for_a_concurrent_session_token_delete() {
    use std::{sync::mpsc, time::Duration};

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("connection-token");
    std::fs::write(&path, "legacy-token").unwrap();
    let guard = credential_files::lock(&path).unwrap();

    let (started, starting) = mpsc::channel();
    let (finished, loaded) = mpsc::channel();
    let root = dir.path().to_owned();
    let thread = std::thread::spawn(move || {
        started.send(()).unwrap();
        let _ = finished.send(State::load(&root).has_token);
    });
    starting.recv().unwrap();
    assert_eq!(
        loaded.recv_timeout(Duration::from_millis(75)),
        Err(mpsc::RecvTimeoutError::Timeout)
    );
    credential_files::remove(&path).unwrap();
    drop(guard);

    assert!(!loaded.recv_timeout(Duration::from_secs(2)).unwrap());
    thread.join().unwrap();
    assert!(!path.exists());
}

#[tokio::test]
async fn remote_probe_rejects_invalid_addresses_before_connecting() {
    for (url, reason) in [
        ("  ", "Enter a remote URL first."),
        ("not a URL", "That URL is not valid."),
        ("file:///tmp/gateway", "Use an https:// URL."),
    ] {
        assert_eq!(
            test_remote(url.into(), String::new(), String::new())
                .await
                .unwrap_err(),
            reason
        );
    }
}

#[test]
fn ssh_rejects_option_injection() {
    assert!(
        test_ssh(Ssh {
            host: "-oProxyCommand=x".into(),
            ..Default::default()
        })
        .is_err()
    );
    assert!(test_ssh(Ssh::default()).is_err());
}

#[test]
fn browsing_modes_preserves_live_route_and_local_persists() {
    let dir = tempfile::tempdir().unwrap();
    let mut state = State::load(dir.path());
    assert_eq!(state.config.mode, Mode::Local);
    assert_eq!(state.selected_mode, Mode::Local);

    // Browsing Remote, Cloud, and SSH updates only the viewed tab, not the live route.
    for tab in [Mode::Remote, Mode::Cloud, Mode::Ssh] {
        state.select_mode(dir.path(), tab);
        assert_eq!(state.selected_mode, tab);
        assert_eq!(state.config.mode, Mode::Local);
        assert!(matches!(
            super::super::remote::Route::selected(dir.path(), &state),
            Ok(super::super::remote::Route::Local)
        ));
    }

    // Saving Remote with an empty URL fails without mutating the live Local route.
    state.select_mode(dir.path(), Mode::Remote);
    assert!(state.save_selected(dir.path()).is_err());
    assert_eq!(state.config.mode, Mode::Local);

    // Saving Remote with a URL commits and persists it.
    state.draft_url = "https://mercury.example.com".into();
    state.token = "test-token".into();
    assert!(state.save_selected(dir.path()).is_ok());
    assert_eq!(state.config.mode, Mode::Remote);
    assert_eq!(State::load(dir.path()).config.mode, Mode::Remote);

    state.draft_url = "https://another.example.com".into();
    assert!(matches!(
        super::super::remote::Route::selected(dir.path(), &state),
        Ok(super::super::remote::Route::Remote { origin, .. }) if origin == "https://mercury.example.com"
    ));
    let attempt = state.start_attempt(dir.path());

    // Switching back to Local immediately persists Local across restarts.
    state.select_mode(dir.path(), Mode::Local);
    assert_eq!(state.config.mode, Mode::Local);
    assert_eq!(state.selected_mode, Mode::Local);
    assert!(!state.current_attempt(dir.path(), attempt));
    assert_eq!(State::load(dir.path()).config.mode, Mode::Local);
}

#[test]
fn a_failed_save_preserves_the_active_gateway() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(path(dir.path())).unwrap();
    let mut state = State::load(dir.path());
    state.select_mode(dir.path(), Mode::Remote);
    state.draft_url = "https://mercury.example.com".into();
    assert!(state.save_selected(dir.path()).is_err());
    assert_eq!(state.config.mode, Mode::Local);
    assert!(state.config.url.is_empty());
}

#[test]
fn a_go_provider_save_carries_the_native_route_and_key() {
    let form = ProviderForm {
        base_url: " https://opencode.ai/inference/go ".into(),
        model: " kimi-k3 ".into(),
        api_key: " go-fixture-key ".into(),
        kind: mercury_engine::ProviderKind::OpenCodeGo,
        protocol: Some("responses".into()),
        api_base_url: Some("https://opencode.ai/inference/go/openai/v1".into()),
        reasoning_field: Some("reasoning_content".into()),
        reasoning_efforts: vec!["low".into(), "high".into()],
        ..Default::default()
    };
    let body = provider_set_body(&form);
    assert_eq!(body["base_url"], "https://opencode.ai/inference/go");
    assert_eq!(body["model"], "kimi-k3");
    assert_eq!(body["kind"], "opencode_go");
    assert_eq!(body["protocol"], "responses");
    assert_eq!(
        body["api_base_url"],
        "https://opencode.ai/inference/go/openai/v1"
    );
    assert_eq!(body["reasoning_field"], "reasoning_content");
    assert_eq!(
        body["reasoning_efforts"],
        serde_json::json!(["low", "high"])
    );
    assert_eq!(body["api_key"], "go-fixture-key");

    let plain = ProviderForm {
        reasoning_efforts: vec![],
        api_key: String::new(),
        ..form
    };
    let body = provider_set_body(&plain);
    assert!(body.get("reasoning_efforts").is_none());
    assert!(body.get("api_key").is_none());
}

#[test]
fn provider_status_loads_the_go_route_fields() {
    let mut form = ProviderForm::default();
    provider_status(
        &mut form,
        &serde_json::json!({
            "base_url": "https://opencode.ai/inference/go",
            "model": "kimi-k3",
            "kind": "opencode_go",
            "protocol": "responses",
            "api_base_url": "https://opencode.ai/inference/go/openai/v1",
            "reasoning_field": "reasoning_content",
            "reasoning_efforts": ["low", "high", 7],
            "has_key": true,
            "source": "profile"
        }),
        "Provider saved.",
    );
    assert_eq!(form.base_url, "https://opencode.ai/inference/go");
    assert_eq!(form.model, "kimi-k3");
    assert_eq!(form.kind, mercury_engine::ProviderKind::OpenCodeGo);
    assert_eq!(form.protocol.as_deref(), Some("responses"));
    assert_eq!(
        form.api_base_url.as_deref(),
        Some("https://opencode.ai/inference/go/openai/v1")
    );
    assert_eq!(form.reasoning_field.as_deref(), Some("reasoning_content"));
    assert_eq!(form.reasoning_efforts, ["low", "high"]);
    assert!(form.has_key);
    assert_eq!(form.source, "profile");
    assert_eq!(form.result, Some(Ok("Provider saved.".into())));
}

#[test]
fn a_commandcode_save_carries_the_route_and_zdr() {
    let form = ProviderForm {
        base_url: "https://api.commandcode.ai/provider/v1".into(),
        model: "claude-sonnet-5-5".into(),
        api_key: "cc-fixture-key".into(),
        kind: mercury_engine::ProviderKind::CommandCode,
        protocol: Some("messages".into()),
        reasoning_efforts: vec!["low".into(), "high".into()],
        zdr: false,
        ..Default::default()
    };
    let body = provider_set_body(&form);
    assert_eq!(body["kind"], "commandcode");
    assert_eq!(body["protocol"], "messages");
    assert_eq!(
        body["reasoning_efforts"],
        serde_json::json!(["low", "high"])
    );
    assert_eq!(body["zdr"], false);
    assert_eq!(body["api_key"], "cc-fixture-key");
}

#[test]
fn provider_status_defaults_commandcode_zdr_on_and_reads_the_reported_value() {
    let mut form = ProviderForm::default();
    assert!(form.zdr, "a new form starts ZDR-enabled");
    provider_status(
        &mut form,
        &serde_json::json!({
            "base_url": "https://api.commandcode.ai/provider/v1",
            "model": "claude-sonnet-5-5",
            "kind": "commandcode",
            "protocol": "messages",
            "zdr": false,
            "has_key": true,
            "source": "profile"
        }),
        "ok",
    );
    assert!(!form.zdr);
}
