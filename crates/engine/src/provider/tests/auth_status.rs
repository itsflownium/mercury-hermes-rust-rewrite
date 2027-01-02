use super::*;

/// A wrapped upstream refusal never redeems the single-use refresh token; a real rejection does.
#[tokio::test]
async fn a_wrapped_upstream_401_does_not_refresh_the_saved_login() {
    for (message, expected_kind, retries) in [
        (
            "401: authentication failed (503): {\"error\":\"Too many concurrent requests\"}",
            FailureKind::Transient,
            2,
        ),
        (
            "authentication failed (status=429): Too many requests",
            FailureKind::RateLimit,
            1,
        ),
        (
            "401: Too many concurrent requests",
            FailureKind::Transient,
            2,
        ),
    ] {
        let attempts = Arc::new(AtomicUsize::new(0));
        let observed = attempts.clone();
        let router = Router::new().route(
            "/v1/chat/completions",
            post(move || {
                observed.fetch_add(1, Ordering::SeqCst);
                let body = json!({"error":{"message": message}});
                async move { (StatusCode::UNAUTHORIZED, Json(body)) }
            }),
        );
        let (base, server) = serve(router).await;
        let refreshes = Arc::new(AtomicUsize::new(0));
        let provider = Provider::new(Config {
            api_key: OLD_KEY.into(),
            ..config(format!("{base}/v1"))
        })
        .unwrap()
        .with_renewal(Some(managed_fixture(refreshes.clone())));
        let error = provider
            .stream(user_messages(), |_| Ok(()))
            .await
            .unwrap_err();
        let failure = error.downcast_ref::<ProviderFailure>().unwrap();
        assert_eq!(failure.kind, expected_kind, "{message}");
        assert_eq!(
            failure.status,
            Some(StatusCode::UNAUTHORIZED),
            "the HTTP status stays diagnostic"
        );
        assert_eq!(refreshes.load(Ordering::SeqCst), 0, "{message}");
        assert_eq!(attempts.load(Ordering::SeqCst), retries, "{message}");
        assert!(can_fallback(&error), "{message}");
        server.abort();
    }
}

/// A 401 whose body rejects the credential still renews once, as before.
#[tokio::test]
async fn a_plain_401_still_refreshes_the_saved_login() {
    let router = Router::new().route(
        "/v1/chat/completions",
        post(|| async {
            (
                StatusCode::UNAUTHORIZED,
                Json(json!({"error":{"message":"Invalid API key"}})),
            )
        }),
    );
    let (base, server) = serve(router).await;
    let refreshes = Arc::new(AtomicUsize::new(0));
    let provider = Provider::new(Config {
        api_key: OLD_KEY.into(),
        ..config(format!("{base}/v1"))
    })
    .unwrap()
    .with_renewal(Some(managed_fixture(refreshes.clone())));
    let error = provider
        .stream(user_messages(), |_| Ok(()))
        .await
        .unwrap_err();
    assert_eq!(
        error.downcast_ref::<ProviderFailure>().unwrap().kind,
        FailureKind::Authentication
    );
    assert_eq!(refreshes.load(Ordering::SeqCst), 1);
    server.abort();
}
