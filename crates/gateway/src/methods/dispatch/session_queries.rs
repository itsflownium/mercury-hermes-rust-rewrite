//! Transcript searches and session usage.
use super::*;

pub(super) async fn search(library: Library, params: &Value) -> RpcResult {
    use mercury_engine::history_search::{Query, Role};
    let text = required_string(params, "query")?.to_owned();
    let roles = match params.get("roles") {
        None => vec![Role::User, Role::Assistant],
        Some(Value::Array(values)) if !(1..=3).contains(&values.len()) => {
            return Err(RpcError::invalid("roles must contain one to three entries"));
        }
        Some(Value::Array(values)) => values
            .iter()
            .map(|value| match value.as_str() {
                Some("user") => Ok(Role::User),
                Some("assistant") => Ok(Role::Assistant),
                Some("tool") => Ok(Role::Tool),
                _ => Err(RpcError::invalid(
                    "roles must contain user, assistant, or tool",
                )),
            })
            .collect::<Result<Vec<_>, _>>()?,
        Some(_) => return Err(RpcError::invalid("roles must be an array")),
    };
    let number = |name: &str, default: usize| -> Result<usize, RpcError> {
        match params.get(name) {
            None => Ok(default),
            Some(value) => value
                .as_u64()
                .and_then(|n| usize::try_from(n).ok())
                .ok_or_else(|| RpcError::invalid(format!("{name} must be a nonnegative integer"))),
        }
    };
    let query = Query {
        text,
        roles,
        limit: number("limit", 20)?,
        offset: number("offset", 0)?,
    };
    query
        .validate()
        .map_err(|error| RpcError::invalid(error.to_string()))?;
    let archive = match optional_string(params, "archive")? {
        None | Some("active") => mercury_library::ArchiveFilter::Active,
        Some("archived") => mercury_library::ArchiveFilter::Archived,
        Some("all") => mercury_library::ArchiveFilter::All,
        Some(_) => {
            return Err(RpcError::invalid(
                "archive must be active, archived, or all",
            ));
        }
    };
    let filter = mercury_library::SessionQuery {
        project_id: optional_string(params, "project_id")?.map(str::to_owned),
        archive,
        ..Default::default()
    };
    let page = tokio::task::spawn_blocking(move || library.search_history(&filter, &query))
        .await
        .map_err(|_| RpcError::internal("History search failed"))?
        .map_err(|error| {
            if error.is::<mercury_library::UnknownSearchProject>() {
                RpcError::invalid("Project is not in this profile")
            } else {
                RpcError::internal("History search failed")
            }
        })?;
    Ok(json!(page))
}

pub(super) async fn search_rebuild(library: Library, params: &Value) -> RpcResult {
    if params.as_object().is_none_or(|object| {
        object
            .keys()
            .any(|key| !matches!(key.as_str(), "profile" | "profile_id" | "ref"))
    }) {
        return Err(RpcError::invalid("Rebuild accepts only profile scope"));
    }
    let indexed_messages = tokio::task::spawn_blocking(move || library.rebuild_history_search())
        .await
        .map_err(|_| RpcError::internal("History search rebuild failed"))?
        .map_err(|_| RpcError::internal("History search rebuild failed"))?;
    Ok(json!({"indexed_messages":indexed_messages}))
}

pub(super) async fn usage(gateway: &Arc<Shared>, params: &Value, include_usage: bool) -> RpcResult {
    let session = gateway.resolve(params).await?;
    let config = lock(&session.config).clone();
    let model = &config.model;
    // Capture only counts while holding the view. Keep transcript payloads
    // out of the async ledger read, especially for frequent cache polling.
    let (summary, messages, results, calls, compressions) = {
        let view = lock(&session.view);
        cache_maintenance::counts(&view.history, include_usage)
    };
    let definitions = tokens(
        serde_json::to_string(&tools::tool_specs())
            .unwrap_or_default()
            .len(),
    );
    let used = messages + results + summary + definitions;
    let window = mercury_engine::endpoint_window(&config);
    let percent = used * 100 / window.max(1);
    if include_usage {
        let dir = session.dir.clone();
        let summary = blocking(move || mercury_engine::usage::summary(&dir)).await?;
        let mut usage = usage_fields(model, &summary.total);
        usage["keep_alives"] = json!(summary.keep_alives);
        usage["prepared_summaries"] = json!(summary.prepared_summaries);
        usage["prepared_summary_micros"] = json!(summary.prepared_summary_micros);
        usage["prompt_cache"] = match session.engine.try_lock() {
            Ok(engine) => engine.prompt_cache_status(
                config.clone(),
                lock(&session.settings).generation_options.clone(),
                chrono::Utc::now().timestamp_millis(),
            ),
            Err(_) => json!({"state":"busy","eligible":false}),
        };
        if let Some(tier) = summary.latest_mark {
            usage["cache_ttl"] = json!(tier);
        }
        for (key, value) in [
            ("calls", json!(calls)),
            ("compressions", json!(compressions)),
            ("context_used", json!(used)),
            ("context_max", json!(window)),
            ("context_percent", json!(percent)),
            ("context_source", json!("estimate")),
            ("context_estimated", json!(true)),
        ] {
            usage[key] = value;
        }
        return Ok(usage);
    }
    let category = |id: &str, label: &str, color: &str, tokens: usize| json!({"id":id,"label":label,"color":color,"tokens":tokens});
    Ok(
        json!({"categories":[category("messages", "Messages", "blue", messages), category("tools", "Tool results", "green", results),
    category("summary", "Summary", "purple", summary), category("definitions", "Tool definitions", "gray", definitions)],
    "context_used":used,"context_max":window,"context_percent":percent,"estimated_total":used,"context_estimated":true,"context_source":"estimate","model":model}),
    )
}
