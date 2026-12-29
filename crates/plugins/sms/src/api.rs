use reqwest::{Client, StatusCode, Url, header};
use serde_json::Value;
use std::time::Duration;
use tokio_util::sync::CancellationToken;

const REQUEST_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Debug)]
pub enum ApiError {
    Cancelled,
    Credentials,
    Configuration,
    RateLimited { retry_after: Duration },
    Retryable,
    Network,
    Rejected { code: i64, message: String },
    Uncertain,
}

pub struct Message {
    pub sid: String,
    pub status: String,
}

pub struct Api {
    origin: Url,
    account_sid: String,
    auth_token: String,
    client: Client,
}

impl Api {
    pub fn new(origin: Url, account_sid: String, auth_token: String) -> Result<Self, ApiError> {
        let client = Client::builder()
            .timeout(REQUEST_TIMEOUT)
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|_| ApiError::Configuration)?;
        Ok(Self {
            origin,
            account_sid,
            auth_token,
            client,
        })
    }

    fn url(&self, path: &str) -> Result<Url, ApiError> {
        self.origin.join(path).map_err(|_| ApiError::Configuration)
    }

    pub async fn account(&self, cancel: &CancellationToken) -> Result<(), ApiError> {
        let path = format!("/2010-04-01/Accounts/{}.json", self.account_sid);
        let url = self.url(&path)?;
        let request = self
            .client
            .get(url)
            .basic_auth(&self.account_sid, Some(&self.auth_token));
        let response = tokio::select! {
            _ = cancel.cancelled() => return Err(ApiError::Cancelled),
            response = request.send() => response.map_err(|_| ApiError::Network)?,
        };
        let status = response.status();
        let retry_after = retry_after(&response);
        let text = tokio::select! {
            _ = cancel.cancelled() => return Err(ApiError::Cancelled),
            text = response.text() => text.map_err(|_| ApiError::Network)?,
        };
        if !status.is_success() {
            return Err(http_failure(status, retry_after));
        }
        let value: Value = serde_json::from_str(&text).map_err(|_| ApiError::Uncertain)?;
        if value["sid"].as_str() != Some(self.account_sid.as_str()) || value["status"] != "active" {
            return Err(ApiError::Credentials);
        }
        Ok(())
    }

    pub async fn send_message(
        &self,
        from: &str,
        to: &str,
        body: &str,
        status_callback: &str,
        cancel: &CancellationToken,
    ) -> Result<Message, ApiError> {
        let path = format!("/2010-04-01/Accounts/{}/Messages.json", self.account_sid);
        let url = self.url(&path)?;
        let form = form_urlencoded::Serializer::new(String::new())
            .append_pair("From", from)
            .append_pair("To", to)
            .append_pair("Body", body)
            .append_pair("StatusCallback", status_callback)
            .finish();
        let request = self
            .client
            .post(url)
            .basic_auth(&self.account_sid, Some(&self.auth_token))
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body(form);
        let response = tokio::select! {
            _ = cancel.cancelled() => return Err(ApiError::Cancelled),
            response = request.send() => response.map_err(|_| ApiError::Uncertain)?,
        };
        let status = response.status();
        let retry_after = retry_after(&response);
        let text = tokio::select! {
            _ = cancel.cancelled() => return Err(ApiError::Cancelled),
            text = response.text() => text.map_err(|_| ApiError::Uncertain)?,
        };
        if status.is_server_error() {
            return Err(ApiError::Uncertain);
        }
        if !status.is_success() {
            return Err(http_failure(status, retry_after));
        }
        let value: Value = serde_json::from_str(&text).map_err(|_| ApiError::Uncertain)?;
        let sid = value["sid"]
            .as_str()
            .filter(|sid| !sid.trim().is_empty())
            .ok_or(ApiError::Uncertain)?
            .to_owned();
        let status = value["status"]
            .as_str()
            .filter(|status| !status.is_empty())
            .unwrap_or("queued")
            .to_owned();
        Ok(Message { sid, status })
    }
}

fn retry_after(response: &reqwest::Response) -> Option<Duration> {
    response
        .headers()
        .get(header::RETRY_AFTER)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.trim().parse::<u64>().ok())
        .map(Duration::from_secs)
}

fn http_failure(status: StatusCode, retry_after: Option<Duration>) -> ApiError {
    match status {
        StatusCode::TOO_MANY_REQUESTS => ApiError::RateLimited {
            retry_after: retry_after.unwrap_or(Duration::from_secs(1)),
        },
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => ApiError::Credentials,
        status if status.is_server_error() => ApiError::Retryable,
        status => ApiError::Rejected {
            code: i64::from(status.as_u16()),
            message: status.to_string(),
        },
    }
}

#[test]
fn throttling_honors_the_providers_retry_after_header() {
    for (header_value, expected) in [(" 19 ", Some(Duration::from_secs(19))), ("later", None)] {
        let response = axum::http::Response::builder()
            .header(header::RETRY_AFTER, header_value)
            .body("")
            .unwrap()
            .into();
        assert_eq!(retry_after(&response), expected);
    }
}

#[tokio::test]
async fn enrollment_requires_the_active_account_without_redirects() {
    use axum::{Json, Router, response::Redirect, routing::get};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = Url::parse(&format!("http://{}", listener.local_addr().unwrap())).unwrap();
    let app = Router::new()
        .route(
            "/2010-04-01/Accounts/one.json",
            get(|| async { Json(serde_json::json!({"sid":"other","status":"active"})) }),
        )
        .route(
            "/2010-04-01/Accounts/two.json",
            get(|| async { Json(serde_json::json!({"sid":"two","status":"suspended"})) }),
        )
        .route(
            "/2010-04-01/Accounts/three.json",
            get(|| async { Redirect::temporary("/unexpected") }),
        )
        .route(
            "/unexpected",
            get(|| async { Json(serde_json::json!({"sid":"three","status":"active"})) }),
        );
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let cancel = CancellationToken::new();
    for sid in ["one", "two", "three"] {
        let api = Api::new(url.clone(), sid.into(), "fixture".into()).unwrap();
        assert!(api.account(&cancel).await.is_err());
    }
    server.abort();
}

#[tokio::test]
async fn accepted_send_preserves_provider_status_and_needs_a_real_sid() {
    use axum::{Json, Router, routing::post};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = Url::parse(&format!("http://{}", listener.local_addr().unwrap())).unwrap();
    let app = Router::new().route(
        "/2010-04-01/Accounts/test/Messages.json",
        post(|form: String| async move {
            let sid = if form.contains("Body=missing") {
                " "
            } else {
                "SM1"
            };
            Json(serde_json::json!({"sid": sid, "status": "sent"}))
        }),
    );
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let api = Api::new(url, "test".into(), "fixture".into()).unwrap();
    let cancel = CancellationToken::new();
    let send = |body| api.send_message("from", "to", body, "callback", &cancel);
    let sent = send("hello").await.unwrap();
    assert_eq!(sent.sid, "SM1");
    assert_eq!(sent.status, "sent");
    assert!(matches!(send("missing").await, Err(ApiError::Uncertain)));
    server.abort();
}

#[test]
fn verification_distinguishes_temporary_failures_from_rejected_requests() {
    assert!(matches!(
        http_failure(StatusCode::BAD_GATEWAY, None),
        ApiError::Retryable
    ));
    assert!(matches!(
        http_failure(StatusCode::BAD_REQUEST, None),
        ApiError::Rejected { code: 400, .. }
    ));
}
