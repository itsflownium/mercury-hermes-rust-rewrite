//! Configured MCP servers, authorization and diagnostics.
use super::*;

pub(super) async fn oauth_start(gateway: &Arc<Shared>, params: &Value) -> RpcResult {
    let library = gateway.library.clone();
    let root = library.root().to_owned();
    mcp::oauth_start(gateway.mcp_oauth_flows.clone(), root, params).await
}

pub(super) async fn oauth_callback(gateway: &Arc<Shared>, params: &Value) -> RpcResult {
    let library = gateway.library.clone();
    let root = library.root().to_owned();
    mcp::oauth_callback(gateway.mcp_oauth_flows.clone(), root, params).await
}

pub(super) async fn list(library: Library) -> RpcResult {
    let mut servers = Vec::new();
    let root = library.root().to_owned();
    let stored = blocking(move || mercury_engine::connector::servers(&root)).await?;
    servers.extend(stored.iter().map(mcp::summary_row));
    for (plugin, provenance) in blocking(move || plugin_records(library.root())).await? {
        for server in plugin.servers.iter().filter(|kind| *kind != "python") {
            let enabled = plugin.enabled && provenance.state == plugins::ProvenanceState::Trusted;
            servers.push(
                json!({"name":server,"transport":"plugin","args":[],"env":[],"enabled":enabled,
            "source":"plugin","plugin":plugin.name,"provenance":provenance}),
            );
        }
    }
    Ok(json!({"servers":servers}))
}

pub(super) async fn status(library: Library) -> RpcResult {
    // Cached config state only; never connects. Mercury holds no
    // persistent MCP connection (servers connect per turn), so a
    // configured server reports "configured", never "connected".
    let root = library.root().to_owned();
    let (stored, settings, records) = blocking(move || {
        Ok((
            mercury_engine::connector::servers(&root)?,
            ProfileSettings::load(&root)?,
            plugin_records(&root)?,
        ))
    })
    .await?;
    let profile_disabled = !settings.connect_profile_mcp();
    let mut servers: Vec<Value> = stored
        .iter()
        .map(|server| mcp::status_row(server, profile_disabled))
        .collect();
    for (plugin, provenance) in &records {
        for server in plugin.servers.iter().filter(|kind| *kind != "python") {
            let enabled = plugin.enabled && provenance.state == plugins::ProvenanceState::Trusted;
            servers.push(
                json!({"name":server,"transport":"plugin","tools":0,"connected":false,
            "disabled":!enabled,"status":if enabled {"configured"} else {"disabled"},
            "source":"plugin","plugin":plugin.name,"needs_auth":false}),
            );
        }
    }
    Ok(json!({"servers":servers,"checked_at":chrono::Utc::now().timestamp_millis()}))
}

pub(super) async fn test(library: Library, params: &Value) -> RpcResult {
    let name = required_string(params, "name")?.trim().to_owned();
    if name.is_empty() {
        return Err(RpcError::invalid("name is required"));
    }
    // Mercury keeps no live MCP cache to refresh, so `refresh` is
    // accepted for contract shape and every test is a cold probe.
    let _refresh = params["refresh"].as_bool().unwrap_or(false);
    let root = library.root().to_owned();
    let (entry, mcp_enabled, records) = blocking({
        let root = root.clone();
        let name = name.clone();
        move || {
            Ok((
                mercury_engine::connector::server(&root, &name)?,
                ProfileSettings::load(&root)?.connect_profile_mcp(),
                plugin_records(&root)?,
            ))
        }
    })
    .await?;
    if let Some(entry) = &entry
        && (!mcp_enabled || !entry.enabled)
    {
        // A disabled server must not be probed (and must not
        // present its bearer token), matching status reporting.
        return Ok(
            json!({"ok":false,"error":format!("MCP server '{name}' is disabled"),"tools":[],"oauth_needed":false,"oauth_tokens_present":Value::Null}),
        );
    }
    if entry.is_some() {
        // A real handshake or a precise transport failure; success
        // is only reported once the server answered and listed tools.
        let probed = tokio::time::timeout(
            std::time::Duration::from_secs(20),
            mercury_engine::connector::probe_named(&root, &name),
        )
        .await;
        return Ok(match probed {
            Ok(Ok(tools)) => {
                json!({"ok":true,"tools":tools,"oauth_needed":false,"oauth_tokens_present":Value::Null})
            }
            // Static failure text: anyhow chains embed the
            // connector URL and transport detail.
            Ok(Err(_error)) => {
                json!({"ok":false,"error":"MCP server did not answer the probe handshake","tools":[],"oauth_needed":false,"oauth_tokens_present":Value::Null})
            }
            Err(_) => {
                json!({"ok":false,"error":format!("MCP server '{name}' did not answer within 20 seconds"),"tools":[],"oauth_needed":false,"oauth_tokens_present":Value::Null})
            }
        });
    }
    for (plugin, _) in &records {
        if plugin.servers.iter().any(|server| server == &name) {
            // Plugin servers connect per turn through the plugin
            // runtime's admission-checked paths; the gateway has
            // no by-name probe for them, so say so instead of
            // reporting a result it never observed.
            return Ok(json!({"ok":false,
            "error":format!("Server '{name}' is provided by plugin '{}' and cannot be probed by name; it connects per turn through the plugin runtime", plugin.name),
            "tools":[],"oauth_needed":false,"oauth_tokens_present":Value::Null}));
        }
    }
    Err(RpcError::new(
        4064,
        "not_found",
        format!("server '{name}' not found"),
    ))
}
