//! Codex plan quota and rate-limit state shown separately from context usage.
use super::Config;
use crate::i18n::tr;
use mercury_engine::models::{CodexQuota, CodexQuotaWindow};
use mercury_engine::{ProviderKind, accounts};

/// Account/route scope a `CodexQuotaState` tracks: `base_url\naccount_id` on a
/// direct Codex route, `None` on any other provider or endpoint.
pub(crate) fn selection_key(config: &Config) -> Option<String> {
    (config.kind == ProviderKind::Auto
        && accounts::for_base_url(&config.base_url).is_some_and(|provider| provider.id == "openai-codex"))
    .then(|| format!("{}\n{}", config.base_url.trim_end_matches('/'), account_id(&config.api_key)))
}

/// The stable workspace id inside the OAuth JWT; falls back to the token so an
/// unexpected token shape still scopes the readings to one account.
fn account_id(token: &str) -> String {
    use base64::Engine;
    token
        .split('.')
        .nth(1)
        .and_then(|payload| base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(payload.trim_end_matches('=')).ok())
        .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
        .and_then(|claims| claims["https://api.openai.com/auth"]["chatgpt_account_id"].as_str().map(str::to_owned))
        .filter(|id| !id.is_empty())
        .unwrap_or_else(|| token.to_owned())
}

/// The pure display summary the status view renders for a Codex account.
#[derive(Debug, Default, PartialEq)]
pub struct CodexQuotaSummary {
    /// Plan allowance line; `"unavailable"` when no reading exists — a failed
    /// check never implies zero remaining quota.
    pub allowance_text: String,
    /// Distinct warning while a rate limit is active for this account.
    pub rate_limit_text: Option<String>,
    /// Read-only recovery guidance; nothing here initiates a purchase or
    /// provider change.
    pub recovery_hint: Option<String>,
    /// Note that the last quota check failed transiently.
    pub transient_note: Option<String>,
}

/// Quota and rate-limit readings for the currently selected Codex account.
#[derive(Default)]
pub(crate) struct CodexQuotaState {
    selection_key: Option<String>,
    reading: Option<CodexQuota>,
    /// Timestamp of the active rate-limit warning for the selected account.
    rate_limited_at_ms: Option<i64>,
    transient_error: Option<String>,
}

impl CodexQuotaState {
    /// Follow a new account/route selection; a change drops every stale reading.
    pub fn select(&mut self, key: Option<String>) {
        if self.selection_key == key {
            return;
        }
        self.selection_key = key;
        self.reading = None;
        self.rate_limited_at_ms = None;
        self.transient_error = None;
    }

    /// A turn reported a live rate limit for `key`; stale keys are ignored and
    /// the newest warning wins.
    #[cfg_attr(not(test), allow(dead_code))] // Driven by the quota fetch wiring.
    pub fn record_rate_limit(&mut self, key: &str, at_ms: i64) {
        if self.selection_key.as_deref() != Some(key) {
            return;
        }
        self.rate_limited_at_ms = Some(self.rate_limited_at_ms.map_or(at_ms, |prev| prev.max(at_ms)));
    }

    /// Fold a `wham/usage` reply into the state for `key`.
    #[cfg_attr(not(test), allow(dead_code))] // Driven by the quota fetch wiring.
    pub fn apply(&mut self, key: &str, result: Result<CodexQuota, String>) {
        if self.selection_key.as_deref() != Some(key) {
            return;
        }
        match result {
            Err(error) => {
                // A transient failure is not a zero-quota reading: keep any
                // known allowance and only note the failed check.
                self.transient_error = Some(error);
            }
            Ok(quota) if quota.is_rate_limited() => {
                self.rate_limited_at_ms = Some(
                    self.rate_limited_at_ms.map_or(quota.observed_at_ms, |prev| prev.max(quota.observed_at_ms)),
                );
                self.reading = Some(quota);
                self.transient_error = None;
            }
            Ok(quota)
                if self
                    .rate_limited_at_ms
                    .is_some_and(|limited_at| quota.observed_at_ms < limited_at) =>
            {
                // An older success sampled before the limit cannot clear the
                // current warning; keep the reading as well.
            }
            Ok(quota) => {
                self.reading = Some(quota);
                self.rate_limited_at_ms = None;
                self.transient_error = None;
            }
        }
    }

    /// The tightest allowance window across the current reading.
    fn tightest_window(&self) -> Option<&CodexQuotaWindow> {
        let reading = self.reading.as_ref()?;
        [reading.primary.as_ref(), reading.secondary.as_ref()]
            .into_iter()
            .flatten()
            .min_by(|a, b| a.remaining_percent().total_cmp(&b.remaining_percent()))
    }

    /// Structured summary separating allowance, rate limit and recovery.
    pub fn summary(&self) -> CodexQuotaSummary {
        let window = self.tightest_window();
        let allowance_text = match window {
            Some(window) if window.exhausted() => tr("Plan quota exhausted").to_owned(),
            Some(window) => crate::tr_format!(
                "Plan quota: {remaining}% left", "方案配额：剩余 {remaining}%", "方案配額：剩餘 {remaining}%",
                remaining = format!("{:.0}", window.remaining_percent())
            ),
            None => tr("Plan quota unavailable").to_owned(),
        };
        let rate_limit_text = self.rate_limited_at_ms.map(|_| tr("Rate limit active").to_owned());
        let recovery_hint = (self.rate_limited_at_ms.is_some() || window.is_some_and(CodexQuotaWindow::exhausted))
            .then(|| tr("Switch saved account or wait for reset").to_owned());
        let transient_note = self
            .transient_error
            .as_deref()
            .map(|error| crate::tr_format!("Quota check failed: {error}", "配额检查失败：{error}", "配額檢查失敗：{error}"));
        CodexQuotaSummary { allowance_text, rate_limit_text, recovery_hint, transient_note }
    }

    /// Display lines for the status view, in render order.
    pub fn lines(&self) -> Vec<String> {
        let summary = self.summary();
        [
            Some(summary.allowance_text),
            summary.rate_limit_text,
            summary.recovery_hint,
            summary.transient_note,
        ]
        .into_iter()
        .flatten()
        .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mercury_engine::models::CodexQuota;
    use mercury_engine::{Config, ProviderKind};
    use serde_json::json;

    const CODEX: &str = "https://chatgpt.com/backend-api/codex";

    fn codex_token(account: &str) -> String {
        use base64::Engine;
        let claims = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .encode(format!(r#"{{"https://api.openai.com/auth":{{"chatgpt_account_id":"{account}"}}}}"#));
        format!("header.{claims}.sig")
    }

    fn codex_config(account: &str) -> Config {
        Config {
            kind: ProviderKind::Auto,
            base_url: CODEX.into(),
            model: "gpt-5.5".into(),
            api_key: codex_token(account),
            commandcode_env_zdr: None,
            cliproxyapi: None,
        }
    }

    fn quota(used_percent: f64, observed_at_ms: i64) -> CodexQuota {
        CodexQuota::parse(
            &json!({
                "plan_type": "pro",
                "rate_limit": {
                    "allowed": true,
                    "limit_reached": false,
                    "primary_window": {"used_percent": used_percent},
                    "secondary_window": {"used_percent": 5.0}
                }
            }),
            observed_at_ms,
        )
        .unwrap()
    }

    fn key(account: &str) -> String {
        selection_key(&codex_config(account)).unwrap()
    }

    #[test]
    fn only_a_direct_codex_route_scopes_quota_readings() {
        let config = codex_config("acct_1");
        assert_eq!(selection_key(&config), Some(format!("{CODEX}\nacct_1")));
        for kind in [ProviderKind::CliProxyApi, ProviderKind::OpenCodeGo, ProviderKind::CommandCode] {
            let config = Config { kind, ..codex_config("acct_1") };
            assert!(selection_key(&config).is_none());
        }
        let custom = Config { base_url: "https://example.test/v1".into(), ..codex_config("acct_1") };
        assert!(selection_key(&custom).is_none());
    }

    #[test]
    fn allowance_rate_limit_and_missing_readings_stay_distinct() {
        let mut state = CodexQuotaState::default();
        state.select(Some(key("acct_1")));
        // No reading yet: the allowance is unavailable, not 0%.
        let summary = state.summary();
        assert_eq!(summary.allowance_text, "Plan quota unavailable");
        assert_eq!(summary.rate_limit_text, None);
        assert_eq!(summary.recovery_hint, None);
        // A transient check failure keeps that status; it is not a zero reading.
        state.apply(&key("acct_1"), Err("connection reset".into()));
        let summary = state.summary();
        assert_eq!(summary.allowance_text, "Plan quota unavailable");
        assert_eq!(summary.transient_note.as_deref(), Some("Quota check failed: connection reset"));
        // A fresh reading reports the allowance and clears the failure note.
        state.apply(&key("acct_1"), Ok(quota(28.0, 100)));
        let summary = state.summary();
        assert_eq!(summary.allowance_text, "Plan quota: 72% left");
        assert_eq!(summary.rate_limit_text, None);
        assert_eq!(summary.transient_note, None);
        // A later transient failure keeps the last allowance instead of zeroing it.
        state.apply(&key("acct_1"), Err("timeout".into()));
        let summary = state.summary();
        assert_eq!(summary.allowance_text, "Plan quota: 72% left");
        assert!(summary.transient_note.is_some());
        // A live rate limit is a separate signal from the allowance reading.
        state.record_rate_limit(&key("acct_1"), 200);
        let summary = state.summary();
        assert_eq!(summary.allowance_text, "Plan quota: 72% left");
        assert_eq!(summary.rate_limit_text.as_deref(), Some("Rate limit active"));
    }

    #[test]
    fn an_older_success_keeps_the_current_warning_and_stale_replies_drop() {
        let mut state = CodexQuotaState::default();
        state.select(Some(key("acct_1")));
        state.record_rate_limit(&key("acct_1"), 1_000);
        // A success sampled before the limit must not clear the warning.
        state.apply(&key("acct_1"), Ok(quota(10.0, 500)));
        assert_eq!(state.summary().rate_limit_text.as_deref(), Some("Rate limit active"));
        // A confirmed recovery observed after the limit clears it.
        state.apply(&key("acct_1"), Ok(quota(30.0, 1_100)));
        let summary = state.summary();
        assert_eq!(summary.rate_limit_text, None);
        assert_eq!(summary.allowance_text, "Plan quota: 70% left");
        // Replies for an old selection are ignored entirely.
        state.select(Some(key("acct_2")));
        state.apply(&key("acct_1"), Ok(quota(99.0, 2_000)));
        state.record_rate_limit(&key("acct_1"), 2_000);
        assert_eq!(state.summary().allowance_text, "Plan quota unavailable");
        assert_eq!(state.summary().rate_limit_text, None);
        // A newer warning timestamp wins over an older one.
        state.record_rate_limit(&key("acct_2"), 3_000);
        state.record_rate_limit(&key("acct_2"), 2_500);
        state.apply(&key("acct_2"), Ok(quota(10.0, 2_900)));
        assert_eq!(state.summary().rate_limit_text.as_deref(), Some("Rate limit active"));
        state.apply(&key("acct_2"), Ok(quota(10.0, 3_100)));
        assert_eq!(state.summary().rate_limit_text, None);
    }

    #[test]
    fn exhausted_allowance_and_recovery_reach_the_status_view() {
        crate::interaction_tests::isolated_ui_test(|| {
            let (mut app, _) = crate::Mercury::new();
            app.config = codex_config("acct_1");
            app.models.load_options(&app.config);
            let key = key("acct_1");
            // Exhausted allowance: exhausted line plus a read-only recovery hint.
            app.models.codex_quota.apply(&key, Ok(quota(100.0, 1_000)));
            let lines = app.models.codex_quota.lines();
            assert_eq!(lines, [
                "Plan quota exhausted",
                "Rate limit active",
                "Switch saved account or wait for reset",
            ]);
            assert!(!lines.iter().any(|line| line.contains("purchase") || line.contains("provider")));
            // Confirmed recovery: the warning and hint disappear, allowance returns.
            app.models.codex_quota.apply(&key, Ok(quota(40.0, 2_000)));
            assert_eq!(app.models.codex_quota.lines(), ["Plan quota: 60% left"]);
            // Switching the selection drops the readings wholesale.
            app.config = codex_config("acct_2");
            app.models.load_options(&app.config);
            assert_eq!(app.models.codex_quota.lines(), ["Plan quota unavailable"]);
        });
    }
}
