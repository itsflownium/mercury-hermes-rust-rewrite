use super::*;

pub fn config_schema(root: &Path, name: &str) -> Vec<Field> {
    let Ok(bytes) = fs::read(dir(root).join(name).join("plugin.json")) else {
        return vec![];
    };
    let Ok(manifest) = serde_json::from_slice::<Value>(&bytes) else {
        return vec![];
    };
    manifest
        .pointer("/extensions/com.nousresearch.hermes/config_schema")
        .and_then(Value::as_object)
        .map(|schema| {
            schema
                .iter()
                .filter_map(|(key, spec)| {
                    let spec = spec.as_object()?;
                    let kind = spec
                        .get("type")
                        .and_then(Value::as_str)
                        .unwrap_or("str")
                        .to_lowercase();
                    let default = match spec.get("default") {
                        Some(Value::String(s)) => s.clone(),
                        Some(Value::Null) | None => String::new(),
                        Some(v) => v.to_string(),
                    };
                    let secret = spec.get("secret").and_then(Value::as_bool).unwrap_or(false)
                        || ["key", "token", "secret", "password"]
                            .iter()
                            .any(|w| key.to_lowercase().contains(w));
                    Some(Field {
                        key: key.clone(),
                        kind,
                        description: spec
                            .get("description")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .into(),
                        default,
                        secret,
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

pub fn secret_states(root: &Path, name: &str) -> BTreeMap<String, SecretState> {
    let saved = saved_config(root, name);
    config_schema(root, name)
        .into_iter()
        .filter(|field| field.secret)
        .map(|field| {
            let state = match saved.get(&field.key).and_then(Value::as_str) {
                Some(text) if text.trim().is_empty() => SecretState::Unset,
                Some(text) => {
                    if crate::secret::unseal(text).is_ok() {
                        SecretState::Saved
                    } else {
                        SecretState::Unreadable
                    }
                }
                None => SecretState::Unset,
            };
            (field.key, state)
        })
        .collect()
}

pub(super) fn parse_field_str(field: &Field, raw: &str) -> Result<Option<Value>> {
    let trimmed = raw.trim();
    if field.secret {
        return Ok((!trimmed.is_empty()).then(|| Value::String(raw.to_owned())));
    }
    match field.kind.as_str() {
        "bool" | "boolean" => {
            if trimmed.is_empty() {
                return Ok(None);
            }
            if trimmed.eq_ignore_ascii_case("true") {
                Ok(Some(Value::Bool(true)))
            } else if trimmed.eq_ignore_ascii_case("false") {
                Ok(Some(Value::Bool(false)))
            } else {
                bail!("{}: expected true or false", field.key);
            }
        }
        "int" | "integer" => {
            if trimmed.is_empty() {
                return Ok(None);
            }
            let parsed = trimmed
                .parse::<i64>()
                .map_err(|_| anyhow!("{}: expected an integer", field.key))?;
            Ok(Some(Value::Number(parsed.into())))
        }
        "float" | "number" => {
            if trimmed.is_empty() {
                return Ok(None);
            }
            let parsed = trimmed
                .parse::<f64>()
                .ok()
                .filter(|n| n.is_finite())
                .and_then(serde_json::Number::from_f64)
                .ok_or_else(|| anyhow!("{}: expected a number", field.key))?;
            Ok(Some(Value::Number(parsed)))
        }
        "list" | "array" => {
            if trimmed.is_empty() {
                return Ok(None);
            }
            let value: Value = serde_json::from_str(trimmed)
                .map_err(|_| anyhow!("{}: expected a valid JSON array", field.key))?;
            ensure!(value.is_array(), "{}: expected a JSON array", field.key);
            Ok(Some(value))
        }
        "dict" | "object" | "map" | "mapping" => {
            if trimmed.is_empty() {
                return Ok(None);
            }
            let value: Value = serde_json::from_str(trimmed)
                .map_err(|_| anyhow!("{}: expected a valid JSON object", field.key))?;
            ensure!(value.is_object(), "{}: expected a JSON object", field.key);
            Ok(Some(value))
        }
        _ => Ok(Some(Value::String(raw.to_owned()))),
    }
}

pub(super) fn validate_field_value(field: &Field, value: &Value) -> Result<Option<Value>> {
    if field.secret {
        return match value {
            Value::Null => Ok(None),
            Value::String(text) => parse_field_str(field, text),
            _ => bail!("{}: expected a string", field.key),
        };
    }
    if value.is_null() {
        return Ok(None);
    }
    if let Some(raw) = value.as_str() {
        return parse_field_str(field, raw);
    }
    match field.kind.as_str() {
        "bool" | "boolean" => {
            ensure!(value.is_boolean(), "{}: expected true or false", field.key);
            Ok(Some(value.clone()))
        }
        "int" | "integer" => {
            ensure!(
                value.as_i64().is_some(),
                "{}: expected an integer",
                field.key
            );
            Ok(Some(value.clone()))
        }
        "float" | "number" => {
            ensure!(
                value.as_f64().is_some_and(f64::is_finite),
                "{}: expected a number",
                field.key
            );
            Ok(Some(value.clone()))
        }
        "list" | "array" => {
            ensure!(value.is_array(), "{}: expected a JSON array", field.key);
            Ok(Some(value.clone()))
        }
        "dict" | "object" | "map" | "mapping" => {
            ensure!(value.is_object(), "{}: expected a JSON object", field.key);
            Ok(Some(value.clone()))
        }
        "str" | "string" => bail!("{}: expected a string", field.key),
        _ => Ok(Some(value.clone())),
    }
}

/// Validate and coerce string form inputs against a plugin's declared `config_schema`.
pub fn parse_config_form(
    schema: &[Field],
    inputs: &BTreeMap<String, String>,
) -> Result<serde_json::Map<String, Value>> {
    let mut out = serde_json::Map::new();
    let by_key: BTreeMap<&str, &Field> = schema.iter().map(|f| (f.key.as_str(), f)).collect();
    for (key, raw) in inputs {
        if let Some(field) = by_key.get(key.as_str()) {
            if let Some(value) = parse_field_str(field, raw)? {
                out.insert(key.clone(), value);
            }
        } else {
            out.insert(key.clone(), Value::String(raw.clone()));
        }
    }
    Ok(out)
}

/// Validate and coerce a JSON settings map against a plugin's declared `config_schema`.
pub fn validate_config(
    schema: &[Field],
    values: &serde_json::Map<String, Value>,
) -> Result<serde_json::Map<String, Value>> {
    let mut out = serde_json::Map::new();
    let by_key: BTreeMap<&str, &Field> = schema.iter().map(|f| (f.key.as_str(), f)).collect();
    for (key, value) in values {
        if let Some(field) = by_key.get(key.as_str()) {
            if let Some(coerced) = validate_field_value(field, value)? {
                out.insert(key.clone(), coerced);
            }
        } else {
            out.insert(key.clone(), value.clone());
        }
    }
    Ok(out)
}

pub(super) fn config_path(root: &Path, name: &str) -> PathBuf {
    root.join("plugin-data").join(name).join("config.json")
}
pub(super) fn saved_config(root: &Path, name: &str) -> serde_json::Map<String, Value> {
    fs::read(config_path(root, name))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}
/// A secret that cannot be opened right now is left out.
pub fn config(root: &Path, name: &str) -> serde_json::Map<String, Value> {
    open_config(saved_config(root, name))
}

pub(super) fn open_config(
    values: serde_json::Map<String, Value>,
) -> serde_json::Map<String, Value> {
    values
        .into_iter()
        .filter_map(|(key, value)| match value.as_str() {
            Some(text) if crate::secret::is_sealed(text) => {
                Some((key, crate::secret::unseal(text).ok()?.into()))
            }
            _ => Some((key, value)),
        })
        .collect()
}
/// `expected` is the profile id the caller read when it opened this profile. A save into a deleted,
/// renamed or since-recreated profile is refused before its data folder can be created.
pub fn set_config(
    root: &Path,
    name: &str,
    values: &serde_json::Map<String, Value>,
    expected: Option<&str>,
) -> Result<()> {
    ensure!(valid_name(name), "That plugin name is not valid");
    crate::profile_home::ensure_live(root, expected)?;
    let schema = config_schema(root, name);
    let validated = validate_config(&schema, values)?;
    write_sealed_config(root, name, &schema, &validated, None)
}
