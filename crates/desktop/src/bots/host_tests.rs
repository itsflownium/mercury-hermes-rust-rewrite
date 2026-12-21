use super::group_catalog::HOST_PAGE;
use super::*;
const PROTOCOL: &str = "hermes-gateway-v1";

fn row(id: &str, name: &str, profile: &str, profile_id: &str) -> RemoteGroup {
    RemoteGroup {
        id: id.into(),
        name: name.into(),
        members: vec![],
        profile: Some(profile.into()),
        profile_id: Some(profile_id.into()),
    }
}
fn names(rows: &[RemoteGroup]) -> Vec<String> {
    rows.iter()
        .map(|row| {
            format!(
                "{}@{}({})",
                row.name,
                row.profile.as_deref().unwrap_or("-"),
                row.id
            )
        })
        .collect()
}
fn route(profile: Option<&str>, stock: bool) -> super::super::remote::Route {
    super::super::remote::Route::Remote {
        profile: profile.map(str::to_owned),
        origin: "http://127.0.0.1:1".into(),
        stock_base: stock.then(|| "http://127.0.0.1:1".to_owned()),
        token: "fixture".into(),
        binding: "fixture".into(),
        tls_ca: None,
        tls_pin: None,
    }
}

#[test]
fn host_pages_report_the_rows_the_next_offset_and_the_unread_profiles() {
    let page = serde_json::from_value::<HostPage>(json!({"groups":[{"id":"g1","name":"Alpha","profile":"default","profile_id":"p1","members":[]}],
        "next_offset":1,"unread_profiles":["worker"]})).unwrap();
    assert_eq!(page.groups.len(), 1);
    assert_eq!(page.next_offset, Some(1));
    assert_eq!(page.unread_profiles, ["worker"]);
    let empty = serde_json::from_value::<HostPage>(json!({"groups":[]})).unwrap();
    assert_eq!(empty.next_offset, None);
    assert!(empty.unread_profiles.is_empty());
}

#[test]
fn a_full_host_page_is_valid_but_one_extra_group_is_not() {
    let mut page = HostPage::default();
    page.groups = (0..HOST_PAGE)
        .map(|i| row(&i.to_string(), "Team", "alpha", "p1"))
        .collect();
    assert_eq!(next_page(&mut page, 0, &[]), Ok(None));
    page.groups.push(row("extra", "Team", "alpha", "p1"));
    assert!(next_page(&mut page, 0, &[]).is_err());
}

#[test]
fn paging_requires_complete_contiguous_groups_and_stable_profile_coverage() {
    assert!(serde_json::from_value::<HostPage>(json!({})).is_err());
    assert_eq!(next_page(&mut HostPage::default(), 0, &[]), Ok(None));
    assert!(next_page(&mut HostPage::default(), 1, &[]).is_err());
    let mut page = HostPage {
        groups: vec![row("g1", "Team", "alpha", "p1")],
        unread_profiles: vec!["gamma".into(), "beta".into(), "beta".into()],
        next_offset: Some(1),
    };
    assert_eq!(next_page(&mut page, 0, &[]), Ok(Some(1)));
    let unread = page.unread_profiles.clone();
    assert_eq!(unread, ["beta", "gamma"]);
    for next in [0, 1, 3] {
        page.next_offset = Some(next);
        assert!(next_page(&mut page, 1, &unread).is_err());
    }
    page.next_offset = None;
    assert_eq!(next_page(&mut page, 1, &unread), Ok(None));
    assert!(next_page(&mut page, 1, &[]).is_err());
    page.unread_profiles.clear();
    assert!(next_page(&mut page, 1, &unread).is_err());
    page.unread_profiles.push("alpha".into());
    assert!(next_page(&mut page, 0, &[]).is_err());
}

#[test]
fn an_incomplete_group_listing_preserves_the_previous_roster_until_refresh() {
    crate::interaction_tests::isolated_ui_test(|| {
        let (mut app, _) = Mercury::new();
        let _ = remote_app(&mut app);
        let key = app.chat.route_key().unwrap();
        let epoch = app.run_id;
        let revision = app.bots.remote_revision;
        let reply = |result| Action::RemoteGroupsLoaded(key.clone(), epoch, revision, result);
        let rows = vec![
            row("g1", "Team", "alpha", "p1"),
            row("g1", "Team", "beta", "p2"),
        ];
        let _ = update_remote(
            &mut app,
            reply(Ok(GroupListing::Host {
                rows,
                unread: vec![],
            })),
        );
        let mut stalled = HostPage {
            next_offset: Some(1),
            ..Default::default()
        };
        let error = next_page(&mut stalled, 1, &[]).unwrap_err();
        let _ = update_remote(&mut app, reply(Err(error)));
        assert!(app.bots.error.is_some());
        assert_eq!(
            names(&app.bots.remote_groups),
            ["Team@alpha(g1)", "Team@beta(g1)"]
        );
        let _ = update_remote(
            &mut app,
            reply(Ok(GroupListing::Host {
                rows: vec![],
                unread: vec!["beta".into()],
            })),
        );
        assert_eq!(names(&app.bots.remote_groups), ["Team@beta(g1)"]);
        let _ = update_remote(
            &mut app,
            reply(Ok(GroupListing::Host {
                rows: vec![],
                unread: vec![],
            })),
        );
        assert!(app.bots.remote_groups.is_empty());
    });
}

#[test]
fn only_a_refusal_falls_back_to_the_profile_list() {
    for reason in [
        Some("method_not_found"),
        Some("unsupported_method"),
        Some("unsupported_control"),
        Some("permission_denied"),
    ] {
        assert!(host_listing_unavailable(reason), "{reason:?}");
    }
    for reason in [None, Some("internal_error"), Some("invalid_params")] {
        assert!(!host_listing_unavailable(reason), "{reason:?}");
    }
}

#[test]
fn a_profile_named_unread_keeps_its_last_rows_until_a_later_listing_reads_it() {
    let mut cache = Default::default();
    let first = merge_host_groups(
        &mut cache,
        vec![
            row("g1", "Team", "alpha", "p1"),
            row("g2", "Team", "beta", "p2"),
        ],
        &[],
    );
    assert_eq!(
        names(&first),
        ["Team@alpha(g1)", "Team@beta(g2)"],
        "repeated names stay two rows"
    );
    let partial = merge_host_groups(
        &mut cache,
        vec![row("g1", "Team renamed", "alpha", "p1")],
        &["beta".into()],
    );
    assert_eq!(
        names(&partial),
        ["Team@beta(g2)", "Team renamed@alpha(g1)"],
        "the unread profile keeps what was seen"
    );
    let confirmed = merge_host_groups(
        &mut cache,
        vec![row("g1", "Team renamed", "alpha", "p1")],
        &[],
    );
    assert_eq!(
        names(&confirmed),
        ["Team renamed@alpha(g1)"],
        "a readable profile that no longer lists a group drops it"
    );
}

#[test]
fn one_owning_profile_lists_a_group_once() {
    let mut cache = Default::default();
    let repeated = merge_host_groups(
        &mut cache,
        vec![
            row("g1", "Team", "alpha", "p1"),
            row("g1", "Team", "alpha", "p1"),
        ],
        &[],
    );
    assert_eq!(repeated.len(), 1);
    let shared_id = merge_host_groups(
        &mut cache,
        vec![
            row("g1", "Team", "alpha", "p1"),
            row("g1", "Team", "beta", "p2"),
        ],
        &[],
    );
    assert_eq!(
        shared_id.len(),
        2,
        "the same id on two profiles is two rooms"
    );
}

#[test]
fn a_group_from_another_profile_names_it_so_repeated_names_stay_apart() {
    assert_eq!(
        group_label(&row("g1", "Team", "worker", "p1"), Some("worker")),
        "Team"
    );
    assert_eq!(
        group_label(&row("g2", "Team", "studio", "p2"), Some("worker")),
        "Team \u{00b7} studio"
    );
    assert_eq!(
        group_label(&row("g3", "Team", "default", "p3"), Some("worker")),
        "Team \u{00b7} default"
    );
    assert_eq!(
        group_label(&row("g4", "Team", "default", "p4"), None),
        "Team"
    );
    assert!(same_profile(
        &row("g1", "Team", "worker", "p1"),
        Some("worker")
    ));
    assert!(!same_profile(
        &row("g2", "Team", "studio", "p2"),
        Some("worker")
    ));
    let unowned = RemoteGroup {
        profile: None,
        profile_id: None,
        ..row("g5", "Team", "", "")
    };
    assert!(
        !same_profile(&unowned, Some("worker")),
        "an unowned row is withheld on a named route"
    );
    assert!(
        same_profile(&unowned, None),
        "a window that serves no named profile still reads it"
    );
}

#[test]
fn the_roster_note_names_only_the_profiles_it_could_not_read() {
    assert_eq!(unread_note(&[]), None);
    assert_eq!(
        unread_note(&["worker".into(), "studio".into()]).unwrap(),
        "Showing the last known groups for: worker, studio"
    );
}

fn remote_app_on(app: &mut Mercury, profile: Option<&str>, stock: bool) -> String {
    let route = route(profile, stock);
    let key = route.view_key().unwrap();
    let root = app.library.as_ref().unwrap().root().to_owned();
    app.chat.connection = Some(super::super::remote::Connection::new(
        root,
        route,
        app.config.clone(),
    ));
    app.run_id = 7;
    app.bots.remote_revision = 3;
    app.bots.remote_key = key.clone();
    key
}
fn remote_app(app: &mut Mercury) -> String {
    remote_app_on(app, None, false)
}
fn group_row(id: &str, name: &str, profile: Option<&str>) -> RemoteGroup {
    RemoteGroup {
        id: id.into(),
        name: name.into(),
        members: vec![],
        profile: profile.map(str::to_owned),
        profile_id: None,
    }
}

#[test]
fn a_roster_reply_lands_only_for_its_connection_generation_and_revision() {
    crate::interaction_tests::isolated_ui_test(|| {
        let (mut app, _boot) = Mercury::new();
        let key = remote_app(&mut app);
        let listing = || {
            Ok(GroupListing::Host {
                rows: vec![row("g1", "Team", "alpha", "p1")],
                unread: vec![],
            })
        };
        let bots = || Ok(json!({"bots":[{"id":"b1","name":"ada","display_name":"Ada"}]}));
        for (epoch, revision, reply, lands) in [
            (7, 3, key.clone(), true),
            (8, 3, key.clone(), false),
            (7, 4, key.clone(), false),
            (7, 3, "other".to_owned(), false),
        ] {
            app.bots.remote_groups.clear();
            app.bots.remote_bots.clear();
            let _ = update_remote(
                &mut app,
                Action::RemoteGroupsLoaded(reply.clone(), epoch, revision, listing()),
            );
            let _ = update_remote(
                &mut app,
                Action::RemoteLoaded(reply.clone(), epoch, revision, true, bots()),
            );
            assert_eq!(
                !app.bots.remote_groups.is_empty(),
                lands,
                "groups: epoch {epoch}, revision {revision}, reply key {reply}"
            );
            assert_eq!(
                !app.bots.remote_bots.is_empty(),
                lands,
                "bots: epoch {epoch}, revision {revision}, reply key {reply}"
            );
        }
    });
}

#[test]
fn the_remote_roster_actions_reach_their_work() {
    crate::interaction_tests::isolated_ui_test(|| {
        let (mut app, _boot) = Mercury::new();
        let _ = remote_refresh(&mut app);
        assert!(
            app.bots.error.is_some(),
            "a refresh without a gateway says so"
        );
        app.bots.error = None;
        app.running = true;
        let _ = remote_open(&mut app, "g1".into(), false, None);
        assert!(app.bots.error.is_some(), "opening during a turn is refused");
        for action in [
            Action::Open("b1".into()),
            Action::OpenGroup("g1".into(), None),
        ] {
            app.bots.error = None;
            let _ = update_remote(&mut app, action);
            assert!(
                app.bots.error.is_some(),
                "a row open during a turn is refused"
            );
        }
        app.running = false;
        app.bots.error = None;
        let _ = update_remote(&mut app, Action::RemoteRefresh);
        assert!(app.bots.error.is_some(), "the refresh arm runs");
        let _ = update_remote(&mut app, Action::NewGroup);
        assert!(app.bots.group_form.is_some(), "the new-group arm runs");
        app.bots.remote_key = "kept".into();
        app.bots.remote_unread = vec!["worker".into()];
        app.bots.clear_remote();
        assert!(
            app.bots.remote_key.is_empty()
                && app.bots.remote_unread.is_empty()
                && app.bots.group_form.is_none()
        );
    });
}

#[test]
fn a_group_from_another_profile_is_refused_without_switching_the_chat() {
    crate::interaction_tests::isolated_ui_test(|| {
        let (mut app, _boot) = Mercury::new();
        let _ = remote_app(&mut app);
        let before = app.chat.connection.clone().unwrap();
        let _ = remote_open(&mut app, "g1".into(), false, Some("worker".into()));
        assert!(app.bots.error.is_some(), "a foreign row is refused");
        assert!(
            std::sync::Arc::ptr_eq(app.chat.connection.as_ref().unwrap(), &before),
            "the open chat stays usable"
        );
        app.bots.error = None;
        let _ = remote_open(&mut app, "g1".into(), false, Some("default".into()));
        assert!(app.bots.error.is_none(), "the served profile is addressed");
    });
}

#[test]
fn a_duplicate_group_id_is_read_from_the_profile_that_owns_it() {
    crate::interaction_tests::isolated_ui_test(|| {
        let (mut app, _boot) = Mercury::new();
        let _ = remote_app(&mut app);
        let mut foreign = row("g1", "Alpha foreign", "studio", "p2");
        foreign.members = vec![RemoteMember {
            id: "b1".into(),
            display_name: "Ada".into(),
        }];
        let mut local = row("g1", "Local only", "default", "p1");
        local.members = vec![RemoteMember {
            id: "b2".into(),
            display_name: "Bo".into(),
        }];
        app.bots.remote_groups = vec![foreign, local];
        app.bots.remote_bots = vec![
            RemoteBot {
                id: "b1".into(),
                name: "ada".into(),
                display_name: "Ada".into(),
                emoji: String::new(),
                description: String::new(),
            },
            RemoteBot {
                id: "b2".into(),
                name: "bo".into(),
                display_name: "Bo".into(),
                emoji: String::new(),
                description: String::new(),
            },
        ];
        let _ = update_remote(
            &mut app,
            Action::EditGroup("g1".into(), Some("studio".into())),
        );
        assert!(
            app.bots.error.is_some() && app.bots.group_form.is_none(),
            "a foreign row is not edited"
        );
        app.bots.error = None;
        let _ = update_remote(
            &mut app,
            Action::EditGroup("g1".into(), Some("default".into())),
        );
        let form = app.bots.group_form.as_ref().unwrap();
        assert_eq!(form.0, "Local only");
        assert!(form.1.contains("b2") && form.1.len() == 1);
        assert_eq!(
            app.bots.remote_editing.as_ref().unwrap().profile.as_deref(),
            Some("default")
        );
        let audience = Some(mercury_library::RosterAudience::Group {
            group_id: "g1".into(),
        });
        let groups = app.bots.remote_groups.clone();
        assert!(
            selected_group(&groups[1], &audience, Some("default")),
            "the active profile's row is selected"
        );
        assert!(
            !selected_group(&groups[0], &audience, Some("default")),
            "the same id on another profile is not"
        );
        let shown = crate::profiles::tests::text_labels(remote_sidebar(&app));
        assert_eq!(
            shown.iter().filter(|label| *label == "Edit").count(),
            1,
            "{shown:?}"
        );
        app.bots.remote_editing = Some(GroupKey {
            id: "g1".into(),
            profile: Some("studio".into()),
        });
        app.bots.group_form = Some(("Stale".into(), Default::default()));
        app.bots.error = None;
        let _ = update_remote(&mut app, Action::SaveGroup);
        assert!(
            app.bots.error.is_some(),
            "a stale edit target is refused before writing"
        );
        app.bots.error = None;
        let _ = update_remote(
            &mut app,
            Action::DeleteGroup("g1".into(), Some("studio".into())),
        );
        assert!(
            app.bots.error.is_some() && app.bots.remote_deleting.is_none(),
            "a foreign row is not deleted"
        );
        app.bots.error = None;
        let _ = update_remote(
            &mut app,
            Action::DeleteGroup("g1".into(), Some("default".into())),
        );
        assert_eq!(
            app.bots
                .remote_deleting
                .as_ref()
                .unwrap()
                .profile
                .as_deref(),
            Some("default")
        );
        app.bots.remote_deleting = Some(GroupKey {
            id: "g1".into(),
            profile: Some("studio".into()),
        });
        app.bots.error = None;
        let _ = update_remote(&mut app, Action::ConfirmDelete);
        assert!(
            app.bots.error.is_some(),
            "a stale delete target is refused before writing"
        );
        app.bots.group_form = None;
        app.bots.remote_editing = None;
        app.bots.remote_deleting = Some(GroupKey {
            id: "g1".into(),
            profile: Some("default".into()),
        });
        app.bots.error = None;
        let labels = crate::profiles::tests::text_labels(remote_view(&app));
        assert!(
            labels.iter().any(|label| label.contains("Local only")),
            "{labels:?}"
        );
    });
}

#[test]
fn the_remote_roster_draws_each_group_with_its_profile() {
    crate::interaction_tests::isolated_ui_test(|| {
        let (mut app, _boot) = Mercury::new();
        let _ = remote_app(&mut app);
        app.bots.remote_groups = vec![
            row("g1", "Team", "default", "p1"),
            row("g2", "Team", "studio", "p2"),
        ];
        app.bots.remote_unread = vec!["studio".into()];
        let labels = crate::profiles::tests::text_labels(remote_sidebar(&app));
        assert!(labels.iter().any(|label| label == "Team"), "{labels:?}");
        assert!(
            labels.iter().any(|label| label == "Team \u{00b7} studio"),
            "{labels:?}"
        );
        assert!(
            labels
                .iter()
                .any(|label| label.contains("Showing the last known groups")),
            "{labels:?}"
        );
        assert_eq!(
            labels.iter().filter(|label| *label == "Edit").count(),
            1,
            "only the row this window owns can be edited: {labels:?}"
        );
    });
}

#[tokio::test]
async fn a_host_listing_falls_back_only_when_the_gateway_refuses_it() {
    use axum::{
        Json, Router,
        extract::{WebSocketUpgrade, ws::Message as WsMessage},
        routing::{get, post},
    };
    use std::sync::{Arc, Mutex};
    let calls = Arc::new(Mutex::new(Vec::<String>::new()));
    let scenario = Arc::new(Mutex::new("refuse"));
    let router = Router::new()
        .route("/api/auth/ws-ticket", post(|| async { Json(json!({"ticket": "fixture"})) }))
        .route("/api/ws", get({
            let calls = calls.clone();
            let scenario = scenario.clone();
            move |ws: WebSocketUpgrade| {
                let calls = calls.clone();
                let scenario = scenario.clone();
                async move {
                    ws.protocols([PROTOCOL]).on_upgrade(move |mut socket| {
                        let calls = calls.clone();
                        let scenario = scenario.clone();
                        async move {
                            while let Some(Ok(WsMessage::Text(text))) = socket.recv().await {
                                let request: Value = serde_json::from_str(&text).unwrap();
                                let method = request["method"].as_str().unwrap_or_default().to_owned();
                                calls.lock().unwrap().push(method.clone());
                                let reply = match method.as_str() {
                                    "groups.list_all" if *scenario.lock().unwrap() == "refuse" => json!({"jsonrpc":"2.0","id":request["id"],
                                        "error":{"code":4403,"message":"refused","data":{"reason":"permission_denied"}}}),
                                    "groups.list_all" if *scenario.lock().unwrap() == "broken" => json!({"jsonrpc":"2.0","id":request["id"],
                                        "error":{"code":-32603,"message":"broken","data":{"reason":"internal_error"}}}),
                                    "groups.list_all" => {
                                        let offset = request["params"]["offset"].as_u64().unwrap();
                                        let mode = *scenario.lock().unwrap();
                                        let owner = if mode == "moved" { 0 } else { offset };
                                        let next = (offset == 0 || mode == "endless").then_some(offset + 1);
                                        json!({"jsonrpc":"2.0","id":request["id"],"result":{
                                            "groups":[{"id":"same","name":"Team","profile":format!("profile{owner}"),"profile_id":format!("p{owner}")}],
                                            "next_offset":next}})
                                    }
                                    "groups.list" => json!({"jsonrpc":"2.0","id":request["id"],"result":{"groups":[{"id":"g1","name":"Team"}]}}),
                                    _ => json!({"jsonrpc":"2.0","id":request["id"],
                                        "error":{"code":-32601,"message":"missing","data":{"reason":"method_not_found"}}}),
                                };
                                if socket.send(WsMessage::Text(reply.to_string().into())).await.is_err() { break; }
                            }
                        }
                    })
                }
            }
        }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let root = tempfile::tempdir().unwrap();
    let conn = super::super::remote::Connection::new(
        root.path().to_owned(),
        super::super::remote::Route::Remote {
            profile: None,
            origin,
            stock_base: None,
            token: "fixture".into(),
            binding: "fixture".into(),
            tls_ca: None,
            tls_pin: None,
        },
        Default::default(),
    );
    match list_groups(conn.clone()).await.unwrap() {
        GroupListing::Scoped(rows) => assert_eq!(
            rows.len(),
            1,
            "a refused host listing keeps the profile list"
        ),
        GroupListing::Host { .. } => panic!("a refused host listing is not host coverage"),
    }
    for mode in ["broken", "moved", "endless"] {
        *scenario.lock().unwrap() = mode;
        assert!(
            list_groups(conn.clone()).await.is_err(),
            "{mode} must not replace cached rooms"
        );
    }
    *scenario.lock().unwrap() = "complete";
    let GroupListing::Host { rows, .. } = list_groups(conn.clone()).await.unwrap() else {
        panic!("missing host listing")
    };
    assert_eq!(names(&rows), ["Team@profile0(same)", "Team@profile1(same)"]);
    assert_eq!(
        calls
            .lock()
            .unwrap()
            .iter()
            .filter(|method| *method == "groups.list")
            .count(),
        1,
        "the fallback ran once, for the refusal only"
    );
    conn.close();
    server.abort();
}

fn scoped_listing(id: &str, name: &str) -> Result<GroupListing, String> {
    Ok(GroupListing::Scoped(vec![
        serde_json::from_value::<RemoteGroup>(json!({"id":id,"name":name})).unwrap(),
    ]))
}

/// A `groups.list` row arrives without a profile. On a named route it belongs to the
/// connection that listed it, so Edit opens that row instead of reporting it is `default`'s.
#[test]
fn a_scoped_group_on_a_named_route_is_edited_on_that_profile() {
    crate::interaction_tests::isolated_ui_test(|| {
        let (mut app, _boot) = Mercury::new();
        let key = remote_app_on(&mut app, Some("worker"), true);
        let _ = update_remote(
            &mut app,
            Action::RemoteGroupsLoaded(key, 7, 3, scoped_listing("g1", "Local")),
        );
        let listed = app
            .bots
            .remote_groups
            .first()
            .cloned()
            .expect("the scoped row is listed");
        assert_eq!(
            listed.profile.as_deref(),
            Some("worker"),
            "the listing's own connection owns the row"
        );
        let labels = crate::profiles::tests::text_labels(remote_sidebar(&app));
        assert!(labels.iter().any(|label| label == "Local"), "{labels:?}");
        assert_eq!(
            labels.iter().filter(|label| *label == "Edit").count(),
            1,
            "{labels:?}"
        );
        assert_eq!(
            labels.iter().filter(|label| *label == "Delete").count(),
            1,
            "{labels:?}"
        );
        let _ = update_remote(
            &mut app,
            Action::EditGroup("g1".into(), listed.profile.clone()),
        );
        assert!(app.bots.error.is_none(), "{:?}", app.bots.error);
        assert_eq!(
            app.bots.group_form.as_ref().map(|form| form.0.as_str()),
            Some("Local"),
            "the row's own name reaches the form"
        );
        assert_eq!(
            app.bots
                .remote_editing
                .as_ref()
                .and_then(|key| key.profile.as_deref()),
            Some("worker"),
            "the edit carries the row's owner"
        );
        let _ = update_remote(&mut app, Action::SaveGroup);
        assert!(
            app.bots.remote_busy,
            "the save is written on the row's profile"
        );
        assert!(app.bots.error.is_none(), "{:?}", app.bots.error);
    });
}

/// The same row's Delete opens its confirmation and lets the write through on its profile.
#[test]
fn a_scoped_group_on_a_named_route_is_deleted_on_that_profile() {
    crate::interaction_tests::isolated_ui_test(|| {
        let (mut app, _boot) = Mercury::new();
        let key = remote_app_on(&mut app, Some("worker"), true);
        let _ = update_remote(
            &mut app,
            Action::RemoteGroupsLoaded(key, 7, 3, scoped_listing("g1", "Local")),
        );
        let listed = app
            .bots
            .remote_groups
            .first()
            .cloned()
            .expect("the scoped row is listed");
        let _ = update_remote(
            &mut app,
            Action::DeleteGroup("g1".into(), listed.profile.clone()),
        );
        assert!(app.bots.error.is_none(), "{:?}", app.bots.error);
        assert_eq!(
            app.bots
                .remote_deleting
                .as_ref()
                .and_then(|key| key.profile.as_deref()),
            Some("worker"),
            "the confirmation carries the row's owner"
        );
        let labels = crate::profiles::tests::text_labels(remote_view(&app));
        assert!(
            labels.iter().any(|label| label == "Delete Local?"),
            "{labels:?}"
        );
        let _ = update_remote(&mut app, Action::ConfirmDelete);
        assert!(
            app.bots.remote_busy,
            "the delete is written on the row's profile"
        );
        assert!(app.bots.error.is_none(), "{:?}", app.bots.error);
    });
}

/// Moving the window to another profile leaves the row it listed no actionable path.
#[test]
fn switching_profiles_withholds_the_actions_of_the_previous_rosters_rows() {
    crate::interaction_tests::isolated_ui_test(|| {
        let (mut app, _boot) = Mercury::new();
        let _ = remote_app_on(&mut app, Some("worker"), true);
        app.bots.remote_groups = vec![group_row("g1", "Local", Some("worker"))];
        let _ = remote_app_on(&mut app, Some("studio"), true);
        let before = app.chat.connection.clone().unwrap();
        let _ = remote_open(&mut app, "g1".into(), false, Some("worker".into()));
        assert!(
            app.bots.error.is_some(),
            "a row from the previous profile is not opened"
        );
        assert!(
            std::sync::Arc::ptr_eq(app.chat.connection.as_ref().unwrap(), &before),
            "the chat the window now serves stays usable"
        );
        for stale in [
            Action::EditGroup("g1".into(), Some("worker".into())),
            Action::DeleteGroup("g1".into(), Some("worker".into())),
        ] {
            app.bots.error = None;
            let _ = update_remote(&mut app, stale);
            assert!(app.bots.error.is_some(), "a stale row offers no action");
        }
        assert!(
            app.bots.group_form.is_none() && app.bots.remote_deleting.is_none(),
            "neither form opened"
        );
        app.bots.group_form = Some(("Local".into(), Default::default()));
        app.bots.remote_editing = Some(GroupKey {
            id: "g1".into(),
            profile: Some("worker".into()),
        });
        app.bots.error = None;
        let _ = update_remote(&mut app, Action::SaveGroup);
        assert!(
            app.bots.error.is_some() && !app.bots.remote_busy,
            "a stale edit is not written"
        );
        app.bots.group_form = None;
        app.bots.remote_editing = None;
        app.bots.remote_deleting = Some(GroupKey {
            id: "g1".into(),
            profile: Some("worker".into()),
        });
        app.bots.error = None;
        let _ = update_remote(&mut app, Action::ConfirmDelete);
        assert!(
            app.bots.error.is_some() && !app.bots.remote_busy,
            "a stale delete is not written"
        );
        let labels = crate::profiles::tests::text_labels(remote_sidebar(&app));
        assert_eq!(
            labels.iter().filter(|label| *label == "Edit").count(),
            0,
            "{labels:?}"
        );
        assert_eq!(
            labels.iter().filter(|label| *label == "Delete").count(),
            0,
            "{labels:?}"
        );
    });
}

/// A row the panel listed under the previous profile keeps its own action; after the window
/// moves, that action names no profile this route serves and is refused before any request.
#[test]
fn a_retained_row_from_the_previous_profile_is_not_opened() {
    crate::interaction_tests::isolated_ui_test(|| {
        let (mut app, _boot) = Mercury::new();
        let key = remote_app_on(&mut app, None, true);
        let _ = update_remote(
            &mut app,
            Action::RemoteGroupsLoaded(key, 7, 3, scoped_listing("g1", "Team")),
        );
        let retained = app
            .bots
            .remote_groups
            .first()
            .expect("the default row is listed")
            .profile
            .clone();
        assert!(
            retained.is_none(),
            "the default route stamps no profile on its own row"
        );
        let key = remote_app_on(&mut app, Some("worker"), true);
        let _ = update_remote(
            &mut app,
            Action::RemoteGroupsLoaded(key, 7, 3, scoped_listing("g1", "Local")),
        );
        assert_eq!(
            app.bots
                .remote_groups
                .first()
                .and_then(|row| row.profile.as_deref()),
            Some("worker"),
            "worker lists its own g1"
        );
        let before = app.chat.connection.clone().unwrap();
        let serial = app.bots.remote_open;
        let _ = remote_open(&mut app, "g1".into(), false, retained);
        assert!(
            app.bots.error.is_some(),
            "the row the previous profile listed is not opened"
        );
        assert_eq!(
            app.bots.remote_open, serial,
            "a refused open does not move the serial"
        );
        assert!(
            std::sync::Arc::ptr_eq(app.chat.connection.as_ref().unwrap(), &before),
            "the chat the window serves stays usable"
        );
    });
}

/// A bot row is listed by this connection, so its open carries no profile and still proceeds.
#[test]
fn a_bot_row_opens_without_a_profile_on_a_named_route() {
    crate::interaction_tests::isolated_ui_test(|| {
        let (mut app, _boot) = Mercury::new();
        remote_app_on(&mut app, Some("worker"), true);
        let serial = app.bots.remote_open;
        let _ = update_remote(&mut app, Action::Open("b1".into()));
        assert!(app.bots.error.is_none(), "{:?}", app.bots.error);
        assert_eq!(
            app.bots.remote_open,
            serial.wrapping_add(1),
            "a bot opens on the connection that listed it"
        );
    });
}

/// A row whose owner cannot be established is withheld, never sent to `default` for it.
#[test]
fn an_unowned_row_on_a_named_route_withholds_its_actions() {
    crate::interaction_tests::isolated_ui_test(|| {
        let (mut app, _boot) = Mercury::new();
        let _ = remote_app_on(&mut app, Some("worker"), true);
        app.bots.remote_groups = vec![group_row("g1", "Local", None)];
        let labels = crate::profiles::tests::text_labels(remote_sidebar(&app));
        assert!(labels.iter().any(|label| label == "Local"), "{labels:?}");
        assert_eq!(
            labels.iter().filter(|label| *label == "Edit").count(),
            0,
            "{labels:?}"
        );
        assert_eq!(
            labels.iter().filter(|label| *label == "Delete").count(),
            0,
            "{labels:?}"
        );
        let _ = update_remote(&mut app, Action::EditGroup("g1".into(), None));
        assert!(
            app.bots.error.is_some() && app.bots.group_form.is_none(),
            "the edit names no owner to write on"
        );
        app.bots.error = None;
        let _ = update_remote(&mut app, Action::DeleteGroup("g1".into(), None));
        assert!(
            app.bots.error.is_some() && app.bots.remote_deleting.is_none(),
            "the delete names no owner to write on"
        );
        app.bots.error = None;
        let serial = app.bots.remote_open;
        let _ = update_remote(&mut app, Action::OpenGroup("g1".into(), None));
        assert!(
            app.bots.error.is_some(),
            "the open names no owner to address"
        );
        assert_eq!(
            app.bots.remote_open, serial,
            "a refused open does not move the serial"
        );
    });
}

/// The refusal names the profile the window serves and the row it cannot reach, for a row with
/// an owner and for a row listed without one.
#[test]
fn an_open_refusal_names_the_served_profile_and_the_row() {
    assert_eq!(
        open_refusal(Some("studio"), Some("worker")),
        "This window serves worker. Open studio's window to reach its group."
    );
    assert_eq!(
        open_refusal(Some("studio"), None),
        "This window serves default. Open studio's window to reach its group."
    );
    assert_eq!(
        open_refusal(None, Some("worker")),
        "This window serves worker. That group is listed without a profile, so it opens only from its own profile's window."
    );
    assert_eq!(
        open_refusal(None, None),
        "This window serves default. That group is listed without a profile, so it opens only from its own profile's window."
    );
}

/// The remote group form takes a member on check and drops it on uncheck, one press at a time.
#[test]
fn the_remote_group_form_adds_and_removes_members() {
    crate::interaction_tests::isolated_ui_test(|| {
        let (mut app, _boot) = Mercury::new();
        let _ = update_remote(&mut app, Action::GroupMember("b1".into(), true));
        assert!(
            app.bots.group_form.is_none(),
            "a press with no form open is ignored"
        );
        let _ = update_remote(&mut app, Action::NewGroup);
        for id in ["b1", "b2"] {
            let _ = update_remote(&mut app, Action::GroupMember(id.into(), true));
        }
        assert_eq!(
            app.bots.group_form.as_ref().unwrap().1.len(),
            2,
            "both checked members are added"
        );
        let _ = update_remote(&mut app, Action::GroupMember("b1".into(), false));
        let members = app.bots.group_form.as_ref().unwrap().1.clone();
        assert!(
            !members.contains("b1") && members.contains("b2"),
            "only the unchecked member is dropped: {members:?}"
        );
    });
}

/// Leaving the roster closes the form, clears the busy flag and moves the write serial, so the
/// write it left in flight can no longer land.
#[test]
fn leaving_the_remote_roster_closes_the_form_and_invalidates_the_pending_write() {
    crate::interaction_tests::isolated_ui_test(|| {
        let (mut app, _boot) = Mercury::new();
        let key = remote_app(&mut app);
        app.bots.roster = true;
        app.bots.menu = true;
        app.bots.group_form = Some(("Team".into(), Default::default()));
        app.bots.remote_editing = Some(GroupKey {
            id: "g1".into(),
            profile: None,
        });
        app.bots.remote_deleting = Some(GroupKey {
            id: "g1".into(),
            profile: None,
        });
        app.bots.remote_busy = true;
        app.bots.remote_write = 5;
        app.bots.remote_open = 3;
        app.screen = Screen::Bots;
        let _ = update_remote(&mut app, Action::Roster(false));
        assert!(!app.bots.roster && !app.bots.menu, "the roster is left");
        assert!(
            app.bots.group_form.is_none()
                && app.bots.remote_editing.is_none()
                && app.bots.remote_deleting.is_none(),
            "the form is closed"
        );
        assert!(!app.bots.remote_busy, "the busy flag is cleared");
        assert_eq!(app.screen, Screen::Chat, "the panel closes");
        assert_eq!(app.bots.remote_write, 6, "the pending write serial moves");
        assert_eq!(app.bots.remote_open, 4, "the pending open serial moves");
        assert_eq!(app.bots.remote_revision, 3, "leaving does not re-list");
        let _ = update_remote(
            &mut app,
            Action::RemoteSaved(
                key,
                7,
                5,
                false,
                "g1".into(),
                Ok(json!({"group":{"scope_id":"s1"}})),
            ),
        );
        assert_eq!(
            app.bots.remote_revision, 3,
            "the write left in flight no longer lands"
        );
        assert!(app.banner.is_none(), "and it announces nothing");
    });
}

/// Leaving the roster during a turn that is scoped to it is refused, so the form stays open.
#[test]
fn leaving_the_roster_during_a_turn_keeps_the_remote_form() {
    crate::interaction_tests::isolated_ui_test(|| {
        let (mut app, _boot) = Mercury::new();
        let _ = remote_app(&mut app);
        app.running = true;
        app.bots.roster = true;
        app.bots.group_form = Some(("Team".into(), Default::default()));
        app.chat.roster_audience = Some(mercury_library::RosterAudience::Group {
            group_id: "g1".into(),
        });
        let _ = update_remote(&mut app, Action::Roster(false));
        assert!(
            app.bots.roster && app.bots.group_form.is_some(),
            "the roster and its form stay open"
        );
        assert_eq!(
            app.banner.as_ref().map(|banner| banner.text.as_str()),
            Some("Wait for the current turn before changing scope."),
            "the refusal explains itself"
        );
        app.banner = None;
        app.bots.roster = false;
        let _ = update_remote(&mut app, Action::Roster(true));
        assert!(
            app.bots.roster,
            "entering the roster is not the change the turn forbids"
        );
        assert!(app.banner.is_none(), "and it says nothing");
    });
}

/// Cancelling closes the form, clears the busy flag and moves the write serial, so the write it
/// abandoned can no longer land.
#[test]
fn cancelling_the_remote_form_invalidates_the_pending_write() {
    crate::interaction_tests::isolated_ui_test(|| {
        let (mut app, _boot) = Mercury::new();
        let key = remote_app(&mut app);
        app.bots.group_form = Some(("Team".into(), Default::default()));
        app.bots.remote_editing = Some(GroupKey {
            id: "g1".into(),
            profile: None,
        });
        app.bots.remote_deleting = Some(GroupKey {
            id: "g1".into(),
            profile: None,
        });
        app.bots.remote_busy = true;
        app.bots.remote_write = 5;
        app.bots.error = Some("kept".into());
        app.screen = Screen::Bots;
        let _ = update_remote(&mut app, Action::Cancel);
        assert!(
            app.bots.group_form.is_none()
                && app.bots.remote_editing.is_none()
                && app.bots.remote_deleting.is_none(),
            "the form is closed"
        );
        assert!(
            !app.bots.remote_busy && app.bots.error.is_none(),
            "the busy flag and the error clear"
        );
        assert_eq!(app.screen, Screen::Chat, "the panel closes");
        assert_eq!(app.bots.remote_write, 6, "the pending write serial moves");
        let _ = update_remote(
            &mut app,
            Action::RemoteSaved(
                key,
                7,
                5,
                false,
                "g1".into(),
                Ok(json!({"group":{"scope_id":"s1"}})),
            ),
        );
        assert_eq!(
            app.bots.remote_revision, 3,
            "the abandoned write no longer lands"
        );
        assert!(app.banner.is_none(), "and it announces nothing");
    });
}

/// A landed write announces the Teams setup only for a create the gateway scoped, and closes a
/// roster only when the delete removed that roster.
#[test]
fn a_landed_roster_write_announces_only_a_created_scope() {
    crate::interaction_tests::isolated_ui_test(|| {
        let (mut app, _boot) = Mercury::new();
        let _ = remote_app(&mut app);
        let notice =
            "Group created. An administrator must register its scope and grant access in Teams.";
        let scoped = json!({"group":{"scope_id":"scope-1"}});
        let unscoped = json!({"group":{"name":"Team"}});
        let announced = |app: &Mercury| app.banner.as_ref().map(|banner| banner.text.clone());
        let _ = remote_saved(&mut app, false, "g1".into(), &scoped);
        assert_eq!(
            announced(&app),
            Some(notice.to_owned()),
            "a create with a scope announces the Teams step"
        );
        assert_eq!(
            app.bots.remote_revision, 4,
            "a landed write re-lists the roster"
        );
        for (label, deleted, editing, value) in [
            ("a create without a scope", false, false, &unscoped),
            ("an edit", false, true, &scoped),
            ("a delete", true, false, &scoped),
        ] {
            app.banner = None;
            app.bots.remote_editing = editing.then(|| GroupKey {
                id: "g1".into(),
                profile: None,
            });
            let _ = remote_saved(&mut app, deleted, "g1".into(), value);
            assert_eq!(announced(&app), None, "{label} announces nothing");
            assert!(app.bots.remote_editing.is_none(), "{label} closes the form");
        }
        app.chat.roster_audience = Some(mercury_library::RosterAudience::Group {
            group_id: "g1".into(),
        });
        let _ = remote_saved(&mut app, false, "g1".into(), &unscoped);
        assert!(
            app.chat.roster_audience.is_some(),
            "a create keeps the open roster"
        );
        let _ = remote_saved(&mut app, true, "g2".into(), &unscoped);
        assert!(
            app.chat.roster_audience.is_some(),
            "deleting another group keeps it"
        );
        let _ = remote_saved(&mut app, true, "g1".into(), &unscoped);
        assert!(
            app.chat.roster_audience.is_none(),
            "deleting the open roster closes it"
        );
    });
}

/// A roster write reply refreshes only when it names this route and the write in flight; an
/// older generation, another route or an older serial changes nothing.
#[test]
fn a_stale_roster_write_reply_refreshes_only_for_this_route_and_serial() {
    crate::interaction_tests::isolated_ui_test(|| {
        let (mut app, _boot) = Mercury::new();
        let key = remote_app(&mut app);
        app.bots.remote_write = 5;
        app.bots.remote_busy = true;
        let _ = update_remote(
            &mut app,
            Action::RemoteSaved(key.clone(), 8, 5, false, "g1".into(), Ok(json!({}))),
        );
        assert!(
            !app.bots.remote_busy,
            "the reply to the write in flight clears the busy flag"
        );
        assert_eq!(app.bots.remote_revision, 4, "and re-lists the roster");
        for (label, reply, serial) in [
            ("another route", "other".to_owned(), 5),
            ("an older serial", key.clone(), 4),
        ] {
            app.bots.remote_busy = true;
            app.bots.remote_revision = 3;
            app.bots.remote_write = 5;
            let _ = update_remote(
                &mut app,
                Action::RemoteSaved(reply, 7, serial, false, "g1".into(), Ok(json!({}))),
            );
            assert!(
                app.bots.remote_busy,
                "{label} leaves the pending write alone"
            );
            assert_eq!(app.bots.remote_revision, 3, "{label} does not re-list");
            assert_eq!(app.bots.remote_write, 5, "{label} keeps the write serial");
        }
    });
}

/// The selected local group row carries the accent at 8% alpha over the quiet button.
#[test]
fn the_selected_local_group_row_is_tinted_at_eight_percent() {
    let theme = iced::Theme::Dark;
    let selected = group_row_style(false, true, &theme, button::Status::Active);
    let Some(iced::Background::Color(tint)) = selected.background else {
        panic!("a selected row is tinted")
    };
    assert_eq!(tint.a, 0.08, "the tint is the accent at 8% alpha");
    assert_eq!(
        tint.r,
        ui::palette(false).accent.r,
        "the tint is the theme's accent"
    );
    assert!(
        group_row_style(false, false, &theme, button::Status::Active)
            .background
            .is_none(),
        "an unselected row keeps the quiet button"
    );
}

/// On a shared stock host serving two profiles with repeated group names, selecting either
/// authorized row opens its exact room in the owning profile, a refusal leaves the current chat
/// untouched, and a scoped client sees no sibling rows.
#[tokio::test]
async fn shared_host_opens_authorized_sibling_group_and_keeps_chat_on_refusal() {
    use axum::{
        Json, Router,
        extract::{WebSocketUpgrade, ws::Message as WsMessage},
        routing::{get, post},
    };
    use std::sync::{Arc, Mutex};

    let opened_calls = Arc::new(Mutex::new(Vec::<(Option<String>, String)>::new()));
    let scoped = Arc::new(Mutex::new(false));
    let router = Router::new()
        .route("/api/auth/ws-ticket", post(|| async { Json(json!({"ticket": "fixture"})) }))
        .route("/api/ws", get({
            let opened_calls = opened_calls.clone();
            let scoped = scoped.clone();
            move |ws: WebSocketUpgrade| {
                let opened_calls = opened_calls.clone();
                let scoped = scoped.clone();
                async move {
                    ws.protocols([PROTOCOL]).on_upgrade(move |mut socket| {
                        let opened_calls = opened_calls.clone();
                        let scoped = scoped.clone();
                        async move {
                            while let Some(Ok(WsMessage::Text(text))) = socket.recv().await {
                                let request: Value = serde_json::from_str(&text).unwrap();
                                let method = request["method"].as_str().unwrap_or_default();
                                let params = &request["params"];
                                let profile = params["profile"].as_str().map(str::to_owned);
                                let reply = match method {
                                    "groups.list_all" if *scoped.lock().unwrap() => json!({"jsonrpc":"2.0","id":request["id"],
                                        "error":{"code":4403,"message":"refused","data":{"reason":"permission_denied"}}}),
                                    "groups.list_all" => json!({"jsonrpc":"2.0","id":request["id"],"result":{
                                        "groups":[
                                            {"id":"g-default","name":"Team","profile":"default","profile_id":"p-default"},
                                            {"id":"g-worker","name":"Team","profile":"worker","profile_id":"p-worker"},
                                            {"id":"g-denied","name":"Secret","profile":"worker","profile_id":"p-worker"}
                                        ],
                                        "next_offset":null,"unread_profiles":[]}}),
                                    "groups.list" => json!({"jsonrpc":"2.0","id":request["id"],"result":{
                                        "groups":[{"id":"g-default","name":"Team"}]}}),
                                    "groups.open" => {
                                        let gid = params["group_id"].as_str().unwrap_or_default().to_owned();
                                        opened_calls.lock().unwrap().push((profile.clone(), gid.clone()));
                                        match (profile.as_deref(), gid.as_str()) {
                                            (None, "g-default") => json!({"jsonrpc":"2.0","id":request["id"],"result":{
                                                "session_id":"session-default","group":{"id":"g-default","name":"Team"}}}),
                                            (Some("worker"), "g-worker") => json!({"jsonrpc":"2.0","id":request["id"],"result":{
                                                "session_id":"session-worker","group":{"id":"g-worker","name":"Team"}}}),
                                            _ => json!({"jsonrpc":"2.0","id":request["id"],
                                                "error":{"code":4403,"message":"Permission denied","data":{"reason":"permission_denied"}}}),
                                        }
                                    }
                                    _ => json!({"jsonrpc":"2.0","id":request["id"],"result":{}}),
                                };
                                if socket.send(WsMessage::Text(reply.to_string().into())).await.is_err() { break; }
                            }
                        }
                    })
                }
            }
        }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });

    let (mut app, _boot) = Mercury::new();
    let dir = tempfile::tempdir().unwrap();
    let library = mercury_library::Library::open(dir.path()).unwrap();
    let root = library.root().to_owned();
    app.library = Some(library);
    super::super::gateway_oauth::save_stock_fixture_login(&root, &origin);
    app.connections.config.mode = super::super::connections::Mode::Remote;
    app.connections.config.url = origin.clone();
    app.connections.stock_profiles = vec![
        super::super::remote::StockProfile {
            name: "default".into(),
            model: None,
        },
        super::super::remote::StockProfile {
            name: "worker".into(),
            model: None,
        },
    ];
    let default_route = super::super::remote::Route::remote(&root, &origin, "").unwrap();
    assert!(default_route.is_stock());
    let default_key = default_route.view_key().unwrap();
    let default_conn = app.pooled_gateway(root.clone(), default_route.clone());
    app.chat.connection = Some(default_conn.clone());
    app.bots.roster = true;
    app.bots.remote_key = default_key.clone();
    app.bots.remote_revision = 3;
    app.run_id = 7;

    // 1. Host listing shows both profiles' repeated "Team" rows.
    let listing = list_groups(default_conn.clone()).await.unwrap();
    let _ = update_remote(
        &mut app,
        Action::RemoteGroupsLoaded(default_key.clone(), 7, 3, Ok(listing)),
    );
    assert_eq!(
        names(&app.bots.remote_groups),
        [
            "Secret@worker(g-denied)",
            "Team@default(g-default)",
            "Team@worker(g-worker)"
        ]
    );

    // 2. Selecting default's "Team" opens session-default on default.
    let (target_conn, target_profile, close_after) =
        open_target(&app, &default_conn, false, Some("default")).unwrap();
    assert_eq!(target_profile, None);
    assert!(!close_after);
    let default_reply = target_conn
        .request("groups.open", json!({"group_id": "g-default"}))
        .await;
    app.bots.remote_open = 1;
    let _ = update_remote(
        &mut app,
        Action::RemoteOpened(
            default_key.clone(),
            default_key.clone(),
            None,
            7,
            1,
            false,
            "g-default".into(),
            default_reply,
        ),
    );
    assert_eq!(
        app.current.as_ref().map(|c| c.id.as_str()),
        Some("session-default")
    );
    assert_eq!(app.connections.stock_profile(), "default");
    assert_eq!(
        app.chat.roster_audience,
        Some(mercury_library::RosterAudience::Group {
            group_id: "g-default".into()
        })
    );

    // 3. Selecting worker's "Team" sends groups.open to worker and switches to session-worker.
    let active_key = app.chat.route_key().unwrap();
    let active_conn = app.chat.connection().unwrap();
    let epoch = app.run_id;
    app.bots.remote_key = active_key.clone();
    let (worker_conn, target_profile, close_after) =
        open_target(&app, &active_conn, false, Some("worker")).unwrap();
    assert_eq!(target_profile.as_deref(), Some("worker"));
    assert_eq!(worker_conn.route.profile(), Some("worker"));
    assert!(close_after);
    let worker_key = worker_conn.route.view_key().unwrap();
    assert_ne!(worker_key, active_key);
    let worker_reply = worker_conn
        .request("groups.open", json!({"group_id": "g-worker"}))
        .await;
    worker_conn.close();
    app.bots.remote_open = app.bots.remote_open.wrapping_add(1);
    let serial = app.bots.remote_open;
    // A late success from a different route, past run, or superseded open cannot switch chats.
    for (key, run, request) in [
        (worker_key.clone(), epoch, serial),
        (active_key.clone(), epoch.wrapping_sub(1), serial),
        (active_key.clone(), epoch, serial.wrapping_sub(1)),
    ] {
        let _ = update_remote(
            &mut app,
            Action::RemoteOpened(
                key,
                worker_key.clone(),
                target_profile.clone(),
                run,
                request,
                false,
                "g-worker".into(),
                worker_reply.clone(),
            ),
        );
        assert_eq!(app.connections.stock_profile(), "default");
        assert_eq!(
            app.current.as_ref().map(|c| c.id.as_str()),
            Some("session-default")
        );
    }
    // The profile list can change while groups.open is in flight.
    let worker = app.connections.stock_profiles.pop().unwrap();
    assert_eq!(worker.name, "worker");
    let _ = update_remote(
        &mut app,
        Action::RemoteOpened(
            active_key.clone(),
            worker_key.clone(),
            target_profile.clone(),
            epoch,
            serial,
            false,
            "g-worker".into(),
            worker_reply.clone(),
        ),
    );
    assert_eq!(app.connections.stock_profile(), "default");
    assert_eq!(
        app.current.as_ref().map(|c| c.id.as_str()),
        Some("session-default")
    );
    app.connections.stock_profiles.push(worker);
    let _ = update_remote(
        &mut app,
        Action::RemoteOpened(
            active_key,
            worker_key.clone(),
            target_profile,
            epoch,
            serial,
            false,
            "g-worker".into(),
            worker_reply,
        ),
    );
    assert!(app.bots.error.is_none(), "{:?}", app.bots.error);
    assert_eq!(app.connections.stock_profile(), "worker");
    assert_eq!(
        app.chat.connection().unwrap().route.profile(),
        Some("worker")
    );
    assert_eq!(
        app.current.as_ref().map(|c| c.id.as_str()),
        Some("session-worker")
    );
    assert_eq!(
        app.chat.roster_audience,
        Some(mercury_library::RosterAudience::Group {
            group_id: "g-worker".into()
        })
    );
    assert!(
        app.bots.roster,
        "roster stays open after switching profiles"
    );

    // 4. Selecting default's "Team" from worker switches back to session-default on default.
    let active_key = app.chat.route_key().unwrap();
    let active_conn = app.chat.connection().unwrap();
    active_conn.connect().await.unwrap();
    let epoch = app.run_id;
    app.bots.remote_key = active_key.clone();
    let (back_conn, target_profile, close_after) =
        open_target(&app, &active_conn, false, Some("default")).unwrap();
    assert_eq!(target_profile.as_deref(), Some("default"));
    assert_eq!(back_conn.route.profile(), None);
    let back_reply = back_conn
        .request("groups.open", json!({"group_id": "g-default"}))
        .await;
    if close_after {
        back_conn.close();
    }
    app.bots.remote_open = app.bots.remote_open.wrapping_add(1);
    let serial = app.bots.remote_open;
    let _ = update_remote(
        &mut app,
        Action::RemoteOpened(
            active_key,
            default_key.clone(),
            target_profile,
            epoch,
            serial,
            false,
            "g-default".into(),
            back_reply,
        ),
    );
    assert!(app.bots.error.is_none(), "{:?}", app.bots.error);
    assert_eq!(app.connections.stock_profile(), "default");
    assert_eq!(app.chat.connection().unwrap().route.profile(), None);
    assert_eq!(
        app.current.as_ref().map(|c| c.id.as_str()),
        Some("session-default")
    );
    assert_eq!(
        app.chat.roster_audience,
        Some(mercury_library::RosterAudience::Group {
            group_id: "g-default".into()
        })
    );

    // 5. A server refusal on a sibling row keeps the current chat and active profile unchanged.
    let active_key = app.chat.route_key().unwrap();
    let active_conn = app.chat.connection().unwrap();
    active_conn.connect().await.unwrap();
    let epoch = app.run_id;
    app.bots.remote_key = active_key.clone();
    let (denied_conn, target_profile, close_after) =
        open_target(&app, &active_conn, false, Some("worker")).unwrap();
    let denied_reply = denied_conn
        .request("groups.open", json!({"group_id": "g-denied"}))
        .await;
    if close_after {
        denied_conn.close();
    }
    assert!(denied_reply.is_err());
    app.bots.remote_open = app.bots.remote_open.wrapping_add(1);
    let serial = app.bots.remote_open;
    let _ = update_remote(
        &mut app,
        Action::RemoteOpened(
            active_key,
            worker_key.clone(),
            target_profile,
            epoch,
            serial,
            false,
            "g-denied".into(),
            denied_reply,
        ),
    );
    assert!(
        app.bots.error.is_some(),
        "a refused sibling open surfaces an error"
    );
    assert_eq!(app.connections.stock_profile(), "default");
    assert_eq!(
        app.current.as_ref().map(|c| c.id.as_str()),
        Some("session-default")
    );
    assert_eq!(
        app.chat.roster_audience,
        Some(mercury_library::RosterAudience::Group {
            group_id: "g-default".into()
        })
    );

    // 6. An unserved sibling profile or a non-stock route is refused locally without moving the serial or chat.
    let serial = app.bots.remote_open;
    let _ = remote_open(&mut app, "g-ghost".into(), false, Some("ghost".into()));
    assert!(app.bots.error.is_some());
    assert_eq!(app.bots.remote_open, serial);
    assert_eq!(
        app.current.as_ref().map(|c| c.id.as_str()),
        Some("session-default")
    );
    let non_stock =
        super::super::remote::Connection::new(root.clone(), route(None, false), app.config.clone());
    assert!(open_target(&app, &non_stock, false, Some("worker")).is_err());

    // 7. A running turn or pending draft upload blocks a late cross-profile open from switching.
    let worker_summary = roster_summary(
        &root,
        &worker_key,
        false,
        "g-worker",
        &json!({
            "session_id": "session-worker", "group": {"id": "g-worker", "name": "Team"}
        }),
    )
    .unwrap();
    app.running = true;
    app.open_remote_roster_on_profile("worker", worker_summary.clone());
    assert_eq!(app.connections.stock_profile(), "default");
    assert_eq!(
        app.current.as_ref().map(|c| c.id.as_str()),
        Some("session-default")
    );
    app.running = false;
    app.draft_files.pending = 1;
    app.open_remote_roster_on_profile("worker", worker_summary.clone());
    assert_eq!(app.connections.stock_profile(), "default");
    app.draft_files.pending = 0;

    // 8. A scoped client falls back to groups.list and never sees sibling rows.
    *scoped.lock().unwrap() = true;
    app.connections.stock_profiles.clear();
    app.open_remote_roster_on_profile("worker", worker_summary);
    assert_eq!(app.connections.stock_profile(), "default");
    let scoped_listing = list_groups(app.chat.connection().unwrap()).await.unwrap();
    let active_key = app.chat.route_key().unwrap();
    let epoch = app.run_id;
    app.bots.remote_key = active_key.clone();
    app.bots.remote_revision = 9;
    let _ = update_remote(
        &mut app,
        Action::RemoteGroupsLoaded(active_key, epoch, 9, Ok(scoped_listing)),
    );
    assert_eq!(app.bots.remote_groups.len(), 1);
    assert_eq!(app.bots.remote_groups[0].id, "g-default");
    let serial = app.bots.remote_open;
    let _ = remote_open(&mut app, "g-worker".into(), false, Some("worker".into()));
    assert!(app.bots.error.is_some());
    assert_eq!(app.bots.remote_open, serial);
    assert_eq!(
        app.current.as_ref().map(|c| c.id.as_str()),
        Some("session-default")
    );

    assert_eq!(
        *opened_calls.lock().unwrap(),
        vec![
            (None, "g-default".into()),
            (Some("worker".into()), "g-worker".into()),
            (None, "g-default".into()),
            (Some("worker".into()), "g-denied".into()),
        ]
    );
    for (_, conn) in app.gateway_pool.drain() {
        conn.close();
    }
    server.abort();
}

/// With identical group IDs on `default` and `worker`, opening `worker` scopes subsequent
/// `groups.list` fallback, `groups.update` and `groups.delete` to `worker`, leaving `default`'s
/// group unchanged.
#[tokio::test]
async fn opening_worker_keeps_subsequent_list_edit_and_delete_scoped_away_from_default() {
    use axum::{
        Json, Router,
        extract::{WebSocketUpgrade, ws::Message as WsMessage},
        routing::{get, post},
    };
    use std::collections::BTreeMap;
    use std::sync::{Arc, Mutex};

    async fn submit(app: &mut Mercury, action: Action) {
        use iced::futures::StreamExt;
        let mut pending = vec![update_remote(app, action)];
        while let Some(task) = pending.pop() {
            let Some(mut stream) = iced_runtime::task::into_stream(task) else {
                continue;
            };
            while let Some(event) = stream.next().await {
                if let iced_runtime::Action::Output(Message::Bot(reply)) = event {
                    pending.push(update_remote(app, reply));
                }
            }
        }
        assert!(!app.bots.remote_busy);
        assert!(app.bots.error.is_none(), "{:?}", app.bots.error);
    }

    let store = Arc::new(Mutex::new(BTreeMap::from([
        (
            "default".to_owned(),
            BTreeMap::from([("same-id".to_owned(), "Team".to_owned())]),
        ),
        (
            "worker".to_owned(),
            BTreeMap::from([("same-id".to_owned(), "Team".to_owned())]),
        ),
    ])));
    let router = Router::new()
        .route("/api/auth/ws-ticket", post(|| async { Json(json!({"ticket": "fixture"})) }))
        .route("/api/ws", get({
            let store = store.clone();
            move |ws: WebSocketUpgrade| {
                let store = store.clone();
                async move {
                    ws.protocols([PROTOCOL]).on_upgrade(move |mut socket| {
                        let store = store.clone();
                        async move {
                            while let Some(Ok(WsMessage::Text(text))) = socket.recv().await {
                                let request: Value = serde_json::from_str(&text).unwrap();
                                let method = request["method"].as_str().unwrap_or_default();
                                let params = &request["params"];
                                let target = params["profile"].as_str().unwrap_or("default").to_owned();
                                let reply = match method {
                                    "bots.list" => json!({"jsonrpc":"2.0","id":request["id"],"result":{"bots":[]}}),
                                    "groups.list_all" => json!({"jsonrpc":"2.0","id":request["id"],
                                        "error":{"code":4403,"message":"refused","data":{"reason":"permission_denied"}}}),
                                    "groups.list" => {
                                        let groups: Vec<Value> = store.lock().unwrap().get(&target).into_iter().flatten()
                                            .map(|(id, name)| json!({"id":id,"name":name,"members":[
                                                {"id":"a","display_name":"A"},{"id":"b","display_name":"B"}
                                            ]})).collect();
                                        json!({"jsonrpc":"2.0","id":request["id"],"result":{"groups": groups}})
                                    }
                                    "groups.open" => {
                                        let id = params["group_id"].as_str().unwrap_or_default();
                                        let name = store.lock().unwrap().get(&target).and_then(|m| m.get(id)).cloned();
                                        match name {
                                            Some(name) => json!({"jsonrpc":"2.0","id":request["id"],"result":{
                                                "session_id": format!("session-{target}"), "group": {"id": id, "name": name}}}),
                                            None => json!({"jsonrpc":"2.0","id":request["id"],
                                                "error":{"code":4004,"message":"not found"}}),
                                        }
                                    }
                                    "groups.update" => {
                                        let id = params["group_id"].as_str().unwrap_or_default().to_owned();
                                        let name = params["name"].as_str().unwrap_or_default().to_owned();
                                        let mut guard = store.lock().unwrap();
                                        if let Some(slot) = guard.get_mut(&target).and_then(|m| m.get_mut(&id)) {
                                            *slot = name.clone();
                                            json!({"jsonrpc":"2.0","id":request["id"],"result":{"group":{"id":id,"name":name}}})
                                        } else {
                                            json!({"jsonrpc":"2.0","id":request["id"],"error":{"code":4004,"message":"not found"}})
                                        }
                                    }
                                    "groups.delete" => {
                                        let id = params["group_id"].as_str().unwrap_or_default();
                                        let removed = store.lock().unwrap().get_mut(&target).and_then(|m| m.remove(id));
                                        if removed.is_some() {
                                            json!({"jsonrpc":"2.0","id":request["id"],"result":{"ok":true}})
                                        } else {
                                            json!({"jsonrpc":"2.0","id":request["id"],"error":{"code":4004,"message":"not found"}})
                                        }
                                    }
                                    _ => json!({"jsonrpc":"2.0","id":request["id"],"result":{}}),
                                };
                                if socket.send(WsMessage::Text(reply.to_string().into())).await.is_err() { break; }
                            }
                        }
                    })
                }
            }
        }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });

    let (mut app, _boot) = Mercury::new();
    let dir = tempfile::tempdir().unwrap();
    let library = mercury_library::Library::open(dir.path()).unwrap();
    let root = library.root().to_owned();
    app.library = Some(library);
    super::super::gateway_oauth::save_stock_fixture_login(&root, &origin);
    app.connections.config.mode = super::super::connections::Mode::Remote;
    app.connections.config.url = origin.clone();
    app.connections.stock_profiles = vec![
        super::super::remote::StockProfile {
            name: "default".into(),
            model: None,
        },
        super::super::remote::StockProfile {
            name: "worker".into(),
            model: None,
        },
    ];
    let default_route = super::super::remote::Route::remote(&root, &origin, "").unwrap();
    let default_key = default_route.view_key().unwrap();
    let default_conn = app.pooled_gateway(root.clone(), default_route);
    default_conn.connect().await.unwrap();
    app.chat.connection = Some(default_conn.clone());
    app.bots.roster = true;
    app.bots.remote_key = default_key.clone();
    app.run_id = 7;

    // 1. Open worker's `same-id` row from default.
    let (worker_open_conn, target_profile, close_after) =
        open_target(&app, &default_conn, false, Some("worker")).unwrap();
    let worker_key = worker_open_conn.route.view_key().unwrap();
    let open_reply = worker_open_conn
        .request("groups.open", json!({"group_id": "same-id"}))
        .await;
    if close_after {
        worker_open_conn.close();
    }
    app.bots.remote_open = 1;
    let _ = update_remote(
        &mut app,
        Action::RemoteOpened(
            default_key,
            worker_key,
            target_profile,
            7,
            1,
            false,
            "same-id".into(),
            open_reply,
        ),
    );
    assert_eq!(app.connections.stock_profile(), "worker");
    assert_eq!(
        app.current.as_ref().map(|c| c.id.as_str()),
        Some("session-worker")
    );

    // 2. Fallback `groups.list` on the switched worker connection lists worker's row.
    let worker_conn = app.chat.connection().unwrap();
    let worker_key = app.chat.route_key().unwrap();
    let epoch = app.run_id;
    app.bots.remote_key = worker_key.clone();
    app.bots.remote_revision = 4;
    let listing = list_groups(worker_conn.clone()).await.unwrap();
    let _ = update_remote(
        &mut app,
        Action::RemoteGroupsLoaded(worker_key.clone(), epoch, 4, Ok(listing)),
    );
    assert_eq!(app.bots.remote_groups.len(), 1);
    assert_eq!(app.bots.remote_groups[0].profile.as_deref(), Some("worker"));

    // 3. Edit worker's `same-id` over the actual socket; default's `same-id` stays untouched.
    let _ = update_remote(
        &mut app,
        Action::EditGroup("same-id".into(), Some("worker".into())),
    );
    let _ = update_remote(&mut app, Action::GroupName("Worker Renamed".into()));
    submit(&mut app, Action::SaveGroup).await;
    assert_eq!(app.bots.remote_groups[0].name, "Worker Renamed");
    assert_eq!(store.lock().unwrap()["worker"]["same-id"], "Worker Renamed");
    assert_eq!(
        store.lock().unwrap()["default"]["same-id"],
        "Team",
        "default group must stay unchanged after worker edit"
    );

    // 4. Delete worker's `same-id` over the actual socket; default's `same-id` stays untouched.
    let _ = update_remote(
        &mut app,
        Action::DeleteGroup("same-id".into(), Some("worker".into())),
    );
    submit(&mut app, Action::ConfirmDelete).await;
    assert!(app.bots.remote_groups.is_empty());
    assert!(!store.lock().unwrap()["worker"].contains_key("same-id"));
    assert_eq!(
        store.lock().unwrap()["default"]["same-id"],
        "Team",
        "default group must stay unchanged after worker delete"
    );

    for (_, conn) in app.gateway_pool.drain() {
        conn.close();
    }
    server.abort();
}
