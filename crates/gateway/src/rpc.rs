//! Common JSON-RPC errors and parameter checks. These do not depend on a
//! running gateway, session, transport or profile.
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
        json!(mercury_protocol::RpcError {
            code: self.code,
            message: self.message,
            data: mercury_protocol::guidance(self.data)
        })
    }
}

pub(super) fn required_string<'a>(
    params: &'a Value,
    name: &str,
) -> std::result::Result<&'a str, RpcError> {
    params[name]
        .as_str()
        .ok_or_else(|| RpcError::invalid(format!("{name} must be a string")))
}
pub(super) fn optional_string<'a>(
    params: &'a Value,
    name: &str,
) -> std::result::Result<Option<&'a str>, RpcError> {
    if params[name].is_null() {
        Ok(None)
    } else {
        required_string(params, name).map(Some)
    }
}
pub(super) fn reject_options(params: &Value, names: &[&str]) -> std::result::Result<(), RpcError> {
    for name in names {
        if let Some(value) = params.get(name)
            && !value.is_null()
            && value != &json!(false)
            && value != &json!([])
            && value != &json!("")
        {
            return Err(RpcError::unsupported(format!(
                "Explicit option {name} is not implemented by the Rust gateway"
            )));
        }
    }
    Ok(())
}
