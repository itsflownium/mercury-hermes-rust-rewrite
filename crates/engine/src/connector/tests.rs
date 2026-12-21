use super::*;

/// A server with three tools that answers without credentials.
async fn three_tools() -> String {
    use axum::{Json, Router, response::IntoResponse, routing::post};
    let route = post(|Json(msg): Json<serde_json::Value>| async move {
        let reply = |result: serde_json::Value| {
            Json(serde_json::json!({"jsonrpc":"2.0","id":msg["id"],"result":result}))
                .into_response()
        };
        match msg["method"].as_str().unwrap_or_default() {
            "initialize" => reply(
                serde_json::json!({"protocolVersion":"2025-06-18","capabilities":{"tools":{}}}),
            ),
            "tools/list" => {
                let tools = ["read_file", "write_file", "delete_file"]
                    .map(|name| serde_json::json!({"name":name,"inputSchema":{"type":"object"}}));
                reply(serde_json::json!({ "tools": tools }))
            }
            _ => axum::http::StatusCode::ACCEPTED.into_response(),
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/mcp", listener.local_addr().unwrap());
    tokio::spawn(async move {
        axum::serve(listener, Router::new().route("/mcp", route))
            .await
            .unwrap()
    });
    url
}

#[tokio::test]
async fn a_filtered_tool_is_neither_offered_nor_callable() {
    let dir = tempfile::tempdir().unwrap();
    let url = three_tools().await;
    save(dir.path(), &url, "", false).unwrap();
    let canonical = validated(&url).unwrap().to_string();
    let filter = |tools: serde_json::Value| {
        let settings =
            serde_json::json!({"mcp_server_settings":{(canonical.clone()):{"tools":tools}}});
        crate::settings::ProfileSettings::update(dir.path(), settings.as_object().unwrap())
            .unwrap();
    };
    let names = |dir: &Path| {
        let dir = dir.to_owned();
        async move {
            let mut names = discover(&dir).await.unwrap();
            names.sort();
            names
        }
    };
    assert_eq!(
        names(dir.path()).await,
        ["mcp__delete_file", "mcp__read_file", "mcp__write_file"]
    );

    filter(serde_json::json!({"exclude":["delete_*"]}));
    assert_eq!(
        names(dir.path()).await,
        ["mcp__read_file", "mcp__write_file"]
    );
    let mut server = connect(dir.path()).await.unwrap().unwrap();
    assert!(!server.contains("mcp__delete_file"));
    assert!(
        server
            .call("mcp__delete_file", &serde_json::json!({}))
            .await
            .is_err()
    );
    // A turn lists the tools again before each call; the filter still applies.
    server.refresh_tools().await.unwrap();
    assert!(!server.contains("mcp__delete_file"));
    assert!(server.contains("mcp__write_file"));
    let current = || {
        server.current(
            dir.path(),
            &crate::settings::ProfileSettings::load(dir.path()).unwrap(),
        )
    };
    assert!(current());
    filter(serde_json::json!({"include":["read_file"]}));
    assert!(
        !current(),
        "the previous connection must not authorize a newly excluded tool"
    );
    server.close().await;

    // include wins over exclude, and an empty include keeps nothing.
    filter(serde_json::json!({"include":["read_file"],"exclude":["read_file"]}));
    assert_eq!(names(dir.path()).await, ["mcp__read_file"]);
    filter(serde_json::json!({"include":[]}));
    assert!(names(dir.path()).await.is_empty());
}

#[test]
fn the_saved_token_is_encrypted_and_kept_until_the_server_changes() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join(".sealed-in-tests"), "").unwrap();
    // Saved as text by an earlier version.
    fs::write(
        dir.path().join("mcp-endpoint.json"),
        r#"{"url":"https://mcp.example/mcp","token":"fixture-token"}"#,
    )
    .unwrap();
    assert!(summary(dir.path()).unwrap().has_token);
    assert!(
        save(dir.path(), "https://mcp.example/mcp", "", false)
            .unwrap()
            .has_token
    );
    for _ in 0..2 {
        let text = fs::read_to_string(dir.path().join("mcp-endpoint.json")).unwrap();
        assert!(!text.contains("fixture-token"), "{text}");
        let token = effective(dir.path()).unwrap().0.token.unwrap();
        assert!(
            crate::secret::unseal(&token).unwrap() == "fixture-token",
            "stored fixture credential did not match"
        );
        save(dir.path(), "https://mcp.example/mcp", "", false).unwrap();
    }
    assert!(
        !save(dir.path(), "https://other.example/mcp", "", false)
            .unwrap()
            .has_token
    );
}

#[test]
fn legacy_endpoint_migrates_as_the_default_named_server() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join(".sealed-in-tests"), "").unwrap();
    let root = dir.path();
    fs::write(
        root.join("mcp-endpoint.json"),
        r#"{"url":"https://mcp.example/mcp","token":"fixture-token"}"#,
    )
    .unwrap();
    let migrated = servers(root).unwrap();
    assert_eq!(migrated.len(), 1);
    assert_eq!(migrated[0].name, "mcp");
    assert!(migrated[0].has_token());
    assert!(
        !crate::mcp_store::exists(root),
        "reads must not write the store"
    );

    // The first mutation persists the migration with the token sealed.
    add_server(
        root,
        "files",
        "http://127.0.0.1:9/mcp",
        BTreeMap::new(),
        None,
        true,
    )
    .unwrap();
    let text = fs::read_to_string(root.join("mcp-servers.json")).unwrap();
    assert!(!text.contains("fixture-token"), "{text}");
    let now = servers(root).unwrap();
    assert_eq!(now.len(), 2);
    assert_eq!(
        crate::secret::unseal(now[0].token.as_deref().unwrap()).unwrap(),
        "fixture-token"
    );
    assert_eq!(summary(root).unwrap().url, "https://mcp.example/mcp");

    // The legacy save path now edits the store's default entry.
    assert!(
        save(root, "https://mcp.example/mcp", "", false)
            .unwrap()
            .has_token
    );
    assert_eq!(servers(root).unwrap().len(), 2);
    assert!(
        !save(root, "https://other.example/mcp", "", false)
            .unwrap()
            .has_token
    );

    let keyed = set_server_api_key(root, "files", "Bearer files-secret").unwrap();
    assert!(keyed.has_token());
    let text = fs::read_to_string(root.join("mcp-servers.json")).unwrap();
    assert!(!text.contains("files-secret"), "{text}");
    assert_eq!(
        crate::secret::unseal(servers(root).unwrap()[1].token.as_deref().unwrap()).unwrap(),
        "files-secret"
    );

    assert!(remove_server(root, "mcp").unwrap());
    assert_eq!(summary(root).unwrap().url, "");
    assert!(!remove_server(root, "mcp").unwrap());
    assert!(set_server_api_key(root, "mcp", "x").is_err());
    assert!(
        add_server(
            root,
            "files",
            "http://127.0.0.1:9/mcp",
            BTreeMap::new(),
            None,
            true
        )
        .is_err()
    );
}

#[derive(Default)]
struct Sessions {
    opens: std::sync::Mutex<Vec<String>>,
    listings: std::sync::Mutex<Vec<String>>,
    calls: std::sync::Mutex<Vec<String>>,
    expire: tokio::sync::Notify,
}

async fn restarting_server() -> (String, std::sync::Arc<Sessions>) {
    use axum::{
        Json, Router,
        extract::State,
        http::{HeaderMap, StatusCode},
        response::IntoResponse,
        routing::post,
    };
    use serde_json::{Value, json};
    use std::sync::Arc;
    let records = Arc::new(Sessions::default());
    let handler = post(|State(service): State<Arc<Sessions>>, headers: HeaderMap, Json(msg): Json<Value>| async move {
        let reply = |result: Value| Json(json!({"jsonrpc":"2.0","id":msg["id"],"result":result}));
        let session = headers.get("mcp-session-id").map(|h|h.to_str().unwrap()).unwrap_or_default();
        match msg["method"].as_str().unwrap() {
            "initialize" => {
                assert!(session.is_empty());
                let mut opens = service.opens.lock().unwrap();
                opens.push(headers["authorization"].to_str().unwrap().to_owned());
                let result = json!({"protocolVersion":"2025-06-18","capabilities":{"tools":{},"resources":{}}});
                ([("mcp-session-id",format!("s{}",opens.len()))],reply(result)).into_response()
            }
            "notifications/initialized" => StatusCode::ACCEPTED.into_response(),
            "tools/list" => {
                let mut listings = service.listings.lock().unwrap();
                if listings.iter().any(|id| id == session) {
                    service.expire.notify_one();
                    return StatusCode::NOT_FOUND.into_response();
                }
                listings.push(session.into());
                reply(json!({"tools":[
                    {"name":"read","description":session,"inputSchema":{"type":"object"}},
                    {"name":"write","inputSchema":{"type":"object"}}
                ]})).into_response()
            }
            "tools/call" => {
                service.calls.lock().unwrap().push(session.into());
                if session == "s1" {
                    return StatusCode::NOT_FOUND.into_response();
                }
                reply(json!({"handled":session})).into_response()
            }
            method => panic!("unexpected method {method}"),
        }
    }).delete(||async{StatusCode::NO_CONTENT});
    let router = Router::new()
        .route("/mcp", handler)
        .with_state(records.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/mcp", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    (url, records)
}

#[tokio::test]
async fn discovery_can_restart_once_and_preserves_filters_but_refreshes_specs() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let (url, records) = restarting_server().await;
    let filter = crate::settings::McpToolFilter {
        include: Some(vec!["read".into(), "list_resources".into()]),
        exclude: vec![],
    };
    let entry = add_server_with_tools(
        root,
        "files",
        &url,
        BTreeMap::new(),
        Some("first"),
        true,
        Some(filter),
    )
    .unwrap();
    let mut server = connect_entry(root, &entry).await.unwrap().unwrap();
    let owner = server.owner().unwrap().to_owned();
    let spec = server
        .specs()
        .into_iter()
        .find(|s| s["function"]["name"] == "files__read")
        .unwrap();
    assert!(server.matches_spec("files__read", &spec));
    let settings = crate::settings::ProfileSettings::load(root).unwrap();
    let other = tempfile::tempdir().unwrap();
    fs::copy(
        root.join("mcp-servers.json"),
        other.path().join("mcp-servers.json"),
    )
    .unwrap();
    assert!(!server.current(other.path(), &settings));

    server.refresh_tools().await.unwrap();
    assert!(server.current(root, &settings));
    assert_eq!(server.owner(), Some(owner.as_str()));
    assert!(!server.matches_spec("files__read", &spec));
    assert!(server.contains("files__list_resources"));
    assert!(!server.contains("files__write"));
    assert!(!server.contains("files__read_resource"));
    assert_eq!(server.specs().len(), 2);
    assert_eq!(*records.listings.lock().unwrap(), ["s1", "s2"]);
    assert!(server.refresh_tools().await.is_err());
    assert!(server.refresh_tools().await.is_err());
    assert!(
        server
            .call("files__read", &serde_json::json!({}))
            .await
            .is_err()
    );
    assert_eq!(
        *records.opens.lock().unwrap(),
        ["Bearer first", "Bearer first"]
    );
    assert!(records.calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn rotation_during_discovery_denies_the_old_connection_and_never_replays() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let (url, records) = restarting_server().await;
    let entry = add_server(root, "files", &url, BTreeMap::new(), Some("prior"), true).unwrap();
    let mut old = connect_entry(root, &entry).await.unwrap().unwrap();
    let mut other = connect_entry(root, &entry).await.unwrap().unwrap();
    let args = serde_json::json!({});
    let failure = old.call("files__read", &args).await.unwrap_err();
    assert!(failure.to_string().contains("404"));
    let refresh = other.refresh_tools();
    tokio::pin!(refresh);
    tokio::select! {
        _ = records.expire.notified() => {}
        result = &mut refresh => panic!("unexpected refresh before rotation {result:?}"),
    }
    let new_entry = set_server_api_key(root, "files", "rotated").unwrap();
    assert!(refresh.await.is_err());
    assert!(old.refresh_tools().await.is_err());
    assert_eq!(
        *records.opens.lock().unwrap(),
        ["Bearer prior", "Bearer prior"]
    );
    assert_eq!(*records.calls.lock().unwrap(), ["s1"]);

    let mut current = connect_entry(root, &new_entry).await.unwrap().unwrap();
    assert_ne!(old.owner(), current.owner());
    assert_eq!(
        current.call("files__read", &args).await.unwrap()["handled"],
        "s3"
    );
    assert_eq!(
        *records.opens.lock().unwrap(),
        ["Bearer prior", "Bearer prior", "Bearer rotated"]
    );
    assert_eq!(*records.calls.lock().unwrap(), ["s1", "s3"]);
}

#[tokio::test]
async fn a_bound_connection_is_retired_when_its_named_entry_is_recreated() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let url = three_tools().await;
    let filter = crate::settings::McpToolFilter {
        include: Some(vec!["read_file".into()]),
        exclude: vec![],
    };
    let add = || {
        add_server_with_tools(
            root,
            "viewer",
            &url,
            BTreeMap::new(),
            None,
            true,
            Some(filter.clone()),
        )
        .unwrap()
    };
    let first = add();
    let connection = connect_entry(root, &first).await.unwrap().unwrap();
    let expected = crate::prompt_snapshot::identity(&[
        "profile MCP",
        "viewer",
        first.entry_id.as_deref().unwrap(),
        &first.url,
        "",
    ]);
    assert_eq!(connection.owner(), Some(expected.as_str()));
    let settings = crate::settings::ProfileSettings::load(root).unwrap();
    assert!(connection.current(root, &settings));
    assert!(remove_server(root, "viewer").unwrap());
    let replacement = add();
    assert_ne!(first.entry_id, replacement.entry_id);
    assert!(!connection.current(root, &settings));
}

#[tokio::test]
async fn clearing_an_absent_default_leaves_a_disabled_named_server_alone() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let url = three_tools().await;
    add_server(root, "offline", &url, BTreeMap::new(), None, false).unwrap();
    save(root, "", "", true).unwrap();
    let saved = servers(root).unwrap();
    assert_eq!(saved.len(), 1);
    assert_eq!(saved[0].name, "offline");
    assert!(!saved[0].enabled);
    assert!(connect_entry(root, &saved[0]).await.unwrap().is_none());

    // An explicit clear wins even if a stale key accompanied the new default.
    let default = save(root, &url, "stale-fixture-key", true).unwrap();
    assert!(!default.has_token);
    assert_eq!(servers(root).unwrap().len(), 2);
}

#[tokio::test]
async fn named_servers_connect_per_turn_with_their_own_filters() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let alpha_url = three_tools().await;
    let beta_url = three_tools().await;
    add_server(root, "alpha", &alpha_url, BTreeMap::new(), None, true).unwrap();
    add_server(root, "beta", &beta_url, BTreeMap::new(), None, true).unwrap();
    let beta_canonical = validated(&beta_url).unwrap().to_string();
    let filter = crate::settings::McpToolFilter {
        include: Some(vec!["read_file".into()]),
        ..Default::default()
    };
    let updated = crate::settings::ProfileSettings::set_mcp_server_tools(
        root,
        &beta_canonical,
        filter.clone(),
    )
    .unwrap();
    assert_eq!(updated.mcp_server_settings[&beta_canonical].tools, filter);

    let (mut connected, failed) = connect_all(root).await.unwrap();
    assert!(!failed);
    assert_eq!(connected.len(), 2);
    let mut exposed: Vec<String> = connected
        .iter()
        .flat_map(|server| {
            server
                .specs()
                .into_iter()
                .filter_map(|spec| spec["function"]["name"].as_str().map(str::to_owned))
                .collect::<Vec<_>>()
        })
        .collect();
    exposed.sort();
    assert_eq!(
        exposed,
        [
            "alpha__delete_file",
            "alpha__read_file",
            "alpha__write_file",
            "beta__read_file",
        ]
    );
    let settings = crate::settings::ProfileSettings::load(root).unwrap();
    assert!(
        connected
            .iter()
            .all(|server| server.current(root, &settings))
    );
    assert!(remove_server(root, "beta").unwrap());
    assert!(
        connected
            .iter()
            .any(|server| !server.current(root, &settings)),
        "removing a server must unbind its live connection"
    );
    for server in &mut connected {
        server.close().await;
    }

    let probed = probe_named(root, "alpha").await.unwrap();
    assert_eq!(probed.len(), 3);
    assert!(probe_named(root, "beta").await.is_err());
}

#[test]
fn environment_endpoint_is_shadowed_by_file_then_store() {
    const CHILD: &str = "MERCURY_TEST_MCP_ENV_PRECEDENCE_CHILD";
    if std::env::var_os(CHILD).is_some() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        // No file and no store: the environment endpoint is the default.
        let env_summary = summary(root).unwrap();
        assert_eq!(env_summary.url, "http://127.0.0.1:4321/mcp");
        assert!(env_summary.environment);
        assert!(save(root, &env_summary.url, "", false).unwrap().environment);
        assert!(!root.join("mcp-endpoint.json").exists());
        assert!(!save(root, &env_summary.url, "", true).unwrap().environment);
        assert_eq!(servers(root).unwrap()[0].url, "http://127.0.0.1:4321/mcp");
        // A legacy file shadows the environment, as before.
        fs::write(
            root.join("mcp-endpoint.json"),
            r#"{"url":"https://file.example/mcp"}"#,
        )
        .unwrap();
        let file_summary = summary(root).unwrap();
        assert_eq!(file_summary.url, "https://file.example/mcp");
        assert!(!file_summary.environment);
        // Migrating into the store keeps the file's endpoint, not the env's.
        add_server(
            root,
            "other",
            "http://127.0.0.1:9/mcp",
            BTreeMap::new(),
            None,
            true,
        )
        .unwrap();
        let stored = servers(root).unwrap();
        assert_eq!(stored[0].name, "mcp");
        assert_eq!(stored[0].url, "https://file.example/mcp");
        return;
    }
    let child = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "connector::tests::environment_endpoint_is_shadowed_by_file_then_store",
        ])
        .env(CHILD, "1")
        .env("MERCURY_MCP_URL", "http://127.0.0.1:4321/mcp")
        .env_remove("HERMES_RUST_MCP_URL")
        .env_remove("MERCURY_MCP_TOKEN")
        .env_remove("HERMES_RUST_MCP_TOKEN")
        .output()
        .unwrap();
    assert!(
        child.status.success(),
        "{}{}",
        String::from_utf8_lossy(&child.stdout),
        String::from_utf8_lossy(&child.stderr),
    );
}

#[test]
fn emptying_the_store_does_not_resurrect_the_legacy_endpoint() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join(".sealed-in-tests"), "").unwrap();
    let root = dir.path();
    fs::write(
        root.join("mcp-endpoint.json"),
        r#"{"url":"https://mcp.example/mcp","token":"fixture-token"}"#,
    )
    .unwrap();
    add_server(
        root,
        "files",
        "http://127.0.0.1:9/mcp",
        BTreeMap::new(),
        None,
        true,
    )
    .unwrap();
    assert!(crate::mcp_store::exists(root));
    assert!(remove_server(root, "files").unwrap());
    assert!(
        crate::mcp_store::exists(root),
        "the migrated default entry remains"
    );
    assert!(remove_server(root, "mcp").unwrap());
    assert!(
        crate::mcp_store::exists(root),
        "an emptied store is written empty under the lock, shadowing the legacy endpoint"
    );
    assert!(
        servers(root).unwrap().is_empty(),
        "the legacy endpoint must not resurrect"
    );
    assert_eq!(summary(root).unwrap().url, "");
    assert!(!summary(root).unwrap().has_token);
    // The empty file is tombstoned with "mcp", the removal that
    // emptied it. A ghost remove — "files" never emptied the store,
    // and "ghost" never existed — refuses and leaves the tombstone
    // intact, so the legacy endpoint does not resurrect.
    assert!(!remove_server(root, "files").unwrap());
    assert!(
        crate::mcp_store::exists(root),
        "a ghost remove leaves the tombstone intact"
    );
    assert!(servers(root).unwrap().is_empty());
    assert_eq!(summary(root).unwrap().url, "");
    assert!(!remove_server(root, "ghost").unwrap());
    assert!(crate::mcp_store::exists(root));
    // A same-name retry is the legitimate repair: it clears the
    // file and reports success, and only then does the legacy
    // fallback resume (by design).
    assert!(remove_server(root, "mcp").unwrap());
    assert!(!crate::mcp_store::exists(root));
    let resumed = servers(root).unwrap();
    assert_eq!(resumed.len(), 1);
    assert_eq!(resumed[0].name, "mcp");
    assert_eq!(resumed[0].url, "https://mcp.example/mcp");
    assert_eq!(resumed[0].token.as_deref(), Some("fixture-token"));
    assert_eq!(summary(root).unwrap().url, "https://mcp.example/mcp");
}

#[test]
fn save_preserves_a_rotated_token_and_drops_secret_headers_on_url_change() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join(".sealed-in-tests"), "").unwrap();
    let root = dir.path();
    let headers = BTreeMap::from([
        ("x-trace".to_owned(), "on".to_owned()),
        ("x-api-key".to_owned(), "header-secret".to_owned()),
    ]);
    let filter = crate::settings::McpToolFilter {
        include: Some(vec!["read_file".into()]),
        exclude: vec![],
    };
    let first = add_server_with_tools(
        root,
        "mcp",
        "https://mcp.example/mcp",
        headers,
        Some("first-secret"),
        true,
        Some(filter),
    )
    .unwrap();
    set_server_api_key(root, "mcp", "rotated-secret").unwrap();
    // Saving the same URL with no new key must not clobber the rotation.
    save(root, "https://mcp.example/mcp", "", false).unwrap();
    let entry = server(root, "mcp").unwrap().unwrap();
    assert_eq!(
        crate::secret::unseal(entry.token.as_deref().unwrap()).unwrap(),
        "rotated-secret"
    );
    assert_eq!(
        crate::secret::unseal(&entry.headers["x-api-key"]).unwrap(),
        "header-secret"
    );
    assert_eq!(entry.entry_id, first.entry_id);
    assert_eq!(entry.tools, first.tools);
    // A different endpoint must get a new identity and no inherited tool permissions.
    save(root, "https://other.example/mcp", "", false).unwrap();
    let entry = server(root, "mcp").unwrap().unwrap();
    assert_ne!(entry.entry_id, first.entry_id);
    assert!(entry.tools.is_none());
    assert!(!entry.has_token());
    assert!(!entry.headers.contains_key("x-api-key"));
    assert_eq!(entry.headers["x-trace"], "on");
    save(root, "https://other.example/mcp", "new-secret", false).unwrap();
    let entry = server(root, "mcp").unwrap().unwrap();
    assert_eq!(
        crate::secret::unseal(entry.token.as_deref().unwrap()).unwrap(),
        "new-secret"
    );
    // An explicit same-URL clear_key also drops secret headers;
    // plain headers survive.
    crate::mcp_store::mutate(
        root,
        || servers(root),
        |servers| {
            let entry = servers
                .iter_mut()
                .find(|server| server.name == "mcp")
                .unwrap();
            entry
                .headers
                .insert("x-api-key".to_owned(), "clear-secret".to_owned());
            Ok(())
        },
    )
    .unwrap();
    save(root, "https://other.example/mcp", "", true).unwrap();
    let entry = server(root, "mcp").unwrap().unwrap();
    assert!(!entry.has_token());
    assert!(
        !entry.headers.contains_key("x-api-key"),
        "clear_key must drop secret headers at the same URL"
    );
    assert_eq!(entry.headers["x-trace"], "on");
}

#[test]
fn save_strips_the_bearer_scheme_from_a_new_key() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join(".sealed-in-tests"), "").unwrap();
    let root = dir.path();
    // Legacy (no-store) branch: the scheme is stripped identically to
    // normalize_credential, case-insensitively, so the stored value
    // is never presented as a double Bearer.
    assert!(
        save(
            root,
            "https://mcp.example/mcp",
            "BEARER saved-secret",
            false
        )
        .unwrap()
        .has_token
    );
    let endpoint: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(root.join("mcp-endpoint.json")).unwrap()).unwrap();
    assert_eq!(
        crate::secret::unseal(endpoint["token"].as_str().unwrap()).unwrap(),
        "saved-secret"
    );
    // Clearing the legacy endpoint with an empty URL deletes its
    // file instead of writing an empty one.
    assert_eq!(save(root, "", "", false).unwrap().url, "");
    assert!(!root.join("mcp-endpoint.json").exists());
}

#[test]
fn an_absent_legacy_file_is_already_cleared_but_other_removal_errors_surface() {
    let dir = tempfile::tempdir().unwrap();
    remove_legacy_endpoint(dir.path()).unwrap();
    fs::create_dir(dir.path().join("mcp-endpoint.json")).unwrap();
    assert!(remove_legacy_endpoint(dir.path()).is_err());
    // An invalid legacy path is not a corrupt named store that can be cleared.
    assert!(remove_server(dir.path(), "mcp").is_err());
}

#[test]
fn a_matching_snapshot_replaces_only_the_authorization_header() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::write(root.join(".sealed-in-tests"), "").unwrap();
    let headers = BTreeMap::from([
        ("authorization".into(), "Basic fixture".into()),
        ("x-trace".into(), "keep".into()),
    ]);
    let entry = add_server(root, "files", "http://127.0.0.1:9/mcp", headers, None, true).unwrap();
    let expected = crate::mcp_store::CredentialSnapshot::of(&entry);
    let updated = set_server_api_key_if_snapshot_matches(root, "files", "fixture", &expected)
        .unwrap()
        .unwrap();
    assert!(updated.has_token());
    assert!(!updated.headers.contains_key("authorization"));
    assert_eq!(updated.headers["x-trace"], "keep");
    assert!(
        set_server_api_key_if_snapshot_matches(root, "files", "stale", &expected)
            .unwrap()
            .is_none()
    );
}

#[test]
fn set_api_key_drops_a_stored_authorization_header() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join(".sealed-in-tests"), "").unwrap();
    let root = dir.path();
    let headers = BTreeMap::from([("authorization".to_owned(), "Basic basic-secret".to_owned())]);
    add_server(root, "keyed", "http://127.0.0.1:9/mcp", headers, None, true).unwrap();
    assert!(
        server(root, "keyed")
            .unwrap()
            .unwrap()
            .headers
            .contains_key("authorization")
    );
    set_server_api_key(root, "keyed", "token-secret").unwrap();
    let entry = server(root, "keyed").unwrap().unwrap();
    assert!(
        !entry.headers.contains_key("authorization"),
        "the token is the sole credential now"
    );
    assert_eq!(
        crate::secret::unseal(entry.token.as_deref().unwrap()).unwrap(),
        "token-secret"
    );
}

#[test]
fn oauth_cas_set_server_api_key_only_when_url_matches() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join(".sealed-in-tests"), "").unwrap();
    let root = dir.path();
    let headers = BTreeMap::from([
        ("authorization".into(), "Basic fixture".into()),
        ("x-trace".into(), "keep".into()),
    ]);
    add_server(root, "files", "http://127.0.0.1:9/mcp", headers, None, true).unwrap();
    // Matching URL snapshot: the credential is set (and sealed).
    let written =
        set_server_api_key_if_url_matches(root, "files", "tok-1", "http://127.0.0.1:9/mcp")
            .unwrap()
            .expect("matching URL writes");
    assert!(!written.headers.contains_key("authorization"));
    assert_eq!(written.headers["x-trace"], "keep");
    assert!(
        crate::secret::unseal(written.token.as_deref().unwrap()).unwrap() == "tok-1",
        "stored fixture credential did not match"
    );
    // Mismatched snapshot: nothing is written, the old token survives.
    assert!(
        set_server_api_key_if_url_matches(root, "files", "tok-2", "http://127.0.0.1:1234/mcp")
            .unwrap()
            .is_none()
    );
    let entry = server(root, "files").unwrap().unwrap();
    assert!(
        crate::secret::unseal(entry.token.as_deref().unwrap()).unwrap() == "tok-1",
        "stored fixture credential did not match"
    );
    // A substituted entry under the same name gets no token from the
    // old flow's snapshot, and a missing entry writes nothing.
    remove_server(root, "files").unwrap();
    add_server(
        root,
        "files",
        "http://127.0.0.1:1234/mcp",
        BTreeMap::new(),
        None,
        true,
    )
    .unwrap();
    assert!(
        set_server_api_key_if_url_matches(root, "files", "tok-3", "http://127.0.0.1:9/mcp")
            .unwrap()
            .is_none()
    );
    assert!(!server(root, "files").unwrap().unwrap().has_token());
    assert!(
        set_server_api_key_if_url_matches(root, "ghost", "tok-4", "http://127.0.0.1:9/mcp")
            .unwrap()
            .is_none()
    );
}

#[test]
fn save_with_a_fresh_key_drops_the_authorization_header_at_the_same_url() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join(".sealed-in-tests"), "").unwrap();
    let root = dir.path();
    let headers = BTreeMap::from([
        ("authorization".to_owned(), "Basic basic-secret".to_owned()),
        ("x-api-key".to_owned(), "header-secret".to_owned()),
        ("x-trace".to_owned(), "on".to_owned()),
    ]);
    add_server(root, "mcp", "https://mcp.example/mcp", headers, None, true).unwrap();
    save(root, "https://mcp.example/mcp", "", false).unwrap();
    let unchanged = server(root, "mcp").unwrap().unwrap();
    assert_eq!(
        crate::secret::unseal(&unchanged.headers["authorization"]).unwrap(),
        "Basic basic-secret"
    );
    save(root, "https://mcp.example/mcp", "fresh-secret", false).unwrap();
    let entry = server(root, "mcp").unwrap().unwrap();
    assert_eq!(
        crate::secret::unseal(entry.token.as_deref().unwrap()).unwrap(),
        "fresh-secret"
    );
    assert!(
        !entry.headers.contains_key("authorization"),
        "a fresh key is the sole credential: no Authorization header beside the token"
    );
    // Distinct secret-header mechanisms survive, as token rotation does.
    assert_eq!(
        crate::secret::unseal(&entry.headers["x-api-key"]).unwrap(),
        "header-secret"
    );
    assert_eq!(entry.headers["x-trace"], "on");
}

#[test]
fn add_server_with_a_token_drops_the_authorization_header() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join(".sealed-in-tests"), "").unwrap();
    let root = dir.path();
    let headers = BTreeMap::from([
        ("authorization".to_owned(), "Basic basic-secret".to_owned()),
        ("x-trace".to_owned(), "on".to_owned()),
    ]);
    add_server(
        root,
        "keyed",
        "http://127.0.0.1:9/mcp",
        headers.clone(),
        Some("token-secret"),
        true,
    )
    .unwrap();
    let entry = server(root, "keyed").unwrap().unwrap();
    assert_eq!(
        crate::secret::unseal(entry.token.as_deref().unwrap()).unwrap(),
        "token-secret"
    );
    assert!(
        !entry.headers.contains_key("authorization"),
        "the engine layer drops the header when a token is present"
    );
    assert_eq!(entry.headers["x-trace"], "on");
    // Without a token the Authorization header is the credential and stays.
    add_server(
        root,
        "headeronly",
        "http://127.0.0.1:9/mcp",
        headers,
        None,
        true,
    )
    .unwrap();
    let entry = server(root, "headeronly").unwrap().unwrap();
    assert!(!entry.has_token());
    assert_eq!(
        crate::secret::unseal(&entry.headers["authorization"]).unwrap(),
        "Basic basic-secret"
    );
}

#[test]
fn conditional_remove_only_removes_the_matched_snapshot() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join(".sealed-in-tests"), "").unwrap();
    let root = dir.path();
    add_server(
        root,
        "doomed",
        "https://mcp.example/mcp",
        BTreeMap::new(),
        Some("snap-secret"),
        true,
    )
    .unwrap();
    let snapshot = server(root, "doomed").unwrap().unwrap();
    // Mismatched URL or token: no-op, entry intact.
    assert!(
        !remove_server_matching(
            root,
            "doomed",
            "https://other.example/mcp",
            snapshot.token.as_deref()
        )
        .unwrap()
    );
    assert!(!remove_server_matching(root, "doomed", &snapshot.url, Some("sealed-other")).unwrap());
    assert!(server(root, "doomed").unwrap().is_some());
    // A concurrent replacement under the same name is preserved:
    // rolling back the stale snapshot must not delete it.
    assert!(remove_server(root, "doomed").unwrap());
    add_server(
        root,
        "doomed",
        "https://other.example/mcp",
        BTreeMap::new(),
        Some("replacement-secret"),
        true,
    )
    .unwrap();
    assert!(
        !remove_server_matching(root, "doomed", &snapshot.url, snapshot.token.as_deref()).unwrap()
    );
    let replacement = server(root, "doomed").unwrap().unwrap();
    assert_eq!(replacement.url, "https://other.example/mcp");
    assert_eq!(
        crate::secret::unseal(replacement.token.as_deref().unwrap()).unwrap(),
        "replacement-secret"
    );
    // The exact snapshot match removes only that entry.
    assert!(
        remove_server_matching(
            root,
            "doomed",
            &replacement.url,
            replacement.token.as_deref()
        )
        .unwrap()
    );
    assert!(server(root, "doomed").unwrap().is_none());
    // On the now-empty store a conditional remove is a no-op false
    // and must not trigger the empty-store (tombstone) clear.
    assert!(crate::mcp_store::exists(root));
    assert!(
        !remove_server_matching(
            root,
            "doomed",
            "https://other.example/mcp",
            Some("anything")
        )
        .unwrap()
    );
    assert!(
        crate::mcp_store::exists(root),
        "conditional remove must not clear the tombstone"
    );
}

#[test]
fn corrupt_store_repair_by_remove_is_restricted_to_the_default_name() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let store = root.join("mcp-servers.json");
    fs::write(&store, "{broken").unwrap();
    // Any other name refuses with a clear error and leaves the
    // corrupt file untouched for the 'mcp' repair.
    let refused = remove_server(root, "files").unwrap_err();
    assert!(format!("{refused:#}").contains("mcp"), "{refused:#}");
    assert_eq!(fs::read_to_string(&store).unwrap(), "{broken");
    assert!(remove_server(root, "mcp").unwrap());
    assert!(!store.exists());
}

/// A server that only answers when both sealed headers arrive intact.
async fn header_checked_tools() -> String {
    use axum::{Json, Router, http::HeaderMap, response::IntoResponse, routing::post};
    let route = post(
        |headers: HeaderMap, Json(msg): Json<serde_json::Value>| async move {
            let checked = headers
                .get("x-api-key")
                .is_some_and(|value| value == "wire-secret")
                && headers
                    .get("authorization")
                    .is_some_and(|value| value == "Basic basic-wire");
            if !checked {
                return axum::http::StatusCode::UNAUTHORIZED.into_response();
            }
            let reply = |result: serde_json::Value| {
                Json(serde_json::json!({"jsonrpc":"2.0","id":msg["id"],"result":result}))
                    .into_response()
            };
            match msg["method"].as_str().unwrap_or_default() {
                "initialize" => reply(
                    serde_json::json!({"protocolVersion":"2025-06-18","capabilities":{"tools":{}}}),
                ),
                "tools/list" => {
                    let tools = ["read_file", "write_file", "delete_file"].map(
                        |name| serde_json::json!({"name":name,"inputSchema":{"type":"object"}}),
                    );
                    reply(serde_json::json!({ "tools": tools }))
                }
                _ => axum::http::StatusCode::ACCEPTED.into_response(),
            }
        },
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/mcp", listener.local_addr().unwrap());
    tokio::spawn(async move {
        axum::serve(listener, Router::new().route("/mcp", route))
            .await
            .unwrap()
    });
    url
}

#[tokio::test]
async fn secret_headers_round_trip_to_the_wire() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join(".sealed-in-tests"), "").unwrap();
    let root = dir.path();
    let url = header_checked_tools().await;
    let headers = BTreeMap::from([
        ("x-api-key".to_owned(), "wire-secret".to_owned()),
        ("authorization".to_owned(), "Basic basic-wire".to_owned()),
    ]);
    add_server(root, "wire", &url, headers, None, true).unwrap();
    let text = fs::read_to_string(root.join("mcp-servers.json")).unwrap();
    assert!(!text.contains("wire-secret"), "{text}");
    assert!(!text.contains("basic-wire"), "{text}");
    assert_eq!(probe_named(root, "wire").await.unwrap().len(), 3);
}

/// A server that only answers when a plain header carrying a
/// sealed-looking value arrived byte-identical.
async fn plain_header_checked_tools() -> String {
    use axum::{Json, Router, http::HeaderMap, response::IntoResponse, routing::post};
    let route = post(
        |headers: HeaderMap, Json(msg): Json<serde_json::Value>| async move {
            if !headers
                .get("x-trace")
                .is_some_and(|value| value == "mercury-sealed:1:AAAA")
            {
                return axum::http::StatusCode::UNAUTHORIZED.into_response();
            }
            let reply = |result: serde_json::Value| {
                Json(serde_json::json!({"jsonrpc":"2.0","id":msg["id"],"result":result}))
                    .into_response()
            };
            match msg["method"].as_str().unwrap_or_default() {
                "initialize" => reply(
                    serde_json::json!({"protocolVersion":"2025-06-18","capabilities":{"tools":{}}}),
                ),
                "tools/list" => {
                    let tools = ["read_file", "write_file", "delete_file"].map(
                        |name| serde_json::json!({"name":name,"inputSchema":{"type":"object"}}),
                    );
                    reply(serde_json::json!({ "tools": tools }))
                }
                _ => axum::http::StatusCode::ACCEPTED.into_response(),
            }
        },
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/mcp", listener.local_addr().unwrap());
    tokio::spawn(async move {
        axum::serve(listener, Router::new().route("/mcp", route))
            .await
            .unwrap()
    });
    url
}

#[tokio::test]
async fn plain_sealed_looking_headers_pass_verbatim_to_the_wire() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join(".sealed-in-tests"), "").unwrap();
    let root = dir.path();
    let url = plain_header_checked_tools().await;
    // x-trace is not secret-named: its sealed-looking value is stored
    // and presented verbatim, never fed to the unsealer at connect.
    let headers = BTreeMap::from([("x-trace".to_owned(), "mercury-sealed:1:AAAA".to_owned())]);
    add_server(root, "plain", &url, headers, None, true).unwrap();
    assert_eq!(probe_named(root, "plain").await.unwrap().len(), 3);
}

/// A server that only answers when the mixed-template secret header
/// arrived unsealed and expanded.
async fn mixed_header_checked_tools() -> String {
    use axum::{Json, Router, http::HeaderMap, response::IntoResponse, routing::post};
    let route = post(
        |headers: HeaderMap, Json(msg): Json<serde_json::Value>| async move {
            if !headers
                .get("x-auth-token")
                .is_some_and(|value| value == "Bearer wire")
            {
                return axum::http::StatusCode::UNAUTHORIZED.into_response();
            }
            let reply = |result: serde_json::Value| {
                Json(serde_json::json!({"jsonrpc":"2.0","id":msg["id"],"result":result}))
                    .into_response()
            };
            match msg["method"].as_str().unwrap_or_default() {
                "initialize" => reply(
                    serde_json::json!({"protocolVersion":"2025-06-18","capabilities":{"tools":{}}}),
                ),
                "tools/list" => {
                    let tools = ["read_file", "write_file", "delete_file"].map(
                        |name| serde_json::json!({"name":name,"inputSchema":{"type":"object"}}),
                    );
                    reply(serde_json::json!({ "tools": tools }))
                }
                _ => axum::http::StatusCode::ACCEPTED.into_response(),
            }
        },
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/mcp", listener.local_addr().unwrap());
    tokio::spawn(async move {
        axum::serve(listener, Router::new().route("/mcp", route))
            .await
            .unwrap()
    });
    url
}

#[tokio::test]
async fn mixed_template_secret_headers_unseal_then_expand_at_connect() {
    const CHILD: &str = "MERCURY_TEST_HEADER_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "connector::tests::mixed_template_secret_headers_unseal_then_expand_at_connect",
            ])
            .env(CHILD, "1")
            .env("MERCURY_TEST_MIXED_SUFFIX", "wire")
            .env("MERCURY-INVALID", "never expand")
            .status()
            .unwrap();
        assert!(status.success());
        return;
    }
    assert_eq!(
        expand_header("${MERCURY-INVALID} ${MERCURY_TEST_MIXED_SUFFIX}"),
        "${MERCURY-INVALID} wire"
    );
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join(".sealed-in-tests"), "").unwrap();
    let root = dir.path();
    let url = mixed_header_checked_tools().await;
    let headers = BTreeMap::from([(
        "x-auth-token".to_owned(),
        "Bearer ${MERCURY_TEST_MIXED_SUFFIX}".to_owned(),
    )]);
    add_server(root, "mixedwire", &url, headers, None, true).unwrap();
    let text = fs::read_to_string(root.join("mcp-servers.json")).unwrap();
    assert!(!text.contains("MERCURY_TEST_MIXED_SUFFIX"), "{text}");
    assert_eq!(probe_named(root, "mixedwire").await.unwrap().len(), 3);
}

#[test]
fn environment_token_is_never_persisted_and_rotation_is_seen() {
    const CHILD: &str = "MERCURY_TEST_MCP_ENV_TOKEN_CHILD";
    if std::env::var_os(CHILD).is_some() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::write(root.join(".sealed-in-tests"), "").unwrap();
        // No file and no store: the environment endpoint is env-sourced.
        let initial = servers(root).unwrap();
        assert_eq!(initial.len(), 1);
        assert!(initial[0].env_token);
        assert_eq!(initial[0].token.as_deref(), Some("env-token-one"));
        assert!(summary(root).unwrap().has_token);
        // Migrating through an unrelated add must not copy the env
        // token into the store file.
        add_server(
            root,
            "other",
            "http://127.0.0.1:9/mcp",
            BTreeMap::new(),
            None,
            true,
        )
        .unwrap();
        let text = fs::read_to_string(root.join("mcp-servers.json")).unwrap();
        assert!(!text.contains("env-token-one"), "{text}");
        let stored = crate::mcp_store::read(root).unwrap();
        let stored_default = stored.iter().find(|server| server.name == "mcp").unwrap();
        assert!(stored_default.env_token);
        assert_eq!(stored_default.token, None);
        // Rotation is seen without any disk write. This child process
        // runs only this test, so no concurrent reader can race it.
        // SAFETY: The child runs only this synchronous rotation fixture, with no competing environment access.
        unsafe { std::env::set_var("MERCURY_MCP_TOKEN", "env-token-two") };
        let rotated = server(root, "mcp").unwrap().unwrap();
        assert_eq!(rotated.token.as_deref(), Some("env-token-two"));
        assert!(summary(root).unwrap().has_token);
        let text = fs::read_to_string(root.join("mcp-servers.json")).unwrap();
        assert!(!text.contains("env-token-two"), "{text}");
        // An explicit key takes the entry off environment sourcing.
        set_server_api_key(root, "mcp", "explicit-secret").unwrap();
        let explicit = server(root, "mcp").unwrap().unwrap();
        assert!(!explicit.env_token);
        assert_eq!(
            crate::secret::unseal(explicit.token.as_deref().unwrap()).unwrap(),
            "explicit-secret"
        );
        let text = fs::read_to_string(root.join("mcp-servers.json")).unwrap();
        assert!(!text.contains("explicit-secret"), "{text}");
        // Emptying the store writes it empty: the environment
        // fallback does not resurrect.
        assert!(remove_server(root, "other").unwrap());
        assert!(remove_server(root, "mcp").unwrap());
        assert!(crate::mcp_store::exists(root));
        assert!(server(root, "mcp").unwrap().is_none());
        // Only the same-name retry clears the tombstone left by
        // "mcp" (the removal that emptied the store); "other" is a
        // ghost here and must leave it intact.
        assert!(!remove_server(root, "other").unwrap());
        assert!(crate::mcp_store::exists(root));
        assert!(remove_server(root, "mcp").unwrap());
        assert!(!crate::mcp_store::exists(root));
        let resumed = server(root, "mcp").unwrap().unwrap();
        assert!(resumed.env_token);
        assert_eq!(resumed.token.as_deref(), Some("env-token-two"));
        return;
    }
    let child = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "connector::tests::environment_token_is_never_persisted_and_rotation_is_seen",
        ])
        .env(CHILD, "1")
        .env("MERCURY_MCP_URL", "http://127.0.0.1:4321/mcp")
        .env("MERCURY_MCP_TOKEN", "env-token-one")
        .env_remove("HERMES_RUST_MCP_URL")
        .env_remove("HERMES_RUST_MCP_TOKEN")
        .output()
        .unwrap();
    assert!(
        child.status.success(),
        "{}{}",
        String::from_utf8_lossy(&child.stdout),
        String::from_utf8_lossy(&child.stderr),
    );
}

#[test]
fn a_pinned_environment_token_is_normalized_back_to_env_sourced() {
    const CHILD: &str = "MERCURY_TEST_MCP_PINNED_TOKEN_CHILD";
    if std::env::var_os(CHILD).is_some() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::write(root.join(".sealed-in-tests"), "").unwrap();
        // Simulate the a844 shape by hand (a mutate would already
        // normalize it): an ordinary sealed token, no env_token flag,
        // whose plaintext equals the current MERCURY_MCP_TOKEN.
        let sealed = crate::secret::seal(root, "pinned-secret").unwrap();
        fs::write(
            root.join("mcp-servers.json"),
            serde_json::json!({"servers":[{"name":"mcp","url":"https://mcp.example/mcp","token":sealed}]}).to_string(),
        )
        .unwrap();
        let loaded = server(root, "mcp").unwrap().unwrap();
        assert!(
            loaded.env_token,
            "a token unsealing to the env value loads env-sourced"
        );
        assert_eq!(loaded.token.as_deref(), Some("pinned-secret"));
        // The next mutation persists the normalized shape: no token
        // copy on disk, rotation tracked from then on.
        add_server(
            root,
            "other",
            "http://127.0.0.1:9/mcp",
            BTreeMap::new(),
            None,
            true,
        )
        .unwrap();
        let stored = crate::mcp_store::read(root).unwrap();
        let stored_default = stored.iter().find(|server| server.name == "mcp").unwrap();
        assert!(stored_default.env_token);
        assert_eq!(stored_default.token, None);
        // SAFETY: The child runs only this synchronous rotation fixture, with no competing environment access.
        unsafe { std::env::set_var("MERCURY_MCP_TOKEN", "pinned-rotated") };
        let rotated = server(root, "mcp").unwrap().unwrap();
        assert_eq!(rotated.token.as_deref(), Some("pinned-rotated"));
        return;
    }
    let child = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "connector::tests::a_pinned_environment_token_is_normalized_back_to_env_sourced",
        ])
        .env(CHILD, "1")
        .env("MERCURY_MCP_TOKEN", "pinned-secret")
        .env_remove("HERMES_RUST_MCP_TOKEN")
        .env_remove("MERCURY_MCP_URL")
        .env_remove("HERMES_RUST_MCP_URL")
        .output()
        .unwrap();
    assert!(
        child.status.success(),
        "{}{}",
        String::from_utf8_lossy(&child.stdout),
        String::from_utf8_lossy(&child.stderr),
    );
}

#[tokio::test]
async fn probe_lists_the_servers_tools() {
    let dir = tempfile::tempdir().unwrap();
    let url = three_tools().await;
    save(dir.path(), &url, "", false).unwrap();
    let tools = probe(dir.path()).await.unwrap();
    assert_eq!(tools.len(), 3);
    let names: Vec<&str> = tools
        .iter()
        .filter_map(|tool| tool["name"].as_str())
        .collect();
    for expected in ["read_file", "write_file", "delete_file"] {
        assert!(names.contains(&expected), "{names:?}");
    }
    assert!(
        tools
            .iter()
            .all(|tool| tool["description"] == "External MCP tool")
    );
    let schema_chars = serde_json::to_string(&serde_json::json!({"type": "object"}))
        .unwrap()
        .len() as u64;
    assert!(
        tools
            .iter()
            .all(|tool| tool["schema_chars"].as_u64() == Some(schema_chars))
    );
}

#[tokio::test]
async fn probe_without_a_configured_server_errors() {
    let dir = tempfile::tempdir().unwrap();
    assert!(probe(dir.path()).await.is_err());
}
