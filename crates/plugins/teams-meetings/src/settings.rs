use mercury_gateway_core::stock_plugins::{
    MeetingNotification, MeetingPolicy, MeetingRejection, MeetingTarget,
};
use reqwest::Url;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{net::IpAddr, path::Path};
use subtle::ConstantTimeEq;

pub(super) const DEFAULT_TRANSCRIPT_MIN_CHARS: usize = 80;

fn default_transcript_min_chars() -> usize {
    DEFAULT_TRANSCRIPT_MIN_CHARS
}

fn default_true() -> bool {
    true
}

fn default_accepted_resources() -> Vec<String> {
    vec!["communications/onlineMeetings".into()]
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Settings {
    pub tenant_id: String,
    pub client_id: String,
    pub client_secret: String,
    pub webhook_client_state: String,
    #[serde(default)]
    pub graph_origin: Option<String>,
    #[serde(default)]
    pub authority_origin: Option<String>,
    #[serde(default = "default_accepted_resources")]
    pub accepted_resources: Vec<String>,
    #[serde(default = "default_transcript_min_chars")]
    pub transcript_min_chars: usize,
    #[serde(default = "default_true")]
    pub transcription_fallback: bool,
    pub delivery: DeliverySettings,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct DeliverySettings {
    pub mode: String,
    #[serde(default)]
    pub tenant_id: Option<String>,
    #[serde(default)]
    pub chat_id: Option<String>,
    #[serde(default)]
    pub team_id: Option<String>,
    #[serde(default)]
    pub channel_id: Option<String>,
    #[serde(default)]
    pub incoming_webhook_url: Option<String>,
}

fn text(value: &str, label: &str, max: usize) -> Result<(), String> {
    let value = value.trim();
    if value.is_empty() || value.len() > max || value.chars().any(char::is_control) {
        return Err(format!("Invalid {label}"));
    }
    Ok(())
}

fn loopback_origin(value: &str, label: &str) -> Result<Url, String> {
    let url = Url::parse(value).map_err(|_| format!("Invalid {label}"))?;
    let host = url.host_str().unwrap_or_default();
    let loopback = host == "localhost"
        || host
            .trim_matches(['[', ']'])
            .parse::<IpAddr>()
            .is_ok_and(|ip| ip.is_loopback());
    if !(url.scheme() == "http"
        && loopback
        && url.port().is_some()
        && url.path() == "/"
        && url.query().is_none()
        && url.fragment().is_none()
        && url.username().is_empty()
        && url.password().is_none())
    {
        return Err(format!(
            "{label} must be a loopback HTTP listener with a port and root path"
        ));
    }
    Ok(url)
}

fn webhook_url(value: &str) -> Result<Url, String> {
    let url = Url::parse(value).map_err(|_| "Invalid incoming webhook URL".to_owned())?;
    let host = url.host_str().unwrap_or_default();
    let loopback = host == "localhost"
        || host
            .trim_matches(['[', ']'])
            .parse::<IpAddr>()
            .is_ok_and(|ip| ip.is_loopback());
    if !((url.scheme() == "https" || (url.scheme() == "http" && loopback))
        && !host.is_empty()
        && url.fragment().is_none()
        && url.username().is_empty()
        && url.password().is_none())
    {
        return Err("Incoming webhook URL must be HTTPS or loopback HTTP".into());
    }
    Ok(url)
}

impl Settings {
    pub(super) fn normalize(mut self) -> Self {
        let mode = self.delivery.mode.trim().to_ascii_lowercase();
        self.delivery.mode = match mode.as_str() {
            "graph"
                if self
                    .delivery
                    .chat_id
                    .as_deref()
                    .is_some_and(|value| !value.trim().is_empty()) =>
            {
                "graph_chat".into()
            }
            "graph" => "graph_channel".into(),
            other => other.to_owned(),
        };
        if self.accepted_resources.is_empty() {
            self.accepted_resources = default_accepted_resources();
        }
        self
    }

    pub(super) fn validate(&self) -> Result<(), String> {
        text(&self.tenant_id, "Microsoft Graph tenant ID", 128)?;
        text(&self.client_id, "Microsoft Graph client ID", 128)?;
        text(&self.client_secret, "Microsoft Graph client secret", 512)?;
        text(
            &self.webhook_client_state,
            "Graph webhook client state",
            512,
        )?;
        if let Some(origin) = &self.graph_origin {
            loopback_origin(origin, "Graph fixture origin")?;
        }
        if let Some(origin) = &self.authority_origin {
            loopback_origin(origin, "Microsoft identity fixture origin")?;
        }
        for resource in &self.accepted_resources {
            text(
                resource.trim().trim_matches('/'),
                "accepted Graph resource",
                256,
            )?;
        }
        if self.transcript_min_chars > 100_000 {
            return Err("transcript_min_chars is too large".into());
        }
        if let Some(tenant) = &self.delivery.tenant_id
            && tenant.trim() != self.tenant_id.trim()
        {
            return Err("Delivery tenant must match the Graph tenant".into());
        }
        match self.delivery.mode.as_str() {
            "graph_chat" => {
                let chat = self
                    .delivery
                    .chat_id
                    .as_deref()
                    .ok_or("Graph chat delivery requires chat_id")?;
                text(chat, "Teams chat ID", 512)?;
            }
            "graph_channel" => {
                let team = self
                    .delivery
                    .team_id
                    .as_deref()
                    .ok_or("Graph channel delivery requires team_id")?;
                let channel = self
                    .delivery
                    .channel_id
                    .as_deref()
                    .ok_or("Graph channel delivery requires channel_id")?;
                text(team, "Teams team ID", 512)?;
                text(channel, "Teams channel ID", 512)?;
            }
            "incoming_webhook" => {
                let url = self
                    .delivery
                    .incoming_webhook_url
                    .as_deref()
                    .ok_or("Incoming webhook delivery requires incoming_webhook_url")?;
                webhook_url(url)?;
            }
            _ => {
                return Err(
                    "Delivery mode must be graph_chat, graph_channel or incoming_webhook".into(),
                );
            }
        }
        Ok(())
    }

    pub(super) fn graph_origin(&self) -> Result<Url, String> {
        match &self.graph_origin {
            Some(origin) => loopback_origin(origin, "Graph fixture origin"),
            None => Ok(Url::parse("https://graph.microsoft.com/").expect("fixed Graph origin")),
        }
    }

    pub(super) fn authority_origin(&self) -> Result<Url, String> {
        match &self.authority_origin {
            Some(origin) => loopback_origin(origin, "Microsoft identity fixture origin"),
            None => Ok(
                Url::parse("https://login.microsoftonline.com/").expect("fixed identity origin")
            ),
        }
    }

    pub(super) fn target(&self) -> Result<MeetingTarget, String> {
        let tenant_id = self.tenant_id.trim().to_owned();
        let (conversation, chat_id, team_id, channel_id) = match self.delivery.mode.as_str() {
            "graph_chat" => {
                let chat = self
                    .delivery
                    .chat_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .ok_or("Graph chat delivery requires chat_id")?
                    .to_owned();
                (chat.clone(), Some(chat), None, None)
            }
            "graph_channel" => {
                let team = self
                    .delivery
                    .team_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .ok_or("Graph channel delivery requires team_id")?
                    .to_owned();
                let channel = self
                    .delivery
                    .channel_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .ok_or("Graph channel delivery requires channel_id")?
                    .to_owned();
                (format!("{team}/{channel}"), None, Some(team), Some(channel))
            }
            "incoming_webhook" => {
                let url = self
                    .delivery
                    .incoming_webhook_url
                    .as_deref()
                    .ok_or("Incoming webhook delivery requires incoming_webhook_url")?;
                let parsed = webhook_url(url)?;
                let destination = format!(
                    "incoming-webhook:{}",
                    sha256_hex(parsed.as_str().as_bytes())
                );
                (destination, None, None, None)
            }
            _ => {
                return Err(
                    "Delivery mode must be graph_chat, graph_channel or incoming_webhook".into(),
                );
            }
        };
        Ok(MeetingTarget {
            tenant_id,
            mode: self.delivery.mode.clone(),
            conversation,
            chat_id,
            team_id,
            channel_id,
        })
    }

    pub(super) fn resource_accepted(&self, resource: &str) -> bool {
        let resource = resource.trim().trim_matches('/');
        self.accepted_resources.iter().any(|pattern| {
            let mut pattern = pattern.trim().trim_matches('/');
            if let Some(stripped) = pattern.strip_suffix('*') {
                pattern = stripped.trim_end_matches('/');
            }
            !pattern.is_empty()
                && (resource == pattern || resource.starts_with(&format!("{pattern}/")))
        })
    }
}

pub(super) fn validate(_root: &Path, raw: &Value) -> Result<Value, String> {
    let settings: Settings =
        serde_json::from_value(raw.clone()).map_err(|error| error.to_string())?;
    let settings = settings.normalize();
    settings.validate()?;
    let target = settings.target()?;
    if target.tenant_id != settings.tenant_id.trim() {
        return Err("Delivery tenant must match the Graph tenant".into());
    }
    serde_json::to_value(settings).map_err(|error| error.to_string())
}

pub(super) fn policy(raw: &Value) -> Result<MeetingPolicy, String> {
    let settings: Settings =
        serde_json::from_value(raw.clone()).map_err(|error| error.to_string())?;
    let settings = settings.normalize();
    settings.validate()?;
    Ok(MeetingPolicy {
        tenant_id: settings.tenant_id.trim().to_owned(),
        target: settings.target()?,
    })
}

fn constant_time_eq(left: &str, right: &str) -> bool {
    left.as_bytes().ct_eq(right.as_bytes()).into()
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = ring::digest::digest(&ring::digest::SHA256, bytes);
    digest
        .as_ref()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn sanitize_raw(value: &Value) -> Value {
    match value {
        Value::Object(object) => Value::Object(
            object
                .iter()
                .filter(|(key, _)| !key.eq_ignore_ascii_case("clientState"))
                .map(|(key, value)| (key.clone(), sanitize_raw(value)))
                .collect(),
        ),
        Value::Array(items) => Value::Array(items.iter().map(sanitize_raw).collect()),
        other => other.clone(),
    }
}

pub(super) fn authorize(
    settings_value: &Value,
    raw: &Value,
) -> Result<MeetingNotification, MeetingRejection> {
    let settings: Settings = serde_json::from_value(settings_value.clone())
        .map_err(|_| MeetingRejection::invalid("settings are invalid"))?;
    let settings = settings.normalize();
    settings.validate().map_err(MeetingRejection::invalid)?;
    let object = raw
        .as_object()
        .ok_or_else(|| MeetingRejection::invalid("notification must be an object"))?;
    let client_state = object
        .get("clientState")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if !constant_time_eq(client_state, &settings.webhook_client_state) {
        return Err(MeetingRejection::forbidden("invalid client state"));
    }
    let field = |name: &str, max: usize| -> Result<String, MeetingRejection> {
        let value = object
            .get(name)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| {
                !value.is_empty() && value.len() <= max && !value.chars().any(char::is_control)
            })
            .ok_or_else(|| MeetingRejection::invalid("malformed notification"))?;
        Ok(value.to_owned())
    };
    let subscription_id = field("subscriptionId", 512)?;
    let tenant_id = field("tenantId", 128)?;
    let resource = field("resource", 1024)?;
    if !settings.resource_accepted(&resource) {
        return Err(MeetingRejection::invalid(
            "notification resource is not accepted",
        ));
    }
    let change_type = object
        .get("changeType")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| {
            !value.is_empty() && value.len() <= 128 && !value.chars().any(char::is_control)
        })
        .unwrap_or("graph.notification")
        .to_owned();
    let sanitized = sanitize_raw(raw);
    let notification_id = match object.get("id").and_then(Value::as_str) {
        Some(id)
            if !id.trim().is_empty() && id.len() <= 512 && !id.chars().any(char::is_control) =>
        {
            id.trim().to_owned()
        }
        Some(_) => return Err(MeetingRejection::invalid("invalid notification id")),
        None => {
            let canonical = serde_json::to_vec(&sanitized)
                .map_err(|_| MeetingRejection::invalid("malformed notification"))?;
            format!("sha256:{}", sha256_hex(&canonical))
        }
    };
    Ok(MeetingNotification {
        notification_id,
        subscription_id,
        tenant_id,
        resource,
        change_type,
        raw: sanitized,
    })
}
