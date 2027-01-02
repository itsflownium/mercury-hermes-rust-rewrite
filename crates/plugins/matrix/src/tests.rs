mod coverage;
mod fixture;
mod recovery;
mod routing;

use fixture::{Batch, Fixture, SendFailure};
use mercury_gateway_core::{
    RunningGateway,
    messaging::{
        EnrollmentCredential,
        test_support::{Model, dispatch},
    },
};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::Notify;

static STAGE_ONLY: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());
static CRYPTO_UNSUPPORTED: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());
static DELIVERY_ROOM_OVERRIDES: Mutex<BTreeMap<String, DeliveryRoomOverride>> =
    Mutex::new(BTreeMap::new());
static DELIVERY_GATES: Mutex<BTreeMap<String, Arc<DeliveryGate>>> = Mutex::new(BTreeMap::new());

#[derive(Clone, Copy)]
pub(crate) enum DeliveryRoomOverride {
    Missing,
    Unavailable,
}

struct DeliveryGate {
    entered: Notify,
    release: Notify,
}

pub(crate) fn crypto_unsupported(scope: &str) -> bool {
    crate::lock(&CRYPTO_UNSUPPORTED).contains(scope)
}

fn set_crypto_unsupported(scope: &str, value: bool) {
    let mut scopes = crate::lock(&CRYPTO_UNSUPPORTED);
    if value {
        scopes.insert(scope.to_owned());
    } else {
        scopes.remove(scope);
    }
}

pub(crate) fn delivery_room_override(room_id: &str) -> Option<Result<bool, &'static str>> {
    crate::lock(&DELIVERY_ROOM_OVERRIDES)
        .get(room_id)
        .map(|value| match value {
            DeliveryRoomOverride::Missing => Err("room_state_missing"),
            DeliveryRoomOverride::Unavailable => Err("room_state_unavailable"),
        })
}

fn set_delivery_room_override(room_id: &str, value: Option<DeliveryRoomOverride>) {
    let mut overrides = crate::lock(&DELIVERY_ROOM_OVERRIDES);
    match value {
        Some(value) => {
            overrides.insert(room_id.to_owned(), value);
        }
        None => {
            overrides.remove(room_id);
        }
    }
}

fn install_delivery_gate(room_id: &str) {
    crate::lock(&DELIVERY_GATES).insert(
        room_id.to_owned(),
        Arc::new(DeliveryGate {
            entered: Notify::new(),
            release: Notify::new(),
        }),
    );
}

async fn wait_delivery_gate_entered(room_id: &str) -> bool {
    let gate = crate::lock(&DELIVERY_GATES).get(room_id).cloned();
    let Some(gate) = gate else {
        return false;
    };
    gate.entered.notified().await;
    true
}

fn release_delivery_gate(room_id: &str) {
    let gate = crate::lock(&DELIVERY_GATES).remove(room_id);
    if let Some(gate) = gate {
        gate.release.notify_one();
    }
}

pub(crate) async fn delivery_gate(room_id: &str) {
    let gate = crate::lock(&DELIVERY_GATES).get(room_id).cloned();
    if let Some(gate) = gate {
        gate.entered.notify_one();
        gate.release.notified().await;
    }
}

pub(crate) fn stage_only(scope: &str) -> bool {
    STAGE_ONLY
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .contains(scope)
}

pub(crate) fn set_stage_only(scope: &str, value: bool) {
    let mut scopes = STAGE_ONLY
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if value {
        scopes.insert(scope.to_owned());
    } else {
        scopes.remove(scope);
    }
}

fn install_matrix_package(root: &Path) {
    use mercury_engine::plugins::{Installed, PluginProvenance, PluginSource, updates};
    let sha = "b".repeat(40);
    let rows = vec![json!([
        "matrix",
        "Matrix fixture",
        "platform",
        "https://example.test/matrix",
        "Matrix",
        "https://example.test/fixtures/plugins",
        sha,
        "matrix",
        [],
        false
    ])];
    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    std::io::Write::write_all(&mut encoder, &serde_json::to_vec(&rows).unwrap()).unwrap();
    let gz = encoder.finish().unwrap();
    std::fs::create_dir_all(root.join("plugins")).unwrap();
    std::fs::write(root.join("plugins/catalog.json.gz"), gz).unwrap();
    let row = updates::catalog_for_review(root)
        .unwrap()
        .into_iter()
        .find(|row| row.name == "matrix")
        .unwrap();
    let source = PluginSource::from_catalog(&row.entry).unwrap();
    let checkout = root.join("plugins/matrix");
    std::fs::create_dir_all(&checkout).unwrap();
    std::fs::write(
        checkout.join("plugin.yaml"),
        "name: matrix\nversion: 2.0.1\ndescription: Fixture\n",
    )
    .unwrap();
    std::fs::write(checkout.join("__init__.py"), "").unwrap();
    let generation = "generation-0123456789abcdef";
    let packages = root
        .join("plugin-data/matrix/python-package-generations")
        .join(generation);
    std::fs::create_dir_all(&packages).unwrap();
    let provenance = PluginProvenance::capture(source, &checkout, &[], Some(&packages)).unwrap();
    let installed = Installed {
        name: "matrix".into(),
        title: "Matrix".into(),
        version: "2.0.1".into(),
        description: "Fixture".into(),
        sha: row.entry.sha,
        enabled: true,
        servers: vec!["python".into()],
        skills: vec![],
        revision: 0,
        python_package_generation: Some(generation.into()),
        provenance: Some(provenance),
    };
    std::fs::create_dir_all(root.join("plugins")).unwrap();
    std::fs::write(
        root.join("plugins/installed.json"),
        serde_json::to_vec_pretty(&vec![installed]).unwrap(),
    )
    .unwrap();
}

async fn model() -> Model {
    Model::new().await.with_stock_adapter(crate::STOCK_ADAPTER)
}

fn settings(fixture: &Fixture, access: Value) -> Value {
    json!({
        "homeserver": fixture.origin,
        "user_id": fixture.user_id,
        "device_id": fixture.device_id,
        "encryption": "required",
        "access": access,
    })
}

async fn configure(gateway: &RunningGateway, name: &str, settings: Value) {
    dispatch(
        gateway,
        "messaging.profile.matrix.create",
        &json!({"name": name, "settings": settings}),
        true,
    )
    .await
    .unwrap();
}

async fn enroll(gateway: &RunningGateway, name: &str, token: &str) -> Result<(), i64> {
    let lease = gateway
        .begin_adapter_enrollment(name, Duration::from_secs(60))
        .await
        .unwrap();
    gateway
        .complete_adapter_enrollment(
            name,
            &lease.id,
            EnrollmentCredential::new(token.to_owned()).unwrap(),
        )
        .await
        .map_err(|_| -1_i64)
}

async fn wait_status(gateway: &RunningGateway, predicate: impl Fn(&Value) -> bool) -> Value {
    tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            let status = gateway.messaging_status().await.unwrap();
            if predicate(&status) {
                return status;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("Matrix gateway status condition")
}

async fn wait_ready(gateway: &RunningGateway, name: &str) -> Value {
    wait_status(gateway, |status| {
        status["verification"][name]["ready"] == true
    })
    .await
}

async fn start_ready(
    root: &Path,
    fixture: &Fixture,
    name: &str,
    access: Value,
) -> (Model, RunningGateway, Value) {
    install_matrix_package(root);
    let model = model().await;
    let gateway = model.gateway(root, vec![]).await;
    configure(&gateway, name, settings(fixture, access)).await;
    enroll(&gateway, name, &fixture.access_token).await.unwrap();
    let status = wait_ready(&gateway, name).await;
    (model, gateway, status)
}

async fn wait_sends(fixture: &Fixture, count: usize) {
    tokio::time::timeout(Duration::from_secs(20), async {
        while fixture.visible_events().len() < count {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("Matrix fixture sends");
}

fn input_row<'a>(status: &'a Value, id: &str) -> &'a Value {
    status["input"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == id)
        .unwrap_or_else(|| panic!("input row {id} missing from {status}"))
}

fn input_state<'a>(status: &'a Value, id: &str) -> Option<&'a str> {
    status["input"]
        .as_array()?
        .iter()
        .find(|row| row["id"] == id)?["state"]
        .as_str()
}

fn room_event(event_id: &str, room_id: &str, sender: &str, content: Value) -> Value {
    json!({
        "event_id": event_id,
        "type": "m.room.message",
        "sender": sender,
        "room_id": room_id,
        "origin_server_ts": 1_767_000_000_000_i64,
        "content": content,
    })
}

fn text_event(event_id: &str, room_id: &str, sender: &str, text: &str) -> Value {
    room_event(
        event_id,
        room_id,
        sender,
        json!({"msgtype": "m.text", "body": text}),
    )
}

#[test]
fn settings_validate_homeserver_identity_and_enabled_package() {
    let root = tempfile::tempdir().unwrap();
    let base = json!({
        "homeserver": "http://127.0.0.1:8008/",
        "user_id": "@bot:example.org",
        "device_id": "BOTDEV"
    });
    assert!(crate::configure(root.path(), base.clone()).is_err());
    install_matrix_package(root.path());
    assert!(crate::configure(root.path(), base.clone()).is_ok());

    let mut installed: Vec<mercury_engine::plugins::Installed> =
        serde_json::from_slice(&std::fs::read(root.path().join("plugins/installed.json")).unwrap())
            .unwrap();
    installed[0].enabled = false;
    std::fs::write(
        root.path().join("plugins/installed.json"),
        serde_json::to_vec(&installed).unwrap(),
    )
    .unwrap();
    assert!(crate::configure(root.path(), base.clone()).is_err());
    installed[0].enabled = true;
    std::fs::write(
        root.path().join("plugins/installed.json"),
        serde_json::to_vec(&installed).unwrap(),
    )
    .unwrap();

    for homeserver in [
        "https://matrix.example.org/",
        "https://matrix.example.org:8443/",
        "http://localhost:8008/",
        "http://[::1]:8008/",
    ] {
        let mut value = base.clone();
        value["homeserver"] = json!(homeserver);
        assert!(crate::configure(root.path(), value).is_ok(), "{homeserver}");
    }
    for homeserver in [
        "http://matrix.example.org/",
        "http://127.0.0.1:8008/path",
        "http://127.0.0.1:8008/?x=1",
        "https://user:pass@matrix.example.org/",
        "https://matrix.example.org:8443/path",
    ] {
        let mut value = base.clone();
        value["homeserver"] = json!(homeserver);
        assert!(
            crate::configure(root.path(), value).is_err(),
            "{homeserver}"
        );
    }
    for (field, value) in [
        ("user_id", json!("bot:example.org")),
        ("user_id", json!("@bot")),
        ("device_id", json!("")),
        ("device_id", json!("bad device")),
        ("device_fingerprint", json!("abc")),
        ("max_media_bytes", json!(0)),
        ("backfill_limit", json!(0)),
        ("direct_rooms", json!(["not-a-room"])),
        ("ignored_users", json!(["alice"])),
    ] {
        let mut settings = base.clone();
        settings[field] = value;
        assert!(crate::configure(root.path(), settings).is_err(), "{field}");
    }
    let mut with_direct = base.clone();
    with_direct["direct_rooms"] = json!(["!dm:example.org"]);
    with_direct["encryption"] = json!("optional");
    let configured = crate::configure(root.path(), with_direct.clone()).unwrap();
    let descriptor = configured.factory.descriptor();
    assert!(descriptor.capabilities.threads);
    assert!(descriptor.capabilities.attachments);
    assert!(descriptor.capabilities.effects.retransmission);
    assert_eq!(
        configured.settings["homeserver"],
        json!("http://127.0.0.1:8008/")
    );

    assert!(!crate::replace_credential(&with_direct, &with_direct));
    for key in ["homeserver", "user_id", "device_id"] {
        let mut changed = with_direct.clone();
        changed[key] = json!("other");
        assert!(crate::replace_credential(&with_direct, &changed), "{key}");
    }
    for key in ["encryption", "access", "direct_rooms"] {
        let mut changed = with_direct.clone();
        changed[key] = json!(null);
        assert!(!crate::replace_credential(&with_direct, &changed), "{key}");
    }
}

#[tokio::test]
async fn device_enrollment_verifies_whoami_and_device_keys() {
    let root = tempfile::tempdir().unwrap();
    install_matrix_package(root.path());
    let fixture = Fixture::start().await;
    let model = model().await;
    let gateway = model.gateway(root.path(), vec![]).await;
    let access = json!({"users": ["@alice:example.org"], "direct_tools": true});
    configure(&gateway, "matrix-one", settings(&fixture, access)).await;

    assert!(enroll(&gateway, "matrix-one", "wrong-token").await.is_err());
    assert!(
        enroll(&gateway, "matrix-one", &fixture.access_token)
            .await
            .is_ok()
    );
    let status = wait_ready(&gateway, "matrix-one").await;
    assert_eq!(
        status["verification"]["matrix-one"]["package_version"],
        "2.0.1"
    );
    assert_eq!(
        status["verification"]["matrix-one"]["crypto"]["ready"],
        true
    );
    assert_eq!(
        status["verification"]["matrix-one"]["crypto"]["device_verified"],
        true
    );
    assert_eq!(
        status["verification"]["matrix-one"]["crypto"]["fingerprint"],
        fixture.fingerprint(&fixture.user_id, &fixture.device_id)
    );
    assert!(fixture.whoami_calls() >= 1);
    assert!(fixture.keys_queries() >= 1);
    let serialized = serde_json::to_string(&status).unwrap();
    assert!(!serialized.contains(&fixture.access_token));
    gateway.shutdown().await.unwrap();

    // A wrong MXID, device or guest session cannot complete enrollment.
    for (user, device, guest) in [
        (Some("@other:example.org"), None, false),
        (None, Some("OTHERDEV"), false),
        (None, None, true),
    ] {
        let root = tempfile::tempdir().unwrap();
        install_matrix_package(root.path());
        let fixture = Fixture::start().await;
        fixture.set_whoami(user, device, guest);
        let gateway = model.gateway(root.path(), vec![]).await;
        let access = json!({"users": ["@alice:example.org"], "direct_tools": true});
        configure(&gateway, "matrix-one", settings(&fixture, access)).await;
        assert!(
            enroll(&gateway, "matrix-one", &fixture.access_token)
                .await
                .is_err()
        );
        gateway.shutdown().await.unwrap();
    }

    let root = tempfile::tempdir().unwrap();
    install_matrix_package(root.path());
    let fixture = Fixture::start().await;
    fixture.set_versions(vec!["unsupported".into()]);
    let gateway = model.gateway(root.path(), vec![]).await;
    let access = json!({"users": ["@alice:example.org"], "direct_tools": true});
    configure(&gateway, "matrix-one", settings(&fixture, access)).await;
    assert!(
        enroll(&gateway, "matrix-one", &fixture.access_token)
            .await
            .is_err()
    );
    let status = gateway.messaging_status().await.unwrap();
    assert_eq!(
        status["verification"]["matrix-one"]["last_refusal"],
        "unsupported_server"
    );
    gateway.shutdown().await.unwrap();
}

#[tokio::test]
async fn encryption_required_refuses_unverified_device_and_optional_continues() {
    let root = tempfile::tempdir().unwrap();
    install_matrix_package(root.path());
    let fixture = Fixture::start().await;
    let model = model().await;
    let access = json!({"users": ["@alice:example.org"], "direct_tools": true});
    let mut required = settings(&fixture, access.clone());
    required["device_fingerprint"] = json!("0".repeat(64));
    let gateway = model.gateway(root.path(), vec![]).await;
    configure(&gateway, "matrix-one", required).await;
    assert!(
        enroll(&gateway, "matrix-one", &fixture.access_token)
            .await
            .is_err()
    );
    let status = gateway.messaging_status().await.unwrap();
    assert_eq!(
        status["verification"]["matrix-one"]["crypto"]["recovery"],
        "reauthorization_required"
    );
    assert_eq!(
        status["verification"]["matrix-one"]["last_refusal"],
        "device_fingerprint_mismatch"
    );
    gateway.shutdown().await.unwrap();

    let root = tempfile::tempdir().unwrap();
    install_matrix_package(root.path());
    fixture.set_omit_keys(true);
    let mut optional = settings(&fixture, access);
    optional["encryption"] = json!("optional");
    fixture.add_room(
        "!dm:example.org",
        false,
        true,
        &[(&fixture.user_id, "join"), ("@alice:example.org", "join")],
    );
    fixture.add_device("@alice:example.org", "ALICEDEV", true);
    let gateway = model.gateway(root.path(), vec![]).await;
    configure(&gateway, "matrix-optional", optional).await;
    enroll(&gateway, "matrix-optional", &fixture.access_token)
        .await
        .unwrap();
    let status = wait_ready(&gateway, "matrix-optional").await;
    assert_eq!(
        status["verification"]["matrix-optional"]["crypto"]["ready"],
        false
    );
    assert_eq!(
        status["verification"]["matrix-optional"]["crypto"]["mode"],
        "optional"
    );
    fixture.push_timeline(
        "!dm:example.org",
        vec![text_event(
            "$optional-dm",
            "!dm:example.org",
            "@alice:example.org",
            "plain works",
        )],
    );
    wait_sends(&fixture, 1).await;
    assert_eq!(model.requests().len(), 1);
    gateway.shutdown().await.unwrap();
}
