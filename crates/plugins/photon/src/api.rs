use reqwest::{Client, StatusCode, Url, header};
use serde_json::{Value, json};
use std::time::Duration;
use tokio_util::sync::CancellationToken;

const REQUEST_TIMEOUT: Duration = Duration::from_secs(15);
const TOKEN_HEADER: &str = "x-photon-sidecar-token";
const PROJECT_HEADER: &str = "x-photon-project-id";

#[derive(Clone, Debug)]
pub struct VerifiedLine {
    pub project_id: String,
    pub line: String,
    pub phone: Option<String>,
    pub capabilities: Value,
}

#[derive(Clone, Debug)]
pub struct HistoryMessage {
    pub message_id: String,
    pub project_id: String,
    pub line: String,
    pub space_id: String,
    pub operation_key: String,
}

#[derive(Clone, Debug)]
pub struct RejectedMessage {
    pub project_id: String,
    pub line: String,
    pub space_id: String,
    pub operation_key: String,
    pub reason: String,
}

#[derive(Clone, Debug, Default)]
pub struct History {
    pub messages: Vec<HistoryMessage>,
    pub rejected: Vec<RejectedMessage>,
}

#[derive(Debug)]
pub enum ApiError {
    Cancelled,
    Credentials,
    Configuration,
    Gone,
    RateLimited { retry_after: Duration },
    Retryable,
    Network,
    Rejected { code: i64, message: String },
    Uncertain,
}

pub struct Api {
    origin: Url,
    project_id: String,
    token: String,
    client: Client,
    stream_client: Client,
}

pub(crate) fn sidecar_token(project_id: &str, secret: &str) -> String {
    let digest = ring::digest::digest(
        &ring::digest::SHA256,
        format!("mercury-photon-sidecar\0{project_id}\0{secret}").as_bytes(),
    );
    digest
        .as_ref()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

impl Api {
    pub fn new(origin: Url, project_id: String, token: String) -> Result<Self, ApiError> {
        // Both clients carry private sidecar headers. Keep them on the enrolled origin.
        let local = || {
            Client::builder()
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
        };
        let client = local()
            .timeout(REQUEST_TIMEOUT)
            .build()
            .map_err(|_| ApiError::Configuration)?;
        let stream_client = local()
            .connect_timeout(REQUEST_TIMEOUT)
            .build()
            .map_err(|_| ApiError::Configuration)?;
        Ok(Self {
            origin,
            project_id,
            token,
            client,
            stream_client,
        })
    }

    fn url(&self, path: &str) -> Result<Url, ApiError> {
        self.origin.join(path).map_err(|_| ApiError::Configuration)
    }

    fn request(&self, method: reqwest::Method, url: Url) -> reqwest::RequestBuilder {
        self.client
            .request(method, url)
            .header(TOKEN_HEADER, &self.token)
            .header(PROJECT_HEADER, &self.project_id)
    }

    async fn response_json(
        &self,
        request: reqwest::RequestBuilder,
        cancel: &CancellationToken,
    ) -> Result<(StatusCode, Value), ApiError> {
        let response = tokio::select! {
            _ = cancel.cancelled() => return Err(ApiError::Cancelled),
            response = request.send() => response.map_err(network_failure)?,
        };
        let status = response.status();
        let text = tokio::select! {
            _ = cancel.cancelled() => return Err(ApiError::Cancelled),
            text = response.text() => text.map_err(|_| ApiError::Retryable)?,
        };
        let value = serde_json::from_str(&text).unwrap_or(Value::Null);
        Ok((status, value))
    }

    fn read_failure(status: StatusCode, value: &Value, retry_after: Option<Duration>) -> ApiError {
        match status {
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => ApiError::Credentials,
            StatusCode::GONE => ApiError::Gone,
            StatusCode::TOO_MANY_REQUESTS => ApiError::RateLimited {
                retry_after: retry_after.unwrap_or_else(|| retry_after_body(value)),
            },
            status if status.is_server_error() => ApiError::Retryable,
            status => ApiError::Rejected {
                code: i64::from(status.as_u16()),
                message: error_message(value).unwrap_or_else(|| status.to_string()),
            },
        }
    }

    pub async fn verify(&self, cancel: &CancellationToken) -> Result<VerifiedLine, ApiError> {
        let url = self.url("/verify")?;
        let request = self
            .request(reqwest::Method::POST, url)
            .json(&json!({"projectId": self.project_id}));
        let (status, value) = self.response_json(request, cancel).await?;
        if !status.is_success() {
            return Err(Self::read_failure(status, &value, None));
        }
        if value["ok"] != true {
            return Err(ApiError::Credentials);
        }
        let project_id = value["projectId"]
            .as_str()
            .filter(|id| !id.is_empty())
            .ok_or(ApiError::Credentials)?
            .to_owned();
        let line = value["line"]
            .as_str()
            .filter(|line| !line.is_empty())
            .ok_or(ApiError::Credentials)?
            .to_owned();
        let phone = value["phone"].as_str().map(str::to_owned);
        Ok(VerifiedLine {
            project_id,
            line,
            phone,
            capabilities: value["capabilities"].clone(),
        })
    }

    pub async fn inbound(
        &self,
        after: Option<&str>,
        cancel: &CancellationToken,
    ) -> Result<reqwest::Response, ApiError> {
        let mut url = self.url("/inbound")?;
        if let Some(after) = after {
            url.query_pairs_mut().append_pair("after", after);
        }
        let request = self
            .stream_client
            .request(reqwest::Method::GET, url)
            .header(TOKEN_HEADER, &self.token)
            .header(PROJECT_HEADER, &self.project_id);
        let response = tokio::select! {
            _ = cancel.cancelled() => return Err(ApiError::Cancelled),
            response = request.send() => response.map_err(network_failure)?,
        };
        let status = response.status();
        if status.is_success() {
            return Ok(response);
        }
        let retry_after = retry_after(&response);
        let text = tokio::select! {
            _ = cancel.cancelled() => return Err(ApiError::Cancelled),
            text = response.text() => text.map_err(|_| ApiError::Retryable)?,
        };
        let value = serde_json::from_str(&text).unwrap_or(Value::Null);
        Err(Self::read_failure(status, &value, retry_after))
    }

    pub async fn send_text(
        &self,
        space: &str,
        text: &str,
        format: &str,
        operation_key: &str,
        cancel: &CancellationToken,
    ) -> Result<String, ApiError> {
        self.send(
            "/send",
            json!({
                "projectId": self.project_id,
                "spaceId": space,
                "text": text,
                "format": format,
                "operationKey": operation_key,
            }),
            cancel,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn send_attachment(
        &self,
        space: &str,
        name: &str,
        mime_type: &str,
        data: &str,
        kind: &str,
        caption: Option<&str>,
        operation_key: &str,
        cancel: &CancellationToken,
    ) -> Result<String, ApiError> {
        self.send(
            "/send-attachment",
            json!({
                "projectId": self.project_id,
                "spaceId": space,
                "name": name,
                "mimeType": mime_type,
                "data": data,
                "kind": kind,
                "caption": caption,
                "operationKey": operation_key,
            }),
            cancel,
        )
        .await
    }

    pub async fn send_poll(
        &self,
        space: &str,
        title: &str,
        options: &[String],
        operation_key: &str,
        cancel: &CancellationToken,
    ) -> Result<String, ApiError> {
        self.send(
            "/send-poll",
            json!({
                "projectId": self.project_id,
                "spaceId": space,
                "title": title,
                "options": options,
                "operationKey": operation_key,
            }),
            cancel,
        )
        .await
    }

    async fn send(
        &self,
        path: &str,
        body: Value,
        cancel: &CancellationToken,
    ) -> Result<String, ApiError> {
        let url = self.url(path)?;
        let request = self.request(reqwest::Method::POST, url).json(&body);
        let response = tokio::select! {
            _ = cancel.cancelled() => return Err(ApiError::Cancelled),
            response = request.send() => response.map_err(send_network_failure)?,
        };
        let status = response.status();
        let retry_after = retry_after(&response);
        if status.is_server_error() {
            return Err(ApiError::Uncertain);
        }
        let text = tokio::select! {
            _ = cancel.cancelled() => return Err(ApiError::Cancelled),
            text = response.text() => text.map_err(|_| ApiError::Uncertain)?,
        };
        let value: Value = serde_json::from_str(&text).map_err(|_| {
            if status.is_success() {
                ApiError::Uncertain
            } else {
                Self::read_failure(status, &Value::Null, retry_after)
            }
        })?;
        if !status.is_success() {
            if status == StatusCode::TOO_MANY_REQUESTS {
                return Err(ApiError::RateLimited {
                    retry_after: retry_after.unwrap_or_else(|| retry_after_body(&value)),
                });
            }
            return Err(Self::read_failure(status, &value, retry_after));
        }
        if value["ok"] != true {
            return Err(send_body_failure(&value));
        }
        value["messageId"]
            .as_str()
            .filter(|id| !id.trim().is_empty())
            .map(str::to_owned)
            .ok_or(ApiError::Uncertain)
    }

    pub async fn history(
        &self,
        space: &str,
        operation_key: &str,
        cancel: &CancellationToken,
    ) -> Result<History, ApiError> {
        let url = self.url("/history")?;
        let request = self.request(reqwest::Method::POST, url).json(&json!({
            "projectId": self.project_id,
            "spaceId": space,
            "operationKey": operation_key,
        }));
        let (status, value) = self.response_json(request, cancel).await?;
        if !status.is_success() {
            return Err(Self::read_failure(status, &value, None));
        }
        if value["ok"] != true {
            return Err(ApiError::Uncertain);
        }
        let text = |item: &Value, key: &str| {
            item[key]
                .as_str()
                .filter(|value| !value.trim().is_empty())
                .map(str::to_owned)
        };
        let messages = value["messages"]
            .as_array()
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| {
                        Some(HistoryMessage {
                            message_id: text(item, "messageId")?,
                            project_id: text(item, "projectId")?,
                            line: text(item, "line")?,
                            space_id: text(item, "spaceId")?,
                            operation_key: text(item, "operationKey")?,
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        let rejected = value["rejected"]
            .as_array()
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| {
                        Some(RejectedMessage {
                            project_id: text(item, "projectId")?,
                            line: text(item, "line")?,
                            space_id: text(item, "spaceId")?,
                            operation_key: text(item, "operationKey")?,
                            reason: text(item, "reason").unwrap_or_default(),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        Ok(History { messages, rejected })
    }

    pub async fn typing(
        &self,
        space: &str,
        state: &str,
        cancel: &CancellationToken,
    ) -> Result<(), ApiError> {
        self.best_effort(
            "/typing",
            json!({
                "projectId": self.project_id,
                "spaceId": space,
                "state": state,
            }),
            cancel,
        )
        .await
    }

    pub async fn read(
        &self,
        space: &str,
        message_id: &str,
        cancel: &CancellationToken,
    ) -> Result<(), ApiError> {
        self.best_effort(
            "/read",
            json!({
                "projectId": self.project_id,
                "spaceId": space,
                "messageId": message_id,
            }),
            cancel,
        )
        .await
    }

    async fn best_effort(
        &self,
        path: &str,
        body: Value,
        cancel: &CancellationToken,
    ) -> Result<(), ApiError> {
        let url = self.url(path)?;
        let request = self.request(reqwest::Method::POST, url).json(&body);
        let response = tokio::select! {
            _ = cancel.cancelled() => return Err(ApiError::Cancelled),
            response = request.send() => response.map_err(send_network_failure)?,
        };
        let status = response.status();
        if status.is_success() {
            return Ok(());
        }
        if status == StatusCode::UNAUTHORIZED || status == StatusCode::FORBIDDEN {
            return Err(ApiError::Credentials);
        }
        Err(ApiError::Rejected {
            code: i64::from(status.as_u16()),
            message: status.to_string(),
        })
    }
}

fn network_failure(error: reqwest::Error) -> ApiError {
    if error.is_connect() {
        ApiError::Network
    } else {
        ApiError::Retryable
    }
}

fn send_network_failure(error: reqwest::Error) -> ApiError {
    if error.is_connect() {
        ApiError::Network
    } else {
        ApiError::Uncertain
    }
}

fn error_message(value: &Value) -> Option<String> {
    value["error"]
        .as_str()
        .or_else(|| value["message"].as_str())
        .filter(|message| !message.is_empty())
        .map(str::to_owned)
}

fn send_body_failure(value: &Value) -> ApiError {
    let message = error_message(value).unwrap_or_else(|| "Photon sidecar refused the send".into());
    if value["errorClass"].as_str() == Some("target_not_allowed")
        || value["error"].as_str() == Some("target_not_allowed")
    {
        return ApiError::Rejected { code: 403, message };
    }
    match value["errorClass"].as_str() {
        Some("rate_limited") => ApiError::RateLimited {
            retry_after: retry_after_body(value),
        },
        Some("unauthorized" | "forbidden" | "line_revoked") => ApiError::Credentials,
        Some("uncertain") => ApiError::Uncertain,
        _ if value["retryable"] == true => ApiError::Retryable,
        _ => ApiError::Rejected { code: 400, message },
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

fn retry_after_body(value: &Value) -> Duration {
    value["retryAfterSeconds"]
        .as_u64()
        .filter(|seconds| *seconds > 0)
        .map(Duration::from_secs)
        .unwrap_or(Duration::from_secs(1))
}

#[tokio::test]
async fn sidecar_clients_refuse_redirects_and_blank_receipts() {
    use axum::{
        Router,
        response::Redirect,
        routing::{any, post},
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = Url::parse(&format!("http://{}", listener.local_addr().unwrap())).unwrap();
    let app = Router::new()
        .route(
            "/verify",
            post(|| async { Redirect::temporary("/unexpected") }),
        )
        .route(
            "/inbound",
            any(|| async { Redirect::temporary("/unexpected") }),
        )
        .route("/unexpected", any(|| async { "unexpected" }))
        .route(
            "/blank",
            post(|| async { r#"{"ok":true,"messageId":" "}"# }),
        );
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let api = Api::new(origin, "project".into(), "test".into()).unwrap();
    let cancel = CancellationToken::new();
    assert!(matches!(
        api.verify(&cancel).await,
        Err(ApiError::Rejected { code: 307, .. })
    ));
    assert!(matches!(
        api.inbound(None, &cancel).await,
        Err(ApiError::Rejected { code: 307, .. })
    ));
    assert!(matches!(
        api.send("/blank", Value::Null, &cancel).await,
        Err(ApiError::Uncertain)
    ));
    server.abort();
}

#[test]
fn uncertain_sends_are_not_safe_to_retry() {
    let response = json!({"retryable":true,"errorClass":"uncertain"});
    assert!(matches!(send_body_failure(&response), ApiError::Uncertain));
}

#[test]
fn sidecar_tokens_bind_project_and_secret() {
    let first = sidecar_token("project-a", "secret-a");
    assert_eq!(first.len(), 64);
    assert!(first.bytes().all(|byte| byte.is_ascii_hexdigit()));
    assert_ne!(first, sidecar_token("project-b", "secret-a"));
    assert_ne!(first, sidecar_token("project-a", "secret-b"));
    assert!(!first.contains("secret"));
}
