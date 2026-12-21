//! Persisted delegation trees and member filtering.
use super::*;

pub(super) async fn save(library: Library, params: &Value) -> RpcResult {
    // Contract SpawnTreeSaveParams: a nonempty subagents list plus
    // optional session metadata, persisted exactly as upstream writes it.
    let _profile = optional_string(params, "profile")?;
    let session_id = optional_string(params, "session_id")?
        .map(str::trim)
        .unwrap_or_default()
        .to_owned();
    let subagents = match params.get("subagents") {
        Some(value @ Value::Array(items)) if !items.is_empty() => value.clone(),
        _ => return Err(RpcError::invalid("subagents list required")),
    };
    let started_at = spawn_tree_number(params, "started_at")?.filter(|value| *value != 0.0);
    let finished_at = spawn_tree_number(params, "finished_at")?
        .filter(|value| *value != 0.0)
        .unwrap_or_else(|| chrono::Utc::now().timestamp_millis() as f64 / 1000.0);
    let label = optional_string(params, "label")?
        .unwrap_or_default()
        .to_owned();
    let root = library.root().join("spawn-trees");
    blocking(move || {
        save_spawn_tree(
            &root,
            &session_id,
            subagents,
            started_at,
            finished_at,
            &label,
        )
    })
    .await
}

pub(super) async fn list(gateway: &Arc<Shared>, params: &Value, peer: &Peer) -> RpcResult {
    let library = gateway.library.clone();
    let _profile = optional_string(params, "profile")?;
    let session_id = optional_string(params, "session_id")?
        .map(str::trim)
        .unwrap_or_default()
        .to_owned();
    let cross_session = params["cross_session"].as_bool().unwrap_or(false);
    let limit = spawn_tree_limit(params)?;
    let root = library.root().join("spawn-trees");
    let listed =
        blocking(move || Ok(list_spawn_trees(&root, &session_id, cross_session, limit))).await?;
    // Members only ever see snapshots of sessions they may view:
    // a cross-session list must not leak other chats' subagent
    // goals through their saved trees.
    if let Some(actor) = &peer.member
        && let Some(entries) = listed["entries"].as_array()
    {
        let visible: Vec<Value> = entries
            .iter()
            .filter(|entry| {
                entry["session_id"].as_str().is_some_and(|sid| {
                    gateway
                        .library
                        .session(sid)
                        .is_ok_and(|summary| gateway.member_views_session(actor, &summary))
                })
            })
            .cloned()
            .collect();
        return Ok(json!({"entries": visible}));
    }
    Ok(listed)
}

pub(super) async fn load(gateway: &Arc<Shared>, params: &Value, peer: &Peer) -> RpcResult {
    let library = gateway.library.clone();
    let _profile = optional_string(params, "profile")?;
    let path = optional_string(params, "path")?
        .map(str::trim)
        .filter(|path| !path.is_empty())
        .ok_or_else(|| RpcError::invalid("path required"))?
        .to_owned();
    let root = library.root().join("spawn-trees");
    let payload = tokio::task::spawn_blocking(move || load_spawn_tree(&root, &path))
        .await
        .map_err(|_| RpcError::internal("spawn_tree.load failed"))??;
    if let Some(actor) = &peer.member {
        let viewable = payload["session_id"].as_str().is_some_and(|sid| {
            gateway
                .library
                .session(sid)
                .is_ok_and(|summary| gateway.member_views_session(actor, &summary))
        });
        if !viewable {
            return Err(teams::denied());
        }
    }
    Ok(payload)
}
