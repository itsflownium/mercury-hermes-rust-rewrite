//! Versioned, additive wire types shared with the native gateway.
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const VERSION: u32 = 1;
pub const CAPABILITIES: &str = "gateway.capabilities";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct Health {
    pub state: String,
    pub status: String,
    pub accepting_work: bool,
    pub implementation: String,
    pub version: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct Capabilities {
    pub per_session_exclusive_submit: bool,
    pub client_mcp: bool,
    pub hosted_room_execution: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sandbox: Option<Value>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Request<P = Value> {
    pub jsonrpc: String,
    pub id: Value,
    pub method: String,
    pub params: P,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RpcError {
    pub code: i64,
    pub message: String,
    pub data: Value,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Reason {
    InvalidParams,
    Unauthorized,
    SessionBusy,
    RateLimited,
    PolicyDenied,
    UnsupportedControl,
    NotFound,
    InternalError,
    RequestConflict,
    #[serde(other)]
    Other,
}

impl Reason {
    pub fn parse(reason: &str) -> Self {
        serde_json::from_value(Value::String(reason.into())).unwrap_or(Self::Other)
    }

    /// Only advertise automatic retries for explicit pre-admission refusals.
    pub fn retryable(&self) -> bool {
        matches!(self, Self::SessionBusy | Self::RateLimited)
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct Problem {
    #[serde(rename = "type")]
    pub kind: String,
    pub title: String,
    pub status: u16,
    pub code: String,
    pub retryable: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retry_after_ms: Option<u64>,
}

pub fn guidance(mut data: Value) -> Value {
    if let Some(fields) = data.as_object_mut() {
        let reason = fields.get("reason").and_then(Value::as_str).unwrap_or("");
        let retryable = Reason::parse(reason).retryable();
        fields.entry("retryable").or_insert(Value::Bool(retryable));
    }
    data
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn unknown_outcomes_never_gain_automatic_replay() {
        for (reason, retry) in [
            ("rate_limited", true),
            ("session_busy", true),
            ("unknown", false),
            ("new_code", false),
            ("internal_error", false),
        ] {
            let data = guidance(json!({"reason":reason}));
            assert_eq!(data["reason"], reason);
            assert_eq!(data["retryable"], retry);
        }
        assert_eq!(
            guidance(json!({"reason":"session_busy","retryable":false}))["retryable"],
            false
        );
    }

    #[test]
    fn old_clients_can_exchange_capabilities() {
        let old = json!({"per_session_exclusive_submit":true,"client_mcp":false,"hosted_room_execution":false});
        let view: Capabilities = serde_json::from_value(old.clone()).unwrap();
        assert_eq!(serde_json::to_value(view).unwrap(), old);
    }

    fn schema<T: schemars::JsonSchema>() -> Value {
        let mut obj = serde_json::to_value(schemars::schema_for!(T)).unwrap();
        obj.as_object_mut().unwrap().remove("$schema");
        obj
    }

    #[test]
    fn published_contracts_match_rust() {
        let info = json!({"title":"Mercury native gateway","version":"1.0.0"});
        let health = json!({"description":"Gateway readiness","content":{"application/json":{"schema":schema::<Health>()}}});
        let http = json!({"openapi":"3.1.0","info":info,"paths":{"/health":{"get":{"responses":{"200":health,"503":health}}}},
            "components":{"schemas":{"Problem":schema::<Problem>()}}});
        let rpc = json!({"openrpc":"1.3.2","info":info,"methods":[{"name":CAPABILITIES,"params":[],"result":{"name":"capabilities","schema":schema::<Capabilities>()}}]});
        for (name, doc) in [("openapi", http), ("openrpc", rpc)] {
            let path =
                std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("{name}-v1.json"));
            let bytes = serde_json::to_string_pretty(&doc).unwrap() + "\n";
            if std::env::var_os("MERCURY_REGENERATE_SPECS").is_some() {
                std::fs::write(&path, &bytes).unwrap();
            }
            let actual: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
            assert_eq!(actual, doc, "review the changed {name} schema");
        }
    }
}
