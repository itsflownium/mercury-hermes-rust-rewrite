//! The plugin review's package list and its Approve button.
use super::*;
use crate::interaction_tests::{click_label, element_texts, isolated_ui_test};
use iced::futures::StreamExt;
use mercury_engine::plugins::{CatalogEntry, PluginPolicy, review_local_fixture};
use std::path::{Path, PathBuf};

/// The Plugins page with a bundled catalog row under review. The package is a local folder.
fn reviewing(requirements: &str) -> (Mercury, Plugin, tempfile::TempDir) {
    let (mut app, _boot) = Mercury::new();
    let library = app.library.clone().unwrap();
    let source = tempfile::tempdir().unwrap();
    std::fs::write(source.path().join("plugin.yaml"), format!("name: kit\npython_dependencies: [{requirements}]\n")).unwrap();
    std::fs::write(source.path().join("__init__.py"), "def register(ctx): pass\n").unwrap();
    load_plugins(&mut app.capabilities, library.root());
    let plugin = app.capabilities.plugin_catalog.iter().find(|plugin| !plugin.entry.subdir.is_empty()).unwrap().clone();
    review_as(&mut app, &plugin, &plugin.entry, source.path());
    (app, plugin, source)
}

fn review_as(app: &mut Mercury, plugin: &Plugin, entry: &CatalogEntry, source: &Path) {
    let library = app.library.clone().unwrap();
    let mut review = PluginReview::new(plugin.clone());
    review.check = Compatibility::Checked(review_local_fixture(&library, entry, source).map(std::sync::Arc::new).map_err(|error| format!("{error:#}")));
    app.capabilities.plugin_review = Some(review);
}

fn review_id(app: &Mercury) -> uuid::Uuid { app.capabilities.plugin_review.as_ref().unwrap().id }

fn policy_file(app: &Mercury) -> PathBuf { app.library.as_ref().unwrap().root().join("plugins/policy.json") }

#[test]
fn the_exact_package_list_is_shown_and_only_approve_saves_it() {
    isolated_ui_test(|| {
        let (mut app, plugin, _source) = reviewing("'kit-core[fast]>=1,<2', helper==0.3");
        let shown = element_texts(plugins(&app));
        for line in [
            format!("Plugin: {}", plugin.name),
            format!("Commit: {}", plugin.entry.sha),
            format!("Folder: {}", plugin.entry.subdir),
            "kit-core[fast]>=1,<2".into(),
            "helper==0.3".into(),
            "Cancel".into(),
        ] {
            assert!(shown.contains(&line), "{line}\n{shown:?}");
        }
        assert!(shown.iter().any(|line| line.starts_with("Repository: https://")));
        assert!(shown.iter().any(|line| line.contains("and any other packages they need")), "pip also installs what these packages need");
        assert!(!shown.iter().any(|line| line == "Install this revision"));

        // The plain install action and a click from an earlier review do nothing.
        let id = review_id(&app);
        assert_eq!(update(&mut app, Action::PluginConfirm(id)).units(), 0);
        assert_eq!(update(&mut app, Action::PluginApprove(uuid::Uuid::new_v4())).units(), 0);
        assert_eq!(review_id(&app), id);
        assert!(!policy_file(&app).exists());

        let clicked = click_label(plugins(&app), "Approve and install");
        assert!(matches!(clicked.as_slice(), [Message::Capability(Action::PluginApprove(approved))] if *approved == id), "{clicked:?}");
        let task = update(&mut app, Action::PluginApprove(id));
        assert!(app.capabilities.plugin_busy.contains(&plugin.name), "the install continues");
        assert!(!policy_file(&app).exists(), "nothing is saved on the window's thread");
        // The packages do not exist, so the download fails after the approval is saved.
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let _finished = runtime.block_on(iced_runtime::task::into_stream(task).unwrap().collect::<Vec<_>>());
        let saved = PluginPolicy::read(app.library.as_ref().unwrap().root()).unwrap();
        let [approval] = saved.dependency_approvals.as_slice() else { panic!("{saved:?}") };
        assert_eq!((&approval.name, &approval.source.commit, &approval.source.subdir), (&plugin.name, &plugin.entry.sha, &plugin.entry.subdir));
        assert_eq!(approval.requirements, ["kit-core[fast]>=1,<2", "helper==0.3"]);
        assert!(saved.tool_approvals.is_empty() && saved.revocations.is_empty());
    });
}

#[test]
fn cancel_saves_nothing() {
    isolated_ui_test(|| {
        let (mut app, plugin, _source) = reviewing("helper==0.3");
        for message in click_label(plugins(&app), "Cancel") { let _ = app.update(message); }
        assert!(app.capabilities.plugin_review.is_none());
        assert!(!app.capabilities.plugin_busy.contains(&plugin.name));
        assert!(!policy_file(&app).exists());
    });
}

#[test]
fn a_catalog_pin_that_moved_after_the_list_was_shown_needs_a_new_review() {
    isolated_ui_test(|| {
        let (mut app, plugin, source) = reviewing("helper==0.3");
        let mut earlier = plugin.clone();
        earlier.entry.sha = "0".repeat(40);
        review_as(&mut app, &earlier, &earlier.entry, source.path());
        let id = review_id(&app);
        assert_eq!(update(&mut app, Action::PluginApprove(id)).units(), 0);
        let review = app.capabilities.plugin_review.as_ref().unwrap();
        assert!(review.id != id && review.plugin == plugin && matches!(review.check, Compatibility::Unchecked));
        assert!(!policy_file(&app).exists());
    });
}

#[test]
fn an_update_names_itself_and_an_approved_review_uses_the_plain_button() {
    isolated_ui_test(|| {
        let (mut app, plugin, _source) = reviewing("helper==0.3");
        app.capabilities.plugins_installed = vec![mercury_engine::plugins::Installed { name: plugin.name.clone(), ..Default::default() }];
        assert!(element_texts(plugin_review(&app, app.capabilities.plugin_review.as_ref().unwrap())).iter().any(|line| line == "Approve and update"));

        let (mut app, _plugin, _source) = reviewing("");
        let shown = element_texts(plugins(&app));
        assert!(shown.iter().any(|line| line == "Install this revision"));
        assert!(shown.iter().all(|line| line != "Python packages to approve"));
        let id = review_id(&app);
        assert_eq!(update(&mut app, Action::PluginApprove(id)).units(), 0, "nothing on screen asked for approval");
        assert!(update(&mut app, Action::PluginConfirm(id)).units() > 0);
    });
}

#[test]
fn hidden_and_lookalike_characters_are_shown_as_codes() {
    assert_eq!(exact("pkg[extra]>=1,<2; python_version > \"3.10\""), "pkg[extra]>=1,<2; python_version > \"3.10\"");
    assert_eq!(exact("a\u{202e}b\u{200b}\t\u{440}ip"), "a\\u{202e}b\\u{200b}\\u{9}\\u{440}ip");
}
