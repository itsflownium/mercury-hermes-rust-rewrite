use super::*;

#[tokio::test]
async fn go_usage_reads_the_three_meters_with_bearer_auth() {
    use axum::{Json, Router, http::HeaderMap, routing::get};
    let app = Router::new().route("/v1/usage", get(|headers: HeaderMap| async move {
        assert_eq!(headers["authorization"], "Bearer go-fixture-key");
        Json(json!({"usage":{
            "rolling":{"status":"ok","percent":30,"resetsAt":"2026-11-21T15:00:00.000Z"},
            "weekly":{"status":"rate-limited","percent":100,"resetsAt":"2026-11-23T00:00:00.000Z"},
            "monthly":{"status":"ok","percent":50,"resetsAt":"2026-12-01T00:00:00.000Z"}
        }}))
    }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let usage = opencode_go_usage(Config {
        base_url: format!("http://{address}"),
        model: "kimi-k3".into(),
        api_key: "go-fixture-key".into(),
        kind: crate::ProviderKind::OpenCodeGo,
        ..Default::default()
    })
    .await
    .unwrap();
    assert_eq!(usage.rolling.as_ref().unwrap().percent, Some(30.0));
    assert!(!usage.rolling.as_ref().unwrap().limited());
    assert!(usage.weekly.as_ref().unwrap().limited());
    assert_eq!(usage.weekly.as_ref().unwrap().percent, Some(100.0));
    assert_eq!(
        usage.monthly.as_ref().unwrap().resets_at.as_deref(),
        Some("2026-12-01T00:00:00.000Z")
    );
    server.abort();
}

#[tokio::test]
async fn go_usage_keeps_entitlement_errors_final() {
    use axum::{Json, Router, http::StatusCode, routing::get};
    let app = Router::new().route("/v1/usage", get(|| async {
        (StatusCode::FORBIDDEN, Json(json!({"type":"error","error":{"type":"EntitlementError","message":"OpenCode Go subscription required."}})))
    }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let error = opencode_go_usage(Config {
        base_url: format!("http://{address}"),
        model: "kimi-k3".into(),
        api_key: "go-fixture-key".into(),
        kind: crate::ProviderKind::OpenCodeGo,
        ..Default::default()
    })
    .await
    .unwrap_err();
    assert!(
        format!("{error:#}").contains("OpenCode Go subscription required."),
        "{error:#}"
    );
    server.abort();
}
#[test]
fn native_catalog_entries_keep_every_model_field() {
    let long_name = "n".repeat(2_048);
    let entries = vec![
        json!({
            "id": "native-model",
            "display_name": "Native Model",
            "type": "chat",
            "recommended_api": "responses",
            "api": {"responses": {"base_url": "https://opencode.ai/inference/go/openai/v1", "compatibility": {"reasoning_field": "reasoning_content"}}},
            "go": {"monthly_usage": {"go": 3}, "training": true, "zdr": false, "limited_regions": true},
            "capabilities": {"reasoning": {"supported": true, "effort": ["low", "high"]}, "temperature": true, "tools": {"supported": true}, "structured_output": true},
            "modalities": {"input": ["text", "image/png", "application/pdf"]},
            "family": "kimi",
            "context_window": 200_000,
            "max_output_tokens": 8_192,
            "supported_parameters": ["temperature"],
            "pricing": {"prompt": "0", "completion": "0"}
        }),
        json!({
            "id": "boundary-model",
            "display_name": long_name,
            "type": "c".repeat(64),
            "recommended_api": "r".repeat(64),
            "family": "f".repeat(128)
        }),
        json!({
            "id": "effort-model",
            "capabilities": {"reasoning": {"effort": ["minimal", "high"]}}
        }),
        json!({
            "id": "levels-model",
            "capabilities": {"reasoning": {"supported": true}},
            "supported_reasoning_levels": [{"effort": "low"}],
            "max_output_tokens": 100,
            "supported_parameters": ["max_tokens"]
        }),
    ];
    let models = catalog_entries(&entries, &|_, _| None, true).unwrap();
    let model = &models[0];
    assert_eq!(model.id, "native-model");
    assert_eq!(model.name, "Native Model");
    assert_eq!(model.model_type.as_deref(), Some("chat"));
    assert_eq!(model.recommended_api.as_deref(), Some("responses"));
    let api = model.api.get("responses").unwrap();
    assert_eq!(
        api.base_url.as_deref(),
        Some("https://opencode.ai/inference/go/openai/v1")
    );
    assert_eq!(
        api.compatibility.reasoning_field.as_deref(),
        Some("reasoning_content")
    );
    let go = model.go.as_ref().unwrap();
    assert_eq!(go.monthly_usage.get("go"), Some(&3));
    assert_eq!(
        (go.training, go.zdr, go.limited_regions),
        (Some(true), Some(false), Some(true))
    );
    assert_eq!(model.supports_vision, Some(true));
    assert_eq!(model.supports_pdf, Some(true));
    assert_eq!(model.supports_structured_output, Some(true));
    assert_eq!(model.supports_tools, Some(true));
    assert_eq!(model.supports_reasoning, Some(true));
    assert_eq!(model.model_family.as_deref(), Some("kimi"));
    assert_eq!(model.reasoning_efforts, ["low", "high"]);
    assert_eq!(model.context_length, Some(200_000));
    assert_eq!(model.max_output_tokens, Some(8_192));
    assert_eq!(
        model.supported_parameters,
        ["temperature", "reasoning_effort", "max_tokens"]
    );
    assert!(model.free);

    let boundary = &models[1];
    assert_eq!(boundary.name, "boundary-model");
    assert_eq!(boundary.model_type, None);
    assert_eq!(boundary.recommended_api, None);
    assert_eq!(boundary.model_family, None);
    assert_eq!(boundary.supports_vision, None);

    assert_eq!(models[2].supports_reasoning, Some(true));
    assert_eq!(models[3].supports_reasoning, Some(true));
    assert_eq!(models[3].supported_parameters, ["max_tokens", "reasoning"]);
}

#[test]
fn filling_a_native_route_preserves_an_explicit_protocol() {
    let mut options = GenerationOptions::default();
    options.fill_native_route(&NativeRoute {
        protocol: Some("responses".into()),
        base_url: Some("https://opencode.ai/inference/go/openai/v1".into()),
        reasoning_field: Some("reasoning_content".into()),
        reasoning_efforts: vec!["low".into(), "high".into()],
        ..Default::default()
    });
    assert_eq!(options.api_protocol.as_deref(), Some("responses"));
    assert_eq!(
        options.api_base_url.as_deref(),
        Some("https://opencode.ai/inference/go/openai/v1")
    );
    assert_eq!(
        options.reasoning_field.as_deref(),
        Some("reasoning_content")
    );
    assert_eq!(options.reasoning_efforts, ["low", "high"]);

    let mut same = GenerationOptions {
        api_protocol: Some("responses".into()),
        ..Default::default()
    };
    same.fill_native_route(&NativeRoute {
        protocol: Some("responses".into()),
        base_url: Some("https://opencode.ai/inference/go/openai/v1".into()),
        reasoning_field: Some("reasoning_content".into()),
        reasoning_efforts: vec!["max".into()],
        ..Default::default()
    });
    assert_eq!(
        same.api_base_url.as_deref(),
        Some("https://opencode.ai/inference/go/openai/v1")
    );
    assert_eq!(same.reasoning_field.as_deref(), Some("reasoning_content"));
    assert_eq!(same.reasoning_efforts, ["max"]);

    let mut different = GenerationOptions {
        api_protocol: Some("messages".into()),
        api_base_url: Some("https://opencode.ai/inference/go/anthropic/v1".into()),
        reasoning_field: Some("thinking".into()),
        reasoning_efforts: vec!["low".into()],
        ..Default::default()
    };
    different.fill_native_route(&NativeRoute {
        protocol: Some("responses".into()),
        base_url: Some("https://opencode.ai/inference/go/openai/v1".into()),
        reasoning_field: Some("reasoning_content".into()),
        reasoning_efforts: vec!["high".into()],
        ..Default::default()
    });
    assert_eq!(different.api_protocol.as_deref(), Some("messages"));
    assert_eq!(
        different.api_base_url.as_deref(),
        Some("https://opencode.ai/inference/go/anthropic/v1")
    );
    assert_eq!(different.reasoning_field.as_deref(), Some("thinking"));
    assert_eq!(different.reasoning_efforts, ["low"]);

    different.fill_native_route(&NativeRoute::default());
    assert_eq!(different.api_protocol.as_deref(), Some("messages"));
    assert_eq!(
        different.api_base_url.as_deref(),
        Some("https://opencode.ai/inference/go/anthropic/v1")
    );
    assert_eq!(different.reasoning_field.as_deref(), Some("thinking"));
    assert_eq!(different.reasoning_efforts, ["low"]);
}

#[test]
fn the_go_limit_cache_expires_at_the_ttl_boundary() {
    let now = std::time::Instant::now();
    assert!(cached_go_limit_is_fresh(now, now));
    assert!(cached_go_limit_is_fresh(
        now,
        now + GO_LIMIT_TTL - std::time::Duration::from_millis(1)
    ));
    assert!(!cached_go_limit_is_fresh(now, now + GO_LIMIT_TTL));
}

#[tokio::test]
async fn read_catalog_reads_an_authoritative_listing() {
    use axum::{Json, Router, routing::get};
    let app = Router::new().route(
        "/v1/models",
        get(|| async { Json(json!({"data": [{"id": "model-a", "display_name": "Model A"}]})) }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let request = reqwest::Client::new().get(format!("http://{address}/v1/models"));
    let models = read_catalog(request, |_, _| None).await.unwrap();
    assert_eq!(models.len(), 1);
    assert_eq!(models[0].id, "model-a");
    assert_eq!(models[0].name, "Model A");
    server.abort();

    let empty = Router::new().route("/v1/models", get(|| async { Json(json!({"data": []})) }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, empty).await.unwrap() });
    let request = reqwest::Client::new().get(format!("http://{address}/v1/models"));
    assert!(read_catalog(request, |_, _| None).await.unwrap().is_empty());
    server.abort();
}
