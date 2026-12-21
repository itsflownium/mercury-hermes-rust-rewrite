//! Identifier, timestamp and lock helpers shared by gateway transports and stores.
use std::sync::Mutex as StdMutex;
use uuid::Uuid;

pub(super) fn new_id() -> String {
    Uuid::new_v4().simple().to_string()
}

pub(super) fn lock<T>(mutex: &StdMutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|p| p.into_inner())
}

pub(super) fn now() -> f64 {
    chrono::Utc::now().timestamp_millis() as f64 / 1000.0
}

pub(super) fn epoch_time(value: &str) -> f64 {
    chrono::DateTime::parse_from_rfc3339(value)
        .map(|v| v.timestamp_millis() as f64 / 1000.0)
        .unwrap_or(0.0)
}
