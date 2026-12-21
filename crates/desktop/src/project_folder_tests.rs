use super::*;
use crate::interaction_tests::isolated_ui_test;

const UNAVAILABLE: &str =
    "Folders on this computer can only be added as projects while This computer is selected.";

fn open(app: &mut Mercury, add: bool) -> u64 {
    // The task that would show the system dialog is never run here.
    let _ = app.browse_project_folder(add);
    app.project_folder.open_request().expect("a picker is open")
}

fn paths(app: &Mercury) -> Vec<PathBuf> {
    let saved = app.library.as_ref().unwrap().projects().unwrap();
    saved.into_iter().map(|project| project.path).collect()
}

#[test]
fn a_chosen_folder_answers_only_the_picker_that_is_open() {
    isolated_ui_test(|| {
        let (mut app, _boot) = Mercury::new();
        let folder = tempfile::tempdir().unwrap();
        let chosen = || Ok(Some(folder.path().to_owned()));

        let id = open(&mut app, false);
        assert_eq!(open(&mut app, true), id, "one picker at a time");
        let _ = app.update(Message::FolderChosen(id.wrapping_sub(1), chosen()));
        assert!(app.workspace_path.is_empty() && app.project_folder.open_request().is_some());
        let _ = app.update(Message::FolderChosen(id, chosen()));
        assert_eq!(app.workspace_path, folder.path().to_string_lossy());
        assert!(
            app.project_folder.open_request().is_none() && paths(&app).is_empty(),
            "Browse only fills the field"
        );
        let _ = app.update(Message::FolderChosen(
            id,
            Ok(Some("/answered/twice".into())),
        ));
        assert_eq!(app.workspace_path, folder.path().to_string_lossy());
        app.workspace_path.clear();

        // Cancelling or failing leaves nothing behind, and the next request opens.
        let cancelled = open(&mut app, true);
        assert_ne!(cancelled, id);
        let _ = app.update(Message::FolderChosen(cancelled, Ok(None)));
        let failed = open(&mut app, true);
        let _ = app.update(Message::FolderChosen(
            failed,
            Err("The picker closed".into()),
        ));
        assert_eq!(
            app.banner.take().map(|banner| (banner.text, banner.error)),
            Some(("The picker closed".into(), true))
        );
        assert!(app.workspace_path.is_empty() && paths(&app).is_empty());

        // The palette's request adds the folder as a project.
        let adding = open(&mut app, true);
        let _ = app.update(Message::FolderChosen(adding, chosen()));
        assert_eq!(paths(&app), [folder.path().canonicalize().unwrap()]);
        assert!(app.workspace_path.is_empty() && app.project_folder.open_request().is_none());

        app.running = true;
        let _ = app.browse_project_folder(true);
        assert!(
            app.project_folder.open_request().is_none(),
            "no picker during a reply"
        );
    });
}

#[test]
fn a_folder_chosen_for_another_machine_or_profile_is_dropped() {
    isolated_ui_test(|| {
        let (mut app, _boot) = Mercury::new();
        let folder = tempfile::tempdir().unwrap();
        let chosen = || Ok(Some(folder.path().to_owned()));

        // The machine changes while the picker is open.
        let id = open(&mut app, true);
        app.connections.config.mode = connections::Mode::Remote;
        let _ = app.update(Message::FolderChosen(id, chosen()));
        assert!(
            app.project_folder.open_request().is_none()
                && app.workspace_path.is_empty()
                && app.banner.is_none()
        );
        app.connections.config.mode = connections::Mode::Local;
        assert!(paths(&app).is_empty());

        // The profile changes while the picker is open.
        let id = open(&mut app, true);
        let library = app.library.take();
        let _ = app.update(Message::FolderChosen(id, chosen()));
        app.library = library;
        assert!(app.project_folder.open_request().is_none() && app.workspace_path.is_empty());
        assert!(paths(&app).is_empty());
    });
}

#[test]
fn leaving_and_returning_to_a_machine_does_not_revive_its_picker() {
    isolated_ui_test(|| {
        let (mut app, _boot) = Mercury::new();
        let folder = tempfile::tempdir().unwrap();
        let chosen = || Ok(Some(folder.path().to_owned()));

        // A, then B, then A again: the first request was retired while B was selected.
        let first = open(&mut app, true);
        app.connections.config.mode = connections::Mode::Remote;
        let _ = app.update(Message::FocusCommands);
        assert!(
            app.project_folder.open_request().is_none(),
            "the request ends when its machine is left"
        );
        app.connections.config.mode = connections::Mode::Local;
        let _ = app.update(Message::FocusCommands);

        // A new picker for A is the only one a reply can answer; the late first reply is dropped.
        let second = open(&mut app, false);
        assert_ne!(second, first);
        let _ = app.update(Message::FolderChosen(first, chosen()));
        assert!(
            app.workspace_path.is_empty() && paths(&app).is_empty(),
            "the late reply adds nothing"
        );
        assert_eq!(app.project_folder.open_request(), Some(second));
        let _ = app.update(Message::FolderChosen(second, chosen()));
        assert_eq!(app.workspace_path, folder.path().to_string_lossy());
        assert!(
            paths(&app).is_empty(),
            "the second request only filled the field"
        );

        // The same holds for a profile that was left and selected again.
        app.workspace_path.clear();
        let first = open(&mut app, true);
        let library = app.library.take();
        let _ = app.update(Message::FocusCommands);
        app.library = library;
        let _ = app.update(Message::FolderChosen(first, chosen()));
        assert!(app.workspace_path.is_empty() && paths(&app).is_empty());
    });
}

#[test]
fn the_palette_refuses_a_remote_machine_without_leaving_the_chat() {
    isolated_ui_test(|| {
        let (mut app, _boot) = Mercury::new();
        app.workspace_path = "typed/by/hand".into();
        let screen = app.screen;
        app.connections.config.mode = connections::Mode::Remote;

        let _ = app.palette_command(commands::Command::OpenFolder);

        assert!(
            app.screen == screen,
            "the refusal leaves the current screen"
        );
        assert_eq!(app.workspace_path, "typed/by/hand");
        assert!(app.project_folder.open_request().is_none());
        assert_eq!(
            app.banner.take().map(|banner| (banner.text, banner.error)),
            Some((UNAVAILABLE.into(), true))
        );

        app.connections.config.mode = connections::Mode::Local;
        let _ = app.palette_command(commands::Command::OpenFolder);
        assert!(app.screen == Screen::Workspaces && app.project_folder.open_request().is_some());
    });
}

#[test]
fn a_remote_machine_is_told_local_folders_are_unavailable() {
    isolated_ui_test(|| {
        let (mut app, _boot) = Mercury::new();
        let folder = tempfile::tempdir().unwrap();
        for mode in [
            connections::Mode::Remote,
            connections::Mode::Cloud,
            connections::Mode::Ssh,
        ] {
            app.connections.config.mode = mode;
            for add in [false, true] {
                let _ = app.browse_project_folder(add);
                assert!(
                    app.project_folder.open_request().is_none(),
                    "no local picker for {mode:?}"
                );
                assert_eq!(
                    app.banner.take().map(|banner| (banner.text, banner.error)),
                    Some((UNAVAILABLE.into(), true))
                );
            }
            // The same folder path typed by hand never reaches this computer's library.
            app.workspace_path = folder.path().to_string_lossy().into_owned();
            let _ = app.update(Message::AddWorkspace);
            assert_eq!(
                app.banner.take().map(|banner| banner.text).as_deref(),
                Some(UNAVAILABLE)
            );
            assert_eq!(app.workspace_path, folder.path().to_string_lossy());
            assert!(paths(&app).is_empty());
        }
        app.connections.config.mode = connections::Mode::Local;
        let _ = app.update(Message::AddWorkspace);
        assert_eq!(paths(&app), [folder.path().canonicalize().unwrap()]);
        assert!(app.banner.is_none());
    });
}

#[test]
fn only_the_first_desktop_process_owns_a_recovery_record() {
    assert!(owns_recovery(true, false));
    assert!(
        !owns_recovery(true, true),
        "a secondary window is not the owner"
    );
    assert!(
        !owns_recovery(false, false),
        "a handoff client is not the owner"
    );
    assert!(!owns_recovery(false, true));
}

#[test]
fn the_recovery_records_belong_to_the_first_desktop_process_only() {
    isolated_ui_test(|| {
        let (mut app, _boot) = Mercury::new();
        let root = app.library.as_ref().unwrap().root().to_owned();
        HANDOFF_PRIMARY.store(false, std::sync::atomic::Ordering::Relaxed);
        assert_eq!(app.recovery_root(), None, "a handoff client owns nothing");
        HANDOFF_PRIMARY.store(true, std::sync::atomic::Ordering::Relaxed);
        assert_eq!(app.recovery_root(), Some(root.clone()));
        app.start_recovery();
        assert_eq!(app.recovery, None, "a fresh profile has no notice");
        assert!(
            recovery::begin(&root).is_some(),
            "the primary launch recorded itself"
        );
        recovery::noticed(&root);
        app.finish_recovery();
        app.secondary = true;
        assert_eq!(app.recovery_root(), None, "a secondary window owns nothing");
        app.secondary = false;
        recovery::begin(&root);
        app.finish_recovery();
        assert_eq!(
            recovery::begin(&root),
            None,
            "a deliberate exit clears the running record"
        );
        recovery::noticed(&root);
        recovery::finished(&root);
        HANDOFF_PRIMARY.store(false, std::sync::atomic::Ordering::Relaxed);
    });
}

#[test]
fn a_recovery_notice_is_shown_once_the_main_window_is_usable() {
    isolated_ui_test(|| {
        let (mut app, _boot) = Mercury::new();
        let root = app.library.as_ref().unwrap().root().to_owned();
        let _ = recovery::begin(&root);
        app.recovery = recovery::begin(&root);
        assert!(app.recovery.is_some(), "an abandoned run leaves a notice");
        let main = app
            .webview
            .window
            .expect("startup reserves the main window");

        app.main_window_ready = false;
        app.recovery = recovery::begin(&root);
        let _ = app.update(Message::WindowId(Some(iced::window::Id::unique())));
        assert!(
            app.recovery_notice.is_none(),
            "no notice before the window is ready"
        );
        assert!(
            app.recovery.is_some(),
            "the notice waits for the main window"
        );

        app.main_window_ready = false;
        app.recovery = None;
        let _ = app.update(Message::WindowId(Some(main)));
        assert!(
            app.recovery_notice.is_none(),
            "a ready window with no notice shows nothing"
        );

        app.main_window_ready = false;
        app.recovery = recovery::begin(&root);
        let _ = app.update(Message::WindowId(Some(main)));
        let notice = app
            .recovery_notice
            .clone()
            .expect("the usable window shows the one notice");
        assert!(notice.contains(&root.display().to_string()), "{notice}");
        assert!(
            !notice.contains("restored"),
            "no restoration claim before Restore finishes"
        );
        assert!(
            !root.join("desktop-recovery.json").exists(),
            "the shown notice is consumed"
        );

        let _ = app.update(Message::WindowId(Some(main)));
        assert!(
            app.recovery_notice.is_some(),
            "a later window event shows nothing new"
        );
        let _ = app.update(Message::DismissRecovery);
        assert!(app.recovery_notice.is_none(), "the notice can be dismissed");
        recovery::finished(&root);
        assert_eq!(recovery::begin(&root), None, "a clean exit starts normally");
        recovery::finished(&root);
    });
}

#[test]
fn a_settings_launch_shows_the_recovery_notice_and_keeps_a_startup_error() {
    isolated_ui_test(|| {
        let (mut app, _boot) = Mercury::new();
        let root = app.library.as_ref().unwrap().root().to_owned();
        let _ = recovery::begin(&root);
        app.recovery = recovery::begin(&root);
        assert!(app.recovery.is_some(), "an abandoned run leaves a notice");
        app.screen = Screen::Provider;
        app.settings_view = settings::View::Gateways;
        app.banner = Some(Banner {
            text: "startup failed".into(),
            error: true,
            undo: None,
        });
        let main = app
            .webview
            .window
            .expect("startup reserves the main window");
        app.main_window_ready = false;
        let _ = app.update(Message::WindowId(Some(main)));
        assert_eq!(
            app.banner
                .as_ref()
                .map(|banner| (banner.text.as_str(), banner.error)),
            Some(("startup failed", true)),
            "the recovery notice does not replace the startup error"
        );
        let notice = app
            .recovery_notice
            .clone()
            .expect("the notice shows while a settings page is open");
        let texts = interaction_tests::element_texts(app.view());
        assert!(
            texts.iter().any(|text| text.contains(&notice)),
            "the settings page draws the notice"
        );
        assert!(
            texts
                .iter()
                .any(|text| text == "Backend unavailable" || text == "Backend ready"),
            "the status bar stays under the notice: {texts:?}"
        );
        recovery::finished(&root);
    });
}

#[test]
fn the_recovery_messages_keep_their_debug_names() {
    assert_eq!(format!("{:?}", Message::DismissRecovery), "Dismiss");
    assert_eq!(format!("{:?}", Message::Dismiss), "Dismiss");
}

#[test]
fn dismissing_one_notice_leaves_the_other() {
    isolated_ui_test(|| {
        let (mut app, _boot) = Mercury::new();
        app.banner = Some(Banner {
            text: "startup failed".into(),
            error: true,
            undo: None,
        });
        app.recovery_notice = Some("recovered".into());
        let _ = app.update(Message::DismissRecovery);
        assert!(app.recovery_notice.is_none());
        assert_eq!(
            app.banner.as_ref().map(|banner| banner.text.as_str()),
            Some("startup failed")
        );
        app.recovery_notice = Some("recovered".into());
        let _ = app.update(Message::Dismiss);
        assert!(app.banner.is_none());
        assert_eq!(app.recovery_notice.as_deref(), Some("recovered"));
    });
}

#[test]
fn quitting_clears_the_running_record() {
    isolated_ui_test(|| {
        let (mut app, _boot) = Mercury::new();
        let root = app.library.as_ref().unwrap().root().to_owned();
        HANDOFF_PRIMARY.store(true, std::sync::atomic::Ordering::Relaxed);
        recovery::begin(&root);
        let _ = app.update(Message::Close);
        assert_eq!(
            recovery::begin(&root),
            None,
            "quitting is a deliberate exit"
        );
        recovery::noticed(&root);
        recovery::finished(&root);
        HANDOFF_PRIMARY.store(false, std::sync::atomic::Ordering::Relaxed);
    });
}
