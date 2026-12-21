use super::*;
use crate::interaction_tests::{element_texts, isolated_ui_test};
use serde_json::json;

fn inventory(status: &str) -> serde_json::Value {
    json!({"selected":"plugin:journal","providers":[
        {"id":"notes","label":"Notes","status":"available"},
        {"id":"plugin:journal","label":"Journal","status":status,
         "reason":(status=="unavailable").then_some("Journal is disabled")}
    ]})
}

fn complete(app: &mut Mercury, root: &Path, result: Result<serde_json::Value, String>) {
    let request = app.profile_settings.memory_save.unwrap().0;
    let _ = update(
        app,
        Action::MemoryProviderSet(root.to_owned(), request, result),
    );
}

#[test]
fn provider_saves_follow_their_owner_when_switching_pages() {
    use crate::profiles::{self, Action as Profile, Section};
    use std::sync::Arc;
    isolated_ui_test(|| {
        let (mut app, _) = Mercury::new();
        let library = app.library.as_ref().unwrap().clone();
        let agent = library
            .registry()
            .unwrap()
            .create_profile("writer")
            .unwrap();
        app.screen = crate::Screen::Profiles;
        let _ = app.update(Message::Profile(Profile::Select(profiles::current_name())));
        app.chat.connection = None;
        let _ = app.update(Message::Profile(Profile::Settings(Some(Section::Memory))));
        assert!(app.profile_settings.inventory_request.is_some());
        let chat = app
            .chat
            .connection()
            .expect("the current agent uses the chat gateway");
        let other = library
            .registry()
            .unwrap()
            .create_profile("reader")
            .unwrap();
        let pick = || Message::ProfileSetting(Action::SetMemoryProviderId("plugin:journal".into()));
        let _ = app.update(pick());
        let main = app.profile_settings.memory_save.unwrap().0;
        let _ = app.update(Message::Profile(Profile::Select(agent.name.clone())));
        let memory = || Message::Profile(Profile::Settings(Some(Section::Memory)));
        let _ = app.update(memory());
        assert!(
            profiles::owner_settings(&app)
                .unwrap()
                .inventory_request
                .is_some()
        );
        assert!(
            Arc::ptr_eq(&chat, &app.chat.connection().unwrap()),
            "listing another agent's providers must keep the chat connection"
        );
        let _ = app.update(pick());
        assert!(
            Arc::ptr_eq(&chat, &app.chat.connection().unwrap()),
            "saving another agent's provider must keep the chat connection"
        );
        let first = profiles::owner_settings(&app)
            .unwrap()
            .memory_save
            .unwrap()
            .0;
        let _ = app.update(Message::ProfileSetting(Action::MemoryProviderSet(
            library.root().to_owned(),
            main,
            Ok(inventory("available")),
        )));
        assert!(app.profile_settings.memory_save.is_none());
        let _ = app.update(Message::Profile(Profile::Select(other.name.clone())));
        let _ = app.update(memory());
        assert!(
            profiles::owner_settings(&app)
                .unwrap()
                .memory_save
                .is_none()
        );
        // A late reply for an older request must leave the hidden writer's save pending.
        let _ = app.update(Message::ProfileSetting(Action::MemoryProviderSet(
            agent.path.clone(),
            main,
            Ok(inventory("available")),
        )));
        let _ = app.update(pick());
        let reader = profiles::owner_settings(&app)
            .unwrap()
            .memory_save
            .unwrap()
            .0;
        let _ = app.update(Message::Profile(Profile::Select(agent.name)));
        let _ = app.update(memory());
        // The matching reply clears the hidden reader's save without settling the writer's.
        let _ = app.update(Message::ProfileSetting(Action::MemoryProviderSet(
            other.path,
            reader,
            Ok(inventory("available")),
        )));
        assert_eq!(
            profiles::owner_settings(&app)
                .unwrap()
                .memory_save
                .unwrap()
                .0,
            first
        );
        let _ = app.update(Message::Profile(Profile::Settings(None)));
        let _ = app.update(Message::ProfileSetting(Action::MemoryProviderSet(
            agent.path.clone(),
            first,
            Ok(inventory("available")),
        )));
        let _ = app.update(memory());
        assert!(
            profiles::owner_settings(&app)
                .unwrap()
                .memory_save
                .is_none()
        );
        let _ = app.update(Message::ProfileSetting(Action::SetMemoryProviderId(
            "notes".into(),
        )));
        let next = profiles::owner_settings(&app)
            .unwrap()
            .memory_save
            .unwrap()
            .0;
        assert_ne!(next, first);
        let _ = app.update(Message::ProfileSetting(Action::MemoryProviderSet(
            agent.path,
            next,
            Ok(json!({"selected":"notes"})),
        )));
        assert!(
            profiles::owner_settings(&app)
                .unwrap()
                .memory_save
                .is_none()
        );
        assert_eq!(
            profiles::owner_settings(&app)
                .unwrap()
                .saved
                .memory_provider,
            MemoryProvider::Notes
        );
        assert_eq!(
            app.profile_settings.saved.memory_provider.as_id(),
            "plugin:journal"
        );
        let _ = app.update(Message::Profile(Profile::Select(other.name)));
        let _ = app.update(memory());
        assert!(
            profiles::owner_settings(&app)
                .unwrap()
                .memory_save
                .is_none()
        );
    });
}

#[test]
fn pending_save_disables_the_picker_and_ignores_late_replies() {
    isolated_ui_test(|| {
        let (mut app, _) = Mercury::new();
        let root = app.library.as_ref().unwrap().root().to_owned();
        let _ = update(
            &mut app,
            Action::SetMemoryProviderId("plugin:journal".into()),
        );
        let first = app.profile_settings.memory_save.unwrap().0;
        let _ = update(&mut app, Action::SetMemoryProviderId("notes".into()));
        assert_eq!(app.profile_settings.memory_save.unwrap().0, first);
        let (options, selected) = app.profile_settings.memory_choices(false);
        let labels = element_texts(app.profile_settings.memory_selector(options, selected));
        assert!(labels.iter().any(|label| label == tr("Saving…")));
        complete(&mut app, &root, Ok(inventory("available")));
        assert!(app.profile_settings.memory_save.is_none());
        let _ = update(&mut app, Action::SetMemoryProviderId("notes".into()));
        assert_ne!(app.profile_settings.memory_save.unwrap().0, first);
        let mut notes = inventory("available");
        notes["selected"] = json!("notes");
        complete(&mut app, &root, Ok(notes));
        let _ = update(
            &mut app,
            Action::MemoryProviderSet(root, first, Err("late".into())),
        );
        assert_eq!(
            app.profile_settings.saved.memory_provider,
            MemoryProvider::Notes
        );
        assert_eq!(
            app.profile_settings.feedback,
            Some(Ok(tr("Memory provider saved.").into()))
        );
    });
}

fn reopen(app: &mut Mercury, root: &Path, status: &str) {
    let request = uuid::Uuid::new_v4();
    app.profile_settings.inventory_request = Some(request);
    let _ = update(
        app,
        Action::MemoryProvidersLoaded(root.to_owned(), request, Ok(inventory(status))),
    );
}

#[test]
fn reopening_retains_the_provider_and_replaces_its_status() {
    isolated_ui_test(|| {
        let (mut app, _) = Mercury::new();
        let root = app.library.as_ref().unwrap().root().to_owned();
        let earlier = uuid::Uuid::new_v4();
        app.profile_settings.inventory_request = Some(earlier);
        let _ = update(
            &mut app,
            Action::SetMemoryProviderId("plugin:journal".into()),
        );
        complete(&mut app, &root, Ok(inventory("available")));
        assert!(app.profile_settings.inventory_request.is_none());
        let _ = update(
            &mut app,
            Action::MemoryProvidersLoaded(root.clone(), earlier, Ok(json!({"selected":"notes"}))),
        );
        assert_eq!(
            app.profile_settings.saved.memory_provider.as_id(),
            "plugin:journal"
        );

        for status in ["available", "unavailable", "available"] {
            reopen(&mut app, &root, status);
            let (_, selected) = app.profile_settings.memory_choices(false);
            let choice = selected.unwrap();
            assert_eq!(choice.id, "plugin:journal");
            let missing = status == "unavailable";
            assert_eq!(
                choice.label,
                if missing {
                    "Journal (unavailable)"
                } else {
                    "Journal"
                }
            );
            let labels = element_texts(view(&app, View::Memory));
            assert_eq!(labels.iter().any(|s| s == "Journal is disabled"), missing);
            assert_eq!(
                labels
                    .iter()
                    .any(|s| s == "The selected memory provider is unavailable."),
                missing
            );
            assert_eq!(
                labels
                    .iter()
                    .any(|s| s == "Use the selected installed Python memory provider."),
                !missing
            );
        }
    });
}

#[test]
fn reopening_during_a_save_refreshes_after_both_completion_orders() {
    isolated_ui_test(|| {
        for read_first in [false, true] {
            let (mut app, _) = Mercury::new();
            let root = app.library.as_ref().unwrap().root().to_owned();
            let _ = update(
                &mut app,
                Action::SetMemoryProviderId("plugin:journal".into()),
            );
            let _ = load_memory_providers(&mut app);
            let request = app.profile_settings.inventory_request.unwrap();
            let old =
                Action::MemoryProvidersLoaded(root.clone(), request, Ok(inventory("available")));
            if read_first {
                let _ = update(&mut app, old.clone());
            }
            complete(&mut app, &root, Ok(inventory("available")));
            let refresh = app.profile_settings.inventory_request.unwrap();
            assert_ne!(refresh, request);
            let _ = update(
                &mut app,
                Action::MemoryProvidersLoaded(root, refresh, Ok(inventory("unavailable"))),
            );
            if !read_first {
                let _ = update(&mut app, old);
            }
            assert_eq!(
                app.profile_settings.memory_choices(false).1.unwrap().label,
                "Journal (unavailable)"
            );
        }
    });
}

#[test]
fn refused_selection_keeps_the_pending_inventory() {
    isolated_ui_test(|| {
        let (mut app, _) = Mercury::new();
        let root = app.library.as_ref().unwrap().root().to_owned();
        let _ = load_memory_providers(&mut app);
        let read = app.profile_settings.inventory_request.unwrap();
        let _ = update(
            &mut app,
            Action::SetMemoryProviderId("plugin:journal".into()),
        );
        complete(&mut app, &root, Err("disabled".into()));
        let _ = update(
            &mut app,
            Action::MemoryProvidersLoaded(root, read, Ok(inventory("unavailable"))),
        );
        assert_eq!(
            app.profile_settings.memory_choices(false).1.unwrap().label,
            "Journal (unavailable)"
        );
    });
}

#[test]
fn the_picker_keeps_one_saved_choice_even_without_an_inventory_entry() {
    let mut state = State::default();
    state.saved.memory_provider = MemoryProvider::Notes;
    for stock in [false, true] {
        let (options, selected) = state.memory_choices(stock);
        assert_eq!(selected.unwrap().id, MemoryProvider::Notes.as_id());
        assert_eq!(
            options
                .iter()
                .any(|p| p.id == MemoryProvider::Reliquary.as_id()),
            stock
        );
        assert_eq!(options.len(), if stock { 5 } else { 4 });
    }
    state.saved.memory_provider = MemoryProvider::Reliquary;
    let (options, selected) = state.memory_choices(false);
    assert_eq!(options.len(), 5);
    assert_eq!(selected.unwrap().id, MemoryProvider::Reliquary.as_id());
    state.receive_inventory(Ok(json!({"providers":[{"id":"notes"}]})), false);
    let (options, selected) = state.memory_choices(false);
    assert_eq!(options.len(), 2);
    assert_eq!(options[0].label, "notes");
    assert_eq!(selected.unwrap().id, MemoryProvider::Reliquary.as_id());
}

#[test]
fn only_the_latest_inventory_for_this_profile_can_change_the_picker() {
    isolated_ui_test(|| {
        let (mut app, _) = Mercury::new();
        let root = app.library.as_ref().unwrap().root().to_owned();
        let _ = load_memory_providers(&mut app);
        let old = app.profile_settings.inventory_request.unwrap();
        let _ = load_memory_providers(&mut app);
        let current = app.profile_settings.inventory_request.unwrap();
        assert_ne!(old, current);
        for (path, id) in [(root.clone(), old), (root.join("other"), current)] {
            let _ = update(
                &mut app,
                Action::MemoryProvidersLoaded(path, id, Ok(inventory("available"))),
            );
            assert_eq!(app.profile_settings.inventory_request, Some(current));
        }
        let _ = update(
            &mut app,
            Action::SetMemoryProviderId("plugin:journal".into()),
        );
        complete(&mut app, &root.join("other"), Ok(inventory("available")));
        assert_eq!(app.profile_settings.inventory_request, Some(current));
        let _ = update(
            &mut app,
            Action::MemoryProvidersLoaded(root.clone(), current, Err("offline".into())),
        );
        assert!(app.profile_settings.inventory_request.is_none());
        assert_eq!(app.profile_settings.feedback, Some(Err("offline".into())));
        complete(&mut app, &root, Ok(inventory("available")));
        assert_eq!(
            app.profile_settings.feedback,
            Some(Ok(tr("Memory provider saved.").into()))
        );
        assert_eq!(app.profile_settings.memory_choices(false).0.len(), 2);
    });
}

#[test]
fn automatic_explains_the_current_build() {
    isolated_ui_test(|| {
        let (mut app, _) = Mercury::new();
        app.profile_settings.saved.memory_provider = MemoryProvider::Auto;
        let labels = element_texts(view(&app, View::Memory));
        let expected = if cfg!(feature = "reliquary") {
            "Use Reliquary if this profile is already enrolled. Otherwise use its Markdown notes."
        } else {
            "Use this profile’s Markdown notes."
        };
        assert!(labels.iter().any(|s| s == expected), "{labels:?}");
    });
}
