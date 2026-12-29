use base64::Engine as _;
use reqwest::{Client, StatusCode, Url, header};
use serde_json::{Value, json};
use std::{sync::Mutex, time::Duration};
use tokio_util::sync::CancellationToken;

const REQUEST_TIMEOUT: Duration = Duration::from_secs(45);
const APP_ID: &str = "bot";
const CLIENT_VERSION: &str = "131584";
const CHANNEL_VERSION: &str = "3.0.1/mercury";
const BOT_AGENT: &str = "Mercury";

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

pub struct Updates {
    pub messages: Vec<Value>,
    pub cursor: String,
}

pub struct UploadUrl {
    pub full_url: Option<String>,
    pub upload_param: Option<String>,
}

pub struct Api {
    api_origin: Url,
    cdn_origin: Url,
    account_id: String,
    token: String,
    client: Client,
    typing_ticket: Mutex<Option<String>>,
}

impl Api {
    pub fn new(
        api_origin: Url,
        cdn_origin: Url,
        account_id: String,
        token: String,
    ) -> Result<Self, ApiError> {
        let client = Client::builder()
            .timeout(REQUEST_TIMEOUT)
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|_| ApiError::Configuration)?;
        Ok(Self {
            api_origin,
            cdn_origin,
            account_id,
            token,
            client,
            typing_ticket: Mutex::new(None),
        })
    }

    pub fn cdn_origin(&self) -> &Url {
        &self.cdn_origin
    }

    fn url(&self, path: &str) -> Result<Url, ApiError> {
        self.api_origin
            .join(path)
            .map_err(|_| ApiError::Configuration)
    }

    fn base_info() -> Value {
        json!({"channel_version": CHANNEL_VERSION, "bot_agent": BOT_AGENT})
    }

    fn request(&self, url: Url, body: &Value) -> reqwest::RequestBuilder {
        let uin =
            base64::engine::general_purpose::STANDARD.encode(rand::random::<u32>().to_string());
        self.client
            .post(url)
            .header(header::CONTENT_TYPE, "application/json")
            .header("AuthorizationType", "ilink_bot_token")
            .header(header::AUTHORIZATION, format!("Bearer {}", self.token))
            .header("X-WECHAT-UIN", uin)
            .header("iLink-App-Id", APP_ID)
            .header("iLink-App-ClientVersion", CLIENT_VERSION)
            .json(body)
    }

    async fn post_json(
        &self,
        path: &str,
        body: &Value,
        cancel: &CancellationToken,
    ) -> Result<Value, ApiError> {
        let url = self.url(path)?;
        let request = self.request(url, body);
        let response = tokio::select! {
            _ = cancel.cancelled() => return Err(ApiError::Cancelled),
            response = request.send() => response.map_err(|_| ApiError::Network)?,
        };
        let status = response.status();
        if path == "/ilink/bot/sendmessage" && status.is_server_error() {
            return Err(ApiError::Uncertain);
        }
        let retry_after = retry_after(&response);
        let text = tokio::select! {
            _ = cancel.cancelled() => return Err(ApiError::Cancelled),
            text = response.text() => text.map_err(|_| ApiError::Network)?,
        };
        let value: Value = serde_json::from_str(&text).map_err(|_| {
            if status.is_success() {
                ApiError::Uncertain
            } else {
                http_failure(status, retry_after)
            }
        })?;
        if let Some(code) = value["errcode"].as_i64().filter(|code| *code != 0) {
            return Err(code_failure(code, &value, retry_after));
        }
        if let Some(code) = value["ret"].as_i64().filter(|code| *code != 0) {
            return Err(code_failure(code, &value, retry_after));
        }
        if !status.is_success() {
            return Err(http_failure(status, retry_after));
        }
        Ok(value)
    }

    pub async fn get_config(&self, cancel: &CancellationToken) -> Result<(), ApiError> {
        let body = json!({
            "ilink_user_id": self.account_id,
            "base_info": Self::base_info(),
        });
        let value = self
            .post_json("/ilink/bot/getconfig", &body, cancel)
            .await?;
        if let Some(ticket) = value["typing_ticket"]
            .as_str()
            .filter(|ticket| !ticket.is_empty())
        {
            *self
                .typing_ticket
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(ticket.to_owned());
        }
        Ok(())
    }

    pub async fn get_updates(
        &self,
        cursor: &str,
        cancel: &CancellationToken,
    ) -> Result<Updates, ApiError> {
        let body = json!({
            "get_updates_buf": cursor,
            "base_info": Self::base_info(),
        });
        let value = self
            .post_json("/ilink/bot/getupdates", &body, cancel)
            .await?;
        let messages = value["msgs"].as_array().cloned().unwrap_or_default();
        let cursor = value["get_updates_buf"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        Ok(Updates { messages, cursor })
    }

    pub async fn send_message(
        &self,
        peer: &str,
        context_token: &str,
        client_id: &str,
        item_list: Vec<Value>,
        cancel: &CancellationToken,
    ) -> Result<(), ApiError> {
        let body = json!({
            "msg": {
                "from_user_id": "",
                "to_user_id": peer,
                "client_id": client_id,
                "message_type": 2,
                "message_state": 2,
                "context_token": context_token,
                "item_list": item_list,
            },
            "base_info": Self::base_info(),
        });
        self.post_json("/ilink/bot/sendmessage", &body, cancel)
            .await
            .map(|_| ())
    }

    pub async fn get_upload_url(
        &self,
        filekey: &str,
        media_type: u8,
        peer: &str,
        raw_size: usize,
        raw_md5: &str,
        cipher_size: usize,
        aes_key_hex: &str,
        cancel: &CancellationToken,
    ) -> Result<UploadUrl, ApiError> {
        let body = json!({
            "filekey": filekey,
            "media_type": media_type,
            "to_user_id": peer,
            "rawsize": raw_size,
            "rawfilemd5": raw_md5,
            "filesize": cipher_size,
            "no_need_thumb": true,
            "aeskey": aes_key_hex,
            "base_info": Self::base_info(),
        });
        let value = self
            .post_json("/ilink/bot/getuploadurl", &body, cancel)
            .await?;
        let full_url = value["upload_full_url"]
            .as_str()
            .filter(|url| !url.is_empty())
            .map(str::to_owned);
        let upload_param = value["upload_param"]
            .as_str()
            .filter(|param| !param.is_empty())
            .map(str::to_owned);
        if full_url.is_none() && upload_param.is_none() {
            return Err(ApiError::Uncertain);
        }
        Ok(UploadUrl {
            full_url,
            upload_param,
        })
    }

    pub async fn upload_media(
        &self,
        url: &Url,
        ciphertext: &[u8],
        cancel: &CancellationToken,
    ) -> Result<String, ApiError> {
        let request = self
            .client
            .post(url.clone())
            .header(header::CONTENT_TYPE, "application/octet-stream")
            .body(ciphertext.to_vec());
        let response = tokio::select! {
            _ = cancel.cancelled() => return Err(ApiError::Cancelled),
            response = request.send() => response.map_err(|_| ApiError::Network)?,
        };
        let status = response.status();
        let retry_after = retry_after(&response);
        let param = response
            .headers()
            .get("x-encrypted-param")
            .and_then(|value| value.to_str().ok())
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_owned);
        if !status.is_success() {
            return Err(http_failure(status, retry_after));
        }
        param.ok_or(ApiError::Uncertain)
    }

    pub async fn download_media(
        &self,
        url: &Url,
        cancel: &CancellationToken,
    ) -> Result<Vec<u8>, ApiError> {
        let request = self.client.get(url.clone());
        let mut response = tokio::select! {
            _ = cancel.cancelled() => return Err(ApiError::Cancelled),
            response = request.send() => response.map_err(|_| ApiError::Network)?,
        };
        let status = response.status();
        let retry_after = retry_after(&response);
        if !status.is_success() {
            return Err(http_failure(status, retry_after));
        }
        let mut bytes = Vec::new();
        loop {
            let chunk = tokio::select! {
                _ = cancel.cancelled() => return Err(ApiError::Cancelled),
                chunk = response.chunk() => chunk.map_err(|_| ApiError::Network)?,
            };
            let Some(chunk) = chunk else { return Ok(bytes) };
            append_media(&mut bytes, &chunk)?;
        }
    }
}

fn append_media(bytes: &mut Vec<u8>, chunk: &[u8]) -> Result<(), ApiError> {
    if chunk.len() > super::media::MAX_MEDIA.saturating_sub(bytes.len()) {
        return Err(ApiError::Configuration);
    }
    bytes.extend_from_slice(chunk);
    Ok(())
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

fn code_failure(code: i64, value: &Value, retry_after: Option<Duration>) -> ApiError {
    let message = value["errmsg"]
        .as_str()
        .or_else(|| value["msg"].as_str())
        .unwrap_or("Weixin API error")
        .to_owned();
    match code {
        -14 => ApiError::Credentials,
        -2 => ApiError::RateLimited {
            retry_after: retry_after.unwrap_or(Duration::from_secs(1)),
        },
        _ => ApiError::Rejected { code, message },
    }
}

#[test]
fn media_limit_applies_across_chunks_before_appending() {
    let mut bytes = vec![0; super::media::MAX_MEDIA - 1];
    append_media(&mut bytes, &[9]).unwrap();
    assert_eq!(bytes.last(), Some(&9));
    assert!(matches!(
        append_media(&mut bytes, &[10]),
        Err(ApiError::Configuration)
    ));
    assert_eq!(bytes.len(), 20_971_520);
}

#[tokio::test]
async fn cdn_redirect_is_not_followed() {
    use axum::{Router, response::Redirect, routing::get};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = Url::parse(&format!("http://{}", listener.local_addr().unwrap())).unwrap();
    let app = Router::new()
        .route(
            "/rate",
            axum::routing::post(|| async {
                (
                    StatusCode::TOO_MANY_REQUESTS,
                    [("retry-after", "9")],
                    axum::Json(json!({"ret":0,"errcode":0})),
                )
            }),
        )
        .route(
            "/error",
            axum::routing::post(|| async { StatusCode::BAD_GATEWAY }),
        )
        .route(
            "/ilink/bot/sendmessage",
            axum::routing::post(|| async { StatusCode::BAD_GATEWAY }),
        )
        .route("/redirect", get(|| async { Redirect::temporary("/file") }))
        .route("/file", get(|| async { "body" }));
    let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let api = Api::new(origin.clone(), origin.clone(), String::new(), String::new()).unwrap();
    let cancel = CancellationToken::new();
    assert_eq!(
        api.download_media(&origin.join("file").unwrap(), &cancel)
            .await
            .unwrap(),
        b"body"
    );
    assert!(
        matches!(api.post_json("/rate",&json!({}),&cancel).await,Err(ApiError::RateLimited{retry_after}) if retry_after==Duration::from_secs(9))
    );
    assert!(matches!(
        api.post_json("/error", &json!({}), &cancel).await,
        Err(ApiError::Retryable)
    ));
    assert!(matches!(
        api.post_json("/ilink/bot/sendmessage", &json!({}), &cancel)
            .await,
        Err(ApiError::Uncertain)
    ));
    let result = api
        .download_media(&origin.join("redirect").unwrap(), &cancel)
        .await;
    task.abort();
    assert!(matches!(result, Err(ApiError::Rejected { code: 307, .. })));
}

#[tokio::test]
async fn account_and_upload_requests_keep_metadata_and_reject_empty_params() {
    use axum::{Json, Router, routing::post};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = Url::parse(&format!("http://{}", listener.local_addr().unwrap())).unwrap();
    let app = Router::new()
        .route(
            "/ilink/bot/getconfig",
            post(|Json(body): Json<Value>| async move {
                assert_eq!(
                    body["base_info"],
                    json!({"channel_version":"3.0.1/mercury", "bot_agent":"Mercury"})
                );
                assert_eq!(body["ilink_user_id"], "account");
                Json(json!({"ret":0, "typing_ticket":"test"}))
            }),
        )
        .route(
            "/ilink/bot/getuploadurl",
            post(|Json(body): Json<Value>| async move {
                Json(json!({"ret":0,"upload_param":body["filekey"]}))
            }),
        );
    let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let api = Api::new(origin.clone(), origin, "account".into(), "token".into()).unwrap();
    let cancel = CancellationToken::new();
    api.get_config(&cancel).await.unwrap();
    assert_eq!(api.typing_ticket.lock().unwrap().as_deref(), Some("test"));
    let upload = |key| api.get_upload_url(key, 1, "peer", 10, "hash", 16, "key", &cancel);
    assert!(matches!(upload("").await, Err(ApiError::Uncertain)));
    assert_eq!(
        upload("ticket").await.unwrap().upload_param.as_deref(),
        Some("ticket")
    );
    task.abort();
    assert!(matches!(
        code_failure(-14, &Value::Null, None),
        ApiError::Credentials
    ));
    assert!(
        matches!(code_failure(-2,&Value::Null,None), ApiError::RateLimited{retry_after} if retry_after == Duration::from_secs(1))
    );
}
