use mercury_gateway_core::{
    RunningGateway,
    messaging::{
        EnrollmentCredential, WakeTarget,
        test_support::{Model, dispatch},
    },
};
use serde_json::{Value, json};
use std::time::Duration;

const TOKEN: &str = "fixture-bridge-token";

fn model() -> impl std::future::Future<Output = Model> {
    async { Model::new().await.with_stock_adapter(crate::STOCK_ADAPTER) }
}

async fn configure_and_enroll(gateway: &RunningGateway, name: &str) -> Value {
    dispatch(
        gateway,
        "messaging.profile.raft.create",
        &json!({"name": name, "settings": {"wake_port": 0, "activity_limit": 16}}),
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
            EnrollmentCredential::new(TOKEN.into()).unwrap(),
        )
        .await
        .unwrap();
    wait_status(gateway, |status| {
        status["verification"][name]["ready"] == true
    })
    .await
}

async fn wait_status(gateway: &RunningGateway, predicate: impl Fn(&Value) -> bool) -> Value {
    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            let status = gateway.messaging_status().await.unwrap();
            if predicate(&status) {
                return status;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("Raft gateway status condition")
}

async fn post(
    client: &reqwest::Client,
    port: u16,
    path: &str,
    token: &str,
    body: Value,
) -> reqwest::Result<reqwest::Response> {
    client
        .post(format!("http://127.0.0.1:{port}{path}"))
        .bearer_auth(token)
        .json(&body)
        .send()
        .await
}

async fn wake_target(gateway: &RunningGateway, name: &str) {
    gateway
        .set_messaging_wake_target(
            name,
            WakeTarget {
                target: "session-raft".into(),
                instructions: "Check Raft inbox and reply.".into(),
            },
        )
        .await
        .unwrap();
}

#[tokio::test]
async fn raft_wake_activity_drain_restart_and_revocation() {
    let root = tempfile::tempdir().unwrap();
    let model = model().await;
    let gateway = model.gateway(root.path(), vec![]).await;
    let status = configure_and_enroll(&gateway, "raft-one").await;
    let port = status["verification"]["raft-one"]["wake_port"]
        .as_u64()
        .unwrap() as u16;
    wake_target(&gateway, "raft-one").await;
    let client = reqwest::Client::new();

    let response = post(
        &client,
        port,
        "/raft/wake",
        TOKEN,
        json!({"id": "wake-1", "time": "2026-12-29T00:00:00Z", "attempt": 1}),
    )
    .await
    .unwrap();
    assert_eq!(response.status(), 202);
    let body: Value = response.json().await.unwrap();
    assert_eq!(body["id"], "wake-1");
    assert_eq!(body["disposition"], "accepted");
    wait_status(&gateway, |status| {
        status["input"].as_array().is_some_and(|rows| {
            rows.iter()
                .any(|row| row["id"] == "wake-1" && row["state"] == "done")
        })
    })
    .await;
    assert_eq!(model.requests().len(), 1);

    let response = post(
        &client,
        port,
        "/raft/activity/drain",
        TOKEN,
        json!({"limit": 16}),
    )
    .await
    .unwrap();
    assert_eq!(response.status(), 200);
    let drain: Value = response.json().await.unwrap();
    let events = drain["events"].as_array().unwrap();
    assert!(!events.is_empty());
    assert!(events.iter().any(|event| event["status"] == "complete"));
    assert_eq!(drain["dropped"], 0);

    let response = post(
        &client,
        port,
        "/raft/wake",
        TOKEN,
        json!({"id": "wake-1", "time": "2026-12-29T00:00:00Z", "attempt": 2}),
    )
    .await
    .unwrap();
    assert_eq!(response.status(), 202);
    let body: Value = response.json().await.unwrap();
    assert_eq!(body["repeated"], true);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(model.requests().len(), 1);

    let response = post(
        &client,
        port,
        "/raft/wake",
        "wrong-token",
        json!({"id": "wake-2"}),
    )
    .await
    .unwrap();
    assert_eq!(response.status(), 401);

    let response = post(
        &client,
        port,
        "/raft/wake",
        TOKEN,
        json!({"id": "wake-2", "text": "private message"}),
    )
    .await
    .unwrap();
    assert_eq!(response.status(), 400);

    let response = post(&client, port, "/raft/wake", TOKEN, json!({"time": 1}))
        .await
        .unwrap();
    assert_eq!(response.status(), 400);

    let response = post(
        &client,
        port,
        "/raft/activity/drain",
        TOKEN,
        json!({"limit": 0}),
    )
    .await
    .unwrap();
    assert_eq!(response.status(), 400);

    gateway.shutdown().await.unwrap();
    let resumed = model.gateway(root.path(), vec![]).await;
    let status = wait_status(&resumed, |status| {
        status["verification"]["raft-one"]["ready"] == true
    })
    .await;
    let port = status["verification"]["raft-one"]["wake_port"]
        .as_u64()
        .unwrap() as u16;
    wake_target(&resumed, "raft-one").await;
    let response = post(&client, port, "/raft/wake", TOKEN, json!({"id": "wake-1"}))
        .await
        .unwrap();
    assert_eq!(response.status(), 202);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(model.requests().len(), 1);

    let response = post(&client, port, "/raft/wake", TOKEN, json!({"id": "wake-3"}))
        .await
        .unwrap();
    assert_eq!(response.status(), 202);
    wait_status(&resumed, |status| {
        status["input"].as_array().is_some_and(|rows| {
            rows.iter()
                .any(|row| row["id"] == "wake-3" && row["state"] == "done")
        })
    })
    .await;
    assert_eq!(model.requests().len(), 2);

    resumed.enable_adapter("raft-one", false).await.unwrap();
    let stopped = post(&client, port, "/raft/wake", TOKEN, json!({"id": "wake-4"})).await;
    assert!(stopped.is_err() || stopped.unwrap().status() != 202);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(model.requests().len(), 2);
    resumed.shutdown().await.unwrap();
}
