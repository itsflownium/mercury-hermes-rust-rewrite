use super::store;
use crate::{
    Shared,
    stock_plugins::{
        MeetingDeliveryInput, MeetingDeliveryOutcome, MeetingFailure, MeetingFailureKind,
        MeetingJobInput, MeetingNotification,
    },
};
use std::{path::Path, sync::Arc, time::Duration};

const MAX_ATTEMPTS: i64 = 3;

pub(super) async fn run(shared: Arc<Shared>) {
    let root = shared.library.root().to_path_buf();
    recover(&root);
    loop {
        if shared.shutdown.is_cancelled() {
            break;
        }
        process_pending(&shared).await;
        tokio::select! {
            _ = shared.shutdown.cancelled() => break,
            _ = shared.meetings.notify.notified() => {}
            _ = tokio::time::sleep(Duration::from_millis(200)) => {}
        }
    }
}

fn recover(root: &Path) {
    if let Err(error) = store::reset_processing_jobs(root) {
        eprintln!("teams meetings recovery could not reset processing jobs: {error:#}");
    }
    if let Err(error) = store::interrupt_sending_deliveries(root) {
        eprintln!("teams meetings recovery could not reconcile sending deliveries: {error:#}");
    }
}

async fn process_pending(shared: &Arc<Shared>) {
    let Some(plugin) = shared.meetings.plugin else {
        return;
    };
    let root = shared.library.root().to_path_buf();
    loop {
        if shared.shutdown.is_cancelled() {
            return;
        }
        let settings = match store::load_settings(&root) {
            Ok(Some(settings)) => settings,
            Ok(None) => return,
            Err(error) => {
                eprintln!("teams meetings settings unavailable: {error:#}");
                return;
            }
        };
        if !(plugin.package)(&root).active {
            return;
        }
        let policy = match (plugin.policy)(&settings) {
            Ok(policy) => policy,
            Err(error) => {
                eprintln!("teams meetings settings invalid: {error}");
                return;
            }
        };
        let job = match store::next_received_job(&root) {
            Ok(Some(job)) => Some(job),
            Ok(None) => None,
            Err(error) => {
                eprintln!("teams meetings could not read pending jobs: {error:#}");
                return;
            }
        };
        if let Some(job) = job {
            let subscription = store::subscription(&root, &job.subscription_id)
                .ok()
                .flatten();
            if subscription.as_ref().is_none_or(|subscription| {
                subscription.status != "active" || subscription.tenant_id != job.tenant_id
            }) {
                let _ = store::fail_job(
                    &root,
                    &job.job_id,
                    "subscription_revoked",
                    "Meeting subscription is revoked or no longer authorized",
                );
                continue;
            }
            if !matches!(store::mark_job_processing(&root, &job.job_id), Ok(true)) {
                continue;
            }
            let notification: MeetingNotification =
                match serde_json::from_value(job.notification.clone()) {
                    Ok(notification) => notification,
                    Err(error) => {
                        let _ = store::fail_job(
                            &root,
                            &job.job_id,
                            "invalid",
                            &format!("Stored meeting notification is invalid: {error}"),
                        );
                        continue;
                    }
                };
            let input = MeetingJobInput {
                profile_root: root.clone(),
                settings: settings.clone(),
                job_id: job.job_id.clone(),
                tenant_id: job.tenant_id.clone(),
                subscription_id: job.subscription_id.clone(),
                notification,
            };
            let result = tokio::select! {
                _ = shared.shutdown.cancelled() => return,
                result = (plugin.process)(input) => result,
            };
            match result {
                Ok(outcome) => {
                    if let Err(error) =
                        store::commit_summary(&root, &job.job_id, &outcome, &policy.target)
                    {
                        let _ = store::fail_job(
                            &root,
                            &job.job_id,
                            "storage",
                            &format!("Could not commit meeting summary: {error}"),
                        );
                    }
                }
                Err(failure) => handle_failure(&root, &job, failure),
            }
            continue;
        }
        if shared.meetings.delivery_held() {
            return;
        }
        let delivery = match store::next_pending_delivery(&root) {
            Ok(Some(delivery)) => delivery,
            Ok(None) => return,
            Err(error) => {
                eprintln!("teams meetings could not read pending deliveries: {error:#}");
                return;
            }
        };
        let job = match store::job(&root, &delivery.job_id) {
            Ok(Some(job)) => job,
            Ok(None) => continue,
            Err(error) => {
                eprintln!("teams meetings could not read delivery job: {error:#}");
                return;
            }
        };
        let subscription = store::subscription(&root, &job.subscription_id)
            .ok()
            .flatten();
        if subscription.as_ref().is_none_or(|subscription| {
            subscription.status != "active" || subscription.tenant_id != job.tenant_id
        }) {
            let _ = store::settle_delivery(
                &root,
                &job.job_id,
                "blocked",
                "delivery_blocked",
                "subscription_revoked",
                "Meeting subscription is revoked or no longer authorized",
            );
            continue;
        }
        if policy.target != delivery.target {
            let _ = store::settle_delivery(
                &root,
                &job.job_id,
                "blocked",
                "delivery_blocked",
                "target_changed",
                "Meeting delivery target changed or was removed",
            );
            continue;
        }
        let summary = match job.summary.clone() {
            Some(summary) => summary,
            None => continue,
        };
        if !matches!(
            store::mark_delivery_sending(&root, &delivery.delivery_id),
            Ok(true)
        ) {
            continue;
        }
        let input = MeetingDeliveryInput {
            profile_root: root.clone(),
            settings: settings.clone(),
            job_id: job.job_id.clone(),
            tenant_id: job.tenant_id.clone(),
            target: delivery.target.clone(),
            summary,
        };
        let result = tokio::select! {
            _ = shared.shutdown.cancelled() => return,
            result = (plugin.deliver)(input) => result,
        };
        match result {
            Ok(MeetingDeliveryOutcome::Confirmed { message_id }) => {
                if let Err(error) = store::confirm_delivery(&root, &job.job_id, &message_id) {
                    eprintln!("teams meetings could not record confirmed delivery: {error:#}");
                }
            }
            Ok(MeetingDeliveryOutcome::DefiniteFailure { message }) => {
                let _ = store::settle_delivery(
                    &root,
                    &job.job_id,
                    "failed",
                    "delivery_failed",
                    "delivery_failed",
                    &message,
                );
            }
            Ok(MeetingDeliveryOutcome::Unknown { message }) => {
                let _ = store::settle_delivery(
                    &root,
                    &job.job_id,
                    "unknown",
                    "delivery_unknown",
                    "delivery_unknown",
                    &message,
                );
            }
            Err(failure) => match failure.kind {
                MeetingFailureKind::Retryable => {
                    let _ = store::settle_delivery(
                        &root,
                        &job.job_id,
                        "unknown",
                        "delivery_unknown",
                        "delivery_unknown",
                        &failure.message,
                    );
                }
                _ => {
                    let _ = store::settle_delivery(
                        &root,
                        &job.job_id,
                        "failed",
                        "delivery_failed",
                        "delivery_failed",
                        &failure.message,
                    );
                }
            },
        }
    }
}

fn handle_failure(root: &Path, job: &store::JobRecord, failure: MeetingFailure) {
    match failure.kind {
        MeetingFailureKind::ArtifactsUnavailable => {
            let _ = store::fail_job(root, &job.job_id, "artifacts_unavailable", &failure.message);
        }
        MeetingFailureKind::PermissionDenied => {
            let _ = store::fail_job(root, &job.job_id, "permission_denied", &failure.message);
        }
        MeetingFailureKind::Invalid => {
            let _ = store::fail_job(root, &job.job_id, "invalid", &failure.message);
        }
        MeetingFailureKind::Retryable => {
            if job.attempts + 1 >= MAX_ATTEMPTS {
                let _ = store::fail_job(root, &job.job_id, "retryable", &failure.message);
            } else {
                let _ = store::schedule_retry(root, &job.job_id, &failure.message);
            }
        }
    }
}
