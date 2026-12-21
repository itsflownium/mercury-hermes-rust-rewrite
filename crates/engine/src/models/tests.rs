use super::*;

#[test]
fn explicit_audio_capabilities_override_a_catalog_default_and_survive_a_missing_value() {
    let mut model = Model {
        supports_audio: Some(true),
        ..Default::default()
    };
    let mut metadata = ModelMetadata::from(&model);
    assert_eq!(metadata.supports_audio, Some(true));
    metadata.merge(ModelMetadata {
        supports_audio: Some(false),
        ..Default::default()
    });
    metadata.merge(ModelMetadata::default());
    metadata.apply(&mut model);
    assert_eq!(model.supports_audio, Some(false));
}

#[test]
fn native_route_zdr_serialization_omits_only_true() {
    let route = NativeRoute {
        zdr: false,
        ..Default::default()
    };
    let value = serde_json::to_value(&route).unwrap();
    assert_eq!(
        value["zdr"], false,
        "false is serialized so it survives a save"
    );
    let route = NativeRoute::default();
    let value = serde_json::to_value(&route).unwrap();
    assert_eq!(value.get("zdr"), None, "true is the default and is skipped");
    // A route without the field defaults to on.
    let parsed: NativeRoute = serde_json::from_value(json!({})).unwrap();
    assert!(parsed.zdr);
    let parsed: NativeRoute = serde_json::from_value(json!({"zdr":false})).unwrap();
    assert!(!parsed.zdr);
}

#[test]
fn a_default_native_route_is_empty() {
    assert!(NativeRoute::default().is_empty());
    assert!(
        !NativeRoute {
            reasoning_efforts: vec!["low".into()],
            ..Default::default()
        }
        .is_empty()
    );
}

#[tokio::test]
async fn discovery_reads_later_pages_and_returns_each_model_id_once() {
    use axum::{Json, Router, extract::Query, routing::get};
    let app = Router::new().route("/v1/models", get(|Query(query): Query<std::collections::HashMap<String,String>>| async move {
        if query.get("after_id").is_some_and(|id| id == "same") {
            Json(json!({"data":[{"id":"last"},{"id":"same","name":"Gamma"}],"has_more":false}))
        } else {
            Json(json!({"data":[{"id":"same","name":"Alpha"},{"id":"middle","name":"Beta"}],"has_more":true,"last_id":"same"}))
        }
    }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let config = Config {
        base_url: format!("http://{}/v1", listener.local_addr().unwrap()),
        model: "fixture".into(),
        api_key: String::new(),
        kind: Default::default(),
        commandcode_env_zdr: None,
        cliproxyapi: None,
    };
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let rows = discover(config).await.unwrap();
    assert_eq!(rows.iter().filter(|model| model.id == "same").count(), 1);
    assert!(rows.iter().any(|model| model.id == "last"));
    server.abort();
}

#[tokio::test]
async fn commandcode_discovery_adds_reasoning_to_models_without_a_type() {
    use axum::{Json, Router, routing::get};
    let app = Router::new().route(
        "/provider/v1/models",
        get(|| async {
            Json(json!({"data":[
                {"id":"typed-chat","type":"chat","supported_parameters":[]},
                {"id":"untyped","supported_parameters":[]},
                {"id":"already-md","supported_parameters":["reasoning_effort"]}
            ]}))
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let catalog = discover(Config {
        base_url: format!("http://{address}/provider/v1"),
        model: "claude-sonnet-5-5".into(),
        api_key: "cc-fixture-key".into(),
        kind: crate::ProviderKind::CommandCode,
        ..Default::default()
    })
    .await
    .unwrap();
    let untyped = catalog.iter().find(|model| model.id == "untyped").unwrap();
    assert_eq!(
        untyped.supports_reasoning,
        Some(true),
        "untyped Command Code rows advertise reasoning"
    );
    assert!(untyped.supports("reasoning_effort"));
    let typed = catalog
        .iter()
        .find(|model| model.id == "typed-chat")
        .unwrap();
    assert_eq!(typed.supports_reasoning, None, "a typed row is left alone");
    assert!(
        !typed
            .supported_parameters
            .contains(&"reasoning_effort".to_owned())
    );
    let already = catalog
        .iter()
        .find(|model| model.id == "already-md")
        .unwrap();
    assert_eq!(
        already
            .supported_parameters
            .iter()
            .filter(|p| *p == "reasoning_effort")
            .count(),
        1,
        "an existing reasoning_effort is not duplicated"
    );
    server.abort();
}

#[tokio::test]
async fn paginated_catalogs_accumulate_the_size_limit_across_pages() {
    use axum::{Json, Router, extract::Query, routing::get};
    // Each page is under the 16 MiB cap on its own; together they exceed it.
    let padding = "x".repeat(8_500_000);
    let page = |name: &str, last: bool| {
        let mut value = json!({"data":[{"id":name,"padding":&padding}],"has_more":!last});
        if !last {
            value["last_id"] = json!("p1");
        }
        value
    };
    let first = page("first", false);
    let second = page("second", true);
    let app = Router::new().route(
        "/v1/models",
        get(
            move |Query(query): Query<std::collections::HashMap<String, String>>| {
                let body = if query.contains_key("after_id") {
                    second.clone()
                } else {
                    first.clone()
                };
                async move { Json(body) }
            },
        ),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let error = discover(Config {
        base_url: format!("http://{address}/v1"),
        model: String::new(),
        api_key: String::new(),
        kind: Default::default(),
        commandcode_env_zdr: None,
        cliproxyapi: None,
    })
    .await
    .map(|_| ())
    .unwrap_err();
    assert!(format!("{error:#}").contains("maximum size"), "{error:#}");
    server.abort();
}

#[test]
fn catalog_rows_are_free_only_when_both_prices_are_zero_or_the_id_says_so() {
    let models = catalog_entries(
        json!([
            {"id":"both-zero","pricing":{"prompt":"0","completion":"0"}},
            {"id":"numeric-zero","pricing":{"prompt":0,"completion":0}},
            {"id":"prompt-only","pricing":{"prompt":"0","completion":"0.000001"}},
            {"id":"completion-only","pricing":{"prompt":"0.000001","completion":"0"}},
            {"id":"paid","pricing":{"prompt":"1","completion":"1"}},
            {"id":"no-pricing"},
            {"id":"some/model:free","pricing":{"prompt":"1","completion":"1"}}
        ])
        .as_array()
        .unwrap(),
        &|_, _| None,
        true,
    )
    .unwrap();
    let free = |id: &str| models.iter().find(|model| model.id == id).unwrap().free;
    assert!(free("both-zero"));
    assert!(free("numeric-zero"));
    assert!(!free("prompt-only"), "one non-zero price means paid");
    assert!(!free("completion-only"), "one non-zero price means paid");
    assert!(!free("paid"));
    assert!(!free("no-pricing"));
    let explicit_price = |id: &str| {
        models
            .iter()
            .find(|model| model.id == id)
            .unwrap()
            .advertised_free
    };
    assert!(explicit_price("both-zero"));
    assert!(!explicit_price("some/model:free"));
    assert!(
        free("some/model:free"),
        "the :free suffix wins regardless of pricing"
    );
}

#[tokio::test]
async fn managed_catalog_configuration_resolves_account_tokens() {
    for account in accounts::CATALOG
        .iter()
        .filter(|account| accounts::for_base_url(account.base_url).is_some())
    {
        let config = catalog_config(
            Config {
                kind: Default::default(),
                commandcode_env_zdr: None,
                cliproxyapi: None,
                base_url: account.base_url.into(),
                model: String::new(),
                api_key: String::new(),
            },
            |selected| {
                assert_eq!(selected, account.id);
                std::future::ready(Ok("catalog-fixture-token".into()))
            },
        )
        .await
        .unwrap();
        let provider = Provider::new_with_options(config, GenerationOptions::default()).unwrap();
        for request in provider.catalog_requests().unwrap() {
            let request = request.build().unwrap();
            assert_eq!(
                request.headers()["authorization"],
                "Bearer catalog-fixture-token"
            );
            assert_eq!(request.method(), reqwest::Method::GET);
            assert!(request.body().is_none());
        }
    }
}

#[tokio::test]
async fn catalog_discovery_reads_native_rows_without_running_inference() {
    use axum::{Json, Router, http::HeaderMap, routing::get};

    let app = Router::new().route("/v1/models", get(|headers: HeaderMap| async move {
        assert_eq!(headers["authorization"], "Bearer catalog-fixture-token");
        Json(json!({"models":[
            {"slug":"subscription-fixture-model", "display_name":"Subscription fixture",
             "context_window":262144, "supported_reasoning_levels":[{"effort":"low"},{"effort":"high"}]},
            {"slug":"hidden-fixture-model", "visibility":"hide"},
            {"id":"compatible-fixture-model", "name":"Compatible fixture", "context_length":8192,
             "supported_parameters":["temperature"], "pricing":{"prompt":"0","completion":"0"}}
        ]}))
    }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    let requested_endpoint = format!("http://{address}/v1/chat/completions");
    let (endpoint, catalog) = list_catalog_with_endpoint(
        Config {
            kind: Default::default(),
            commandcode_env_zdr: None,
            cliproxyapi: None,
            base_url: requested_endpoint.clone(),
            model: String::new(),
            api_key: "catalog-fixture-token".into(),
        },
        true,
    )
    .await
    .unwrap();
    assert_eq!(endpoint, requested_endpoint);
    assert_eq!(catalog.len(), 2);
    let native = catalog
        .iter()
        .find(|model| model.id == "subscription-fixture-model")
        .unwrap();
    assert_eq!(native.name, "Subscription fixture");
    assert_eq!(native.context_length, Some(262144));
    assert!(native.supports("reasoning"));
    let compatible = catalog
        .iter()
        .find(|model| model.id == "compatible-fixture-model")
        .unwrap();
    assert!(compatible.supports("temperature"));
    assert!(compatible.free);
    server.abort();
}

#[tokio::test]
async fn catalog_compatibility_fallback_stays_on_the_selected_route() {
    use axum::{Json, Router, extract::Query, http::HeaderMap, routing::get};
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    let seen = Arc::new(AtomicUsize::new(0));
    let calls = seen.clone();
    let app = Router::new().route(
        "/subscription/models",
        get(
            move |headers: HeaderMap,
                  Query(query): Query<std::collections::HashMap<String, String>>| {
                let calls = calls.clone();
                async move {
                    assert_eq!(headers["authorization"], "Bearer catalog-fixture-token");
                    let index = calls.fetch_add(1, Ordering::SeqCst);
                    assert_eq!(
                        query["client_version"],
                        if index == 0 { "99.0.0" } else { "0.0.0" }
                    );
                    Json(if index == 0 {
                        json!({"models":[]})
                    } else {
                        json!({"models":[{"slug":"fallback-fixture-model"}]})
                    })
                }
            },
        ),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    let client = reqwest::Client::new();
    let requests = ["99.0.0", "0.0.0"]
        .iter()
        .map(|version| {
            client
                .get(format!("http://{address}/subscription/models"))
                .query(&[("client_version", version)])
                .bearer_auth("catalog-fixture-token")
        })
        .collect();
    let catalog = discover_catalog(ProviderKind::Auto, requests, |_, _| None)
        .await
        .unwrap();
    assert_eq!(catalog[0].id, "fallback-fixture-model");
    assert_eq!(seen.load(Ordering::SeqCst), 2);
    server.abort();
}

#[tokio::test]
async fn catalog_failures_do_not_retry_the_compatibility_request() {
    use axum::{Router, extract::Query, http::StatusCode, routing::get};
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    let seen = Arc::new(AtomicUsize::new(0));
    let calls = seen.clone();
    let app = Router::new().route(
        "/models",
        get(
            move |Query(query): Query<std::collections::HashMap<String, u16>>| {
                let calls = calls.clone();
                async move {
                    calls.fetch_add(1, Ordering::SeqCst);
                    (
                        StatusCode::from_u16(query["status"]).unwrap(),
                        "fixture failure",
                    )
                }
            },
        ),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    let client = reqwest::Client::new();
    for status in [401, 429, 503] {
        seen.store(0, Ordering::SeqCst);
        let requests = vec![
            client.get(format!("http://{address}/models?status={status}")),
            client.get(format!("http://{address}/models?status=200")),
        ];
        let error = discover_catalog(ProviderKind::Auto, requests, |_, _| None)
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains(&format!("HTTP {status}")));
        assert_eq!(seen.load(Ordering::SeqCst), 1);
    }
    // A framing failure also must not turn into another catalog request.
    seen.store(0, Ordering::SeqCst);
    let requests = vec![
        client.get(format!("http://{address}/models?status=200")),
        client.get(format!("http://{address}/models?status=200")),
    ];
    assert!(
        discover_catalog(ProviderKind::Auto, requests, |_, _| None)
            .await
            .is_err()
    );
    assert_eq!(seen.load(Ordering::SeqCst), 1);
    server.abort();
}

fn body(options: GenerationOptions) -> Value {
    let mut body = json!({"model": "m"});
    options.apply(&mut body, false).unwrap();
    body
}
#[test]
fn picked_effort_reaches_the_request() {
    let high = GenerationOptions {
        reasoning_effort: Some("high".into()),
        ..Default::default()
    };
    assert!(high.requires_reasoning());
    assert!(
        !GenerationOptions {
            reasoning_effort: Some("None".into()),
            ..Default::default()
        }
        .requires_reasoning()
    );
    assert!(!GenerationOptions::default().requires_reasoning());
    assert_eq!(body(high.clone())["reasoning_effort"], "high");
    assert_eq!(
        body(GenerationOptions {
            reasoning_object: true,
            ..high
        })["reasoning"],
        json!({"effort": "high"})
    );
    // Ultra is clamped to the strongest wire level, and Thinking off disables reasoning.
    assert_eq!(
        body(GenerationOptions {
            reasoning_effort: Some("ultra".into()),
            ..Default::default()
        })["reasoning_effort"],
        "max"
    );
    assert_eq!(
        body(GenerationOptions {
            reasoning_effort: Some("none".into()),
            reasoning_object: true,
            ..Default::default()
        })["reasoning"],
        json!({"enabled": false})
    );
    assert!(
        body(GenerationOptions::default())
            .get("reasoning_effort")
            .is_none()
    );
}
