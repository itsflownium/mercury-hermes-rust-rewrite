//! Which 401 refusals actually judged the credential.
//!
//! An auth edge can wrap its own upstream failure inside a 401 while the login is healthy:
//! `401: authentication failed (status=503): {"error":"Too many concurrent requests"}`. The
//! credential was never tested, so treating it as an auth refusal would redeem a single-use
//! refresh token for a failure the login never had.

use super::FailureKind;
use fancy_regex::Regex;
use serde_json::Value;
use std::sync::LazyLock;

/// Wording that still proves the credential itself was refused, even beside a wrapper.
const CREDENTIAL_VERDICT_WORDS: [&str; 6] = [
    "revoked",
    "invalid api key",
    "invalid_api_key",
    "invalid token",
    "expired",
    "deactivated",
];

/// A self-hosted proxy relaying its upstream TCP connect failure with a client-auth status.
const CONNECT_REFUSAL_PATTERNS: [&str; 10] = [
    "all connection attempts failed",
    "connection refused",
    "connectionrefused",
    "econnrefused",
    "connection aborted",
    "connection reset by peer",
    "no route to host",
    "network is unreachable",
    "network unreachable",
    "upstream connect error",
];

/// The structured code or type a gateway uses to put a throttle inside an auth status.
const THROTTLE_CODES: [&str; 3] = [
    "rate_limit_exceeded",
    "rate_limit_error",
    "usage_limit_reached",
];

static WRAPPED_STATUS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"\b(?:authentication failed|failed to authenticate)\s*\(\s*",
        r"(?:http\s+)?(?:status\s*[:=]\s*)?(429|5\d\d)\s*\)",
    ))
    .expect("wrapped auth status")
});

static CONNECT_TO_UPSTREAM: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"\b(?:cannot|can't|could not|couldn't|unable to|failed to) connect to (?:the )?",
        r"(?:upstream|backend|host|server|origin|endpoint|deployment)\b",
    ))
    .expect("connect-to-upstream wording")
});

fn connect_flavored_refusal(message: &str) -> bool {
    CONNECT_REFUSAL_PATTERNS
        .iter()
        .any(|pattern| message.contains(pattern))
        || CONNECT_TO_UPSTREAM.is_match(message).unwrap_or(false)
}

/// Classify a 401 the way the auth edge meant it: an upstream throttle or outage never judged
/// the credential, while revoked or invalid-key wording keeps the authentication verdict.
pub(super) fn classify_401(
    value: &Value,
    message: &str,
    has_code: impl Fn(&[&str]) -> bool,
) -> FailureKind {
    use FailureKind::{Authentication, RateLimit, Transient};
    let normalized = message.to_ascii_lowercase();
    if connect_flavored_refusal(&normalized) {
        return Transient;
    }
    if CREDENTIAL_VERDICT_WORDS
        .iter()
        .any(|word| normalized.contains(word))
    {
        return Authentication;
    }
    if let Ok(Some(wrapped)) = WRAPPED_STATUS.captures(&normalized) {
        return if wrapped
            .get(1)
            .is_some_and(|status| status.as_str() == "429")
        {
            RateLimit
        } else {
            Transient
        };
    }
    if normalized.contains("too many concurrent requests") {
        return Transient;
    }
    // The structured code/type is the proof; message wording alone never turns a key refusal
    // into a throttle (a key without a rate-limit tier still names one).
    if has_code(&THROTTLE_CODES) && !value_has_credential_code(value) {
        return RateLimit;
    }
    Authentication
}

/// Whether the body's own code/type names a rejected credential beside a throttle code.
fn value_has_credential_code(value: &Value) -> bool {
    ["code", "type"]
        .iter()
        .flat_map(|field| {
            [
                value.get(*field),
                value.get("error").and_then(|error| error.get(*field)),
            ]
        })
        .flatten()
        .filter_map(Value::as_str)
        .any(|code| {
            code.eq_ignore_ascii_case("invalid_api_key")
                || code.eq_ignore_ascii_case("invalid_token")
                || code.eq_ignore_ascii_case("expired_token")
                || code.eq_ignore_ascii_case("token_expired")
                || code.eq_ignore_ascii_case("token_revoked")
        })
}

#[cfg(test)]
mod tests {
    use crate::provider::{FailureKind, classify_failure};
    use reqwest::StatusCode;
    use serde_json::json;

    fn kind(message: &str) -> FailureKind {
        classify_failure(Some(StatusCode::UNAUTHORIZED), &json!({}), message, true)
    }

    #[test]
    fn a_401_relaying_an_upstream_throttle_or_outage_never_judges_the_credential() {
        for (message, expected) in [
            (
                "401: authentication failed (status=503): {\"error\":\"Too many concurrent requests\"}",
                FailureKind::Transient,
            ),
            (
                "401: authentication failed (status=529): Overloaded",
                FailureKind::Transient,
            ),
            (
                "authentication failed (status=429): {\"error\":\"Too many requests\"}",
                FailureKind::RateLimit,
            ),
            (
                "401: Failed to authenticate (status: 504): Gateway Timeout",
                FailureKind::Transient,
            ),
            (
                "Authentication Failed (STATUS=500): bad gateway",
                FailureKind::Transient,
            ),
            ("authentication failed (status=502)", FailureKind::Transient),
            (
                "authentication failed (status=503): upstream connect error or disconnect/reset before headers",
                FailureKind::Transient,
            ),
            ("401: Too many concurrent requests", FailureKind::Transient),
            (
                "Authentication Error, All connection attempts failed",
                FailureKind::Transient,
            ),
            (
                "Cannot connect to host api.example:443",
                FailureKind::Transient,
            ),
        ] {
            assert_eq!(kind(message), expected, "{message}");
        }
    }

    #[test]
    fn a_401_with_credential_wording_or_a_throttle_code_stays_classified_by_its_proof() {
        for message in [
            "Unauthorized",
            "Incorrect API key provided",
            "authentication failed (status=401)",
            "authentication failed (status=503): invalid token revoked",
            "This key has no rate limit tier; access denied",
            "unable to connect with the supplied credentials",
        ] {
            assert_eq!(kind(message), FailureKind::Authentication, "{message}");
        }
        for (body, expected) in [
            (
                json!({"error":{"message":"slow down","code":"rate_limit_exceeded"}}),
                FailureKind::RateLimit,
            ),
            (
                json!({"error":{"message":"slow down","type":"rate_limit_error"}}),
                FailureKind::RateLimit,
            ),
            (
                json!({"error":{"message":"Your account has reached its usage limit. Please try again later.","code":"usage_limit_reached"}}),
                FailureKind::RateLimit,
            ),
            (
                json!({"error":{"message":"Incorrect API key provided","code":"invalid_api_key","type":"rate_limit_error"}}),
                FailureKind::Authentication,
            ),
            (
                json!({"error":{"message":"This key has no rate limit tier; access denied","code":"access_denied"}}),
                FailureKind::Authentication,
            ),
        ] {
            let message = body["error"]["message"].as_str().unwrap();
            assert_eq!(
                classify_failure(Some(StatusCode::UNAUTHORIZED), &body, message, true),
                expected,
                "{body}",
            );
        }
    }

    /// The messages stay neutral so only the structured code can prove the rejection.
    #[test]
    fn every_credential_code_outranks_a_throttle_code_beside_it() {
        for code in ["invalid_api_key", "invalid_token", "expired_token", "token_expired", "token_revoked"] {
            for (credential_field, throttle_field) in [("code", "type"), ("type", "code")] {
                let fields = json!({credential_field: code, throttle_field: "rate_limit_error"});
                for body in [fields.clone(), json!({"error": fields})] {
                    assert_eq!(
                        classify_failure(Some(StatusCode::UNAUTHORIZED), &body, "slow down", true),
                        FailureKind::Authentication,
                        "{body}",
                    );
                }
            }
        }
    }
}
