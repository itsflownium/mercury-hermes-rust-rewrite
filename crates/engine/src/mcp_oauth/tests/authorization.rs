use super::*;

#[tokio::test]
async fn oauth_named_flow_persists_the_access_token_sealed_in_the_store() {
    let data = tempfile::tempdir().unwrap();
    std::fs::write(data.path().join(".sealed-in-tests"), "").unwrap();
    let (base, exchanges) = oauth_stub_provider().await;
    oauth_named_server(data.path(), &format!("{base}/mcp"));
    let flows = Flows::default();
    let started = flows
        .start(
            data.path(),
            "files",
            Some("http://127.0.0.1:40123/callback"),
            false,
        )
        .await
        .unwrap();
    assert!(!started.session_id.is_empty());
    assert!(started.expires_at > now(), "start reports an expiry");
    assert!(
        !started.auth_url.contains("reg-secret"),
        "no client secret in the auth URL"
    );
    assert!(
        !started.auth_url.contains("oauth-access"),
        "no token in the auth URL"
    );
    // One pending flow per server at a time.
    let again = flows
        .start(
            data.path(),
            "files",
            Some("http://127.0.0.1:40123/callback"),
            false,
        )
        .await
        .unwrap_err();
    assert!(matches!(again, FlowError::InProgress(_)), "{again:?}");

    let state = oauth_state(&started.auth_url);
    let pending = flows.poll(&started.session_id, "files");
    assert_eq!(pending.status, "pending");
    assert_eq!(pending.auth_url.as_deref(), Some(started.auth_url.as_str()));

    // A wrong state is refused without consuming the flow.
    let wrong = flows
        .callback(
            data.path(),
            &started.session_id,
            "files",
            Some("code-1"),
            Some("wrong-state"),
            None,
            None,
        )
        .await
        .unwrap_err();
    assert!(matches!(wrong, FlowError::StateMismatch), "{wrong:?}");
    assert_eq!(flows.poll(&started.session_id, "files").status, "pending");
    assert!(
        !crate::connector::server(data.path(), "files")
            .unwrap()
            .unwrap()
            .has_token()
    );

    flows
        .callback(
            data.path(),
            &started.session_id,
            "files",
            Some("code-1"),
            Some(&state),
            None,
            Some(&base),
        )
        .await
        .unwrap();
    let approved = flows.poll(&started.session_id, "files");
    assert_eq!(approved.status, "approved");
    assert_eq!(approved.auth_url, None, "terminal flows omit the auth URL");
    let rendered = format!("{approved:?}{started:?}");
    assert!(
        !rendered.contains("oauth-access") && !rendered.contains("reg-secret"),
        "flow views never echo secrets"
    );

    let stored = crate::connector::server(data.path(), "files")
        .unwrap()
        .unwrap();
    assert!(stored.has_token());
    assert_eq!(stored.auth(), "bearer");
    assert!(
        crate::secret::unseal(stored.token.as_deref().unwrap()).unwrap() == "oauth-access",
        "stored fixture credential did not match"
    );
    let text = std::fs::read_to_string(data.path().join(crate::mcp_store::STORE_FILE)).unwrap();
    assert!(
        !text.contains("oauth-access") && !text.contains("reg-secret"),
        "store text mismatch"
    );

    let bodies = exchanges.lock().unwrap().clone();
    assert_eq!(bodies.len(), 1, "{bodies:?}");
    for fragment in [
        "grant_type=authorization_code",
        "code=code-1",
        "code_verifier=",
        "client_secret=reg-secret",
        "token_endpoint_auth_method=client_secret_post",
        "redirect_uri=http%3A%2F%2F127.0.0.1%3A40123%2Fcallback",
    ] {
        assert!(
            bodies[0].contains(fragment),
            "exchange form missing {fragment}: {}",
            bodies[0]
        );
    }

    // The callback is single-use: a replay is refused.
    let replay = flows
        .callback(
            data.path(),
            &started.session_id,
            "files",
            Some("code-1"),
            Some(&state),
            None,
            None,
        )
        .await
        .unwrap_err();
    assert!(matches!(replay, FlowError::AlreadyReceived), "{replay:?}");
}

#[tokio::test]
async fn oauth_named_flows_expire_and_cancelled_flows_refuse_callbacks() {
    let data = tempfile::tempdir().unwrap();
    std::fs::write(data.path().join(".sealed-in-tests"), "").unwrap();
    let (base, _exchanges) = oauth_stub_provider().await;
    oauth_named_server(data.path(), &format!("{base}/mcp"));
    let flows = Flows::default();
    let redirect = Some("http://127.0.0.1:40123/callback");

    // Time spent waiting on discovery must not consume the sign-in window.
    let start = flows.start_at(data.path(), "files", redirect, false, 1_000);
    tokio::pin!(start);
    assert!(futures_util::poll!(&mut start).is_pending());
    tokio::time::sleep(Duration::from_secs(1)).await;
    let started = start.await.unwrap();
    assert!(started.expires_at >= 1_001 + FLOW_TTL_SECONDS);
    let state = oauth_state(&started.auth_url);
    let expired = flows
        .callback_at(
            data.path(),
            &started.session_id,
            "files",
            Some("code-1"),
            Some(&state),
            None,
            None,
            started.expires_at + 1,
        )
        .await
        .unwrap_err();
    assert!(matches!(expired, FlowError::Expired), "{expired:?}");
    let snapshot = flows.poll_at(&started.session_id, "files", started.expires_at + 1);
    assert_eq!(snapshot.status, "error");
    assert!(
        snapshot
            .error_message
            .as_deref()
            .is_some_and(|m| m.contains("expired")),
        "{snapshot:?}"
    );
    assert!(
        !crate::connector::server(data.path(), "files")
            .unwrap()
            .unwrap()
            .has_token()
    );

    let started = flows
        .start_at(data.path(), "files", redirect, false, 5_000)
        .await
        .unwrap();
    let state = oauth_state(&started.auth_url);
    let cancelled = flows.cancel_at(&started.session_id, "files", 5_001);
    assert!(
        cancelled.ok && cancelled.status == Some("error"),
        "{cancelled:?}"
    );
    assert!(!flows.fail_if_exchanging(&started.session_id, "late failure".into()));
    let snapshot = flows.poll_at(&started.session_id, "files", 5_002);
    assert_eq!(snapshot.status, "error");
    assert!(
        snapshot
            .error_message
            .as_deref()
            .is_some_and(|m| m.contains("cancelled")),
        "{snapshot:?}"
    );
    let refused = flows
        .callback_at(
            data.path(),
            &started.session_id,
            "files",
            Some("code-1"),
            Some(&state),
            None,
            None,
            5_003,
        )
        .await
        .unwrap_err();
    assert!(matches!(refused, FlowError::Ended), "{refused:?}");
    // Cancelling a finished flow is idempotent; no token was persisted.
    assert!(flows.cancel_at(&started.session_id, "files", 5_004).ok);
    assert!(
        !crate::connector::server(data.path(), "files")
            .unwrap()
            .unwrap()
            .has_token()
    );
    // A flow bound to one server name does not poll under another.
    let mismatch = flows.poll_at(&started.session_id, "other", 5_004);
    assert_eq!(mismatch.status, "error");
    assert!(
        mismatch
            .error_message
            .as_deref()
            .is_some_and(|m| m.contains("mismatch")),
        "{mismatch:?}"
    );
}

#[tokio::test]
async fn oauth_named_flow_refuses_unknown_servers_and_non_loopback_redirects() {
    let data = tempfile::tempdir().unwrap();
    std::fs::write(data.path().join(".sealed-in-tests"), "").unwrap();
    let (base, _exchanges) = oauth_stub_provider().await;
    let flows = Flows::default();
    let ghost = flows
        .start(
            data.path(),
            "ghost",
            Some("http://127.0.0.1:40123/callback"),
            false,
        )
        .await
        .unwrap_err();
    assert!(matches!(ghost, FlowError::ServerNotFound(_)), "{ghost:?}");

    oauth_named_server(data.path(), &format!("{base}/mcp"));
    for redirect in [
        None,
        Some("https://127.0.0.1:40123/callback"),
        Some("http://127.0.0.1/callback"),
        Some("http://user@127.0.0.1:40123/callback"),
        Some("http://example.com:40123/callback"),
    ] {
        let refused = flows
            .start(data.path(), "files", redirect, false)
            .await
            .unwrap_err();
        assert!(
            matches!(refused, FlowError::InvalidRedirect(_)),
            "{redirect:?}: {refused:?}"
        );
    }
    // Unknown sessions poll as the stock error status, never pending.
    let unknown = flows.poll("no-such-session", "files");
    assert_eq!(unknown.status, "error");
    assert!(
        unknown
            .error_message
            .as_deref()
            .is_some_and(|m| m.contains("not found or expired")),
        "{unknown:?}"
    );
}

#[tokio::test]
async fn oauth_cancel_during_exchange_does_not_persist_or_authorize() {
    let data = tempfile::tempdir().unwrap();
    std::fs::write(data.path().join(".sealed-in-tests"), "").unwrap();
    // Token endpoint gated on a Notify so the cancel lands mid-exchange.
    let entered = std::sync::Arc::new(tokio::sync::Notify::new());
    let release = std::sync::Arc::new(tokio::sync::Notify::new());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
    let app = Router::new()
        .route("/.well-known/oauth-protected-resource/mcp", get({ let i = base.clone(); move || async move { Json(json!({"authorization_servers":[i]})) } }))
        .route("/.well-known/oauth-authorization-server", get({ let i = base.clone(); move || async move { Json(json!({"authorization_endpoint":format!("{i}/authorize"),"token_endpoint":format!("{i}/token"),"registration_endpoint":format!("{i}/register")})) } }))
        .route("/register", post(|| async { Json(json!({"client_id":"c-1","client_secret":"reg-secret"})) }))
        .route("/token", post({
            let entered = entered.clone();
            let release = release.clone();
            move |_body: String| {
                let entered = entered.clone();
                let release = release.clone();
                async move {
                    entered.notify_one();
                    release.notified().await;
                    Json(json!({"access_token":"oauth-access","expires_in":3600}))
                }
            }
        }));
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    oauth_named_server(data.path(), &format!("{base}/mcp"));
    let flows = std::sync::Arc::new(Flows::default());
    let started = flows
        .start(
            data.path(),
            "files",
            Some("http://127.0.0.1:40123/callback"),
            false,
        )
        .await
        .unwrap();
    let state = oauth_state(&started.auth_url);
    let root = data.path().to_owned();
    let session_id = started.session_id.clone();
    let exchanging = {
        let flows = flows.clone();
        tokio::spawn(async move {
            flows
                .callback(
                    &root,
                    &session_id,
                    "files",
                    Some("code-1"),
                    Some(&state),
                    None,
                    None,
                )
                .await
        })
    };
    tokio::time::timeout(Duration::from_secs(5), entered.notified())
        .await
        .expect("token endpoint entered");
    // Poll during exchanging still reports pending (wire-compatible).
    assert_eq!(flows.poll(&started.session_id, "files").status, "pending");
    let cancelled = flows.cancel(&started.session_id, "files");
    assert!(
        cancelled.ok && cancelled.status == Some("error"),
        "{cancelled:?}"
    );
    release.notify_one();
    let result = exchanging.await.unwrap();
    assert!(matches!(result, Err(FlowError::Ended)), "{result:?}");
    assert!(
        !crate::connector::server(data.path(), "files")
            .unwrap()
            .unwrap()
            .has_token(),
        "a token exchanged after cancel must not persist"
    );
    let snapshot = flows.poll(&started.session_id, "files");
    assert_eq!(snapshot.status, "error", "{snapshot:?}");
    assert!(
        snapshot
            .error_message
            .as_deref()
            .is_some_and(|m| m.contains("cancelled")),
        "{snapshot:?}"
    );
    assert_eq!(snapshot.auth_url, None);
}

#[tokio::test]
async fn oauth_server_url_change_mid_flow_refuses_persist() {
    let data = tempfile::tempdir().unwrap();
    std::fs::write(data.path().join(".sealed-in-tests"), "").unwrap();
    let (base, _exchanges) = oauth_stub_provider().await;
    oauth_named_server(data.path(), &format!("{base}/mcp"));
    let flows = Flows::default();
    let started = flows
        .start(
            data.path(),
            "files",
            Some("http://127.0.0.1:40123/callback"),
            false,
        )
        .await
        .unwrap();
    let state = oauth_state(&started.auth_url);
    // Substitute the server URL under the same name before the callback.
    assert!(crate::connector::remove_server(data.path(), "files").unwrap());
    crate::connector::add_server(
        data.path(),
        "files",
        "http://127.0.0.1:9/mcp",
        std::collections::BTreeMap::new(),
        None,
        true,
    )
    .unwrap();
    let refused = flows
        .callback(
            data.path(),
            &started.session_id,
            "files",
            Some("code-1"),
            Some(&state),
            None,
            None,
        )
        .await
        .unwrap_err();
    assert!(matches!(refused, FlowError::ServerChanged), "{refused:?}");
    let stored = crate::connector::server(data.path(), "files")
        .unwrap()
        .unwrap();
    assert_eq!(stored.url, "http://127.0.0.1:9/mcp");
    assert!(
        !stored.has_token(),
        "no token may land on the substituted entry"
    );
    let snapshot = flows.poll(&started.session_id, "files");
    assert_eq!(snapshot.status, "error", "{snapshot:?}");
    assert!(
        snapshot
            .error_message
            .as_deref()
            .is_some_and(|m| m.contains("changed")),
        "{snapshot:?}"
    );
}

#[test]
fn oauth_discovery_metadata_steering_is_refused_for_public_servers() {
    let configured = Url::parse("https://mcp.example.com/mcp").unwrap();
    let issuer = Url::parse("https://auth.example.com").unwrap();
    for bad in [
        "http://127.0.0.1:9999/token",
        "https://127.0.0.1/token",
        "http://localhost:9999/token",
        "https://10.0.0.5/token",
        "https://192.168.1.5/token",
        "https://169.254.169.254/latest/token",
        "https://[fd00::1]/token",
        "https://[fe80::1]/token",
        "https://[::ffff:127.0.0.1]/token",
        "https://[::ffff:10.0.0.1]/token",
        "https://[::ffff:169.254.169.254]/token",
        "https://[2001:db8::1]/token",
        "http://auth.example.com/token",
        "https://user@auth.example.com/token",
    ] {
        let meta = json!({
            "authorization_endpoint": "https://auth.example.com/authorize",
            "token_endpoint": bad,
            "registration_endpoint": "https://auth.example.com/register",
        });
        assert!(
            validate_metadata_endpoints(&meta, &issuer, &configured).is_err(),
            "token endpoint {bad} must be refused for a public configured server"
        );
    }
    // A loopback steering attempt on the registration endpoint too.
    let meta = json!({
        "token_endpoint": "https://auth.example.com/token",
        "registration_endpoint": "http://127.0.0.1:9999/register",
    });
    assert!(validate_metadata_endpoints(&meta, &issuer, &configured).is_err());
    // Same-origin issuer endpoints and public HTTPS elsewhere are fine.
    for good in [
        "https://auth.example.com/token",
        "https://other.example.net/token",
    ] {
        let meta = json!({"token_endpoint": good});
        assert!(
            validate_metadata_endpoints(&meta, &issuer, &configured).is_ok(),
            "token endpoint {good} must be accepted"
        );
    }
    // The issuer itself may not be steered to loopback or plaintext.
    assert!(!issuer_allowed(
        &Url::parse("http://127.0.0.1:9999").unwrap(),
        &configured
    ));
    assert!(!issuer_allowed(
        &Url::parse("https://127.0.0.1").unwrap(),
        &configured
    ));
    assert!(issuer_allowed(
        &Url::parse("https://auth.example.com").unwrap(),
        &configured
    ));
    // A loopback-configured server keeps working with loopback stubs.
    let local = Url::parse("http://127.0.0.1:1234/mcp").unwrap();
    let local_issuer = Url::parse("http://127.0.0.1:1234").unwrap();
    for good in ["http://127.0.0.1:1234/token", "http://127.0.0.1:9999/token"] {
        let meta = json!({"token_endpoint": good});
        assert!(
            validate_metadata_endpoints(&meta, &local_issuer, &local).is_ok(),
            "loopback stub endpoint {good} must be accepted for a loopback server"
        );
    }
    let meta = json!({"token_endpoint": "http://example.com/token"});
    assert!(validate_metadata_endpoints(&meta, &local_issuer, &local).is_err());
}

#[tokio::test]
async fn oauth_discovery_deadline_is_enforced_between_candidates() {
    let http = client().unwrap();
    let server = Url::parse("https://mcp.example.com/mcp").unwrap();
    let deadline = std::time::Instant::now()
        .checked_sub(Duration::from_secs(1))
        .unwrap_or_else(std::time::Instant::now);
    let error = discover_until(&http, &server, deadline).await.unwrap_err();
    assert!(error.to_string().contains("timed out"), "{error}");
}

#[tokio::test]
async fn oauth_concurrent_starts_reserve_exactly_one_flow() {
    let data = tempfile::tempdir().unwrap();
    std::fs::write(data.path().join(".sealed-in-tests"), "").unwrap();
    // Discovery gated so the first start is still in flight (its
    // Starting placeholder reserved) when the second start arrives.
    let entered = std::sync::Arc::new(tokio::sync::Notify::new());
    let release = std::sync::Arc::new(tokio::sync::Notify::new());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
    let app = Router::new()
        .route("/.well-known/oauth-protected-resource/mcp", get({
            let i = base.clone();
            let entered = entered.clone();
            let release = release.clone();
            move || {
                let i = i.clone();
                let entered = entered.clone();
                let release = release.clone();
                async move {
                    entered.notify_one();
                    release.notified().await;
                    Json(json!({"authorization_servers":[i]}))
                }
            }
        }))
        .route("/.well-known/oauth-authorization-server", get({ let i = base.clone(); move || async move { Json(json!({"authorization_endpoint":format!("{i}/authorize"),"token_endpoint":format!("{i}/token"),"registration_endpoint":format!("{i}/register")})) } }))
        .route("/register", post(|| async { Json(json!({"client_id":"c-1"})) }));
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    oauth_named_server(data.path(), &format!("{base}/mcp"));
    let flows = std::sync::Arc::new(Flows::default());
    let first = {
        let flows = flows.clone();
        let root = data.path().to_owned();
        tokio::spawn(async move {
            flows
                .start(
                    &root,
                    "files",
                    Some("http://127.0.0.1:40123/callback"),
                    false,
                )
                .await
        })
    };
    tokio::time::timeout(Duration::from_secs(5), entered.notified())
        .await
        .expect("discovery entered");
    let second = flows
        .start(
            data.path(),
            "files",
            Some("http://127.0.0.1:40123/callback"),
            false,
        )
        .await
        .unwrap_err();
    assert!(matches!(second, FlowError::InProgress(_)), "{second:?}");
    assert_eq!(flows.lock().len(), 1, "exactly one reserved flow");
    release.notify_one();
    let started = first.await.unwrap().unwrap();
    assert_eq!(flows.lock().len(), 1);
    assert_eq!(flows.poll(&started.session_id, "files").status, "pending");
}

#[test]
fn oauth_terminal_flows_are_retained_by_count_not_expiry() {
    fn flow(status: FlowStatus, expires_at: i64, seq: u64) -> PendingFlow {
        PendingFlow {
            server_name: "files".to_owned(),
            resource: String::new(),
            client_id: String::new(),
            client_secret: None,
            token_endpoint: String::new(),
            redirect_uri: String::new(),
            verifier: String::new(),
            expected_state: String::new(),
            auth_url: "http://127.0.0.1/authorize".to_owned(),
            issuer: String::new(),
            credential_snapshot: crate::mcp_store::CredentialSnapshot {
                entry_binding: String::new(),
                url: String::new(),
                token: None,
                env_token: false,
                enabled: true,
                authorization_header: None,
            },
            replace: false,
            expires_at,
            status,
            error: None,
            consumed: true,
            attempts: 0,
            seq,
        }
    }
    let flows = Flows::default();
    {
        let mut held = flows.lock();
        for i in 0..20 {
            held.insert(format!("s{i}"), flow(FlowStatus::Authorized, 100, i));
        }
    }
    // Long past their pending expiry, the most recent terminal flows
    // still poll as approved instead of flipping to not-found.
    flows.purge(10_000);
    assert_eq!(flows.lock().len(), MAX_TERMINAL_FLOWS);
    let newest = flows.poll_at("s19", "files", 10_000);
    assert_eq!(newest.status, "approved", "{newest:?}");
    assert_eq!(newest.auth_url, None);
    let evicted = flows.poll_at("s0", "files", 10_000);
    assert_eq!(evicted.status, "error");
    assert!(
        evicted
            .error_message
            .as_deref()
            .is_some_and(|m| m.contains("not found or expired")),
        "{evicted:?}"
    );
    // Expired pending flows are still purged outright.
    flows
        .lock()
        .insert("pending-old".to_owned(), flow(FlowStatus::Pending, 100, 99));
    flows.purge(10_000);
    assert_eq!(
        flows.poll_at("pending-old", "files", 10_000).status,
        "error"
    );
    assert_eq!(flows.lock().len(), MAX_TERMINAL_FLOWS);
}

#[tokio::test]
async fn oauth_start_refuses_credential_clobber_unless_replace() {
    let data = tempfile::tempdir().unwrap();
    std::fs::write(data.path().join(".sealed-in-tests"), "").unwrap();
    let (base, _exchanges) = oauth_stub_provider().await;
    let root = data.path();
    crate::connector::add_server(
        root,
        "stored",
        &format!("{base}/mcp"),
        std::collections::BTreeMap::new(),
        Some("existing-secret-value"),
        true,
    )
    .unwrap();
    crate::connector::add_server(
        root,
        "envsrc",
        &format!("{base}/mcp"),
        std::collections::BTreeMap::new(),
        None,
        true,
    )
    .unwrap();
    crate::mcp_store::mutate(
        root,
        || crate::connector::servers(root),
        |servers| {
            let entry = servers
                .iter_mut()
                .find(|server| server.name == "envsrc")
                .unwrap();
            entry.env_token = true;
            entry.token = None;
            Ok(())
        },
    )
    .unwrap();
    crate::connector::add_server(
        root,
        "disabled",
        &format!("{base}/mcp"),
        std::collections::BTreeMap::new(),
        None,
        false,
    )
    .unwrap();
    let flows = Flows::default();
    let redirect = Some("http://127.0.0.1:40123/callback");
    for name in ["stored", "envsrc", "disabled"] {
        let refused = flows.start(root, name, redirect, false).await.unwrap_err();
        assert!(
            matches!(refused, FlowError::CredentialClobber),
            "{name}: {refused:?}"
        );
        assert_eq!(
            refused.to_string(),
            "MCP server already has a credential or is disabled; pass replace=true to re-authorize",
            "{name}: static refusal message"
        );
        assert!(
            !refused.to_string().contains("existing-secret-value"),
            "{name}"
        );
    }
    assert_eq!(flows.lock().len(), 0, "refused starts reserve no flow");
    // Explicit replace proceeds and completes the round trip.
    let started = flows.start(root, "stored", redirect, true).await.unwrap();
    let state = oauth_state(&started.auth_url);
    flows
        .callback(
            root,
            &started.session_id,
            "stored",
            Some("code-1"),
            Some(&state),
            None,
            None,
        )
        .await
        .unwrap();
    let stored = crate::connector::server(root, "stored").unwrap().unwrap();
    assert!(
        crate::secret::unseal(stored.token.as_deref().unwrap()).unwrap() == "oauth-access",
        "stored fixture credential did not match"
    );
    for name in ["envsrc", "disabled"] {
        let started = flows.start(root, name, redirect, true).await.unwrap();
        assert_eq!(flows.poll(&started.session_id, name).status, "pending");
        assert!(flows.cancel(&started.session_id, name).ok);
    }
}

#[tokio::test]
async fn oauth_callback_iss_mismatch_refuses_without_consuming() {
    let data = tempfile::tempdir().unwrap();
    std::fs::write(data.path().join(".sealed-in-tests"), "").unwrap();
    let (base, _exchanges) = oauth_stub_provider().await;
    oauth_named_server(data.path(), &format!("{base}/mcp"));
    let flows = Flows::default();
    let started = flows
        .start(
            data.path(),
            "files",
            Some("http://127.0.0.1:40123/callback"),
            false,
        )
        .await
        .unwrap();
    let state = oauth_state(&started.auth_url);
    let refused = flows
        .callback(
            data.path(),
            &started.session_id,
            "files",
            Some("code-1"),
            Some(&state),
            None,
            Some("https://evil.example.com"),
        )
        .await
        .unwrap_err();
    assert!(matches!(refused, FlowError::IssMismatch), "{refused:?}");
    assert_eq!(flows.poll(&started.session_id, "files").status, "pending");
    assert!(
        !crate::connector::server(data.path(), "files")
            .unwrap()
            .unwrap()
            .has_token()
    );
    // Same origin but a different path is a different issuer: exact
    // `iss` binding refuses it without consuming the flow.
    let wrong_path = flows
        .callback(
            data.path(),
            &started.session_id,
            "files",
            Some("code-1"),
            Some(&state),
            None,
            Some(&format!("{base}/some/path")),
        )
        .await
        .unwrap_err();
    assert!(
        matches!(wrong_path, FlowError::IssMismatch),
        "{wrong_path:?}"
    );
    assert_eq!(flows.poll(&started.session_id, "files").status, "pending");
    // The exact discovered issuer (trailing slash normalized away)
    // completes the flow.
    flows
        .callback(
            data.path(),
            &started.session_id,
            "files",
            Some("code-1"),
            Some(&state),
            None,
            Some(&format!("{base}/")),
        )
        .await
        .unwrap();
    assert_eq!(flows.poll(&started.session_id, "files").status, "approved");
}
