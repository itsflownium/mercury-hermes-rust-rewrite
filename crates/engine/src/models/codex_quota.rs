//! Codex plan allowance and rate-limit readings from the `wham/usage` reply.
//!
//! A `CodexQuota` is a point-in-time sample: plan allowance windows, whether
//! the provider reports the request limit reached, and when the sample was
//! observed. It deliberately keeps a missing reading `None` rather than
//! treating it as zero remaining quota.
use anyhow::{Context, Result};
use serde_json::Value;

/// One usage window of the Codex plan allowance.
#[derive(Debug, Clone, PartialEq)]
pub struct CodexQuotaWindow {
    /// Share of the window's allowance already consumed.
    pub used_percent: f64,
    /// Window length in seconds, when the provider reports it.
    pub window_seconds: Option<u64>,
    /// Seconds until the window resets, when the provider reports it.
    pub reset_after_seconds: Option<u64>,
    /// Unix timestamp of the reset, when the provider reports it.
    pub reset_at: Option<i64>,
}

impl CodexQuotaWindow {
    /// Remaining share of the window, clamped to `0..=100`.
    pub fn remaining_percent(&self) -> f64 {
        (100.0 - self.used_percent).clamp(0.0, 100.0)
    }

    /// True when the window reports no allowance left.
    pub fn exhausted(&self) -> bool {
        self.used_percent >= 100.0
    }
}

/// A `wham/usage` sample for one Codex account.
#[derive(Debug, Clone, PartialEq)]
pub struct CodexQuota {
    /// Plan name, when reported.
    pub plan_type: Option<String>,
    /// Whether requests are currently allowed, when reported.
    pub allowed: Option<bool>,
    /// Whether the provider says the rate limit is reached.
    pub limit_reached: bool,
    /// Primary (shorter) allowance window.
    pub primary: Option<CodexQuotaWindow>,
    /// Secondary (longer) allowance window.
    pub secondary: Option<CodexQuotaWindow>,
    /// When this sample was observed, in epoch milliseconds.
    pub observed_at_ms: i64,
}

fn window(value: &Value) -> Option<CodexQuotaWindow> {
    let used_percent = value.get("used_percent")?.as_f64()?;
    Some(CodexQuotaWindow {
        used_percent,
        window_seconds: value
            .get("limit_window_seconds")
            .or_else(|| value.get("window_seconds"))
            .and_then(Value::as_u64),
        reset_after_seconds: value.get("reset_after_seconds").and_then(Value::as_u64),
        reset_at: value.get("reset_at").and_then(Value::as_i64),
    })
}

impl CodexQuota {
    /// Parse a `wham/usage` reply body into a quota sample stamped `observed_at_ms`.
    pub fn parse(value: &Value, observed_at_ms: i64) -> Result<Self> {
        let rate_limit = value.get("rate_limit").context("wham/usage lacks rate_limit")?;
        Ok(Self {
            plan_type: value.get("plan_type").and_then(Value::as_str).map(str::to_owned),
            allowed: rate_limit.get("allowed").and_then(Value::as_bool),
            limit_reached: rate_limit
                .get("limit_reached")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            primary: rate_limit.get("primary_window").and_then(window),
            secondary: rate_limit.get("secondary_window").and_then(window),
            observed_at_ms,
        })
    }

    /// True when the sample says the account is currently rate limited.
    pub fn is_rate_limited(&self) -> bool {
        self.limit_reached
            || self.allowed == Some(false)
            || self.primary.as_ref().is_some_and(CodexQuotaWindow::exhausted)
            || self.secondary.as_ref().is_some_and(CodexQuotaWindow::exhausted)
    }

    /// True when the sample carries at least one allowance window.
    pub fn has_allowance_reading(&self) -> bool {
        self.primary.is_some() || self.secondary.is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn usage() -> Value {
        json!({
            "plan_type": "pro",
            "rate_limit": {
                "allowed": true,
                "limit_reached": false,
                "primary_window": {
                    "used_percent": 28.5,
                    "limit_window_seconds": 18000,
                    "reset_after_seconds": 4200,
                    "reset_at": 1_750_000_000
                },
                "secondary_window": {
                    "used_percent": 10.0,
                    "limit_window_seconds": 604800,
                    "reset_after_seconds": 500_000,
                    "reset_at": 1_751_000_000
                }
            }
        })
    }

    #[test]
    fn a_usage_reply_parses_windows_plan_and_flags() {
        let quota = CodexQuota::parse(&usage(), 1_700_000).unwrap();
        assert_eq!(quota.plan_type.as_deref(), Some("pro"));
        assert_eq!(quota.allowed, Some(true));
        assert!(!quota.limit_reached);
        assert!(!quota.is_rate_limited());
        assert!(quota.has_allowance_reading());
        let primary = quota.primary.as_ref().unwrap();
        assert_eq!(primary.used_percent, 28.5);
        assert_eq!(primary.window_seconds, Some(18000));
        assert_eq!(primary.reset_after_seconds, Some(4200));
        assert_eq!(primary.reset_at, Some(1_750_000_000));
        assert_eq!(primary.remaining_percent(), 71.5);
    }

    #[test]
    fn missing_windows_stay_missing_and_are_not_rate_limited() {
        let quota = CodexQuota::parse(&json!({"rate_limit": {"allowed": true}}), 1).unwrap();
        assert!(quota.primary.is_none() && quota.secondary.is_none());
        assert!(!quota.has_allowance_reading());
        assert!(!quota.is_rate_limited());
        assert!(CodexQuota::parse(&json!({}), 1).is_err());
    }

    #[test]
    fn an_exhausted_window_or_limit_flags_count_as_rate_limited() {
        let mut body = usage();
        body["rate_limit"]["limit_reached"] = json!(true);
        assert!(CodexQuota::parse(&body, 1).unwrap().is_rate_limited());
        body["rate_limit"]["limit_reached"] = json!(false);
        body["rate_limit"]["allowed"] = json!(false);
        assert!(CodexQuota::parse(&body, 1).unwrap().is_rate_limited());
        let mut body = usage();
        body["rate_limit"]["secondary_window"]["used_percent"] = json!(100.0);
        assert!(CodexQuota::parse(&body, 1).unwrap().is_rate_limited());
    }

    #[test]
    fn remaining_percent_is_clamped() {
        let window = CodexQuotaWindow {
            used_percent: 130.0,
            window_seconds: None,
            reset_after_seconds: None,
            reset_at: None,
        };
        assert_eq!(window.remaining_percent(), 0.0);
        assert!(window.exhausted());
        let window = CodexQuotaWindow { used_percent: -5.0, ..window };
        assert_eq!(window.remaining_percent(), 100.0);
        assert!(!window.exhausted());
    }
}
