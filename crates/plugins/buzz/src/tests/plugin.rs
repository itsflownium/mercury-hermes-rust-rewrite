use crate::nostr::{self, Signer};
use crate::tests::fixture::{
    CliFixture, RelayFixture, disable_buzz_package, install_buzz_package, write_buzz_catalog_only,
};
use mercury_gateway_core::{
    RunningGateway,
    messaging::{
        EnrollmentCredential,
        test_support::{Model, dispatch},
    },
};
use serde_json::{Value, json};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio_util::sync::CancellationToken;

const BOT_SECRET: &str = "0000000000000000000000000000000000000000000000000000000000000003";
const ALICE_SECRET: &str = "1111111111111111111111111111111111111111111111111111111111111111";
const BOB_SECRET: &str = "2222222222222222222222222222222222222222222222222222222222222222";

fn signer(secret: &str) -> Signer {
    Signer::from_secret(secret).unwrap()
}

fn bot_pubkey() -> String {
    signer(BOT_SECRET).public_key()
}

fn alice_pubkey() -> String {
    signer(ALICE_SECRET).public_key()
}

fn bob_pubkey() -> String {
    signer(BOB_SECRET).public_key()
}

fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64
}

fn signed_event(
    secret: &str,
    kind: u64,
    tags: Vec<Vec<&str>>,
    content: &str,
    created_at: i64,
) -> Value {
    let tags = tags
        .into_iter()
        .map(|tag| tag.into_iter().map(str::to_owned).collect())
        .collect();
    let event = signer(secret)
        .sign_event(created_at, kind, tags, content.to_owned())
        .unwrap();
    serde_json::to_value(event).unwrap()
}

fn event_id(event: &Value) -> String {
    event["id"].as_str().unwrap().to_owned()
}

fn channel_event(secret: &str, channel: &str, content: &str, created_at: i64) -> Value {
    signed_event(
        secret,
        nostr::CHAT_KIND,
        vec![vec!["h", channel], vec!["p", &bot_pubkey()]],
        content,
        created_at,
    )
}

#[test]
fn foreign_channel_events_cannot_move_the_checkpoint() {
    let event = channel_event(ALICE_SECRET, "one", "in scope", 1);
    let other = channel_event(ALICE_SECRET, "two", "out of scope", 100);
    let results = crate::transport::verified_events(vec![other, event.clone()], "one");
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].id, event_id(&event));
}

fn dm_event(secret: &str, dm: &str, content: &str, created_at: i64) -> Value {
    signed_event(
        secret,
        nostr::CHAT_KIND,
        vec![vec!["h", dm]],
        content,
        created_at,
    )
}

fn base_settings(relay: &RelayFixture, cli: &CliFixture, transport: &str) -> Value {
    json!({
        "relay_url": relay.origin,
        "pubkey": bot_pubkey(),
        "cli_path": cli.cli_path.to_string_lossy(),
        "transport": transport,
        "poll_interval_ms": 50,
        "fetch_limit": 50,
        "cli_timeout_ms": 3000,
        "watchdog_ms": 5000,
        "access": {
            "users": [alice_pubkey(), bob_pubkey()],
            "operators": [alice_pubkey()],
            "direct_tools": true,
            "rooms": {
                "chan-general": {"mention_required": true, "tools": true}
            },
            "scope": {
                "rooms": {
                    "chan-general": {"turn": {"tools": true, "approval": "off"}}
                }
            }
        }
    })
}

async fn enroll(
    gateway: &RunningGateway,
    cli: &CliFixture,
    relay: &RelayFixture,
    name: &str,
    transport: &str,
    extra: Value,
) -> Value {
    let mut settings = base_settings(relay, cli, transport);
    if let (Some(base), Some(extra)) = (settings.as_object_mut(), extra.as_object()) {
        for (key, value) in extra {
            base.insert(key.clone(), value.clone());
        }
    }
    dispatch(
        gateway,
        "messaging.profile.buzz.create",
        &json!({"name": name, "settings": settings}),
        true,
    )
    .await
    .unwrap();
    let lease = gateway
        .begin_adapter_enrollment(name, Duration::from_secs(60))
        .await
        .unwrap();
    gateway
        .complete_adapter_enrollment(
            name,
            &lease.id,
            EnrollmentCredential::new(BOT_SECRET.into()).unwrap(),
        )
        .await
        .unwrap();
    wait_status(gateway, |status| {
        status["verification"][name]["ready"] == true
    })
    .await
}

async fn wait_status(gateway: &RunningGateway, predicate: impl Fn(&Value) -> bool) -> Value {
    let mut last = Value::Null;
    tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            let status = gateway.messaging_status().await.unwrap();
            if predicate(&status) {
                return status;
            }
            last = status;
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("Buzz gateway status condition: {last}"))
}

fn input_row<'a>(status: &'a Value, id: &str) -> Option<&'a Value> {
    status["input"]
        .as_array()?
        .iter()
        .find(|row| row["id"] == id)
}

async fn wait_input(gateway: &RunningGateway, id: &str) -> Value {
    wait_status(gateway, |status| {
        input_row(status, id).is_some_and(|row| row["state"] == "done")
    })
    .await
}

async fn wait_sends(cli: &CliFixture, count: usize) {
    tokio::time::timeout(Duration::from_secs(20), async {
        while cli.sends().len() < count {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("Buzz fixture CLI sends");
}

async fn test_model() -> Model {
    Model::new().await.with_stock_adapter(crate::STOCK_ADAPTER)
}

#[test]
fn settings_require_enabled_package_and_valid_origins() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let base = json!({
        "relay_url": "https://relay.example.test",
        "pubkey": bot_pubkey(),
    });
    assert!(crate::configure(root, base.clone()).is_err());
    write_buzz_catalog_only(root);
    assert!(crate::configure(root, base.clone()).is_err());
    install_buzz_package(root, true);
    let configured = crate::configure(root, base.clone()).unwrap();
    let descriptor = configured.factory.descriptor();
    assert!(descriptor.capabilities.attachments);
    assert!(descriptor.capabilities.threads);
    assert!(configured.factory.verification_status().unwrap().is_null());

    for (relay, valid) in [
        ("https://relay.example.test", true),
        ("http://127.0.0.1:8080", true),
        ("http://localhost:8080", true),
        ("http://relay.example.test", false),
        ("http://127.0.0.1", false),
        ("https://relay.example.test/path", false),
        ("https://relay.example.test?x=1", false),
        ("https://user:pass@relay.example.test", false),
        ("ws://relay.example.test", false),
    ] {
        let mut settings = base.clone();
        settings["relay_url"] = json!(relay);
        assert_eq!(crate::configure(root, settings).is_ok(), valid, "{relay}");
    }

    for (extra, valid) in [
        (
            json!({"attachment_hosts": ["https://media.example.test"]}),
            true,
        ),
        (json!({"attachment_hosts": ["media.example.test"]}), true),
        (
            json!({"attachment_hosts": ["http://media.example.test"]}),
            false,
        ),
        (
            json!({"attachment_hosts": ["https://media.example.test/path"]}),
            false,
        ),
        (json!({"channels": ["-bad"]}), false),
        (json!({"poll_interval_ms": 10}), false),
        (json!({"fetch_limit": 0}), false),
        (json!({"auth_tag": ["auth", "x"]}), false),
    ] {
        let mut settings = base.clone();
        for (key, value) in extra.as_object().unwrap() {
            settings[key] = value.clone();
        }
        assert_eq!(crate::configure(root, settings).is_ok(), valid, "{extra}");
    }
    let mut loopback = base.clone();
    loopback["relay_url"] = json!("http://127.0.0.1:8080");
    loopback["attachment_hosts"] = json!(["http://127.0.0.1:9090"]);
    assert!(crate::configure(root, loopback).is_ok());

    let mut changed = base.clone();
    changed["relay_url"] = json!("https://other.example.test");
    assert!(crate::replace_credential(&base, &changed));
    let mut executable = base.clone();
    executable["cli_path"] = json!("another-buzz-cli");
    assert!(crate::replace_credential(&base, &executable));
    let mut unchanged = base.clone();
    unchanged["poll_interval_ms"] = json!(100);
    assert!(!crate::replace_credential(&base, &unchanged));
    let mut tag = base.clone();
    tag["auth_tag"] = json!(["auth", "a", "b", "c"]);
    assert!(crate::replace_credential(&base, &tag));

    disable_buzz_package(root);
    assert!(crate::configure(root, base).is_err());
}

#[tokio::test]
async fn cli_sends_content_through_stdin_without_signing_material_in_arguments() {
    let dir = tempfile::tempdir().unwrap();
    let cli = CliFixture::new(dir.path(), &bot_pubkey());
    cli.add_channel(
        "chan-general",
        "General",
        "",
        &[&bot_pubkey(), &alice_pubkey()],
    );
    let cancel = CancellationToken::new();
    let runner = crate::cli::Cli::new(
        cli.cli_path.to_string_lossy().into_owned(),
        "https://relay.example.test".into(),
        BOT_SECRET.into(),
        Some("[\"auth\",\"a\",\"b\",\"c\"]".into()),
        Duration::from_secs(5),
    );
    let id = runner
        .send("chan-general", "hello", Some("root-id"), None, &cancel)
        .await
        .unwrap();
    assert_eq!(id.len(), 64);
    let calls = cli.calls();
    assert_eq!(calls.len(), 1);
    assert!(!calls[0].key_in_args);
    assert!(calls[0].args.iter().all(|arg| !arg.contains(BOT_SECRET)));
    assert!(calls[0].args.iter().any(|arg| arg == "--content"));
    let sends = cli.sends();
    assert_eq!(sends.len(), 1);
    assert_eq!(sends[0].channel, "chan-general");
    assert_eq!(sends[0].reply_to, "root-id");
    assert_eq!(sends[0].content, "hello");

    let mut output = crate::cli::CliOutput {
        code: Some(1),
        stdout: String::new(),
        stderr: "{\"error\":\"invalid\",\"message\":\"cannot open /secret/path/file.txt\"}".into(),
    };
    let error = crate::cli::failure(&output, Some(std::path::Path::new("/secret/path/file.txt")));
    let crate::cli::CliError::Failed { message, .. } = error else {
        panic!("expected failed CLI error");
    };
    assert!(!message.contains("/secret/path"));
    assert!(message.contains("file.txt"));
    output.code = Some(2);
    output.stderr = "{\"error\":\"rate_limited\",\"message\":\"slow down\"}".into();
    let error = crate::cli::failure(&output, None);
    assert!(error.rate_limited());
}

#[test]
fn media_imeta_requires_allowed_origins_and_exact_metadata() {
    let settings: crate::Settings = serde_json::from_value(json!({
        "relay_url": "https://relay.example.test",
        "pubkey": bot_pubkey(),
        "attachment_hosts": ["https://media.example.test"],
    }))
    .unwrap();
    let allowed = settings.attachment_origins().unwrap();
    let bytes = b"media bytes";
    let sha = nostr::hex_encode(ring::digest::digest(&ring::digest::SHA256, bytes).as_ref());
    let event = signed_event(
        ALICE_SECRET,
        nostr::CHAT_KIND,
        vec![
            vec!["h", "chan-general"],
            vec![
                "imeta",
                "url https://media.example.test/file.png",
                &format!("x {sha}"),
                &format!("size {}", bytes.len()),
                "filename ../file.png",
            ],
        ],
        "see file",
        now_secs(),
    );
    let event = nostr::Event::parse(&event).unwrap();
    let (parsed, rejected) = crate::media::parse_imeta(&event, &allowed, false);
    assert_eq!(rejected, 0);
    assert_eq!(parsed.len(), 1);
    assert_eq!(parsed[0].filename, "file.png");
    assert_eq!(parsed[0].size, bytes.len());

    for bad in [
        "url http://media.example.test/file.png",
        "url https://evil.example.test/file.png",
    ] {
        let event = signed_event(
            ALICE_SECRET,
            nostr::CHAT_KIND,
            vec![
                vec!["h", "chan-general"],
                vec![
                    "imeta",
                    bad,
                    &format!("x {sha}"),
                    &format!("size {}", bytes.len()),
                ],
            ],
            "see file",
            now_secs(),
        );
        let event = nostr::Event::parse(&event).unwrap();
        let (parsed, rejected) = crate::media::parse_imeta(&event, &allowed, false);
        assert!(parsed.is_empty());
        assert_eq!(rejected, 1);
    }
}

#[tokio::test]
async fn poll_discovers_channel_and_dm_and_routes_replies_to_original_destinations() {
    let root = tempfile::tempdir().unwrap();
    install_buzz_package(root.path(), true);
    let cli = CliFixture::new(root.path(), &bot_pubkey());
    cli.add_channel(
        "chan-general",
        "General",
        "",
        &[&bot_pubkey(), &alice_pubkey()],
    );
    cli.add_channel(
        "chan-archive",
        "Archive",
        "",
        &[&bot_pubkey(), &alice_pubkey()],
    );
    cli.update(|state| state.channels[1].archived = true);
    cli.add_dm("dm-alice", &[&bot_pubkey(), &alice_pubkey()]);
    let relay = RelayFixture::start().await;
    let model = test_model().await;
    let gateway = model.gateway(root.path(), vec![]).await;
    let status = enroll(&gateway, &cli, &relay, "buzz-poll", "poll", json!({})).await;
    assert_eq!(
        status["verification"]["buzz-poll"]["package_version"],
        "0.1.0-fixture"
    );
    assert_eq!(status["verification"]["buzz-poll"]["transport"], "poll");
    let channels = status["verification"]["buzz-poll"]["channels"]
        .as_array()
        .unwrap();
    assert!(channels.contains(&json!("chan-general")));
    assert!(!channels.contains(&json!("chan-archive")));
    let dms = status["verification"]["buzz-poll"]["dms"]
        .as_array()
        .unwrap();
    assert!(dms.contains(&json!("dm-alice")));

    let now = now_secs();
    let channel = channel_event(ALICE_SECRET, "chan-general", "hello channel", now);
    let channel_id = event_id(&channel);
    cli.add_event("chan-general", &channel);
    let status = wait_input(&gateway, &channel_id).await;
    let row = input_row(&status, &channel_id).unwrap();
    assert_eq!(row["state"], "done");
    assert!(row["route"].is_string());
    wait_sends(&cli, 1).await;
    let sent = cli.sends().remove(0);
    assert_eq!(sent.channel, "chan-general");
    assert_eq!(sent.reply_to, channel_id);
    assert!(sent.content.contains("answer hello channel"));

    let dm = dm_event(ALICE_SECRET, "dm-alice", "hello dm", now + 1);
    let dm_id = event_id(&dm);
    cli.add_event("dm-alice", &dm);
    wait_input(&gateway, &dm_id).await;
    wait_sends(&cli, 2).await;
    let sent = cli.sends().remove(1);
    assert_eq!(sent.channel, "dm-alice");
    assert_eq!(sent.reply_to, dm_id);
    assert!(sent.content.contains("answer hello dm"));

    let requests = cli.requests();
    assert!(requests.iter().any(|request| {
        request.command == "messages_get"
            && request.channel == "chan-general"
            && request.since.is_some()
    }));
    assert!(
        requests
            .iter()
            .any(|request| { request.command == "messages_get" && request.channel == "dm-alice" })
    );
    cli.remove_channel("chan-general");
    let status = wait_status(&gateway, |status| {
        status["verification"]["buzz-poll"]["channels"]
            .as_array()
            .is_some_and(Vec::is_empty)
    })
    .await;
    assert_eq!(
        status["verification"]["buzz-poll"]["dms"],
        json!(["dm-alice"])
    );
    assert!(cli.calls().iter().all(|call| !call.key_in_args));
    gateway.shutdown().await.unwrap();
}

#[tokio::test]
async fn rejected_nip42_authentication_does_not_mark_the_transport_ready() {
    let root = tempfile::tempdir().unwrap();
    install_buzz_package(root.path(), true);
    let cli = CliFixture::new(root.path(), &bot_pubkey());
    cli.add_channel(
        "chan-general",
        "General",
        "",
        &[&bot_pubkey(), &alice_pubkey()],
    );
    let relay = RelayFixture::start().await;
    relay.set_reject_auth(true);
    let model = test_model().await;
    let gateway = model.gateway(root.path(), vec![]).await;
    let settings = base_settings(&relay, &cli, "websocket");
    dispatch(
        &gateway,
        "messaging.profile.buzz.create",
        &json!({"name": "buzz-auth", "settings": settings}),
        true,
    )
    .await
    .unwrap();
    let lease = gateway
        .begin_adapter_enrollment("buzz-auth", Duration::from_secs(60))
        .await
        .unwrap();
    gateway
        .complete_adapter_enrollment(
            "buzz-auth",
            &lease.id,
            EnrollmentCredential::new(BOT_SECRET.into()).unwrap(),
        )
        .await
        .unwrap();
    let status = wait_status(&gateway, |status| {
        status["connections"].as_array().is_some_and(|rows| {
            rows.iter().any(|row| {
                row["name"] == "buzz-auth"
                    && row["health"] == "credentials"
                    && row["identity"].is_string()
            })
        })
    })
    .await;
    assert_eq!(status["verification"]["buzz-auth"]["ready"], false);
    assert_eq!(relay.auth_events().len(), 0);
    assert!(!relay.auth_failures().is_empty());
    gateway.shutdown().await.unwrap();
}

async fn wait_until(description: &str, mut condition: impl FnMut() -> bool) {
    tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            if condition() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("Buzz fixture condition: {description}"));
}

async fn wait_delivery_count(
    gateway: &RunningGateway,
    state: &str,
    error: Option<&str>,
    minimum: usize,
) -> Value {
    wait_status(gateway, |status| {
        status["deliveries"].as_array().is_some_and(|rows| {
            rows.iter()
                .filter(|row| {
                    row["part_state"] == state
                        && error.is_none_or(|expected| row["error"] == expected)
                })
                .count()
                >= minimum
        })
    })
    .await
}

#[tokio::test]
async fn websocket_authenticates_reconnects_after_missed_events_and_deduplicates() {
    let root = tempfile::tempdir().unwrap();
    install_buzz_package(root.path(), true);
    let cli = CliFixture::new(root.path(), &bot_pubkey());
    cli.add_channel(
        "chan-general",
        "General",
        "",
        &[&bot_pubkey(), &alice_pubkey()],
    );
    cli.add_dm("dm-alice", &[&bot_pubkey(), &alice_pubkey()]);
    let relay = RelayFixture::start().await;
    relay.set_eose(false);
    let model = test_model().await;
    let gateway = model.gateway(root.path(), vec![]).await;
    let status = enroll(&gateway, &cli, &relay, "buzz-ws", "websocket", json!({})).await;
    assert_eq!(status["verification"]["buzz-ws"]["transport"], "websocket");
    assert!(relay.auth_failures().is_empty());
    let auths = relay.auth_events();
    assert_eq!(auths.len(), 1);
    let auth = nostr::Event::parse(&auths[0]).unwrap();
    assert_eq!(auth.kind, nostr::AUTH_KIND);
    assert_eq!(auth.pubkey, bot_pubkey());
    assert_eq!(auth.tag("relay"), Some(relay.ws_url.as_str()));
    assert_eq!(auth.tag("challenge"), Some("challenge-1"));
    auth.verify().unwrap();
    wait_until("initial websocket subscriptions", || {
        relay
            .requests()
            .iter()
            .filter(|request| request.sub_id.starts_with("buzz-"))
            .count()
            >= 3
    })
    .await;
    let requests = relay.requests();
    assert!(requests.iter().any(|request| {
        request.sub_id.starts_with("buzz-")
            && request.filter["#h"] == json!(["chan-general"])
            && request.filter["kinds"]
                .as_array()
                .is_some_and(|kinds| kinds.contains(&json!(nostr::CHAT_KIND)))
    }));
    assert!(requests.iter().any(|request| {
        request.sub_id.starts_with("buzz-") && request.filter["#h"] == json!(["dm-alice"])
    }));
    assert!(requests.iter().any(|request| {
        request.sub_id == "buzz-membership"
            && request.filter["#p"] == json!([bot_pubkey()])
            && request.filter["kinds"]
                .as_array()
                .is_some_and(|kinds| kinds.contains(&json!(nostr::MEMBERSHIP_KINDS[0])))
    }));

    let now = now_secs();
    let first = channel_event(ALICE_SECRET, "chan-general", "hello one", now);
    let first_id = event_id(&first);
    relay.push_event(first);
    wait_input(&gateway, &first_id).await;
    wait_sends(&cli, 1).await;
    let first_send = cli.sends().remove(0);
    assert_eq!(first_send.channel, "chan-general");
    assert_eq!(first_send.reply_to, first_id);
    assert!(first_send.content.contains("answer hello one"));

    relay.disconnect();
    let second = channel_event(ALICE_SECRET, "chan-general", "missed two", now);
    let third = channel_event(BOB_SECRET, "chan-general", "missed three", now);
    let second_id = event_id(&second);
    let third_id = event_id(&third);
    relay.store_event(second.clone());
    relay.store_event(third.clone());
    let mut tampered = channel_event(BOB_SECRET, "chan-general", "tampered", now);
    tampered["content"] = json!("tampered changed after signing");
    let tampered_id = event_id(&tampered);
    relay.store_event(tampered);
    let requests_before = relay.requests().len();

    wait_until("websocket reconnect", || relay.auth_events().len() >= 2).await;
    let auths = relay.auth_events();
    let second_auth = nostr::Event::parse(&auths[1]).unwrap();
    assert_eq!(second_auth.tag("relay"), Some(relay.ws_url.as_str()));
    assert_eq!(second_auth.tag("challenge"), Some("challenge-2"));
    second_auth.verify().unwrap();
    wait_input(&gateway, &second_id).await;
    wait_input(&gateway, &third_id).await;
    wait_sends(&cli, 3).await;
    let sends = cli.sends();
    assert!(
        sends.iter().any(|send| {
            send.reply_to == second_id && send.content.contains("answer missed two")
        })
    );
    assert!(
        sends.iter().any(|send| {
            send.reply_to == third_id && send.content.contains("answer missed three")
        })
    );
    let requests = relay.requests();
    assert!(requests[requests_before..].iter().any(|request| {
        request.filter["#h"] == json!(["chan-general"])
            && request.filter["since"]
                .as_i64()
                .is_some_and(|since| since <= now && since >= now - 1)
    }));
    let status = gateway.messaging_status().await.unwrap();
    assert!(input_row(&status, &tampered_id).is_none());

    let sends_before_duplicate = cli.sends().len();
    relay.push_event(second.clone());
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(cli.sends().len(), sends_before_duplicate);
    let status = gateway.messaging_status().await.unwrap();
    assert_eq!(
        status["input"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|row| row["id"] == second_id)
            .count(),
        1
    );

    let thread_root = channel_event(ALICE_SECRET, "chan-general", "thread root", now + 1);
    let root_id = event_id(&thread_root);
    relay.push_event(thread_root);
    wait_input(&gateway, &root_id).await;
    wait_sends(&cli, 4).await;
    assert!(
        cli.sends()
            .iter()
            .any(|send| send.reply_to == root_id && send.content.contains("answer thread root"))
    );

    let thread_reply = signed_event(
        BOB_SECRET,
        nostr::CHAT_KIND,
        vec![
            vec!["h", "chan-general"],
            vec!["e", &root_id, "", "root"],
            vec!["e", &root_id, "", "reply"],
            vec!["p", &bot_pubkey()],
        ],
        "thread followup",
        now + 2,
    );
    let thread_reply_id = event_id(&thread_reply);
    relay.push_event(thread_reply);
    wait_input(&gateway, &thread_reply_id).await;
    wait_sends(&cli, 5).await;
    assert!(cli.sends().iter().any(|send| {
        send.reply_to == root_id
            && send.content.contains("answer thread followup")
            && send.channel == "chan-general"
    }));

    let fork_a = "a".repeat(64);
    let fork_b = "b".repeat(64);
    let forked = signed_event(
        BOB_SECRET,
        nostr::CHAT_KIND,
        vec![
            vec!["h", "chan-general"],
            vec!["e", &fork_a, "", "root"],
            vec!["e", &fork_b, "", "root"],
            vec!["p", &bot_pubkey()],
        ],
        "forked topology",
        now + 3,
    );
    let forked_id = event_id(&forked);
    relay.push_event(forked);
    wait_input(&gateway, &forked_id).await;
    wait_sends(&cli, 6).await;
    assert!(
        cli.sends()
            .iter()
            .any(|send| send.reply_to == forked_id
                && send.content.contains("answer forked topology"))
    );

    let own_event_id = first_send.event_id.clone();
    let reply_to_own = signed_event(
        BOB_SECRET,
        nostr::CHAT_KIND,
        vec![
            vec!["h", "chan-general"],
            vec!["e", &own_event_id, "", "root"],
        ],
        "reply to bot without mention",
        now + 4,
    );
    let reply_to_own_id = event_id(&reply_to_own);
    relay.push_event(reply_to_own);
    wait_input(&gateway, &reply_to_own_id).await;
    wait_sends(&cli, 7).await;
    assert!(cli.sends().iter().any(|send| {
        send.reply_to == own_event_id
            && send.content.contains("answer reply to bot without mention")
    }));

    let dm = dm_event(ALICE_SECRET, "dm-alice", "hello dm over websocket", now + 5);
    let dm_id = event_id(&dm);
    relay.push_event(dm);
    wait_input(&gateway, &dm_id).await;
    wait_sends(&cli, 8).await;
    assert!(
        cli.sends()
            .iter()
            .any(|send| send.channel == "dm-alice" && send.reply_to == dm_id)
    );
    assert!(cli.calls().iter().all(|call| !call.key_in_args));
    gateway.shutdown().await.unwrap();
}

#[tokio::test]
async fn auto_transport_falls_back_to_poll_when_relay_is_unavailable() {
    let root = tempfile::tempdir().unwrap();
    install_buzz_package(root.path(), true);
    let cli = CliFixture::new(root.path(), &bot_pubkey());
    cli.add_channel(
        "chan-general",
        "General",
        "",
        &[&bot_pubkey(), &alice_pubkey()],
    );
    let relay = RelayFixture::start().await;
    relay.set_unavailable(true);
    let model = test_model().await;
    let gateway = model.gateway(root.path(), vec![]).await;
    let status = enroll(&gateway, &cli, &relay, "buzz-auto", "auto", json!({})).await;
    assert_eq!(status["verification"]["buzz-auto"]["transport"], "poll");
    assert_eq!(relay.connections(), 0);
    assert!(relay.auth_events().is_empty());
    let event = channel_event(ALICE_SECRET, "chan-general", "fallback hello", now_secs());
    let id = event_id(&event);
    cli.add_event("chan-general", &event);
    wait_input(&gateway, &id).await;
    wait_sends(&cli, 1).await;
    let sent = cli.sends().remove(0);
    assert_eq!(sent.channel, "chan-general");
    assert_eq!(sent.reply_to, id);
    assert!(sent.content.contains("answer fallback hello"));
    assert!(cli.calls().iter().all(|call| !call.key_in_args));
    gateway.shutdown().await.unwrap();
}

#[tokio::test]
async fn media_attachments_are_verified_staged_and_delivered_to_original_destination() {
    let root = tempfile::tempdir().unwrap();
    install_buzz_package(root.path(), true);
    let cli = CliFixture::new(root.path(), &bot_pubkey());
    cli.add_channel(
        "chan-general",
        "General",
        "",
        &[&bot_pubkey(), &alice_pubkey()],
    );
    let relay = RelayFixture::start().await;
    let model = test_model().await;
    let gateway = model.gateway(root.path(), vec![]).await;
    enroll(&gateway, &cli, &relay, "buzz-media", "poll", json!({})).await;
    let media_bytes = b"hello media";
    relay.add_media("ok.bin", media_bytes);
    let sha = nostr::hex_encode(ring::digest::digest(&ring::digest::SHA256, media_bytes).as_ref());
    let now = now_secs();
    let media_url = relay.media_url("ok.bin");
    let inbound = signed_event(
        ALICE_SECRET,
        nostr::CHAT_KIND,
        vec![
            vec!["h", "chan-general"],
            vec!["p", &bot_pubkey()],
            vec![
                "imeta",
                &format!("url {media_url}"),
                &format!("x {sha}"),
                &format!("size {}", media_bytes.len()),
                "filename note.txt",
            ],
        ],
        "",
        now,
    );
    let inbound_id = event_id(&inbound);
    cli.add_event("chan-general", &inbound);
    wait_input(&gateway, &inbound_id).await;
    wait_sends(&cli, 1).await;
    assert!(relay.media_requests().contains(&"ok.bin".to_owned()));
    let sent = cli.sends().remove(0);
    assert_eq!(sent.channel, "chan-general");
    assert_eq!(sent.reply_to, inbound_id);

    let artifact = channel_event(ALICE_SECRET, "chan-general", "write artifact", now + 1);
    let artifact_id = event_id(&artifact);
    cli.add_event("chan-general", &artifact);
    wait_input(&gateway, &artifact_id).await;
    wait_until("outbound artifact file send", || {
        cli.sends()
            .iter()
            .any(|send| send.file_name == "result.txt" && send.file == b"scoped artifact")
    })
    .await;
    let sends = cli.sends();
    assert!(sends.iter().any(|send| {
        send.channel == "chan-general"
            && send.reply_to == artifact_id
            && send.file_name == "result.txt"
            && send.file == b"scoped artifact"
    }));
    assert!(sends.iter().all(|send| {
        send.file_name != "result.txt"
            || (send.channel == "chan-general" && send.reply_to == artifact_id)
    }));

    relay.add_media("tampered.bin", b"wrong bytes");
    let expected = b"expected bytes";
    let expected_sha =
        nostr::hex_encode(ring::digest::digest(&ring::digest::SHA256, expected).as_ref());
    let tampered_url = relay.media_url("tampered.bin");
    let tampered = signed_event(
        ALICE_SECRET,
        nostr::CHAT_KIND,
        vec![
            vec!["h", "chan-general"],
            vec!["p", &bot_pubkey()],
            vec![
                "imeta",
                &format!("url {tampered_url}"),
                &format!("x {expected_sha}"),
                &format!("size {}", expected.len()),
            ],
        ],
        "",
        now + 2,
    );
    let tampered_id = event_id(&tampered);
    cli.add_event("chan-general", &tampered);
    wait_until("tampered media fetch attempt", || {
        relay.media_requests().contains(&"tampered.bin".to_owned())
    })
    .await;

    relay.add_media_redirect("redirect.bin", &relay.media_url("ok.bin"));
    let redirect_url = relay.media_url("redirect.bin");
    let redirect = signed_event(
        ALICE_SECRET,
        nostr::CHAT_KIND,
        vec![
            vec!["h", "chan-general"],
            vec!["p", &bot_pubkey()],
            vec![
                "imeta",
                &format!("url {redirect_url}"),
                &format!("x {sha}"),
                &format!("size {}", media_bytes.len()),
            ],
        ],
        "",
        now + 3,
    );
    let redirect_id = event_id(&redirect);
    cli.add_event("chan-general", &redirect);
    wait_until("redirect media fetch attempt", || {
        relay.media_requests().contains(&"redirect.bin".to_owned())
    })
    .await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    let status = gateway.messaging_status().await.unwrap();
    assert!(input_row(&status, &tampered_id).is_none());
    assert!(input_row(&status, &redirect_id).is_none());
    assert!(status["verification"]["buzz-media"]["ready"] == true);
    gateway.shutdown().await.unwrap();
}

#[tokio::test]
async fn membership_and_relay_revocation_expose_rejected_delivery_status() {
    let root = tempfile::tempdir().unwrap();
    install_buzz_package(root.path(), true);
    let cli = CliFixture::new(root.path(), &bot_pubkey());
    cli.add_channel(
        "chan-general",
        "General",
        "",
        &[&bot_pubkey(), &alice_pubkey()],
    );
    cli.add_dm("dm-alice", &[&bot_pubkey(), &alice_pubkey()]);
    let relay = RelayFixture::start().await;
    let model = test_model().await;
    let gateway = model.gateway(root.path(), vec![]).await;
    enroll(&gateway, &cli, &relay, "buzz-revoke", "poll", json!({})).await;
    let now = now_secs();
    let first = channel_event(ALICE_SECRET, "chan-general", "before removal", now);
    let first_id = event_id(&first);
    cli.add_event("chan-general", &first);
    wait_input(&gateway, &first_id).await;
    wait_sends(&cli, 1).await;
    wait_delivery_count(&gateway, "sent", None, 1).await;

    cli.remove_member("chan-general", &bot_pubkey());
    let second = channel_event(ALICE_SECRET, "chan-general", "after removal", now + 1);
    let second_id = event_id(&second);
    cli.add_event("chan-general", &second);
    wait_input(&gateway, &second_id).await;
    wait_delivery_count(&gateway, "rejected", Some("platform_rejected"), 1).await;
    assert_eq!(cli.sends().len(), 1);
    wait_status(&gateway, |status| {
        !status["verification"]["buzz-revoke"]["channels"]
            .as_array()
            .unwrap()
            .contains(&json!("chan-general"))
    })
    .await;

    cli.set_send_mode("restricted", 0);
    let dm = dm_event(ALICE_SECRET, "dm-alice", "restricted relay", now + 2);
    let dm_id = event_id(&dm);
    cli.add_event("dm-alice", &dm);
    wait_input(&gateway, &dm_id).await;
    wait_delivery_count(&gateway, "rejected", Some("platform_rejected"), 2).await;
    assert_eq!(cli.sends().len(), 1);
    wait_status(&gateway, |status| {
        !status["verification"]["buzz-revoke"]["dms"]
            .as_array()
            .unwrap()
            .contains(&json!("dm-alice"))
    })
    .await;
    assert!(cli.calls().iter().all(|call| !call.key_in_args));
    gateway.shutdown().await.unwrap();
}

#[tokio::test]
async fn delivery_status_reports_confirmed_rejected_and_uncertain_receipts() {
    let root = tempfile::tempdir().unwrap();
    install_buzz_package(root.path(), true);
    let cli = CliFixture::new(root.path(), &bot_pubkey());
    cli.add_dm("dm-ok", &[&bot_pubkey(), &alice_pubkey()]);
    cli.add_dm("dm-reject", &[&bot_pubkey(), &alice_pubkey()]);
    cli.add_dm("dm-uncertain", &[&bot_pubkey(), &alice_pubkey()]);
    let relay = RelayFixture::start().await;
    let model = test_model().await;
    let gateway = model.gateway(root.path(), vec![]).await;
    enroll(&gateway, &cli, &relay, "buzz-delivery", "poll", json!({})).await;
    let now = now_secs();
    let ok = dm_event(ALICE_SECRET, "dm-ok", "delivered", now);
    let ok_id = event_id(&ok);
    cli.add_event("dm-ok", &ok);
    wait_input(&gateway, &ok_id).await;
    wait_sends(&cli, 1).await;
    wait_delivery_count(&gateway, "sent", None, 1).await;

    cli.set_send_mode("accepted_false", 0);
    let rejected = dm_event(ALICE_SECRET, "dm-reject", "rejected", now + 1);
    let rejected_id = event_id(&rejected);
    cli.add_event("dm-reject", &rejected);
    wait_input(&gateway, &rejected_id).await;
    wait_delivery_count(&gateway, "rejected", Some("platform_rejected"), 1).await;
    assert_eq!(cli.sends().len(), 1);

    cli.set_send_mode("empty_receipt", 0);
    let uncertain = dm_event(ALICE_SECRET, "dm-uncertain", "uncertain", now + 2);
    let uncertain_id = event_id(&uncertain);
    cli.add_event("dm-uncertain", &uncertain);
    wait_input(&gateway, &uncertain_id).await;
    wait_delivery_count(&gateway, "uncertain", Some("send_outcome_unknown"), 1).await;
    assert_eq!(cli.sends().len(), 1);
    gateway.shutdown().await.unwrap();
}

#[tokio::test]
async fn actors_and_rooms_outside_policy_are_refused() {
    let root = tempfile::tempdir().unwrap();
    install_buzz_package(root.path(), true);
    let cli = CliFixture::new(root.path(), &bot_pubkey());
    cli.add_channel(
        "chan-general",
        "General",
        "",
        &[&bot_pubkey(), &alice_pubkey()],
    );
    cli.add_channel("chan-other", "Other", "", &[&bot_pubkey(), &alice_pubkey()]);
    let relay = RelayFixture::start().await;
    let model = test_model().await;
    let gateway = model.gateway(root.path(), vec![]).await;
    enroll(&gateway, &cli, &relay, "buzz-policy", "poll", json!({})).await;
    let now = now_secs();
    let other_room = channel_event(ALICE_SECRET, "chan-other", "outside room policy", now);
    let other_room_id = event_id(&other_room);
    cli.add_event("chan-other", &other_room);
    let status = wait_status(&gateway, |status| {
        input_row(status, &other_room_id).is_some_and(|row| row["state"] == "refused")
    })
    .await;
    assert!(input_row(&status, &other_room_id).unwrap()["route"].is_null());

    let outsider_secret = "3333333333333333333333333333333333333333333333333333333333333333";
    let outsider = channel_event(outsider_secret, "chan-general", "outsider", now + 1);
    let outsider_id = event_id(&outsider);
    cli.add_event("chan-general", &outsider);
    let status = wait_status(&gateway, |status| {
        input_row(status, &outsider_id).is_some_and(|row| row["state"] == "refused")
    })
    .await;
    assert!(input_row(&status, &outsider_id).unwrap()["route"].is_null());
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(cli.sends().is_empty());
    gateway.shutdown().await.unwrap();
}
