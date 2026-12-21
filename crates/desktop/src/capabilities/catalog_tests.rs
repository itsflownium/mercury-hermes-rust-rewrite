use super::*;

#[test]
fn plugin_install_notice_lists_only_nonempty_counts() {
    use crate::i18n::{Language, activate};
    let mut plugin = mercury_engine::plugins::Installed {
        title: "Kit".into(),
        sha: "abcdef01".repeat(5),
        ..Default::default()
    };
    assert_eq!(install_notice(&plugin), "Installed Kit at abcdef01");
    plugin.servers.push("docs".into());
    assert_eq!(
        install_notice(&plugin),
        "Installed Kit at abcdef01 · 1 MCP server"
    );
    plugin.skills = vec!["search".into(), "summary".into()];
    assert_eq!(
        install_notice(&plugin),
        "Installed Kit at abcdef01 · 1 MCP server · 2 skills"
    );
    activate(Some(Language::Simplified));
    assert_eq!(
        install_notice(&plugin),
        "已将 Kit 安装到 abcdef01 · 1 台 MCP 服务器 · 2 项技能"
    );
    plugin.servers.clear();
    activate(Some(Language::Traditional));
    assert_eq!(
        install_notice(&plugin),
        "已將 Kit 安裝到 abcdef01 · 2 項技能"
    );
    activate(None);
}

#[test]
fn plugin_check_age_uses_localized_units_at_each_cutoff() {
    use crate::i18n::{Language, activate};
    let seconds = [-1, 89, 90, 5399, 5400, 129_599, 129_600, 172_800];
    for (language, labels) in [
        (
            Language::English,
            [
                "just now",
                "just now",
                "1 minute ago",
                "89 minutes ago",
                "1 hour ago",
                "35 hours ago",
                "1 day ago",
                "2 days ago",
            ],
        ),
        (
            Language::Simplified,
            [
                "刚刚",
                "刚刚",
                "1 分钟前",
                "89 分钟前",
                "1 小时前",
                "35 小时前",
                "1 天前",
                "2 天前",
            ],
        ),
        (
            Language::Traditional,
            [
                "剛剛",
                "剛剛",
                "1 分鐘前",
                "89 分鐘前",
                "1 小時前",
                "35 小時前",
                "1 天前",
                "2 天前",
            ],
        ),
    ] {
        activate(Some(language));
        assert_eq!(seconds.map(ago), labels);
    }
    activate(None);
}

#[test]
fn loaded_skill_filters_follow_language_changes_without_recounting() {
    crate::interaction_tests::isolated_ui_test(|| {
        use crate::i18n::{Language, activate};
        let (mut app, _boot) = Mercury::new();
        let entries = skill_catalog::entries();
        let official = entries
            .iter()
            .filter(|e| skill_catalog::is_official(&e.source))
            .count();
        app.capabilities.loading = true;
        let _ = update(&mut app, Action::Loaded(Ok(entries.len())));
        let state = &app.capabilities;
        assert!(state.loaded && !state.loading);
        assert_eq!(state.sources[1].value.as_deref(), Some("Official"));
        let source = state.sources[2].value.as_deref().unwrap();
        let category = state.categories[1].value.as_deref().unwrap();
        let source_count = entries.iter().filter(|e| e.source == source).count();
        let category_count = entries.iter().filter(|e| e.category == category).count();
        for (language, sources, categories, label) in [
            (Language::Simplified, "所有来源", "所有类别", "官方"),
            (Language::Traditional, "所有來源", "所有類別", "官方"),
            (
                Language::English,
                "All sources",
                "All categories",
                "Official",
            ),
        ] {
            activate(Some(language));
            assert_eq!(state.sources[0].to_string(), sources);
            assert_eq!(state.categories[0].to_string(), categories);
            assert_eq!(
                state.sources[1].to_string(),
                format!("{label} · {official}")
            );
            assert_eq!(
                state.sources[2].to_string(),
                format!("{} · {source_count}", tr(source))
            );
            assert_eq!(
                state.categories[1].to_string(),
                format!("{} · {category_count}", tr(category))
            );
        }
    });
}

#[test]
fn localized_catalog_counts_preserve_the_source_filter() {
    use crate::i18n::{Language, activate};
    activate(Some(Language::Traditional));
    let source = facet("Official", 12);
    assert_eq!(source.to_string(), "官方 · 12");
    assert_eq!(source.value.as_deref(), Some("Official"));
    assert_eq!(
        [999, 1000, 1_000_001].map(fmt_count),
        ["999", "1,000", "1,000,001"]
    );
    activate(None);
}

fn row(name: &str, sha: char, description: &str) -> Plugin {
    let entry = mercury_engine::plugins::CatalogEntry {
        name: name.into(),
        title: format!("{name} title"),
        repo: "https://github.com/example/plugin".into(),
        sha: sha.to_string().repeat(40),
        subdir: String::new(),
    };
    Plugin {
        name: name.into(),
        description: description.into(),
        category: "tools".into(),
        url: String::new(),
        platforms: vec![],
        entry,
    }
}

#[test]
fn a_confirmed_review_installs_only_the_revision_that_was_shown() {
    let reviewed = row("kit", 'a', "");
    let same = [row("kit", 'a', "")];
    assert_eq!(recheck(&same, &reviewed), Recheck::Reviewed(&same[0]));
    let moved = [row("kit", 'b', "")];
    assert_eq!(
        recheck(&moved, &reviewed),
        Recheck::Moved(&moved[0]),
        "a refresh during confirmation goes back to review"
    );
    let mut disclosure = same.clone();
    disclosure[0].description = "A new disclosure for the same revision.".into();
    assert_eq!(
        recheck(&disclosure, &reviewed),
        Recheck::Moved(&disclosure[0])
    );
    assert_eq!(
        recheck(&[row("other", 'a', "")], &reviewed),
        Recheck::Withdrawn
    );
}

#[test]
fn an_installed_plugin_reviews_its_update_and_sign_in_results_settle() {
    crate::interaction_tests::isolated_ui_test(|| {
        let (mut app, _) = Mercury::new();
        let mut newer = row("kit", 'b', "Kit");
        newer.platforms = vec!["windows".into()];
        app.capabilities.plugin_catalog = vec![newer, row("fresh", 'c', "Fresh")];
        app.capabilities.plugins_installed = vec![mercury_engine::plugins::Installed {
            name: "kit".into(),
            title: "Kit".into(),
            sha: 'a'.to_string().repeat(40),
            enabled: true,
            ..Default::default()
        }];

        // The detail panel's Update opens the review, which names it an update.
        let pressed_update =
            crate::interaction_tests::click_label(plugin_detail(&app, "kit"), "Update");
        assert!(
            matches!(pressed_update.as_slice(), [Message::Capability(Action::PluginReview(name))] if name == "kit"),
            "{pressed_update:?}"
        );
        let _ = update(&mut app, Action::PluginReview("kit".into()));
        let reviewed = crate::interaction_tests::element_texts(plugin_review(
            &app,
            app.capabilities.plugin_review.as_ref().unwrap(),
        ));
        assert!(reviewed.iter().any(|line| line == "Check compatibility"));
        assert!(reviewed.iter().any(|line| line == "Runs on windows"));
        assert_eq!(
            review_install_label(
                &app.capabilities,
                &app.capabilities.plugin_review.as_ref().unwrap().plugin
            ),
            "Update to this revision"
        );
        let _ = update(&mut app, Action::PluginReview("fresh".into()));
        let install = crate::interaction_tests::element_texts(plugin_review(
            &app,
            app.capabilities.plugin_review.as_ref().unwrap(),
        ));
        assert!(install.iter().any(|line| line == "Check compatibility"));
        assert_eq!(
            review_install_label(
                &app.capabilities,
                &app.capabilities.plugin_review.as_ref().unwrap().plugin
            ),
            "Install this revision"
        );
        assert!(
            install.iter().all(|line| !line.starts_with("Runs on")),
            "a plugin for every system names none"
        );

        app.capabilities.plugin_busy.insert("kit".into());
        let _ = update(&mut app, Action::PluginSignedIn("kit".into(), Ok(2)));
        assert!(app.capabilities.plugin_busy.is_empty());
        assert_eq!(
            app.capabilities.notice.as_deref(),
            Some("Signed in to 2 servers.")
        );
    });
}

#[test]
fn catalog_controls_schedule_refreshes_only_when_requested() {
    crate::interaction_tests::isolated_ui_test(|| {
        let (mut app, _) = Mercury::new();
        app.profile_settings.saved.plugin_auto_update = false;
        assert_eq!(at_launch(&app).units(), 0);
        app.profile_settings.saved.plugin_auto_update = true;
        assert!(at_launch(&app).units() > 0);
        app.capabilities.plugin_catalog.clear();
        let _ = update(
            &mut app,
            Action::LaunchPluginsChecked(Ok(Default::default())),
        );
        assert!(!app.capabilities.plugin_catalog.is_empty());

        // Inspect the tasks without polling a network future.
        assert!(update(&mut app, Action::PluginsCheck).units() > 0);
        assert!(app.capabilities.plugin_checking);
        assert_eq!(update(&mut app, Action::PluginsCheck).units(), 0);
        assert!(update(&mut app, Action::PluginRemove("kit".into())).units() > 0);
        assert!(app.capabilities.plugin_busy.contains("kit"));
        assert!(update(&mut app, Action::PluginSignIn("other".into())).units() > 0);
        assert!(app.capabilities.plugin_busy.contains("other"));
    });
}

#[test]
fn a_window_keeps_its_opened_profile_for_tool_and_plugin_edits() {
    crate::interaction_tests::isolated_ui_test(|| {
        let (mut app, _) = Mercury::new();
        let registry = app.library.as_ref().unwrap().registry().unwrap();
        let home = registry.create_profile("work").unwrap().path;
        app.library = Some(mercury_library::Library::open(&home).unwrap());
        let _ = update(&mut app, Action::Toolset("clock_tools", false));
        assert!(!ProfileSettings::load(&home).unwrap().clock_tools);
        registry.rename_profile("work", "office").unwrap();
        registry.create_profile("work").unwrap();
        let _ = update(&mut app, Action::Toolset("clock_tools", false));
        assert!(ProfileSettings::load(&home).unwrap().clock_tools);
        app.capabilities.error = None;
        let _ = update(&mut app, Action::PluginEnable("kit".into(), false));
        assert!(
            app.capabilities
                .error
                .as_deref()
                .unwrap()
                .contains("created again")
        );
        app.capabilities.error = None;
        let _ = update(&mut app, Action::Save(true));
        assert!(
            app.capabilities
                .error
                .as_deref()
                .unwrap()
                .contains("created again")
        );
        assert!(!home.join("plugins").exists());
    });
}

#[test]
fn install_shows_the_whole_disclosure_and_starts_nothing_until_confirmed() {
    crate::interaction_tests::isolated_ui_test(|| {
        let (mut app, _) = Mercury::new();
        let disclosure = format!(
            "{} Reviewer note: it reads your clipboard and runs only on Windows.",
            "A pet that lives on the desktop. ".repeat(6)
        );
        assert!(
            disclosure.chars().count() > 100,
            "longer than the card preview"
        );
        app.capabilities.plugin_catalog = vec![row("fixture-pet", 'c', &disclosure)];

        let _ = update(&mut app, Action::PluginReview("fixture-pet".into()));
        let id = app.capabilities.plugin_review.as_ref().unwrap().id;
        assert_eq!(
            app.capabilities
                .plugin_review
                .as_ref()
                .unwrap()
                .plugin
                .entry
                .sha,
            'c'.to_string().repeat(40)
        );
        assert!(
            app.capabilities.plugin_busy.is_empty(),
            "reviewing installs nothing"
        );
        let shown = crate::interaction_tests::element_texts(plugins(&app));
        assert!(
            shown.iter().any(|line| line == &disclosure),
            "the full description is shown"
        );
        assert!(
            shown
                .iter()
                .any(|line| line == &format!("Revision {}", 'c'.to_string().repeat(40)))
        );

        let _ = update(&mut app, Action::PluginReviewCancel);
        assert!(app.capabilities.plugin_review.is_none());
        assert!(
            app.capabilities.plugin_busy.is_empty(),
            "cancelling installs nothing"
        );

        // The fixture row is not in this profile's catalog on disk: confirming finds it withdrawn.
        let _ = update(&mut app, Action::PluginReview("fixture-pet".into()));
        let active = app.capabilities.plugin_review.as_ref().unwrap().id;
        let _ = update(&mut app, Action::PluginCheckCompatibility);
        let _ = update(
            &mut app,
            Action::PluginCompatibilityChecked(id, Err("Canceled review".into())),
        );
        assert!(matches!(
            app.capabilities.plugin_review.as_ref().unwrap().check,
            Compatibility::Checking
        ));
        let _ = update(
            &mut app,
            Action::PluginCompatibilityChecked(
                active,
                Err("Composer buttons are unavailable in Mercury.".into()),
            ),
        );
        let shown = crate::interaction_tests::element_texts(plugins(&app));
        assert!(
            shown
                .iter()
                .any(|line| line == "Composer buttons are unavailable in Mercury.")
        );
        assert!(shown.iter().all(|line| line != "Install this revision"));

        // A concurrent operation for this plugin leaves the current review available.
        app.capabilities.plugin_busy.insert("fixture-pet".into());
        let _ = update(&mut app, Action::PluginConfirm(active));
        assert_eq!(app.capabilities.plugin_review.as_ref().unwrap().id, active);
        app.capabilities.plugin_busy.remove("fixture-pet");
        let _ = update(&mut app, Action::PluginConfirm(active));
        assert!(app.capabilities.plugin_review.is_none());
        assert!(
            app.capabilities.plugin_busy.is_empty(),
            "a withdrawn revision is not installed"
        );
        assert!(
            app.capabilities
                .error
                .as_deref()
                .is_some_and(|error| error.contains("no longer offered"))
        );
    });
}

#[test]
fn plugin_runtime_view_describes_each_activation_boundary() {
    crate::interaction_tests::isolated_ui_test(|| {
        let (mut app, _) = Mercury::new();
        app.capabilities.gateway_plugins = vec![json!({
            "id":"fixture", "title":"Fixture",
            "contributions":[
                {"kind":"command","key":"inspect","activation":"now"},
                {"kind":"provider","key":"route","activation":"reload"},
                {"kind":"context_reference","key":"guide","activation":"next_session"},
                {"kind":"tool","key":"unknown-fixture","activation":"unexpected"},
            ],
        })];
        let rows = crate::interaction_tests::element_texts(plugins(&app));
        assert!(rows.iter().any(|row| row == "Active now"));
        assert!(rows.iter().any(|row| row == "Applies on plugin reload"));
        assert!(rows.iter().any(|row| row == "Applies to new chats"));
        assert!(rows.iter().any(|row| row == "context reference · guide"));
        assert!(rows.iter().all(|row| !row.contains("unknown-fixture")));
    });
}
#[test]
fn name_sort_opens_the_full_skill_catalog() {
    let state = State {
        sort: Sort::Name,
        ..Default::default()
    };
    assert!(narrowed(&state));
    assert_eq!(filtered(&state).len(), skill_catalog::entries().len());
}

#[test]
fn completed_install_refreshes_only_the_selected_skill() {
    crate::interaction_tests::isolated_ui_test(|| {
        let (mut app, _boot) = Mercury::new();
        let id = "example/notes".to_owned();
        let status = skill_catalog::put_documents(
            app.library.as_ref().unwrap().root(),
            "example/",
            vec![(id.clone(), "Notes guide".into())],
        )
        .unwrap();
        app.capabilities.detail = Some(id.clone());
        app.capabilities.installing.insert(id.clone());
        let _ = update(&mut app, Action::Installed(id.clone(), Ok(status.clone())));
        assert!(!app.capabilities.installing.contains(&id));
        assert!(app.capabilities.status.installed.contains(&id));
        assert_eq!(
            app.capabilities.notice.as_deref(),
            Some("Installed notes. Mercury can use it in your next message.")
        );
        assert_eq!(app.capabilities.document.as_deref(), Some("Notes guide"));

        app.capabilities.detail = Some("example/calendar".into());
        app.capabilities.document = Some("Calendar guide".into());
        let _ = update(&mut app, Action::Installed(id, Ok(status)));
        assert_eq!(app.capabilities.document.as_deref(), Some("Calendar guide"));
    });
}

#[test]
fn environment_notice_requires_a_configured_connector() {
    crate::interaction_tests::isolated_ui_test(|| {
        let (mut app, _boot) = Mercury::new();
        for (environment, url, shown) in [
            (true, "https://example.test/mcp", true),
            (false, "https://example.test/mcp", false),
            (true, "", false),
        ] {
            app.capabilities.environment = environment;
            app.capabilities.url = url.into();
            let labels = crate::interaction_tests::element_texts(connectors(&app));
            assert_eq!(
                labels.iter().any(|line| line.contains("MERCURY_MCP_URL")),
                shown,
                "{labels:?}"
            );
        }
    });
}

#[test]
fn discovery_requires_the_visible_connector_to_match_saved_settings() {
    let mut state = State {
        url: "https://example.test/new".into(),
        saved_url: "https://example.test/old".into(),
        ..Default::default()
    };
    assert!(!can_discover(&state));
    state.url.clone_from(&state.saved_url);
    state.token = "replacement".into();
    assert!(!can_discover(&state));
    state.token.clear();
    assert!(can_discover(&state));
}

#[test]
fn plugin_settings_form_validates_saves_and_clears_secrets() {
    use mercury_engine::plugins::{Field, SecretState, config, secret_states};

    // Cover every placeholder state branch.
    let secret_field = Field {
        key: "api_key".into(),
        kind: "str".into(),
        description: String::new(),
        default: String::new(),
        secret: true,
    };
    let plain_field = Field {
        key: "retries".into(),
        kind: "int".into(),
        description: String::new(),
        default: "3".into(),
        secret: false,
    };
    assert_eq!(
        plugin_field_placeholder(&secret_field, Some(SecretState::Saved), true),
        "will clear on save"
    );
    assert_eq!(
        plugin_field_placeholder(&secret_field, Some(SecretState::Unreadable), false),
        "saved (unreadable) · paste to replace"
    );
    assert_eq!(
        plugin_field_placeholder(&secret_field, Some(SecretState::Saved), false),
        "saved · paste to replace"
    );
    assert_eq!(
        plugin_field_placeholder(&secret_field, Some(SecretState::Unset), false),
        "str"
    );
    assert_eq!(plugin_field_placeholder(&plain_field, None, true), "3");

    crate::interaction_tests::isolated_ui_test(|| {
        let (mut app, _) = Mercury::new();
        let profile = app
            .library
            .as_ref()
            .unwrap()
            .create_profile("work")
            .unwrap();
        app.library = Some(mercury_library::Library::open(&profile.path).unwrap());
        let root = app.library.as_ref().unwrap().root().to_owned();
        std::fs::write(root.join(".sealed-in-tests"), "").unwrap();
        let package = root.join("plugins").join("kit");
        std::fs::create_dir_all(&package).unwrap();
        std::fs::write(
            package.join("plugin.json"),
            r#"{"name":"kit","extensions":{"com.nousresearch.hermes":{"config_schema":{"api_key":{"type":"str","secret":true},"tags":{"type":"list"},"retries":{"type":"int","default":2}}}}}"#,
        ).unwrap();

        // Open loads defaults and keeps secrets blank.
        let _ = update(&mut app, Action::PluginOpen("kit".into()));
        assert_eq!(app.capabilities.plugin_detail.as_deref(), Some("kit"));
        assert_eq!(app.capabilities.plugin_form["retries"], "2");
        assert_eq!(app.capabilities.plugin_form["api_key"], "");

        // Invalid list edit fails before saving.
        let _ = update(
            &mut app,
            Action::PluginField("tags".into(), "[broken".into()),
        );
        let _ = update(&mut app, Action::PluginSaveConfig);
        assert!(
            app.capabilities
                .error
                .as_deref()
                .is_some_and(|e| e.contains("tags"))
        );
        assert!(!root.join("plugin-data/kit/config.json").exists());

        // Valid typed values + secret save cleanly, clearing secret input buffer.
        let _ = update(
            &mut app,
            Action::PluginField("tags".into(), r#"["a"]"#.into()),
        );
        let _ = update(
            &mut app,
            Action::PluginField("api_key".into(), "s3cr3t".into()),
        );
        let _ = update(&mut app, Action::PluginSaveConfig);
        assert!(app.capabilities.error.is_none());
        assert_eq!(app.capabilities.plugin_form["api_key"], "");
        assert_eq!(config(&root, "kit")["tags"], json!(["a"]));
        assert_eq!(config(&root, "kit")["retries"], json!(2));
        assert_eq!(secret_states(&root, "kit")["api_key"], SecretState::Saved);

        // Toggle Clear on, then Undo off; typing cancels Clear; Clear + Save removes secret.
        let _ = update(&mut app, Action::PluginClearSecret("api_key".into()));
        assert!(app.capabilities.plugin_clear_secrets.contains("api_key"));
        let _ = update(&mut app, Action::PluginClearSecret("api_key".into()));
        assert!(!app.capabilities.plugin_clear_secrets.contains("api_key"));
        let _ = update(&mut app, Action::PluginClearSecret("api_key".into()));
        let _ = update(
            &mut app,
            Action::PluginField("api_key".into(), "new".into()),
        );
        assert!(!app.capabilities.plugin_clear_secrets.contains("api_key"));
        let _ = update(&mut app, Action::PluginClearSecret("api_key".into()));
        assert_eq!(app.capabilities.plugin_form["api_key"], "");
        let _ = update(&mut app, Action::PluginSaveConfig);
        assert_eq!(secret_states(&root, "kit")["api_key"], SecretState::Unset);

        // Close resets detail, form, and pending clears.
        let _ = update(&mut app, Action::PluginClose);
        assert!(app.capabilities.plugin_detail.is_none());
        assert!(app.capabilities.plugin_form.is_empty());
        assert!(app.capabilities.plugin_clear_secrets.is_empty());
    });
}
