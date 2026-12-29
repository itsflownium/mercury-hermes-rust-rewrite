use super::{
    METHODS, package_status,
    store::{self, JobRecord},
};
use crate::{Peer, RpcError, RpcResult, Shared, stock_plugins::MeetingPackageStatus};
use serde_json::{Value, json};
use std::{path::Path, sync::Arc};

fn require_owner(peer: &Peer) -> Result<(), RpcError> {
    if peer.canonical && peer.local_native && !peer.scoped() && peer.member.is_none() {
        Ok(())
    } else {
        Err(RpcError::new(
            4403,
            "permission_denied",
            "Private profile owner required",
        ))
    }
}

fn required_text(params: &Value, key: &str, label: &'static str) -> Result<String, RpcError> {
    let value = params
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| {
            !value.is_empty() && value.len() <= 512 && !value.chars().any(char::is_control)
        })
        .ok_or_else(|| RpcError::invalid(format!("{label} is required")))?;
    Ok(value.to_owned())
}

fn status_value(root: &Path, plugin: Option<crate::stock_plugins::TeamsMeetingsPlugin>) -> Value {
    let package = plugin.map_or_else(
        || MeetingPackageStatus {
            active: false,
            installed: false,
            enabled: false,
            version: None,
            tested_version: String::new(),
            reason: "Teams meetings plugin is not linked into this gateway build".into(),
        },
        |plugin| package_status(plugin, root),
    );
    let settings = store::load_settings(root);
    let (configured, tenant_id, target) = match (&plugin, &settings) {
        (Some(plugin), Ok(Some(settings))) => match (plugin.policy)(settings) {
            Ok(policy) => (
                true,
                Some(policy.tenant_id),
                Some(json!({
                    "mode": policy.target.mode,
                    "conversation": policy.target.conversation,
                    "tenant_id": policy.target.tenant_id,
                })),
            ),
            Err(_) => (true, None, None),
        },
        _ => (false, None, None),
    };
    let subscriptions: Vec<Value> = store::subscriptions(root)
        .unwrap_or_default()
        .into_iter()
        .map(|subscription| {
            json!({
                "subscription_id": subscription.subscription_id,
                "tenant_id": subscription.tenant_id,
                "resource": subscription.resource,
                "status": subscription.status,
            })
        })
        .collect();
    let counts = store::counts(root).unwrap_or_else(|_| json!({"jobs":{},"deliveries":{}}));
    json!({
        "plugin": plugin.is_some(),
        "package": package,
        "configured": configured,
        "settings_available": settings.is_ok(),
        "tenant_id": tenant_id,
        "target": target,
        "subscriptions": subscriptions,
        "counts": counts,
    })
}

fn job_value(job: &JobRecord, delivery: Option<store::DeliveryRecord>) -> Value {
    let error = match (&job.error_kind, &job.error_message) {
        (Some(kind), Some(message)) => json!({"kind": kind, "message": message}),
        _ => Value::Null,
    };
    let delivery = delivery.map(|delivery| {
        json!({
            "delivery_id": delivery.delivery_id,
            "tenant_id": delivery.tenant_id,
            "mode": delivery.mode,
            "conversation": delivery.conversation,
            "state": delivery.state,
            "attempt": delivery.attempt,
            "provider_message_id": delivery.provider_message_id,
            "error": delivery.error,
            "created_at": delivery.created_at,
            "updated_at": delivery.updated_at,
        })
    });
    json!({
        "job_id": job.job_id,
        "tenant_id": job.tenant_id,
        "subscription_id": job.subscription_id,
        "notification_id": job.notification_id,
        "status": job.status,
        "source_event_type": job.source_event_type,
        "meeting_id": job.meeting_id,
        "organizer_user_id": job.organizer_user_id,
        "join_web_url": job.join_web_url,
        "artifact_strategy": job.artifact_strategy,
        "artifact_id": job.artifact_id,
        "summary": job.summary,
        "error": error,
        "attempts": job.attempts,
        "created_at": job.created_at,
        "updated_at": job.updated_at,
        "delivery": delivery,
    })
}

pub(super) async fn handle(
    shared: &Arc<Shared>,
    method: &str,
    params: &Value,
    peer: &Peer,
) -> RpcResult {
    require_owner(peer)?;
    if !params.is_object() {
        return Err(RpcError::invalid("params must be an object"));
    }
    let root = shared.library.root();
    let plugin = shared.meetings.plugin;
    match method {
        "meetings.status" => Ok(status_value(root, plugin)),
        "meetings.configure" => {
            let plugin =
                plugin.ok_or_else(|| RpcError::invalid("Teams meetings plugin is unavailable"))?;
            let package = package_status(plugin, root);
            if !package.active {
                return Err(RpcError::invalid(format!(
                    "Teams meeting catalog package is inactive: {}",
                    package.reason
                )));
            }
            let raw = params
                .get("settings")
                .filter(|value| value.is_object())
                .ok_or_else(|| RpcError::invalid("settings object is required"))?;
            let normalized = (plugin.validate)(root, raw).map_err(|message| {
                RpcError::invalid(format!("Invalid Teams meetings settings: {message}"))
            })?;
            let policy = (plugin.policy)(&normalized).map_err(|message| {
                RpcError::invalid(format!("Invalid Teams meetings settings: {message}"))
            })?;
            if policy.tenant_id != policy.target.tenant_id {
                return Err(RpcError::invalid(
                    "Teams meeting delivery tenant must match the authorized Graph tenant",
                ));
            }
            store::save_settings(root, &normalized).map_err(RpcError::internal)?;
            shared.meetings.wake();
            Ok(status_value(root, Some(plugin)))
        }
        "meetings.register_subscription" => {
            let plugin =
                plugin.ok_or_else(|| RpcError::invalid("Teams meetings plugin is unavailable"))?;
            let package = package_status(plugin, root);
            if !package.active {
                return Err(RpcError::invalid(format!(
                    "Teams meeting catalog package is inactive: {}",
                    package.reason
                )));
            }
            let settings = store::load_settings(root)
                .map_err(RpcError::internal)?
                .ok_or_else(|| {
                    RpcError::invalid("Configure Teams meetings before registering a subscription")
                })?;
            let policy = (plugin.policy)(&settings).map_err(|message| {
                RpcError::invalid(format!("Invalid Teams meetings settings: {message}"))
            })?;
            let subscription_id = required_text(params, "subscription_id", "subscription_id")?;
            let resource = required_text(params, "resource", "resource")?;
            if let Some(tenant_id) = params.get("tenant_id").and_then(Value::as_str)
                && tenant_id.trim() != policy.tenant_id
            {
                return Err(RpcError::invalid(
                    "Subscription tenant must match the authorized Graph tenant",
                ));
            }
            store::register_subscription(root, &subscription_id, &policy.tenant_id, &resource)
                .map_err(RpcError::internal)?;
            Ok(status_value(root, Some(plugin)))
        }
        "meetings.revoke_subscription" => {
            let subscription_id = required_text(params, "subscription_id", "subscription_id")?;
            let revoked =
                store::revoke_subscription(root, &subscription_id).map_err(RpcError::internal)?;
            if !revoked {
                return Err(RpcError::invalid("Unknown meeting subscription"));
            }
            shared.meetings.wake();
            Ok(status_value(root, plugin))
        }
        "meetings.jobs" => {
            if let Some(job_id) = params.get("job_id") {
                let job_id = job_id
                    .as_str()
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .ok_or_else(|| RpcError::invalid("job_id must be a non-empty string"))?;
                let job = store::job(root, job_id)
                    .map_err(RpcError::internal)?
                    .ok_or_else(|| RpcError::invalid("Unknown meeting job"))?;
                let delivery = store::delivery_for_job(root, job_id).map_err(RpcError::internal)?;
                return Ok(json!({"job": job_value(&job, delivery)}));
            }
            let limit = params
                .get("limit")
                .and_then(Value::as_u64)
                .unwrap_or(100)
                .min(500) as usize;
            let jobs = store::list_jobs(root, limit).map_err(RpcError::internal)?;
            let rows: Vec<Value> = jobs
                .iter()
                .map(|job| {
                    let delivery = store::delivery_for_job(root, &job.job_id).ok().flatten();
                    job_value(job, delivery)
                })
                .collect();
            Ok(json!({"jobs": rows}))
        }
        _ if METHODS.contains(&method) => Err(RpcError::invalid("Unsupported meetings method")),
        _ => Err(RpcError::invalid("Unsupported meetings method")),
    }
}
