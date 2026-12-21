//! Read and write individual configuration keys.
use super::*;

pub(super) async fn get(gateway: &Arc<Shared>, params: &Value, peer: &Peer) -> RpcResult {
    let library = gateway.library.clone();
    let key = config_key(params)?;
    let member = peer.member.is_some();
    if key == "model" {
        if member {
            return Err(RpcError::new(
                4403,
                "permission_denied",
                "This needs the private profile client",
            ));
        }
        return Ok(json!({"key":key,"value":gateway.provider().model}));
    }
    let root = library.root().to_owned();
    let settings = blocking(move || ProfileSettings::load(&root)).await?;
    let mut value = serde_json::to_value(settings).map_err(RpcError::internal)?;
    if key == "full" {
        if member {
            value = Value::Object(
                value
                    .as_object()
                    .into_iter()
                    .flatten()
                    .filter(|(name, _)| MEMBER_CONFIG_KEYS.contains(&name.as_str()))
                    .map(|(name, field)| (name.clone(), field.clone()))
                    .collect(),
            );
        }
        return Ok(json!({"key":key,"value":value.clone(),"config":value}));
    }
    let top = key.split('.').next().unwrap_or_default();
    if member && !MEMBER_CONFIG_KEYS.contains(&top) {
        return Err(RpcError::new(
            4403,
            "permission_denied",
            "This needs the private profile client",
        ));
    }
    let resolved = match config_value(&value, &key).cloned() {
        // Supported but unset fields are omitted from the serialized
        // settings; their value is null, not an unknown key.
        Some(value) => value,
        None if !key.contains('.')
            && matches!(key.as_str(), "fallback_providers" | "provider_routing") =>
        {
            Value::Null
        }
        None => return Err(RpcError::invalid(format!("Unknown config key {key}"))),
    };
    Ok(json!({"key":key,"value":resolved}))
}

pub(super) async fn set(library: Library, params: &Value) -> RpcResult {
    let key = config_key(params)?;
    if key == "model" || key == "full" {
        return Err(RpcError::invalid(format!(
            "{key} cannot be set as a profile setting"
        )));
    }
    let value = params
        .get("value")
        .cloned()
        .ok_or_else(|| RpcError::invalid("value is required"))?;
    // Edit inside the settings lock against freshly loaded values:
    // writing back a stale whole-map copy would drop sibling keys
    // another client saved in the meantime.
    let cleared = value.is_null();
    let key_for_update = key.clone();
    let updated = tokio::task::spawn_blocking(move || {
        ProfileSettings::update_dotted(&library, &key_for_update, value)
    })
    .await
    .map_err(|_| RpcError::internal("Config update failed"))?
    .map_err(|error| RpcError::invalid(error.to_string()))?;
    let serialized = serde_json::to_value(updated).map_err(RpcError::internal)?;
    let resolved = match config_value(&serialized, &key).cloned() {
        Some(value) => value,
        // Clearing a supported field saves while omitting it from
        // the serialized settings (top-level fallbacks and nested
        // skip-serialized leaves alike); update_dotted has already
        // proven support, so acknowledge the clear with null.
        None if cleared => Value::Null,
        None => return Err(RpcError::internal("Updated config value is missing")),
    };
    Ok(json!({"key":key,"value":resolved}))
}

pub(super) async fn show(library: Library, peer: &Peer) -> RpcResult {
    let settings = blocking(move || ProfileSettings::load(library.root())).await?;
    let value = serde_json::to_value(settings).map_err(RpcError::internal)?;
    let member = peer.member.is_some();
    let rows = value
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(key, _)| {
            !member
                || matches!(
                    key.as_str(),
                    "memory_provider"
                        | "checkpoints_enabled"
                        | "redact_secrets"
                        | "auto_archive"
                        | "auto_archive_days"
                )
        })
        .map(|(key, value)| {
            json!([
                key,
                value
                    .as_str()
                    .map_or_else(|| value.to_string(), str::to_owned)
            ])
        })
        .collect::<Vec<_>>();
    Ok(json!({"sections":[{"title":"Profile","rows":rows}]}))
}
