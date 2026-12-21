use super::*;
use std::collections::HashMap;

fn lookup<'a>(map: &'a HashMap<&'static str, String>) -> impl Fn(&str) -> Option<&'a str> + Copy {
    move |name: &str| map.get(name).map(String::as_str)
}

#[test]
fn create_rotate_record_delete() {
    let dir = tempfile::tempdir().unwrap();
    let library = Library::open(dir.path()).unwrap();
    let hook = library
        .create_webhook(Webhook {
            name: "GitHub Push".into(),
            prompt: "Summarize".into(),
            events: vec!["push".into()],
            signature: SignatureScheme::Github,
            ..Default::default()
        })
        .unwrap();
    assert_eq!(hook.name, "github-push");
    assert_eq!(hook.secret.len(), 48);
    assert_eq!(hook.signature, SignatureScheme::Github);
    assert!(
        library
            .create_webhook(Webhook {
                name: "github-push".into(),
                ..Default::default()
            })
            .is_err(),
        "names are unique"
    );
    let rotated = library.rotate_webhook_secret("github-push").unwrap();
    assert_ne!(rotated.secret, hook.secret);
    assert_eq!(rotated.secret.len(), 48);
    assert!(library.rotate_webhook_secret("missing").is_err());
    library
        .record_delivery(
            "github-push",
            Delivery {
                at: "now".into(),
                event: "push".into(),
                status: "received".into(),
                id: Some("d-rot".into()),
            },
            Some("s1".into()),
        )
        .unwrap();
    let saved = &library.webhooks().unwrap()[0];
    assert_eq!(
        (saved.deliveries.len(), saved.session_id.as_deref()),
        (1, Some("s1"))
    );
    library
        .set_webhook_signature("github-push", SignatureScheme::Linear)
        .unwrap();
    let edited = &library.webhooks().unwrap()[0];
    assert_eq!(edited.signature, SignatureScheme::Linear);
    assert_eq!(edited.secret, rotated.secret);
    assert_eq!(edited.session_id.as_deref(), Some("s1"));
    assert_eq!(edited.deliveries.len(), 1);
    let sub_id = hook.subscription_id().to_owned();
    assert_eq!(rotated.subscription_id(), sub_id);
    assert_eq!(sub_id, hook.id);
    assert_eq!(
        Webhook {
            created_at: "legacy-date".into(),
            ..Default::default()
        }
        .subscription_id(),
        "legacy-date"
    );
    assert_eq!(
        Webhook {
            secret: "fixture-only".into(),
            ..Default::default()
        }
        .subscription_id(),
        "fixture-only"
    );
    let rotated_again = library.rotate_webhook_secret("github-push").unwrap();
    assert_ne!(rotated_again.secret, rotated.secret);
    library
        .update_delivery_status("github-push", &sub_id, "d-rot", "ran (complete)")
        .unwrap();
    assert_eq!(
        library.webhooks().unwrap()[0].deliveries[0].status,
        "ran (complete)"
    );
    library.set_webhook_enabled("github-push", false).unwrap();
    assert!(!library.webhooks().unwrap()[0].enabled);
    library.delete_webhook("github-push").unwrap();
    assert!(library.webhooks().unwrap().is_empty());
    let replacement = library
        .create_webhook(Webhook {
            name: "github-push".into(),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(replacement.signature, SignatureScheme::Generic);
    assert_ne!(replacement.secret, rotated_again.secret);
    assert_ne!(replacement.subscription_id(), sub_id);
    library
        .record_delivery(
            "github-push",
            Delivery {
                at: "later".into(),
                event: "push".into(),
                status: "received".into(),
                id: Some("d-rot".into()),
            },
            None,
        )
        .unwrap();
    library
        .update_delivery_status("github-push", &sub_id, "d-rot", "stale")
        .unwrap();
    assert_eq!(
        library.webhooks().unwrap()[0].deliveries[0].status,
        "received"
    );
    assert!(
        library
            .record_delivery_checked(
                "github-push",
                &rotated_again.secret,
                Delivery {
                    at: "later".into(),
                    event: "push".into(),
                    status: "received".into(),
                    id: Some("old".into())
                },
                Some("old-session".into())
            )
            .is_err()
    );
    assert!(library.webhooks().unwrap()[0].session_id.is_none());
}

#[test]
fn burst_receipts_only_settle_the_matching_subscription_group_and_generation() {
    let dir = tempfile::tempdir().unwrap();
    let library = Library::open(dir.path()).unwrap();
    let hook = library
        .create_webhook(Webhook {
            name: "main".into(),
            ..Default::default()
        })
        .unwrap();
    let other = library
        .create_webhook(Webhook {
            name: "other".into(),
            ..Default::default()
        })
        .unwrap();
    let add = |route: &Webhook, group, id, now| {
        library.upsert_pending_coalesced(
            &route.name,
            &route.secret,
            group,
            id,
            "push".into(),
            serde_json::json!({}),
            b"{}",
            None,
            "now".into(),
            now,
        )
    };
    let (first, retry) = add(&hook, "a", "a1", 1).unwrap();
    assert!(!retry);
    assert_eq!(first.count, 1);
    let (independent, retry) = add(&hook, "b", "b1", 2).unwrap();
    assert!(!retry);
    let (burst, retry) = add(&hook, "a", "a2", 3).unwrap();
    assert!(!retry);
    assert_eq!(burst.count, 2);
    assert_eq!(burst.seen_ids, ["a1", "a2"]);
    let (same, retry) = add(&hook, "a", "a1", 4).unwrap();
    assert!(retry);
    assert_eq!((same.generation, same.last_at_ms), (burst.generation, 3));
    add(&other, "a", "other-a", 1).unwrap();
    assert!(
        add(
            &Webhook {
                secret: other.secret.clone(),
                ..hook.clone()
            },
            "a",
            "refused",
            4
        )
        .is_err()
    );

    let current = || {
        library
            .webhooks()
            .unwrap()
            .into_iter()
            .find(|row| row.name == hook.name)
            .unwrap()
    };
    let finalize = |route: &str,
                    subscription: &str,
                    key: &str,
                    generation,
                    id: &str,
                    count,
                    seen: &[String]| {
        library
            .finalize_coalesced_group(route, subscription, key, generation, "run", id, count, seen)
            .unwrap();
    };
    for (route, subscription) in [
        (&hook.name, other.subscription_id()),
        (&other.name, hook.subscription_id()),
    ] {
        finalize(
            route,
            subscription,
            "a",
            burst.generation,
            "a2",
            2,
            &burst.seen_ids,
        );
        library
            .clear_pending_coalesced(route, subscription, "a", burst.generation)
            .unwrap();
    }
    assert!(
        library
            .webhooks()
            .unwrap()
            .iter()
            .all(|row| row.bindings.is_empty())
    );
    assert_eq!(current().pending_coalesced.len(), 2);

    let prior = |id: &str, chat: &str| {
        library
            .record_delivery(
                &hook.name,
                Delivery {
                    at: "now".into(),
                    event: "push".into(),
                    status: "received".into(),
                    id: Some(id.into()),
                },
                Some(chat.into()),
            )
            .unwrap();
    };
    prior("a1", "prior-chat");
    prior("a2", "run");
    prior("unrelated", "elsewhere");
    finalize(
        &hook.name,
        hook.subscription_id(),
        "a",
        first.generation,
        "a2",
        2,
        &burst.seen_ids,
    );
    assert_eq!(
        current().pending_coalesced.len(),
        2,
        "a stale settlement keeps the current group"
    );
    finalize(
        &hook.name,
        hook.subscription_id(),
        "a",
        burst.generation,
        "a2",
        2,
        &burst.seen_ids,
    );

    let saved = current();
    assert_eq!(saved.pending_coalesced.len(), 1);
    assert_eq!(saved.pending_coalesced[0].group_key, "b");
    assert_eq!(saved.bindings.len(), 3);
    let binding = |id| {
        saved
            .bindings
            .iter()
            .find(|binding| binding.delivery == id)
            .unwrap()
    };
    assert_eq!(binding("a1").chat, "run");
    assert_eq!(binding("a1").superseded_by.as_deref(), Some("a2"));
    assert_eq!(binding("a2").coalesced_count, Some(2));
    assert_eq!(binding("a2").superseded_by, None);
    assert_eq!(binding("unrelated").coalesced_count, None);

    let mut later = (0..=MAX_BINDINGS)
        .map(|index| Binding {
            delivery: format!("later-{index}"),
            chat: "later-chat".into(),
            coalesced_count: None,
            superseded_by: None,
        })
        .collect::<Vec<_>>();
    later.extend(saved.bindings);
    retain_delivery_bindings(&mut later);
    assert_eq!(later.len(), MAX_BINDINGS + 2);
    assert!(
        later
            .iter()
            .any(|binding| binding.delivery == "a2" && binding.coalesced_count == Some(2))
    );
    assert!(
        later
            .iter()
            .any(|binding| binding.delivery == "a1"
                && binding.superseded_by.as_deref() == Some("a2"))
    );

    finalize(
        &hook.name,
        hook.subscription_id(),
        "b",
        independent.generation,
        "b1",
        1,
        &independent.seen_ids,
    );
    let saved = current();
    assert!(saved.pending_coalesced.is_empty());
    assert_eq!(
        saved
            .bindings
            .iter()
            .find(|binding| binding.delivery == "b1")
            .unwrap()
            .coalesced_count,
        None
    );
    let (again, _) = add(&hook, "a", "next", 5).unwrap();
    let (keep, _) = add(&hook, "b", "keep", 5).unwrap();
    library
        .clear_pending_coalesced(&hook.name, hook.subscription_id(), "a", keep.generation)
        .unwrap();
    assert_eq!(current().pending_coalesced.len(), 2);
    library
        .clear_pending_coalesced(&hook.name, hook.subscription_id(), "a", again.generation)
        .unwrap();
    assert_eq!(
        current()
            .pending_coalesced
            .iter()
            .map(|group| group.group_key.as_str())
            .collect::<Vec<_>>(),
        ["b"]
    );
}

#[test]
fn coalesce_validation_and_key_resolution() {
    let dir = tempfile::tempdir().unwrap();
    let library = Library::open(dir.path()).unwrap();
    assert!(
        library
            .create_webhook(Webhook {
                name: "bad-deliver-only".into(),
                deliver_only: true,
                coalesce: Some(CoalesceConfig {
                    key: "pr.number".into(),
                    window_seconds: 1.0,
                    max_wait_seconds: 5.0
                }),
                ..Default::default()
            })
            .is_err()
    );
    assert!(
        library
            .create_webhook(Webhook {
                name: "bad-key".into(),
                coalesce: Some(CoalesceConfig {
                    key: "   ".into(),
                    window_seconds: 1.0,
                    max_wait_seconds: 5.0
                }),
                ..Default::default()
            })
            .is_err()
    );
    assert!(
        library
            .create_webhook(Webhook {
                name: "bad-window".into(),
                coalesce: Some(CoalesceConfig {
                    key: "id".into(),
                    window_seconds: 0.0,
                    max_wait_seconds: 5.0
                }),
                ..Default::default()
            })
            .is_err()
    );
    assert!(
        library
            .create_webhook(Webhook {
                name: "bad-max-wait".into(),
                coalesce: Some(CoalesceConfig {
                    key: "id".into(),
                    window_seconds: 1.0,
                    max_wait_seconds: -1.0
                }),
                ..Default::default()
            })
            .is_err()
    );
    assert!(
        CoalesceConfig {
            key: "id".into(),
            window_seconds: f64::INFINITY,
            max_wait_seconds: 5.0
        }
        .validate()
        .is_err()
    );
    assert!(
        CoalesceConfig {
            key: "id".into(),
            window_seconds: 1.0,
            max_wait_seconds: f64::NAN
        }
        .validate()
        .is_err()
    );
    let parsed: CoalesceConfig = serde_json::from_str(r#"{"key":"id"}"#).unwrap();
    assert_eq!(
        (parsed.window_seconds, parsed.max_wait_seconds),
        (30.0, 300.0)
    );
    let payload = serde_json::json!({"repository": {"full_name": "acme/mercury", "empty": ""}, "pull_request": {"number": 42, "draft": false}});
    let cfg = |key: &str| CoalesceConfig {
        key: key.into(),
        window_seconds: 1.0,
        max_wait_seconds: 5.0,
    };
    assert_eq!(
        cfg("pull_request.number").resolve_key(&payload, "pull_request"),
        Some("42".into())
    );
    assert_eq!(
        cfg("{event}:{pull_request.number}").resolve_key(&payload, "pull_request"),
        Some("pull_request:42".into())
    );
    assert_eq!(
        cfg("{event}:{pull_request.number}").resolve_key(&payload, ""),
        None
    );
    assert_eq!(
        cfg("repository.empty").resolve_key(&payload, "pull_request"),
        None
    );
    assert_eq!(
        cfg("{repository.full_name}#{pull_request.number}:{pull_request.draft}")
            .resolve_key(&payload, "pull_request"),
        Some("acme/mercury#42:false".into())
    );
    assert_eq!(
        cfg("{repository.full_name}#{issue.number}").resolve_key(&payload, "pull_request"),
        None
    );
    assert_eq!(
        cfg("{repository.full_name").resolve_key(&payload, "pull_request"),
        None
    );
    assert_eq!(cfg("{}").resolve_key(&payload, "pull_request"), None);
    assert_eq!(
        cfg("pull_request").resolve_key(&payload, "pull_request"),
        None
    );
}

#[test]
fn verify_generic_v2_standard_and_provider_schemes() {
    let secret = "route-secret-1234";
    let body = br#"{"ref":"main"}"#;
    let now = 1_700_000_500;

    let mut h = HashMap::new();
    h.insert("x-webhook-timestamp", now.to_string());
    h.insert("x-webhook-signature-v2", sign_v2(secret, now, body));
    assert_eq!(
        verify_request(SignatureScheme::Generic, secret, body, now, lookup(&h)),
        Ok(None)
    );
    assert_eq!(
        verify_request(
            SignatureScheme::Generic,
            secret,
            body,
            now + 300,
            lookup(&h)
        ),
        Ok(None)
    );
    assert_eq!(
        verify_request(
            SignatureScheme::Generic,
            secret,
            body,
            now - 300,
            lookup(&h)
        ),
        Ok(None)
    );
    assert_eq!(
        verify_request(
            SignatureScheme::Generic,
            secret,
            body,
            now + 301,
            lookup(&h)
        ),
        Err(VerifyFailure::ExpiredTimestamp)
    );
    assert_eq!(
        verify_request(
            SignatureScheme::Generic,
            secret,
            body,
            now - 301,
            lookup(&h)
        ),
        Err(VerifyFailure::ExpiredTimestamp)
    );
    assert_eq!(
        verify_request(
            SignatureScheme::Generic,
            secret,
            b"tampered",
            now,
            lookup(&h)
        ),
        Err(VerifyFailure::InvalidSignature)
    );
    assert_eq!(
        verify_request(SignatureScheme::Github, secret, body, now, lookup(&h)),
        Err(VerifyFailure::SchemeMismatch)
    );
    h.remove("x-webhook-timestamp");
    h.insert("x-webhook-signature", sign_linear(secret, body));
    assert_eq!(
        verify_request(SignatureScheme::Generic, secret, body, now, lookup(&h)),
        Err(VerifyFailure::MissingTimestamp)
    );

    let mut mercury = HashMap::new();
    mercury.insert("x-hermes-timestamp", now.to_string());
    mercury.insert(
        "x-hermes-signature",
        format!("sha256={}", sign_v2(secret, now, body)),
    );
    assert_eq!(
        verify_request(
            SignatureScheme::Generic,
            secret,
            body,
            now,
            lookup(&mercury)
        ),
        Ok(None)
    );
    assert_eq!(
        verify_request(SignatureScheme::Linear, secret, body, now, lookup(&mercury)),
        Err(VerifyFailure::SchemeMismatch)
    );
    mercury.remove("x-hermes-timestamp");
    assert_eq!(
        verify_request(
            SignatureScheme::Generic,
            secret,
            body,
            now,
            lookup(&mercury)
        ),
        Err(VerifyFailure::ObsoleteV1)
    );
    let mut v1 = HashMap::new();
    v1.insert("x-webhook-signature", sign_linear(secret, body));
    assert_eq!(
        verify_request(SignatureScheme::Generic, secret, body, now, lookup(&v1)),
        Err(VerifyFailure::ObsoleteV1)
    );

    let whsec = format!(
        "whsec_{}",
        base64::engine::general_purpose::STANDARD.encode(b"super-secret-bytes")
    );
    let std_sig = sign_standard(&whsec, "msg_1", now, body).unwrap();
    let unknown_version = std_sig.replacen("v1,", "v2,", 1);
    assert!(timestamp_fresh(&now.to_string(), now, 0));
    assert_eq!(decode_hex(""), None);
    assert_eq!(decode_hex("abb"), None);
    assert_eq!(
        verify_standard(&whsec, "msg_1", &now.to_string(), "", body, now),
        Err(VerifyFailure::InvalidSignature)
    );
    assert_eq!(
        verify_standard(
            &whsec,
            "msg_1",
            &now.to_string(),
            &unknown_version,
            body,
            now
        ),
        Err(VerifyFailure::InvalidSignature)
    );
    let mut svix = HashMap::new();
    svix.insert("svix-id", "msg_1".into());
    svix.insert("svix-timestamp", now.to_string());
    svix.insert("svix-signature", format!("v1,invalid {std_sig} v2,ignored"));
    assert_eq!(
        verify_request(SignatureScheme::Generic, &whsec, body, now, lookup(&svix)),
        Ok(Some("msg_1".into()))
    );
    assert_eq!(
        verify_request(
            SignatureScheme::Generic,
            &whsec,
            b"changed body",
            now,
            lookup(&svix)
        ),
        Err(VerifyFailure::InvalidSignature)
    );
    assert_eq!(
        verify_request(SignatureScheme::Gitlab, &whsec, body, now, lookup(&svix)),
        Ok(Some("msg_1".into()))
    );
    assert_eq!(
        verify_request(SignatureScheme::Github, &whsec, body, now, lookup(&svix)),
        Err(VerifyFailure::SchemeMismatch)
    );
    assert_eq!(
        verify_request(
            SignatureScheme::Generic,
            &whsec,
            body,
            now + 301,
            lookup(&svix)
        ),
        Err(VerifyFailure::ExpiredTimestamp)
    );
    let zero_whsec = format!(
        "whsec_{}",
        base64::engine::general_purpose::STANDARD.encode([0u8; 16])
    );
    assert!(sign_standard(&zero_whsec, "msg_1", now, body).is_err());
    assert_eq!(
        verify_request(
            SignatureScheme::Generic,
            &zero_whsec,
            body,
            now,
            lookup(&svix)
        ),
        Err(VerifyFailure::InvalidSignature)
    );
    assert!(sign_standard("whsec_!!!", "msg_1", now, body).is_err());
    for (name, value, failure) in [
        ("svix-id", "msg_1".into(), VerifyFailure::MissingTimestamp),
        (
            "svix-timestamp",
            now.to_string(),
            VerifyFailure::InvalidSignature,
        ),
        ("svix-signature", std_sig, VerifyFailure::MissingTimestamp),
    ] {
        let partial_svix = HashMap::from([(name, value)]);
        assert_eq!(
            verify_request(
                SignatureScheme::Generic,
                &whsec,
                body,
                now,
                lookup(&partial_svix)
            ),
            Err(failure),
            "{name} alone"
        );
    }
    let raw_std_sig = sign_standard(secret, "wh_2", now, body).unwrap();
    let mut std_h = HashMap::new();
    std_h.insert("webhook-id", "wh_2".into());
    std_h.insert("webhook-timestamp", now.to_string());
    std_h.insert("webhook-signature", raw_std_sig);
    assert_eq!(
        verify_request(SignatureScheme::Generic, secret, body, now, lookup(&std_h)),
        Ok(Some("wh_2".into()))
    );
    std_h.remove("webhook-timestamp");
    assert_eq!(
        verify_request(SignatureScheme::Generic, secret, body, now, lookup(&std_h)),
        Err(VerifyFailure::MissingTimestamp)
    );
    std_h.insert("webhook-timestamp", now.to_string());
    std_h.remove("webhook-id");
    assert_eq!(
        verify_request(SignatureScheme::Generic, secret, body, now, lookup(&std_h)),
        Err(VerifyFailure::InvalidSignature)
    );

    let mut gh = HashMap::new();
    gh.insert("x-hub-signature-256", sign_github(secret, body));
    assert_eq!(
        verify_request(SignatureScheme::Github, secret, body, now, lookup(&gh)),
        Ok(None)
    );
    assert_eq!(
        verify_request(SignatureScheme::Generic, secret, body, now, lookup(&gh)),
        Err(VerifyFailure::SchemeMismatch)
    );
    gh.insert("x-hub-signature-256", sign_linear(secret, body));
    assert_eq!(
        verify_request(SignatureScheme::Github, secret, body, now, lookup(&gh)),
        Err(VerifyFailure::InvalidSignature)
    );

    let mut gl = HashMap::new();
    gl.insert("webhook-id", "gl-1".into());
    gl.insert("webhook-timestamp", now.to_string());
    gl.insert("x-gitlab-token", secret.into());
    assert_eq!(
        verify_request(SignatureScheme::Gitlab, secret, body, now, lookup(&gl)),
        Ok(None)
    );
    assert_eq!(
        verify_request(SignatureScheme::Generic, secret, body, now, lookup(&gl)),
        Err(VerifyFailure::SchemeMismatch)
    );
    gl.insert("x-gitlab-token", "wrong".into());
    assert_eq!(
        verify_request(SignatureScheme::Gitlab, secret, body, now, lookup(&gl)),
        Err(VerifyFailure::InvalidSignature)
    );

    let mut lin = HashMap::new();
    lin.insert("linear-signature", sign_linear(secret, body));
    assert_eq!(
        verify_request(SignatureScheme::Linear, secret, body, now, lookup(&lin)),
        Ok(None)
    );
    assert_eq!(
        verify_request(SignatureScheme::Generic, secret, body, now, lookup(&lin)),
        Err(VerifyFailure::SchemeMismatch)
    );
    lin.insert("linear-signature", "zz".into());
    assert_eq!(
        verify_request(SignatureScheme::Linear, secret, body, now, lookup(&lin)),
        Err(VerifyFailure::InvalidSignature)
    );
    lin.insert("linear-signature", "abc".into());
    assert_eq!(
        verify_request(SignatureScheme::Linear, secret, body, now, lookup(&lin)),
        Err(VerifyFailure::InvalidSignature)
    );

    let empty = HashMap::new();
    assert_eq!(
        verify_request(SignatureScheme::Generic, "   ", body, now, lookup(&empty)),
        Err(VerifyFailure::MissingSecret)
    );
    assert_eq!(
        verify_request(SignatureScheme::Generic, secret, body, now, lookup(&empty)),
        Err(VerifyFailure::MissingSignature)
    );
    assert!(!timestamp_fresh("1000.5", 1000, 300));
    assert!(!timestamp_fresh("1000", 1000, -1));
    assert_eq!(
        SignatureScheme::ALL.map(SignatureScheme::label),
        ["Generic V2", "GitHub", "GitLab", "Linear"]
    );
}

#[test]
fn declarative_filters_cover_operators_and_combinators() {
    let payload = serde_json::json!({"ref": "refs/heads/main", "payload": {"labels": ["mercury", "urgent"], "meta": {"owner": "ops"}, "priority": 4}, "items": [{"id": "first"}]});
    let mut headers = HashMap::new();
    headers.insert("x-source", "ci-bot".into());
    let approved_item = WebhookFilter {
        field: Some("items.0.id".into()),
        in_values: Some(vec![
            serde_json::json!("first"),
            serde_json::json!("second"),
        ]),
        ..Default::default()
    };
    let filters = vec![
        WebhookFilter {
            field: Some("ref".into()),
            equals: Some(serde_json::json!("refs/heads/main")),
            ..Default::default()
        },
        WebhookFilter {
            field: Some("payload.labels".into()),
            contains: Some(serde_json::json!("mercury")),
            ..Default::default()
        },
        WebhookFilter {
            field: Some("payload.meta".into()),
            contains: Some(serde_json::json!("owner")),
            ..Default::default()
        },
        approved_item.clone(),
        WebhookFilter {
            field: Some("headers.X-Source".into()),
            contains: Some(serde_json::json!("ci-")),
            ..Default::default()
        },
        WebhookFilter {
            field: Some("event".into()),
            not_equals: Some(serde_json::json!("deleted")),
            ..Default::default()
        },
        WebhookFilter {
            field: Some("absent.path".into()),
            missing: Some(true),
            ..Default::default()
        },
        WebhookFilter {
            all: Some(vec![WebhookFilter {
                any: Some(vec![
                    WebhookFilter {
                        field: Some("payload.priority".into()),
                        equals: Some(serde_json::json!(1)),
                        ..Default::default()
                    },
                    WebhookFilter {
                        not: Some(Box::new(WebhookFilter {
                            field: Some("payload.priority".into()),
                            exists: Some(false),
                            ..Default::default()
                        })),
                        ..Default::default()
                    },
                ]),
                ..Default::default()
            }]),
            ..Default::default()
        },
    ];
    assert!(filters_match(&filters, &payload, "push", lookup(&headers)));
    assert!(!filters_match(
        &filters,
        &payload,
        "deleted",
        lookup(&headers)
    ));
    let unlisted = serde_json::json!({"items": [{"id": "third"}]});
    assert!(!filters_match(
        &[approved_item],
        &unlisted,
        "push",
        lookup(&headers)
    ));
    assert_eq!(
        resolve_filter_field("event_type", &payload, "push", lookup(&headers)),
        Some(serde_json::json!("push"))
    );
    assert!(!value_contains(
        &payload["payload"]["labels"],
        &serde_json::json!("missing")
    ));
    let flat = serde_json::json!({"ref": "refs/heads/main", "count": 42});
    assert!(filters_match(
        &[
            WebhookFilter {
                field: Some("payload.ref".into()),
                equals: Some(serde_json::json!("refs/heads/main")),
                ..Default::default()
            },
            WebhookFilter {
                field: Some("count".into()),
                contains: Some(serde_json::json!("4")),
                ..Default::default()
            },
        ],
        &flat,
        "push",
        lookup(&headers)
    ));
    assert!(!filters_match(
        &[WebhookFilter {
            field: Some("ref".into()),
            equals: Some(serde_json::json!("refs/heads/other")),
            ..Default::default()
        }],
        &payload,
        "push",
        lookup(&headers)
    ));
    assert!(!filters_match(
        &[WebhookFilter {
            field: Some("ref".into()),
            ..Default::default()
        }],
        &payload,
        "push",
        lookup(&headers)
    ));

    // Explicit JSON null predicates survive serialization round-trips distinct from omitted predicates.
    let null_eq: WebhookFilter =
        serde_json::from_str(r#"{"field":"deleted_at","equals":null}"#).unwrap();
    assert_eq!(null_eq.equals, Some(Value::Null));
    let round_trip: WebhookFilter =
        serde_json::from_str(&serde_json::to_string(&null_eq).unwrap()).unwrap();
    assert_eq!(round_trip.equals, Some(Value::Null));
    let null_ne: WebhookFilter =
        serde_json::from_str(r#"{"field":"deleted_at","not_equals":null}"#).unwrap();
    assert_eq!(null_ne.not_equals, Some(Value::Null));
    let active = serde_json::json!({"deleted_at": null});
    let deleted = serde_json::json!({"deleted_at": "2026-01-01"});
    assert!(filters_match(
        &[round_trip.clone()],
        &active,
        "push",
        lookup(&headers)
    ));
    assert!(!filters_match(
        &[round_trip],
        &deleted,
        "push",
        lookup(&headers)
    ));
    assert!(!filters_match(
        &[null_ne.clone()],
        &active,
        "push",
        lookup(&headers)
    ));
    assert!(filters_match(
        &[null_ne],
        &deleted,
        "push",
        lookup(&headers)
    ));
}
#[test]
fn concurrent_subscription_creates_preserve_all_rows() {
    let dir = tempfile::tempdir().unwrap();
    let library = Library::open(dir.path()).unwrap();
    let barrier = std::sync::Arc::new(std::sync::Barrier::new(8));
    let threads: Vec<_> = (0..8)
        .map(|i| {
            let library = library.clone();
            let barrier = barrier.clone();
            std::thread::spawn(move || {
                barrier.wait();
                library
                    .create_webhook(Webhook {
                        name: format!("hook-{i}"),
                        ..Default::default()
                    })
                    .unwrap();
            })
        })
        .collect();
    for thread in threads {
        thread.join().unwrap();
    }
    assert_eq!(library.webhooks().unwrap().len(), 8);
}
