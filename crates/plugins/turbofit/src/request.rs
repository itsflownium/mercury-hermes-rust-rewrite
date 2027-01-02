//! Adjust a chat request before it reaches the model, following TurboFit's gateway rules.
use anyhow::{Context, Result};
use serde_json::{Map, Value, json};

/// Point the request at the loaded model, ask streams for usage, and drop an effort setting that
/// contradicts disabled thinking, which some chat templates reject.
pub fn prepare(body: &[u8], alias: &str) -> Result<Vec<u8>> {
    let mut request: Map<String, Value> =
        serde_json::from_slice(body).context("Expected a JSON object")?;
    request.insert("model".into(), alias.into());
    if request.get("stream") == Some(&Value::Bool(true)) {
        let options = request.entry("stream_options").or_insert(Value::Null);
        match options.as_object_mut() {
            Some(options) => {
                options.entry("include_usage").or_insert(true.into());
            }
            None => *options = json!({"include_usage": true}),
        }
    }
    if thinking_disabled(&request) {
        request.remove("reasoning_effort");
        if let Some(reasoning) = request.get_mut("reasoning").and_then(Value::as_object_mut) {
            reasoning.remove("effort");
            reasoning.insert("enabled".into(), false.into());
        }
    }
    Ok(serde_json::to_vec(&request)?)
}

/// The model a request names. An empty or missing name means `auto`.
pub fn model(body: &[u8]) -> Result<String> {
    let request: Value = serde_json::from_slice(body).context("Expected a JSON object")?;
    let name = request["model"].as_str().unwrap_or_default().trim();
    Ok(if name.is_empty() { "auto" } else { name }.to_owned())
}

fn thinking_disabled(request: &Map<String, Value>) -> bool {
    let template = &request
        .get("chat_template_kwargs")
        .cloned()
        .unwrap_or_default();
    let mode = template["thinking_mode"]
        .as_str()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    let zero = |key: &str| request.get(key).and_then(Value::as_i64) == Some(0);
    request.get("think") == Some(&Value::Bool(false))
        || zero("thinking_budget_tokens")
        || zero("reasoning_budget")
        || request
            .get("reasoning")
            .is_some_and(|reasoning| reasoning["enabled"] == false)
        || template["enable_thinking"] == false
        || matches!(mode.as_str(), "off" | "disabled" | "none")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn prepared(request: Value) -> Value {
        serde_json::from_slice(&prepare(&serde_json::to_vec(&request).unwrap(), "loaded").unwrap())
            .unwrap()
    }

    #[test]
    fn streams_report_usage_unless_the_caller_declined() {
        let tools = json!([{"type": "function"}]);
        let stream = prepared(json!({"model": "auto", "stream": true, "tools": tools}));
        assert_eq!(
            (&stream["model"], &stream["stream_options"]["include_usage"]),
            (&json!("loaded"), &json!(true))
        );
        assert_eq!(stream["tools"], tools, "tools pass through unchanged");
        let declined =
            prepared(json!({"stream": true, "stream_options": {"include_usage": false}}));
        assert_eq!(declined["stream_options"]["include_usage"], false);
        assert!(
            prepared(json!({"stream": false}))
                .get("stream_options")
                .is_none()
        );
    }

    #[test]
    fn effort_is_dropped_only_when_thinking_is_off() {
        for off in [
            json!({"think": false}),
            json!({"thinking_budget_tokens": 0}),
            json!({"reasoning_budget": 0}),
            json!({"chat_template_kwargs": {"enable_thinking": false}}),
            json!({"chat_template_kwargs": {"thinking_mode": "Off"}}),
        ] {
            let mut request = off.clone();
            request["reasoning_effort"] = "high".into();
            assert!(prepared(request).get("reasoning_effort").is_none(), "{off}");
        }
        let nested = prepared(json!({"reasoning": {"enabled": false, "effort": "high"}}));
        assert_eq!(nested["reasoning"], json!({"enabled": false}));
        assert_eq!(
            prepared(json!({"reasoning_effort": "high"}))["reasoning_effort"],
            "high"
        );
    }

    #[test]
    fn a_missing_model_means_auto_and_bad_json_is_refused() {
        assert_eq!(model(b"{}").unwrap(), "auto");
        assert_eq!(model(br#"{"model":" qwen "}"#).unwrap(), "qwen");
        assert!(model(b"no").is_err() && prepare(b"[]", "a").is_err());
    }
}
