use super::*;

fn creation_result(
    params: &Value,
    request: &Value,
    unkeyed_attempts: &mut usize,
) -> Result<Value, Value> {
    Ok(match params["title"].as_str().unwrap() {
        "New chat" => {
            assert_eq!(
                params,
                &json!({"title":"New chat","source":"gui","request_id":"creation"})
            );
            json!({"stored_session_id":"saved-new","session_id":"live-new"})
        }
        "Legacy" if params.get("request_id").is_some() => {
            let reply = json!({"jsonrpc":"2.0","id":request["id"],"error":{
                "code":-32602,"message":"invalid params for session.create: request_id"
            }});
            return Err(reply);
        }
        "Legacy" if params.get("idempotency_key").is_some() => {
            let reply = json!({"jsonrpc":"2.0","id":request["id"],"error":{
                "code":-32602,"message":"Unknown parameter idempotency_key"
            }});
            return Err(reply);
        }
        "Legacy" => json!({"stored_session_id":"saved-legacy","session_id":"live-legacy"}),
        "Rejected" | "Unkeyed" | "Unavailable" => {
            let (code, message) = match params["title"].as_str().unwrap() {
                "Rejected" if params.get("idempotency_key").is_some() => (-32602, "bad title"),
                "Unavailable" if params.get("idempotency_key").is_some() => {
                    (4001, "idempotency_key service unavailable")
                }
                "Rejected" | "Unavailable" => (4001, "unexpected retry"),
                _ => {
                    *unkeyed_attempts += 1;
                    (
                        -32602,
                        if *unkeyed_attempts == 1 {
                            "idempotency_key requires a newer gateway"
                        } else {
                            "unexpected retry"
                        },
                    )
                }
            };
            let reply =
                json!({"jsonrpc":"2.0","id":request["id"],"error":{"code":code,"message":message}});
            return Err(reply);
        }
        title => panic!("unexpected creation title {title}"),
    })
}

#[tokio::test]
async fn stock_profiles_share_the_dashboard_login_and_use_distinct_session_ids() {
    use axum::{
        Json, Router,
        extract::{WebSocketUpgrade, ws::Message as WsMessage},
        http::HeaderMap,
        routing::{get, post},
    };

    async fn ticket(headers: HeaderMap) -> Json<Value> {
        assert_eq!(headers["authorization"], "Bearer stock-fixture");
        Json(json!({"ticket":"profile-fixture"}))
    }

    let router = Router::new()
        .route("/api/auth/ws-ticket", post(ticket))
        .route("/p/worker/api/auth/ws-ticket", post(ticket))
        .route("/api/profiles", get(|headers: HeaderMap| async move {
            assert_eq!(headers["authorization"], "Bearer stock-fixture");
            // A host serves any number of profiles; three here, one of them invalid.
            Json(json!({"profiles":[
                {"name":"default","model":null},
                {"name":"worker","model":"fixture-model"},
                {"name":"../other"},
            ]}))
        }))
        // The dashboard authorizes the whole host: one root socket serves every profile, and
        // the frame's `profile` parameter picks the sibling (a `/p/<name>` mount is a
        // cookie-only page a bearer client cannot open).
        .route("/api/ws", get(|ws: WebSocketUpgrade| async move {
            ws.protocols(["hermes-gateway-v1"]).on_upgrade(|mut socket| async move {
                let mut unkeyed_attempts = 0;
                while let Some(Ok(WsMessage::Text(text))) = socket.recv().await {
                    let request: Value = serde_json::from_str(&text).unwrap();
                    let mut params = request["params"].clone();
                    let profile = params.as_object_mut().and_then(|object| object.remove("profile"));
                    assert_eq!(profile.as_ref().and_then(Value::as_str), Some("worker"),
                        "the shared socket selects the profile by parameter");
                    let params = &params;
                    let outcome = match request["method"].as_str().unwrap() {
                        "session.list" => {
                            assert_eq!(params, &json!({"scope":"stored","limit":10,"picker":true}));
                            json!({"sessions":[{"id":"saved-old","title":"Saved chat"}]})
                        }
                        "session.create" => {
                            match creation_result(params,&request,&mut unkeyed_attempts) {
                                Ok(result)=>result,
                                Err(reply)=>{
                                    socket.send(WsMessage::Text(reply.to_string().into())).await.unwrap();
                                    continue;
                                }
                            }
                        }
                        "session.history" => {
                            let message = if params.get("idempotency_key").is_some() {
                                "idempotency_key is only for creation"
                            } else {
                                "unexpected retry"
                            };
                            let reply = json!({"jsonrpc":"2.0","id":request["id"],"error":{"code":-32602,"message":message}});
                            socket.send(WsMessage::Text(reply.to_string().into())).await.unwrap();
                            continue;
                        }
                        "session.activate" => {
                            match params["session_id"].as_str() {
                                Some("live-new") => json!({"stored_session_id":"saved-new","session_id":"live-new","messages":[]}),
                                Some("live-old") => json!({"stored_session_id":"saved-old","session_id":"live-old","messages":[]}),
                                session => panic!("unexpected activation: {session:?}"),
                            }
                        }
                        "session.resume" => {
                            // The canonical gateway resumes by stored id and serves no
                            // `session.activate`; this fixture answers both the same way.
                            match params["session_id"].as_str() {
                                Some("saved-old") => json!({"stored_session_id":"saved-old","session_id":"live-old","messages":[]}),
                                Some("saved-new") => json!({"stored_session_id":"saved-new","session_id":"live-new","messages":[]}),
                                session => panic!("unexpected resume: {session:?}"),
                            }
                        }
                        "prompt.submit" => {
                            // The canonical handler refuses an admission with no idempotency key, so the
                            // shape carries exactly one - the caller's own, or the one minted for it.
                            assert_eq!(params.as_object().map(|input| input.len()), Some(3), "{params}");
                            assert_eq!(params["session_id"], "live-old");
                            assert_eq!(params["text"], "Hello");
                            assert!(!params["submission_id"].as_str().unwrap_or_default().is_empty(), "{params}");
                            json!({"status":"streaming"})
                        }
                        "approval.respond" => {
                            // A canonical decision is named by `prompt_id` and fenced by its generation.
                            assert_eq!(params, &json!({"session_id":"live-old","choice":"once",
                                "prompt_id":"ui","execution_generation":3}));
                            json!({"ok":true})
                        }
                        method => panic!("unexpected method {method}"),
                    };
                    let reply = json!({"jsonrpc":"2.0","id":request["id"],"result":outcome});
                    if socket.send(WsMessage::Text(reply.to_string().into())).await.is_err() { break; }
                }
            })
        }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let root = tempfile::tempdir().unwrap();
    super::super::super::gateway_oauth::save_stock_fixture_login(root.path(), &base);
    let route = Route::remote(root.path(), &base, "").unwrap();
    assert!(route.is_stock());
    assert!(route.clone().for_stock_profile("../other").is_err());
    let dashboard = Connection::new(root.path().to_owned(), route.clone(), Config::default());
    let profiles = dashboard.stock_profiles().await.unwrap();
    assert_eq!(
        profiles.iter().map(|p| p.name.as_str()).collect::<Vec<_>>(),
        ["default", "worker"]
    );

    let worker = route.clone().for_stock_profile("worker").unwrap();
    assert_eq!(worker.auth_origin(), Some(base.as_str()));
    assert_ne!(route.view_key(), worker.view_key());
    assert!(worker.clone().for_stock_profile("default").unwrap() == route);

    let polling = Connection::new(root.path().to_owned(), worker.clone(), Config::default());
    // New Chat may be the first RPC, before listing has selected the polling dialect.
    let legacy = polling
        .request(
            "session.create",
            json!({"title":"Legacy","request_id":"legacy-key"}),
        )
        .await
        .unwrap();
    assert_eq!(legacy["stored_session_id"], "saved-legacy");
    assert!(polling.legacy.load(Ordering::SeqCst));
    assert_eq!(
        polling
            .request(
                "session.create",
                json!({"title":"Legacy","request_id":"next-key"})
            )
            .await
            .unwrap()["stored_session_id"],
        "saved-legacy"
    );
    let bad = polling
        .request(
            "session.create",
            json!({"title":"Rejected","request_id":"invalid"}),
        )
        .await
        .unwrap_err();
    assert!(bad.contains("bad title"), "{bad}");
    let unavailable = polling
        .request(
            "session.create",
            json!({"title":"Unavailable","request_id":"unavailable"}),
        )
        .await
        .unwrap_err();
    assert!(
        unavailable.contains("idempotency_key service unavailable"),
        "{unavailable}"
    );
    let unkeyed = polling
        .request("session.create", json!({"title":"Unkeyed"}))
        .await
        .unwrap_err();
    assert!(
        unkeyed.contains("idempotency_key requires a newer gateway"),
        "{unkeyed}"
    );
    let history = polling
        .request(
            "session.history",
            json!({"session_id":"saved-old","idempotency_key":"fixture"}),
        )
        .await
        .unwrap_err();
    assert!(
        history.contains("idempotency_key is only for creation"),
        "{history}"
    );
    polling.close();

    let worker = Connection::new(root.path().to_owned(), worker, Config::default());
    let list = worker
        .request(
            "session.list",
            json!({"scope":"stored","archive":"active","query":"","limit":10}),
        )
        .await
        .unwrap();
    assert_eq!(list["sessions"][0]["id"], "saved-old");
    let created = worker
        .request(
            "session.create",
            json!({"title":"New chat","source":"gui","request_id":"creation"}),
        )
        .await
        .unwrap();
    assert_eq!(created["stored_session_id"], "saved-new");
    assert_eq!(
        worker.resume("saved-new", true).await.unwrap()["session_id"],
        "live-new"
    );
    assert_eq!(
        worker.resume("saved-old", true).await.unwrap()["session_id"],
        "live-old"
    );
    assert_eq!(
        worker.stock_runtime("saved-old", true).as_deref(),
        Some("live-old")
    );
    let submitted = worker.request("prompt.submit", json!({
        "session_id":"saved-old","text":"Hello","submission_id":"send","client_model":"fixture"
    })).await.unwrap();
    assert_eq!(submitted["status"], "streaming");
    let approval = worker
        .request(
            "approval.respond",
            json!({
                "session_id":"saved-old","choice":"once","prompt_id":"ui","execution_generation":3
            }),
        )
        .await
        .unwrap();
    assert_eq!(approval["ok"], true);
    worker
        .stock_sessions
        .lock()
        .unwrap()
        .get_mut("saved-old")
        .unwrap()
        .attached = false;
    assert!(worker.stock_runtime("saved-old", true).is_none());
    assert_eq!(
        worker.stock_runtime("saved-old", false).as_deref(),
        Some("live-old")
    );
    let attached = worker
        .request(
            "prompt.submit",
            json!({"session_id":"saved-old","text":"Hello"}),
        )
        .await
        .unwrap();
    assert_eq!(attached["status"], "streaming");
    assert_eq!(
        worker.stock_runtime("saved-old", true).as_deref(),
        Some("live-old")
    );
    worker.close();
    dashboard.close();
    server.abort();
}

#[tokio::test]
async fn each_stock_dialect_gets_the_payload_its_contract_declares() {
    let root = tempfile::tempdir().unwrap();
    let origin = "http://127.0.0.1:1".to_owned();
    let conn = Connection::new(
        root.path().to_owned(),
        Route::Remote {
            profile: None,
            origin: origin.clone(),
            stock_base: Some(origin),
            token: "fixture".into(),
            binding: "fixture".into(),
            tls_ca: None,
            tls_pin: None,
        },
        Config::default(),
    );
    let list = || json!({"scope":"stored","query":"","archive":"active","limit":1000});
    // The canonical gateway (`hermes-gateway-v1`) refuses `archive`, caps `limit` at 200 and
    // treats an empty `query` as invalid; archived rows come back with the page.
    let mut canonical = list();
    conn.prepare_stock_request("session.list", &mut canonical)
        .await
        .unwrap();
    assert_eq!(
        canonical,
        json!({"scope":"stored","limit":200,"picker":true}),
        "the picker fields are what the sidebar groups by folder"
    );
    let mut search = json!({"scope":"stored","query":"  inbox  ","limit":5000});
    conn.prepare_stock_request("session.list", &mut search)
        .await
        .unwrap();
    assert_eq!(
        search,
        json!({"scope":"stored","limit":200,"query":"inbox","picker":true})
    );
    let mut continued =
        json!({"scope":"stored","query":"  inbox  ","limit":40,"cursor":"opaque+/"});
    conn.prepare_stock_request("session.list", &mut continued)
        .await
        .unwrap();
    assert_eq!(
        continued,
        json!({"scope":"stored","limit":40,"query":"inbox","picker":true,"cursor":"opaque+/"})
    );
    let mut titled = json!({"scope":"stored","title":"Saved chat","limit":10});
    conn.prepare_stock_request("session.list", &mut titled)
        .await
        .unwrap();
    assert_eq!(
        titled,
        json!({"title":"Saved chat","limit":10}),
        "a title lookup takes no scope"
    );
    // A creation is keyed by `request_id`, and only the polling dialect renames it.
    let mut created = json!({"title":"New chat","source":"gui","request_id":"r","project_id":"p","generation_options":{}});
    conn.prepare_stock_request("session.create", &mut created)
        .await
        .unwrap();
    assert_eq!(
        created,
        json!({"title":"New chat","source":"gui","request_id":"r","project_id":"p"})
    );
    // A canonical admission must carry its idempotency key: the handler refuses a submit that has
    // none with a bare `invalid_params`, even though the contract marks the key optional.
    conn.remember_stock_session("saved", &json!({"session_id":"live"}))
        .unwrap();
    let mut submit = json!({"session_id":"saved","text":"Hello","submission_id":"send","client_model":"fixture"});
    conn.prepare_stock_request("prompt.submit", &mut submit)
        .await
        .unwrap();
    assert_eq!(
        submit,
        json!({"session_id":"live","text":"Hello","submission_id":"send"})
    );
    let mut upload =
        json!({"session_id":"saved","content_base64":"Zml4dHVyZQ==","filename":"image.png"});
    conn.prepare_stock_request("image.attach_bytes", &mut upload)
        .await
        .unwrap();
    assert_eq!(
        upload,
        json!({"session_id":"live","content_base64":"Zml4dHVyZQ==","filename":"image.png"})
    );
    let mut reasoning = json!({"session_id":"saved","key":"show_reasoning","value":"1"});
    conn.prepare_stock_request("config.set", &mut reasoning)
        .await
        .unwrap();
    assert_eq!(
        reasoning,
        json!({"session_id":"live","key":"show_reasoning","value":"1"})
    );

    let mut polling = json!({"session_id":"saved","key":"show_reasoning","value":"1"});
    let original = polling.clone();
    conn.prepare_stock_request_for("config.set", &mut polling, true)
        .await
        .unwrap();
    assert_eq!(polling, original);

    let mut preferences = json!({"key":"theme","value":"dark"});
    let original = preferences.clone();
    conn.prepare_stock_request_for("config.set", &mut preferences, false)
        .await
        .unwrap();
    assert_eq!(preferences, original);
    assert!(conn.uses_canonical_stock());
    // A staged image rides the admission as {path, mime}; the polling contract declares no such key.
    let mut images = json!({"session_id":"saved","text":"Hello","submission_id":"send",
        "attachments":[{"path":"/srv/images/upload-1.png","mime":"image/png"}]});
    conn.prepare_stock_request("prompt.submit", &mut images)
        .await
        .unwrap();
    assert_eq!(images["attachments"][0]["mime"], "image/png");
    let mut unkeyed = json!({"session_id":"saved","text":"Hello"});
    conn.prepare_stock_request("prompt.submit", &mut unkeyed)
        .await
        .unwrap();
    assert_eq!(unkeyed["session_id"], "live");
    assert!(
        unkeyed["submission_id"]
            .as_str()
            .is_some_and(|key| key.starts_with("mercury-")),
        "a canonical admission mints the key its handler requires"
    );
    // A decision names its prompt and carries the generation that fences it.
    let mut decision = json!({"session_id":"saved","prompt_id":"ui","request_id":"ui","execution_generation":3,"choice":"once"});
    conn.prepare_stock_request("approval.respond", &mut decision)
        .await
        .unwrap();
    assert_eq!(
        decision,
        json!({"session_id":"live","prompt_id":"ui","execution_generation":3,"choice":"once"})
    );
    let mut stop = json!({"session_id":"saved","execution_generation":3});
    conn.prepare_stock_request("session.interrupt", &mut stop)
        .await
        .unwrap();
    assert_eq!(stop, json!({"session_id":"live","execution_generation":3}));
    // The older polling contract: no `scope`/`query`, `idempotency_key`, no project.
    conn.legacy.store(true, Ordering::SeqCst);
    assert!(!conn.uses_canonical_stock());
    let mut polling = list();
    conn.prepare_stock_request("session.list", &mut polling)
        .await
        .unwrap();
    assert_eq!(
        polling,
        json!({"limit":1000}),
        "the polling dialect has no picker and pages to 1,000"
    );
    assert!(
        conn.prepare_stock_request("session.list", &mut continued)
            .await
            .is_err(),
        "a resumed read must not silently replay the first page"
    );
    let mut legacy = json!({"title":"New chat","source":"gui","request_id":"r","project_id":"p"});
    conn.prepare_stock_request("session.create", &mut legacy)
        .await
        .unwrap();
    assert_eq!(
        legacy,
        json!({"title":"New chat","source":"gui","idempotency_key":"r"})
    );
    // The polling contract declares none of the canonical admission keys: it refuses the
    // idempotency key, names a prompt `request_id`, and takes no execution generation.
    let mut polling_submit = json!({"session_id":"saved","text":"Hello","submission_id":"send"});
    conn.prepare_stock_request("prompt.submit", &mut polling_submit)
        .await
        .unwrap();
    assert_eq!(polling_submit, json!({"session_id":"live","text":"Hello"}));
    let mut polling_images = json!({"session_id":"saved","text":"Hello",
        "attachments":[{"path":"/srv/images/upload-1.png","mime":"image/png"}]});
    conn.prepare_stock_request("prompt.submit", &mut polling_images)
        .await
        .unwrap();
    assert!(
        polling_images.get("attachments").is_none(),
        "the polling contract declares no attachments"
    );

    let mut polling_decision = json!({"session_id":"saved","prompt_id":"ui","request_id":"ui","execution_generation":3,"choice":"once"});
    conn.prepare_stock_request("approval.respond", &mut polling_decision)
        .await
        .unwrap();
    assert_eq!(
        polling_decision,
        json!({"session_id":"live","request_id":"ui","choice":"once"})
    );
    let mut polling_stop = json!({"session_id":"saved","execution_generation":3});
    conn.prepare_stock_request("session.interrupt", &mut polling_stop)
        .await
        .unwrap();
    assert_eq!(polling_stop, json!({"session_id":"live"}));
}

#[test]
fn only_a_parameter_contract_refusal_is_read_as_a_stock_gateway() {
    let rpc = |message: &str| ClientError::Rpc {
        code: Some(4001),
        message: message.into(),
        data: Value::Null,
    };
    // Each spelling the two stock dialects use, on its own, must be enough.
    assert!(stock_refusal(&rpc("invalid_params")));
    assert!(stock_refusal(&rpc(
        "invalid params for session.list: scope is unknown"
    )));
    assert!(stock_refusal(&rpc("scope: Extra inputs are not permitted")));
    assert!(!stock_refusal(&rpc(
        "session scope is not available on this gateway"
    )));
    assert!(!stock_refusal(&ClientError::Timeout));
}

#[test]
fn a_refusal_message_names_the_keys_the_gateway_refused() {
    let refused = |data: Value| ClientError::Rpc {
        code: Some(4001),
        message: "invalid_params".into(),
        data,
    };
    assert_eq!(
        describe_error("session.list", &refused(json!({"fields":["archive"]}))),
        "session.list: invalid_params [fields: [\"archive\"]]"
    );
    assert!(
        describe_error("session.list", &refused(json!({"field":"query"})))
            .contains("[field: query]")
    );
    assert!(
        describe_error(
            "prompt.submit",
            &refused(json!({"detail":"queued is not a boolean"}))
        )
        .contains("[detail: queued is not a boolean]")
    );
    assert_eq!(
        describe_error("session.list", &refused(json!({"reason":"invalid_params"}))),
        "session.list: invalid_params",
        "a bare reason adds nothing to the message"
    );
    let mut diagnostics = Vec::new();
    let private = refused(json!({"detail":"private content"}));
    assert!(request_notice("session.list", &private, &mut diagnostics).contains("private content"));
    assert!(diagnostics.is_empty());
}

#[test]
fn transport_notices_keep_wire_details_in_local_diagnostics() {
    for (failure, expected) in [
        (
            ClientError::Timeout,
            "The gateway did not respond in time. Check whether the request went through before trying again.",
        ),
        (ClientError::NotConnected, "Gateway disconnected"),
        (
            ClientError::Unauthorized,
            "The gateway session expired. Sign in again in Settings › Gateways.",
        ),
        (ClientError::Cancelled, "The request was cancelled."),
        (
            ClientError::Transport("invalid gateway origin"),
            "invalid gateway origin",
        ),
    ] {
        let mut diagnostics = Vec::new();
        assert_eq!(
            request_notice("session.list", &failure, &mut diagnostics),
            expected
        );
        assert_eq!(
            String::from_utf8(diagnostics).unwrap(),
            format!("session.list: {failure}\n")
        );
    }
    for language in [
        crate::i18n::Language::Simplified,
        crate::i18n::Language::Traditional,
    ] {
        crate::i18n::activate(Some(language));
        let message = describe_error("prompt.submit", &ClientError::Timeout);
        assert!(!message.is_ascii() && !message.contains("prompt.submit"));
    }
    crate::i18n::activate(None);
}

#[tokio::test]
async fn every_profile_bound_call_names_its_profile() {
    let root = tempfile::tempdir().unwrap();
    let origin = "https://stock.example".to_owned();
    let conn = Connection::new(
        root.path().to_owned(),
        Route::Remote {
            profile: Some("worker".into()),
            origin: origin.clone(),
            stock_base: Some(origin),
            token: "fixture".into(),
            binding: "fixture".into(),
            tls_ca: None,
            tls_pin: None,
        },
        Config::default(),
    );
    for method in [
        "session.list",
        "session.create",
        "session.resume",
        "prompt.submit",
        "approval.respond",
        "session.interrupt",
        "session.title",
        "file.attach",
        "session.history",
        "groups.list",
        "groups.open",
        "groups.create",
        "groups.update",
        "groups.delete",
        "bots.list",
        "bots.open",
    ] {
        let mut params = json!({"session_id":"s"});
        conn.address_profile(method, &mut params);
        assert_eq!(
            params["profile"], "worker",
            "{method} must name its profile"
        );
    }
    for method in [
        "session.mutate",
        "session.context.refresh",
        "groups.list_all",
    ] {
        let mut params = json!({"session_id":"s"});
        conn.address_profile(method, &mut params);
        assert!(
            params.get("profile").is_none(),
            "{method} does not declare profile"
        );
    }
}

#[test]
fn a_profile_less_route_keeps_the_view_key_it_wrote_before_profiles_existed() {
    let route = |profile: Option<&str>| Route::Remote {
        origin: "https://host".into(),
        stock_base: None,
        profile: profile.map(str::to_owned),
        token: "t".into(),
        binding: "b".into(),
        tls_ca: None,
        tls_pin: None,
    };
    assert_eq!(
        route(None).view_key().unwrap(),
        format!("{}:{}:{}", 12, "https://host", "b"),
        "an existing gateway-views directory keeps its name"
    );
    assert_eq!(
        route(Some("worker")).view_key().unwrap(),
        format!("{}:{}:{}:worker", 12, "https://host", "b")
    );
    assert_eq!(route(Some("worker")).profile(), Some("worker"));
    assert_eq!(route(None).profile(), None);
}
