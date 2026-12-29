//! Optional BlueBubbles iMessage bridge adapter for the native profile gateway.
mod api;
mod delivery;
mod intake;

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

const PLATFORM: &str = "bluebubbles";
const MAX_TEXT: usize = 4_000;
const PROMPT_TEXT: PromptText = PromptText {
    limit: MAX_TEXT,
    escaped: false,
};

pub const STOCK_ADAPTER: StockAdapter = StockAdapter {
    platform: PLATFORM,
    schema: &[],
    configure,
    replace_credential,
};

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn default_webhook_port() -> u16 {
    8768
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Settings {
    pub server_url: String,
    #[serde(default = "default_webhook_port")]
    pub webhook_port: u16,
    pub webhook_secret: String,
    #[serde(default)]
    pub webhook_url: Option<String>,
    #[serde(default)]
    pub bot_handle: Option<String>,
    #[serde(default)]
    pub access: AccessPolicy,
    #[serde(default)]
    pub home: Option<Room>,
}

impl Settings {
    fn origin(&self) -> anyhow::Result<Url> {
        let mut url = safe_url(&self.server_url, "BlueBubbles server URL")?;
        if !url.path().ends_with('/') {
            let path = format!("{}/", url.path());
            url.set_path(&path);
        }
        Ok(url)
    }

    fn validate(&self) -> anyhow::Result<()> {
        self.origin()?;
        anyhow::ensure!(
            !self.webhook_secret.is_empty()
                && self.webhook_secret.len() <= 128
                && self
                    .webhook_secret
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'),
            "BlueBubbles webhook secret must be a bounded URL-safe token"
        );
        if let Some(url) = &self.webhook_url {
            let url = safe_url(url, "BlueBubbles webhook URL")?;
            anyhow::ensure!(
                url.path()
                    .ends_with(&format!("/bluebubbles/webhook/{}", self.webhook_secret)),
                "BlueBubbles webhook URL must end with the receiver path"
            );
        }
        if let Some(handle) = &self.bot_handle {
            anyhow::ensure!(
                !handle.trim().is_empty()
                    && handle.len() <= 128
                    && !handle.chars().any(char::is_control),
                "Invalid BlueBubbles bot handle"
            );
        }
        if let Some(home) = &self.home {
            anyhow::ensure!(
                !home.chat.trim().is_empty() && !home.chat.chars().any(char::is_control),
                "Invalid BlueBubbles home chat"
            );
        }
        Ok(())
    }

    fn webhook_url(&self, port: u16) -> String {
        self.webhook_url.clone().unwrap_or_else(|| {
            format!(
                "http://127.0.0.1:{port}/bluebubbles/webhook/{}",
                self.webhook_secret
            )
        })
    }
}

fn safe_url(value: &str, label: &str) -> anyhow::Result<Url> {
    let url = Url::parse(value).map_err(|_| anyhow::anyhow!("Invalid {label}"))?;
    let host = url.host_str().unwrap_or_default();
    let loopback = host == "localhost"
        || host
            .trim_matches(['[', ']'])
            .parse::<IpAddr>()
            .is_ok_and(|ip| ip.is_loopback());
    anyhow::ensure!(
        (url.scheme() == "https" || (url.scheme() == "http" && loopback))
            && url.query().is_none()
            && url.fragment().is_none()
            && url.username().is_empty()
            && url.password().is_none(),
        "{label} must be HTTPS or a loopback HTTP URL"
    );
    Ok(url)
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
        "server_url",
        "webhook_port",
        "webhook_secret",
        "webhook_url",
    ]
    .into_iter()
    .any(|key| previous.get(key) != next.get(key))
}

struct Factory {
    settings: Settings,
    status: Arc<Mutex<Value>>,
}

pub(crate) struct Connection {
    pub api: Api,
    pub settings: Settings,
    pub status: Arc<Mutex<Value>>,
}

struct BlueBubbles(Arc<Connection>);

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
            let api = Api::new(origin, credential.secret().to_owned());
            api.server_info(&cancel).await.map_err(connection_failure)?;
            *lock(&self.status) = json!({
                "server_url": self.settings.server_url,
                "webhook_port": self.settings.webhook_port,
                "webhook_path": "/bluebubbles/webhook",
                "webhook_id": null,
                "events": 0,
                "auth_failures": 0,
                "ready": false,
            });
            let connection = Connection {
                api,
                settings: self.settings.clone(),
                status: self.status.clone(),
            };
            Ok(VerifiedAdapter {
                account: self.settings.server_url.clone(),
                adapter: Arc::new(BlueBubbles(Arc::new(connection))),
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

impl Adapter for BlueBubbles {
    fn initial_transport_ready(&self) -> bool {
        false
    }

    fn verified_installation(&self) -> Option<VerifiedInstallation> {
        let origin =
            self.0.settings.origin().ok().and_then(|url| {
                (url.scheme() == "https").then(|| url.origin().ascii_serialization())
            });
        Some(VerifiedInstallation {
            installation: self.0.settings.server_url.clone(),
            tenant: None,
            application: None,
            receiver: Some(format!("bluebubbles:{}", self.0.settings.server_url)),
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
