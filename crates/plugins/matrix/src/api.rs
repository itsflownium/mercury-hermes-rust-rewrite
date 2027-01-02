use mercury_matrix_protocol::sync::{
    JoinResponse, KeysQueryResponse, MessagesResponse, SendEventResponse, SyncResponse,
    UploadResponse, WhoAmI,
};
use reqwest::{
    Method, StatusCode, Url,
    header::{ACCEPT, CONTENT_TYPE, RETRY_AFTER},
};
use serde_json::{Value, json};
use std::time::Duration;
use tokio_util::sync::CancellationToken;

const JSON_LIMIT: usize = 8 * 1024 * 1024;
const ERROR_LIMIT: usize = 16 * 1024;

#[derive(Clone, Debug)]
pub enum ApiError {
    Cancelled,
    Credentials,
    Configuration,
    Forbidden,
    NotFound,
    Invalid,
    RateLimited { retry_after: Duration },
    Retryable,
    Uncertain,
}

pub struct Api {
    client: reqwest::Client,
    base: Url,
    token: String,
}

impl Api {
    pub fn new(base: Url, token: String) -> Self {
        let client = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .user_agent("mercury-matrix-plugin")
            .build()
            .expect("Matrix HTTP client");
        Self {
            client,
            base,
            token,
        }
    }

    fn endpoint(&self, segments: &[&str]) -> Result<Url, ApiError> {
        let mut url = self.base.clone();
        {
            let mut path = url
                .path_segments_mut()
                .map_err(|_| ApiError::Configuration)?;
            path.pop_if_empty();
            path.extend(segments);
        }
        Ok(url)
    }

    async fn send(
        &self,
        method: Method,
        url: Url,
        body: Option<&Value>,
        cancel: &CancellationToken,
        max_bytes: usize,
    ) -> Result<(StatusCode, Value), ApiError> {
        if cancel.is_cancelled() {
            return Err(ApiError::Cancelled);
        }
        let mut request = self
            .client
            .request(method, url)
            .bearer_auth(&self.token)
            .header(ACCEPT, "application/json");
        if let Some(body) = body {
            request = request.json(body);
        }
        let response = tokio::select! {
            _ = cancel.cancelled() => return Err(ApiError::Cancelled),
            result = request.send() => result.map_err(request_error)?,
        };
        let status = response.status();
        let retry_after = retry_after_header(response.headers());
        if response
            .content_length()
            .is_some_and(|len| len > max_bytes as u64)
        {
            return Err(ApiError::Invalid);
        }
        let bytes = tokio::select! {
            _ = cancel.cancelled() => return Err(ApiError::Cancelled),
            result = response.bytes() => result.map_err(|_| ApiError::Uncertain)?,
        };
        if bytes.len() > max_bytes {
            return Err(ApiError::Invalid);
        }
        if !status.is_success() {
            return Err(status_error(status, &bytes, retry_after));
        }
        if bytes.is_empty() {
            return Ok((status, Value::Null));
        }
        let value = serde_json::from_slice(&bytes).map_err(|_| ApiError::Invalid)?;
        Ok((status, value))
    }

    pub async fn versions(&self, cancel: &CancellationToken) -> Result<Vec<String>, ApiError> {
        let url = self.endpoint(&["_matrix", "client", "versions"])?;
        let (_, value) = self
            .send(Method::GET, url, None, cancel, JSON_LIMIT)
            .await?;
        let versions = value["versions"]
            .as_array()
            .ok_or(ApiError::Invalid)?
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect::<Vec<_>>();
        if versions.is_empty() {
            return Err(ApiError::Configuration);
        }
        Ok(versions)
    }

    pub async fn whoami(&self, cancel: &CancellationToken) -> Result<WhoAmI, ApiError> {
        let url = self.endpoint(&["_matrix", "client", "v3", "account", "whoami"])?;
        let (_, value) = self
            .send(Method::GET, url, None, cancel, JSON_LIMIT)
            .await?;
        serde_json::from_value(value).map_err(|_| ApiError::Invalid)
    }

    pub async fn keys_query(
        &self,
        users: &[String],
        cancel: &CancellationToken,
    ) -> Result<KeysQueryResponse, ApiError> {
        let url = self.endpoint(&["_matrix", "client", "v3", "keys", "query"])?;
        let mut device_keys = serde_json::Map::new();
        for user in users {
            device_keys.insert(user.clone(), json!([]));
        }
        let body = json!({"device_keys": device_keys});
        let (_, value) = self
            .send(Method::POST, url, Some(&body), cancel, JSON_LIMIT)
            .await?;
        serde_json::from_value(value).map_err(|_| ApiError::Invalid)
    }

    pub async fn sync(
        &self,
        since: Option<&str>,
        timeout_ms: u64,
        cancel: &CancellationToken,
    ) -> Result<SyncResponse, ApiError> {
        let mut url = self.endpoint(&["_matrix", "client", "v3", "sync"])?;
        {
            let mut query = url.query_pairs_mut();
            if let Some(since) = since {
                query.append_pair("since", since);
            }
            query.append_pair("timeout", &timeout_ms.to_string());
        }
        let (_, value) = self
            .send(Method::GET, url, None, cancel, JSON_LIMIT)
            .await?;
        serde_json::from_value(value).map_err(|_| ApiError::Invalid)
    }

    pub async fn join(
        &self,
        room_id: &str,
        cancel: &CancellationToken,
    ) -> Result<String, ApiError> {
        let url = self.endpoint(&["_matrix", "client", "v3", "join", room_id])?;
        let (_, value) = self
            .send(Method::POST, url, Some(&json!({})), cancel, JSON_LIMIT)
            .await?;
        let response: JoinResponse =
            serde_json::from_value(value).map_err(|_| ApiError::Invalid)?;
        Ok(response.room_id.unwrap_or_else(|| room_id.to_owned()))
    }

    pub async fn messages(
        &self,
        room_id: &str,
        from: &str,
        limit: usize,
        cancel: &CancellationToken,
    ) -> Result<MessagesResponse, ApiError> {
        let mut url = self.endpoint(&["_matrix", "client", "v3", "rooms", room_id, "messages"])?;
        {
            let mut query = url.query_pairs_mut();
            query.append_pair("from", from);
            query.append_pair("dir", "b");
            query.append_pair("limit", &limit.to_string());
        }
        let (_, value) = self
            .send(Method::GET, url, None, cancel, JSON_LIMIT)
            .await?;
        serde_json::from_value(value).map_err(|_| ApiError::Invalid)
    }

    pub async fn member(
        &self,
        room_id: &str,
        user_id: &str,
        cancel: &CancellationToken,
    ) -> Result<Option<String>, ApiError> {
        let url = self.endpoint(&[
            "_matrix",
            "client",
            "v3",
            "rooms",
            room_id,
            "state",
            "m.room.member",
            user_id,
        ])?;
        match self.send(Method::GET, url, None, cancel, JSON_LIMIT).await {
            Ok((_, value)) => Ok(value
                .get("membership")
                .and_then(Value::as_str)
                .map(str::to_owned)),
            Err(ApiError::NotFound) => Ok(None),
            Err(error) => Err(error),
        }
    }

    pub async fn send_event(
        &self,
        room_id: &str,
        event_type: &str,
        txn_id: &str,
        content: &Value,
        cancel: &CancellationToken,
    ) -> Result<String, ApiError> {
        let url = self.endpoint(&[
            "_matrix", "client", "v3", "rooms", room_id, "send", event_type, txn_id,
        ])?;
        let (_, value) = self
            .send(Method::PUT, url, Some(content), cancel, JSON_LIMIT)
            .await?;
        let response: SendEventResponse =
            serde_json::from_value(value).map_err(|_| ApiError::Uncertain)?;
        if response.event_id.is_empty() {
            return Err(ApiError::Uncertain);
        }
        Ok(response.event_id)
    }

    pub async fn upload(
        &self,
        filename: &str,
        content_type: &str,
        bytes: Vec<u8>,
        cancel: &CancellationToken,
    ) -> Result<String, ApiError> {
        let mut url = self.endpoint(&["_matrix", "media", "v3", "upload"])?;
        url.query_pairs_mut().append_pair("filename", filename);
        if cancel.is_cancelled() {
            return Err(ApiError::Cancelled);
        }
        let request = self
            .client
            .post(url)
            .bearer_auth(&self.token)
            .header(CONTENT_TYPE, content_type)
            .body(bytes);
        let response = tokio::select! {
            _ = cancel.cancelled() => return Err(ApiError::Cancelled),
            result = request.send() => result.map_err(request_error)?,
        };
        let status = response.status();
        let retry_after = retry_after_header(response.headers());
        let bytes = tokio::select! {
            _ = cancel.cancelled() => return Err(ApiError::Cancelled),
            result = response.bytes() => result.map_err(|_| ApiError::Uncertain)?,
        };
        if !status.is_success() {
            return Err(status_error(status, &bytes, retry_after));
        }
        let response: UploadResponse =
            serde_json::from_slice(&bytes).map_err(|_| ApiError::Uncertain)?;
        if !response.content_uri.starts_with("mxc://") {
            return Err(ApiError::Invalid);
        }
        Ok(response.content_uri)
    }

    pub async fn download(
        &self,
        server: &str,
        media_id: &str,
        max_bytes: usize,
        cancel: &CancellationToken,
    ) -> Result<(String, Vec<u8>), ApiError> {
        let url = self.endpoint(&[
            "_matrix", "client", "v1", "media", "download", server, media_id,
        ])?;
        if cancel.is_cancelled() {
            return Err(ApiError::Cancelled);
        }
        let request = self
            .client
            .get(url)
            .bearer_auth(&self.token)
            .header(ACCEPT, "*/*");
        let response = tokio::select! {
            _ = cancel.cancelled() => return Err(ApiError::Cancelled),
            result = request.send() => result.map_err(request_error)?,
        };
        let status = response.status();
        let retry_after = retry_after_header(response.headers());
        if !status.is_success() {
            let bytes = response.bytes().await.unwrap_or_default();
            return Err(status_error(status, &bytes, retry_after));
        }
        let content_type = response
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .unwrap_or("application/octet-stream")
            .split(';')
            .next()
            .unwrap_or("application/octet-stream")
            .trim()
            .to_owned();
        if response
            .content_length()
            .is_some_and(|len| len > max_bytes as u64)
        {
            return Err(ApiError::Invalid);
        }
        let mut response = response;
        let mut bytes = Vec::new();
        loop {
            let chunk = tokio::select! {
                _ = cancel.cancelled() => return Err(ApiError::Cancelled),
                chunk = response.chunk() => chunk.map_err(|_| ApiError::Uncertain)?,
            };
            let Some(chunk) = chunk else {
                break;
            };
            if chunk.len() > max_bytes.saturating_sub(bytes.len()) {
                return Err(ApiError::Invalid);
            }
            bytes.extend_from_slice(&chunk);
        }
        Ok((content_type, bytes))
    }
}

fn request_error(error: reqwest::Error) -> ApiError {
    if error.is_connect() || error.is_builder() {
        ApiError::Retryable
    } else {
        ApiError::Uncertain
    }
}

fn status_error(status: StatusCode, bytes: &[u8], retry_after: Option<Duration>) -> ApiError {
    let body: Value =
        serde_json::from_slice(&bytes[..bytes.len().min(ERROR_LIMIT)]).unwrap_or(Value::Null);
    let code = body
        .get("errcode")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let retry_after = body
        .get("retry_after_ms")
        .and_then(Value::as_u64)
        .map(Duration::from_millis)
        .or(retry_after)
        .unwrap_or_else(|| Duration::from_secs(1));
    match status {
        StatusCode::UNAUTHORIZED => ApiError::Credentials,
        StatusCode::FORBIDDEN => ApiError::Forbidden,
        StatusCode::NOT_FOUND => ApiError::NotFound,
        StatusCode::TOO_MANY_REQUESTS => ApiError::RateLimited { retry_after },
        StatusCode::BAD_REQUEST | StatusCode::CONFLICT => ApiError::Invalid,
        _ if code == "M_UNKNOWN_TOKEN" => ApiError::Credentials,
        _ if code == "M_FORBIDDEN" => ApiError::Forbidden,
        _ if code == "M_NOT_FOUND" => ApiError::NotFound,
        _ if code == "M_LIMIT_EXCEEDED" => ApiError::RateLimited { retry_after },
        _ if status.is_server_error() => ApiError::Retryable,
        _ => ApiError::Invalid,
    }
}

fn retry_after_header(headers: &reqwest::header::HeaderMap) -> Option<Duration> {
    headers
        .get(RETRY_AFTER)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<u64>().ok())
        .map(|seconds| Duration::from_secs(seconds.max(1)))
}
