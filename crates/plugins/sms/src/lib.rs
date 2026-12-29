//! Optional Twilio SMS adapter for the native profile gateway.
mod api;
mod delivery;
mod intake;
mod store;

#[cfg(test)]
mod tests;

use api::Api;
pub use api::ApiError;
use mercury_gateway_core::messaging::{
    AccessPolicy, Adapter, AdapterFactory, AdapterFuture, CONTRACT_VERSION, Capabilities,
    ConnectionFailure, DeliveryIntent, DeliveryPart, DeliveryResult, Descriptor,
    EnrollmentCredential, Ingress, PreparationFailure, PromptText, Room, SendAttempt, StockAdapter,
    StockConfiguration, VerifiedAdapter, VerifiedInstallation,
};
use reqwest::Url;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    net::IpAddr,
    path::Path,
    sync::{Arc, Mutex, MutexGuard},
};
use tokio_util::sync::CancellationToken;

const PLATFORM: &str = "sms";
const MAX_TEXT: usize = 160;
const PROMPT_TEXT: PromptText = PromptText {
    limit: MAX_TEXT,
    escaped: false,
};

pub const STOCK_ADAPTER: StockAdapter = StockAdapter {
    platform: PLATFORM,
    schema: &[store::TABLE],
    configure,
    replace_credential,
};

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn default_webhook_port() -> u16 {
    8766
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Settings {
    pub account_sid: String,
    pub from_number: String,
    #[serde(default = "default_webhook_port")]
    pub webhook_port: u16,
    #[serde(default)]
    pub webhook_url: Option<String>,
    #[serde(default)]
    pub status_url: Option<String>,
    #[serde(default)]
    pub api_origin: Option<String>,
    #[serde(default)]
    pub access: AccessPolicy,
    #[serde(default)]
    pub home: Option<Room>,
}

impl Settings {
    fn origin(&self) -> anyhow::Result<Url> {
        if let Some(origin) = &self.api_origin {
            return loopback_origin(origin, "Twilio API fixture origin");
        }
        Ok(Url::parse("https://api.twilio.com/").expect("fixed Twilio API origin"))
    }

    fn validate(&self) -> anyhow::Result<()> {
        anyhow::ensure!(
            !self.account_sid.trim().is_empty()
                && self.account_sid.len() <= 64
                && !self.account_sid.chars().any(char::is_control),
            "Twilio account SID is required"
        );
        anyhow::ensure!(
            self.from_number.starts_with('+')
                && (2..=16).contains(&self.from_number.len())
                && !self.from_number.starts_with("+0")
                && self.from_number[1..].chars().all(|c| c.is_ascii_digit()),
            "Twilio sender number must be E.164"
        );
        self.origin()?;
        for (name, value) in [
            ("webhook URL", &self.webhook_url),
            ("status URL", &self.status_url),
        ] {
            if let Some(value) = value {
                let url =
                    Url::parse(value).map_err(|_| anyhow::anyhow!("Invalid Twilio {name}"))?;
                anyhow::ensure!(
                    safe_url(&url),
                    "Twilio {name} must be HTTPS or a loopback HTTP URL"
                );
            }
        }
        if let Some(home) = &self.home {
            anyhow::ensure!(
                !home.chat.trim().is_empty() && !home.chat.chars().any(char::is_control),
                "Invalid SMS home chat"
            );
        }
        Ok(())
    }
}

fn loopback_origin(origin: &str, label: &str) -> anyhow::Result<Url> {
    let url = Url::parse(origin).map_err(|_| anyhow::anyhow!("Invalid {label}"))?;
    let host = url.host_str().unwrap_or_default();
    let loopback = host == "localhost"
        || host
            .trim_matches(['[', ']'])
            .parse::<IpAddr>()
            .is_ok_and(|ip| ip.is_loopback());
    anyhow::ensure!(
        url.scheme() == "http"
            && loopback
            && url.port().is_some()
            && url.path() == "/"
            && url.query().is_none()
            && url.fragment().is_none()
            && url.username().is_empty()
            && url.password().is_none(),
        "{label} must be a loopback HTTP listener"
    );
    Ok(url)
}

fn safe_url(url: &Url) -> bool {
    if !url.username().is_empty() || url.password().is_some() {
        return false;
    }
    match url.scheme() {
        "https" => true,
        "http" => url.host_str().is_some_and(|host| {
            host == "localhost"
                || host
                    .trim_matches(['[', ']'])
                    .parse::<IpAddr>()
                    .is_ok_and(|ip| ip.is_loopback())
        }),
        _ => false,
    }
}

fn configure(_root: &Path, settings: Value) -> anyhow::Result<StockConfiguration> {
    let settings: Settings = serde_json::from_value(settings)?;
    settings.validate()?;
    let policy = settings.access.clone();
    let document = serde_json::to_value(&settings)?;
    Ok(StockConfiguration {
        settings: document,
        policy,
        factory: Arc::new(Factory {
            settings,
            status: Arc::new(Mutex::new(Value::Null)),
        }),
    })
}

fn replace_credential(previous: &Value, next: &Value) -> bool {
    [
        "account_sid",
        "from_number",
        "api_origin",
        "webhook_url",
        "status_url",
    ]
    .into_iter()
    .any(|key| previous.get(key) != next.get(key))
}

struct Factory {
    settings: Settings,
    status: Arc<Mutex<Value>>,
}

struct Connection {
    api: Api,
    settings: Settings,
    auth_token: String,
    status: Arc<Mutex<Value>>,
}

struct Sms(Arc<Connection>);

impl AdapterFactory for Factory {
    fn descriptor(&self) -> Descriptor {
        Descriptor {
            platform: PLATFORM.into(),
            version: CONTRACT_VERSION,
            capabilities: Capabilities {
                prompt_text: PROMPT_TEXT,
                ..Capabilities::TEXT
            },
        }
    }

    fn verification_status(&self) -> Option<Value> {
        Some(lock(&self.status).clone())
    }

    fn connect(
        &self,
        _: CancellationToken,
    ) -> AdapterFuture<'_, Result<VerifiedAdapter, ConnectionFailure>> {
        Box::pin(std::future::ready(Err(ConnectionFailure::Credentials)))
    }

    fn connect_enrolled(
        &self,
        credential: EnrollmentCredential,
        cancel: CancellationToken,
    ) -> AdapterFuture<'_, Result<VerifiedAdapter, ConnectionFailure>> {
        Box::pin(async move {
            let origin = self
                .settings
                .origin()
                .map_err(|_| ConnectionFailure::Configuration)?;
            let api = Api::new(
                origin,
                self.settings.account_sid.clone(),
                credential.secret().to_owned(),
            )
            .map_err(connection_failure)?;
            api.account(&cancel).await.map_err(connection_failure)?;
            *lock(&self.status) = json!({
                "account_sid": self.settings.account_sid,
                "from_number": self.settings.from_number,
                "webhook_port": self.settings.webhook_port,
                "webhook_path": intake::WEBHOOK_PATH,
                "status_path": intake::STATUS_PATH,
                "last_status": null,
                "status_callbacks": 0,
                "ready": false,
            });
            let connection = Connection {
                api,
                settings: self.settings.clone(),
                auth_token: credential.secret().to_owned(),
                status: self.status.clone(),
            };
            Ok(VerifiedAdapter {
                account: self.settings.account_sid.clone(),
                adapter: Arc::new(Sms(Arc::new(connection))),
            })
        })
    }
}

fn connection_failure(error: ApiError) -> ConnectionFailure {
    match error {
        ApiError::Cancelled => ConnectionFailure::Stopped,
        ApiError::Credentials => ConnectionFailure::Credentials,
        ApiError::Configuration => ConnectionFailure::Configuration,
        ApiError::RateLimited { .. }
        | ApiError::Retryable
        | ApiError::Network
        | ApiError::Uncertain => ConnectionFailure::Retryable,
        ApiError::Rejected { .. } => ConnectionFailure::Configuration,
    }
}

impl Adapter for Sms {
    fn initial_transport_ready(&self) -> bool {
        false
    }

    fn verified_installation(&self) -> Option<VerifiedInstallation> {
        let origin =
            self.0.settings.origin().ok().and_then(|api| {
                (api.scheme() == "https").then(|| api.origin().ascii_serialization())
            });
        Some(VerifiedInstallation {
            installation: self.0.settings.account_sid.clone(),
            tenant: None,
            application: Some(self.0.settings.account_sid.clone()),
            receiver: Some(format!("sms:{}", self.0.settings.from_number)),
            origin,
            device: None,
            local_client: None,
        })
    }

    fn listen(
        &self,
        ingress: Ingress,
        cancel: CancellationToken,
    ) -> AdapterFuture<'_, ConnectionFailure> {
        Box::pin(async move { intake::serve(self.0.clone(), ingress, cancel).await })
    }

    fn prepare(&self, intent: &DeliveryIntent) -> Result<Vec<DeliveryPart>, PreparationFailure> {
        delivery::prepare(intent)
    }

    fn send(
        &self,
        attempt: SendAttempt,
        ingress: Ingress,
        cancel: CancellationToken,
    ) -> AdapterFuture<'_, DeliveryResult> {
        Box::pin(async move { delivery::send(&self.0, attempt, &ingress, &cancel).await })
    }
}
