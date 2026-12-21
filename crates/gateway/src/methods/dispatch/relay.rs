//! Cross-profile bot requests and delivery receipts.
use super::*;

pub(super) async fn roster_sync(library: Library, params: &Value) -> RpcResult {
    let agents = match params.get("agents") {
        Some(Value::Array(rows)) => rows.clone(),
        _ => Vec::new(),
    };
    let root = bot_relay_root(library.root());
    let count = blocking(move || bot_sync_roster(&root, &agents)).await?;
    Ok(json!({"count":count}))
}

pub(super) async fn outbox_drain(library: Library) -> RpcResult {
    let root = bot_relay_root(library.root());
    let envelopes = blocking(move || bot_drain_outbox(&root)).await?;
    Ok(json!({"envelopes":envelopes}))
}

pub(super) async fn reply(library: Library, params: &Value) -> RpcResult {
    let id = optional_string(params, "id")?
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| RpcError::new(4093, "invalid_params", "id required"))?
        .to_owned();
    if !bot_reply_id_valid(&id) {
        return Err(RpcError::new(
            4094,
            "invalid_params",
            format!("invalid envelope id: {id:?}"),
        ));
    }
    let reply = optional_string(params, "reply")?.unwrap_or("").to_owned();
    let error = optional_string(params, "error")?.unwrap_or("").to_owned();
    let reason = optional_string(params, "reason")?.unwrap_or("").to_owned();
    let root = bot_relay_root(library.root());
    blocking(move || {
        bot_relay_dirs(&root).and_then(|base| bot_write_reply(&base, &id, &reply, &error, &reason))
    })
    .await?;
    Ok(json!({"ok":true}))
}

pub(super) async fn deliver(library: Library, params: &Value) -> RpcResult {
    let id = optional_string(params, "id")?.unwrap_or("").to_owned();
    if !bot_delivery_id_valid(&id) {
        return Err(RpcError::new(
            4090,
            "invalid_params",
            "delivery id must be 32 to 64 lowercase hex characters",
        ));
    }
    let profile = optional_string(params, "profile")?.unwrap_or("").to_owned();
    if !bot_handle_valid(&profile) {
        return Err(RpcError::new(4090, "invalid_params", "invalid profile"));
    }
    let message = params["message"]
        .as_str()
        .ok_or_else(|| RpcError::new(4090, "invalid_params", "message must be a string"))?
        .to_owned();
    let from_profile = optional_string(params, "from_profile")?
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned);
    let profiles = blocking(move || bot_profiles(&library)).await?;
    let Some((target_name, target_home, _)) = bot_resolve_profile(&profiles, &profile)
        .map(|resolved| (resolved.0.clone(), resolved.1.clone(), resolved.2))
    else {
        return Err(RpcError::new(
            4092,
            "unknown_profile",
            format!("no profile '{profile}' on this gateway"),
        ));
    };
    let names: Vec<String> = profiles.iter().map(|resolved| resolved.0.clone()).collect();
    let target_handle = bot_profile_handle(&target_name, &names);
    let sender = from_profile
        .as_deref()
        .filter(|value| bot_handle_valid(value))
        .map(|value| relay_profile_name(value, &profiles).to_owned());
    let params = params.clone();
    let write_id = id.clone();
    let write_message = message.clone();
    let profile_home = target_home.to_string_lossy().into_owned();
    let receipt_home = target_home.clone();
    blocking(move || {
        bot_write_delivery(
            &target_home,
            &target_name,
            &target_handle,
            sender.as_deref(),
            &write_id,
            &write_message,
            &params,
        )
    })
    .await?;
    // Idempotent redelivery: a retry of an existing delivery
    // answers with its current receipt, never a fresh queued one.
    if let Ok(text) = std::fs::read_to_string(
        receipt_home
            .join("runtime")
            .join("bot_live_delivery")
            .join(format!("{id}.json")),
    ) && let Ok(receipt) = serde_json::from_str::<Value>(&text)
        && receipt["status"].as_str() != Some("queued")
    {
        return Ok(bot_delivery_result(&receipt, &receipt_home, &id));
    }
    // Contract BotRelayDeliverResult.session_id is a required string;
    // "" is upstream's discovered no-Bot-Chat-yet spelling here (no
    // admission exists in Mercury, and none is claimed).
    Ok(
        json!({"status":"queued","delivery_id":id,"profile_home":profile_home,
    "session_id":"","admission_id":Value::Null,"message":message}),
    )
}

pub(super) async fn cancel(library: Library, params: &Value) -> RpcResult {
    // Own-only (upstream `session_bot_cancel.py`): the caller proves
    // `bot:<sender>` via author_id/from_profile and it must match the
    // receipt author. Queued cancels and withdraws the envelope,
    // claimed notes cancel_pending, terminal answers finished.
    let id = bot_requested_delivery_id(params)?;
    let root = bot_relay_root(library.root());
    let profiles = blocking(move || bot_profiles(&library)).await?;
    let scope = bot_relay_scope(params, &profiles)?;
    let expected = bot_expected_author(params, &profiles)?;
    let write_id = id.clone();
    let outcome = blocking(move || {
        Ok(mercury_engine::bot_relay::cancel_delivery(
            &root,
            &write_id,
            expected.as_deref(),
            scope.as_deref(),
        ))
    })
    .await?;
    match outcome {
        Ok(outcome) => {
            let status = match outcome.verdict {
                mercury_engine::bot_relay::CancelVerdict::Cancelled => "cancelled",
                mercury_engine::bot_relay::CancelVerdict::Stopping => "stopping",
                mercury_engine::bot_relay::CancelVerdict::Finished => "finished",
            };
            Ok(json!({"delivery_id":id,"status":status,"receipt_status":outcome.receipt_status}))
        }
        Err(mercury_engine::bot_relay::CancelFailure::NotFound) => Err(RpcError::new(
            4094,
            "not_found",
            format!("no delivery '{id}' on this gateway"),
        )),
        Err(mercury_engine::bot_relay::CancelFailure::NotOwned) => Err(RpcError::new(
            4091,
            "permission_denied",
            format!("delivery {id} is not yours to cancel"),
        )),
        Err(mercury_engine::bot_relay::CancelFailure::Write(error)) => {
            Err(RpcError::internal(anyhow::anyhow!(error)))
        }
    }
}

pub(super) async fn settle(library: Library, params: &Value) -> RpcResult {
    // Finalize a still-queued delivery as never sent (upstream
    // `session_bot.py:settle` subset): receipt failed with the
    // reason (default runtime_coordination_required), envelope
    // withdrawn, answered in the deliver receipt shape. Any other
    // receipt state answers unchanged; unknown ids refuse.
    let id = bot_requested_delivery_id(params)?;
    let reason = optional_string(params, "reason")?
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned);
    let root = bot_relay_root(library.root());
    let profiles = blocking(move || bot_profiles(&library)).await?;
    let scope = bot_relay_scope(params, &profiles)?;
    let write_id = id.clone();
    let settled = blocking(move || {
        Ok(mercury_engine::bot_relay::settle_delivery(
            &root,
            &write_id,
            reason.as_deref(),
            scope.as_deref(),
        ))
    })
    .await?;
    match settled {
        Some(Ok(outcome)) => Ok(bot_delivery_result(&outcome.receipt, &outcome.home, &id)),
        Some(Err(error)) => Err(RpcError::internal(anyhow::anyhow!(error))),
        None => Err(RpcError::new(
            4094,
            "not_found",
            format!("no delivery '{id}' on this gateway"),
        )),
    }
}

pub(super) async fn deliveries(library: Library, params: &Value) -> RpcResult {
    let requested = optional_string(params, "profile")?
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or("default")
        .to_owned();
    let profiles = blocking(move || bot_profiles(&library)).await?;
    let Some(sender) =
        bot_resolve_profile(&profiles, &requested).map(|resolved| resolved.0.clone())
    else {
        return Err(RpcError::new(
            4092,
            "unknown_profile",
            format!("no profile '{requested}' on this gateway"),
        ));
    };
    let snapshot = profiles.clone();
    let listed_sender = sender.clone();
    let deliveries =
        blocking(move || Ok(bot_list_sender_deliveries(&snapshot, &listed_sender))).await?;
    Ok(json!({"sender":sender,"deliveries":deliveries}))
}
