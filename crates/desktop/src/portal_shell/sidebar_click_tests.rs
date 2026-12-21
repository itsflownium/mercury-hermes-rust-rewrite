use super::*;
use crate::interaction_tests::{element_texts, isolated_ui_test};

fn remote_app() -> (Mercury, remote::Route) {
    let (mut app, _boot) = Mercury::new();
    let root = app.library.as_ref().unwrap().root().to_owned();
    app.connections.config.mode = connections::Mode::Remote;
    let origin = "http://127.0.0.1:1";
    app.connections.config.url = origin.into();
    connections::save_test_token(&root, origin, "test-token").unwrap();
    app.refresh_gateway_route();
    let route = remote::Route::remote(&root, origin, "").unwrap();
    (app, route)
}

fn chat(app: &Mercury, route: &remote::Route, id: &str, title: &str) -> SessionSummary {
    let root = app.library.as_ref().unwrap().root().to_owned();
    let key = route.view_key().unwrap();
    remote::remote_summary(&root, &key, &serde_json::json!({"id": id, "title": title})).unwrap()
}

/// The row of the chat you just opened is the only way back to it: it must stay listed.
#[test]
fn opening_a_chat_from_the_list_keeps_its_row() {
    isolated_ui_test(|| {
        let (mut app, route) = remote_app();
        let a = chat(&app, &route, "chat-a", "Chat A");
        let b = chat(&app, &route, "chat-b", "Chat B");
        app.sessions = vec![b.clone(), a.clone()];
        app.open_gateway_chat(a.clone());
        let shown = element_texts(app.portal_sidebar());
        assert!(
            shown.iter().any(|text| text == "Chat A"),
            "the opened chat keeps its row: {shown:?}"
        );
        assert!(
            shown.iter().any(|text| text == "Chat B"),
            "the other chat is untouched: {shown:?}"
        );
    });
}

/// A listing that arrives without the open chat must not take the row away: the sidebar is the
/// only way back to the chat the window shows.
#[test]
fn a_folded_pinned_section_opens_for_a_search() {
    isolated_ui_test(|| {
        use crate::interaction_tests::element_texts;
        let (mut app, route) = remote_app();
        let mut pinned = chat(&app, &route, "chat-pinned", "Pinned chat");
        pinned.pinned = true;
        app.sessions = vec![pinned];
        app.pinned_collapsed = true;
        app.screen = Screen::Chat;

        let shown = element_texts(app.portal_sidebar());
        assert!(
            !shown.iter().any(|text| text == "Pinned chat"),
            "a folded section hides its chats: {shown:?}"
        );

        app.search = "pinned".into();
        let shown = element_texts(app.portal_sidebar());
        assert!(
            shown.iter().any(|text| text == "Pinned chat"),
            "a search opens the section: {shown:?}"
        );
    });
}

#[test]
fn the_agents_menu_lists_the_host_profiles_only_when_it_is_open_and_has_them() {
    isolated_ui_test(|| {
        use crate::interaction_tests::element_texts;
        let (mut app, _boot) = remote_app();
        app.connections.config.mode = connections::Mode::Cloud;
        app.connections.stock_profiles = vec![crate::remote::StockProfile {
            name: "worker".into(),
            model: None,
        }];
        app.agents_menu = true;
        app.screen = Screen::Chat;
        let shown = element_texts(app.portal_sidebar());
        assert!(
            shown.iter().any(|text| text == "worker"),
            "the menu lists the host's agent: {shown:?}"
        );

        app.connections.stock_profiles.clear();
        let shown = element_texts(app.portal_sidebar());
        assert!(
            !shown.iter().any(|text| text == "worker"),
            "no profiles, no entries: {shown:?}"
        );
    });
}

#[test]
fn only_the_agent_the_sidebar_is_on_is_marked() {
    assert!(is_selected_agent("worker", "worker"));
    assert!(
        !is_selected_agent("worker", "default"),
        "the agent not in use has no marker"
    );
    assert!(!is_selected_agent("default", "worker"));
}

#[test]
fn the_agents_control_switches_a_host_that_serves_agents_and_manages_a_local_one() {
    // A stock host's profiles are this sidebar's agents, so the control switches agent - but
    // only when the host serves at least one.
    assert!(matches!(
        agents_control(true, 1),
        Some(Message::ToggleAgentsMenu)
    ));
    assert!(
        matches!(agents_control(true, 0), None),
        "a host with no agents has nothing to switch"
    );
    assert!(
        matches!(
            agents_control(false, 0),
            Some(Message::Navigate(Screen::Profiles))
        ),
        "a local app manages its own agents"
    );
}

#[test]
fn the_open_chat_is_drawn_once_and_only_where_the_list_would_show_it() {
    isolated_ui_test(|| {
        use crate::interaction_tests::element_texts;
        let (mut app, route) = remote_app();
        let a = chat(&app, &route, "chat-a", "Chat A");
        app.sessions = vec![a.clone()];
        app.open_gateway_chat(a.clone());
        app.screen = Screen::Chat;
        let rows = element_texts(app.portal_sidebar())
            .into_iter()
            .filter(|text| text == "Chat A")
            .count();
        assert_eq!(rows, 1, "a listed open chat is drawn once, not twice");

        // A listing that omits the open chat is the case the fallback exists for; a search that
        // is not empty still decides what the sidebar lists.
        app.sessions = vec![];
        app.search = "nothing matches this".into();
        let shown = element_texts(app.portal_sidebar());
        assert!(
            !shown.iter().any(|text| text == "Chat A"),
            "a search decides the list: {shown:?}"
        );

        app.search = String::new();
        let shown = element_texts(app.portal_sidebar());
        assert!(
            shown.iter().any(|text| text == "Chat A"),
            "the open chat is drawn when the search clears: {shown:?}"
        );

        app.archive_filter = ArchiveFilter::Archived;
        let shown = element_texts(app.portal_sidebar());
        assert!(
            !shown.iter().any(|text| text == "Chat A"),
            "the archived view keeps an unarchived chat out: {shown:?}"
        );
    });
}

#[test]
fn a_fresh_local_draft_is_not_drawn_when_the_listing_omits_it() {
    isolated_ui_test(|| {
        let (mut app, _boot) = crate::Mercury::new();
        let draft = app
            .library
            .as_ref()
            .unwrap()
            .create_session(None, Some("Draft row"))
            .unwrap();
        app.open_gateway_chat(draft);
        app.fresh_draft = true;
        app.sessions = vec![];
        app.screen = Screen::Chat;
        let shown = element_texts(app.portal_sidebar());
        assert!(
            !shown.iter().any(|text| text == "Draft row"),
            "an unsent local draft keeps its row hidden: {shown:?}"
        );
    });
}

#[test]
fn the_open_chat_is_listed_even_when_the_listing_omits_it() {
    isolated_ui_test(|| {
        let (mut app, route) = remote_app();
        let a = chat(&app, &route, "chat-a", "Chat A");
        let b = chat(&app, &route, "chat-b", "Chat B");
        app.open_gateway_chat(a.clone());
        app.sessions = vec![b.clone()];
        app.screen = Screen::Chat;
        let shown = element_texts(app.portal_sidebar());
        assert!(
            shown.iter().any(|text| text == "Chat A"),
            "the open chat keeps its row: {shown:?}"
        );
        assert!(
            shown.iter().any(|text| text == "Chat B"),
            "the listed one stays too: {shown:?}"
        );
    });
}

/// Clicking another chat in the list is the same path: the click target keeps its row.
#[test]
fn clicking_another_chat_keeps_both_rows() {
    isolated_ui_test(|| {
        let (mut app, route) = remote_app();
        let a = chat(&app, &route, "chat-a", "Chat A");
        let b = chat(&app, &route, "chat-b", "Chat B");
        app.sessions = vec![b.clone(), a.clone()];
        app.open_gateway_chat(a.clone());
        let _ = app.update(Message::SelectChat(b.id.clone()));
        let shown = element_texts(app.portal_sidebar());
        assert!(
            shown.iter().any(|text| text == "Chat B"),
            "the clicked chat keeps its row: {shown:?}"
        );
        assert!(
            shown.iter().any(|text| text == "Chat A"),
            "the previous one comes back too: {shown:?}"
        );
    });
}
