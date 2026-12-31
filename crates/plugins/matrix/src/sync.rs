use crate::{Connection, api::ApiError, crypto, intake, set_ready, set_refusal, set_status, state};
use mercury_gateway_core::messaging::{
    Advance, ConnectionFailure, Disposition, GatewayError, Handoff, HandoffItem, Ingress, Message,
    Preparation, PreparationPurpose, Room,
};
use mercury_matrix_protocol::{
    crypto::{FIXTURE_ALGORITHM, hex, sha256},
    events,
    ids::{valid_event_id, valid_room_id, valid_user_id},
    sync::SyncResponse,
};
use serde_json::Value;
use std::{
    collections::{BTreeSet, HashSet},
    sync::Arc,
    time::Duration,
};
use tokio_util::sync::CancellationToken;

#[derive(Default)]
struct Plan {
    items: Vec<HandoffItem>,
    completions: Vec<(String, String, Message)>,
    protected_rooms: BTreeSet<(String, Option<String>)>,
    joined: BTreeSet<String>,
}

fn verify_scope(connection: &Connection, ingress: &Ingress) -> Result<(), ConnectionFailure> {
    let scope = state::open_scope(
        ingress,
        &connection.settings.homeserver_scope(),
        &connection.settings.user_id,
        &connection.settings.device_id,
        connection.device_fingerprint.as_deref(),
    );
    match scope {
        Ok(state::ScopeCheck::FingerprintMismatch { .. }) => {
            set_ready(connection, ingress, false);
            set_status(connection, |status| {
                status["crypto"]["recovery"] = serde_json::json!("device_key_mismatch");
                status["sync"]["continuity"] = serde_json::json!("stopped");
            });
            set_refusal(connection, Some("device_key_mismatch"));
            Err(ConnectionFailure::Credentials)
        }
        Ok(state::ScopeCheck::Fresh | state::ScopeCheck::Resumed { .. }) => Ok(()),
        Err(_) => Err(ConnectionFailure::Configuration),
    }
}

pub(crate) async fn serve(
    connection: Arc<Connection>,
    ingress: Ingress,
    cancel: CancellationToken,
) -> ConnectionFailure {
    if let Err(failure) = verify_scope(&connection, &ingress) {
        return failure;
    }
    serve_loop(connection, ingress, cancel).await
}

async fn serve_loop(
    connection: Arc<Connection>,
    ingress: Ingress,
    cancel: CancellationToken,
) -> ConnectionFailure {
    let mut delay = Duration::from_millis(250);
    loop {
        tokio::select! {
            biased;
            _ = cancel.cancelled() => {
                set_ready(&connection, &ingress, false);
                return ConnectionFailure::Stopped;
            }
            _ = ingress.intake_paused() => {
                set_ready(&connection, &ingress, false);
                return ConnectionFailure::Stopped;
            }
            _ = std::future::ready(()) => {}
        }
        match recover(&connection, &ingress, &cancel).await {
            Ok(()) => {}
            Err(ConnectionFailure::Stopped) => {
                set_ready(&connection, &ingress, false);
                return ConnectionFailure::Stopped;
            }
            Err(ConnectionFailure::Credentials) => {
                set_ready(&connection, &ingress, false);
                set_refusal(&connection, Some("credentials"));
                return ConnectionFailure::Credentials;
            }
            Err(failure) => {
                set_ready(&connection, &ingress, false);
                if !sleep(&cancel, delay).await {
                    return ConnectionFailure::Stopped;
                }
                delay = (delay * 2).min(Duration::from_secs(5));
                if failure == ConnectionFailure::Configuration {
                    return failure;
                }
                continue;
            }
        }
        let since = state::state(&ingress)
            .ok()
            .and_then(|state| state.sync_token);
        let response = match connection
            .api
            .sync(
                since.as_deref(),
                connection.settings.sync_timeout_ms(),
                &cancel,
            )
            .await
        {
            Ok(response) => response,
            Err(ApiError::Cancelled) => {
                set_ready(&connection, &ingress, false);
                return ConnectionFailure::Stopped;
            }
            Err(ApiError::Credentials) => {
                set_ready(&connection, &ingress, false);
                set_refusal(&connection, Some("credentials"));
                return ConnectionFailure::Credentials;
            }
            Err(ApiError::Configuration | ApiError::Invalid) => {
                set_ready(&connection, &ingress, false);
                set_refusal(&connection, Some("invalid_sync"));
                if !sleep(&cancel, delay).await {
                    return ConnectionFailure::Stopped;
                }
                delay = (delay * 2).min(Duration::from_secs(5));
                continue;
            }
            Err(ApiError::RateLimited { retry_after }) => {
                set_ready(&connection, &ingress, false);
                if !sleep(&cancel, retry_after.max(Duration::from_millis(250))).await {
                    return ConnectionFailure::Stopped;
                }
                continue;
            }
            Err(_) => {
                set_ready(&connection, &ingress, false);
                if !sleep(&cancel, delay).await {
                    return ConnectionFailure::Stopped;
                }
                delay = (delay * 2).min(Duration::from_secs(5));
                continue;
            }
        };
        if response.next_batch.is_empty()
            || response.next_batch.len() > 64 * 1024
            || response.next_batch.contains('\0')
        {
            set_ready(&connection, &ingress, false);
            set_refusal(&connection, Some("invalid_sync"));
            continue;
        }
        let payload = match serde_json::to_string(&response) {
            Ok(payload) => payload,
            Err(_) => {
                set_ready(&connection, &ingress, false);
                set_refusal(&connection, Some("invalid_sync"));
                continue;
            }
        };
        let batch_id = format!(
            "matrix-batch-{}",
            hex(&sha256(
                format!("{}|{}", since.as_deref().unwrap_or(""), response.next_batch).as_bytes()
            ))
        );
        if state::store_batch(
            &ingress,
            &batch_id,
            since.as_deref(),
            &response.next_batch,
            &payload,
        )
        .is_err()
        {
            set_ready(&connection, &ingress, false);
            if !sleep(&cancel, delay).await {
                return ConnectionFailure::Stopped;
            }
            continue;
        }
        set_status(&connection, |status| {
            status["sync"]["continuity"] = serde_json::json!("staged");
            status["sync"]["staged_batches"] = serde_json::json!(1);
        });
        #[cfg(test)]
        if crate::tests::stage_only(&connection.settings.homeserver_scope()) {
            set_ready(&connection, &ingress, false);
            return ConnectionFailure::Stopped;
        }
        let row = state::BatchRow {
            batch_id,
            previous: since,
            next_batch: response.next_batch,
            payload,
        };
        if let Err(failure) =
            commit_and_backoff(&connection, &ingress, row, &cancel, &mut delay).await
        {
            return failure;
        }
    }
}

async fn commit_and_backoff(
    connection: &Connection,
    ingress: &Ingress,
    row: state::BatchRow,
    cancel: &CancellationToken,
    delay: &mut Duration,
) -> Result<(), ConnectionFailure> {
    match commit_batch(connection, ingress, row, cancel).await {
        Ok(()) => {
            *delay = Duration::from_millis(250);
            set_ready(connection, ingress, true);
            Ok(())
        }
        Err(ConnectionFailure::Stopped) => {
            set_ready(connection, ingress, false);
            Err(ConnectionFailure::Stopped)
        }
        Err(ConnectionFailure::Credentials) => {
            set_ready(connection, ingress, false);
            set_refusal(connection, Some("credentials"));
            Err(ConnectionFailure::Credentials)
        }
        Err(_) => {
            set_ready(connection, ingress, false);
            if !sleep(cancel, *delay).await {
                return Err(ConnectionFailure::Stopped);
            }
            *delay = (*delay * 2).min(Duration::from_secs(5));
            Ok(())
        }
    }
}

async fn sleep(cancel: &CancellationToken, duration: Duration) -> bool {
    tokio::select! {
        _ = cancel.cancelled() => false,
        _ = tokio::time::sleep(duration) => true,
    }
}

async fn recover(
    connection: &Connection,
    ingress: &Ingress,
    cancel: &CancellationToken,
) -> Result<(), ConnectionFailure> {
    let batches =
        state::uncommitted_batches(ingress).map_err(|_| ConnectionFailure::Configuration)?;
    for row in batches {
        commit_batch(connection, ingress, row, cancel).await?;
    }
    retry_pending(connection, ingress, None, cancel).await?;
    Ok(())
}

fn gateway_failure(error: GatewayError) -> ConnectionFailure {
    match error {
        GatewayError::StaleConnection => ConnectionFailure::Stopped,
        GatewayError::TemporarilyUnavailable
        | GatewayError::ProtectionUnavailable
        | GatewayError::CheckpointChanged
        | GatewayError::Conflict => ConnectionFailure::Retryable,
        GatewayError::Invalid | GatewayError::Unsupported | GatewayError::Forbidden => {
            ConnectionFailure::Configuration
        }
    }
}

fn apply_device_lists(ingress: &Ingress, sync: &SyncResponse) {
    for user in sync
        .device_lists
        .changed
        .iter()
        .chain(sync.device_lists.left.iter())
    {
        if valid_user_id(user) {
            let _ = state::forget_devices(ingress, user);
        }
    }
}

async fn process_to_device(
    connection: &Connection,
    ingress: &Ingress,
    sync: &SyncResponse,
    cancel: &CancellationToken,
) -> Result<(), ConnectionFailure> {
    let mut affected_rooms = BTreeSet::new();
    for event in &sync.to_device.events {
        if let Some(room_id) = store_to_device_key(connection, ingress, event)? {
            affected_rooms.insert(room_id);
        }
    }
    for room_id in &affected_rooms {
        retry_pending(connection, ingress, Some(room_id), cancel).await?;
    }
    Ok(())
}

async fn process_rooms(
    connection: &Connection,
    ingress: &Ingress,
    sync: &SyncResponse,
    plan: &mut Plan,
    cancel: &CancellationToken,
) -> Result<(), ConnectionFailure> {
    for (room_id, invite) in &sync.rooms.invite {
        join_invite(connection, ingress, room_id, invite, cancel).await?;
    }
    for (room_id, joined) in &sync.rooms.join {
        process_room(connection, ingress, room_id, joined, plan, cancel).await?;
    }
    apply_protection(connection, ingress, plan).await?;
    Ok(())
}

async fn verify_checkpoint(ingress: &Ingress, next_batch: &str) -> Result<(), ConnectionFailure> {
    let current = ingress
        .checkpoint("matrix-sync".into())
        .await
        .map_err(gateway_failure)?;
    if current.as_deref() != Some(next_batch) {
        return Err(ConnectionFailure::Retryable);
    }
    Ok(())
}

async fn advance_empty(ingress: &Ingress, row: &state::BatchRow) -> Result<(), ConnectionFailure> {
    let advance = Advance {
        stream: "matrix-sync".into(),
        previous: row.previous.clone(),
        checkpoint: row.next_batch.clone(),
    };
    match ingress.submit(Vec::new(), Some(advance)).await {
        Ok(_) => Ok(()),
        Err(GatewayError::CheckpointChanged) => verify_checkpoint(ingress, &row.next_batch).await,
        Err(error) => Err(gateway_failure(error)),
    }
}

fn handoff_for(row: &state::BatchRow, plan: &Plan) -> Handoff {
    Handoff {
        id: row.batch_id.clone(),
        items: plan.items.clone(),
        advance: Some(Advance {
            stream: "matrix-sync".into(),
            previous: row.previous.clone(),
            checkpoint: row.next_batch.clone(),
        }),
    }
}

fn record_invalid_items(ingress: &Ingress, plan: &Plan) {
    for item in &plan.items {
        let _ = state::record_event(
            ingress,
            &item.event.id,
            &item.event.room.chat,
            "refused",
            Some("invalid_intake"),
            None,
            Some(&item.event.sender.id),
            Some(&item.event.room),
            item.event.mentioned,
        );
    }
}

async fn stage_plan(
    ingress: &Ingress,
    row: &state::BatchRow,
    plan: &Plan,
) -> Result<std::collections::BTreeMap<String, Disposition>, ConnectionFailure> {
    let mut receipts = std::collections::BTreeMap::new();
    match ingress.stage_handoff(handoff_for(row, plan)).await {
        Ok(result) => {
            for receipt in result.receipts {
                receipts.insert(receipt.id, receipt.disposition);
            }
        }
        Err(GatewayError::CheckpointChanged) => {
            verify_checkpoint(ingress, &row.next_batch).await?;
        }
        Err(GatewayError::Invalid) => {
            record_invalid_items(ingress, plan);
            let advance = Advance {
                stream: "matrix-sync".into(),
                previous: row.previous.clone(),
                checkpoint: row.next_batch.clone(),
            };
            ingress
                .submit(Vec::new(), Some(advance))
                .await
                .map_err(gateway_failure)?;
        }
        Err(error) => return Err(gateway_failure(error)),
    }
    Ok(receipts)
}

async fn complete_preparations(
    connection: &Connection,
    ingress: &Ingress,
    plan: &Plan,
) -> Result<(), ConnectionFailure> {
    for (event_id, token, message) in &plan.completions {
        match ingress
            .complete_preparation(event_id.clone(), token.clone(), message.clone())
            .await
        {
            Ok(receipt) => {
                let state = if receipt.disposition == Disposition::Accepted {
                    "submitted"
                } else {
                    "refused"
                };
                let reason = (state == "refused").then_some("gateway_refused");
                let item = plan.items.iter().find(|item| &item.event.id == event_id);
                let _ = state::record_event(
                    ingress,
                    event_id,
                    item.map(|item| item.event.room.chat.as_str())
                        .unwrap_or_default(),
                    state,
                    reason,
                    None,
                    item.map(|item| item.event.sender.id.as_str()),
                    item.map(|item| &item.event.room),
                    item.is_some_and(|item| item.event.mentioned),
                );
            }
            Err(GatewayError::ProtectionUnavailable) => {
                set_refusal(connection, Some("protection_unavailable"));
                let _ = state::record_event(
                    ingress,
                    event_id,
                    "",
                    "refused",
                    Some("protection_unavailable"),
                    None,
                    None,
                    None,
                    false,
                );
            }
            Err(error) => return Err(gateway_failure(error)),
        }
    }
    Ok(())
}

fn record_staged_items(
    ingress: &Ingress,
    plan: &Plan,
    receipts: &std::collections::BTreeMap<String, Disposition>,
) {
    for item in &plan.items {
        if plan
            .completions
            .iter()
            .any(|(event_id, _, _)| event_id == &item.event.id)
        {
            continue;
        }
        let accepted = receipts
            .get(&item.event.id)
            .is_some_and(|disposition| *disposition == Disposition::Accepted);
        let _ = state::record_event(
            ingress,
            &item.event.id,
            &item.event.room.chat,
            if accepted { "submitted" } else { "refused" },
            (!accepted).then_some("gateway_refused"),
            None,
            Some(&item.event.sender.id),
            Some(&item.event.room),
            item.event.mentioned,
        );
    }
}

fn update_commit_status(connection: &Connection, ingress: &Ingress) {
    let pending = state::pending_count(ingress).unwrap_or(0);
    let gap = state::state(ingress)
        .map(|state| state.gap)
        .unwrap_or(false);
    set_status(connection, |status| {
        status["sync"]["continuity"] = serde_json::json!("ready");
        status["sync"]["gap"] = serde_json::json!(gap);
        status["sync"]["pending"] = serde_json::json!(pending);
        status["sync"]["staged_batches"] = serde_json::json!(0);
    });
}

async fn commit_batch(
    connection: &Connection,
    ingress: &Ingress,
    row: state::BatchRow,
    cancel: &CancellationToken,
) -> Result<(), ConnectionFailure> {
    let sync: SyncResponse =
        serde_json::from_str(&row.payload).map_err(|_| ConnectionFailure::Configuration)?;
    apply_account_data(ingress, &sync)?;
    apply_device_lists(ingress, &sync);
    process_to_device(connection, ingress, &sync, cancel).await?;
    let mut plan = Plan::default();
    process_rooms(connection, ingress, &sync, &mut plan, cancel).await?;
    if plan.items.is_empty() {
        advance_empty(ingress, &row).await?;
    } else {
        let receipts = stage_plan(ingress, &row, &plan).await?;
        complete_preparations(connection, ingress, &plan).await?;
        record_staged_items(ingress, &plan, &receipts);
    }
    state::save_sync_token(ingress, &row.next_batch)
        .map_err(|_| ConnectionFailure::Configuration)?;
    state::mark_batch_committed(ingress, &row.batch_id)
        .map_err(|_| ConnectionFailure::Configuration)?;
    let _ = state::prune_batches(ingress);
    update_commit_status(connection, ingress);
    Ok(())
}

fn apply_account_data(ingress: &Ingress, sync: &SyncResponse) -> Result<(), ConnectionFailure> {
    for event in &sync.account_data.events {
        if events::event_type(event) == Some("m.direct") {
            let direct = events::direct_rooms(events::content(event));
            for rooms in direct.values() {
                for room in rooms {
                    state::mark_direct(ingress, room, true)
                        .map_err(|_| ConnectionFailure::Configuration)?;
                }
            }
        }
    }
    Ok(())
}

fn store_to_device_key(
    connection: &Connection,
    ingress: &Ingress,
    event: &Value,
) -> Result<Option<String>, ConnectionFailure> {
    if events::event_type(event) != Some("m.room_key") {
        return Ok(None);
    }
    let Some(sender) = events::sender(event) else {
        return Ok(None);
    };
    if !valid_user_id(sender) || sender == connection.settings.user_id {
        return Ok(None);
    }
    let content = events::content(event);
    let Some(room_id) = content
        .get("room_id")
        .and_then(Value::as_str)
        .filter(|room| valid_room_id(room))
    else {
        return Ok(None);
    };
    let Some(session_id) = content
        .get("session_id")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty() && id.len() <= 512 && !id.contains('\0'))
    else {
        return Ok(None);
    };
    let Some(key_b64) = content
        .get("session_key")
        .and_then(Value::as_str)
        .filter(|key| crypto::key_bytes(key).is_some())
    else {
        return Ok(None);
    };
    if let Some(algorithm) = content.get("algorithm").and_then(Value::as_str)
        && algorithm != FIXTURE_ALGORITHM
        && algorithm != "m.megolm.v1.aes-sha2"
    {
        return Ok(None);
    }
    state::store_room_key(ingress, room_id, session_id, key_b64)
        .map_err(|_| ConnectionFailure::Configuration)?;
    Ok(Some(room_id.to_owned()))
}

async fn join_invite(
    connection: &Connection,
    ingress: &Ingress,
    room_id: &str,
    invite: &mercury_matrix_protocol::sync::InvitedRoom,
    cancel: &CancellationToken,
) -> Result<(), ConnectionFailure> {
    if !valid_room_id(room_id) {
        return Ok(());
    }
    let bot = &connection.settings.user_id;
    let Some(member) = invite.invite_state.events.iter().find(|event| {
        events::event_type(event) == Some("m.room.member")
            && event.get("state_key").and_then(Value::as_str) == Some(bot.as_str())
            && events::member_membership(event) == Some("invite")
    }) else {
        return Ok(());
    };
    let Some(inviter) = events::sender(member) else {
        return Ok(());
    };
    let allowed = valid_user_id(inviter)
        && (connection.settings.access.users.contains(inviter)
            || connection.settings.access.operators.contains(inviter));
    let denied = connection
        .settings
        .access
        .scope
        .denied_destinations
        .contains(room_id);
    if !allowed || denied {
        set_refusal(connection, Some("unauthorized_invite"));
        return Ok(());
    }
    if !connection.settings.join_invites {
        set_refusal(connection, Some("invites_disabled"));
        return Ok(());
    }
    match connection.api.join(room_id, cancel).await {
        Ok(joined) => {
            let direct = events::member_is_direct(member);
            let _ = state::mark_direct(ingress, &joined, direct);
            Ok(())
        }
        Err(ApiError::Cancelled) => Err(ConnectionFailure::Stopped),
        Err(ApiError::Credentials) => Err(ConnectionFailure::Credentials),
        Err(ApiError::Forbidden | ApiError::NotFound | ApiError::Invalid) => {
            set_refusal(connection, Some("join_refused"));
            Ok(())
        }
        Err(_) => Err(ConnectionFailure::Retryable),
    }
}

fn apply_baseline(
    ingress: &Ingress,
    runtime: &mut intake::RoomRuntime,
    room_id: &str,
    joined: &mercury_matrix_protocol::sync::JoinedRoom,
    plan: &mut Plan,
) -> Result<bool, ConnectionFailure> {
    if runtime.row.baseline {
        return Ok(false);
    }
    let last = joined
        .timeline
        .events
        .iter()
        .filter_map(events::event_id)
        .rfind(|id| valid_event_id(id))
        .map(str::to_owned);
    runtime.row.baseline = true;
    runtime.row.last_event_id = last.or(runtime.row.last_event_id.clone());
    if runtime.row.joined {
        plan.joined.insert(room_id.to_owned());
    }
    state::upsert_room(ingress, &runtime.row).map_err(|_| ConnectionFailure::Configuration)?;
    Ok(true)
}

fn update_unjoined(
    runtime: &mut intake::RoomRuntime,
    joined: &mercury_matrix_protocol::sync::JoinedRoom,
) {
    runtime.row.last_event_id = joined
        .timeline
        .events
        .iter()
        .filter_map(events::event_id)
        .rfind(|id| valid_event_id(id))
        .map(str::to_owned)
        .or(runtime.row.last_event_id.clone());
}

async fn timeline_batch(
    connection: &Connection,
    runtime: &intake::RoomRuntime,
    joined: &mercury_matrix_protocol::sync::JoinedRoom,
    cancel: &CancellationToken,
) -> Result<(Vec<Value>, bool), ConnectionFailure> {
    let mut events_to_process = Vec::new();
    let mut gap = runtime.row.gap;
    if joined.timeline.limited {
        match joined.timeline.prev_batch.as_deref() {
            Some(prev_batch) if runtime.row.last_event_id.is_some() => {
                let (backfill, backfill_gap) =
                    backfill(connection, runtime, prev_batch, cancel).await?;
                gap |= backfill_gap;
                events_to_process.extend(backfill);
            }
            _ => gap = true,
        }
    }
    events_to_process.extend(joined.timeline.events.iter().cloned());
    Ok((events_to_process, gap))
}

fn is_state_event(event: &Value) -> bool {
    matches!(
        events::event_type(event),
        Some(
            "m.room.member"
                | "m.room.power_levels"
                | "m.room.encryption"
                | "m.room.create"
                | "m.room.topic"
                | "m.room.name"
                | "m.room.canonical_alias"
        )
    )
}

fn accept_prepared(plan: &mut Plan, input: intake::PreparedInput) {
    let event_id = input.event.id.clone();
    let room = input.event.room.clone();
    let preparation = match (input.token.clone(), input.completion.clone()) {
        (Some(token), Some(completion)) => {
            plan.completions
                .push((event_id.clone(), token.clone(), completion));
            plan.protected_rooms
                .insert((room.chat.clone(), room.thread.clone()));
            Some(Preparation {
                token,
                purpose: PreparationPurpose::ProtectedContent,
                expires_ms: state::now_ms() + 60_000,
                protection: input.protection.clone(),
            })
        }
        _ => None,
    };
    if input.protection.is_some() {
        plan.protected_rooms
            .insert((room.chat.clone(), room.thread.clone()));
    }
    plan.items.push(HandoffItem {
        event: input.event,
        preparation,
    });
}

async fn process_event(
    connection: &Connection,
    ingress: &Ingress,
    runtime: &intake::RoomRuntime,
    room_id: &str,
    event: &Value,
    event_id: &str,
    sender: Option<&str>,
    cancel: &CancellationToken,
    plan: &mut Plan,
) -> Result<(), ConnectionFailure> {
    match intake::prepare_event(connection, ingress, runtime, event, cancel).await {
        intake::Prepared::Ready(input) => accept_prepared(plan, *input),
        intake::Prepared::Pending(reason) => {
            let _ = state::record_event(
                ingress,
                event_id,
                room_id,
                "pending",
                Some(reason),
                Some(&event.to_string()),
                sender,
                None,
                false,
            );
            set_refusal(connection, Some(reason));
        }
        intake::Prepared::Refused(reason) => {
            let _ = state::record_event(
                ingress,
                event_id,
                room_id,
                "refused",
                Some(reason),
                None,
                sender,
                None,
                false,
            );
            set_refusal(connection, Some(reason));
        }
        intake::Prepared::Ignored(reason) => {
            let _ = state::record_event(
                ingress,
                event_id,
                room_id,
                "ignored",
                Some(reason),
                None,
                sender,
                None,
                false,
            );
        }
    }
    Ok(())
}

async fn process_timeline(
    connection: &Connection,
    ingress: &Ingress,
    runtime: &mut intake::RoomRuntime,
    room_id: &str,
    events_to_process: Vec<Value>,
    cancel: &CancellationToken,
    plan: &mut Plan,
) -> Result<(), ConnectionFailure> {
    let mut seen = HashSet::new();
    let mut last_seen = runtime.row.last_event_id.clone();
    for event in events_to_process {
        let Some(event_id) = events::event_id(&event).map(str::to_owned) else {
            continue;
        };
        if !valid_event_id(&event_id) || !seen.insert(event_id.clone()) {
            continue;
        }
        if runtime.row.last_event_id.as_deref() == Some(event_id.as_str()) {
            continue;
        }
        last_seen = Some(event_id.clone());
        if is_state_event(&event) {
            let _ = runtime.apply_state(ingress, &event, &connection.settings.user_id);
            runtime.row.joined = runtime.bot_joined(&connection.settings.user_id);
            continue;
        }
        if state::event_state(ingress, &event_id)
            .ok()
            .flatten()
            .is_some()
        {
            continue;
        }
        let sender = events::sender(&event).map(str::to_owned);
        process_event(
            connection,
            ingress,
            runtime,
            room_id,
            &event,
            &event_id,
            sender.as_deref(),
            cancel,
            plan,
        )
        .await?;
    }
    runtime.row.last_event_id = last_seen.or(runtime.row.last_event_id.clone());
    Ok(())
}

async fn process_room(
    connection: &Connection,
    ingress: &Ingress,
    room_id: &str,
    joined: &mercury_matrix_protocol::sync::JoinedRoom,
    plan: &mut Plan,
    cancel: &CancellationToken,
) -> Result<(), ConnectionFailure> {
    if !valid_room_id(room_id) {
        return Ok(());
    }
    let mut runtime = intake::RoomRuntime::load(ingress, room_id, &connection.settings)
        .map_err(|_| ConnectionFailure::Configuration)?;
    for event in &joined.state.events {
        let _ = runtime.apply_state(ingress, event, &connection.settings.user_id);
    }
    runtime.row.joined = runtime.bot_joined(&connection.settings.user_id);
    if apply_baseline(ingress, &mut runtime, room_id, joined, plan)? {
        return Ok(());
    }
    if !runtime.row.joined {
        update_unjoined(&mut runtime, joined);
        state::upsert_room(ingress, &runtime.row).map_err(|_| ConnectionFailure::Configuration)?;
        return Ok(());
    }
    let (events_to_process, gap) = timeline_batch(connection, &runtime, joined, cancel).await?;
    process_timeline(
        connection,
        ingress,
        &mut runtime,
        room_id,
        events_to_process,
        cancel,
        plan,
    )
    .await?;
    runtime.row.joined = runtime.bot_joined(&connection.settings.user_id);
    runtime.row.gap = gap;
    state::upsert_room(ingress, &runtime.row).map_err(|_| ConnectionFailure::Configuration)?;
    if runtime.row.joined {
        plan.joined.insert(room_id.to_owned());
    }
    if gap {
        let _ = state::save_gap(ingress, true);
        let _ = ingress.report_gap();
        set_status(connection, |status| {
            status["sync"]["gap"] = serde_json::json!(true);
            status["sync"]["continuity"] = serde_json::json!("gap");
        });
    }
    Ok(())
}

async fn backfill(
    connection: &Connection,
    runtime: &intake::RoomRuntime,
    prev_batch: &str,
    cancel: &CancellationToken,
) -> Result<(Vec<Value>, bool), ConnectionFailure> {
    let limit = connection.settings.backfill_limit();
    let mut from = Some(prev_batch.to_owned());
    let mut collected = Vec::new();
    let mut reached_boundary = false;
    let mut pages = 0;
    while let Some(token) = from.take() {
        if pages >= 8 || collected.len() >= limit {
            break;
        }
        pages += 1;
        match connection
            .api
            .messages(&runtime.room_id, &token, limit.min(200), cancel)
            .await
        {
            Ok(response) => {
                if response.chunk.is_empty() {
                    break;
                }
                for event in response.chunk {
                    if events::event_room_id(&event).is_some_and(|room| room != runtime.room_id) {
                        continue;
                    }
                    if events::event_id(&event)
                        .is_some_and(|id| runtime.row.last_event_id.as_deref() == Some(id))
                    {
                        reached_boundary = true;
                    }
                    collected.push(event);
                    if collected.len() >= limit {
                        break;
                    }
                }
                if reached_boundary {
                    break;
                }
                from = response.end;
            }
            Err(ApiError::Forbidden | ApiError::NotFound) => return Ok((Vec::new(), true)),
            Err(ApiError::Cancelled) => return Err(ConnectionFailure::Stopped),
            Err(ApiError::Credentials) => return Err(ConnectionFailure::Credentials),
            Err(_) => return Err(ConnectionFailure::Retryable),
        }
    }
    let gap = !reached_boundary;
    collected.reverse();
    let mut seen = HashSet::new();
    collected.retain(|event| {
        events::event_id(event)
            .map(|id| seen.insert(id.to_owned()))
            .unwrap_or(false)
    });
    Ok((collected, gap))
}

async fn apply_protection(
    connection: &Connection,
    ingress: &Ingress,
    plan: &Plan,
) -> Result<(), ConnectionFailure> {
    for room_id in &plan.joined {
        let Some(row) = state::room(ingress, room_id).ok().flatten() else {
            continue;
        };
        let encrypted = row.encrypted;
        let proof = encrypted && connection.crypto_ready;
        let room = Room {
            kind: if row.is_direct {
                mercury_gateway_core::messaging::RoomKind::Direct
            } else {
                mercury_gateway_core::messaging::RoomKind::Group
            },
            chat: room_id.clone(),
            thread: None,
        };
        if encrypted {
            ingress
                .update_delivery_protection(
                    room,
                    proof.then(|| intake::PROTECTION_CLASS.to_owned()),
                )
                .await
                .map_err(gateway_failure)?;
        }
    }
    for (room_id, thread) in &plan.protected_rooms {
        if !connection.crypto_ready {
            continue;
        }
        let room = Room {
            kind: mercury_gateway_core::messaging::RoomKind::Group,
            chat: room_id.clone(),
            thread: thread.clone(),
        };
        ingress
            .update_delivery_protection(room, Some(intake::PROTECTION_CLASS.to_owned()))
            .await
            .map_err(gateway_failure)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn state_events_are_classified_for_timeline_application() {
        for kind in [
            "m.room.member",
            "m.room.power_levels",
            "m.room.encryption",
            "m.room.create",
            "m.room.topic",
            "m.room.name",
            "m.room.canonical_alias",
        ] {
            assert!(is_state_event(&serde_json::json!({"type": kind})));
        }
        assert!(!is_state_event(
            &serde_json::json!({"type": "m.room.message"})
        ));
        assert!(!is_state_event(&serde_json::json!({})));
    }
}

async fn retry_pending(
    connection: &Connection,
    ingress: &Ingress,
    room_filter: Option<&str>,
    cancel: &CancellationToken,
) -> Result<(), ConnectionFailure> {
    let pending = state::pending_events(ingress, room_filter)
        .map_err(|_| ConnectionFailure::Configuration)?;
    for item in pending {
        let Some((state, _)) = state::event_state(ingress, &item.event_id).ok().flatten() else {
            continue;
        };
        if state != "pending" {
            continue;
        }
        let runtime = intake::RoomRuntime::load(ingress, &item.room_id, &connection.settings)
            .map_err(|_| ConnectionFailure::Configuration)?;
        let raw: Value = match serde_json::from_str(&item.raw) {
            Ok(raw) => raw,
            Err(_) => {
                let _ = state::record_event(
                    ingress,
                    &item.event_id,
                    &item.room_id,
                    "refused",
                    Some("invalid_ciphertext"),
                    None,
                    Some(&item.sender),
                    None,
                    false,
                );
                continue;
            }
        };
        match intake::prepare_event(connection, ingress, &runtime, &raw, cancel).await {
            intake::Prepared::Pending(_) => {}
            intake::Prepared::Refused(reason) => {
                let _ = state::record_event(
                    ingress,
                    &item.event_id,
                    &item.room_id,
                    "refused",
                    Some(reason),
                    None,
                    Some(&item.sender),
                    None,
                    false,
                );
                set_refusal(connection, Some(reason));
            }
            intake::Prepared::Ignored(reason) => {
                let _ = state::record_event(
                    ingress,
                    &item.event_id,
                    &item.room_id,
                    "ignored",
                    Some(reason),
                    None,
                    Some(&item.sender),
                    None,
                    false,
                );
            }
            intake::Prepared::Ready(input) => {
                if let Some(protection) = &input.protection {
                    ingress
                        .update_delivery_protection(
                            input.event.room.clone(),
                            Some(protection.clone()),
                        )
                        .await
                        .map_err(gateway_failure)?;
                }
                let preparation = match (input.token.clone(), input.completion.clone()) {
                    (Some(token), Some(completion)) => Some((
                        token.clone(),
                        completion,
                        Preparation {
                            token,
                            purpose: PreparationPurpose::ProtectedContent,
                            expires_ms: state::now_ms() + 60_000,
                            protection: input.protection.clone(),
                        },
                    )),
                    _ => None,
                };
                let handoff = Handoff {
                    id: format!(
                        "matrix-pending-{}",
                        hex(&sha256(item.event_id.as_bytes())[..16])
                    ),
                    items: vec![HandoffItem {
                        event: input.event.clone(),
                        preparation: preparation.as_ref().map(|(_, _, prep)| prep.clone()),
                    }],
                    advance: None,
                };
                ingress
                    .stage_handoff(handoff)
                    .await
                    .map_err(gateway_failure)?;
                if let Some((token, message, _)) = preparation {
                    match ingress
                        .complete_preparation(item.event_id.clone(), token, message)
                        .await
                    {
                        Ok(receipt) => {
                            let state = if receipt.disposition == Disposition::Accepted {
                                "submitted"
                            } else {
                                "refused"
                            };
                            let _ = state::record_event(
                                ingress,
                                &item.event_id,
                                &item.room_id,
                                state,
                                (state == "refused").then_some("gateway_refused"),
                                None,
                                Some(&item.sender),
                                Some(&input.event.room),
                                input.event.mentioned,
                            );
                        }
                        Err(GatewayError::ProtectionUnavailable) => {
                            set_refusal(connection, Some("protection_unavailable"));
                            let _ = state::record_event(
                                ingress,
                                &item.event_id,
                                &item.room_id,
                                "refused",
                                Some("protection_unavailable"),
                                None,
                                Some(&item.sender),
                                None,
                                false,
                            );
                        }
                        Err(error) => return Err(gateway_failure(error)),
                    }
                } else {
                    let _ = state::record_event(
                        ingress,
                        &item.event_id,
                        &item.room_id,
                        "submitted",
                        None,
                        None,
                        Some(&item.sender),
                        Some(&input.event.room),
                        input.event.mentioned,
                    );
                }
            }
        }
    }
    Ok(())
}
