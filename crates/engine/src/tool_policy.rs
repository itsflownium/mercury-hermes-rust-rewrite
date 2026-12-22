use super::*;

pub(super) fn validate_batch(calls: &[ToolCall]) -> Result<()> {
    let policy = mercury_policy::current()?;
    for call in calls {
        policy.tool(&call.name)?;
    }
    Ok(())
}

/// Owners with dedicated dispatch have no ordinary built-in approval step.
pub(super) async fn preflight(
    call: &ToolCall,
    available: bool,
    owner: Option<&str>,
    events: &Sender<Event>,
    timeout: u64,
) -> Result<Option<(bool, String)>> {
    if !available {
        return Ok(Some((false, unavailable_tool().to_string())));
    }
    if mercury_policy::current()?.approval(&call.name)
        && matches!(owner, Some("delegate" | "bot-dm" | "retention"))
        && !request_approval(call.clone(), events, timeout).await?
    {
        return Ok(Some(denied()));
    }
    Ok(None)
}

pub(super) fn succeeded(approved: bool, result: &str) -> bool {
    approved && !serde_json::from_str::<Value>(result).is_ok_and(|v| v.get("error").is_some())
}

pub(super) fn edit_preview(
    external: bool,
    call: &ToolCall,
    args: &Value,
    context: &tools::Context,
) -> Option<String> {
    if external || !matches!(call.name.as_str(), "patch" | "write_file") {
        return None;
    }
    tools::preview(&call.name, args, context).ok()
}

pub(super) fn unavailable_tool() -> Value {
    json!({"error":"Tool is unavailable for this turn"})
}

pub(super) fn current_tool_settings(
    profile: &Path,
    name: &str,
) -> Option<settings::ProfileSettings> {
    settings::ProfileSettings::load(profile)
        .ok()
        .filter(|current| current.tool_enabled(name))
}

pub(super) fn pinned_tool_is_current(
    owner: Option<&str>,
    spec: Option<&Value>,
    live_owner: Option<&str>,
    live_spec: Option<&Value>,
) -> bool {
    let Some((owner, spec)) = owner.zip(spec) else {
        return false;
    };
    if live_owner != Some(owner) {
        return false;
    }
    match owner {
        "notes" => true,
        "delegate" => live_spec.is_some(),
        _ => live_spec == Some(spec),
    }
}

// Refresh only the exact stock schema saved before regex support. A plugin
// definition, a disabled tool or an unrecognized snapshot stays pinned.
pub(super) fn refresh_pinned_search(
    mut snapshot: history::PromptSnapshot,
    live: &history::PromptSnapshot,
    credentials: &[String],
) -> history::PromptSnapshot {
    for name in ["search_files", "patch"] {
        refresh_workspace_spec(&mut snapshot, live, credentials, name);
    }
    snapshot
}

fn refresh_workspace_spec(
    snapshot: &mut history::PromptSnapshot,
    live: &history::PromptSnapshot,
    credentials: &[String],
    name: &str,
) {
    if snapshot.owners.get(name).map(String::as_str) == Some("stock")
        && live.owners.get(name).map(String::as_str) == Some("stock")
        && let Some(current) = live
            .tools
            .iter()
            .find(|spec| spec["function"]["name"] == name)
        && let Some(pinned) = snapshot
            .tools
            .iter_mut()
            .find(|spec| spec["function"]["name"] == name)
        && pinned != current
        && (tools::previous_search_definition(pinned, current)
            || tools::previous_patch_definition(pinned, current))
        && prompt_snapshot::safe_tool_definition(current, credentials)
    {
        *pinned = current.clone();
    }
}

pub(super) fn refresh_pinned_terminal(
    mut snapshot: history::PromptSnapshot,
    live: &history::PromptSnapshot,
) -> history::PromptSnapshot {
    if snapshot.owners.get("terminal").map(String::as_str) == Some("processes")
        && live.owners.get("terminal").map(String::as_str) == Some("processes")
        && let Some(live_spec) = live
            .tools
            .iter()
            .find(|spec| spec["function"]["name"] == "terminal")
        && let Some(pinned) = snapshot
            .tools
            .iter_mut()
            .find(|spec| spec["function"]["name"] == "terminal")
        && processes::is_recognized_terminal_spec(pinned)
    {
        *pinned = live_spec.clone();
    }
    snapshot
}

pub(super) fn messages_have_images(messages: &[Value]) -> bool {
    messages.iter().any(|msg| {
        msg["content"].as_array().is_some_and(|parts| {
            parts.iter().any(|part| {
                matches!(
                    part["type"].as_str(),
                    Some("image_url" | "input_image" | "image")
                )
            })
        }) || msg["tool_media"]["parts"].as_array().is_some_and(|parts| {
            parts.iter().any(|part| {
                part["mime"]
                    .as_str()
                    .is_some_and(|m| m.starts_with("image/"))
            })
        })
    })
}

pub(super) async fn request_approval(
    call: ToolCall,
    events: &Sender<Event>,
    timeout: u64,
) -> Result<bool> {
    request_review(call, None, events, timeout).await
}

pub(super) async fn request_review(
    call: ToolCall,
    preview: Option<String>,
    events: &Sender<Event>,
    timeout: u64,
) -> Result<bool> {
    let (answer, decision) = async_channel::bounded(1);
    let duration = Duration::from_secs(timeout);
    let deadline = tokio::time::Instant::now() + duration;
    let expires_ms = chrono::Utc::now()
        .timestamp_millis()
        .saturating_add(i64::try_from(duration.as_millis()).unwrap_or(i64::MAX));
    events
        .send(Event::Approval {
            call,
            preview,
            answer,
            deadline,
            expires_ms,
        })
        .await
        .context("Conversation window closed")?;
    match tokio::time::timeout_at(deadline, decision.recv()).await {
        Ok(Ok(approved)) => Ok(approved),
        Ok(Err(_)) if tokio::time::Instant::now() < deadline => bail!("Approval dialog closed"),
        _ => Ok(false),
    }
}
pub(super) fn denied() -> (bool, String) {
    (false, denial_result().to_string())
}
pub(super) fn denial_result() -> Value {
    json!({"error":"The user denied this tool request, or approval expired"})
}
