use super::*;

#[test]
fn picker_title_keeps_the_ui_font_when_emphasized() {
    use iced_core::{
        layout::Limits,
        renderer::Headless,
        text::Paragraph,
        widget::{Tree, text::State},
    };
    type TitleState = State<<iced::Renderer as iced_core::text::Renderer>::Paragraph>;

    crate::interaction_tests::isolated_ui_test(|| {
        let renderer = iced::futures::executor::block_on(<iced::Renderer as Headless>::new(
            crate::appearance::UI_FONT,
            16.into(),
            Some("tiny-skia"),
        ))
        .unwrap();
        let mut title: Element<'_, Message> = picker_title().into();
        let mut tree = Tree::new(&title);
        let _ = title.as_widget_mut().layout(
            &mut tree,
            &renderer,
            &Limits::new(iced::Size::ZERO, iced::Size::new(680.0, 100.0)),
        );
        let font = tree.state.downcast_ref::<TitleState>().raw().font();
        assert_eq!(font.family, crate::appearance::UI_FONT.family);
        assert_eq!(font.weight, iced::font::Weight::Medium);
    });
}

#[test]
fn picker_shows_cliproxyapi_group_headings_only_for_matching_listed_groups() {
    use crate::interaction_tests::element_texts;
    crate::interaction_tests::isolated_ui_test(|| {
        let (mut app, _) = crate::Mercury::new();
        app.config.kind = ProviderKind::CliProxyApi;
        app.models.catalog = vec![
            Model {
                id: "alpha-model".into(),
                name: "Alpha Model".into(),
                provider_groups: vec!["team-blue".into()],
                ..Default::default()
            },
            Model {
                id: "beta-model".into(),
                name: "Beta Model".into(),
                provider_groups: vec!["team-red".into()],
                ..Default::default()
            },
        ];
        let blue = group_label(&app.config, "team-blue").to_owned();
        let red = group_label(&app.config, "team-red").to_owned();
        let labels = element_texts(picker(&app));
        assert!(
            labels.contains(&blue),
            "a matching CLIProxyAPI group shows its heading: {labels:?}"
        );
        assert!(
            labels.contains(&red),
            "a matching CLIProxyAPI group shows its heading: {labels:?}"
        );

        app.models.query = "alpha".into();
        let labels = element_texts(picker(&app));
        assert!(
            labels.contains(&blue),
            "the matching group keeps its heading: {labels:?}"
        );
        assert!(
            !labels.contains(&red),
            "a group filtered out by the search hides its heading: {labels:?}"
        );

        app.models.query.clear();
        app.config.kind = ProviderKind::Auto;
        let labels = element_texts(picker(&app));
        assert!(
            !labels.contains(&blue),
            "another provider does not show a CLIProxyAPI group heading: {labels:?}"
        );
        assert!(
            !labels.contains(&red),
            "another provider does not show a CLIProxyAPI group heading: {labels:?}"
        );
    });
}

#[test]
fn presets_keep_their_names_and_bases() {
    assert_eq!(
        (Preset::Nous.name(), Preset::Nous.base()),
        ("Nous Portal", portal::INFERENCE)
    );
    assert_eq!(
        (Preset::OpenRouter.name(), Preset::OpenRouter.base()),
        ("OpenRouter", mercury_engine::OPENROUTER)
    );
    assert_eq!(
        (Preset::OpenAi.name(), Preset::OpenAi.base()),
        ("OpenAI", mercury_engine::OPENAI)
    );
    assert_eq!(
        (Preset::Anthropic.name(), Preset::Anthropic.base()),
        ("Anthropic", mercury_engine::ANTHROPIC)
    );
    assert_eq!(
        (Preset::OpenCodeGo.name(), Preset::OpenCodeGo.base()),
        ("OpenCode Go", OPENCODE_GO)
    );
    assert_eq!(
        (Preset::CommandCode.name(), Preset::CommandCode.base()),
        ("Command Code", mercury_engine::COMMANDCODE)
    );
    assert_eq!(
        (Preset::Custom.name(), Preset::Custom.base()),
        ("", ""),
        "a new endpoint starts empty"
    );
    assert_eq!(
        (Preset::Ollama.name(), Preset::Ollama.base()),
        ("Ollama", "http://localhost:11434/v1")
    );
    assert_eq!(
        (Preset::LmStudio.name(), Preset::LmStudio.base()),
        ("LM Studio", "http://localhost:1234/v1")
    );
    assert_eq!(
        (Preset::LlamaCpp.name(), Preset::LlamaCpp.base()),
        ("llama.cpp", "http://localhost:8080/v1")
    );
    assert_eq!(
        (Preset::Vllm.name(), Preset::Vllm.base()),
        ("vLLM", "http://localhost:8000/v1")
    );
    assert_eq!(
        (Preset::CliProxyApi.name(), Preset::CliProxyApi.base()),
        ("CLIProxyAPI", CLIPROXYAPI)
    );
}

#[test]
fn model_details_report_context_limits_and_go_handling() {
    let model = Model {
        context_length: Some(1_000),
        max_output_tokens: Some(200),
        go: Some(mercury_engine::models::GoModelInfo {
            monthly_usage: std::collections::BTreeMap::from([("go".into(), 3)]),
            training: Some(true),
            zdr: Some(false),
            limited_regions: Some(true),
        }),
        ..Default::default()
    };
    assert_eq!(
        model_detail_lines(&model),
        [
            "Context: 1000 tokens",
            "Output limit · 200 tokens",
            "OpenCode Go monthly usage weight · 3",
            "Data handling: this model may train on requests",
            "Data handling: zero data retention is unavailable",
            "Availability: limited regions",
        ]
    );
    let quiet = Model {
        go: Some(mercury_engine::models::GoModelInfo {
            training: Some(false),
            zdr: Some(true),
            limited_regions: Some(false),
            ..Default::default()
        }),
        ..Default::default()
    };
    assert!(model_detail_lines(&quiet).is_empty());
    assert!(shows_opencode_go_usage(ProviderKind::OpenCodeGo));
    assert!(!shows_opencode_go_usage(ProviderKind::Auto));
}

#[test]
fn a_saved_profile_route_falls_back_to_its_stored_protocol() {
    let profile = EndpointProfile {
        id: String::new(),
        name: String::new(),
        base_url: String::new(),
        model: String::new(),
        has_key: false,
        kind: ProviderKind::Auto,
        protocol: Some("messages".into()),
        native: None,
    };
    assert_eq!(
        saved_native_route(&profile).protocol.as_deref(),
        Some("messages")
    );
    let profile = EndpointProfile {
        protocol: Some("messages".into()),
        native: Some(mercury_engine::models::NativeRoute {
            protocol: Some("responses".into()),
            ..Default::default()
        }),
        ..profile
    };
    assert_eq!(
        saved_native_route(&profile).protocol.as_deref(),
        Some("responses")
    );
}

#[test]
fn loading_options_keeps_a_saved_go_protocol_without_a_catalog() {
    let config = Config {
        kind: ProviderKind::OpenCodeGo,
        base_url: OPENCODE_GO.into(),
        model: "kimi-k3".into(),
        api_key: "go-fixture-key".into(),
        commandcode_env_zdr: None,
        cliproxyapi: None,
    };
    let mut state = State {
        saved: SavedOptions {
            entries: vec![OptionEntry {
                scope: scope_for(&config.base_url, config.kind).unwrap(),
                model: config.model.clone(),
                kind: config.kind,
                options: GenerationOptions {
                    api_protocol: Some("responses".into()),
                    api_base_url: Some("https://opencode.ai/inference/go/openai/v1".into()),
                    reasoning_field: Some("reasoning_content".into()),
                    ..Default::default()
                },
                endpoint: None,
            }],
        },
        ..Default::default()
    };
    state.load_options(&config);
    assert_eq!(state.options.api_protocol.as_deref(), Some("responses"));
    assert_eq!(
        state.options.api_base_url.as_deref(),
        Some("https://opencode.ai/inference/go/openai/v1")
    );
    assert_eq!(
        state.options.reasoning_field.as_deref(),
        Some("reasoning_content")
    );
}

#[test]
fn opening_a_go_endpoint_restores_its_saved_native_route() {
    crate::interaction_tests::isolated_ui_test(|| {
        let directory = crate::Session::default_dir().unwrap().join("providers");
        std::fs::create_dir_all(&directory).unwrap();
        let vault = EndpointStore::open(&directory).unwrap();
        let mut config = Config {
            kind: ProviderKind::OpenCodeGo,
            base_url: OPENCODE_GO.into(),
            model: "kimi-k3".into(),
            api_key: "go-fixture-key".into(),
            commandcode_env_zdr: None,
            cliproxyapi: None,
        };
        let saved = vault.save(None, "OpenCode Go", &config).unwrap();
        vault
            .set_route(
                &saved.id,
                Some(&mercury_engine::models::NativeRoute {
                    protocol: Some("responses".into()),
                    base_url: Some("https://opencode.ai/inference/go/openai/v1".into()),
                    reasoning_field: Some("reasoning_content".into()),
                    ..Default::default()
                }),
            )
            .unwrap();
        let state = State::open(&mut config, Some(&saved.id));
        assert_eq!(state.selected_endpoint.as_deref(), Some(saved.id.as_str()));
        assert_eq!(state.options.api_protocol.as_deref(), Some("responses"));
        assert_eq!(
            state.options.api_base_url.as_deref(),
            Some("https://opencode.ai/inference/go/openai/v1")
        );
        assert_eq!(
            state.options.reasoning_field.as_deref(),
            Some("reasoning_content")
        );
    });
}

#[test]
fn a_saved_cliproxyapi_endpoint_keeps_its_kind_and_own_key() {
    let dir = tempfile::tempdir().unwrap();
    let vault = EndpointStore::open(dir.path()).unwrap();
    let mut config = Config {
        base_url: CLIPROXYAPI.into(),
        model: "fixture-model".into(),
        api_key: "custom-fixture-key".into(),
        kind: ProviderKind::Auto,
        commandcode_env_zdr: None,
        cliproxyapi: None,
    };
    let custom = vault.save(Some("custom"), "Custom", &config).unwrap();
    config.kind = ProviderKind::CliProxyApi;
    config.api_key = "proxy-fixture-key".into();
    let proxy = vault.save(Some("proxy"), "CLIProxyAPI", &config).unwrap();
    assert_eq!(
        vault.config(&proxy.id).unwrap().kind,
        ProviderKind::CliProxyApi
    );
    config.api_key.clear();
    let endpoints = vault.list().unwrap();
    let restored = restore_endpoint(&vault, &endpoints, &mut config, Some(&custom.id))
        .unwrap()
        .unwrap();
    assert_eq!(restored.id, proxy.id);
    assert_eq!(config.api_key, "proxy-fixture-key");
}

#[test]
fn a_restart_keeps_the_chosen_key_when_two_share_a_url() {
    let dir = tempfile::tempdir().unwrap();
    let vault = EndpointStore::open(dir.path()).unwrap();
    let url = "https://api.example.com/v1";
    let key = |api_key: &str| Config {
        kind: Default::default(),
        commandcode_env_zdr: None,
        cliproxyapi: None,
        base_url: url.into(),
        model: "m".into(),
        api_key: api_key.into(),
    };
    vault
        .save(None, "Personal", &key("personal-fixture-key"))
        .unwrap();
    let work = vault.save(None, "Work", &key("work-fixture-key")).unwrap();
    let endpoints = vault.list().unwrap();

    let mut config = key("");
    let restored = restore_endpoint(&vault, &endpoints, &mut config, Some(&work.id))
        .unwrap()
        .unwrap();
    assert_eq!(
        (restored.name.as_str(), config.api_key.as_str()),
        ("Work", "work-fixture-key")
    );

    // Without a remembered choice, or with one for another URL, the first match is used.
    for remembered in [None, Some("endpoint-gone")] {
        let mut config = key("");
        let restored = restore_endpoint(&vault, &endpoints, &mut config, remembered)
            .unwrap()
            .unwrap();
        assert_eq!(
            (restored.name.as_str(), config.api_key.as_str()),
            ("Personal", "personal-fixture-key")
        );
    }
    // A chosen account sign-in is not swapped for a saved key with the same URL.
    let account = mercury_engine::accounts::CATALOG
        .iter()
        .find(|a| mercury_engine::accounts::for_base_url(a.base_url).is_some())
        .unwrap();
    vault
        .save(
            None,
            "Shared",
            &Config {
                kind: Default::default(),
                commandcode_env_zdr: None,
                cliproxyapi: None,
                base_url: account.base_url.into(),
                model: "m".into(),
                api_key: "shared-fixture-key".into(),
            },
        )
        .unwrap();
    let endpoints = vault.list().unwrap();
    let mut config = Config {
        kind: Default::default(),
        commandcode_env_zdr: None,
        cliproxyapi: None,
        base_url: account.base_url.into(),
        model: "m".into(),
        api_key: String::new(),
    };
    assert!(
        restore_endpoint(
            &vault,
            &endpoints,
            &mut config,
            Some(&account_choice(account.id))
        )
        .unwrap()
        .is_none()
    );
    assert!(
        config.api_key.is_empty(),
        "the account authenticates, not the saved key"
    );
    // An explicit key is never replaced.
    let mut config = key("explicit-fixture-key");
    restore_endpoint(&vault, &endpoints, &mut config, Some(&work.id)).unwrap();
    assert_eq!(config.api_key, "explicit-fixture-key");
}
#[test]
fn go_model_options_take_the_native_protocol_from_the_catalog() {
    let mut state = State::default();
    state.catalog = vec![Model {
        id: "kimi-k3".into(),
        name: "Kimi K3".into(),
        recommended_api: Some("responses".into()),
        reasoning_efforts: vec!["low".into(), "high".into()],
        api: std::collections::BTreeMap::from([(
            "responses".into(),
            mercury_engine::models::ModelApi {
                base_url: Some("https://opencode.ai/inference/go/openai/v1".into()),
                compatibility: mercury_engine::models::ModelCompatibility {
                    reasoning_field: Some("reasoning_content".into()),
                },
            },
        )]),
        ..Default::default()
    }];
    state.load_options(&Config {
        base_url: OPENCODE_GO.into(),
        model: "kimi-k3".into(),
        api_key: "go-fixture-key".into(),
        kind: ProviderKind::OpenCodeGo,
        commandcode_env_zdr: None,
        cliproxyapi: None,
    });
    assert_eq!(state.options.api_protocol.as_deref(), Some("responses"));
    assert_eq!(
        state.options.api_base_url.as_deref(),
        Some("https://opencode.ai/inference/go/openai/v1")
    );
    assert_eq!(
        state.options.reasoning_field.as_deref(),
        Some("reasoning_content")
    );
    assert_eq!(state.options.reasoning_efforts, ["low", "high"]);
}

#[test]
fn saved_options_and_endpoints_keep_the_opencode_go_kind() {
    let saved = SavedOptions {
        entries: vec![OptionEntry {
            scope: "https://opencode.ai/inference/go".into(),
            model: "kimi-k3".into(),
            kind: ProviderKind::OpenCodeGo,
            options: GenerationOptions {
                api_protocol: Some("responses".into()),
                api_base_url: Some("https://opencode.ai/inference/go/openai/v1".into()),
                reasoning_field: Some("reasoning_content".into()),
                reasoning_efforts: vec!["low".into(), "high".into()],
                ..Default::default()
            },
            endpoint: None,
        }],
    };
    let encoded = serde_json::to_string(&saved).unwrap();
    assert!(encoded.contains("\"opencode_go\""));
    assert!(encoded.contains("\"responses\""));
    let restored: SavedOptions = serde_json::from_str(&encoded).unwrap();
    assert_eq!(restored.entries[0].kind, ProviderKind::OpenCodeGo);
    assert_eq!(
        restored.entries[0].options.api_protocol.as_deref(),
        Some("responses")
    );
    assert_eq!(
        restored.entries[0].options.api_base_url.as_deref(),
        Some("https://opencode.ai/inference/go/openai/v1")
    );

    let dir = tempfile::tempdir().unwrap();
    let vault = EndpointStore::open(dir.path()).unwrap();
    let config = Config {
        base_url: OPENCODE_GO.into(),
        model: "kimi-k3".into(),
        api_key: "go-fixture-key".into(),
        kind: ProviderKind::OpenCodeGo,
        commandcode_env_zdr: None,
        cliproxyapi: None,
    };
    let saved = vault.save(None, "OpenCode Go", &config).unwrap();
    vault
        .set_route(
            &saved.id,
            Some(&mercury_engine::models::NativeRoute {
                protocol: Some("messages".into()),
                base_url: Some("https://opencode.ai/inference/go/anthropic/v1".into()),
                reasoning_field: Some("reasoning_content".into()),
                reasoning_efforts: vec!["low".into(), "high".into()],
                ..Default::default()
            }),
        )
        .unwrap();
    let profile = vault
        .list()
        .unwrap()
        .into_iter()
        .find(|profile| profile.id == saved.id)
        .unwrap();
    assert_eq!(profile.protocol.as_deref(), Some("messages"));
    let native = profile.native.expect("native route");
    assert_eq!(
        native.base_url.as_deref(),
        Some("https://opencode.ai/inference/go/anthropic/v1")
    );
    assert_eq!(native.reasoning_field.as_deref(), Some("reasoning_content"));
    assert_eq!(native.reasoning_efforts, ["low", "high"]);
    assert_eq!(
        vault
            .native_route(&saved.id)
            .unwrap()
            .unwrap()
            .protocol
            .as_deref(),
        Some("messages")
    );
    let loaded = vault.config(&saved.id).unwrap();
    assert_eq!(loaded.kind, ProviderKind::OpenCodeGo);
    assert_eq!(
        scope_for(&loaded.base_url, loaded.kind).unwrap(),
        "https://opencode.ai/inference/go"
    );
}

#[test]
fn remote_provider_payload_carries_the_whole_go_native_route() {
    let config = Config {
        base_url: OPENCODE_GO.into(),
        model: "kimi-k3".into(),
        api_key: "go-fixture-key".into(),
        kind: ProviderKind::OpenCodeGo,
        commandcode_env_zdr: None,
        cliproxyapi: None,
    };
    let options = GenerationOptions {
        api_protocol: Some("messages".into()),
        api_base_url: Some("https://opencode.ai/inference/go/anthropic/v1".into()),
        reasoning_field: Some("reasoning_content".into()),
        reasoning_efforts: vec!["low".into(), "high".into()],
        ..Default::default()
    };
    let body = remote_provider_payload(&config, &options);
    assert_eq!(body["kind"], "opencode_go");
    assert_eq!(body["protocol"], "messages");
    assert_eq!(
        body["api_base_url"],
        "https://opencode.ai/inference/go/anthropic/v1"
    );
    assert_eq!(body["reasoning_field"], "reasoning_content");
    assert_eq!(
        body["reasoning_efforts"],
        serde_json::json!(["low", "high"])
    );

    let generic = remote_provider_payload(
        &Config {
            kind: ProviderKind::Auto,
            ..config
        },
        &options,
    );
    assert!(generic.get("protocol").is_none());
    assert!(generic.get("api_base_url").is_none());
    assert!(generic.get("reasoning_field").is_none());
    assert!(generic.get("reasoning_efforts").is_none());
}

fn go_config(model: &str) -> Config {
    Config {
        kind: ProviderKind::OpenCodeGo,
        base_url: OPENCODE_GO.into(),
        model: model.into(),
        api_key: "go-fixture-key".into(),
        commandcode_env_zdr: None,
        cliproxyapi: None,
    }
}

fn endpoint_profile(id: &str, name: &str, kind: ProviderKind) -> EndpointProfile {
    EndpointProfile {
        id: id.into(),
        name: name.into(),
        base_url: String::new(),
        model: String::new(),
        has_key: false,
        kind,
        protocol: None,
        native: None,
    }
}

fn route_model(id: &str, protocol: &str, groups: &[&str]) -> Model {
    Model {
        id: id.into(),
        recommended_api: Some(protocol.into()),
        api: BTreeMap::from([(
            protocol.into(),
            mercury_engine::models::ModelApi {
                base_url: Some("https://opencode.ai/inference/go/openai/v1".into()),
                ..Default::default()
            },
        )]),
        reasoning_efforts: vec!["low".into(), "high".into()],
        provider_groups: groups.iter().map(|group| (*group).to_owned()).collect(),
        ..Default::default()
    }
}

#[test]
fn provider_label_names_the_selected_endpoint_and_kind() {
    crate::interaction_tests::isolated_ui_test(|| {
        let (mut app, _) = crate::Mercury::new();
        app.models.selected_endpoint = None;
        app.portal_connected = false;
        app.config.kind = ProviderKind::OpenCodeGo;
        app.config.base_url = OPENCODE_GO.into();
        assert_eq!(provider_label(&app), "OpenCode Go");
        app.config.kind = ProviderKind::CliProxyApi;
        assert_eq!(provider_label(&app), "CLIProxyAPI");
        app.config.kind = ProviderKind::Auto;
        for (base, label) in [
            ("https://openrouter.ai/api/v1", "OpenRouter"),
            ("https://api.openai.com/v1", "OpenAI"),
            ("https://api.anthropic.com/v1", "Anthropic"),
            ("https://example.test/v1", "Custom endpoint"),
        ] {
            app.config.base_url = base.into();
            assert_eq!(provider_label(&app), label);
        }
        app.models.endpoints = vec![endpoint_profile(
            "saved",
            "Team gateway",
            ProviderKind::Auto,
        )];
        app.models.selected_endpoint = Some("saved".into());
        assert_eq!(provider_label(&app), "Team gateway");
    });
}

#[test]
fn catalog_groups_keep_chat_models_and_group_only_rows() {
    crate::interaction_tests::isolated_ui_test(|| {
        let (mut app, _) = crate::Mercury::new();
        app.config.kind = ProviderKind::OpenCodeGo;
        app.models.catalog = vec![
            Model {
                id: "chat".into(),
                provider_groups: vec!["team".into()],
                ..Default::default()
            },
            Model {
                id: "embed".into(),
                model_type: Some("embedding".into()),
                provider_groups: vec!["team".into()],
                ..Default::default()
            },
            Model {
                id: "group-only".into(),
                provider_groups: vec!["team".into()],
                group_only: true,
                ..Default::default()
            },
        ];
        let groups = catalog_groups(&app);
        let team = groups
            .iter()
            .find(|(group, _)| *group == Some("team"))
            .unwrap();
        assert_eq!(
            team.1
                .iter()
                .map(|model| model.id.as_str())
                .collect::<Vec<_>>(),
            ["chat", "group-only"]
        );
        let default = groups.iter().find(|(group, _)| group.is_none()).unwrap();
        assert_eq!(
            default
                .1
                .iter()
                .map(|model| model.id.as_str())
                .collect::<Vec<_>>(),
            ["chat"]
        );

        app.config.kind = ProviderKind::Auto;
        let groups = catalog_groups(&app);
        let team = groups
            .iter()
            .find(|(group, _)| *group == Some("team"))
            .unwrap();
        assert!(
            team.1.iter().any(|model| model.id == "embed"),
            "a non-Go catalog keeps its non-chat rows"
        );
        let default = groups.iter().find(|(group, _)| group.is_none()).unwrap();
        assert!(default.1.iter().any(|model| model.id == "embed"));
    });
}

#[test]
fn a_loaded_catalog_takes_the_go_route_and_records_it() {
    crate::interaction_tests::isolated_ui_test(|| {
        let (mut app, _) = crate::Mercury::new();
        app.config = go_config("kimi-k3");
        let directory = tempfile::tempdir().unwrap();
        let vault = EndpointStore::open(directory.path()).unwrap();
        let saved = vault.save(None, "Go", &app.config).unwrap();
        app.models.selected_endpoint = Some(saved.id.clone());
        app.models.vault = Some(vault.clone());
        let source = scope_for(&app.config.base_url, app.config.kind).unwrap();
        let request = CatalogRequest {
            generation: app.models.generation,
            scope: source.clone(),
            owner: app.catalog_owner(),
        };
        let _ = app.update(Message::Models(Action::Loaded(
            request,
            Ok((
                source,
                vec![
                    route_model("other", "messages", &[]),
                    route_model("kimi-k3", "responses", &[]),
                ],
            )),
        )));
        assert_eq!(app.models.catalog.len(), 2);
        assert_eq!(app.usage_display(), (true, true, false));
        assert_eq!(
            app.models.options.api_protocol.as_deref(),
            Some("responses")
        );
        assert_eq!(
            app.models.options.api_base_url.as_deref(),
            Some("https://opencode.ai/inference/go/openai/v1")
        );
        assert_eq!(app.models.options.reasoning_efforts, ["low", "high"]);
        let route = vault.native_route(&saved.id).unwrap().unwrap();
        assert_eq!(route.protocol.as_deref(), Some("responses"));
        assert_eq!(
            route.base_url.as_deref(),
            Some("https://opencode.ai/inference/go/openai/v1")
        );
    });
}

#[test]
fn a_loaded_non_go_catalog_does_not_take_a_native_route() {
    crate::interaction_tests::isolated_ui_test(|| {
        let (mut app, _) = crate::Mercury::new();
        app.config = Config {
            kind: ProviderKind::Auto,
            base_url: "https://example.test/v1".into(),
            model: "kimi-k3".into(),
            api_key: "fixture-key".into(),
            commandcode_env_zdr: None,
            cliproxyapi: None,
        };
        let source = scope_for(&app.config.base_url, app.config.kind).unwrap();
        let request = CatalogRequest {
            generation: app.models.generation,
            scope: source.clone(),
            owner: app.catalog_owner(),
        };
        let _ = app.update(Message::Models(Action::Loaded(
            request,
            Ok((source, vec![route_model("kimi-k3", "responses", &[])])),
        )));
        assert_eq!(app.models.options.api_protocol, None);
    });
}

#[test]
fn selecting_a_grouped_go_model_takes_its_native_route() {
    crate::interaction_tests::isolated_ui_test(|| {
        let (mut app, _) = crate::Mercury::new();
        app.config = go_config("other");
        app.models.catalog = vec![
            route_model("kimi-k3", "responses", &["team"]),
            route_model("other", "messages", &["team"]),
        ];
        let _ = app.update(Message::Models(Action::Select(
            "kimi-k3".into(),
            Some("team".into()),
        )));
        assert_eq!(app.config.model, "kimi-k3");
        assert_eq!(app.models.options.provider_group.as_deref(), Some("team"));
        assert_eq!(
            app.models.options.api_protocol.as_deref(),
            Some("responses")
        );
    });
}

#[test]
fn selecting_a_go_model_without_a_group_uses_that_models_route() {
    crate::interaction_tests::isolated_ui_test(|| {
        let (mut app, _) = crate::Mercury::new();
        app.config = go_config("wanted");
        app.models.catalog = vec![
            route_model("other", "messages", &[]),
            route_model("wanted", "responses", &[]),
        ];
        let _ = app.update(Message::Models(Action::Select("wanted".into(), None)));
        assert_eq!(app.config.model, "wanted");
        assert_eq!(
            app.models.options.api_protocol.as_deref(),
            Some("responses")
        );
    });
}

#[test]
fn selecting_a_model_outside_go_keeps_the_saved_route() {
    crate::interaction_tests::isolated_ui_test(|| {
        let (mut app, _) = crate::Mercury::new();
        app.config = Config {
            kind: ProviderKind::Auto,
            base_url: "https://example.test/v1".into(),
            model: "other".into(),
            api_key: "fixture-key".into(),
            commandcode_env_zdr: None,
            cliproxyapi: None,
        };
        app.models.catalog = vec![route_model("kimi-k3", "responses", &[])];
        let _ = app.update(Message::Models(Action::Select("kimi-k3".into(), None)));
        assert_eq!(app.models.options.api_protocol, None);
    });
}

#[test]
fn only_a_listed_model_or_the_portals_auto_can_be_picked() {
    crate::interaction_tests::isolated_ui_test(|| {
        let (mut app, _) = crate::Mercury::new();
        let pick = |app: &mut crate::Mercury, id: &str, group: Option<&str>| {
            let _ = app.update(Message::Models(Action::Select(
                id.into(),
                group.map(str::to_owned),
            )));
            app.config.model.clone()
        };
        app.config = Config {
            kind: ProviderKind::Auto,
            base_url: "https://example.test/v1".into(),
            model: "other".into(),
            api_key: "fixture-key".into(),
            commandcode_env_zdr: None,
            cliproxyapi: None,
        };
        app.models.catalog = vec![route_model("kimi-k3", "responses", &[])];
        assert_eq!(pick(&mut app, "unlisted", None), "other");
        assert_eq!(
            pick(&mut app, "kimi-k3", Some("team")),
            "other",
            "the model is not in that group"
        );
        assert_eq!(
            pick(&mut app, portal::AUTO_MODEL, None),
            "other",
            "Auto belongs to the portal"
        );
        assert_eq!(pick(&mut app, "kimi-k3", None), "kimi-k3");

        app.config = Config {
            model: "seed".into(),
            ..app.portal_config()
        };
        assert!(app.is_portal());
        app.models.catalog.clear();
        assert_eq!(pick(&mut app, "unlisted", None), "seed");
        assert_eq!(
            pick(&mut app, portal::AUTO_MODEL, Some("team")),
            "seed",
            "Auto has no group"
        );
        assert_eq!(pick(&mut app, portal::AUTO_MODEL, None), portal::AUTO_MODEL);
    });
}

#[test]
fn presets_choose_their_provider_kind() {
    crate::interaction_tests::isolated_ui_test(|| {
        for (preset, kind) in [
            (Preset::CliProxyApi, ProviderKind::CliProxyApi),
            (Preset::OpenCodeGo, ProviderKind::OpenCodeGo),
            (Preset::CommandCode, ProviderKind::CommandCode),
            (Preset::Custom, ProviderKind::Auto),
            (Preset::Ollama, ProviderKind::Auto),
            (Preset::Vllm, ProviderKind::Auto),
        ] {
            let (mut app, _) = crate::Mercury::new();
            let _ = app.update(Message::Models(Action::Preset(preset)));
            assert_eq!(app.config.kind, kind, "{preset:?}");
        }
    });
}

#[test]
fn a_preset_changes_nothing_while_a_turn_is_running() {
    crate::interaction_tests::isolated_ui_test(|| {
        let (mut app, _) = crate::Mercury::new();
        app.config = Config {
            kind: ProviderKind::Auto,
            base_url: "https://example.test/v1".into(),
            model: "other".into(),
            api_key: "fixture-key".into(),
            commandcode_env_zdr: None,
            cliproxyapi: None,
        };
        let (config, screen, view) = (app.config.clone(), app.screen, app.settings_view);
        app.running = true;
        let _ = app.update(Message::Models(Action::Preset(Preset::Ollama)));
        assert!(app.config == config);
        assert!(app.screen == screen && app.settings_view == view);
        app.running = false;
        let _ = app.update(Message::Models(Action::Preset(Preset::Ollama)));
        assert!(app.config != config);
    });
}

#[test]
fn a_new_custom_endpoint_starts_empty_whatever_was_in_use() {
    crate::interaction_tests::isolated_ui_test(|| {
        let (mut app, _) = crate::Mercury::new();
        // Another vendor's endpoint is in use, with its name, address, model and key.
        let _ = app.update(Message::Models(Action::Preset(Preset::CommandCode)));
        app.config.api_key = "vendor-key".into();
        app.config.model = "vendor-model".into();
        app.models.selected_endpoint = Some("saved".into());

        let _ = app.update(Message::Models(Action::Preset(Preset::Custom)));
        assert_eq!(app.settings_view, settings::View::CustomEndpoints);
        assert_eq!(app.config.kind, ProviderKind::Auto);
        assert_eq!(
            (
                app.config.base_url.as_str(),
                app.config.model.as_str(),
                app.config.api_key.as_str()
            ),
            ("", "", "")
        );
        assert_eq!(app.models.endpoint_name, "");
        assert_eq!(
            app.models.selected_endpoint, None,
            "saving it adds an endpoint instead of replacing one"
        );
        assert_eq!(
            app.models.listed_models(&app.config),
            None,
            "an empty address has not answered"
        );
        // Saving it as it stands is refused in the form, not later in a chat.
        let _ = app.update(Message::Models(Action::SaveEndpoint));
        assert!(app.models.error.is_some());
        assert!(app.models.endpoints.is_empty());

        // A named server fills in its documented address and nothing else.
        let _ = app.update(Message::Models(Action::Preset(Preset::LmStudio)));
        assert_eq!(
            (
                app.models.endpoint_name.as_str(),
                app.config.base_url.as_str()
            ),
            ("LM Studio", "http://localhost:1234/v1")
        );
        assert_eq!(
            (app.config.model.as_str(), app.config.api_key.as_str()),
            ("", "")
        );
    });
}

#[test]
fn a_tested_address_reports_its_models_only_for_the_address_in_the_form() {
    crate::interaction_tests::isolated_ui_test(|| {
        let (mut app, _) = crate::Mercury::new();
        let _ = app.update(Message::Models(Action::Preset(Preset::Ollama)));
        assert_eq!(app.models.listed_models(&app.config), None);
        let _ = app.update(Message::Models(Action::Refresh));
        assert!(app.models.loading);
        let request = app.catalog_request();
        let endpoint = scope_for(&app.config.base_url, app.config.kind).unwrap();
        let models = vec![
            route_model("llama3", "chat-completions", &[]),
            route_model("qwen3", "chat-completions", &[]),
        ];
        let _ = app.update(Message::Models(Action::Loaded(
            request,
            Ok((endpoint, models)),
        )));
        assert!(!app.models.loading);
        assert_eq!(app.models.listed_models(&app.config), Some(2));
        // Typing another address is another endpoint that has not answered yet.
        app.config.base_url = "http://localhost:9999/v1".into();
        assert_eq!(app.models.listed_models(&app.config), None);
    });
}

#[test]
fn testing_and_choosing_in_the_endpoint_form_save_nothing_until_save() {
    crate::interaction_tests::isolated_ui_test(|| {
        let (mut app, _) = crate::Mercury::new();
        let directory = tempfile::tempdir().unwrap();
        let vault = EndpointStore::open(directory.path()).unwrap();
        app.models.vault = Some(vault.clone());
        let preferences = || std::fs::read(crate::Preferences::path().unwrap()).ok();
        // A working provider is in use before the form opens.
        app.config = Config {
            kind: ProviderKind::Auto,
            base_url: "http://127.0.0.1:2/v1".into(),
            model: "active-before-form".into(),
            api_key: "active-key".into(),
            commandcode_env_zdr: None,
            cliproxyapi: None,
        };
        app.models.selected_endpoint = None;
        app.models.endpoint_name = "Working".into();
        app.models.options = GenerationOptions {
            max_output_tokens: Some(321),
            ..Default::default()
        };
        // What the next local send takes: `submit` clones these two.
        let in_use = |app: &crate::Mercury| {
            (
                app.config.base_url.clone(),
                app.config.model.clone(),
                app.config.api_key.clone(),
                app.models.options.max_output_tokens,
            )
        };
        let working = in_use(&app);
        let models = vec![
            route_model("llama3", "chat-completions", &[]),
            route_model("qwen3", "chat-completions", &[]),
        ];
        let test_and_choose = |app: &mut crate::Mercury| {
            let _ = app.update(Message::Models(Action::Preset(Preset::Custom)));
            let _ = app.update(Message::BaseUrl("http://127.0.0.1:1/v1".into()));
            let _ = app.update(Message::ApiKey("fixture-key".into()));
            let _ = app.update(Message::Models(Action::Refresh));
            let request = app.catalog_request();
            let endpoint = scope_for(&app.config.base_url, app.config.kind).unwrap();
            let _ = app.update(Message::Models(Action::Loaded(
                request,
                Ok((endpoint, models.clone())),
            )));
            let _ = app.update(Message::Models(Action::Open));
            let _ = app.update(Message::Models(Action::Select("qwen3".into(), None)));
            assert_eq!(app.config.model, "qwen3", "the pick fills the form in");
            assert!(!app.models.picker);
        };
        let saved = preferences();

        // Test connection lists the models, and Choose model picks one of them. Nothing is
        // stored: no endpoint, no key, no model options and no saved model.
        test_and_choose(&mut app);
        assert!(vault.list().unwrap().is_empty());
        assert_eq!(app.models.selected_endpoint, None);
        assert!(app.models.saved.entries.is_empty());
        assert_eq!(preferences(), saved);

        // Leaving without saving puts the working provider back, so the next message is not
        // sent to an address that was only tested.
        let _ = app.update(Message::Navigate(Screen::Chat));
        assert_eq!(in_use(&app), working);
        assert_eq!(
            (
                app.models.selected_endpoint.as_deref(),
                app.models.endpoint_name.as_str()
            ),
            (None, "Working")
        );
        assert_eq!(
            app.models.listed_models(&app.config),
            None,
            "the tested list belongs to the other address"
        );
        assert!(vault.list().unwrap().is_empty());
        assert_eq!(preferences(), saved);

        // Another settings page is leaving too.
        test_and_choose(&mut app);
        let _ = app.update(Message::SettingsView(settings::View::ApiKeys));
        assert_eq!(in_use(&app), working);

        // Save stores the endpoint, once, and it stays in use after leaving.
        test_and_choose(&mut app);
        let _ = app.update(Message::Models(Action::SaveEndpoint));
        assert!(app.models.error.is_none(), "{:?}", app.models.error);
        let stored = vault.list().unwrap();
        assert_eq!(stored.len(), 1);
        assert_eq!(vault.config(&stored[0].id).unwrap().model, "qwen3");
        assert_ne!(preferences(), saved);
        // Typing over the saved form and leaving returns to what was saved.
        let _ = app.update(Message::Model("typed-after-save".into()));
        let _ = app.update(Message::Navigate(Screen::Chat));
        assert_eq!(
            (
                app.config.base_url.as_str(),
                app.config.model.as_str(),
                app.config.api_key.as_str()
            ),
            ("http://127.0.0.1:1/v1", "qwen3", "fixture-key")
        );
        assert_eq!(
            app.models.selected_endpoint.as_deref(),
            Some(stored[0].id.as_str())
        );

        // The picker anywhere else still makes its pick the model in use at once.
        app.models.catalog = models.clone();
        let _ = app.update(Message::Models(Action::Open));
        let _ = app.update(Message::Models(Action::Select("llama3".into(), None)));
        assert_eq!(vault.config(&stored[0].id).unwrap().model, "llama3");
        assert_eq!(vault.list().unwrap().len(), 1);
    });
}

#[test]
fn a_removed_endpoint_does_not_come_back_when_the_form_is_left() {
    crate::interaction_tests::isolated_ui_test(|| {
        let (mut app, _) = crate::Mercury::new();
        let directory = tempfile::tempdir().unwrap();
        let vault = EndpointStore::open(directory.path()).unwrap();
        app.models.vault = Some(vault.clone());
        let fill_and_save = |app: &mut crate::Mercury| {
            let _ = app.update(Message::Models(Action::Preset(Preset::Custom)));
            let _ = app.update(Message::BaseUrl("http://127.0.0.1:1/v1".into()));
            let _ = app.update(Message::ApiKey("removed-key".into()));
            let _ = app.update(Message::Model("qwen3".into()));
            let _ = app.update(Message::Models(Action::SaveEndpoint));
            assert!(app.models.error.is_none(), "{:?}", app.models.error);
            app.models
                .selected_endpoint
                .clone()
                .expect("saving selects the endpoint")
        };
        let disconnected = |app: &crate::Mercury| {
            assert!(vault.list().unwrap().is_empty());
            assert_eq!(app.models.selected_endpoint, None);
            assert_eq!(
                app.config.api_key, "",
                "the removed key is not what the next message is sent with"
            );
            assert!(app.config.cliproxyapi.is_none());
        };

        // Save an endpoint, remove it from the same form, then leave.
        let id = fill_and_save(&mut app);
        let _ = app.update(Message::Models(Action::RemoveEndpoint(id)));
        disconnected(&app);
        let _ = app.update(Message::Navigate(Screen::Chat));
        disconnected(&app);

        // The endpoint in use is removed while a different, unsaved draft is in the form.
        let id = fill_and_save(&mut app);
        let _ = app.update(Message::Navigate(Screen::Chat));
        let _ = app.update(Message::Models(Action::Preset(Preset::Custom)));
        let _ = app.update(Message::BaseUrl("http://127.0.0.1:3/v1".into()));
        let _ = app.update(Message::ApiKey("draft-key".into()));
        let _ = app.update(Message::Models(Action::RemoveEndpoint(id)));
        assert!(vault.list().unwrap().is_empty());
        assert_eq!(
            app.config.api_key, "draft-key",
            "the draft in the form is another endpoint"
        );
        let _ = app.update(Message::Navigate(Screen::Chat));
        disconnected(&app);
        assert_eq!(
            (app.config.base_url.as_str(), app.config.model.as_str()),
            ("http://127.0.0.1:1/v1", "qwen3"),
            "the address and model stay, as when it is removed while in use"
        );

        // Removing some other endpoint leaves the held provider and its key alone.
        let id = fill_and_save(&mut app);
        let other = vault
            .save(
                None,
                "Other",
                &Config {
                    base_url: "http://127.0.0.1:4/v1".into(),
                    ..app.config.clone()
                },
            )
            .unwrap();
        let _ = app.update(Message::Navigate(Screen::Chat));
        let _ = app.update(Message::Models(Action::Preset(Preset::Custom)));
        let _ = app.update(Message::Models(Action::RemoveEndpoint(other.id)));
        let _ = app.update(Message::Navigate(Screen::Chat));
        assert_eq!(
            (
                app.models.selected_endpoint.as_deref(),
                app.config.api_key.as_str()
            ),
            (Some(id.as_str()), "removed-key")
        );
    });
}

#[test]
fn testing_a_saved_endpoint_in_the_form_leaves_its_route_and_the_gateway_alone_until_save() {
    crate::interaction_tests::isolated_ui_test(|| {
        let (mut app, _boot) = crate::Mercury::new();
        let root = app.library.as_ref().unwrap().root().to_owned();
        let origin = "http://127.0.0.1:1";
        crate::connections::save_test_token(&root, origin, "fixture-token").unwrap();
        app.connections.config.mode = crate::connections::Mode::Remote;
        app.connections.config.url = origin.into();
        app.refresh_gateway_route();
        app.config = go_config("kimi-k3");
        app.config.kind = ProviderKind::CommandCode;
        app.config.base_url = mercury_engine::COMMANDCODE.into();
        let directory = tempfile::tempdir().unwrap();
        let vault = EndpointStore::open(directory.path()).unwrap();
        let saved = vault.save(None, "Command Code", &app.config).unwrap();
        app.models.vault = Some(vault.clone());
        app.models.endpoints = vault.list().unwrap();
        app.models.selected_endpoint = Some(saved.id.clone());
        app.models.endpoint_name = "Command Code".into();
        app.screen = Screen::Provider;
        app.settings_view = settings::View::CustomEndpoints;
        let route = |vault: &EndpointStore| {
            vault
                .list()
                .unwrap()
                .into_iter()
                .find(|profile| profile.id == saved.id)
                .map(|profile| saved_native_route(&profile))
                .unwrap()
        };
        let before = route(&vault);
        let source = app.config.base_url.clone();
        let recommended = vec![
            route_model("kimi-k3", "responses", &[]),
            route_model("kimi-k4", "responses", &[]),
        ];

        // Test connection: the list arrives, and nothing is saved here or sent to the gateway.
        let _ = app.models_update(Action::Refresh);
        let request = app.catalog_request();
        let task = app.models_update(Action::Loaded(
            request,
            Ok((source.clone(), recommended.clone())),
        ));
        assert!(
            iced_runtime::task::into_stream(task).is_none(),
            "a test sends the gateway nothing"
        );
        assert_eq!(app.models.listed_models(&app.config), Some(2));
        assert_eq!(app.models.options.api_protocol, None);
        assert!(app.models.saved.entries.is_empty());
        assert_eq!(route(&vault), before);

        // Choose model: still nothing.
        let _ = app.models_update(Action::Open);
        let task = app.models_update(Action::Select("kimi-k4".into(), None));
        assert_eq!(app.config.model, "kimi-k4");
        assert_eq!(vault.config(&saved.id).unwrap().model, "kimi-k3");
        assert!(app.models.saved.entries.is_empty());
        drop(task);

        // Save stores the pick with the route its catalog entry recommends and sends the
        // gateway that provider. The list it then asks for saves the model's options.
        let task = app.models_update(Action::SaveEndpoint);
        assert!(app.models.error.is_none(), "{:?}", app.models.error);
        assert!(
            iced_runtime::task::into_stream(task).is_some(),
            "saving reaches the gateway"
        );
        assert_eq!(vault.config(&saved.id).unwrap().model, "kimi-k4");
        assert_eq!(route(&vault).protocol.as_deref(), Some("responses"));
        let request = app.catalog_request();
        let _ = app.models_update(Action::Loaded(request, Ok((source, recommended))));
        assert_eq!(
            app.models.options.api_protocol.as_deref(),
            Some("responses")
        );
        assert_eq!(app.models.saved.entries.len(), 1);
    });
}

#[test]
fn a_commandcode_preset_starts_with_zdr_on() {
    crate::interaction_tests::isolated_ui_test(|| {
        let (mut app, _) = crate::Mercury::new();
        let _ = app.update(Message::Models(Action::Preset(Preset::CommandCode)));
        assert_eq!(app.config.kind, ProviderKind::CommandCode);
        assert_eq!(app.config.base_url, mercury_engine::COMMANDCODE);
        assert!(
            app.models.options.zdr,
            "a new Command Code endpoint is ZDR-enabled"
        );
    });
}

#[test]
fn commandcode_payload_carries_route_and_zdr() {
    let config = Config {
        base_url: mercury_engine::COMMANDCODE.into(),
        model: "claude-sonnet-5-5".into(),
        api_key: "cc-fixture-key".into(),
        kind: ProviderKind::CommandCode,
        commandcode_env_zdr: None,
        cliproxyapi: None,
    };
    let options = GenerationOptions {
        api_protocol: Some("messages".into()),
        reasoning_efforts: vec!["low".into(), "high".into()],
        zdr: false,
        ..Default::default()
    };
    let body = remote_provider_payload(&config, &options);
    assert_eq!(body["kind"], "commandcode");
    assert_eq!(body["protocol"], "messages");
    assert_eq!(
        body["reasoning_efforts"],
        serde_json::json!(["low", "high"])
    );
    assert_eq!(body["zdr"], false);
}

#[test]
fn commandcode_provider_label_and_studio_note() {
    crate::interaction_tests::isolated_ui_test(|| {
        let (mut app, _) = crate::Mercury::new();
        app.models.selected_endpoint = None;
        app.config.kind = ProviderKind::CommandCode;
        app.config.base_url = mercury_engine::COMMANDCODE.into();
        assert_eq!(provider_label(&app), "Command Code");
        assert!(shows_commandcode_studio_note(ProviderKind::CommandCode));
        assert!(!shows_commandcode_studio_note(ProviderKind::OpenCodeGo));
        assert!(
            !shows_opencode_go_usage(ProviderKind::CommandCode),
            "Command Code hides Go meters"
        );
    });
}

#[test]
fn commandcode_catalog_keeps_rows_with_only_supported_endpoints() {
    crate::interaction_tests::isolated_ui_test(|| {
        let (mut app, _) = crate::Mercury::new();
        app.config.kind = ProviderKind::CommandCode;
        app.models.catalog = vec![
            Model {
                id: "claude-sonnet-5-5".into(),
                supported_endpoints: vec!["/messages".into()],
                ..Default::default()
            },
            Model {
                id: "gpt-6-luna".into(),
                supported_endpoints: vec!["/chat/completions".into(), "/responses".into()],
                ..Default::default()
            },
        ];
        let groups = catalog_groups(&app);
        let default = groups.iter().find(|(group, _)| group.is_none()).unwrap();
        assert_eq!(
            default.1.len(),
            2,
            "no OpenCode `is_chat` filter drops Command Code rows"
        );
    });
}

#[test]
fn toggling_zdr_persists_it_to_the_saved_endpoint() {
    crate::interaction_tests::isolated_ui_test(|| {
        let (mut app, _) = crate::Mercury::new();
        let directory = tempfile::tempdir().unwrap();
        let vault = EndpointStore::open(directory.path()).unwrap();
        let config = Config {
            base_url: mercury_engine::COMMANDCODE.into(),
            model: "claude-sonnet-5-5".into(),
            api_key: "cc-fixture-key".into(),
            kind: ProviderKind::CommandCode,
            commandcode_env_zdr: None,
            cliproxyapi: None,
        };
        let saved = vault.save(None, "Command Code", &config).unwrap();
        app.config = config;
        app.models.vault = Some(vault.clone());
        app.models.selected_endpoint = Some(saved.id.clone());
        app.models.options.zdr = true;
        let _ = app.update(Message::Models(Action::ToggleZdr));
        assert!(!app.models.options.zdr);
        let route = vault.native_route(&saved.id).unwrap().unwrap();
        assert!(!route.zdr, "the toggle writes the saved endpoint's route");
    });
}

#[test]
fn opening_a_saved_go_endpoint_restores_its_route() {
    crate::interaction_tests::isolated_ui_test(|| {
        let (mut app, _) = crate::Mercury::new();
        let directory = tempfile::tempdir().unwrap();
        let vault = EndpointStore::open(directory.path()).unwrap();
        let config = go_config("kimi-k3");
        let saved = vault.save(None, "Go", &config).unwrap();
        vault
            .set_route(
                &saved.id,
                Some(&mercury_engine::models::NativeRoute {
                    protocol: Some("messages".into()),
                    ..Default::default()
                }),
            )
            .unwrap();
        app.models.vault = Some(vault.clone());
        app.models.endpoints = vault.list().unwrap();
        app.models.catalog_scope = Some(scope_for(&config.base_url, config.kind).unwrap());
        app.models.options = GenerationOptions::default();
        app.models.usage = Some(Default::default());
        let _ = app.update(Message::Models(Action::UseEndpoint(saved.id.clone())));
        assert_eq!(app.models.options.api_protocol.as_deref(), Some("messages"));
    });
}

#[test]
fn opening_a_non_go_endpoint_keeps_the_usage_meters() {
    crate::interaction_tests::isolated_ui_test(|| {
        let (mut app, _) = crate::Mercury::new();
        let directory = tempfile::tempdir().unwrap();
        let vault = EndpointStore::open(directory.path()).unwrap();
        let config = Config {
            kind: ProviderKind::Auto,
            base_url: "https://example.test/v1".into(),
            model: "fixture-model".into(),
            api_key: "fixture-key".into(),
            commandcode_env_zdr: None,
            cliproxyapi: None,
        };
        let saved = vault.save(None, "Custom", &config).unwrap();
        app.models.vault = Some(vault.clone());
        app.models.endpoints = vault.list().unwrap();
        app.models.catalog_scope = Some(scope_for(&config.base_url, config.kind).unwrap());
        app.models.usage = Some(Default::default());
        app.models.usage_loading = false;
        let _ = app.update(Message::Models(Action::UseEndpoint(saved.id)));
        assert!(app.models.usage.is_some());
        assert!(!app.models.usage_loading);
    });
}

#[test]
fn toggling_zdr_ignores_a_running_turn_and_non_commandcode_kinds() {
    crate::interaction_tests::isolated_ui_test(|| {
        let (mut app, _) = crate::Mercury::new();
        app.config = Config {
            base_url: mercury_engine::COMMANDCODE.into(),
            model: "claude-sonnet-5-5".into(),
            api_key: "cc-fixture-key".into(),
            kind: ProviderKind::CommandCode,
            commandcode_env_zdr: None,
            cliproxyapi: None,
        };
        app.models.options.zdr = true;

        // A running turn blocks the toggle so the in-flight request keeps its setting,
        // even though the provider is Command Code.
        app.running = true;
        let _ = app.update(Message::Models(Action::ToggleZdr));
        assert!(
            app.models.options.zdr,
            "the toggle is inert while a turn runs"
        );

        // A non-Command-Code provider blocks it too, even when nothing is running.
        app.running = false;
        app.config.kind = ProviderKind::OpenCodeGo;
        let _ = app.update(Message::Models(Action::ToggleZdr));
        assert!(app.models.options.zdr, "only Command Code has a ZDR toggle");

        // A non-Command-Code provider while a turn runs still blocks it.
        app.running = true;
        let _ = app.update(Message::Models(Action::ToggleZdr));
        assert!(app.models.options.zdr, "both guards are required");
        app.running = false;

        app.config.kind = ProviderKind::CommandCode;
        let _ = app.update(Message::Models(Action::ToggleZdr));
        assert!(
            !app.models.options.zdr,
            "the toggle flips when both guards pass"
        );
    });
}

#[test]
fn saving_and_resetting_model_options_preserves_the_zdr_choice() {
    crate::interaction_tests::isolated_ui_test(|| {
        let (mut app, _) = crate::Mercury::new();
        app.config.kind = ProviderKind::CommandCode;
        app.config.base_url = mercury_engine::COMMANDCODE.into();
        app.config.model = "fixture".into();
        app.models.catalog = vec![Model {
            id: app.config.model.clone(),
            supported_parameters: vec!["temperature".into()],
            ..Default::default()
        }];
        let directory = tempfile::tempdir().unwrap();
        app.models.dir = Some(directory.path().to_owned());
        app.models.options_readable = true;
        app.models.options.zdr = false;
        app.models.temperature = "0.7".into();
        app.models.max_output = "4096".into();
        app.models.reasoning = "high".into();
        app.running = false;
        let _ = app.update(Message::Models(Action::SaveOptions));
        assert!(
            !app.models.options.zdr,
            "saving model options keeps the user's ZDR choice"
        );
        assert_eq!(app.models.options.temperature, Some(0.7));
        let saved: SavedOptions = serde_json::from_slice(
            &std::fs::read(directory.path().join("model-options.json")).unwrap(),
        )
        .unwrap();
        let entry = saved
            .entries
            .iter()
            .find(|entry| entry.model == app.config.model)
            .unwrap();
        assert!(
            !entry.options.zdr,
            "the saved options keep the user's ZDR choice"
        );

        let _ = app.update(Message::Models(Action::ResetOptions));
        assert!(
            !app.models.options.zdr,
            "a reset keeps the user's ZDR choice"
        );
        assert!(app.models.temperature.is_empty());
        assert!(app.models.max_output.is_empty());
        assert!(app.models.reasoning.is_empty());
    });
}

#[test]
fn selecting_a_model_saves_options_for_catalog_and_cliproxyapi_routes_only() {
    crate::interaction_tests::isolated_ui_test(|| {
        // A kind that is neither catalog-routed nor CliProxyApi must not persist options.
        let (mut app, _) = crate::Mercury::new();
        app.running = false;
        app.config = Config {
            kind: ProviderKind::Auto,
            base_url: "https://example.test/v1".into(),
            model: "old-model".into(),
            api_key: "fixture-key".into(),
            commandcode_env_zdr: None,
            cliproxyapi: None,
        };
        app.models.options_readable = true;
        app.models.options.temperature = Some(0.9);
        app.models.catalog = vec![Model {
            id: "plain".into(),
            ..Default::default()
        }];
        app.models.saved.entries.clear();
        let _ = app.update(Message::Models(Action::Select("plain".into(), None)));
        assert_eq!(app.config.model, "plain", "the selection still applies");
        assert!(
            !app.models
                .saved
                .entries
                .iter()
                .any(|entry| entry.model == "plain"),
            "a non-catalog, non-CliProxyApi route keeps no saved options"
        );

        // Command Code is catalog-routed, so the selection is persisted.
        app.config = Config {
            kind: ProviderKind::CommandCode,
            base_url: mercury_engine::COMMANDCODE.into(),
            model: "old-model".into(),
            api_key: "cc-fixture-key".into(),
            commandcode_env_zdr: None,
            cliproxyapi: None,
        };
        app.models.catalog = vec![Model {
            id: "claude-sonnet-5-5".into(),
            ..Default::default()
        }];
        app.models.saved.entries.clear();
        let _ = app.update(Message::Models(Action::Select(
            "claude-sonnet-5-5".into(),
            None,
        )));
        assert_eq!(app.config.model, "claude-sonnet-5-5");
        assert!(
            app.models
                .saved
                .entries
                .iter()
                .any(|entry| entry.model == "claude-sonnet-5-5"),
            "a catalog-routed selection saves its options"
        );

        // CliProxyApi is persisted by its own endpoint-scoped branch.
        let (mut app, _) = crate::Mercury::new();
        app.running = false;
        app.config = Config {
            kind: ProviderKind::CliProxyApi,
            base_url: mercury_engine::CLIPROXYAPI.into(),
            model: "old-model".into(),
            api_key: "cpa-fixture-key".into(),
            commandcode_env_zdr: None,
            cliproxyapi: None,
        };
        app.models.options_readable = true;
        app.models.catalog = vec![Model {
            id: "cpa-model".into(),
            ..Default::default()
        }];
        app.models.saved.entries.clear();
        let _ = app.update(Message::Models(Action::Select("cpa-model".into(), None)));
        assert_eq!(app.config.model, "cpa-model");
        assert!(
            app.models
                .saved
                .entries
                .iter()
                .any(|entry| entry.model == "cpa-model"),
            "a CliProxyApi selection saves its options"
        );
    });
}

#[test]
fn resetting_model_defaults_keeps_the_native_route() {
    crate::interaction_tests::isolated_ui_test(|| {
        let (mut app, _) = crate::Mercury::new();
        app.config = go_config("kimi-k3");
        app.models.options = GenerationOptions {
            provider_group: Some("team".into()),
            api_protocol: Some("responses".into()),
            api_base_url: Some("https://opencode.ai/inference/go/openai/v1".into()),
            reasoning_field: Some("reasoning_content".into()),
            reasoning_efforts: vec!["low".into()],
            ..Default::default()
        };
        let _ = app.update(Message::Models(Action::ResetOptions));
        assert_eq!(app.models.options.provider_group.as_deref(), Some("team"));
        assert_eq!(
            app.models.options.api_protocol.as_deref(),
            Some("responses")
        );
        assert_eq!(
            app.models.options.api_base_url.as_deref(),
            Some("https://opencode.ai/inference/go/openai/v1")
        );
        assert_eq!(
            app.models.options.reasoning_field.as_deref(),
            Some("reasoning_content")
        );
        assert_eq!(app.models.options.reasoning_efforts, ["low"]);
    });
}

mod usage_and_catalog;
