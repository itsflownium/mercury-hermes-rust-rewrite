use super::*;

#[test]
fn controls_apply_only_their_field_to_current_profile_settings() {
    crate::interaction_tests::isolated_ui_test(|| {
        let (mut app, _) = Mercury::new();
        let root = app.library.as_ref().unwrap().root().to_owned();
        let _ = open(&mut app);
        let bundle = root.join("warlock-bundle");
        let presets = root.join("allowed-consumers.json");
        let executable = root.join("warlock-mcp");
        let externally_saved = ProfileSettings::update_warlock(&root, |config| {
            config.bundle = Some(root.join("old-bundle"));
            config.consumer_presets = Some(presets.clone());
            config.mcp_executable = Some(executable.clone());
            config.embedding_endpoint = Some("http://127.0.0.1:8000/v1".into());
        })
        .unwrap();
        assert_ne!(app.profile_settings.saved.warlock, externally_saved.warlock);

        let _ = update(&mut app, Action::WarlockEnable(true));
        assert!(
            ProfileSettings::load(&root)
                .unwrap()
                .warlock
                .unwrap()
                .enabled
        );
        let _ = update(&mut app, Action::WarlockUseMcp(true));
        assert!(
            ProfileSettings::load(&root)
                .unwrap()
                .warlock
                .unwrap()
                .use_mcp
        );
        let _ = update(
            &mut app,
            Action::WarlockBundle(format!(" {} ", bundle.display())),
        );
        let _ = update(&mut app, Action::WarlockSaveBundle);
        let saved = ProfileSettings::load(&root).unwrap().warlock.unwrap();
        assert_eq!(saved.bundle, Some(bundle));
        assert_eq!(saved.consumer_presets, Some(presets));
        assert_eq!(saved.mcp_executable, Some(executable));
        assert_eq!(
            saved.embedding_endpoint.as_deref(),
            Some("http://127.0.0.1:8000/v1")
        );
        assert_eq!(app.profile_settings.saved.warlock, Some(saved));

        let _ = update(&mut app, Action::WarlockBundle(String::new()));
        let _ = update(&mut app, Action::WarlockSaveBundle);
        assert!(
            ProfileSettings::load(&root)
                .unwrap()
                .warlock
                .unwrap()
                .bundle
                .is_none()
        );
        let _ = update(&mut app, Action::WarlockManual);
        assert!(app.capabilities.warlock_manual);
        let _ = update(&mut app, Action::WarlockManual);
        assert!(!app.capabilities.warlock_manual);
    });
}
