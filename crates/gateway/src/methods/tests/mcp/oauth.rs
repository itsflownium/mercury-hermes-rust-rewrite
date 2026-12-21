use super::*;

#[tokio::test]
async fn oauth_cannot_authorize_a_recreated_entry_even_with_identical_headers() {
    let dir = tempfile::tempdir().unwrap();
    let gateway = start_gateway(dir.path()).await;
    let local = peer(true);
    let call =
        async |method: &str, params: Value| gateway.shared.dispatch(method, &params, &local).await;
    let base = oauth_fixture_provider().await;
    let entry = |tenant: &str| json!({"name":"files","config":{"url":format!("{base}/mcp"),"headers":{"X-Tenant":tenant}}});
    call("mcp.servers.add", entry("one")).await.unwrap();
    for tenant in ["one", "two"] {
        let started = call(
            "mcp.servers.oauth.start",
            json!({"name":"files","client_redirect_uri":"http://127.0.0.1:40123/callback"}),
        )
        .await
        .unwrap();
        let state = oauth_state_from(started["auth_url"].as_str().unwrap());
        call("mcp.servers.remove", json!({"name":"files"}))
            .await
            .unwrap();
        call("mcp.servers.add", entry(tenant)).await.unwrap();
        let error = call("mcp.servers.oauth.callback", json!({
            "name":"files", "session_id":started["session_id"], "state":state, "code":"code-1", "iss":base
        })).await.unwrap_err();
        assert!(error.message.contains("server changed"), "{error:?}");
        let replacement = mercury_engine::connector::server(dir.path(), "files")
            .unwrap()
            .unwrap();
        assert!(!replacement.has_token());
    }
    gateway.shutdown().await.unwrap();
}

#[tokio::test]
async fn oauth_flow_round_trip_persists_a_token_without_echo() {
    let dir = tempfile::tempdir().unwrap();
    let gateway = start_gateway(dir.path()).await;
    let shared = &gateway.shared;
    let local = peer(true);
    let call = async |method: &str, params: Value| shared.dispatch(method, &params, &local).await;

    let base = oauth_fixture_provider().await;
    call(
        "mcp.servers.add",
        json!({"name":"files","config":{"url":format!("{base}/mcp")}}),
    )
    .await
    .unwrap();

    let started = call(
        "mcp.servers.oauth.start",
        json!({"name":"files","client_redirect_uri":"http://127.0.0.1:40123/callback"}),
    )
    .await
    .unwrap();
    assert_eq!(started["ok"], true);
    assert_eq!(started["flow"], "pkce");
    let session_id = started["session_id"].as_str().unwrap().to_owned();
    assert!(!session_id.is_empty());
    assert!(started["expires_at"].as_i64().is_some_and(|at| at > 0));
    let auth_url = started["auth_url"].as_str().unwrap().to_owned();
    let state = oauth_state_from(&auth_url);
    assert!(
        !started.to_string().contains("oauth-access")
            && !started.to_string().contains("reg-secret")
    );

    let pending = call(
        "mcp.servers.oauth.poll",
        json!({"name":"files","session_id":session_id}),
    )
    .await
    .unwrap();
    assert_eq!(pending["ok"], true);
    assert_eq!(pending["status"], "pending");
    assert_eq!(pending["auth_url"], auth_url);
    assert_eq!(pending["tools"], Value::Null);

    // A wrong state is refused and the flow stays pending; nothing persists.
    let refused = call(
        "mcp.servers.oauth.callback",
        json!({"name":"files","session_id":session_id,"code":"code-1","state":"wrong-state"}),
    )
    .await
    .unwrap();
    assert_eq!(refused["ok"], false, "{refused}");
    assert!(
        refused["error_message"]
            .as_str()
            .is_some_and(|m| m.contains("state mismatch")),
        "{refused}"
    );
    assert_eq!(
        call(
            "mcp.servers.oauth.poll",
            json!({"name":"files","session_id":session_id})
        )
        .await
        .unwrap()["status"],
        "pending"
    );
    let stored = mercury_engine::connector::servers(dir.path()).unwrap();
    assert!(
        !stored
            .iter()
            .find(|s| s.name == "files")
            .unwrap()
            .has_token()
    );

    let done = call(
        "mcp.servers.oauth.callback",
        json!({"name":"files","session_id":session_id,"code":"code-1","state":state,"iss":base}),
    )
    .await
    .unwrap();
    assert_eq!(done, json!({"ok":true,"session_id":session_id}));
    assert!(!done.to_string().contains("oauth-access") && !done.to_string().contains("reg-secret"));

    let approved = call(
        "mcp.servers.oauth.poll",
        json!({"name":"files","session_id":session_id}),
    )
    .await
    .unwrap();
    assert_eq!(approved["status"], "approved");
    assert_eq!(
        approved["auth_url"],
        Value::Null,
        "terminal flows omit the auth URL"
    );
    assert!(
        !approved.to_string().contains("oauth-access")
            && !approved.to_string().contains("reg-secret")
    );
    let stored = mercury_engine::connector::servers(dir.path()).unwrap();
    let files = stored.iter().find(|s| s.name == "files").unwrap();
    assert!(files.has_token());
    assert!(
        mercury_engine::secret::unseal(files.token.as_deref().unwrap()).unwrap() == "oauth-access",
        "stored fixture credential did not match"
    );
    assert_eq!(files.auth(), "bearer");
    let probe = call("mcp.servers.test", json!({"name":"files"}))
        .await
        .unwrap();
    assert_eq!(probe["ok"], true);
    assert!(probe.to_string().contains("saved_connection"));

    // Single-use: the same callback replayed is refused; cancelling the
    // approved flow is a no-op that keeps the persisted token.
    let replay = call(
        "mcp.servers.oauth.callback",
        json!({"name":"files","session_id":session_id,"code":"code-1","state":state}),
    )
    .await
    .unwrap();
    assert_eq!(replay["ok"], false, "{replay}");
    let cancelled = call(
        "mcp.servers.oauth.cancel",
        json!({"name":"files","session_id":session_id}),
    )
    .await
    .unwrap();
    assert_eq!(cancelled["ok"], true);
    assert_eq!(cancelled["status"], "approved");
    let stored = mercury_engine::connector::servers(dir.path()).unwrap();
    assert!(
        stored
            .iter()
            .find(|s| s.name == "files")
            .unwrap()
            .has_token()
    );
}

#[tokio::test]
async fn oauth_flow_refusals_cover_unknown_servers_cancel_and_outsiders() {
    let dir = tempfile::tempdir().unwrap();
    let gateway = start_gateway(dir.path()).await;
    let shared = &gateway.shared;
    let local = peer(true);
    let call = async |method: &str, params: Value| shared.dispatch(method, &params, &local).await;

    let base = oauth_fixture_provider().await;
    call(
        "mcp.servers.add",
        json!({"name":"files","config":{"url":format!("{base}/mcp")}}),
    )
    .await
    .unwrap();
    let redirect = "http://127.0.0.1:40123/callback";

    // Unknown server: the stock 4064, before any discovery.
    let ghost = call(
        "mcp.servers.oauth.start",
        json!({"name":"ghost","client_redirect_uri":redirect}),
    )
    .await
    .unwrap_err();
    assert_eq!(ghost.code, 4064, "{ghost:?}");
    // The client-hosted loopback redirect is required and loopback-only.
    let missing = call("mcp.servers.oauth.start", json!({"name":"files"}))
        .await
        .unwrap_err();
    assert_eq!(missing.code, 4063, "{missing:?}");
    assert!(
        missing.message.contains("client_redirect_uri"),
        "{}",
        missing.message
    );
    let remote_redirect = call(
        "mcp.servers.oauth.start",
        json!({"name":"files","client_redirect_uri":"https://example.com/callback"}),
    )
    .await
    .unwrap_err();
    assert_eq!(remote_redirect.code, 4063, "{remote_redirect:?}");

    // Every oauth verb is PRIVATE-listed: a canonical non-native peer gets
    // the private-client refusal (4403) before any flow state is touched.
    let outsider = peer(false);
    for (method, params) in [
        (
            "mcp.servers.oauth.start",
            json!({"name":"files","client_redirect_uri":redirect}),
        ),
        (
            "mcp.servers.oauth.poll",
            json!({"name":"files","session_id":"s"}),
        ),
        (
            "mcp.servers.oauth.callback",
            json!({"name":"files","session_id":"s","code":"c","state":"t"}),
        ),
        (
            "mcp.servers.oauth.cancel",
            json!({"name":"files","session_id":"s"}),
        ),
    ] {
        let refused = shared
            .dispatch(method, &params, &outsider)
            .await
            .unwrap_err();
        assert_eq!(refused.code, 4403, "{method}: {refused:?}");
    }
    // A non-canonical (remote) peer never reaches the verbs at all.
    let mut remote = peer(true);
    remote.canonical = false;
    let refused = shared
        .dispatch(
            "mcp.servers.oauth.start",
            &json!({"name":"files","client_redirect_uri":redirect}),
            &remote,
        )
        .await
        .unwrap_err();
    assert_ne!(refused.code, -32601, "{refused:?}");
    assert!(
        refused.message.contains("native session"),
        "{}",
        refused.message
    );

    // Cancel abandons the flow: poll reports the cancellation, a later
    // callback is refused, no token persists, and re-cancel is idempotent.
    let started = call(
        "mcp.servers.oauth.start",
        json!({"name":"files","client_redirect_uri":redirect}),
    )
    .await
    .unwrap();
    let session_id = started["session_id"].as_str().unwrap().to_owned();
    let state = oauth_state_from(started["auth_url"].as_str().unwrap());
    let cancelled = call(
        "mcp.servers.oauth.cancel",
        json!({"name":"files","session_id":session_id}),
    )
    .await
    .unwrap();
    assert_eq!(cancelled["ok"], true, "{cancelled}");
    assert_eq!(cancelled["status"], "error");
    let polled = call(
        "mcp.servers.oauth.poll",
        json!({"name":"files","session_id":session_id}),
    )
    .await
    .unwrap();
    assert_eq!(polled["status"], "error", "{polled}");
    assert!(
        polled["error_message"]
            .as_str()
            .is_some_and(|m| m.contains("cancelled")),
        "{polled}"
    );
    let late = call(
        "mcp.servers.oauth.callback",
        json!({"name":"files","session_id":session_id,"code":"code-1","state":state}),
    )
    .await
    .unwrap();
    assert_eq!(late["ok"], false, "{late}");
    assert_eq!(
        call(
            "mcp.servers.oauth.cancel",
            json!({"name":"files","session_id":session_id})
        )
        .await
        .unwrap()["ok"],
        true
    );
    let stored = mercury_engine::connector::servers(dir.path()).unwrap();
    assert!(
        !stored
            .iter()
            .find(|s| s.name == "files")
            .unwrap()
            .has_token()
    );

    // An unknown session polls as the stock error status, never pending.
    let unknown = call(
        "mcp.servers.oauth.poll",
        json!({"name":"files","session_id":"no-such-session"}),
    )
    .await
    .unwrap();
    assert_eq!(unknown["status"], "error", "{unknown}");
    assert!(
        unknown["error_message"]
            .as_str()
            .is_some_and(|m| m.contains("not found or expired")),
        "{unknown}"
    );
}

#[tokio::test]
async fn oauth_start_replace_gate_and_discovery_error_mapping() {
    let dir = tempfile::tempdir().unwrap();
    let gateway = start_gateway(dir.path()).await;
    let shared = &gateway.shared;
    let local = peer(true);
    let call = async |method: &str, params: Value| shared.dispatch(method, &params, &local).await;

    let base = oauth_fixture_provider().await;
    call("mcp.servers.add", json!({"name":"files","config":{"url":format!("{base}/mcp")},"bearer_token":"existing-gateway-secret"})).await.unwrap();
    let redirect = "http://127.0.0.1:40123/callback";

    // A server that already has a credential refuses a plain start (4090,
    // static message, no credential echo) ...
    let refused = call(
        "mcp.servers.oauth.start",
        json!({"name":"files","client_redirect_uri":redirect}),
    )
    .await
    .unwrap_err();
    assert_eq!(refused.code, 4090, "{refused:?}");
    assert!(
        !refused.message.contains("existing-gateway-secret"),
        "{}",
        refused.message
    );
    // ... a non-boolean replace is a client error ...
    let bad_replace = call(
        "mcp.servers.oauth.start",
        json!({"name":"files","client_redirect_uri":redirect,"replace":"yes"}),
    )
    .await
    .unwrap_err();
    assert_eq!(bad_replace.code, 4063, "{bad_replace:?}");
    assert!(
        bad_replace.message.contains("replace must be a boolean"),
        "{}",
        bad_replace.message
    );
    // ... and explicit replace=true proceeds.
    let started = call(
        "mcp.servers.oauth.start",
        json!({"name":"files","client_redirect_uri":redirect,"replace":true}),
    )
    .await
    .unwrap();
    assert_eq!(started["ok"], true);
    let session_id = started["session_id"].as_str().unwrap().to_owned();
    assert_eq!(
        call(
            "mcp.servers.oauth.cancel",
            json!({"name":"files","session_id":session_id})
        )
        .await
        .unwrap()["status"],
        "error"
    );

    // Discovery/registration failing upstream is a server error (-32603),
    // distinct from the 4001 client-error fallback.
    call(
        "mcp.servers.add",
        json!({"name":"broken","config":{"url":"http://127.0.0.1:9/mcp"}}),
    )
    .await
    .unwrap();
    let upstream = call(
        "mcp.servers.oauth.start",
        json!({"name":"broken","client_redirect_uri":redirect}),
    )
    .await
    .unwrap_err();
    assert_eq!(upstream.code, -32603, "{upstream:?}");
    assert_ne!(upstream.code, 4001);
}

#[tokio::test]
async fn oauth_callback_exchange_failure_maps_to_a_server_error() {
    use axum::routing::get;
    let dir = tempfile::tempdir().unwrap();
    let gateway = start_gateway(dir.path()).await;
    let shared = &gateway.shared;
    let local = peer(true);
    let call = async |method: &str, params: Value| shared.dispatch(method, &params, &local).await;

    // Stub provider whose token endpoint always fails upstream.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
    let app = Router::new()
        .route("/.well-known/oauth-protected-resource/mcp", get({ let i = base.clone(); move || async move { Json(json!({"authorization_servers":[i]})) } }))
        .route("/.well-known/oauth-authorization-server", get({ let i = base.clone(); move || async move { Json(json!({"authorization_endpoint":format!("{i}/authorize"),"token_endpoint":format!("{i}/token"),"registration_endpoint":format!("{i}/register")})) } }))
        .route("/register", post(|| async { Json(json!({"client_id":"c-1"})) }))
        .route("/token", post(|| async { axum::http::StatusCode::INTERNAL_SERVER_ERROR }));
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });

    call(
        "mcp.servers.add",
        json!({"name":"files","config":{"url":format!("{base}/mcp")}}),
    )
    .await
    .unwrap();
    let started = call(
        "mcp.servers.oauth.start",
        json!({"name":"files","client_redirect_uri":"http://127.0.0.1:40123/callback"}),
    )
    .await
    .unwrap();
    let session_id = started["session_id"].as_str().unwrap().to_owned();
    let state = oauth_state_from(started["auth_url"].as_str().unwrap());
    let failed = call(
        "mcp.servers.oauth.callback",
        json!({"name":"files","session_id":session_id,"code":"code-1","state":state}),
    )
    .await
    .unwrap_err();
    assert_eq!(failed.code, -32603, "{failed:?}");
    assert_ne!(failed.code, 4001);
    assert_eq!(
        call(
            "mcp.servers.oauth.poll",
            json!({"name":"files","session_id":session_id})
        )
        .await
        .unwrap()["status"],
        "error"
    );
    let stored = mercury_engine::connector::servers(dir.path()).unwrap();
    assert!(
        !stored
            .iter()
            .find(|s| s.name == "files")
            .unwrap()
            .has_token()
    );
}
