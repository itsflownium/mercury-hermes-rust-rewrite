//! Project live turns and durable receipts into the rows a viewer may see.
use super::*;

pub(super) fn transcript_turn_id(
    sid: &str,
    turn_index: usize,
    receipt: Option<&Receipt>,
) -> String {
    receipt
        .map(|receipt| receipt.id.clone())
        .unwrap_or_else(|| format!("{sid}-turn-{turn_index}"))
}

/// The reply text a viewer may receive and whether the turn was an intentional silence.
/// Silence is a turn-level verdict: only the final non-empty reply decides it.
pub(super) fn settled_reply(
    stream: &TurnStream,
    turn: Option<&mercury_engine::Turn>,
    status: &str,
) -> (String, bool) {
    // A human steer turns the rest of the turn into interactive delivery: its reply is
    // answered to that person even when it is the literal marker they asked for.
    let quiet = status == "complete"
        && stream.silence_eligible
        && !stream.hold.steered()
        && turn.is_some_and(mercury_engine::cron::quiet_turn);
    let text = if quiet {
        String::new()
    } else {
        turn.and_then(|turn| {
            turn.entries.iter().rev().find_map(|entry| match entry {
                Entry::Assistant { text, .. } => Some(text.clone()),
                _ => None,
            })
        })
        .unwrap_or_default()
    };
    (text, quiet)
}

/// A silenced completion is not a reply to announce or replay, and a steered one is
/// interactive delivery recorded in the durable receipt.
pub(super) fn mark_delivery(payload: &mut Value, quiet: bool, steered: bool) {
    if quiet {
        payload["silenced"] = json!(true);
    }
    if steered {
        payload["interactive"] = json!(true);
    }
}

/// Whether a turn is automation: work the gateway started itself, or a routine run.
pub(super) fn automation(receipt: Option<&Receipt>) -> bool {
    receipt.is_some_and(|receipt| {
        receipt.unattended
            || receipt
                .input_id
                .as_deref()
                .is_some_and(|id| id.starts_with("cron:"))
    })
}

/// A turn is still growing while its admission has no outcome (or the stored turn says so).
pub(super) fn turn_running(turn: &mercury_engine::Turn, receipt: Option<&Receipt>) -> bool {
    matches!(turn.status, Status::Running)
        || receipt.is_some_and(|receipt| receipt.outcome.is_none())
}

/// Whether this reply must be withheld from a viewer. In an automation turn a silence
/// marker is the model's control text, and while the turn runs anything that could still
/// become one is withheld too.
pub(super) fn withheld_reply(text: &str, running: bool) -> bool {
    if running {
        mercury_engine::cron::could_be_quiet_reply(text)
    } else {
        mercury_engine::cron::is_quiet_reply(text)
    }
}

/// The admission of a turn, from the durable authority.
pub(super) fn turn_receipt<'a>(
    authority: Option<&'a Authority>,
    turn_index: usize,
) -> Option<&'a Receipt> {
    authority?
        .receipts
        .iter()
        .rev()
        .find(|receipt| receipt.turn_index == Some(turn_index))
}

/// The last reply a viewer may read. An automation turn's marker is not a reply, but an
/// ordinary chat that prints the literal marker keeps it.
pub(super) fn visible_last_reply(
    history: &History,
    authority: Option<&Authority>,
) -> Option<String> {
    let index = history.turns.len().checked_sub(1)?;
    let turn = &history.turns[index];
    let receipt = turn_receipt(authority, index);
    // Select the row once, then decide about that exact row: an empty trailing entry must
    // not hide an earlier marker from the check and then return it as the preview.
    let position = turn.entries.iter().rposition(
        |entry| matches!(entry, Entry::Assistant { text, .. } if !text.trim().is_empty()),
    )?;
    let mercury_engine::Entry::Assistant { text, .. } = &turn.entries[position] else {
        return None;
    };
    let steered = turn.entries[..position]
        .iter()
        .any(|entry| matches!(entry, Entry::User { .. }));
    if automation(receipt) && !steered && withheld_reply(text, turn_running(turn, receipt)) {
        return None;
    }
    Some(shorten(text, 160))
}

// The transcript emits one prompt row per turn and one row per entry.
pub(super) fn message_count(history: &History) -> usize {
    history
        .turns
        .iter()
        .map(|turn| 1 + turn.entries.len())
        .sum()
}

pub(super) fn transcript(
    sid: &str,
    history: &History,
    authority: Option<&Authority>,
) -> Vec<Value> {
    transcript_page::project(sid, history, authority, 0..message_count(history))
}

pub(super) fn turn_transcript<'a>(
    history: &'a History,
    turn_index: usize,
    turn_id: &'a str,
    receipt: Option<&'a Receipt>,
    restored_at: Option<i64>,
    row_offset: usize,
    ordinals: std::ops::Range<usize>,
) -> impl Iterator<Item = Value> + 'a {
    let turn = &history.turns[turn_index];
    // Only automation turns may be silent: work the gateway started itself (a schedule, a
    // loop, a peer) or a routine run. The admission is durable, so a reconnect or restart
    // projects the same hidden rows. Each reply is judged on its own, so a marker stays
    // hidden after a steer adds a real answer, and a literal marker in a human chat stays
    // visible.
    let automation = automation(receipt);
    let running = turn_running(turn, receipt);
    // After a stored steer the turn is interactive delivery, whatever its admission said.
    let steer_from = turn
        .entries
        .iter()
        .position(|entry| matches!(entry, Entry::User { .. }))
        .map(|index| index + 1);
    let compacted = u8::from(
        history
            .active_summary()
            .is_some_and(|summary| turn_index < summary.through),
    );
    transcript_page::entries(turn, receipt, restored_at, ordinals).map(move |(ordinal, entry, timestamp)| {
        #[cfg(test)]
        transcript_page::PROJECTED.set(transcript_page::PROJECTED.get() + 1);
        let mut message = match entry {
            None => json!({"role":"user","text":turn.prompt,"content":turn.prompt,
                "turn_index":turn_index,"attachments":turn.attachments,"model":turn.model,"status":turn.status}),
            Some(Entry::User { text }) => json!({"role":"user","text":text,"content":text}),
            Some(Entry::Assistant { text, calls, .. }) => {
                // A routine's silence marker is the model's row, not a viewer's: keep its
                // ordinal (so later row IDs and page cursors do not move) and withhold it.
                let steered = steer_from.is_some_and(|start| ordinal >= start);
                let hidden = automation && !steered && calls.is_empty() && withheld_reply(text, running);
                let mut message = if hidden {
                    json!({"role":"assistant","text":"","content":"","display_kind":"hidden"})
                } else {
                    json!({"role":"assistant","text":text,"content":text})
                };
                if !calls.is_empty() {
                    message["tool_calls"] = json!(calls.iter().map(|call|json!({"id":call.id,"type":"function",
                        "function":{"name":call.name,"arguments":call.arguments}})).collect::<Vec<_>>());
                }
                message
            }
            Some(Entry::Tool { id, name, result, approved, .. }) => {
                json!({"role":"tool","text":result,"content":result,"tool_call_id":id,"name":name,"approved":approved})
            }
        };
        message["row_id"] = json!(row_offset + ordinal + 1);
        message["turn_id"] = json!(turn_id);
        message["message_id"] = json!(format!("{turn_id}-row-{ordinal}"));
        message["model"] = json!(turn.model);
        if let Some(timestamp) = timestamp {
            message["timestamp"] = json!(timestamp);
        }
        if matches!(entry, Some(Entry::Assistant { .. } | Entry::Tool { .. }))
            && let Some(member) = receipt.and_then(|r| r.group.as_ref())
        {
            member.attribute(&mut message);
        }
        message["turn_status"] = receipt.map(|r| json!(r.outcome.as_deref().unwrap_or(&r.status))).unwrap_or_else(||json!(turn.status));
        message["compacted"] = json!(compacted);
        message
    })
}

/// One page of the live transcript in the upstream `StoredTranscriptResult` shape.
/// Mercury pages its in-memory transcript by decimal-offset cursor (upstream cursors are
/// opaque lineage cursors); `reset` stays false because this live view has no rotated
/// segment. A `subagent_id` names a child this verb does not read here, so it answers
/// `available: false` with no rows, as upstream does for a foreign child.
pub(super) fn stored_transcript_page(
    session_id: &str,
    params: &Value,
    session: &LiveSession,
) -> std::result::Result<Value, RpcError> {
    let limit = match params.get("limit") {
        None | Some(Value::Null) => 100usize,
        Some(value) => {
            let limit = value
                .as_u64()
                .ok_or_else(|| RpcError::invalid("limit must be an integer"))?;
            usize::try_from(limit)
                .ok()
                .filter(|limit| (1..=500).contains(limit))
                .ok_or_else(|| RpcError::invalid("limit must be between 1 and 500"))?
        }
    };
    let order = match params.get("order") {
        None | Some(Value::Null) => "oldest",
        Some(value) => match value.as_str() {
            Some(order @ ("oldest" | "latest")) => order,
            _ => return Err(RpcError::invalid("order must be oldest or latest")),
        },
    };
    if let Some(inline) = params.get("inline_images")
        && !inline.is_null()
        && !inline.is_boolean()
    {
        return Err(RpcError::invalid("inline_images must be a boolean"));
    }
    if let Some(subagent_id) = optional_string(params, "subagent_id")? {
        return Ok(
            json!({"session_id":session_id,"rows":[],"messages":[],"count":0,
            "next_cursor":null,"reset":false,"subagent_id":subagent_id,"available":false}),
        );
    }
    let offset = match optional_string(params, "cursor")? {
        None => 0usize,
        Some(cursor) => cursor
            .parse::<usize>()
            .map_err(|_| RpcError::invalid("cursor was not issued by this read"))?,
    };
    let view = lock(&session.view);
    let total = message_count(&view.history);
    if offset > total {
        return Err(RpcError::invalid("cursor was not issued by this read"));
    }
    let end = offset.saturating_add(limit).min(total);
    let range = if order == "latest" {
        total - end..total - offset
    } else {
        offset..end
    };
    let mut rows =
        transcript_page::project(session_id, &view.history, Some(&view.authority), range);
    drop(view);
    if order == "latest" {
        rows.reverse();
    }
    for row in &mut rows {
        row["row_kind"] = json!("message");
    }
    let next_cursor = (end < total).then(|| end.to_string());
    let mut result = json!({"session_id":session_id,"count":rows.len(),
        "next_cursor":next_cursor,"reset":false});
    result["rows"] = Value::Array(rows);
    result["messages"] = result["rows"].clone();
    Ok(result)
}
