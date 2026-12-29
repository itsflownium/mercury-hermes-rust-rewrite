use crate::stock_plugins::{MeetingNotification, MeetingProcessOutcome, MeetingTarget};
use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};

const TABLES: &str = "
CREATE TABLE IF NOT EXISTS meeting_settings (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    settings TEXT NOT NULL,
    updated_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS meeting_subscriptions (
    subscription_id TEXT PRIMARY KEY NOT NULL,
    tenant_id TEXT NOT NULL,
    resource TEXT NOT NULL,
    status TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS meeting_notifications (
    dedupe_key TEXT PRIMARY KEY NOT NULL,
    tenant_id TEXT NOT NULL,
    subscription_id TEXT NOT NULL,
    notification_id TEXT NOT NULL,
    job_id TEXT NOT NULL,
    received_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS meeting_jobs (
    job_id TEXT PRIMARY KEY NOT NULL,
    tenant_id TEXT NOT NULL,
    subscription_id TEXT NOT NULL,
    notification_id TEXT NOT NULL,
    dedupe_key TEXT NOT NULL UNIQUE,
    status TEXT NOT NULL,
    source_event_type TEXT NOT NULL,
    meeting_id TEXT,
    organizer_user_id TEXT,
    join_web_url TEXT,
    artifact_strategy TEXT,
    artifact_id TEXT,
    transcript TEXT,
    summary TEXT,
    error_kind TEXT,
    error_message TEXT,
    attempts INTEGER NOT NULL DEFAULT 0,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    notification TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS meeting_deliveries (
    delivery_id TEXT PRIMARY KEY NOT NULL,
    job_id TEXT NOT NULL UNIQUE,
    tenant_id TEXT NOT NULL,
    mode TEXT NOT NULL,
    conversation TEXT NOT NULL,
    target TEXT NOT NULL,
    state TEXT NOT NULL,
    attempt INTEGER NOT NULL DEFAULT 0,
    provider_message_id TEXT,
    error TEXT,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);
";

pub(super) fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis().min(i64::MAX as u128) as i64)
        .unwrap_or_default()
}

pub(super) fn open(root: &Path) -> Result<Connection> {
    let db = mercury_engine::db::open(root)?;
    db.execute_batch(TABLES)?;
    Ok(db)
}

pub(super) fn load_settings(root: &Path) -> Result<Option<Value>> {
    let db = open(root)?;
    let sealed: Option<String> = db
        .query_row(
            "SELECT settings FROM meeting_settings WHERE id = 1",
            [],
            |row| row.get(0),
        )
        .optional()?;
    let Some(sealed) = sealed else {
        return Ok(None);
    };
    let text = mercury_engine::secret::unseal(&sealed)?;
    Ok(Some(serde_json::from_str(&text)?))
}

pub(super) fn save_settings(root: &Path, settings: &Value) -> Result<()> {
    let text = serde_json::to_string(settings)?;
    let sealed = mercury_engine::secret::seal(root, &text)?;
    let db = open(root)?;
    db.execute(
        "INSERT INTO meeting_settings (id, settings, updated_at) VALUES (1, ?1, ?2)
         ON CONFLICT(id) DO UPDATE SET settings = excluded.settings, updated_at = excluded.updated_at",
        params![sealed, now_ms()],
    )?;
    Ok(())
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct Subscription {
    pub subscription_id: String,
    pub tenant_id: String,
    pub resource: String,
    pub status: String,
}

pub(super) fn register_subscription(
    root: &Path,
    subscription_id: &str,
    tenant_id: &str,
    resource: &str,
) -> Result<()> {
    let db = open(root)?;
    let now = now_ms();
    db.execute(
        "INSERT INTO meeting_subscriptions
            (subscription_id, tenant_id, resource, status, created_at, updated_at)
         VALUES (?1, ?2, ?3, 'active', ?4, ?4)
         ON CONFLICT(subscription_id) DO UPDATE SET
            tenant_id = excluded.tenant_id,
            resource = excluded.resource,
            status = 'active',
            updated_at = excluded.updated_at",
        params![subscription_id, tenant_id, resource, now],
    )?;
    Ok(())
}

pub(super) fn revoke_subscription(root: &Path, subscription_id: &str) -> Result<bool> {
    let db = open(root)?;
    let changed = db.execute(
        "UPDATE meeting_subscriptions SET status = 'revoked', updated_at = ?2
         WHERE subscription_id = ?1",
        params![subscription_id, now_ms()],
    )?;
    Ok(changed > 0)
}

pub(super) fn subscription(root: &Path, subscription_id: &str) -> Result<Option<Subscription>> {
    let db = open(root)?;
    Ok(db
        .query_row(
            "SELECT subscription_id, tenant_id, resource, status
             FROM meeting_subscriptions WHERE subscription_id = ?1",
            [subscription_id],
            |row| {
                Ok(Subscription {
                    subscription_id: row.get(0)?,
                    tenant_id: row.get(1)?,
                    resource: row.get(2)?,
                    status: row.get(3)?,
                })
            },
        )
        .optional()?)
}

pub(super) fn subscriptions(root: &Path) -> Result<Vec<Subscription>> {
    let db = open(root)?;
    let mut statement = db.prepare(
        "SELECT subscription_id, tenant_id, resource, status
         FROM meeting_subscriptions ORDER BY subscription_id",
    )?;
    let rows = statement
        .query_map([], |row| {
            Ok(Subscription {
                subscription_id: row.get(0)?,
                tenant_id: row.get(1)?,
                resource: row.get(2)?,
                status: row.get(3)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

#[derive(Debug)]
pub(super) enum AdmissionError {
    Forbidden(&'static str),
    Internal(anyhow::Error),
}

impl From<rusqlite::Error> for AdmissionError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Internal(error.into())
    }
}

impl From<anyhow::Error> for AdmissionError {
    fn from(error: anyhow::Error) -> Self {
        Self::Internal(error)
    }
}

pub(super) struct Admitted {
    pub duplicate: bool,
}

fn job_id_for(dedupe_key: &str) -> String {
    let digest = ring::digest::digest(&ring::digest::SHA256, dedupe_key.as_bytes());
    let hex: String = digest
        .as_ref()
        .iter()
        .take(6)
        .map(|byte| format!("{byte:02x}"))
        .collect();
    format!("teams-job-{hex}")
}

pub(super) fn admit(
    root: &Path,
    authorized_tenant: &str,
    notifications: &[MeetingNotification],
) -> std::result::Result<Vec<Admitted>, AdmissionError> {
    if notifications.is_empty() {
        return Err(AdmissionError::Internal(anyhow::anyhow!(
            "No meeting notifications to admit"
        )));
    }
    let mut db = open(root)?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let mut admitted = Vec::with_capacity(notifications.len());
    let now = now_ms();
    for notification in notifications {
        if notification.tenant_id != authorized_tenant {
            return Err(AdmissionError::Forbidden(
                "notification tenant is not authorized",
            ));
        }
        let subscription: Option<(String, String)> = tx
            .query_row(
                "SELECT tenant_id, status FROM meeting_subscriptions WHERE subscription_id = ?1",
                [&notification.subscription_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        let Some((subscription_tenant, status)) = subscription else {
            return Err(AdmissionError::Forbidden("subscription is not authorized"));
        };
        if status != "active" {
            return Err(AdmissionError::Forbidden("subscription is revoked"));
        }
        if subscription_tenant != notification.tenant_id {
            return Err(AdmissionError::Forbidden("subscription tenant mismatch"));
        }
        let dedupe_key = format!(
            "{}:{}:{}",
            notification.tenant_id, notification.subscription_id, notification.notification_id
        );
        if tx
            .query_row(
                "SELECT 1 FROM meeting_notifications WHERE dedupe_key = ?1",
                [&dedupe_key],
                |row| row.get::<_, i64>(0),
            )
            .optional()?
            .is_some()
        {
            admitted.push(Admitted { duplicate: true });
            continue;
        }
        let job_id = job_id_for(&dedupe_key);
        tx.execute(
            "INSERT INTO meeting_notifications
                (dedupe_key, tenant_id, subscription_id, notification_id, job_id, received_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                dedupe_key,
                notification.tenant_id,
                notification.subscription_id,
                notification.notification_id,
                job_id,
                now
            ],
        )?;
        tx.execute(
            "INSERT INTO meeting_jobs
                (job_id, tenant_id, subscription_id, notification_id, dedupe_key, status,
                 source_event_type, created_at, updated_at, notification)
             VALUES (?1, ?2, ?3, ?4, ?5, 'received', ?6, ?7, ?7, ?8)",
            params![
                job_id,
                notification.tenant_id,
                notification.subscription_id,
                notification.notification_id,
                dedupe_key,
                notification.change_type,
                now,
                serde_json::to_string(notification)
                    .map_err(|error| AdmissionError::Internal(error.into()))?
            ],
        )?;
        admitted.push(Admitted { duplicate: false });
    }
    tx.commit()?;
    Ok(admitted)
}

#[derive(Clone, Debug)]
pub(super) struct JobRecord {
    pub job_id: String,
    pub tenant_id: String,
    pub subscription_id: String,
    pub notification_id: String,
    pub status: String,
    pub source_event_type: String,
    pub meeting_id: Option<String>,
    pub organizer_user_id: Option<String>,
    pub join_web_url: Option<String>,
    pub artifact_strategy: Option<String>,
    pub artifact_id: Option<String>,
    pub summary: Option<String>,
    pub error_kind: Option<String>,
    pub error_message: Option<String>,
    pub attempts: i64,
    pub created_at: i64,
    pub updated_at: i64,
    pub notification: Value,
}

fn job_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<JobRecord> {
    let notification: String = row.get(17)?;
    Ok(JobRecord {
        job_id: row.get(0)?,
        tenant_id: row.get(1)?,
        subscription_id: row.get(2)?,
        notification_id: row.get(3)?,
        status: row.get(4)?,
        source_event_type: row.get(5)?,
        meeting_id: row.get(6)?,
        organizer_user_id: row.get(7)?,
        join_web_url: row.get(8)?,
        artifact_strategy: row.get(9)?,
        artifact_id: row.get(10)?,
        summary: row.get(11)?,
        error_kind: row.get(12)?,
        error_message: row.get(13)?,
        attempts: row.get(14)?,
        created_at: row.get(15)?,
        updated_at: row.get(16)?,
        notification: serde_json::from_str(&notification).unwrap_or(Value::Null),
    })
}

const JOB_COLUMNS: &str = "job_id, tenant_id, subscription_id, notification_id, status,
    source_event_type, meeting_id, organizer_user_id, join_web_url, artifact_strategy,
    artifact_id, summary, error_kind, error_message, attempts, created_at,
    updated_at, notification";

pub(super) fn next_received_job(root: &Path) -> Result<Option<JobRecord>> {
    let db = open(root)?;
    Ok(db
        .query_row(
            &format!(
                "SELECT {JOB_COLUMNS} FROM meeting_jobs WHERE status = 'received'
                 ORDER BY created_at, job_id LIMIT 1"
            ),
            [],
            job_from_row,
        )
        .optional()?)
}

pub(super) fn job(root: &Path, job_id: &str) -> Result<Option<JobRecord>> {
    let db = open(root)?;
    Ok(db
        .query_row(
            &format!("SELECT {JOB_COLUMNS} FROM meeting_jobs WHERE job_id = ?1"),
            [job_id],
            job_from_row,
        )
        .optional()?)
}

pub(super) fn list_jobs(root: &Path, limit: usize) -> Result<Vec<JobRecord>> {
    let db = open(root)?;
    let mut statement = db.prepare(&format!(
        "SELECT {JOB_COLUMNS} FROM meeting_jobs ORDER BY created_at DESC, job_id LIMIT ?1"
    ))?;
    let rows = statement
        .query_map([limit.min(500) as i64], job_from_row)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

pub(super) fn mark_job_processing(root: &Path, job_id: &str) -> Result<bool> {
    let db = open(root)?;
    let changed = db.execute(
        "UPDATE meeting_jobs
         SET status = 'processing', attempts = attempts + 1, updated_at = ?2
         WHERE job_id = ?1 AND status = 'received'",
        params![job_id, now_ms()],
    )?;
    Ok(changed == 1)
}

pub(super) fn commit_summary(
    root: &Path,
    job_id: &str,
    outcome: &MeetingProcessOutcome,
    target: &MeetingTarget,
) -> Result<()> {
    ensure!(
        target.tenant_id == target.tenant_id.trim() && !target.tenant_id.is_empty(),
        "Invalid meeting target"
    );
    ensure!(
        !target.mode.trim().is_empty() && !target.conversation.trim().is_empty(),
        "Invalid meeting target"
    );
    let mut db = open(root)?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let (tenant_id, status): (String, String) = tx
        .query_row(
            "SELECT tenant_id, status FROM meeting_jobs WHERE job_id = ?1",
            [job_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?
        .context("Meeting job disappeared before summary commit")?;
    ensure!(status == "processing", "Meeting job is not processing");
    ensure!(
        target.tenant_id == tenant_id,
        "Meeting delivery target changed tenant"
    );
    let now = now_ms();
    tx.execute(
        "UPDATE meeting_jobs SET
            status = 'summary_committed',
            meeting_id = ?2,
            organizer_user_id = ?3,
            join_web_url = ?4,
            artifact_strategy = ?5,
            artifact_id = ?6,
            transcript = ?7,
            summary = ?8,
            error_kind = NULL,
            error_message = NULL,
            updated_at = ?9
         WHERE job_id = ?1",
        params![
            job_id,
            outcome.meeting_id,
            outcome.organizer_user_id,
            outcome.join_web_url,
            outcome.strategy,
            outcome.artifact_id,
            outcome.transcript,
            outcome.summary,
            now
        ],
    )?;
    tx.execute(
        "INSERT OR IGNORE INTO meeting_deliveries
            (delivery_id, job_id, tenant_id, mode, conversation, target, state, attempt,
             created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'pending', 0, ?7, ?7)",
        params![
            format!("delivery-{job_id}"),
            job_id,
            tenant_id,
            target.mode,
            target.conversation,
            serde_json::to_string(target)?,
            now
        ],
    )?;
    tx.commit()?;
    Ok(())
}

pub(super) fn fail_job(root: &Path, job_id: &str, kind: &str, message: &str) -> Result<()> {
    let db = open(root)?;
    db.execute(
        "UPDATE meeting_jobs SET status = 'failed', error_kind = ?2, error_message = ?3,
            updated_at = ?4
         WHERE job_id = ?1",
        params![job_id, kind, message, now_ms()],
    )?;
    Ok(())
}

pub(super) fn schedule_retry(root: &Path, job_id: &str, message: &str) -> Result<()> {
    let db = open(root)?;
    db.execute(
        "UPDATE meeting_jobs SET status = 'received', error_kind = 'retryable',
            error_message = ?2, updated_at = ?3
         WHERE job_id = ?1",
        params![job_id, message, now_ms()],
    )?;
    Ok(())
}

pub(super) fn reset_processing_jobs(root: &Path) -> Result<usize> {
    let db = open(root)?;
    Ok(db.execute(
        "UPDATE meeting_jobs SET status = 'received', updated_at = ?1
         WHERE status = 'processing'",
        [now_ms()],
    )?)
}

#[derive(Clone, Debug, Serialize)]
pub(super) struct DeliveryRecord {
    pub delivery_id: String,
    pub job_id: String,
    pub tenant_id: String,
    pub mode: String,
    pub conversation: String,
    pub target: MeetingTarget,
    pub state: String,
    pub attempt: i64,
    pub provider_message_id: Option<String>,
    pub error: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
}

fn delivery_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<DeliveryRecord> {
    let target: String = row.get(5)?;
    Ok(DeliveryRecord {
        delivery_id: row.get(0)?,
        job_id: row.get(1)?,
        tenant_id: row.get(2)?,
        mode: row.get(3)?,
        conversation: row.get(4)?,
        target: serde_json::from_str(&target).map_err(|error| {
            rusqlite::Error::FromSqlConversionFailure(
                5,
                rusqlite::types::Type::Text,
                Box::new(error),
            )
        })?,
        state: row.get(6)?,
        attempt: row.get(7)?,
        provider_message_id: row.get(8)?,
        error: row.get(9)?,
        created_at: row.get(10)?,
        updated_at: row.get(11)?,
    })
}

const DELIVERY_COLUMNS: &str = "delivery_id, job_id, tenant_id, mode, conversation, target,
    state, attempt, provider_message_id, error, created_at, updated_at";

pub(super) fn delivery_for_job(root: &Path, job_id: &str) -> Result<Option<DeliveryRecord>> {
    let db = open(root)?;
    Ok(db
        .query_row(
            &format!("SELECT {DELIVERY_COLUMNS} FROM meeting_deliveries WHERE job_id = ?1"),
            [job_id],
            delivery_from_row,
        )
        .optional()?)
}

pub(super) fn next_pending_delivery(root: &Path) -> Result<Option<DeliveryRecord>> {
    let db = open(root)?;
    Ok(db
        .query_row(
            &format!(
                "SELECT {DELIVERY_COLUMNS} FROM meeting_deliveries
                 WHERE state = 'pending' ORDER BY created_at, delivery_id LIMIT 1"
            ),
            [],
            delivery_from_row,
        )
        .optional()?)
}

pub(super) fn mark_delivery_sending(root: &Path, delivery_id: &str) -> Result<bool> {
    let db = open(root)?;
    let changed = db.execute(
        "UPDATE meeting_deliveries SET state = 'sending', attempt = attempt + 1, updated_at = ?2
         WHERE delivery_id = ?1 AND state = 'pending'",
        params![delivery_id, now_ms()],
    )?;
    Ok(changed == 1)
}

pub(super) fn confirm_delivery(root: &Path, job_id: &str, message_id: &str) -> Result<()> {
    let mut db = open(root)?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let now = now_ms();
    tx.execute(
        "UPDATE meeting_deliveries SET state = 'confirmed', provider_message_id = ?2, error = NULL,
            updated_at = ?3 WHERE job_id = ?1",
        params![job_id, message_id, now],
    )?;
    tx.execute(
        "UPDATE meeting_jobs SET status = 'delivered', error_kind = NULL, error_message = NULL,
            updated_at = ?2 WHERE job_id = ?1",
        params![job_id, now],
    )?;
    tx.commit()?;
    Ok(())
}

pub(super) fn settle_delivery(
    root: &Path,
    job_id: &str,
    state: &str,
    job_status: &str,
    error_kind: &str,
    message: &str,
) -> Result<()> {
    let mut db = open(root)?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let now = now_ms();
    tx.execute(
        "UPDATE meeting_deliveries SET state = ?2, error = ?3, updated_at = ?4 WHERE job_id = ?1",
        params![job_id, state, message, now],
    )?;
    tx.execute(
        "UPDATE meeting_jobs SET status = ?2, error_kind = ?3, error_message = ?4, updated_at = ?5
         WHERE job_id = ?1",
        params![job_id, job_status, error_kind, message, now],
    )?;
    tx.commit()?;
    Ok(())
}

pub(super) fn interrupt_sending_deliveries(root: &Path) -> Result<usize> {
    let mut db = open(root)?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let now = now_ms();
    let message = "delivery attempt was interrupted; outcome is unknown and needs reconciliation";
    let sending: Vec<String> = {
        let mut statement =
            tx.prepare("SELECT job_id FROM meeting_deliveries WHERE state = 'sending'")?;
        statement
            .query_map([], |row| row.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?
    };
    for job_id in &sending {
        tx.execute(
            "UPDATE meeting_deliveries SET state = 'unknown', error = ?2, updated_at = ?3
             WHERE job_id = ?1",
            params![job_id, message, now],
        )?;
        tx.execute(
            "UPDATE meeting_jobs SET status = 'delivery_unknown', error_kind = 'delivery_unknown',
                error_message = ?2, updated_at = ?3 WHERE job_id = ?1",
            params![job_id, message, now],
        )?;
    }
    tx.commit()?;
    Ok(sending.len())
}

pub(super) fn counts(root: &Path) -> Result<Value> {
    let db = open(root)?;
    let mut jobs = serde_json::Map::new();
    {
        let mut statement =
            db.prepare("SELECT status, COUNT(*) FROM meeting_jobs GROUP BY status")?;
        let rows = statement.query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
        })?;
        for row in rows {
            let (status, count) = row?;
            jobs.insert(status, serde_json::json!(count));
        }
    }
    let mut deliveries = serde_json::Map::new();
    {
        let mut statement =
            db.prepare("SELECT state, COUNT(*) FROM meeting_deliveries GROUP BY state")?;
        let rows = statement.query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
        })?;
        for row in rows {
            let (state, count) = row?;
            deliveries.insert(state, serde_json::json!(count));
        }
    }
    Ok(serde_json::json!({
        "jobs": jobs,
        "deliveries": deliveries,
    }))
}
