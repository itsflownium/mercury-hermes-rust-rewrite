use reqwest::{Client, StatusCode, Url, header};
use ring::digest;
use serde::Deserialize;
use serde_json::{Value, json};
use std::time::Duration;
use tokio_util::sync::CancellationToken;

const REQUEST_TIMEOUT: Duration = Duration::from_secs(25);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Credential {
    pub channel_access_token: String,
    pub channel_secret: String,
}

impl Credential {
    pub fn parse(secret: &str) -> Result<Self, ApiError> {
        let value: Self = serde_json::from_str(secret).map_err(|_| ApiError::Credentials)?;
        let token_ok = (16..=4096).contains(&value.channel_access_token.len())
            && value
                .channel_access_token
                .bytes()
                .all(|byte| byte.is_ascii_graphic());
        let secret_ok = (16..=256).contains(&value.channel_secret.len())
            && value
                .channel_secret
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"-_".contains(&byte));
        if !token_ok || !secret_ok {
            return Err(ApiError::Credentials);
        }
        Ok(value)
    }
}

#[derive(Clone, Debug)]
pub struct BotInfo {
    pub user_id: String,
    pub display_name: String,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Quota {
    Unlimited,
    Limited(u64),
}

#[derive(Debug)]
pub enum ApiError {
    Cancelled,
    Credentials,
    Configuration,
    RateLimited { retry_after: Duration },
    Retryable,
    Network,
    Rejected,
    ReplyTokenInvalid,
    DuplicateRetryKey { receipt: String },
    Uncertain,
}

pub struct Api {
    origin: Url,
    credential: Credential,
    client: Client,
}

impl Api {
    pub fn new(origin: Url, credential: Credential) -> Self {
        let client = Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(CONNECT_TIMEOUT)
            .timeout(REQUEST_TIMEOUT)
            .build()
            .unwrap_or_else(|_| Client::new());
        Self {
            origin,
            credential,
            client,
        }
    }

    pub fn channel_secret(&self) -> &str {
        &self.credential.channel_secret
    }

    fn endpoint(&self, path: &str) -> Result<Url, ApiError> {
        self.origin.join(path).map_err(|_| ApiError::Configuration)
    }

    pub async fn bot_info(&self, cancel: &CancellationToken) -> Result<BotInfo, ApiError> {
        let url = self.endpoint("v2/bot/info")?;
        let request = self
            .client
            .get(url)
            .bearer_auth(&self.credential.channel_access_token);
        let response = send(request, cancel).await?;
        let status = response.status();
        let retry_after = retry_after(&response);
        let text = read_text(response, cancel).await?;
        let value = parse_json(&text, status, retry_after)?;
        if !status.is_success() {
            return Err(http_failure(status, retry_after));
        }
        let user_id = value["userId"]
            .as_str()
            .filter(|value| !value.is_empty())
            .ok_or(ApiError::Uncertain)?
            .to_owned();
        let display_name = value["displayName"].as_str().unwrap_or_default().to_owned();
        Ok(BotInfo {
            user_id,
            display_name,
        })
    }

    pub async fn reply(
        &self,
        token: &str,
        messages: &[Value],
        cancel: &CancellationToken,
    ) -> Result<String, ApiError> {
        let url = self.endpoint("v2/bot/message/reply")?;
        let request = self
            .client
            .post(url)
            .bearer_auth(&self.credential.channel_access_token)
            .json(&json!({"replyToken": token, "messages": messages}));
        let response = send(request, cancel).await?;
        let status = response.status();
        let retry_after = retry_after(&response);
        let request_id = header_string(&response, "x-line-request-id");
        let text = read_text(response, cancel).await?;
        let value = parse_json(&text, status, retry_after)?;
        if status.is_success() {
            return Ok(request_id
                .or_else(|| sent_message_id(&value))
                .unwrap_or_else(|| "accepted".into()));
        }
        if status == StatusCode::BAD_REQUEST && reply_token_invalid(&value) {
            return Err(ApiError::ReplyTokenInvalid);
        }
        Err(http_failure(status, retry_after))
    }

    pub async fn push(
        &self,
        to: &str,
        messages: &[Value],
        retry_key: &str,
        cancel: &CancellationToken,
    ) -> Result<String, ApiError> {
        let url = self.endpoint("v2/bot/message/push")?;
        let request = self
            .client
            .post(url)
            .bearer_auth(&self.credential.channel_access_token)
            .header("x-line-retry-key", retry_key)
            .json(&json!({"to": to, "messages": messages}));
        let response = send(request, cancel).await?;
        let status = response.status();
        let retry_after = retry_after(&response);
        let request_id = header_string(&response, "x-line-request-id");
        let accepted_id = header_string(&response, "x-line-accepted-request-id");
        let text = read_text(response, cancel).await?;
        let value = parse_json(&text, status, retry_after)?;
        if status.is_success() {
            return Ok(request_id
                .or_else(|| sent_message_id(&value))
                .unwrap_or_else(|| "accepted".into()));
        }
        if status == StatusCode::CONFLICT {
            return Err(duplicate_result(accepted_id, &value));
        }
        Err(http_failure(status, retry_after))
    }

    pub async fn push_allowed(&self, cancel: &CancellationToken) -> Result<bool, ApiError> {
        match self.quota(cancel).await? {
            Quota::Unlimited => Ok(true),
            Quota::Limited(limit) => Ok(self.consumption(cancel).await? < limit),
        }
    }

    async fn quota(&self, cancel: &CancellationToken) -> Result<Quota, ApiError> {
        let url = self.endpoint("v2/bot/message/quota")?;
        let request = self
            .client
            .get(url)
            .bearer_auth(&self.credential.channel_access_token);
        let response = send(request, cancel).await?;
        let status = response.status();
        let retry_after = retry_after(&response);
        let text = read_text(response, cancel).await?;
        let value = parse_json(&text, status, retry_after)?;
        if !status.is_success() {
            return Err(http_failure(status, retry_after));
        }
        match value["type"].as_str() {
            Some("none") => Ok(Quota::Unlimited),
            Some("limited") => value["value"]
                .as_u64()
                .map(Quota::Limited)
                .ok_or(ApiError::Uncertain),
            _ => Err(ApiError::Uncertain),
        }
    }

    async fn consumption(&self, cancel: &CancellationToken) -> Result<u64, ApiError> {
        let url = self.endpoint("v2/bot/message/quota/consumption")?;
        let request = self
            .client
            .get(url)
            .bearer_auth(&self.credential.channel_access_token);
        let response = send(request, cancel).await?;
        let status = response.status();
        let retry_after = retry_after(&response);
        let text = read_text(response, cancel).await?;
        let value = parse_json(&text, status, retry_after)?;
        if !status.is_success() {
            return Err(http_failure(status, retry_after));
        }
        value["totalUsage"].as_u64().ok_or(ApiError::Uncertain)
    }
}

pub fn retry_key(delivery_id: &str, part: u32) -> String {
    let mut context = digest::Context::new(&digest::SHA256);
    context.update(b"line-push:");
    context.update(delivery_id.as_bytes());
    context.update(b":");
    context.update(part.to_string().as_bytes());
    let hash = context.finish();
    let mut bytes = [0_u8; 16];
    bytes.copy_from_slice(&hash.as_ref()[..16]);
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        bytes[0],
        bytes[1],
        bytes[2],
        bytes[3],
        bytes[4],
        bytes[5],
        bytes[6],
        bytes[7],
        bytes[8],
        bytes[9],
        bytes[10],
        bytes[11],
        bytes[12],
        bytes[13],
        bytes[14],
        bytes[15],
    )
}

async fn send(
    request: reqwest::RequestBuilder,
    cancel: &CancellationToken,
) -> Result<reqwest::Response, ApiError> {
    tokio::select! {
        _ = cancel.cancelled() => Err(ApiError::Cancelled),
        response = request.send() => response.map_err(|_| ApiError::Network),
    }
}

async fn read_text(
    response: reqwest::Response,
    cancel: &CancellationToken,
) -> Result<String, ApiError> {
    tokio::select! {
        _ = cancel.cancelled() => Err(ApiError::Cancelled),
        text = response.text() => text.map_err(|_| ApiError::Network),
    }
}

fn parse_json(
    text: &str,
    status: StatusCode,
    retry_after: Option<Duration>,
) -> Result<Value, ApiError> {
    if text.trim().is_empty() {
        return Ok(Value::Null);
    }
    serde_json::from_str(text).map_err(|_| {
        if status.is_success() || status == StatusCode::CONFLICT {
            ApiError::Uncertain
        } else {
            http_failure(status, retry_after)
        }
    })
}

fn header_string(response: &reqwest::Response, name: &str) -> Option<String> {
    response
        .headers()
        .get(name)
        .and_then(|value| value.to_str().ok())
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
}

fn duplicate_result(accepted_id: Option<String>, value: &Value) -> ApiError {
    match accepted_id.filter(|id| !id.trim().is_empty()).or_else(|| sent_message_id(value)) {
        Some(receipt) => ApiError::DuplicateRetryKey { receipt },
        None => ApiError::Uncertain,
    }
}

#[test]
fn an_unverified_conflict_or_malformed_success_is_uncertain() {
    assert!(matches!(duplicate_result(None, &Value::Null), ApiError::Uncertain));
    assert!(matches!(
        parse_json("invalid", StatusCode::OK, None),
        Err(ApiError::Uncertain)
    ));
    assert!(matches!(
        duplicate_result(Some("accepted-id".into()), &Value::Null),
        ApiError::DuplicateRetryKey { receipt } if receipt == "accepted-id"
    ));
}

fn sent_message_id(value: &Value) -> Option<String> {
    value["sentMessages"]
        .as_array()
        .and_then(|messages| messages.first())
        .and_then(|message| message["id"].as_str())
        .filter(|id| !id.trim().is_empty())
        .map(str::to_owned)
}

fn retry_after(response: &reqwest::Response) -> Option<Duration> {
    response
        .headers()
        .get(header::RETRY_AFTER)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.trim().parse::<u64>().ok())
        .map(Duration::from_secs)
}

fn reply_token_invalid(value: &Value) -> bool {
    value["message"]
        .as_str()
        .is_some_and(|message| message.to_ascii_lowercase().contains("reply token"))
}

fn http_failure(status: StatusCode, retry_after: Option<Duration>) -> ApiError {
    match status {
        StatusCode::TOO_MANY_REQUESTS => ApiError::RateLimited {
            retry_after: retry_after.unwrap_or(Duration::from_secs(1)),
        },
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => ApiError::Credentials,
        status if status.is_server_error() => ApiError::Retryable,
        _ => ApiError::Rejected,
    }
}
