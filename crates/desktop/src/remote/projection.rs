//! Project gateway session rows and terminal turn updates into the desktop model.
use super::*;

/// Paging, workspace placement and opening a row must agree on its stored identity.
pub(in super::super) fn listed_session_id(row: &Value) -> Option<&str> {
    row["session_id"]
        .as_str()
        .or_else(|| row["id"].as_str())
        .filter(|id| !id.is_empty() && id.len() <= 256)
}

pub(in super::super) fn remote_summary(
    root: &Path,
    origin: &str,
    row: &Value,
) -> Option<mercury_library::SessionSummary> {
    let id = listed_session_id(row)?;
    let profile = cache(&root.join("gateway-views"), origin);
    let directory = cache(&profile.join("sessions"), id);
    // A stored session can have no title yet (an empty chat the desktop created on launch, or a
    // platform session that never got a message); the stock list sends "" and a blank row is a
    // worse label than the composer's own placeholder.
    let title = row["title"]
        .as_str()
        .filter(|title| !title.trim().is_empty())
        .unwrap_or("New chat")
        .to_owned();
    let created_at = session_timestamp(&row["started_at"]).unwrap_or_default();
    let last_active = session_timestamp(&row["last_active_at"])
        .or_else(|| session_timestamp(&row["last_active"]));
    let updated_at = last_active.clone().unwrap_or_else(|| created_at.clone());
    Some(mercury_library::SessionSummary {
        id: id.into(),
        title,
        project_id: row["project_id"].as_str().map(Into::into),
        directory,
        created_at,
        updated_at,
        last_active,
        bot: None,
        source: mercury_library::SessionSource::Native,
        archived: row["archived"].as_bool().unwrap_or(false),
        hidden: row["hidden"].as_bool().unwrap_or(false),
        pinned: row["pinned"].as_bool().unwrap_or(false),
        parent_id: row["parent_id"].as_str().map(Into::into),
        member_readable: None,
        roster_audience: row
            .get("roster_audience")
            .and_then(|value| serde_json::from_value(value.clone()).ok()),
    })
}

pub(in super::super) fn scoped_sessions(
    sessions: Vec<mercury_library::SessionSummary>,
    scope: Option<&str>,
) -> Vec<mercury_library::SessionSummary> {
    sessions
        .into_iter()
        .filter(|session| {
            session.roster_audience.is_none() && session.project_id.as_deref() == scope
        })
        .collect()
}

pub(in super::super) fn frame_generation(frame: &Value, current: u64) -> u64 {
    frame["execution_generation"].as_u64().unwrap_or(current)
}

pub(in super::super) fn terminal_status(payload: &Value) -> Option<Status> {
    Some(match payload["status"].as_str()? {
        "complete" | "completed" => Status::Complete,
        "interrupted" | "cancelled" => Status::Interrupted,
        "failed" | "error" => Status::Failed(
            payload["error"]
                .as_str()
                .or_else(|| payload["message"].as_str())
                .unwrap_or(tr("The gateway turn failed"))
                .into(),
        ),
        _ => return None,
    })
}
