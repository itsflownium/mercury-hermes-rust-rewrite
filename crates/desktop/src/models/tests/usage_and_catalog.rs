use super::*;

#[test]
fn usage_follows_only_the_current_account_and_latest_refresh() {
    crate::interaction_tests::isolated_ui_test(|| {
        let (mut app, _) = crate::Mercury::new();
        app.config = go_config("kimi-k3");
        let old = app.begin_usage();
        let new = app.begin_usage();
        app.usage_loaded(old.clone(), Err("old failure".into()));
        assert!(app.models.usage_loading);
        let quota = serde_json::from_value(serde_json::json!({
            "weekly":{"status":"rate-limited","percent":100}
        }))
        .unwrap();
        app.usage_loaded(new.clone(), Ok(quota));
        app.usage_loaded(old, Ok(Default::default()));
        app.models.invalidate();
        assert_eq!(app.usage_display(), (true, false, true));
        assert!(
            app.models
                .usage
                .as_ref()
                .unwrap()
                .weekly
                .as_ref()
                .unwrap()
                .limited()
        );
        app.config.api_key = "rotated".into();
        assert!(!new.matches(&app));
        app.usage_loaded(new, Err("old account".into()));
        assert!(app.models.usage_error.is_none());
        let latest = app.begin_usage();
        app.usage_loaded(latest, Err("unavailable".into()));
        assert!(app.models.usage.is_none());
        assert_eq!(app.models.usage_error.as_deref(), Some("unavailable"));
        let request = app.begin_usage();
        app.models.invalidate();
        app.usage_loaded(request, Ok(Default::default()));
        assert!(app.models.usage.is_none() && !app.models.usage_loading);
    });
}

#[test]
fn usage_waits_for_a_successful_current_provider_change() {
    crate::interaction_tests::isolated_ui_test(|| {
        let (mut app, _) = crate::Mercury::new();
        app.config = go_config("kimi-k3");
        let first = app.begin_usage();
        app.models.selected_endpoint = Some("second".into());
        let second = app.begin_usage();
        app.models.usage_apply = Some(second.clone());
        assert_eq!(
            app.models_update(Action::UsageApplied(first, Ok(serde_json::json!({}))))
                .units(),
            0
        );
        assert!(app.current_usage(&second) && app.models.usage_loading);
        let _ = app.models_update(Action::UsageApplied(second, Err("not applied".into())));
        assert!(!app.models.usage_loading);
        assert!(app.models.usage.is_none());
        assert_eq!(app.models.error.as_deref(), Some("not applied"));
        let current = app.begin_usage();
        app.models.usage_apply = Some(current.clone());
        let task = app.models_update(Action::UsageApplied(
            current.clone(),
            Ok(serde_json::json!({})),
        ));
        assert!(task.units() > 0 && app.models.usage_loading);
        assert!(!app.current_usage(&current));
    });
}

#[test]
fn usage_retires_completed_requests_when_the_gateway_is_temporarily_inactive() {
    crate::interaction_tests::isolated_ui_test(|| {
        let (mut app, _) = crate::Mercury::new();
        app.config = go_config("kimi-k3");
        app.connections.config.mode = crate::connections::Mode::Remote;
        let pending = app.begin_usage();
        app.models.usage_apply = Some(pending.clone());
        app.connections.config.mode = crate::connections::Mode::Local;
        assert_eq!(
            app.usage_applied(pending, Ok(serde_json::json!({})))
                .units(),
            0
        );
        app.connections.config.mode = crate::connections::Mode::Remote;
        assert_eq!(app.usage_display(), (true, false, true));
        let read = app.begin_usage();
        app.connections.config.mode = crate::connections::Mode::Local;
        app.usage_loaded(read, Ok(Default::default()));
        app.connections.config.mode = crate::connections::Mode::Remote;
        assert!(app.models.usage.is_none());
        assert_eq!(app.usage_display(), (true, false, true));
    });
}

#[test]
fn usage_cannot_race_a_cold_remote_selection_or_failed_save() {
    crate::interaction_tests::isolated_ui_test(|| {
        let (mut app, _) = crate::Mercury::new();
        let origin = "http://127.0.0.1:1";
        crate::connections::save_test_token(
            app.library.as_ref().unwrap().root(),
            origin,
            "fixture-token",
        )
        .unwrap();
        app.connections.config.mode = crate::connections::Mode::Remote;
        app.connections.config.url = origin.into();
        app.refresh_gateway_route();
        let directory = tempfile::tempdir().unwrap();
        let vault = EndpointStore::open(directory.path()).unwrap();
        let saved = vault.save(None, "Go", &go_config("kimi-k3")).unwrap();
        app.models.vault = Some(vault);
        for action in [Action::UseEndpoint(saved.id), Action::SaveEndpoint] {
            let push = app.models_update(action);
            assert!(push.units() > 0);
            let pending = app.models.usage_apply.clone().unwrap();
            assert_eq!(app.refresh_opencode_usage().units(), 0);
            assert!(app.current_usage(&pending));
            assert_eq!(app.usage_display(), (true, true, false));
            let _ = app.usage_applied(pending, Err("busy".into()));
            assert_eq!(app.models_update(Action::RefreshUsage).units(), 0);
            assert_eq!(app.usage_display(), (true, false, false));
            assert_eq!(app.usage_error(true), Some("busy"));
            assert!(app.models.usage.is_none());
            app.connections.config.mode = crate::connections::Mode::Local;
            let other = app.begin_usage();
            app.usage_loaded(other, Ok(Default::default()));
            app.connections.config.mode = crate::connections::Mode::Remote;
            assert_eq!(app.usage_display(), (false, false, false));
            assert!(app.usage_error(false).is_some());
        }
    });
}

#[test]
fn refreshing_usage_honors_go_and_the_running_guard() {
    crate::interaction_tests::isolated_ui_test(|| {
        let (mut app, _) = crate::Mercury::new();
        app.config = go_config("kimi-k3");
        app.running = false;
        app.models.usage_loading = false;
        let _ = app.update(Message::Models(Action::RefreshUsage));
        assert!(app.models.usage_loading);

        app.config = Config {
            kind: ProviderKind::Auto,
            base_url: "https://example.test/v1".into(),
            model: "m".into(),
            api_key: "k".into(),
            commandcode_env_zdr: None,
            cliproxyapi: None,
        };
        app.models.usage = Some(Default::default());
        app.models.usage_loading = false;
        let _ = app.update(Message::Models(Action::RefreshUsage));
        assert!(!app.models.usage_loading);
        assert!(app.models.usage.is_none());

        app.config = go_config("kimi-k3");
        app.running = true;
        app.models.usage_loading = false;
        let _ = app.update(Message::Models(Action::RefreshUsage));
        assert!(!app.models.usage_loading);

        let request = app.begin_usage();
        let _ = app.update(Message::Models(Action::UsageLoaded(
            request,
            Ok(Default::default()),
        )));
        assert!(!app.models.usage_loading);
        assert!(app.models.usage.is_some());
    });
}

#[test]
fn saving_a_go_provider_records_its_route() {
    crate::interaction_tests::isolated_ui_test(|| {
        let (mut app, _) = crate::Mercury::new();
        app.config = go_config("kimi-k3");
        app.models.options = GenerationOptions {
            api_protocol: Some("responses".into()),
            api_base_url: Some("https://opencode.ai/inference/go/openai/v1".into()),
            ..Default::default()
        };
        app.models.endpoint_name = "OpenCode Go".into();
        app.models.selected_endpoint = None;
        let directory = tempfile::tempdir().unwrap();
        let vault = EndpointStore::open(directory.path()).unwrap();
        app.models.vault = Some(vault);
        app.persist_provider(false).unwrap();
        let id = app.models.selected_endpoint.clone().unwrap();
        let route = app
            .models
            .vault
            .as_ref()
            .unwrap()
            .native_route(&id)
            .unwrap()
            .unwrap();
        assert_eq!(route.protocol.as_deref(), Some("responses"));
        assert_eq!(
            route.base_url.as_deref(),
            Some("https://opencode.ai/inference/go/openai/v1")
        );
    });
}

#[test]
fn provider_push_requires_a_changed_route_and_an_endpoint() {
    assert!(should_push_provider_route(true, true));
    assert!(!should_push_provider_route(false, true));
    assert!(!should_push_provider_route(true, false));
    assert!(!should_push_provider_route(false, false));
}

#[test]
fn go_usage_refresh_requires_a_go_kind_and_a_catalog_scope() {
    assert!(should_refresh_go_usage(ProviderKind::OpenCodeGo, true));
    assert!(!should_refresh_go_usage(ProviderKind::OpenCodeGo, false));
    assert!(!should_refresh_go_usage(ProviderKind::Auto, true));
    assert!(!should_refresh_go_usage(ProviderKind::Auto, false));
}

/// The freshness windows are the whole on-open policy: a list younger than the window is not
/// asked again, and a failed attempt holds the next one back for its own window.
#[test]
fn catalog_freshness_and_backoff_have_fixed_windows() {
    let now = Instant::now();
    assert!(catalog_is_stale(None, now), "an unknown age is stale");
    assert!(!catalog_is_stale(Some(now), now));
    assert!(!catalog_is_stale(
        Some(now - CATALOG_FRESH_FOR + Duration::from_secs(1)),
        now
    ));
    assert!(catalog_is_stale(Some(now - CATALOG_FRESH_FOR), now));
    assert!(!catalog_backoff_active(None, now));
    assert!(!catalog_backoff_active(Some(now), now));
    assert!(catalog_backoff_active(
        Some(now + Duration::from_secs(1)),
        now
    ));
}

/// A reply belongs to the profile, provider, endpoint and credential that asked for it.
#[test]
fn a_catalog_identity_separates_profile_endpoint_and_account() {
    let config = Config {
        kind: ProviderKind::Auto,
        base_url: "https://example.test/v1".into(),
        model: "shared".into(),
        api_key: "first".into(),
        ..Default::default()
    };
    let owner = catalog_key(Some(Path::new("one")), None, &config);
    assert_eq!(owner, catalog_key(Some(Path::new("one")), None, &config));
    assert_ne!(owner, catalog_key(Some(Path::new("two")), None, &config));
    assert_ne!(owner, catalog_key(None, None, &config));
    assert_ne!(
        owner,
        catalog_key(Some(Path::new("one")), Some("saved-endpoint"), &config)
    );
    assert_ne!(
        owner,
        catalog_key(
            Some(Path::new("one")),
            None,
            &Config {
                api_key: "second".into(),
                ..config.clone()
            }
        )
    );
    assert_ne!(
        owner,
        catalog_key(
            Some(Path::new("one")),
            None,
            &Config {
                base_url: "https://other.test/v1".into(),
                ..config.clone()
            }
        )
    );
}

fn plain_config() -> Config {
    Config {
        kind: ProviderKind::Auto,
        base_url: "https://example.test/v1".into(),
        model: "chosen".into(),
        api_key: "fixture-key".into(),
        commandcode_env_zdr: None,
        cliproxyapi: None,
    }
}

fn plain_catalog() -> Vec<Model> {
    vec![Model {
        id: "chosen".into(),
        ..Default::default()
    }]
}

/// A reopened picker draws the list it already has and asks the owner once for a newer one,
/// keeping the model, the search and the focus where the person left them.
#[test]
fn reopening_a_picker_shows_its_cached_list_and_revalidates_a_stale_one_once() {
    crate::interaction_tests::isolated_ui_test(|| {
        let (mut app, _) = crate::Mercury::new();
        app.config = plain_config();
        app.models.catalog = plain_catalog();
        app.models.catalog_at = Some(Instant::now());
        let generation = app.models.generation;

        let _ = app.update(Message::Models(Action::Open));
        assert!(app.models.picker);
        assert!(!app.models.loading, "a fresh list is not asked again");
        assert_eq!(app.models.generation, generation);

        let _ = app.update(Message::Models(Action::Close));
        app.models.catalog_at = Some(Instant::now() - CATALOG_FRESH_FOR);
        let _ = app.update(Message::Models(Action::Open));
        assert!(app.models.loading, "a stale list is revalidated on open");
        assert_eq!(app.models.generation, generation + 1, "exactly one request");
        assert_eq!(
            app.models
                .catalog
                .iter()
                .map(|model| model.id.as_str())
                .collect::<Vec<_>>(),
            ["chosen"],
            "the cached rows are still shown"
        );
        assert!(
            app.chat.route_key().is_none(),
            "opening the picker never dials a gateway"
        );
        assert!(
            app.chat.tasks.is_empty(),
            "and never starts a machine to answer"
        );

        let _ = app.update(Message::Models(Action::Open));
        assert_eq!(
            app.models.generation,
            generation + 1,
            "no second request while one is in flight"
        );
    });
}

/// The reply to that revalidation lands in place: the current model, the typed search and the
/// keyboard focus survive it.
#[test]
fn a_background_refresh_keeps_the_current_model_the_search_and_the_focus() {
    crate::interaction_tests::isolated_ui_test(|| {
        let (mut app, _) = crate::Mercury::new();
        app.config = plain_config();
        app.models.catalog = plain_catalog();
        app.models.catalog_at = None;
        let _ = app.update(Message::Models(Action::Open));
        assert!(app.models.loading);
        let _ = app.update(Message::Models(Action::Query("cho".into())));
        assert_eq!(
            app.models.query, "cho",
            "typing filters the rows the picker already shows"
        );
        let return_focus = app.models.return_focus;

        let source = scope_for(&app.config.base_url, app.config.kind).unwrap();
        let request = app.catalog_request();
        let _ = app.update(Message::Models(Action::Loaded(
            request,
            Ok((
                source,
                vec![
                    Model {
                        id: "chosen".into(),
                        ..Default::default()
                    },
                    Model {
                        id: "newer".into(),
                        ..Default::default()
                    },
                ],
            )),
        )));
        assert_eq!(
            app.config.model, "chosen",
            "the current model is not replaced by the refresh"
        );
        assert_eq!(
            app.models.query, "cho",
            "the search the person typed is kept"
        );
        assert!(app.models.picker, "the picker stays open");
        assert!(!app.models.loading);
        assert_eq!(app.models.catalog.len(), 2);
        assert_eq!(
            app.models.return_focus, return_focus,
            "the dismissal focus is not re-targeted"
        );
        assert!(app.models.error.is_none());
    });
}

/// Notifications that arrive while a picker is open revalidate it once: the request already in
/// flight absorbs them and at most one trailing request follows.
#[test]
fn catalog_notifications_while_the_picker_is_open_coalesce_into_one_more_refresh() {
    crate::interaction_tests::isolated_ui_test(|| {
        let (mut app, _) = crate::Mercury::new();
        app.config = plain_config();
        app.models.catalog = plain_catalog();
        app.models.catalog_at = Some(Instant::now());
        let _ = app.update(Message::Models(Action::Open));
        let generation = app.models.generation;

        for _ in 0..3 {
            let _ = app.update(Message::Models(Action::CatalogChanged("local".into())));
        }
        assert_eq!(
            app.models.generation,
            generation + 1,
            "three notifications, one request"
        );
        assert!(app.models.loading);
        assert!(
            app.models.catalog_pending,
            "the two late ones wait for the reply"
        );

        let source = scope_for(&app.config.base_url, app.config.kind).unwrap();
        let request = app.catalog_request();
        let _ = app.update(Message::Models(Action::Loaded(
            request,
            Ok((source.clone(), plain_catalog())),
        )));
        assert_eq!(
            app.models.generation,
            generation + 2,
            "one trailing refresh covers them"
        );
        assert!(!app.models.catalog_pending);
        assert!(
            app.models.catalog_at.is_some(),
            "the list that just landed is fresh"
        );

        let request = app.catalog_request();
        let _ = app.update(Message::Models(Action::Loaded(
            request,
            Ok((source, plain_catalog())),
        )));
        assert!(!app.models.loading);
        assert_eq!(
            app.models.generation,
            generation + 2,
            "and it coalesced into no third request"
        );
    });
}

/// A notification for a closed picker spends no request and another machine's notification is
/// not this list's business.
#[test]
fn catalog_notifications_wait_for_the_next_open_and_ignore_other_routes() {
    crate::interaction_tests::isolated_ui_test(|| {
        let (mut app, _) = crate::Mercury::new();
        app.config = plain_config();
        app.models.catalog = plain_catalog();
        app.models.catalog_at = Some(Instant::now());
        let generation = app.models.generation;

        let _ = app.update(Message::Models(Action::CatalogChanged("local".into())));
        assert_eq!(
            app.models.generation, generation,
            "a closed picker asks nothing now"
        );
        assert!(
            app.models.catalog_at.is_none(),
            "but its cached list is known stale"
        );
        let _ = app.update(Message::Models(Action::Open));
        assert_eq!(
            app.models.generation,
            generation + 1,
            "the next open revalidates it once"
        );

        let source = scope_for(&app.config.base_url, app.config.kind).unwrap();
        let request = app.catalog_request();
        let _ = app.update(Message::Models(Action::Loaded(
            request,
            Ok((source, plain_catalog())),
        )));
        let generation = app.models.generation;
        let _ = app.update(Message::Models(Action::CatalogChanged(
            "elsewhere:9:other".into(),
        )));
        assert_eq!(
            app.models.generation, generation,
            "another route's catalog is not this list"
        );
        assert!(
            app.models.catalog_at.is_some(),
            "and it does not mark this list stale"
        );
    });
}

/// A failed refresh keeps the rows on screen and holds the next attempt back; the explicit
/// Refresh control still asks at once.
#[test]
fn a_failed_refresh_keeps_the_cached_rows_and_waits_before_the_next_attempt() {
    crate::interaction_tests::isolated_ui_test(|| {
        let (mut app, _) = crate::Mercury::new();
        app.config = plain_config();
        app.models.catalog = plain_catalog();
        app.models.catalog_at = None;
        let _ = app.update(Message::Models(Action::Open));
        let request = app.catalog_request();
        let _ = app.update(Message::Models(Action::Loaded(
            request,
            Err("Catalog is offline".into()),
        )));
        assert_eq!(
            app.models
                .catalog
                .iter()
                .map(|model| model.id.as_str())
                .collect::<Vec<_>>(),
            ["chosen"],
            "the cached rows are untouched"
        );
        assert_eq!(app.models.error.as_deref(), Some("Catalog is offline"));
        assert!(!app.models.loading);
        assert!(
            app.models.catalog_retry_at.is_some(),
            "the failed attempt armed its backoff"
        );

        let _ = app.update(Message::Models(Action::Close));
        let generation = app.models.generation;
        let _ = app.update(Message::Models(Action::Open));
        assert_eq!(
            app.models.generation, generation,
            "an offline owner is not dialled once per open"
        );
        assert!(!app.models.loading);

        let _ = app.update(Message::Models(Action::Refresh));
        assert_eq!(
            app.models.generation,
            generation + 1,
            "the Refresh control asks now"
        );
        assert!(app.models.catalog_retry_at.is_none());
    });
}

/// A reply this picker did not ask for - another account, endpoint, profile or an older
/// generation - never replaces the list or the loading state of the request in flight.
#[test]
fn a_late_reply_from_another_owner_is_dropped() {
    crate::interaction_tests::isolated_ui_test(|| {
        let (mut app, _) = crate::Mercury::new();
        app.config = plain_config();
        app.models.catalog = plain_catalog();
        app.models.catalog_at = None;
        let _ = app.update(Message::Models(Action::Open));
        let source = scope_for(&app.config.base_url, app.config.kind).unwrap();
        let current = app.catalog_request();
        let other = Model {
            id: "theirs".into(),
            ..Default::default()
        };

        for request in [
            CatalogRequest {
                owner: current.owner ^ 1,
                ..current.clone()
            },
            CatalogRequest {
                generation: current.generation.wrapping_sub(1),
                ..current.clone()
            },
            CatalogRequest {
                scope: "https://other.test/v1".into(),
                ..current.clone()
            },
        ] {
            let _ = app.update(Message::Models(Action::Loaded(
                request,
                Ok((source.clone(), vec![other.clone()])),
            )));
            assert!(
                app.models.loading,
                "the request in flight still owns the state"
            );
            assert_eq!(
                app.models
                    .catalog
                    .iter()
                    .map(|model| model.id.as_str())
                    .collect::<Vec<_>>(),
                ["chosen"],
                "a late reply never replaces this list"
            );
        }

        let _ = app.update(Message::Models(Action::Loaded(
            current,
            Ok((source, vec![other.clone()])),
        )));
        assert!(!app.models.loading);
        assert_eq!(
            app.models
                .catalog
                .iter()
                .map(|model| model.id.as_str())
                .collect::<Vec<_>>(),
            ["theirs"],
            "the answer to the request in flight lands"
        );
    });
}

/// Enter on the model that is already chosen closes the picker and changes nothing else.
#[test]
fn choosing_the_selected_model_again_only_closes_the_picker() {
    crate::interaction_tests::isolated_ui_test(|| {
        let (mut app, _) = crate::Mercury::new();
        // A catalog-routed provider saves its options on a pick, so a re-persist of an
        // unchanged pick would leave an entry behind.
        app.config = go_config("kimi-k3");
        app.models.catalog = vec![route_model("kimi-k3", "responses", &[])];
        app.models.catalog_at = Some(Instant::now());
        app.models.options.provider_group = None;
        let _ = app.update(Message::Models(Action::Open));
        assert!(app.models.picker);
        app.models.return_focus = None;

        let _ = app.update(Message::Models(Action::Select("kimi-k3".into(), None)));
        assert!(
            !app.models.picker,
            "the unchanged selection closes the picker"
        );
        assert_eq!(app.config.model, "kimi-k3");
        assert_eq!(
            app.models.options.api_protocol.as_deref(),
            Some("responses"),
            "the row keeps the route its catalog entry names"
        );
        assert!(
            app.models.saved.entries.is_empty(),
            "and nothing is re-persisted"
        );
        assert!(
            app.models.error.is_none(),
            "a close is never a storage error"
        );
    });
}

/// The owner a reply belongs to follows the account, the saved endpoint and the provider, so a
/// reply for any of those is not this picker's answer.
#[test]
fn the_catalog_owner_follows_the_account_endpoint_and_provider() {
    crate::interaction_tests::isolated_ui_test(|| {
        let (mut app, _) = crate::Mercury::new();
        app.config = plain_config();
        let owner = app.catalog_owner();

        app.config.api_key = "another-account".into();
        let account = app.catalog_owner();
        assert_ne!(owner, account, "another account is another owner");

        app.config.api_key = "fixture-key".into();
        app.models.selected_endpoint = Some("saved-endpoint".into());
        let endpoint = app.catalog_owner();
        assert_ne!(owner, endpoint, "a saved endpoint is another owner");

        app.models.selected_endpoint = None;
        app.config.base_url = "https://other.test/v1".into();
        let provider = app.catalog_owner();
        assert_ne!(owner, provider, "another endpoint is another owner");

        app.config.kind = ProviderKind::OpenCodeGo;
        assert_ne!(
            provider,
            app.catalog_owner(),
            "another provider kind is another owner"
        );

        app.config = plain_config();
        assert_eq!(
            owner,
            app.catalog_owner(),
            "the same owner reads the same key twice"
        );
    });
}

/// A remote picker refreshes the list the gateway holds; when the recommendation it returns
/// is the route the gateway already has, nothing is pushed and the picker settles. A
/// recommendation that moves the route is still pushed.
#[test]
fn an_unchanged_remote_catalog_refresh_settles_and_a_changed_route_still_propagates() {
    crate::interaction_tests::isolated_ui_test(|| {
        let (mut app, _boot) = crate::Mercury::new();
        let root = app.library.as_ref().unwrap().root().to_owned();
        let origin = "http://127.0.0.1:1";
        crate::connections::save_test_token(&root, origin, "fixture-token").unwrap();
        app.connections.config.mode = crate::connections::Mode::Remote;
        app.connections.config.url = origin.into();
        app.refresh_gateway_route();
        // Command Code uses a catalog route like OpenCode Go without the usage call that
        // would reach the internet from a unit test.
        app.config = go_config("kimi-k3");
        app.config.kind = ProviderKind::CommandCode;
        app.config.base_url = mercury_engine::COMMANDCODE.into();

        // A saved endpoint shares its route with the gateway, so the picker pushes only when
        // its recommendation actually moves.
        let directory = tempfile::tempdir().unwrap();
        let vault = EndpointStore::open(directory.path()).unwrap();
        let saved = vault.save(None, "Command Code", &app.config).unwrap();
        app.models.vault = Some(vault);
        app.models.selected_endpoint = Some(saved.id.clone());

        let source = app.config.base_url.clone();
        let recommended = vec![route_model("kimi-k3", "responses", &[])];
        // The picker's own task is what carries `provider.set`: nothing to push means no
        // task at all, which is how the picker settles after an unchanged refresh.
        let _ = app.discover_models();
        let request = app.catalog_request();
        let task = app.models_update(Action::Loaded(
            request,
            Ok((source.clone(), recommended.clone())),
        ));
        assert!(
            iced_runtime::task::into_stream(task).is_some(),
            "the first load pushes the route the gateway does not hold yet"
        );
        assert_eq!(
            app.models.options.api_protocol.as_deref(),
            Some("responses")
        );
        let first_route = app.models.options.native_route();

        // The same recommendation again: nothing changes, so no push task is queued.
        let _ = app.discover_models();
        let request = app.catalog_request();
        let task = app.models_update(Action::Loaded(request, Ok((source.clone(), recommended))));
        assert_eq!(app.models.options.native_route(), first_route);
        assert!(
            iced_runtime::task::into_stream(task).is_none(),
            "an unchanged recommendation settles instead of pushing again"
        );

        // A notification from another gateway client refreshes the rows. The desktop's
        // saved endpoint cannot replace the provider that client just selected.
        app.models.picker = true;
        let notice = app.chat.route_event_key();
        let _ = app.models_update(Action::CatalogChanged(notice));
        assert!(app.models.loading);
        let request = app.catalog_request();
        let moved = vec![route_model("kimi-k3", "messages", &[])];
        let task = app.models_update(Action::Loaded(request, Ok((source.clone(), moved))));
        assert!(iced_runtime::task::into_stream(task).is_none());
        assert_eq!(app.models.options.native_route(), first_route);
        assert_eq!(
            app.models.catalog[0].recommended_api.as_deref(),
            Some("messages")
        );

        // Finishing an explicit refresh after switching machines cannot write to the new
        // machine either, even when both pickers use the same local endpoint.
        let _ = app.discover_models();
        let request = app.catalog_request();
        let second = "http://127.0.0.1:2";
        crate::connections::save_test_token(&root, second, "fixture-token").unwrap();
        app.connections.config.url = second.into();
        let moved = vec![route_model("kimi-k3", "messages", &[])];
        let task = app.models_update(Action::Loaded(request, Ok((source.clone(), moved))));
        assert!(iced_runtime::task::into_stream(task).is_none());
        assert_eq!(app.models.options.native_route(), first_route);
        app.connections.config.url = origin.into();

        // Explicit discovery still applies and propagates a changed recommendation.
        let moved = vec![route_model("kimi-k3", "messages", &[])];
        let _ = app.discover_models();
        let request = app.catalog_request();
        let task = app.models_update(Action::Loaded(request, Ok((source, moved))));
        assert!(
            iced_runtime::task::into_stream(task).is_some(),
            "a changed recommendation is still pushed"
        );
        assert_eq!(app.models.options.api_protocol.as_deref(), Some("messages"));
    });
}
