//! Tool availability and per-session refresh.
use super::*;

pub(super) async fn list(library: Library) -> RpcResult {
    let settings = blocking(move || ProfileSettings::load(library.root())).await?;
    Ok(json!({"toolsets":toolsets(&settings)}))
}

pub(super) async fn show(library: Library, params: &Value) -> RpcResult {
    let mut wanted = optional_string(params, "name")?;
    if wanted.is_none() {
        wanted = optional_string(params, "tool")?;
    }
    if wanted.is_none() {
        wanted = optional_string(params, "id")?;
    }
    let wanted = wanted.map(str::to_owned);
    let settings = blocking(move || ProfileSettings::load(library.root())).await?;
    tool_show(&settings, wanted.as_deref())
}

pub(super) async fn configure(gateway: &Arc<Shared>, params: &Value, peer: &Peer) -> RpcResult {
    let library = gateway.library.clone();
    let action = optional_string(params, "action")?
        .unwrap_or_default()
        .trim()
        .to_lowercase();
    if action != "enable" && action != "disable" {
        return Err(RpcError::invalid(format!("unknown tools action: {action}")));
    }
    let enable = action == "enable";
    let names: Vec<String> = match params.get("names") {
        Some(Value::Array(values)) => values
            .iter()
            .map(|value| {
                value
                    .as_str()
                    .ok_or_else(|| RpcError::invalid("names must be strings"))
                    .map(|name| name.trim())
            })
            .collect::<std::result::Result<Vec<_>, RpcError>>()?
            .into_iter()
            .filter(|name| !name.is_empty())
            .map(str::to_owned)
            .collect(),
        _ => return Err(RpcError::invalid("names must be an array")),
    };
    if names.is_empty() {
        return Err(RpcError::invalid("names required"));
    }
    // profile is accepted for contract shape; this gateway serves one profile.
    let _ = optional_string(params, "profile")?;
    let session_id = optional_string(params, "session_id")?.map(str::to_owned);
    let live = match &session_id {
        Some(id) => Some(
            gateway
                .sessions
                .lock()
                .await
                .get(id)
                .cloned()
                .ok_or_else(|| RpcError::new(4004, "not_found", "Session not found"))?,
        ),
        None => None,
    };
    // MCP targets are `server:tool`; the local granularity is the
    // profile-wide mcp_tools flag, with missing servers reported.
    let known_servers: std::collections::BTreeSet<String> =
        if names.iter().any(|name| name.contains(':')) {
            let root = library.root().to_owned();
            let records = blocking(move || plugin_records(&root)).await?;
            let mut servers: std::collections::BTreeSet<String> = records
                .iter()
                .flat_map(|(plugin, _)| plugin.servers.iter().filter(|kind| *kind != "python"))
                .cloned()
                .collect();
            let root = library.root().to_owned();
            for server in blocking(move || mercury_engine::connector::servers(&root)).await? {
                servers.insert(server.name);
            }
            servers
        } else {
            std::collections::BTreeSet::new()
        };
    let mut changes = serde_json::Map::new();
    let mut changed: Vec<String> = Vec::new();
    let mut missing_servers: Vec<String> = Vec::new();
    for name in &names {
        if let Some(server) = name.split(':').next().filter(|_| name.contains(':')) {
            if known_servers.contains(server) {
                changes.insert("mcp_tools".to_owned(), json!(enable));
                changed.push(name.clone());
            } else if !missing_servers.iter().any(|missing| missing == server) {
                missing_servers.push(server.to_owned());
            }
            continue;
        }
        let Some(key) = tool_setting_key(name) else {
            return Err(RpcError::invalid(format!("Unknown toolset: {name}")));
        };
        changes.insert(key.to_owned(), json!(enable));
        changed.push(name.clone());
    }
    let updated = tokio::task::spawn_blocking(move || ProfileSettings::update(&library, &changes))
        .await
        .map_err(|_| RpcError::internal("Tools update failed"))?
        .map_err(|error| RpcError::invalid(error.to_string()))?;
    missing_servers.sort();
    let enabled_toolsets: Vec<Value> = toolsets(&updated)
        .into_iter()
        .filter(|toolset| toolset["enabled"].as_bool().unwrap_or(false))
        .map(|toolset| toolset["name"].clone())
        .collect();
    let (reset, info) = match &live {
        Some(session) => {
            // A reset only holds once the saved prompt snapshot is
            // cleared at an idle boundary; otherwise the engine
            // would reuse the stale tool list on the next turn.
            let view = lock(&session.view);
            require_idle_context(&view)?;
            drop(view);
            session
                .writer
                .clear_prompt_snapshots()
                .map_err(RpcError::internal)?;
            (true, gateway.snapshot(session, peer, true)["info"].clone())
        }
        None => (false, Value::Null),
    };
    Ok(
        json!({"changed":changed,"enabled_toolsets":enabled_toolsets,"info":info,
    "missing_servers":missing_servers,"reset":reset,"unknown":[]}),
    )
}
