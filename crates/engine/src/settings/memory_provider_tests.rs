use super::*;
use serde_json::json;

#[test]
fn existing_profile_keeps_its_notes_preferences_when_switching_providers() {
    let profile = tempfile::tempdir().unwrap();
    fs::write(
        profile.path().join("agent-settings.json"),
        r#"{"user_profile_enabled":false}"#,
    )
    .unwrap();
    let settings = ProfileSettings::load(profile.path()).unwrap();
    assert_eq!(settings.memory_provider, MemoryProvider::Auto);
    assert!(settings.memory_config(false, false).memory_enabled);
    assert!(!settings.memory_config(false, false).user_profile_enabled);
    assert!(!settings.memory_config(false, true).memory_enabled);

    for name in ["reliquary", "off", "external", "notes"] {
        let changes = json!({"memory_provider": name});
        ProfileSettings::update(profile.path(), changes.as_object().unwrap()).unwrap();
        let saved = ProfileSettings::load(profile.path()).unwrap();
        assert_eq!(json!(saved.memory_provider), name);
        for enrolled in [false, true] {
            let notes = saved.memory_config(false, enrolled);
            assert_eq!(notes.memory_enabled, name == "notes");
            assert!(!notes.user_profile_enabled);
            assert!(!saved.memory_config(true, enrolled).memory_enabled);
        }
    }
    let unknown = json!({"memory_provider": "typo"});
    assert!(ProfileSettings::update(profile.path(), unknown.as_object().unwrap()).is_err());
    assert_eq!(
        ProfileSettings::load(profile.path())
            .unwrap()
            .memory_provider,
        MemoryProvider::Notes
    );
}

#[test]
fn list_settings_allow_added_defaults_but_require_each_input_in_order() {
    let requested = json!([{"model":"first"}, {"model":"second"}]);
    let saved = json!([{"model":"first","provider":"chat"}, {"model":"second"}]);
    assert!(settings_retained(&requested, &saved));
    assert!(!settings_retained(&saved, &requested));
    assert!(!settings_retained(&requested, &json!([{"model":"first"}])));
    assert!(!settings_retained(
        &requested,
        &json!([{"model":"second"}, {"model":"first"}])
    ));
    assert!(!settings_retained(&json!([{"model":"first"}]), &saved));
}

#[test]
fn connector_transaction_persists_only_an_accepted_edit_to_current_settings() {
    let root = tempfile::tempdir().unwrap();
    let prior = ProfileSettings::update_dotted(root.path(), "clock_tools", json!(false)).unwrap();
    let saved = ProfileSettings::transact(root.path(), |current| {
        assert_eq!(current, &prior);
        Ok(ProfileSettings {
            mcp_tools: false,
            ..current.clone()
        })
    })
    .unwrap();
    assert!(!saved.mcp_tools && !saved.clock_tools);
    assert_eq!(ProfileSettings::load(root.path()).unwrap(), saved);

    let rejected = ProfileSettings::transact(root.path(), |current| {
        ensure!(current == &prior, "stale connector revision");
        Ok(prior.clone())
    });
    assert_eq!(
        rejected.unwrap_err().to_string(),
        "stale connector revision"
    );
    assert_eq!(ProfileSettings::load(root.path()).unwrap(), saved);
}

#[test]
fn config_can_clear_an_mcp_exclusion_list_without_ignoring_unknown_keys() {
    let root = tempfile::tempdir().unwrap();
    let url = "https://example.org/mcp";
    let update = |tools| {
        ProfileSettings::update_dotted(
            root.path(),
            "mcp_server_settings",
            json!({(url):{"tools":tools}}),
        )
    };
    let first = update(json!({"exclude":["write_*"]})).unwrap();
    assert!(!first.mcp_server_settings[url].tools.allows("write_file"));
    assert!(update(json!({"excldue":[]})).is_err());
    assert!(
        !ProfileSettings::load(root.path())
            .unwrap()
            .mcp_server_settings[url]
            .tools
            .allows("write_file")
    );
    let cleared = update(json!({"exclude":[]})).unwrap();
    assert!(cleared.mcp_server_settings[url].tools.allows("write_file"));
    let denied = update(json!({"include":[]})).unwrap();
    assert!(!denied.mcp_server_settings[url].tools.allows("write_file"));
    let reset = update(json!({"include":null})).unwrap();
    assert!(reset.mcp_server_settings[url].tools.allows("write_file"));
}

#[test]
fn top_level_updates_keep_defaults_but_reject_unrecognized_nested_settings() {
    let root = tempfile::tempdir().unwrap();
    let update = |value| ProfileSettings::update_dotted(root.path(), "mcp_server_settings", value);
    let good = json!({"https://example.org/mcp":{"sampling":{"enabled":true}}});
    let prior = update(good).unwrap();
    assert!(
        prior.mcp_server_settings["https://example.org/mcp"]
            .sampling
            .enabled
    );
    for value in [
        json!({"https://example.org/mcp":{"sampling":{"enabled":false,"typo":null}}}),
        json!({"https://example.org/mcp":{"wrong":true}}),
    ] {
        assert!(update(value).is_err());
        assert_eq!(
            ProfileSettings::load(root.path())
                .unwrap()
                .mcp_server_settings,
            prior.mcp_server_settings
        );
    }
    let routing = json!({"only":["vendor-a","vendor-b"]});
    let next =
        ProfileSettings::update_dotted(root.path(), "provider_routing", routing.clone()).unwrap();
    assert_eq!(json!(next.provider_routing), routing);
}

#[test]
fn dotted_updates_keep_sibling_keys_under_concurrency_and_set_unset_fallbacks() {
    let profile = tempfile::tempdir().unwrap();
    let root = profile.path().to_owned();
    let mut handles = vec![];
    for worker in 0..8 {
        let root = root.clone();
        handles.push(std::thread::spawn(move || {
            for round in 0..5 {
                ProfileSettings::update_dotted(
                    &root,
                    &format!("memory_shared_project_rels.t{worker}_{round}"),
                    json!(round.to_string()),
                )
                .unwrap();
            }
        }));
    }
    for handle in handles {
        handle.join().unwrap();
    }
    let saved = ProfileSettings::load(&root).unwrap();
    assert_eq!(saved.memory_shared_project_rels.len(), 40);

    let fallbacks = json!([{"provider": "chat", "model": "fixture-model"}]);
    ProfileSettings::update_dotted(&root, "fallback_providers", fallbacks.clone()).unwrap();
    assert_eq!(
        json!(ProfileSettings::load(&root).unwrap().fallback_providers),
        fallbacks
    );
    let delegation = json!([{"provider": "chat", "model": "fixture-model-2"}]);
    ProfileSettings::update_dotted(&root, "delegation_fallback_providers", delegation.clone())
        .unwrap();
    assert_eq!(
        json!(
            ProfileSettings::load(&root)
                .unwrap()
                .delegation_fallback_providers
        ),
        delegation
    );
    assert!(ProfileSettings::update_dotted(&root, "nope", json!(1)).is_err());
    assert!(ProfileSettings::update_dotted(&root, "settings_version", json!(9)).is_err());

    // Clearing a saved skip-serialized leaf succeeds and saves; clearing
    // an unknown leaf under the same parent still errors.
    ProfileSettings::update_dotted(&root, "delegation", json!({"routes":{"backup":{"provider":"chat","model":"fixture-model","provider_group":"team"}}})).unwrap();
    ProfileSettings::update_dotted(
        &root,
        "delegation.routes.backup.provider_group",
        serde_json::Value::Null,
    )
    .unwrap();
    assert_eq!(
        ProfileSettings::load(&root).unwrap().delegation.routes["backup"].provider_group,
        None
    );
    assert!(
        ProfileSettings::update_dotted(
            &root,
            "delegation.routes.backup.typo",
            serde_json::Value::Null
        )
        .is_err()
    );

    // Changing memory_provider advances its revision exactly once per
    // actual change; rewriting the same value does not.
    let before = ProfileSettings::load(&root)
        .unwrap()
        .memory_provider_revision;
    ProfileSettings::update_dotted(&root, "memory_provider", json!("off")).unwrap();
    assert_eq!(
        ProfileSettings::load(&root)
            .unwrap()
            .memory_provider_revision,
        before + 1
    );
    ProfileSettings::update_dotted(&root, "memory_provider", json!("off")).unwrap();
    assert_eq!(
        ProfileSettings::load(&root)
            .unwrap()
            .memory_provider_revision,
        before + 1
    );

    // A nested object leaf must round-trip exactly; a partial object
    // whose serialization fills defaults is not a silent success.
    assert!(
        ProfileSettings::update_dotted(&root, "delegation.roles.backup", json!({"max_depth": 2}))
            .is_err()
    );
}

#[test]
fn only_a_designated_memory_connector_follows_the_provider_choice() {
    let mut settings = ProfileSettings::default();
    for mode in [
        MemoryProvider::Auto,
        MemoryProvider::Reliquary,
        MemoryProvider::Notes,
        MemoryProvider::Off,
        MemoryProvider::External,
        MemoryProvider::Plugin("recall".into()),
    ] {
        let external = mode == MemoryProvider::External;
        settings.memory_provider = mode;
        settings.external_memory_connector = false;
        assert!(settings.connect_profile_mcp());
        settings.external_memory_connector = true;
        assert_eq!(settings.connect_profile_mcp(), external);
    }
    settings.mcp_tools = false;
    assert!(!settings.connect_profile_mcp());
    settings.mcp_tools = true;
    settings.memory_tool = false;
    assert!(!settings.connect_profile_mcp());
    settings.external_memory_connector = false;
    assert!(settings.connect_profile_mcp());
}

#[test]
fn selection_and_activation_changes_persist_a_new_revision() {
    let profile = tempfile::tempdir().unwrap();
    let root = profile.path();
    let select = |name: &str| {
        ProfileSettings::update(root, json!({"memory_provider": name}).as_object().unwrap())
    };
    let plugin = select("plugin:recall").unwrap();
    assert_eq!(
        plugin.memory_provider,
        MemoryProvider::Plugin("recall".into())
    );
    assert_eq!(plugin.memory_provider_revision, 1);
    assert_eq!(select("plugin:recall").unwrap().memory_provider_revision, 1);
    assert_eq!(select("off").unwrap().memory_provider_revision, 2);
    assert_eq!(select("plugin:recall").unwrap().memory_provider_revision, 3);
    assert_eq!(
        ProfileSettings::invalidate_plugin_memory(root, "other")
            .unwrap()
            .memory_provider_revision,
        3
    );
    assert_eq!(
        ProfileSettings::invalidate_plugin_memory(root, "recall")
            .unwrap()
            .memory_provider_revision,
        4
    );
    assert!(select("plugin:../recall").is_err());
    let saved = ProfileSettings::load(root).unwrap();
    assert_eq!(saved.memory_provider.as_id(), "plugin:recall");
    assert_eq!(saved.memory_provider_revision, 4);
}
