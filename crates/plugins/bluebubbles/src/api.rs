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
    password: String,
    client: Client,
}

impl Api {
    pub fn new(origin: Url, password: String) -> Self {
        let client = Client::builder()
            .timeout(REQUEST_TIMEOUT)
            .build()
            .unwrap_or_else(|_| Client::new());
        Self {
            origin,
            password,
            client,
        }
    }

    fn url(&self, path: &str) -> Result<Url, ApiError> {
        let mut url = self
            .origin
            .join(path)
            .map_err(|_| ApiError::Configuration)?;
        url.query_pairs_mut()
            .append_pair("password", &self.password);
        Ok(url)
    }

    pub async fn server_info(&self, cancel: &CancellationToken) -> Result<(), ApiError> {
        let url = self.url("api/v1/server/info")?;
        let response = tokio::select! {
            _ = cancel.cancelled() => return Err(ApiError::Cancelled),
            response = self.client.get(url).send() => response.map_err(|_| ApiError::Network)?,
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
        if !value["data"].is_object() {
            return Err(ApiError::Uncertain);
        }
        Ok(())
    }

    pub async fn register_webhook(
        &self,
        url: &str,
        cancel: &CancellationToken,
    ) -> Result<String, ApiError> {
        let endpoint = self.url("api/v1/webhook")?;
        let body = json!({
            "url": url,
            "events": ["new-message"],
        });
        let response = tokio::select! {
            _ = cancel.cancelled() => return Err(ApiError::Cancelled),
            response = self.client.post(endpoint).json(&body).send() => response.map_err(|_| ApiError::Uncertain)?,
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
        value["data"]["id"]
            .as_str()
            .filter(|id| !id.is_empty())
            .map(str::to_owned)
            .ok_or(ApiError::Uncertain)
    }

    pub async fn send_text(
        &self,
        chat_guid: &str,
        temp_guid: &str,
        message: &str,
        cancel: &CancellationToken,
    ) -> Result<String, ApiError> {
        let url = self.url("api/v1/message/text")?;
        let body = json!({
            "chatGuid": chat_guid,
            "tempGuid": temp_guid,
            "message": message,
            "method": "apple-script",
        });
        let response = tokio::select! {
            _ = cancel.cancelled() => return Err(ApiError::Cancelled),
            response = self.client.post(url).json(&body).send() => response.map_err(|_| ApiError::Uncertain)?,
        };
        let status = response.status();
        if status.is_server_error() {
            return Err(ApiError::Uncertain);
        }
        let retry_after = retry_after(&response);
        let text = tokio::select! {
            _ = cancel.cancelled() => return Err(ApiError::Cancelled),
            text = response.text() => text.map_err(|_| ApiError::Uncertain)?,
        };
        if !status.is_success() {
            return Err(http_failure(status, retry_after));
        }
        let value: Value = serde_json::from_str(&text).map_err(|_| ApiError::Uncertain)?;
        value["data"]["guid"]
            .as_str()
            .filter(|guid| !guid.is_empty())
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
        status if status.is_server_error() => ApiError::Retryable,
        status => ApiError::Rejected {
            code: i64::from(status.as_u16()),
            message: status.to_string(),
        },
    }
}
