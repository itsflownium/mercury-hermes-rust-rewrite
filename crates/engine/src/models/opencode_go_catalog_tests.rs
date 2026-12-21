use super::*;

#[test]
fn go_entries_expose_limits_protocols_and_policy_metadata() {
    let entries = json!([{
        "id": "deepseek-v4.1-flash",
        "name": "DeepSeek V4.1 Flash 1017",
        "type": "chat",
        "modalities": {"input": ["text", "image/png", "application/pdf"], "output": ["text"]},
        "capabilities": {
            "tools": {"supported": true},
            "reasoning": {"supported": true, "effort": ["low", "high", "max"]},
            "structured_output": true,
            "temperature": true
        },
        "limit": {"context": 1000000, "output": 384000},
        "api": {"chat-completions": {
            "base_url": "https://opencode.ai/inference/go/openai/v1",
            "compatibility": {"reasoning_field": "reasoning_content"}
        }},
        "recommended_api": "chat-completions",
        "go": {
            "monthly_usage": {"go": 100, "go-plus": 200},
            "training": false, "zdr": true, "limited_regions": false
        }
    }, {
        "id": "jev-1.14", "name": "Decision fixture", "type": "decision"
    }]);
    let models = catalog_entries(entries.as_array().unwrap(), &|_, _| None, true).unwrap();
    let model = models
        .iter()
        .find(|model| model.id == "deepseek-v4.1-flash")
        .unwrap();
    assert_eq!(model.model_type.as_deref(), Some("chat"));
    assert!(model.is_chat());
    assert_eq!(model.context_length, Some(1_000_000));
    assert_eq!(model.max_output_tokens, Some(384_000));
    assert_eq!(model.reasoning_efforts, ["low", "high", "max"]);
    assert_eq!(model.supports_reasoning, Some(true));
    assert_eq!(model.supports_tools, Some(true));
    assert_eq!(model.supports_vision, Some(true));
    assert_eq!(model.supports_pdf, Some(true));
    assert_eq!(model.supports_structured_output, Some(true));
    assert!(model.supports("max_tokens") && model.supports("temperature"));
    assert!(model.supports("reasoning_effort"));
    assert_eq!(model.recommended_api.as_deref(), Some("chat-completions"));
    assert_eq!(
        model.reasoning_field("chat-completions"),
        Some("reasoning_content")
    );
    assert_eq!(
        model.api["chat-completions"].base_url.as_deref(),
        Some("https://opencode.ai/inference/go/openai/v1")
    );
    let go = model.go.as_ref().unwrap();
    assert_eq!(go.monthly_usage["go"], 100);
    assert_eq!(
        (go.training, go.zdr, go.limited_regions),
        (Some(false), Some(true), Some(false))
    );
    let decision = models.iter().find(|model| model.id == "jev-1.14").unwrap();
    assert!(!decision.is_chat());
}

#[test]
fn modality_inputs_accept_bare_families_and_mime_types() {
    let entries = json!([
        {"id":"mime","modalities":{"input":["text","image/png","application/pdf"]}},
        {"id":"bare","modalities":{"input":["text","image","pdf"]}}
    ]);
    let models = catalog_entries(entries.as_array().unwrap(), &|_, _| None, true).unwrap();
    for id in ["mime", "bare"] {
        let model = models.iter().find(|model| model.id == id).unwrap();
        assert_eq!(model.supports_vision, Some(true), "{id}");
        assert_eq!(model.supports_pdf, Some(true), "{id}");
    }
}

#[test]
fn portal_input_modalities_give_a_vision_verdict_and_keep_unknown_apart() {
    let entries = json!([
        {"id":"nous/vision","architecture":{"input_modalities":["text","image"]}},
        {"id":"nous/text","architecture":{"input_modalities":["text"]}},
        {"id":"nous/null","modalities":{"input":null},"architecture":{"input_modalities":["image"]}},
        {"id":"nous/empty","modalities":{"input":[]},"architecture":{"input_modalities":["text"]}},
        {"id":"nous/malformed","modalities":{"input":"text"},"architecture":{"input_modalities":["image"]}},
        {"id":"nous/no-strings","modalities":{"input":[1,false," "]},"architecture":{"input_modalities":["image/png","application/pdf"]}},
        {"id":"legacy/precedence","modalities":{"input":["text"]},"architecture":{"input_modalities":["image"]}},
        {"id":"nous/unlisted","architecture":{"tokenizer":"fixture"}},
        {"id":"nous/unusable","modalities":{"input":[" "]},"architecture":{"input_modalities":[null]}},
        {"id":"nous/bare"}
    ]);
    let models = catalog_entries(entries.as_array().unwrap(), &|_, _| None, true).unwrap();
    let model = |id: &str| models.iter().find(|model| model.id == id).unwrap();
    for id in [
        "nous/vision",
        "nous/null",
        "nous/malformed",
        "nous/no-strings",
    ] {
        assert_eq!(model(id).supports_vision, Some(true), "{id}");
    }
    for id in ["nous/text", "nous/empty", "legacy/precedence"] {
        assert_eq!(model(id).supports_vision, Some(false), "{id}");
    }
    for id in ["nous/unlisted", "nous/unusable", "nous/bare"] {
        assert_eq!(model(id).supports_vision, None, "{id}");
    }
    assert_eq!(model("nous/no-strings").supports_pdf, Some(true));
}

#[tokio::test]
async fn go_discovery_surfaces_entitlement_errors_verbatim() {
    use axum::{Json, Router, http::StatusCode, routing::get};
    for (status, body, expected) in [
        (
            StatusCode::FORBIDDEN,
            json!({"type":"error","error":{"type":"EntitlementError","message":"OpenCode Go subscription required."}}),
            "OpenCode Go subscription required.",
        ),
        (
            StatusCode::BAD_REQUEST,
            json!({"error":{"message":"This model isn't included in OpenCode Go"}}),
            "This model isn't included in OpenCode Go",
        ),
    ] {
        let app = Router::new().route(
            "/v1/models",
            get(move || {
                let body = body.clone();
                async move { (status, Json(body)) }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let error = discover(Config {
            base_url: format!("http://{address}"),
            model: String::new(),
            api_key: "go-fixture-key".into(),
            kind: crate::ProviderKind::OpenCodeGo,
            ..Default::default()
        })
        .await
        .unwrap_err();
        let error = format!("{error:#}");
        assert!(error.contains(expected), "{error}");
        server.abort();
    }
}

#[tokio::test]
async fn catalog_auth_failure_never_enters_the_inference_fallback_path() {
    use axum::{Router, http::StatusCode, routing::get};
    let app = Router::new().route("/v1/models", get(|| async { StatusCode::UNAUTHORIZED }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let error = discover(Config {
        base_url: format!("http://{address}/v1"),
        model: "m".into(),
        api_key: "fixture-key".into(),
        ..Default::default()
    })
    .await
    .unwrap_err();
    assert!(format!("{error:#}").contains("HTTP 401"));
    assert!(
        !crate::provider::can_fallback(&error),
        "discovery auth failure must not make inference switch models"
    );
    server.abort();
}

#[tokio::test]
async fn go_discovery_uses_v1_models_with_bearer_auth() {
    use axum::{Json, Router, http::HeaderMap, routing::get};
    let app = Router::new().route(
        "/v1/models",
        get(|headers: HeaderMap| async move {
            assert_eq!(headers["authorization"], "Bearer go-fixture-key");
            Json(json!({"object":"list","data":[{
                "id":"kimi-k3","name":"Kimi K3","type":"chat",
                "limit":{"context":262144,"output":1048576},
                "recommended_api":"chat-completions"
            }]}))
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let catalog = discover(Config {
        base_url: format!("http://{address}"),
        model: String::new(),
        api_key: "go-fixture-key".into(),
        kind: crate::ProviderKind::OpenCodeGo,
        ..Default::default()
    })
    .await
    .unwrap();
    assert_eq!(catalog.len(), 1);
    assert_eq!(catalog[0].id, "kimi-k3");
    assert_eq!(catalog[0].max_output_tokens, Some(1_048_576));
    server.abort();
}
