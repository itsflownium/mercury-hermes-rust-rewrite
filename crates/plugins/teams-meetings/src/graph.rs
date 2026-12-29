use super::settings::Settings;
use base64::Engine as _;
use futures_util::StreamExt;
use reqwest::{Client, Method, StatusCode, Url, redirect::Policy};
use serde_json::Value;
use std::{
    collections::HashMap,
    sync::{Mutex, OnceLock},
    time::{Duration, Instant},
};

const MAX_JSON_BYTES: usize = 4 * 1024 * 1024;
const MAX_TRANSCRIPT_BYTES: usize = 16 * 1024 * 1024;
const MAX_RECORDING_BYTES: usize = 256 * 1024 * 1024;
const MAX_ATTEMPTS: usize = 3;

#[derive(Debug)]
pub(super) enum GraphError {
    Permission(String),
    NotFound(String),
    Rejected(String),
    RateLimited(String),
    Server(String),
    Transport(String),
    Invalid(String),
}

impl GraphError {
    pub(super) fn message(&self) -> String {
        match self {
            Self::Permission(message)
            | Self::NotFound(message)
            | Self::Rejected(message)
            | Self::RateLimited(message)
            | Self::Server(message)
            | Self::Transport(message)
            | Self::Invalid(message) => message.clone(),
        }
    }

    pub(super) fn is_permission(&self) -> bool {
        matches!(self, Self::Permission(_))
    }

    pub(super) fn is_retryable(&self) -> bool {
        matches!(
            self,
            Self::RateLimited(_) | Self::Server(_) | Self::Transport(_)
        )
    }
}

struct CachedToken {
    token: String,
    expires_at: Instant,
}

static TOKENS: OnceLock<Mutex<HashMap<String, CachedToken>>> = OnceLock::new();

fn cache() -> &'static Mutex<HashMap<String, CachedToken>> {
    TOKENS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn lock_cache() -> std::sync::MutexGuard<'static, HashMap<String, CachedToken>> {
    cache().lock().unwrap_or_else(|poison| poison.into_inner())
}

fn encode_segment(value: &str) -> String {
    let mut out = String::new();
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

pub(super) struct GraphClient {
    origin: Url,
    authority: Url,
    tenant_id: String,
    client_id: String,
    client_secret: String,
    token_key: String,
    http: Client,
}

impl GraphClient {
    pub(super) fn new(settings: &Settings) -> Result<Self, GraphError> {
        let origin = settings.graph_origin().map_err(GraphError::Invalid)?;
        let authority = settings.authority_origin().map_err(GraphError::Invalid)?;
        let secret_digest =
            ring::digest::digest(&ring::digest::SHA256, settings.client_secret.as_bytes());
        let secret_hash: String = secret_digest
            .as_ref()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        let token_key = format!(
            "{}|{}|{}|{}",
            authority.as_str(),
            settings.tenant_id.trim(),
            settings.client_id.trim(),
            secret_hash
        );
        let http = Client::builder()
            .timeout(Duration::from_secs(30))
            .connect_timeout(Duration::from_secs(10))
            .redirect(Policy::none())
            .user_agent("Mercury-Teams-Meetings/0.5")
            .build()
            .map_err(|error| GraphError::Transport(error.to_string()))?;
        Ok(Self {
            origin,
            authority,
            tenant_id: settings.tenant_id.trim().to_owned(),
            client_id: settings.client_id.trim().to_owned(),
            client_secret: settings.client_secret.clone(),
            token_key,
            http,
        })
    }

    fn graph_url(&self, path: &str) -> String {
        let base = self.origin.as_str().trim_end_matches('/');
        if path.starts_with('/') {
            format!("{base}/v1.0{path}")
        } else {
            format!("{base}/v1.0/{path}")
        }
    }

    async fn token(&self, force_refresh: bool) -> Result<String, GraphError> {
        if !force_refresh {
            let cached = lock_cache();
            if let Some(entry) = cached.get(&self.token_key)
                && entry.expires_at > Instant::now() + Duration::from_secs(60)
            {
                return Ok(entry.token.clone());
            }
        }
        let url = format!(
            "{}/{}/oauth2/v2.0/token",
            self.authority.as_str().trim_end_matches('/'),
            encode_segment(&self.tenant_id)
        );
        let body = format!(
            "grant_type=client_credentials&client_id={}&client_secret={}&scope={}",
            encode_segment(&self.client_id),
            encode_segment(&self.client_secret),
            encode_segment("https://graph.microsoft.com/.default")
        );
        let response = self
            .http
            .post(&url)
            .header("content-type", "application/x-www-form-urlencoded")
            .body(body)
            .send()
            .await
            .map_err(|error| {
                GraphError::Transport(format!("Microsoft Graph token request failed: {error}"))
            })?;
        let status = response.status();
        let bytes = response.bytes().await.map_err(|error| {
            GraphError::Transport(format!("Microsoft Graph token response failed: {error}"))
        })?;
        if !status.is_success() {
            let message = format!(
                "Microsoft Graph token request failed with HTTP {}",
                status.as_u16()
            );
            return Err(
                if status == StatusCode::UNAUTHORIZED || status == StatusCode::FORBIDDEN {
                    GraphError::Permission(message)
                } else if status == StatusCode::TOO_MANY_REQUESTS || status.is_server_error() {
                    GraphError::Server(message)
                } else {
                    GraphError::Rejected(message)
                },
            );
        }
        let payload: Value = serde_json::from_slice(&bytes).map_err(|_| {
            GraphError::Invalid("Microsoft Graph token response was not valid JSON".into())
        })?;
        let access_token = payload
            .get("access_token")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|token| !token.is_empty())
            .ok_or_else(|| {
                GraphError::Invalid("Microsoft Graph token response omitted access_token".into())
            })?
            .to_owned();
        let expires_in = payload
            .get("expires_in")
            .and_then(|value| {
                value
                    .as_u64()
                    .or_else(|| value.as_str().and_then(|text| text.parse().ok()))
            })
            .unwrap_or(0);
        lock_cache().insert(
            self.token_key.clone(),
            CachedToken {
                token: access_token.clone(),
                expires_at: Instant::now() + Duration::from_secs(expires_in),
            },
        );
        Ok(access_token)
    }

    fn clear_token(&self) {
        lock_cache().remove(&self.token_key);
    }

    async fn request(
        &self,
        url: &str,
        accept: &str,
        max_bytes: usize,
    ) -> Result<Vec<u8>, GraphError> {
        let mut force_refresh = false;
        let mut last_error = None;
        for attempt in 0..=MAX_ATTEMPTS {
            let token = match self.token(force_refresh).await {
                Ok(token) => token,
                Err(error) if error.is_retryable() && attempt < MAX_ATTEMPTS => {
                    last_error = Some(error);
                    tokio::time::sleep(backoff(attempt, None)).await;
                    continue;
                }
                Err(error) => return Err(error),
            };
            force_refresh = false;
            let response = match self
                .http
                .get(url)
                .header("authorization", format!("Bearer {token}"))
                .header("accept", accept)
                .send()
                .await
            {
                Ok(response) => response,
                Err(error) => {
                    let failure =
                        GraphError::Transport(format!("Microsoft Graph request failed: {error}"));
                    if attempt < MAX_ATTEMPTS {
                        last_error = Some(failure);
                        tokio::time::sleep(backoff(attempt, None)).await;
                        continue;
                    }
                    return Err(failure);
                }
            };
            let status = response.status();
            let retry_after = response
                .headers()
                .get("retry-after")
                .and_then(|value| value.to_str().ok())
                .and_then(|value| value.trim().parse::<u64>().ok());
            let bytes = match read_limited(response, max_bytes).await {
                Ok(bytes) => bytes,
                Err(error) if error.is_retryable() && attempt < MAX_ATTEMPTS => {
                    last_error = Some(error);
                    tokio::time::sleep(backoff(attempt, retry_after)).await;
                    continue;
                }
                Err(error) => return Err(error),
            };
            if status.is_success() {
                return Ok(bytes);
            }
            if status == StatusCode::UNAUTHORIZED && attempt < MAX_ATTEMPTS {
                self.clear_token();
                force_refresh = true;
                last_error = Some(GraphError::Permission(format!(
                    "Microsoft Graph rejected the access token (HTTP 401)"
                )));
                continue;
            }
            let detail = String::from_utf8_lossy(&bytes);
            let message = format!(
                "Microsoft Graph request failed with HTTP {}: {}",
                status.as_u16(),
                detail.trim().chars().take(300).collect::<String>()
            );
            let failure = match status {
                StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => GraphError::Permission(message),
                StatusCode::NOT_FOUND => GraphError::NotFound(message),
                StatusCode::TOO_MANY_REQUESTS => GraphError::RateLimited(message),
                status if status.is_server_error() => GraphError::Server(message),
                _ => GraphError::Rejected(message),
            };
            if failure.is_retryable() && attempt < MAX_ATTEMPTS {
                last_error = Some(failure);
                tokio::time::sleep(backoff(attempt, retry_after)).await;
                continue;
            }
            return Err(failure);
        }
        Err(last_error
            .unwrap_or_else(|| GraphError::Transport("Microsoft Graph request failed".into())))
    }

    async fn token_with_retry(&self) -> Result<String, GraphError> {
        let mut last_error = None;
        for attempt in 0..=MAX_ATTEMPTS {
            match self.token(false).await {
                Ok(token) => return Ok(token),
                Err(error) if error.is_retryable() && attempt < MAX_ATTEMPTS => {
                    last_error = Some(error);
                    tokio::time::sleep(backoff(attempt, None)).await;
                }
                Err(error) => return Err(error),
            }
        }
        Err(last_error.unwrap_or_else(|| {
            GraphError::Transport("Microsoft Graph token request failed".into())
        }))
    }

    async fn post_message_once(
        &self,
        path: &str,
        body: &Value,
    ) -> Result<Option<String>, GraphError> {
        let url = self.graph_url(path);
        let encoded =
            serde_json::to_vec(body).map_err(|error| GraphError::Invalid(error.to_string()))?;
        let mut token = self.token_with_retry().await?;
        let mut refreshed = false;
        loop {
            let response = self
                .http
                .request(Method::POST, &url)
                .header("authorization", format!("Bearer {token}"))
                .header("accept", "application/json")
                .header("content-type", "application/json")
                .body(encoded.clone())
                .send()
                .await
                .map_err(|error| {
                    GraphError::Transport(format!(
                        "Microsoft Graph message request failed: {error}"
                    ))
                })?;
            let status = response.status();
            if status == StatusCode::UNAUTHORIZED && !refreshed {
                self.clear_token();
                token = self.token(true).await?;
                refreshed = true;
                continue;
            }
            if status.is_success() {
                let bytes = match read_limited(response, MAX_JSON_BYTES).await {
                    Ok(bytes) => bytes,
                    Err(GraphError::Invalid(_)) => return Ok(None),
                    Err(error) => return Err(error),
                };
                let id = serde_json::from_slice::<Value>(&bytes)
                    .ok()
                    .and_then(|payload| {
                        payload
                            .get("id")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|id| !id.is_empty())
                            .map(str::to_owned)
                    });
                return Ok(id);
            }
            let bytes = read_limited(response, MAX_JSON_BYTES)
                .await
                .unwrap_or_default();
            let detail = String::from_utf8_lossy(&bytes);
            let message = format!(
                "Microsoft Graph message request failed with HTTP {}: {}",
                status.as_u16(),
                detail.trim().chars().take(300).collect::<String>()
            );
            return Err(match status {
                StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => GraphError::Permission(message),
                StatusCode::NOT_FOUND => GraphError::NotFound(message),
                StatusCode::TOO_MANY_REQUESTS => GraphError::RateLimited(message),
                status if status.is_server_error() => GraphError::Server(message),
                _ => GraphError::Rejected(message),
            });
        }
    }

    pub(super) async fn get_json(&self, path: &str) -> Result<Value, GraphError> {
        self.get_json_url(&self.graph_url(path)).await
    }

    async fn get_json_url(&self, url: &str) -> Result<Value, GraphError> {
        let bytes = self
            .request(url, "application/json", MAX_JSON_BYTES)
            .await?;
        if bytes.is_empty() {
            return Ok(Value::Null);
        }
        serde_json::from_slice(&bytes)
            .map_err(|_| GraphError::Invalid("Microsoft Graph returned invalid JSON".into()))
    }

    pub(super) async fn get_text(&self, path: &str, accept: &str) -> Result<String, GraphError> {
        let bytes = self
            .request(&self.graph_url(path), accept, MAX_TRANSCRIPT_BYTES)
            .await?;
        Ok(String::from_utf8_lossy(&bytes).into_owned())
    }

    pub(super) async fn download(&self, path: &str) -> Result<Vec<u8>, GraphError> {
        self.request(&self.graph_url(path), "*/*", MAX_RECORDING_BYTES)
            .await
    }

    pub(super) async fn resolve_meeting(
        &self,
        meeting_id: Option<&str>,
        organizer_user_id: Option<&str>,
        join_web_url: Option<&str>,
    ) -> Result<ResolvedMeeting, GraphError> {
        let collection = match organizer_user_id.filter(|value| !value.trim().is_empty()) {
            Some(organizer) => {
                format!("/users/{}/onlineMeetings", encode_segment(organizer.trim()))
            }
            None => "/communications/onlineMeetings".into(),
        };
        let payload = if let Some(meeting_id) = meeting_id
            .filter(|value| !value.trim().is_empty() && !looks_like_transcript_id(value, None))
        {
            let path = format!("{collection}/{}", encode_segment(meeting_id.trim()));
            match self.get_json(&path).await {
                Ok(payload) if payload.is_object() => payload,
                Ok(_) => {
                    return Err(GraphError::NotFound(format!(
                        "Teams meeting not found: {}",
                        meeting_id.trim()
                    )));
                }
                Err(GraphError::NotFound(_)) if join_web_url.is_some() => {
                    self.find_meeting_by_join_url(&collection, join_web_url.unwrap())
                        .await?
                }
                Err(error) => return Err(error),
            }
        } else if let Some(join_web_url) = join_web_url.filter(|value| !value.trim().is_empty()) {
            self.find_meeting_by_join_url(&collection, join_web_url)
                .await?
        } else {
            return Err(GraphError::Invalid(
                "Meeting notification carried neither a meeting ID nor a join URL".into(),
            ));
        };
        let id = payload
            .get("id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .ok_or_else(|| {
                GraphError::NotFound("Teams meeting lookup returned no meeting ID".into())
            })?
            .to_owned();
        Ok(resolved_meeting(&payload, id, organizer_user_id))
    }

    async fn find_meeting_by_join_url(
        &self,
        collection: &str,
        join_web_url: &str,
    ) -> Result<Value, GraphError> {
        let mut url = Url::parse(&self.graph_url(collection))
            .map_err(|error| GraphError::Invalid(error.to_string()))?;
        url.query_pairs_mut().append_pair(
            "$filter",
            &format!("JoinWebUrl eq '{}'", join_web_url.replace('\'', "''")),
        );
        let payload = self.get_json_url(url.as_str()).await?;
        let candidates = payload.get("value").and_then(Value::as_array);
        match candidates.and_then(|values| values.first()) {
            Some(candidate) if candidate.is_object() => Ok(candidate.clone()),
            _ => Err(GraphError::NotFound(format!(
                "Teams meeting not found for join URL: {join_web_url}"
            ))),
        }
    }

    pub(super) async fn fetch_transcript(
        &self,
        meeting: &ResolvedMeeting,
    ) -> Result<Option<(String, String)>, GraphError> {
        let base = meeting_path(meeting);
        let listing = match self.get_json(&format!("{base}/transcripts")).await {
            Ok(listing) => listing,
            Err(GraphError::NotFound(_)) => return Ok(None),
            Err(error) => return Err(error),
        };
        let mut candidates: Vec<Artifact> = listing
            .get("value")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| artifact(item, "transcript"))
                    .collect()
            })
            .unwrap_or_default();
        if candidates.is_empty() {
            return Ok(None);
        }
        candidates.sort_by_key(artifact_rank);
        let Some(chosen) = candidates.pop() else {
            return Ok(None);
        };
        let path = format!("{base}/transcripts/{}/content", encode_segment(&chosen.id));
        let text = match self.get_text(&path, "text/vtt").await {
            Ok(text) => text,
            Err(GraphError::NotFound(_)) => return Ok(None),
            Err(error) => return Err(error),
        };
        let cleaned = clean_transcript(&text);
        if cleaned.is_empty() {
            return Ok(None);
        }
        Ok(Some((chosen.id, cleaned)))
    }

    pub(super) async fn fetch_recording(
        &self,
        meeting: &ResolvedMeeting,
    ) -> Result<Option<RecordingArtifact>, GraphError> {
        let base = meeting_path(meeting);
        let listing = match self.get_json(&format!("{base}/recordings")).await {
            Ok(listing) => listing,
            Err(GraphError::NotFound(_)) => return Ok(None),
            Err(error) => return Err(error),
        };
        let mut candidates: Vec<Artifact> = listing
            .get("value")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| artifact(item, "recording"))
                    .collect()
            })
            .unwrap_or_default();
        if candidates.is_empty() {
            return Ok(None);
        }
        candidates.sort_by_key(artifact_rank);
        let Some(chosen) = candidates.pop() else {
            return Ok(None);
        };
        let path = format!("{base}/recordings/{}/content", encode_segment(&chosen.id));
        let bytes = match self.download(&path).await {
            Ok(bytes) => bytes,
            Err(GraphError::NotFound(_)) => return Ok(None),
            Err(error) => return Err(error),
        };
        Ok(Some(RecordingArtifact {
            id: chosen.id,
            display_name: chosen.display_name,
            bytes,
        }))
    }

    pub(super) async fn send_chat_message(
        &self,
        chat_id: &str,
        summary: &str,
    ) -> Result<Option<String>, GraphError> {
        let body = serde_json::json!({
            "body": {"contentType": "text", "content": summary}
        });
        self.post_message_once(
            &format!("/chats/{}/messages", encode_segment(chat_id)),
            &body,
        )
        .await
    }

    pub(super) async fn send_channel_message(
        &self,
        team_id: &str,
        channel_id: &str,
        summary: &str,
    ) -> Result<Option<String>, GraphError> {
        let body = serde_json::json!({
            "body": {"contentType": "text", "content": summary}
        });
        self.post_message_once(
            &format!(
                "/teams/{}/channels/{}/messages",
                encode_segment(team_id),
                encode_segment(channel_id)
            ),
            &body,
        )
        .await
    }
}

async fn read_limited(
    response: reqwest::Response,
    max_bytes: usize,
) -> Result<Vec<u8>, GraphError> {
    if response
        .content_length()
        .is_some_and(|length| length > max_bytes as u64)
    {
        return Err(GraphError::Invalid(
            "Microsoft Graph response exceeded the size limit".into(),
        ));
    }
    let mut body = Vec::new();
    let mut stream = response.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|error| {
            GraphError::Transport(format!("Microsoft Graph response failed: {error}"))
        })?;
        if body.len().saturating_add(chunk.len()) > max_bytes {
            return Err(GraphError::Invalid(
                "Microsoft Graph response exceeded the size limit".into(),
            ));
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

fn backoff(attempt: usize, retry_after: Option<u64>) -> Duration {
    let seconds = retry_after
        .map(|seconds| seconds.min(8) as f64)
        .unwrap_or_else(|| (0.5 * 2_f64.powi(attempt as i32)).min(8.0));
    Duration::from_secs_f64(seconds.max(0.05))
}

#[derive(Clone, Debug, Default)]
pub(super) struct ResolvedMeeting {
    pub meeting_id: String,
    pub organizer_user_id: Option<String>,
    pub join_web_url: Option<String>,
    pub subject: Option<String>,
    pub start: Option<String>,
    pub end: Option<String>,
    pub participants: Vec<String>,
}

fn resolved_meeting(
    payload: &Value,
    meeting_id: String,
    fallback_organizer: Option<&str>,
) -> ResolvedMeeting {
    let organizer = payload
        .get("organizer")
        .and_then(|organizer| organizer.get("identity"))
        .and_then(|identity| identity.get("user"))
        .and_then(|user| user.get("id"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
        .or_else(|| fallback_organizer.map(str::to_owned));
    let participants = payload
        .get("participants")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| {
                    item.get("displayName").and_then(Value::as_str).or_else(|| {
                        item.get("identity")
                            .and_then(|identity| identity.get("user"))
                            .and_then(|user| user.get("displayName"))
                            .and_then(Value::as_str)
                    })
                })
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    ResolvedMeeting {
        meeting_id,
        organizer_user_id: organizer,
        join_web_url: payload
            .get("joinWebUrl")
            .and_then(Value::as_str)
            .map(str::to_owned),
        subject: payload
            .get("subject")
            .and_then(Value::as_str)
            .map(str::to_owned),
        start: payload
            .get("startDateTime")
            .and_then(Value::as_str)
            .map(str::to_owned),
        end: payload
            .get("endDateTime")
            .and_then(Value::as_str)
            .map(str::to_owned),
        participants,
    }
}

fn meeting_path(meeting: &ResolvedMeeting) -> String {
    match meeting
        .organizer_user_id
        .as_deref()
        .filter(|value| !value.trim().is_empty())
    {
        Some(organizer) => format!(
            "/users/{}/onlineMeetings/{}",
            encode_segment(organizer.trim()),
            encode_segment(&meeting.meeting_id)
        ),
        None => format!(
            "/communications/onlineMeetings/{}",
            encode_segment(&meeting.meeting_id)
        ),
    }
}

struct Artifact {
    id: String,
    display_name: Option<String>,
    status: Option<String>,
    has_download: bool,
    stamp: String,
}

fn artifact_rank(artifact: &Artifact) -> (u8, u8, String) {
    let completed = artifact
        .status
        .as_deref()
        .map(str::to_lowercase)
        .is_some_and(|status| matches!(status.as_str(), "available" | "completed" | "succeeded"));
    (
        u8::from(completed),
        u8::from(artifact.has_download),
        artifact.stamp.clone(),
    )
}

fn artifact(payload: &Value, kind: &str) -> Option<Artifact> {
    let id = payload
        .get("id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())?
        .to_owned();
    let _ = kind;
    let download = payload
        .get("@microsoft.graph.downloadUrl")
        .and_then(Value::as_str)
        .or_else(|| payload.get("downloadUrl").and_then(Value::as_str))
        .or_else(|| payload.get("contentUrl").and_then(Value::as_str))
        .or_else(|| payload.get("webUrl").and_then(Value::as_str));
    let stamp = payload
        .get("lastModifiedDateTime")
        .and_then(Value::as_str)
        .or_else(|| payload.get("createdDateTime").and_then(Value::as_str))
        .unwrap_or_default()
        .to_owned();
    Some(Artifact {
        id,
        display_name: payload
            .get("displayName")
            .and_then(Value::as_str)
            .map(str::to_owned),
        status: payload
            .get("status")
            .and_then(Value::as_str)
            .map(str::to_owned),
        has_download: download.is_some_and(|value| !value.trim().is_empty()),
        stamp,
    })
}

pub(super) struct RecordingArtifact {
    pub id: String,
    pub display_name: Option<String>,
    pub bytes: Vec<u8>,
}

fn clean_transcript(raw: &str) -> String {
    let mut lines = Vec::new();
    let mut in_cue = false;
    for line in raw.lines() {
        let line = line.trim();
        if line.is_empty() || line.eq_ignore_ascii_case("WEBVTT") {
            in_cue = false;
            continue;
        }
        if line.contains("-->") {
            in_cue = true;
            continue;
        }
        if line.starts_with("NOTE ") || line.starts_with("STYLE") || line.starts_with("REGION") {
            in_cue = false;
            continue;
        }
        if !in_cue && !raw.contains("-->") && line.starts_with("WEBVTT") {
            continue;
        }
        if line.chars().all(|character| character.is_ascii_digit()) {
            continue;
        }
        let stripped = strip_tags(line);
        let stripped = stripped.trim();
        if stripped.is_empty() {
            continue;
        }
        if lines
            .last()
            .is_some_and(|previous: &String| previous == stripped)
        {
            continue;
        }
        lines.push(stripped.to_owned());
    }
    lines.join("\n")
}

fn strip_tags(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut inside = false;
    for character in line.chars() {
        match character {
            '<' => inside = true,
            '>' => inside = false,
            _ if !inside => out.push(character),
            _ => {}
        }
    }
    out
}

#[derive(Clone, Debug, Default)]
pub(super) struct ParsedResource {
    pub organizer_user_id: Option<String>,
    pub meeting_id: Option<String>,
    pub transcript_id: Option<String>,
    pub recording_id: Option<String>,
}

fn is_sentinel(value: &str) -> bool {
    matches!(
        value.to_lowercase().as_str(),
        "getalltranscripts" | "getallrecordings" | "transcripts" | "recordings"
    )
}

fn percent_decode(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' && index + 2 < bytes.len() {
            let hex = |byte: u8| -> Option<u8> {
                match byte {
                    b'0'..=b'9' => Some(byte - b'0'),
                    b'a'..=b'f' => Some(byte - b'a' + 10),
                    b'A'..=b'F' => Some(byte - b'A' + 10),
                    _ => None,
                }
            };
            if let (Some(high), Some(low)) = (hex(bytes[index + 1]), hex(bytes[index + 2])) {
                out.push(high * 16 + low);
                index += 3;
                continue;
            }
        }
        out.push(bytes[index]);
        index += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn segment_value(segment: &str) -> Option<String> {
    let segment = segment.split('?').next().unwrap_or(segment);
    let raw = if let Some(start) = segment.find("('") {
        let rest = &segment[start + 2..];
        rest.find("')").map(|end| &rest[..end])
    } else if let Some(start) = segment.find('(') {
        let rest = &segment[start + 1..];
        rest.strip_suffix(')')
    } else {
        Some(segment)
    }?;
    let decoded = percent_decode(raw.trim());
    (!decoded.is_empty()).then_some(decoded)
}

enum NextKind {
    Organizer,
    Meeting,
    Transcript,
    Recording,
}

pub(super) fn parse_graph_meeting_resource(resource: &str) -> ParsedResource {
    let mut parsed = ParsedResource::default();
    let mut pending: Option<NextKind> = None;
    for segment in resource.split('/') {
        if segment.is_empty() {
            continue;
        }
        let lower = segment.to_lowercase();
        if lower.starts_with("users(") {
            if let Some(value) = segment_value(segment).filter(|value| !is_sentinel(value)) {
                parsed.organizer_user_id = Some(value);
            }
            pending = None;
            continue;
        }
        if lower == "users" {
            pending = Some(NextKind::Organizer);
            continue;
        }
        if lower.starts_with("onlinemeetings(") {
            if let Some(value) = segment_value(segment).filter(|value| !is_sentinel(value)) {
                parsed.meeting_id = Some(value);
            }
            pending = None;
            continue;
        }
        if lower == "onlinemeetings" {
            pending = Some(NextKind::Meeting);
            continue;
        }
        if lower.starts_with("transcripts(") {
            if let Some(value) = segment_value(segment).filter(|value| !is_sentinel(value)) {
                parsed.transcript_id = Some(value);
            }
            pending = None;
            continue;
        }
        if lower == "transcripts" {
            pending = Some(NextKind::Transcript);
            continue;
        }
        if lower.starts_with("recordings(") {
            if let Some(value) = segment_value(segment).filter(|value| !is_sentinel(value)) {
                parsed.recording_id = Some(value);
            }
            pending = None;
            continue;
        }
        if lower == "recordings" {
            pending = Some(NextKind::Recording);
            continue;
        }
        if let Some(kind) = pending.take() {
            let Some(value) = segment_value(segment) else {
                continue;
            };
            if is_sentinel(&value) {
                continue;
            }
            match kind {
                NextKind::Organizer => parsed.organizer_user_id = Some(value),
                NextKind::Meeting => parsed.meeting_id = Some(value),
                NextKind::Transcript => parsed.transcript_id = Some(value),
                NextKind::Recording => parsed.recording_id = Some(value),
            }
        }
    }
    parsed
}

fn decoded_id_hint(value: &str) -> String {
    let stripped = value.trim();
    if stripped.len() < 16 {
        return String::new();
    }
    let mut padded = stripped.replace('-', "+").replace('_', "/");
    while padded.len() % 4 != 0 {
        padded.push('=');
    }
    for engine in [
        base64::engine::general_purpose::STANDARD,
        base64::engine::general_purpose::URL_SAFE,
    ] {
        if let Ok(decoded) = engine.decode(padded.as_bytes())
            && let Ok(text) = String::from_utf8(decoded)
        {
            return text.to_lowercase();
        }
    }
    String::new()
}

pub(super) fn looks_like_transcript_id(value: &str, odata_type: Option<&str>) -> bool {
    if odata_type
        .unwrap_or_default()
        .to_lowercase()
        .contains("calltranscript")
    {
        return true;
    }
    let lower = value.to_lowercase();
    lower.contains("transcript") || decoded_id_hint(value).contains("transcript")
}

fn odata_field<'a>(payload: &'a Value, name: &str) -> Option<&'a Value> {
    payload
        .get(format!("@{name}"))
        .or_else(|| payload.get(name))
}

fn organizer_from_payload(payload: &Value) -> Option<String> {
    let organizer = payload
        .get("meetingOrganizer")
        .or_else(|| payload.get("organizer"));
    if let Some(organizer) = organizer {
        let user = organizer.get("user").or_else(|| {
            organizer
                .get("identity")
                .and_then(|identity| identity.get("user"))
        });
        if let Some(id) = user.and_then(|user| user.get("id")).and_then(Value::as_str) {
            let id = id.trim();
            if !id.is_empty() {
                return Some(id.to_owned());
            }
        }
    }
    payload
        .get("organizerUserId")
        .or_else(|| payload.get("organizer_user_id"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
}

pub(super) struct NotificationMeeting {
    pub meeting_id: String,
    pub organizer_user_id: Option<String>,
    pub join_web_url: Option<String>,
}

pub(super) fn meeting_ids_from_notification(
    notification: &Value,
    fallback_id: &str,
) -> NotificationMeeting {
    let resource_data = notification
        .get("resourceData")
        .filter(|value| value.is_object())
        .cloned()
        .unwrap_or(Value::Null);
    let odata_type = odata_field(&resource_data, "odata.type")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let mut resources = Vec::new();
    if let Some(value) = odata_field(&resource_data, "odata.id").and_then(Value::as_str) {
        resources.push(value);
    }
    if let Some(value) = notification.get("resource").and_then(Value::as_str) {
        resources.push(value);
    }
    if let Some(value) = resource_data
        .get("transcriptContentUrl")
        .and_then(Value::as_str)
    {
        resources.push(value);
    }
    let parsed: Vec<ParsedResource> = resources
        .into_iter()
        .map(parse_graph_meeting_resource)
        .collect();
    let pick = |getter: fn(&ParsedResource) -> &Option<String>| -> Option<String> {
        parsed.iter().find_map(|resource| getter(resource).clone())
    };
    let organizer_user_id = pick(|resource| &resource.organizer_user_id)
        .or_else(|| organizer_from_payload(&resource_data))
        .or_else(|| organizer_from_payload(notification));
    let mut meeting_id = pick(|resource| &resource.meeting_id);
    let transcript_id = pick(|resource| &resource.transcript_id);
    let recording_id = pick(|resource| &resource.recording_id);
    if meeting_id.is_none() {
        meeting_id = resource_data
            .get("meetingId")
            .or_else(|| notification.get("meetingId"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_owned);
    }
    let resource_data_id = resource_data
        .get("id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let resource_lower = notification
        .get("resource")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_lowercase();
    let artifact = odata_type.to_lowercase().contains("calltranscript")
        || odata_type.to_lowercase().contains("callrecording")
        || resource_lower.contains("getalltranscripts")
        || resource_lower.contains("getallrecordings")
        || resource_lower.contains("/transcripts")
        || resource_lower.contains("/recordings")
        || resource_data_id.is_some_and(|id| looks_like_transcript_id(id, Some(&odata_type)));
    if meeting_id.is_none()
        && let Some(id) = resource_data_id
        && !artifact
    {
        meeting_id = Some(id.to_owned());
    }
    let join_web_url = resource_data
        .get("joinWebUrl")
        .or_else(|| notification.get("joinWebUrl"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned);
    let meeting_id = meeting_id
        .or(transcript_id)
        .or(recording_id)
        .unwrap_or_else(|| fallback_id.to_owned());
    NotificationMeeting {
        meeting_id,
        organizer_user_id,
        join_web_url,
    }
}
