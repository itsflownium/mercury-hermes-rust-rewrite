//! Project locations, visibility and membership.
use super::*;

pub(super) async fn get(library: Library, params: &Value) -> RpcResult {
    let id = required_string(params, "id")?.to_owned();
    let found = blocking(move || library.projects())
        .await?
        .into_iter()
        .find(|p| p.id == id);
    found
        .map(|p| json!({"project":project(&p)}))
        .ok_or_else(|| RpcError::new(4004, "not_found", "Project not found"))
}

pub(super) async fn create(library: Library, params: &Value) -> RpcResult {
    let name = optional_string(params, "name")?.map(str::to_owned);
    let folders: Vec<String> = params["folders"]
        .as_array()
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|folder| !folder.is_empty())
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    let path = optional_string(params, "primary_path")?
        .map(str::trim)
        .filter(|path| !path.is_empty())
        .or_else(|| folders.first().map(String::as_str))
        .ok_or_else(|| RpcError::invalid("A project folder is required"))?
        .to_owned();
    let select = params["use"].as_bool().unwrap_or(false);
    let created = blocking(move || {
        let resolved: Vec<PathBuf> = folders
            .iter()
            .map(|folder| library.resolve_folder_path(Path::new(folder)))
            .collect::<Result<_, _>>()?;
        library.create_project_with_folders(
            Path::new(&path),
            name.as_deref().filter(|name| !name.trim().is_empty()),
            select,
            &resolved,
        )
    })
    .await?;
    Ok(json!({"project":project(&created)}))
}

pub(super) async fn update(library: Library, params: &Value) -> RpcResult {
    let (id, name) = (
        required_string(params, "id")?.to_owned(),
        required_string(params, "name")?.to_owned(),
    );
    let renamed = blocking(move || library.rename_project(&id, &name)).await?;
    Ok(json!({"project":project(&renamed)}))
}

pub(super) async fn set_active(library: Library, params: &Value) -> RpcResult {
    let id = optional_string(params, "id")?.map(str::to_owned);
    let selected = id.clone();
    blocking(move || library.select_project(selected.as_deref())).await?;
    Ok(json!({"active_id":id}))
}

pub(super) async fn for_cwd(gateway: &Arc<Shared>, params: &Value, peer: &Peer) -> RpcResult {
    let cwd = optional_string(params, "cwd")?.unwrap_or_default();
    let folder = if peer.member.is_some() {
        normalize_cwd(cwd).map_err(|_| crate::teams::denied())?
    } else {
        PathBuf::from(cwd)
    };
    let found = gateway.visible_project_for_folder(folder, peer).await?;
    Ok(json!({"project":found.as_ref().map(project),"cwd":cwd}))
}

pub(super) async fn archive(gateway: &Arc<Shared>, params: &Value, peer: &Peer) -> RpcResult {
    let library = gateway.library.clone();
    let id = required_string(params, "id")?.to_owned();
    let restore = params["restore"].as_bool().unwrap_or(false);
    let known = blocking({
        let library = library.clone();
        move || library.projects()
    })
    .await?
    .iter()
    .any(|p| p.id == id);
    if !known {
        return Err(RpcError::new(4004, "not_found", "Project not found"));
    }
    let (mut projects, mut active) = blocking(move || {
        let listed = library.set_project_archived(&id, !restore)?;
        Ok((listed, library.selected_project()?))
    })
    .await?;
    if let Some(actor) = peer.member {
        projects.retain(|project| gateway.member_views_project(&actor, &project.id));
        active = active.filter(|project| projects.iter().any(|shown| shown.id == project.id));
    }
    Ok(
        json!({"projects":projects.iter().map(project).collect::<Vec<_>>(),"active_id":active.map(|p| p.id)}),
    )
}

pub(super) async fn delete(gateway: &Arc<Shared>, params: &Value, peer: &Peer) -> RpcResult {
    let library = gateway.library.clone();
    let id = required_string(params, "id")?.to_owned();
    let known = blocking({
        let library = library.clone();
        move || library.projects()
    })
    .await?
    .iter()
    .any(|p| p.id == id);
    if !known {
        return Err(RpcError::new(4004, "not_found", "Project not found"));
    }
    let _order = gateway.catalog_edits.lock().await;
    let (mut projects, mut active) = blocking(move || {
        let remaining = library.delete_project(&id, |dir| {
            let saved = Settings::read(
                dir.context("Restore the unavailable chats before deleting this project")?,
            )?;
            let inherits_workspace = saved.source != "scheduled"
                && !saved.cwd_explicit
                && (saved.cwd.is_some() || saved.shell_policy.is_some());
            ensure!(
                !inherits_workspace
                    && saved.memory_binding.is_none()
                    && saved.governed_memory.is_none(),
                "Move chats that still use this project's workspace or memory before deleting it"
            );
            Ok(())
        })?;
        Ok((remaining, library.selected_project()?))
    })
    .await?;
    if let Some(actor) = peer.member {
        projects.retain(|project| gateway.member_views_project(&actor, &project.id));
        active = active.filter(|project| projects.iter().any(|shown| shown.id == project.id));
    }
    Ok(
        json!({"projects":projects.iter().map(project).collect::<Vec<_>>(),"active_id":active.map(|p| p.id)}),
    )
}

pub(super) async fn sessions(gateway: &Arc<Shared>, params: &Value, peer: &Peer) -> RpcResult {
    let library = gateway.library.clone();
    let project_id = optional_string(params, "project_id")?
        .or(optional_string(params, "id")?)
        .filter(|id| !id.is_empty())
        .ok_or_else(|| RpcError::invalid("project_id required"))?
        .to_owned();
    let found = blocking({
        let library = library.clone();
        let project_id = project_id.clone();
        move || Ok(library.projects()?.into_iter().find(|p| p.id == project_id))
    })
    .await?;
    let Some(found) = found else {
        return Ok(json!({"project":null}));
    };
    let mut sessions = blocking(move || library.sessions(Some(&project_id))).await?;
    if let Some(actor) = peer.member {
        sessions.retain(|session| gateway.member_views_session(&actor, session));
    }
    if let Some(limit) = params["session_limit"]
        .as_u64()
        .and_then(|n| usize::try_from(n).ok())
    {
        sessions.truncate(limit);
    }
    let rows: Vec<Value> = sessions.iter().map(|s| json!({"id":s.id,"title":s.title,"project_id":s.project_id,
    "started_at":epoch(&s.created_at),"last_active":epoch(s.recency()),"archived":s.archived,"pinned":s.pinned})).collect();
    let session_count = sessions.len();
    let last_active = sessions
        .iter()
        .map(|s| epoch(s.recency()))
        .fold(0.0f64, f64::max);
    let session_ids: Vec<String> = sessions.iter().map(|s| s.id.clone()).collect();
    Ok(json!({"project":{
        "id":found.id,"label":found.name,"path":found.path,"color":null,"icon":null,
        "isAuto":false,"isNoProject":false,"sessionCount":session_count,"lastActive":last_active,
        "totalTokens":0,"totalCostUsd":0.0,
        "repos":[{"id":found.id,"label":found.name,"path":found.path,"sessionCount":session_count,
            "groups":[{"id":found.id,"label":found.name,"path":found.path,"isMain":true,"isKanban":false,"isGit":false,
                "sessions":rows,"sessionCount":session_count}]}],
        "previewSessions":[],"sessionIds":session_ids,"hasMore":null,"nextCursor":null
    }}))
}
