use super::auth::ServiceAccount;
use reqwest::{Client, StatusCode, Url, header};
use serde_json::{Value, json};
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

pub struct Api {
    origin: Url,
    client: Client,
    account: ServiceAccount,
}

impl Api {
    pub fn new(
        origin: Url,
        token_url: String,
        email: String,
        key_pem: &str,
    ) -> anyhow::Result<Self> {
        let client = Client::builder()
            .timeout(REQUEST_TIMEOUT)
            .build()
            .unwrap_or_else(|_| Client::new());
        let account = ServiceAccount::new(client.clone(), token_url, email, key_pem)?;
        Ok(Self {
            origin,
            client,
            account,
        })
    }

    pub(super) fn client(&self) -> &Client {
        &self.client
    }

    pub async fn verify(&self, cancel: &CancellationToken) -> Result<(), ApiError> {
        self.account.token(cancel).await.map(|_| ())
    }

    pub async fn create_message(
        &self,
        space: &str,
        thread: Option<&str>,
        text: &str,
        cancel: &CancellationToken,
    ) -> Result<String, ApiError> {
        let path = format!("v1/{space}/messages");
        let mut url = self
            .origin
            .join(&path)
            .map_err(|_| ApiError::Configuration)?;
        if thread.is_some() {
            url.query_pairs_mut()
                .append_pair("messageReplyOption", "REPLY_MESSAGE_OR_FAIL");
        }
        let mut body = json!({"text": text});
        if let Some(thread) = thread.filter(|thread| !thread.is_empty()) {
            body["thread"] = json!({"name": thread});
        }
        let token = self.account.token(cancel).await?;
        let request = self
            .client
            .post(url)
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .json(&body);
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
        if !status.is_success() {
            return Err(http_failure(status, retry_after));
        }
        let value: Value = serde_json::from_str(&text).map_err(|_| ApiError::Uncertain)?;
        value["name"]
            .as_str()
            .filter(|name| !name.is_empty())
            .map(str::to_owned)
            .ok_or(ApiError::Uncertain)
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
        status if status.is_server_error() => ApiError::Uncertain,
        status => ApiError::Rejected {
            code: i64::from(status.as_u16()),
            message: status.to_string(),
        },
    }
}

#[test]
fn a_failed_gateway_response_does_not_prove_the_message_was_rejected() {
    assert!(matches!(
        http_failure(StatusCode::BAD_GATEWAY, None),
        ApiError::Uncertain
    ));
    assert!(matches!(
        http_failure(StatusCode::TOO_MANY_REQUESTS, None),
        ApiError::RateLimited { .. }
    ));
}
