use super::*;

#[test]
fn connections_opens_webhooks_from_the_default_shell() {
    fn click(app: &mut Mercury, label: &str) {
        let messages = click_label(app.view(), label);
        assert!(
            !messages.is_empty(),
            "control did not respond to a click: {label}"
        );
        for message in messages {
            let _ = app.update(message);
        }
    }

    isolated_ui_test(|| {
        let (mut app, _boot) = Mercury::new();
        assert!(app.artwork.is_some(), "use the default portal shell");
        let _ = app.update(Message::Onboarding(onboarding::Action::Close));
        app.library
            .as_ref()
            .unwrap()
            .create_webhook(mercury_library::webhooks::Webhook {
                name: "deployment-events".into(),
                description: "Build notifications".into(),
                deliver_only: true,
                ..Default::default()
            })
            .unwrap();
        assert_eq!(app.screen, Screen::Chat);
        // The Connections rail button displays the organization icon.
        click(&mut app, "\u{ea7e}");
        assert_eq!(app.screen, Screen::Messaging);
        click(&mut app, "Webhooks");
        assert_eq!(app.screen, Screen::Webhooks);
        let shown = texts(&app);
        assert!(
            shown.iter().any(|label| label == "deployment-events"),
            "navigation loads saved subscriptions"
        );
        assert!(
            shown.iter().any(|label| label == "Generic V2"),
            "subscriptions display their signature scheme"
        );
        let original_secret = app.library.as_ref().unwrap().webhooks().unwrap()[0]
            .secret
            .clone();
        click(&mut app, "Edit signature");
        click(&mut app, "GitLab");
        let edited = app
            .library
            .as_ref()
            .unwrap()
            .webhooks()
            .unwrap()
            .pop()
            .unwrap();
        assert_eq!(
            edited.signature,
            mercury_library::webhooks::SignatureScheme::Gitlab
        );
        assert_eq!(
            edited.secret, original_secret,
            "editing keeps the existing sender secret"
        );
        click(&mut app, "Rotate secret");
        let rotated_secret = app.library.as_ref().unwrap().webhooks().unwrap()[0]
            .secret
            .clone();
        assert_ne!(
            rotated_secret, original_secret,
            "rotating replaces the saved secret"
        );
        assert!(
            texts(&app).iter().any(|label| label == &rotated_secret),
            "the new secret is shown once"
        );
        click(&mut app, "Done");
        click(&mut app, "New webhook");
        assert!(
            texts(&app).iter().any(|label| label == "Log only"),
            "the creation form is reachable"
        );
        click(&mut app, "GitHub");
        for action in [
            webhooks::Action::Name("gh-events".into()),
            webhooks::Action::Description("Build completed".into()),
            webhooks::Action::Prompt("Review the latest report.".into()),
            webhooks::Action::Events("push, workflow_run".into()),
            webhooks::Action::Skills("reports, checks".into()),
            webhooks::Action::DeliverOnly(true),
        ] {
            let _ = app.update(Message::Webhook(action));
        }
        click(&mut app, "Create");
        let hooks = app.library.as_ref().unwrap().webhooks().unwrap();
        let saved = hooks.iter().find(|hook| hook.name == "gh-events").unwrap();
        assert_eq!(
            saved.signature,
            mercury_library::webhooks::SignatureScheme::Github
        );
        assert_eq!(saved.description, "Build completed");
        assert_eq!(saved.prompt, "Review the latest report.");
        assert_eq!(saved.events, ["push", "workflow_run"]);
        assert_eq!(saved.skills, ["reports", "checks"]);
        assert!(saved.deliver_only);
        click(&mut app, "Messaging");
        assert_eq!(
            app.screen,
            Screen::Messaging,
            "the tabs also return to messaging"
        );
    });
}

#[test]
fn portal_tabs_show_the_context_menu_for_the_current_target() {
    isolated_ui_test(|| {
        let (mut app, _boot) = Mercury::new();
        app.artwork = Some(shell_art::Artwork::Ascend);
        let _ = app.update(Message::Onboarding(onboarding::Action::Close));
        app.tabs.entries = ["First", "Second", "Third"]
            .into_iter()
            .map(|name| tabs::Tab {
                id: name.into(),
                title: name.into(),
                draft: false,
            })
            .collect();
        let _ = app.update(Message::Tab(tabs::Action::Menu("Second".into())));
        let _ = app.update(Message::Tab(tabs::Action::PortalMenuMeasured(
            "First".into(),
            Some(0.0),
        )));
        assert!(app.tabs.portal_menu_offset.is_none());
        let _ = app.update(Message::Tab(tabs::Action::PortalMenuMeasured(
            "Second".into(),
            Some(96.0),
        )));
        let visible = texts(&app);
        assert!(visible.iter().any(|label| label == "Close others"));
        assert!(visible.iter().any(|label| label == "Close to the right"));
        let _ = app.update(Message::Tab(tabs::Action::Dismiss));
        assert!(!texts(&app).iter().any(|label| label == "Close others"));
    });
}

#[test]
fn an_agents_settings_tab_trades_the_agent_list_for_its_menu_and_draws_each_section_in_place() {
    isolated_ui_test(|| {
        let (mut app, _boot) = Mercury::new();
        app.artwork = Some(shell_art::Artwork::Ascend);
        let _ = app.update(Message::Onboarding(onboarding::Action::Close));
        let _ = app.update(Message::Navigate(Screen::Profiles));
        let _ = app.update(Message::Profile(profiles::Action::Select(
            profiles::current_name(),
        )));
        assert!(
            !texts(&app).iter().any(|t| t == "Back to agents"),
            "the overview keeps the agent list"
        );
        let _ = app.update(Message::Profile(profiles::Action::Settings(Some(
            profiles::Section::General,
        ))));
        let shown = texts(&app);
        assert!(
            shown.iter().any(|t| t == "Back to agents")
                && shown.iter().any(|t| t == "RUNTIME")
                && shown.iter().any(|t| t == "Limits"),
            "{shown:?}"
        );
        let _ = app.update(Message::Profile(profiles::Action::Settings(Some(
            profiles::Section::Instructions,
        ))));
        assert!(texts(&app).iter().any(|t| t == "SOUL.md"));
        let _ = app.update(Message::Profile(profiles::Action::Settings(Some(
            profiles::Section::Safety,
        ))));
        assert!(
            texts(&app)
                .iter()
                .any(|t| t == "Timeouts, allowlists and recovery")
        );
        let _ = app.update(Message::Profile(profiles::Action::Settings(Some(
            profiles::Section::Skills,
        ))));
        let _ = app.update(Message::Profile(profiles::Action::Elsewhere(
            profiles::Section::Skills,
        )));
        assert_eq!(
            app.screen,
            Screen::Tools,
            "a section with its own page opens it"
        );
        let _ = app.update(Message::Navigate(Screen::Profiles));
        let _ = app.update(Message::Profile(profiles::Action::Settings(None)));
        assert!(
            !texts(&app).iter().any(|t| t == "Back to agents"),
            "Back to agents returns the list"
        );
    });
}

#[test]
fn the_capabilities_page_draws_in_place_of_the_chat() {
    isolated_ui_test(|| {
        let (mut app, _boot) = Mercury::new();
        let _ = app.update(Message::Onboarding(onboarding::Action::Close));
        let titles = |app: &Mercury| texts(app).iter().filter(|t| *t == "Capabilities").count();
        let in_chat = titles(&app);
        let _ = app.update(Message::Navigate(Screen::Tools));
        assert_eq!(
            titles(&app),
            in_chat + 1,
            "the page adds its own Capabilities title"
        );
    });
}

/// The check-in is the welcome screen's card: it must not cover a chat the user opened, while the
/// tray's explicit reopen still shows it wherever the user is.
#[test]
fn the_check_in_waits_for_the_welcome_screen_instead_of_covering_an_opened_chat() {
    isolated_ui_test(|| {
        let (mut app, _boot) = Mercury::new();
        app.artwork = Some(shell_art::Artwork::Ascend);
        let _ = app.update(Message::Onboarding(onboarding::Action::Close));
        starter::note_finished(&mut app, "a");
        starter::note_finished(&mut app, "b");
        assert!(starter::check_in_due(&app));
        let due = |app: &Mercury| {
            texts(app)
                .iter()
                .any(|text| text == "How’s Mercury going so far?")
        };
        assert!(due(&app), "the welcome screen carries the check-in");

        let root = app.library.as_ref().unwrap().root().to_owned();
        let summary = remote::remote_summary(
            &root,
            "fixture",
            &json!({"id":"empty-chat","title":"Empty chat"}),
        )
        .unwrap();
        app.current = Some(summary);
        app.screen = Screen::Chat;
        app.fresh_draft = false;
        assert!(
            !due(&app),
            "an opened chat is not the welcome screen: {due}",
            due = due(&app)
        );

        app.starter.check_in_reopened = true;
        assert!(
            due(&app),
            "the tray's reopen shows the check-in where the user is"
        );

        app.starter.check_in_reopened = false;
        app.fresh_draft = true;
        assert!(due(&app), "a new draft is the welcome screen again");
    });
}

#[test]
fn a_newcomers_starter_ideas_leave_after_two_finished_chats_or_a_hide_and_show_ideas_brings_them_back()
 {
    isolated_ui_test(|| {
        let (mut app, _boot) = Mercury::new();
        app.artwork = Some(shell_art::Artwork::Ascend);
        let _ = app.update(Message::Onboarding(onboarding::Action::Close));
        assert_eq!(starter::moment(&app), Some(starter::Moment::First));
        assert_eq!(starter::ideas(&app), Some(starter::Ideas::Shown));
        assert!(
            texts(&app).iter().any(|t| t == "Welcome to Mercury")
                && texts(&app)
                    .iter()
                    .any(|t| t == "Send me a morning briefing")
        );
        starter::note_finished(&mut app, "a");
        starter::note_finished(&mut app, "a");
        assert_eq!(
            (starter::moment(&app), starter::ideas(&app)),
            (Some(starter::Moment::Back), Some(starter::Ideas::Shown)),
            "the same chat counts once"
        );
        starter::note_finished(&mut app, "b");
        assert_eq!(starter::ideas(&app), Some(starter::Ideas::Retired));
        assert!(
            starter::check_in_due(&app)
                && texts(&app)
                    .iter()
                    .any(|t| t == "How’s Mercury going so far?"),
            "two finished chats bring the check-in"
        );
        let _ = app.update(Message::Starter(starter::Action::CheckInDismiss));
        assert!(
            !starter::check_in_due(&app) && starter::check_in_reopenable(&app),
            "a dismissed check-in waits in the tray"
        );
        let _ = app.update(Message::Tray(tray::Action::Run(tray::Item::CheckIn)));
        assert!(starter::check_in_due(&app));
        let _ = app.update(Message::Starter(starter::Action::CheckInAnswer));
        app.starter = starter::State::load();
        assert!(
            !starter::check_in_due(&app) && !starter::check_in_reopenable(&app),
            "an answer retires it for good"
        );
        let _ = app.update(Message::Starter(starter::Action::Show));
        app.starter = starter::State::load();
        assert_eq!(
            starter::ideas(&app),
            Some(starter::Ideas::Shown),
            "Show ideas is kept"
        );
        let _ = app.update(Message::Starter(starter::Action::Hide));
        assert_eq!(starter::ideas(&app), Some(starter::Ideas::Retired));
        assert!(texts(&app).iter().any(|t| t == "Show ideas"));
    });
}

#[test]
fn someone_with_chats_from_before_meets_the_rename_splash_and_is_not_a_newcomer() {
    isolated_ui_test(|| {
        let (mut app, _boot) = Mercury::new();
        app.artwork = Some(shell_art::Artwork::Ascend);
        let root = app.library.as_ref().unwrap().root().to_owned();
        app.onboarding = onboarding::State::load(&root, true);
        assert!(app.onboarding.open && texts(&app).iter().any(|t| t == "Mercury got a new look"));
        let _ = app.update(Message::Onboarding(onboarding::Action::Go(Screen::Cron)));
        assert!(
            !app.onboarding.open && app.screen == Screen::Cron,
            "a row goes to its new home"
        );
        app.onboarding = onboarding::State::load(&root, false);
        assert!(
            !app.onboarding.open && app.onboarding.kind == onboarding::Kind::Rename,
            "the rename is remembered"
        );
        assert!(
            !onboarding::newcomer(&app) && starter::ideas(&app).is_none(),
            "no starter ideas for someone from before"
        );
    });
}

#[test]
fn another_agents_settings_are_edited_in_place_and_saved_to_its_own_folder() {
    isolated_ui_test(|| {
        let (mut app, _boot) = Mercury::new();
        app.artwork = Some(shell_art::Artwork::Ascend);
        let _ = app.update(Message::Onboarding(onboarding::Action::Close));
        let _ = app.update(Message::Navigate(Screen::Profiles));
        let _ = app.update(Message::Profile(profiles::Action::New));
        let _ = app.update(Message::Profile(profiles::Action::NewName("work".into())));
        let _ = app.update(Message::Profile(profiles::Action::Create));
        let own = app.library.as_ref().unwrap().root().to_owned();
        let before = mercury_engine::settings::ProfileSettings::load(&own)
            .unwrap()
            .redact_secrets;
        let _ = app.update(Message::Profile(profiles::Action::Settings(Some(
            profiles::Section::Safety,
        ))));
        assert!(
            profiles::owner_active(&app)
                && !texts(&app)
                    .iter()
                    .any(|t| t.contains("changed in its own window")),
            "{:?}",
            texts(&app)
        );
        let _ = app.update(Message::ProfileSetting(profile_settings::Action::Set(
            "redact_secrets",
            (!before).to_string(),
            settings::View::Safety,
        )));
        let work = app
            .library
            .as_ref()
            .unwrap()
            .registry()
            .unwrap()
            .root()
            .join("profiles/work");
        assert_eq!(
            mercury_engine::settings::ProfileSettings::load(&work)
                .unwrap()
                .redact_secrets,
            !before,
            "saved to work's folder"
        );
        assert_eq!(
            mercury_engine::settings::ProfileSettings::load(&own)
                .unwrap()
                .redact_secrets,
            before,
            "this window's agent is untouched"
        );
        assert_eq!(
            app.library.as_ref().unwrap().root(),
            own,
            "the window keeps its own library"
        );
    });
}

#[test]
fn the_lifecycle_actions_leave_an_unfinished_deletion_its_one_recovery() {
    use profiles::Lifecycle;
    let all = Lifecycle {
        export: true,
        rename: true,
        delete: true,
    };
    let none = Lifecycle {
        export: false,
        rename: false,
        delete: false,
    };
    let finish = Lifecycle {
        export: false,
        rename: false,
        delete: true,
    };
    let export_only = Lifecycle {
        export: true,
        rename: false,
        delete: false,
    };
    assert_eq!(
        profiles::lifecycle(&stated("default", true, false, false)),
        none,
        "the default profile manages nothing from here"
    );
    assert_eq!(
        profiles::lifecycle(&stated("work", false, false, false)),
        all,
        "a named profile exports, renames and deletes"
    );
    assert_eq!(
        profiles::lifecycle(&stated("helper", false, true, false)),
        export_only,
        "bots are renamed and deleted from the Bots page"
    );
    assert_eq!(
        profiles::lifecycle(&stated("work", false, false, true)),
        finish,
        "an unfinished deletion offers only the finish, never export or rename of what remains"
    );
    assert_eq!(
        profiles::lifecycle(&stated("helper", false, true, true)),
        finish,
        "a bot profile's leftovers still offer the finish"
    );
    assert_eq!(
        profiles::damaged_red(),
        iced::Color::from_rgb8(0xd1, 0x43, 0x43),
        "the warning is drawn in the danger red"
    );
    // The agents page header draws these icons; their labels are tooltips, so the plan is asserted.
    let labels = |profile: &mercury_library::profiles::Profile| {
        profiles::stage_actions(profile)
            .into_iter()
            .map(|(_, label, _)| label)
            .collect::<Vec<_>>()
    };
    assert_eq!(
        labels(&stated("work", false, false, false)),
        ["Export", "Rename", "Delete"],
        "a named profile draws all three icons"
    );
    assert_eq!(
        labels(&stated("work", false, false, true)),
        ["Finish delete"],
        "an unfinished deletion draws only the finish icon"
    );
    assert_eq!(
        labels(&stated("helper", false, true, false)),
        ["Export"],
        "a bot's rename and delete belong to the Bots page"
    );
    assert_eq!(
        labels(&stated("helper", false, true, true)),
        ["Finish delete"],
        "a bot profile's leftovers still draw the finish icon"
    );
    assert!(
        labels(&stated("default", true, false, false)).is_empty(),
        "the default profile draws no lifecycle icon"
    );
}

#[test]
fn the_classic_shell_offers_the_finish_action_for_an_unfinished_deletion() {
    isolated_ui_test(|| {
        let (mut app, _boot) = Mercury::new();
        // No artwork: the classic profile page draws (ui.rs `Screen::Profiles`), not the agents page.
        app.artwork = None;
        let _ = app.update(Message::Onboarding(onboarding::Action::Close));
        let _ = app.update(Message::Navigate(Screen::Profiles));
        for step in [
            profiles::Action::New,
            profiles::Action::NewName("work".into()),
            profiles::Action::Create,
        ] {
            let _ = app.update(Message::Profile(step));
        }
        let _ = app.update(Message::Profile(profiles::Action::Select("work".into())));
        let normal = texts(&app);
        assert!(
            normal.iter().any(|t| t == "Export…")
                && normal.iter().any(|t| t == "Rename…")
                && normal.iter().any(|t| t == "Delete…"),
            "{normal:?}"
        );
        assert!(
            !normal.iter().any(|t| t == "Finish delete…"),
            "a normal profile offers no finish: {normal:?}"
        );
        assert!(
            normal.iter().any(|t| t == "Switch to work"),
            "another complete profile offers switching to it: {normal:?}"
        );
        let registry = app
            .library
            .as_ref()
            .unwrap()
            .registry()
            .unwrap()
            .root()
            .to_owned();
        std::fs::write(registry.join("profile-delete-work"), b"incomplete\n").unwrap();
        let _ = app.update(Message::Profile(profiles::Action::Refresh));
        let _ = app.update(Message::Profile(profiles::Action::Select("work".into())));
        let shown = texts(&app);
        assert!(
            shown.iter().any(|t| t == "Delete incomplete"),
            "the classic shell marks the profile: {shown:?}"
        );
        assert!(
            shown.iter().any(|t| t == "Finish delete…"),
            "the classic shell keeps the retry action: {shown:?}"
        );
        assert!(
            !shown
                .iter()
                .any(|t| t == "Export…" || t == "Rename…" || t == "Delete…"),
            "export, rename and the ordinary delete are not offered over the leftovers: {shown:?}"
        );
        assert!(
            !shown.iter().any(|t| t.starts_with("Switch to ")),
            "no switching into the remnants: {shown:?}"
        );
        // The retry runs from the same row: its confirm step asks to finish, and it clears the record.
        let _ = app.update(Message::Profile(profiles::Action::Delete));
        let confirm = texts(&app);
        assert!(
            confirm
                .iter()
                .any(|t| t.contains("Finish deleting work and everything left in it?")),
            "{confirm:?}"
        );
        let _ = app.update(Message::Profile(profiles::Action::ConfirmDelete));
        assert!(
            !registry.join("profiles/work").exists()
                && !registry.join("profile-delete-work").exists(),
            "the finish removes the leftovers and their record"
        );
        // The default profile has no lifecycle actions in the classic shell either.
        let _ = app.update(Message::Profile(profiles::Action::Select("default".into())));
        let default = texts(&app);
        assert!(
            !default.iter().any(|t| t == "Export…"
                || t == "Rename…"
                || t == "Delete…"
                || t == "Finish delete…"),
            "{default:?}"
        );
    });
}

#[test]
fn a_profile_whose_deletion_did_not_finish_is_marked_and_finished_from_the_list() {
    isolated_ui_test(|| {
        let (mut app, _boot) = Mercury::new();
        app.artwork = Some(shell_art::Artwork::Ascend);
        let _ = app.update(Message::Onboarding(onboarding::Action::Close));
        let _ = app.update(Message::Navigate(Screen::Profiles));
        for step in [
            profiles::Action::New,
            profiles::Action::NewName("work".into()),
            profiles::Action::Create,
        ] {
            let _ = app.update(Message::Profile(step));
        }
        let _ = app.update(Message::Profile(profiles::Action::Select("work".into())));
        assert!(
            !texts(&app).iter().any(|t| t.contains("Delete incomplete")),
            "a normal profile carries no incomplete mark: {:?}",
            texts(&app)
        );
        assert!(
            texts(&app).iter().any(|t| t == "Open in its window"),
            "the stage is showing the new profile: {:?}",
            texts(&app)
        );
        let named = |delete_incomplete: bool| mercury_library::profiles::Profile {
            name: "work".into(),
            path: std::path::PathBuf::new(),
            is_default: false,
            is_bot: false,
            delete_incomplete,
            model: String::new(),
            skill_count: 0,
            sessions: 0,
        };
        assert_eq!(
            profiles::delete_copy(&named(false)),
            (
                "Delete work and everything in it?".to_string(),
                "Delete",
                "Delete\u{2026}"
            )
        );
        assert_eq!(
            profiles::delete_copy(&named(true)),
            (
                "Finish deleting work and everything left in it?".to_string(),
                "Finish delete",
                "Finish delete\u{2026}"
            )
        );
        // A normal profile's Manage card carries all three lifecycle buttons.
        let _ = app.update(Message::Profile(profiles::Action::Settings(Some(
            profiles::Section::General,
        ))));
        let normal = texts(&app);
        assert!(
            normal.iter().any(|t| t == "Export")
                && normal.iter().any(|t| t == "Rename")
                && normal.iter().any(|t| t == "Delete"),
            "a normal profile manages all three: {normal:?}"
        );
        assert!(
            !normal.iter().any(|t| t == "Finish delete"),
            "a normal profile offers no finish: {normal:?}"
        );
        // A complete bot manages its export here; renaming and deleting it belong to the Bots page.
        app.library
            .as_ref()
            .unwrap()
            .registry()
            .unwrap()
            .create_bot("Helper", "", "", "")
            .unwrap();
        let _ = app.update(Message::Profile(profiles::Action::Refresh));
        let _ = app.update(Message::Profile(profiles::Action::Select("helper".into())));
        let _ = app.update(Message::Profile(profiles::Action::Settings(Some(
            profiles::Section::General,
        ))));
        let bot = texts(&app);
        assert!(
            bot.iter().any(|t| t == "Export"),
            "a bot still exports: {bot:?}"
        );
        assert!(
            !bot.iter()
                .any(|t| t == "Rename" || t == "Delete" || t == "Finish delete"),
            "a bot is renamed and deleted from the Bots page: {bot:?}"
        );
        let _ = app.update(Message::Profile(profiles::Action::Settings(None)));
        let _ = app.update(Message::Profile(profiles::Action::Select("work".into())));
        let registry = app
            .library
            .as_ref()
            .unwrap()
            .registry()
            .unwrap()
            .root()
            .to_owned();
        std::fs::write(registry.join("profile-delete-work"), b"incomplete\n").unwrap();
        let _ = app.update(Message::Profile(profiles::Action::Refresh));
        let _ = app.update(Message::Profile(profiles::Action::Select("work".into())));
        let shown = texts(&app);
        assert!(
            shown.iter().any(|t| t.contains("Delete incomplete")),
            "the list marks the profile: {shown:?}"
        );
        assert!(
            shown.iter().any(|t| t.contains("did not finish")),
            "the stage names the unfinished deletion: {shown:?}"
        );
        assert!(
            shown.iter().any(|t| t.contains("Finish delete")),
            "the finish operation is offered: {shown:?}"
        );
        assert!(
            !shown.iter().any(|t| t == "Export" || t == "Rename"),
            "export and rename are not offered over the leftovers: {shown:?}"
        );
        // The same decision drives the settings page's Manage card, not just the stage's header row.
        let _ = app.update(Message::Profile(profiles::Action::Settings(Some(
            profiles::Section::General,
        ))));
        let manage = texts(&app);
        assert!(
            manage.iter().any(|t| t == "Finish delete"),
            "the Manage card offers the finish: {manage:?}"
        );
        assert!(
            !manage
                .iter()
                .any(|t| t == "Export" || t == "Rename" || t == "Delete"),
            "and no export, rename or ordinary delete: {manage:?}"
        );
        let _ = app.update(Message::Profile(profiles::Action::Settings(None)));
        let _ = app.update(Message::Profile(profiles::Action::Delete));
        let _ = app.update(Message::Profile(profiles::Action::ConfirmDelete));
        assert!(
            !texts(&app).iter().any(|t| t == "work"),
            "finishing the deletion removes the profile from the list: {:?}",
            texts(&app)
        );
        assert!(!registry.join("profiles/work").exists());
    });
}

#[test]
fn a_profile_whose_deletion_finished_removing_but_not_recording_is_listed_until_finished() {
    isolated_ui_test(|| {
        let (mut app, _boot) = Mercury::new();
        app.artwork = Some(shell_art::Artwork::Ascend);
        let _ = app.update(Message::Onboarding(onboarding::Action::Close));
        let _ = app.update(Message::Navigate(Screen::Profiles));
        for step in [
            profiles::Action::New,
            profiles::Action::NewName("work".into()),
            profiles::Action::Create,
        ] {
            let _ = app.update(Message::Profile(step));
        }
        let registry = app
            .library
            .as_ref()
            .unwrap()
            .registry()
            .unwrap()
            .root()
            .to_owned();
        std::fs::write(registry.join("profile-delete-work"), b"incomplete\n").unwrap();
        std::fs::remove_dir_all(registry.join("profiles/work")).unwrap();
        let _ = app.update(Message::Profile(profiles::Action::Refresh));
        let _ = app.update(Message::Profile(profiles::Action::Select("work".into())));
        let shown = texts(&app);
        assert!(
            shown.iter().any(|t| t.contains("Delete incomplete")),
            "the directory-less profile is still listed and marked: {shown:?}"
        );
        assert!(
            shown.iter().any(|t| t.contains("did not finish")),
            "the stage offers recovery: {shown:?}"
        );
        let _ = app.update(Message::Profile(profiles::Action::Delete));
        let _ = app.update(Message::Profile(profiles::Action::ConfirmDelete));
        assert!(
            !registry.join("profile-delete-work").exists(),
            "finishing clears the pending record"
        );
        assert!(
            !texts(&app).iter().any(|t| t == "work"),
            "the finished profile leaves the list: {:?}",
            texts(&app)
        );
    });
}

#[test]
fn a_message_typed_before_portal_sign_in_is_held_not_lost_and_sign_up_starts_the_sign_in() {
    isolated_ui_test(|| {
        let (mut app, _boot) = Mercury::new();
        app.artwork = Some(shell_art::Artwork::Ascend);
        let _ = app.update(Message::Onboarding(onboarding::Action::Close));
        app.config = app.portal_config();
        app.portal_connected = false;
        app.free_tier.status = None;
        assert!(starter::sign_up_required(&app));
        app.composer
            .perform(iced::widget::text_editor::Action::Edit(
                iced::widget::text_editor::Edit::Paste(std::sync::Arc::new("Plan my week".into())),
            ));
        let _ = app.update(Message::Send);
        assert_eq!(app.starter.held.as_deref(), Some("Plan my week"));
        assert!(app.composer.text().trim().is_empty());
        let shown = texts(&app);
        assert!(
            shown.iter().any(|t| t == "I can do that") && shown.iter().any(|t| t == "Plan my week"),
            "{shown:?}"
        );
        assert!(
            !shown.iter().any(|t| t == "Send me a morning briefing"),
            "the held message replaces the landing"
        );
        let _ = app.update(Message::Starter(starter::Action::SignUp));
        assert!(
            app.return_to_composer,
            "after sign in the chat comes back and the message is sent"
        );
    });
}

#[test]
fn usage_stats_are_asked_from_the_tray_shared_only_on_a_yes_and_switched_off_in_settings() {
    isolated_ui_test(|| {
        let (mut app, _boot) = Mercury::new();
        app.artwork = Some(shell_art::Artwork::Ascend);
        let _ = app.update(Message::Onboarding(onboarding::Action::Close));
        assert!(
            !app.usage_stats.sharing() && app.usage_stats.unanswered(),
            "nothing is shared until asked"
        );
        let _ = app.update(Message::Tray(tray::Action::Toggle));
        assert!(texts(&app).iter().any(|t| t == "Share usage stats?"));
        let _ = app.update(Message::Tray(tray::Action::Run(tray::Item::UsageStats)));
        assert!(app.usage_stats.dialog && texts(&app).iter().any(|t| t == "Help improve Mercury"));
        let _ = app.update(Message::UsageStats(usage_stats::Action::Close));
        assert!(
            !app.usage_stats.dialog && app.usage_stats.unanswered(),
            "Not now leaves it unanswered"
        );
        let _ = app.update(Message::UsageStats(usage_stats::Action::Answer(
            usage_stats::Answer::Shared,
        )));
        app.usage_stats = usage_stats::State::load();
        assert!(
            app.usage_stats.sharing() && !app.usage_stats.unanswered(),
            "the yes is kept"
        );
        let _ = app.update(Message::UsageStats(usage_stats::Action::Toggle(false)));
        assert!(!app.usage_stats.sharing(), "Settings turns it off");
    });
}

#[test]
fn the_make_it_yours_choices_are_saved_when_their_swatch_is_picked() {
    isolated_ui_test(|| {
        let (mut app, _boot) = Mercury::new();
        let root = app.library.as_ref().unwrap().root().to_owned();
        let _ = app.update(Message::PortalAccent(shell_art::Accent::Green));
        assert_eq!(
            shell_art::load_choices(&root).accent,
            "green",
            "the accent choice is written"
        );
        assert_eq!(
            shell_art::accent(),
            shell_art::Accent::Green,
            "and applies at once"
        );
        let _ = app.update(Message::PortalBackground(shell_art::Ground::Plum));
        assert_eq!(
            shell_art::load_choices(&root).background,
            "plum",
            "the background choice is written"
        );
        assert_eq!(shell_art::chosen_ground(), shell_art::Ground::Plum);
        let _ = app.update(Message::PortalArtwork(shell_art::Artwork::Forest));
        assert_eq!(
            shell_art::load_choices(&root).artwork.as_deref(),
            Some("forest"),
            "the artwork choice is written"
        );
        assert_eq!(
            app.artwork,
            Some(shell_art::Artwork::Forest),
            "and the window paints it"
        );
    });
}

#[test]
fn the_portal_library_counts_its_kinds_and_steps_through_an_open_image_by_keyboard() {
    fn press(app: &mut Mercury, named: keyboard::key::Named) {
        let key = keyboard::Key::Named(named);
        let _ = app.dispatch_keyboard(
            keyboard::Event::KeyPressed {
                key: key.clone(),
                modified_key: key,
                physical_key: keyboard::key::Physical::Unidentified(
                    keyboard::key::NativeCode::Unidentified,
                ),
                location: keyboard::Location::Standard,
                modifiers: keyboard::Modifiers::empty(),
                text: None,
                repeat: false,
            },
            iced::event::Status::Ignored,
        );
    }
    let page = |app: &mut Mercury, message: artifacts::PortalMsg| {
        let _ = app.update(Message::Artifacts(artifacts::Message::Portal(message)));
        app.artifacts.portal_settle();
    };
    isolated_ui_test(|| {
        let (mut app, _boot) = Mercury::new();
        app.artwork = Some(shell_art::Artwork::Ascend);
        let _ = app.update(Message::Onboarding(onboarding::Action::Close));
        screens::seed_library(&app);
        app.artifacts.load_now(app.library.as_ref().unwrap());
        let _ = app.update(Message::Navigate(Screen::Artifacts));
        app.artifacts.portal_settle();
        let all = texts(&app);
        assert!(
            all.iter().any(|t| t.starts_with("// 11 ITEMS")),
            "the panel's summary: {all:?}"
        );
        // All's strips: each kind's head with its count and View all, links named from their address.
        for wanted in [
            "Images",
            "Files",
            "Links",
            "View all",
            "kyoto.travel/en",
            "itinerary.md",
            "MD",
        ] {
            assert!(all.iter().any(|t| t == wanted), "{wanted} missing: {all:?}");
        }
        page(
            &mut app,
            artifacts::PortalMsg::Tab(artifacts::Filter::Images),
        );
        assert!(texts(&app).iter().any(|t| t == "1–4 of 4 images"));
        let first = app.artifacts.first_image().unwrap();
        page(&mut app, artifacts::PortalMsg::View(first));
        assert!(
            texts(&app).iter().any(|t| t == "1 of 4"),
            "the preview takes the stage"
        );
        press(&mut app, keyboard::key::Named::ArrowRight);
        app.artifacts.portal_settle();
        assert!(
            texts(&app).iter().any(|t| t == "2 of 4"),
            "→ steps to the next image"
        );
        page(&mut app, artifacts::PortalMsg::Enlarge);
        press(&mut app, keyboard::key::Named::Escape);
        assert!(
            texts(&app).iter().any(|t| t == "2 of 4"),
            "Escape closes the full-window view first"
        );
        press(&mut app, keyboard::key::Named::Escape);
        assert_eq!(
            app.screen,
            Screen::Artifacts,
            "then the preview, staying on Library"
        );
        assert!(texts(&app).iter().any(|t| t == "1–4 of 4 images"));
    });
}

#[test]
fn the_bell_lights_for_unseen_news_and_a_cleared_row_stays_cleared_until_it_has_news_again() {
    isolated_ui_test(|| {
        let (mut app, _boot) = Mercury::new();
        app.artwork = Some(shell_art::Artwork::Ascend);
        let _ = app.update(Message::Onboarding(onboarding::Action::Close));
        assert!(tray::has_news(&app), "a seen introduction is news once");
        let _ = app.update(Message::Tray(tray::Action::Toggle));
        assert!(
            app.tray.open && !tray::has_news(&app),
            "opening the tray sees it"
        );
        app.updates.update = Some(updates::Update::for_test("0.2.0-main.58"));
        assert!(tray::has_news(&app), "an update is new news");
        let _ = app.update(Message::Tray(tray::Action::Clear(tray::Item::AppUpdate)));
        assert!(!tray::has_news(&app), "a cleared row leaves the tray");
        // Kept across launches; a newer update is news again.
        app.tray = tray::State::load();
        assert!(!tray::has_news(&app));
        app.updates.update = Some(updates::Update::for_test("0.2.0-main.59"));
        assert!(tray::has_news(&app));
        let _ = app.update(Message::Tray(tray::Action::Run(tray::Item::Introduction)));
        assert!(
            !app.tray.open && app.onboarding.open,
            "Open brings the introduction back"
        );
    });
}
