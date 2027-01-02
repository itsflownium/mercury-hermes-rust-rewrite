use serde_json::{Value, json};

#[derive(Debug)]
pub(super) struct RpcError {
    pub(super) code: i64,
    pub(super) message: String,
    pub(super) data: Value,
}
pub(super) type RpcResult = std::result::Result<Value, RpcError>;
impl RpcError {
    pub(super) fn new(code: i64, reason: &str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            data: json!({"reason":reason}),
        }
    }
    pub(super) fn invalid(message: impl Into<String>) -> Self {
        Self::new(-32602, "invalid_params", message)
    }
    pub(super) fn unsupported(message: impl Into<String>) -> Self {
        Self::new(4001, "unsupported_control", message)
    }
    pub(super) fn branch(error: anyhow::Error) -> Self {
        if error.is::<mercury_library::BranchBusy>() {
            Self::new(4001, "session_busy", error.to_string())
        } else {
            Self::internal(error)
        }
    }
    pub(super) fn internal(error: impl std::fmt::Display) -> Self {
        Self::new(-32603, "internal_error", error.to_string())
    }
    /// A reused request identity whose request changed. The fields are names
    /// only: a value may be a credential or a private path, and this text is
    /// both logged and framed to the client.
    pub(super) fn conflict(fields: &[String]) -> Self {
        Self {
            code: 4001,
            message: format!(
                "Creation request identity was reused with different options; changed: {}",
                fields.join(", ")
            ),
            data: json!({"reason":"request_conflict","fields":fields}),
        }
    }
    pub(super) fn value(self) -> Value {
        json!({"code":self.code,"message":self.message,"data":self.data})
    }
}
