//! Dedicated native tools have their own review payloads. Recheck the current
//! profile after waiting for approval and before entering a hosted effect.
use super::*;

pub(super) async fn propose_skill(
    call: &ToolCall,
    args: &Value,
    settings: &settings::ProfileSettings,
    profile: &Path,
    events: &Sender<Event>,
    session_id: Option<String>,
) -> Result<(bool, Value)> {
    // Proposing is read-like: Manual mode still confirms it, while Smart
    // and Off only stage the durable review. Publication is always a
    // distinct private-operator decision.
    if settings.needs_approval(&call.name, false, false)
        && !request_approval(call.clone(), events, settings.approval_timeout).await?
    {
        return Ok((false, denial_result()));
    }
    if current_tool_settings(profile, &call.name).is_none() {
        return Ok((false, unavailable_tool()));
    }
    let value = managed_skill_tool::invoke(profile, args, session_id)
        .unwrap_or_else(|error| json!({"error": format!("{error:#}")}));
    Ok((true, value))
}

pub(super) async fn process(
    call: &ToolCall,
    args: Value,
    registry: &mut processes::Registry,
    index: usize,
    context: &tools::Context,
    settings: &settings::ProfileSettings,
    profile: &Path,
    events: &Sender<Event>,
) -> Result<(bool, Value)> {
    let mut request = match processes::Request::parse(&call.name, args.clone()) {
        Ok(request) => request,
        Err(error) => return Ok((false, json!({"error":error.to_string()}))),
    };
    let checkpoint = match registry.prepare_checkpoint(&mut request, context) {
        Ok(checkpoint) => checkpoint,
        Err(error) => return Ok((false, json!({"error":format!("{error:#}")}))),
    };
    if settings.needs_approval(&call.name, request.mutates(), false) {
        let review = match &checkpoint {
            Some(checkpoint) => ToolCall {
                arguments: checkpoint.approval_arguments(args).to_string(),
                ..call.clone()
            },
            None => call.clone(),
        };
        if !request_approval(review, events, settings.approval_timeout).await? {
            return Ok((false, denial_result()));
        }
    }
    // A pending confirmation can outlive the permission to start a process.
    let Some(current) = current_tool_settings(profile, &call.name) else {
        return Ok((false, unavailable_tool()));
    };
    if matches!(&request, processes::Request::Launch(_))
        && mercury_policy::current()?.sandbox().is_some()
    {
        context.verify_workspace()?;
    }
    let _effect = hosted_effects::enter()?;
    registry.configure_output(&current);
    let result = registry
        .invoke(
            request,
            index,
            &call.id,
            checkpoint.map(|plan| (plan, context)),
        )
        .await
        .unwrap_or_else(|e| json!({"error":format!("{e:#}")}));
    Ok((true, result))
}

pub(super) async fn change_notes(
    call: &ToolCall,
    args: &Value,
    memory: &mut memory::MemoryStore,
    settings: &settings::ProfileSettings,
    profile: &Path,
    events: &Sender<Event>,
    contract: &ToolContract<'_>,
) -> Result<(bool, Value)> {
    let prepared = match memory.prepare(args) {
        Ok(prepared) => prepared,
        Err(error) => return Ok((false, memory::error_result(&error))),
    };
    let review = ToolCall {
        arguments: serde_json::to_string(prepared.review_payload())?,
        ..call.clone()
    };
    if !request_approval(review, events, settings.approval_timeout).await? {
        return Ok((false, denial_result()));
    }
    if !settings::ProfileSettings::load(profile).is_ok_and(|current| {
        current.memory_tool
            && current.memory_config(false, contract.native_enrolled) == *contract.notes_config
    }) {
        return Ok((false, unavailable_tool()));
    }
    let _effect = hosted_effects::enter()?;
    let value = memory
        .apply_approved(prepared)
        .unwrap_or_else(|error| memory::error_result(&error));
    Ok((true, value))
}

pub(super) fn localize_time(value: &mut Value, settings: &settings::ProfileSettings) {
    if let Some(utc) = value["utc"]
        .as_str()
        .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
    {
        let (time, zone) = if let Ok(zone) = settings.timezone.parse::<chrono_tz::Tz>() {
            (utc.with_timezone(&zone).to_rfc3339(), zone.to_string())
        } else {
            let local = utc.with_timezone(&chrono::Local);
            (local.to_rfc3339(), local.format("%:z").to_string())
        };
        value["local"] = json!(time);
        value["timezone"] = json!(zone);
    }
}
