use axum::{
    Json, Router,
    body::{Body, Bytes},
    extract::State,
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use base64::Engine as _;
use mercury_gateway_core::{
    RunningGateway,
    messaging::{
        EnrollmentCredential,
        test_support::{Model, dispatch},
    },
};
use serde_json::{Value, json};
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{net::TcpListener, task::JoinHandle};

const ACCOUNT: &str = "ACfixture-account";
const FROM: &str = "+15550001111";
const TO: &str = "+15550002222";
const AUTH_TOKEN: &str = "fixture-auth-token";

#[derive(Clone, Debug)]
struct Sent {
    from: String,
    to: String,
    body: String,
    status_callback: String,
}

#[derive(Default)]
struct Service {
    serial: u64,
    sends: Vec<Sent>,
    sids: Vec<String>,
    uncertain_next: bool,
}

struct Fixture {
    origin: String,
    service: Arc<Mutex<Service>>,
    task: JoinHandle<()>,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Fixture {
    async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let origin = format!("http://127.0.0.1:{port}");
        let service = Arc::new(Mutex::new(Service::default()));
        let app = Router::new()
            .route("/2010-04-01/Accounts/ACfixture-account.json", get(account))
            .route(
                "/2010-04-01/Accounts/ACfixture-account/Messages.json",
                post(send_message),
            )
            .with_state(service.clone());
        let task = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        Self {
            origin,
            service,
            task,
        }
    }

    fn sends(&self) -> Vec<Sent> {
        self.service.lock().unwrap().sends.clone()
    }

    fn take_sends(&self) -> Vec<Sent> {
        std::mem::take(&mut self.service.lock().unwrap().sends)
    }

    fn sids(&self) -> Vec<String> {
        self.service.lock().unwrap().sids.clone()
    }

    fn set_uncertain_next(&self, value: bool) {
        self.service.lock().unwrap().uncertain_next = value;
    }
}

fn check_auth(headers: &HeaderMap) {
    let expected = format!(
        "Basic {}",
        base64::engine::general_purpose::STANDARD.encode(format!("{ACCOUNT}:{AUTH_TOKEN}"))
    );
    assert_eq!(
        headers
            .get(header::AUTHORIZATION)
            .and_then(|value| value.to_str().ok()),
        Some(expected.as_str())
    );
}

async fn account(State(_service): State<Arc<Mutex<Service>>>, headers: HeaderMap) -> Json<Value> {
    check_auth(&headers);
    Json(json!({"sid": ACCOUNT, "status": "active"}))
}

async fn send_message(
    State(service): State<Arc<Mutex<Service>>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    check_auth(&headers);
    let form: std::collections::HashMap<String, String> =
        form_urlencoded::parse(&body).into_owned().collect();
    let mut service = service.lock().unwrap();
    service.sends.push(Sent {
        from: form.get("From").cloned().unwrap_or_default(),
        to: form.get("To").cloned().unwrap_or_default(),
        body: form.get("Body").cloned().unwrap_or_default(),
        status_callback: form.get("StatusCallback").cloned().unwrap_or_default(),
    });
    if form
        .get("Body")
        .is_some_and(|body| body == "answer ambiguous")
    {
        return StatusCode::BAD_GATEWAY.into_response();
    }
    if service.uncertain_next {
        service.uncertain_next = false;
        let stream = futures_util::stream::once(async {
            Err::<Bytes, std::io::Error>(std::io::Error::other("fixture response lost"))
        });
        return Response::builder()
            .status(StatusCode::CREATED)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from_stream(stream))
            .unwrap();
    }
    service.serial += 1;
    let sid = format!("SM-out-{}", service.serial);
    service.sids.push(sid.clone());
    (
        StatusCode::CREATED,
        Json(json!({"sid": sid, "status": "queued"})),
    )
        .into_response()
}

fn sign(url: &str, params: &[(String, String)], token: &str) -> String {
    let mut pairs = params.to_vec();
    pairs.sort();
    let mut input = url.to_owned();
    for (key, value) in &pairs {
        input.push_str(key);
        input.push_str(value);
    }
    let key = ring::hmac::Key::new(ring::hmac::HMAC_SHA1_FOR_LEGACY_USE_ONLY, token.as_bytes());
    let tag = ring::hmac::sign(&key, input.as_bytes());
    base64::engine::general_purpose::STANDARD.encode(tag.as_ref())
}

fn p(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    pairs
        .iter()
        .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
        .collect()
}

async fn post_form(url: &str, params: &[(String, String)], token: &str) -> reqwest::StatusCode {
    let body = form_urlencoded::Serializer::new(String::new())
        .extend_pairs(
            params
                .iter()
                .map(|(key, value)| (key.as_str(), value.as_str())),
        )
        .finish();
    let signature = sign(url, params, token);
    reqwest::Client::new()
        .post(url)
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
        .header("x-twilio-signature", signature)
        .body(body)
        .send()
        .await
        .unwrap()
        .status()
}

fn model() -> impl std::future::Future<Output = Model> {
    async { Model::new().await.with_stock_adapter(crate::STOCK_ADAPTER) }
}

async fn configure_and_enroll(
    gateway: &RunningGateway,
    fixture: &Fixture,
    name: &str,
) -> (Value, String, String) {
    let settings = json!({
        "account_sid": ACCOUNT,
        "from_number": FROM,
        "webhook_port": 0,
        "api_origin": fixture.origin,
        "access": {"users": [TO], "operators": [TO], "direct_tools": true}
    });
    dispatch(
        gateway,
        "messaging.profile.sms.create",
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
            EnrollmentCredential::new(AUTH_TOKEN.into()).unwrap(),
        )
        .await
        .unwrap();
    let status = wait_status(gateway, |status| {
        status["verification"][name]["ready"] == true
    })
    .await;
    let port = status["verification"][name]["webhook_port"]
        .as_u64()
        .unwrap();
    let webhook = format!("http://127.0.0.1:{port}{}", crate::intake::WEBHOOK_PATH);
    let status_url = format!("http://127.0.0.1:{port}{}", crate::intake::STATUS_PATH);
    (status, webhook, status_url)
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
    .expect("SMS gateway status condition")
}

async fn wait_sends(fixture: &Fixture, count: usize) {
    tokio::time::timeout(Duration::from_secs(15), async {
        while fixture.sends().len() < count {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("SMS fixture sends");
}

#[tokio::test]
async fn sms_signed_inbound_opt_out_segmented_delivery_and_status_callbacks() {
    let root = tempfile::tempdir().unwrap();
    let fixture = Fixture::start().await;
    let model = model().await;
    let gateway = model.gateway(root.path(), vec![]).await;
    let (_, webhook, status_url) = configure_and_enroll(&gateway, &fixture, "sms-one").await;
    for url in [&webhook, &status_url] {
        for (size, expected) in [
            (65536, reqwest::StatusCode::UNAUTHORIZED),
            (65537, reqwest::StatusCode::PAYLOAD_TOO_LARGE),
        ] {
            let response = reqwest::Client::new()
                .post(url.as_str())
                .body("a".repeat(size))
                .send()
                .await
                .unwrap();
            assert_eq!(response.status(), expected);
        }
    }

    let inbound = |sid: &str, body: &str| {
        p(&[
            ("AccountSid", ACCOUNT),
            ("From", TO),
            ("To", FROM),
            ("Body", body),
            ("MessageSid", sid),
        ])
    };
    assert_eq!(
        post_form(&webhook, &inbound("SM-bad", "hello"), "wrong-token").await,
        reqwest::StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        post_form(
            &webhook,
            &p(&[
                ("AccountSid", "ACwrong"),
                ("From", TO),
                ("To", FROM),
                ("Body", "hello"),
                ("MessageSid", "SM-bad"),
            ]),
            AUTH_TOKEN,
        )
        .await,
        reqwest::StatusCode::UNAUTHORIZED
    );
    for (sid, body, event) in [
        ("SM-help", "HELP", None),
        ("SM-info", "support", Some("HELP")),
    ] {
        let mut form = inbound(sid, body);
        if let Some(kind) = event {
            form.push(("OptOutType".into(), kind.into()));
        }
        assert_eq!(
            post_form(&webhook, &form, AUTH_TOKEN).await,
            reqwest::StatusCode::OK
        );
    }
    assert!(model.requests().is_empty());

    assert_eq!(
        post_form(&webhook, &inbound("SM1", "hello"), AUTH_TOKEN).await,
        reqwest::StatusCode::OK
    );
    wait_sends(&fixture, 1).await;
    let first = fixture.take_sends().remove(0);
    assert_eq!(first.from, FROM);
    assert_eq!(first.to, TO);
    assert_eq!(first.body, "answer hello");
    assert_eq!(first.status_callback, status_url);
    assert_eq!(model.requests().len(), 1);

    assert_eq!(
        post_form(&webhook, &inbound("SM2", "STOP"), AUTH_TOKEN).await,
        reqwest::StatusCode::OK
    );
    let mut help = inbound("SM-provider-help", "START");
    help.push(("OptOutType".into(), "HELP".into()));
    assert_eq!(
        post_form(&webhook, &help, AUTH_TOKEN).await,
        reqwest::StatusCode::OK
    );
    assert_eq!(
        post_form(&webhook, &inbound("SM3", "hello again"), AUTH_TOKEN).await,
        reqwest::StatusCode::OK
    );
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(fixture.sends().len(), 0);
    assert_eq!(model.requests().len(), 1);
    assert_eq!(
        post_form(&webhook, &inbound("SM4", "START"), AUTH_TOKEN).await,
        reqwest::StatusCode::OK
    );
    assert_eq!(
        post_form(&webhook, &inbound("SM5", "hello again"), AUTH_TOKEN).await,
        reqwest::StatusCode::OK
    );
    wait_sends(&fixture, 1).await;
    let second = fixture.take_sends().remove(0);
    assert_eq!(second.body, "answer hello again");
    assert_eq!(model.requests().len(), 2);

    let long = "a".repeat(200);
    model.set_waiting_reply(&long);
    model.release_waiting_turn();
    assert_eq!(
        post_form(&webhook, &inbound("SM6", "steer wait"), AUTH_TOKEN).await,
        reqwest::StatusCode::OK
    );
    wait_sends(&fixture, 2).await;
    let segments = fixture.take_sends();
    assert_eq!(segments.len(), 2);
    assert_eq!(segments[0].body.len(), 153);
    assert_eq!(segments[1].body.len(), 47);
    assert_eq!(format!("{}{}", segments[0].body, segments[1].body), long);
    assert_eq!(segments[0].to, TO);
    assert_eq!(segments[1].to, TO);

    let sids = fixture.sids();
    assert_eq!(sids.len(), 4);
    let status_callback = |sid: &str, status: &str| {
        p(&[
            ("AccountSid", ACCOUNT),
            ("From", FROM),
            ("To", TO),
            ("MessageSid", sid),
            ("MessageStatus", status),
        ])
    };
    for field in ["AccountSid", "From"] {
        let mut callback = status_callback(&sids[2], "delivered");
        callback.iter_mut().find(|(key, _)| key == field).unwrap().1 = "wrong".into();
        assert_eq!(
            post_form(&status_url, &callback, AUTH_TOKEN).await,
            reqwest::StatusCode::UNAUTHORIZED
        );
    }
    assert_eq!(
        post_form(
            &status_url,
            &status_callback(&sids[2], "delivered"),
            AUTH_TOKEN
        )
        .await,
        reqwest::StatusCode::OK
    );
    let status = gateway.messaging_status().await.unwrap();
    assert_eq!(
        status["verification"]["sms-one"]["last_status"],
        "delivered"
    );
    assert_eq!(status["verification"]["sms-one"]["status_callbacks"], 1);
    assert_eq!(
        post_form(&status_url, &status_callback(&sids[2], "sent"), AUTH_TOKEN).await,
        reqwest::StatusCode::OK
    );
    let status = gateway.messaging_status().await.unwrap();
    assert_eq!(
        status["verification"]["sms-one"]["last_status"],
        "delivered"
    );
    assert_eq!(status["verification"]["sms-one"]["status_callbacks"], 2);
    assert_eq!(
        post_form(
            &status_url,
            &status_callback(&sids[2], "delivered"),
            AUTH_TOKEN
        )
        .await,
        reqwest::StatusCode::OK
    );
    assert_eq!(
        post_form(
            &status_url,
            &status_callback("SM-unknown", "delivered"),
            AUTH_TOKEN
        )
        .await,
        reqwest::StatusCode::OK
    );
    let status = gateway.messaging_status().await.unwrap();
    assert_eq!(
        status["verification"]["sms-one"]["last_status"],
        "delivered"
    );
    assert_eq!(status["verification"]["sms-one"]["status_callbacks"], 4);
    for state in ["sent", "sending", "queued"] {
        assert_eq!(
            post_form(&status_url, &status_callback(&sids[0], state), AUTH_TOKEN).await,
            reqwest::StatusCode::OK
        );
    }
    let status = gateway.messaging_status().await.unwrap();
    assert_eq!(status["verification"]["sms-one"]["last_status"], "sent");
    gateway.shutdown().await.unwrap();

    let resumed = model.gateway(root.path(), vec![]).await;
    let status = wait_status(&resumed, |status| {
        status["verification"]["sms-one"]["ready"] == true
    })
    .await;
    let port = status["verification"]["sms-one"]["webhook_port"]
        .as_u64()
        .unwrap();
    let status_url = format!("http://127.0.0.1:{port}{}", crate::intake::STATUS_PATH);
    assert_eq!(
        post_form(
            &status_url,
            &status_callback(&sids[3], "delivered"),
            AUTH_TOKEN
        )
        .await,
        reqwest::StatusCode::OK
    );
    let status = resumed.messaging_status().await.unwrap();
    assert_eq!(
        status["verification"]["sms-one"]["last_status"],
        "delivered"
    );
    assert_eq!(status["verification"]["sms-one"]["status_callbacks"], 1);
    resumed.shutdown().await.unwrap();
}

#[tokio::test]
async fn sms_uncertain_send_is_not_retried_after_restart() {
    let root = tempfile::tempdir().unwrap();
    let fixture = Fixture::start().await;
    let model = model().await;
    let gateway = model.gateway(root.path(), vec![]).await;
    let (_, webhook, _) = configure_and_enroll(&gateway, &fixture, "sms-uncertain").await;
    fixture.set_uncertain_next(true);
    let params = p(&[
        ("AccountSid", ACCOUNT),
        ("From", TO),
        ("To", FROM),
        ("Body", "hello"),
        ("MessageSid", "SM10"),
    ]);
    assert_eq!(
        post_form(&webhook, &params, AUTH_TOKEN).await,
        reqwest::StatusCode::OK
    );
    wait_sends(&fixture, 1).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    gateway.shutdown().await.unwrap();

    let resumed = model.gateway(root.path(), vec![]).await;
    wait_status(&resumed, |status| {
        status["verification"]["sms-uncertain"]["ready"] == true
    })
    .await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(fixture.sends().len(), 1);
    assert_eq!(model.requests().len(), 1);
    resumed.shutdown().await.unwrap();
}

#[tokio::test]
async fn consent_replays_and_ambiguous_creates_survive_restart() {
    let root = tempfile::tempdir().unwrap();
    let fixture = Fixture::start().await;
    let model = model().await;
    let gateway = model.gateway(root.path(), vec![]).await;
    let (_, webhook, _) = configure_and_enroll(&gateway, &fixture, "sms-consent").await;
    let inbound = |sid: &str, body: &str| {
        p(&[
            ("AccountSid", ACCOUNT),
            ("From", TO),
            ("To", FROM),
            ("Body", body),
            ("MessageSid", sid),
        ])
    };
    assert_eq!(
        post_form(&webhook, &inbound("SM1", "ambiguous"), AUTH_TOKEN).await,
        reqwest::StatusCode::OK
    );
    wait_sends(&fixture, 1).await;
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert_eq!(fixture.sends().len(), 1);
    assert_eq!(fixture.sends()[0].body, "answer ambiguous");
    for (sid, text) in [("SM2", "START"), ("SM3", "STOP")] {
        assert_eq!(
            post_form(&webhook, &inbound(sid, text), AUTH_TOKEN).await,
            reqwest::StatusCode::OK
        );
    }
    gateway.shutdown().await.unwrap();
    let resumed = model.gateway(root.path(), vec![]).await;
    let status = wait_status(&resumed, |s| {
        s["verification"]["sms-consent"]["ready"] == true
    })
    .await;
    let port = status["verification"]["sms-consent"]["webhook_port"]
        .as_u64()
        .unwrap();
    let webhook = format!("http://127.0.0.1:{port}{}", crate::intake::WEBHOOK_PATH);
    for (sid, text) in [("SM2", "START"), ("SM4", "hello")] {
        assert_eq!(
            post_form(&webhook, &inbound(sid, text), AUTH_TOKEN).await,
            reqwest::StatusCode::OK
        );
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(model.requests().len(), 1);
    assert_eq!(fixture.sends().len(), 1);
    resumed.shutdown().await.unwrap();
}

#[test]
fn deny_only_approval_prompt_never_offers_approval() {
    use mercury_gateway_core::messaging::{DeliveryBody, DeliveryIntent, Prompt, Room, RoomKind};
    let intent = DeliveryIntent {
        id: "approval-deny-only".into(),
        room: Room {
            kind: RoomKind::Direct,
            chat: TO.into(),
            thread: None,
        },
        reply_anchor: None,
        edit_target: None,
        body: DeliveryBody::Prompt {
            action_id: "action-deny-only".into(),
            prompt: Prompt::Approval {
                text: "Approval required:\nCommand shortened\nso only Deny is offered. Review it in the CLI or Desktop app.".into(),
                allow_session: true,
                allow_persistent: true,
                deny_only: true,
            },
        },
    };
    let parts = crate::delivery::prepare(&intent).unwrap();
    assert_eq!(parts.len(), 1);
    let DeliveryBody::Reply(message) = &parts[0].body else {
        panic!("expected a reply message");
    };
    assert!(message.text.ends_with("Reply with /deny"));
    assert!(!message.text.contains("/approve"));
}

#[test]
fn sender_number_must_have_a_country_code_and_at_most_fifteen_digits() {
    for number in ["+", "+01234", "+1234567890123456"] {
        let settings: crate::Settings = serde_json::from_value(json!({
            "account_sid": ACCOUNT,
            "from_number": number,
        }))
        .unwrap();
        assert!(settings.validate().is_err());
    }
}

#[test]
fn callback_configuration_and_installation_track_the_provider_account() {
    use super::{
        Adapter, AdapterFactory, Api, Connection, Factory, Settings, Sms, intake,
        replace_credential,
    };
    let base = json!({"account_sid":ACCOUNT,"from_number":FROM});
    let mut settings: Settings = serde_json::from_value(base.clone()).unwrap();
    assert_eq!(settings.webhook_port, 8766);
    settings.validate().unwrap();
    assert!(!replace_credential(&base, &base));
    for key in [
        "account_sid",
        "from_number",
        "api_origin",
        "webhook_url",
        "status_url",
    ] {
        let mut changed = base.clone();
        changed[key] = Value::from("changed");
        assert!(replace_credential(&base, &changed));
    }
    let status = Arc::new(Mutex::new(Value::Null));
    let factory = Factory {
        settings: settings.clone(),
        status: status.clone(),
    };
    assert_eq!(
        factory.descriptor().capabilities.prompt_text,
        super::PROMPT_TEXT
    );
    let sms = Sms(Arc::new(Connection {
        api: Api::new(
            settings.origin().unwrap(),
            ACCOUNT.into(),
            AUTH_TOKEN.into(),
        )
        .unwrap(),
        settings: settings.clone(),
        auth_token: AUTH_TOKEN.into(),
        status,
    }));
    assert!(!sms.initial_transport_ready());
    let id = sms.verified_installation().unwrap();
    assert_eq!(id.origin.as_deref(), Some("https://api.twilio.com"));
    assert_eq!(id.receiver, Some(format!("sms:{FROM}")));
    settings.webhook_url = Some("https://example.com/test/sms/webhook".into());
    settings.validate().unwrap();
    assert_eq!(
        intake::status_url(&settings, 8888),
        "https://example.com/test/sms/status"
    );
    settings.status_url = Some("http://localhost:8000/custom".into());
    settings.validate().unwrap();
    assert_eq!(
        intake::status_url(&settings, 8888),
        "http://localhost:8000/custom"
    );
    for url in [
        "http://example.com/callback",
        "https://user@example.com/",
        "https://:pass@example.com/",
        "file:///tmp/callback",
    ] {
        settings.status_url = Some(url.into());
        assert!(settings.validate().is_err());
    }
    settings.status_url = None;
    settings.api_origin = Some("http://localhost:8888".into());
    settings.validate().unwrap();
    settings.api_origin = Some("http://example.com:8888".into());
    assert!(settings.validate().is_err());
}
