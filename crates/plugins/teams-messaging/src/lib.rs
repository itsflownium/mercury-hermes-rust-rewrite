//! Optional Microsoft Teams messaging adapter for the native profile gateway.
mod api;
mod auth;
mod delivery;
mod intake;
mod store;

#[cfg(test)]
mod tests;

use api::Api;
pub use api::ApiError;
use auth::Verifier;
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

const PLATFORM: &str = "teams";
const MAX_TEXT: usize = 4_000;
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

fn default_issuer() -> String {
    "https://api.botframework.com".into()
}

fn default_jwks_url() -> String {
    "https://login.botframework.com/v1/.well-known/keys".into()
}

fn default_token_url() -> String {
    "https://login.microsoftonline.com/botframework.com/oauth2/v2.0/token".into()
}

fn default_scope() -> String {
    "https://api.botframework.com/.default".into()
}

fn default_webhook_port() -> u16 {
    8770
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Settings {
    pub app_id: String,
    #[serde(default)]
    pub tenant_id: Option<String>,
    #[serde(default = "default_issuer")]
    pub issuer: String,
    #[serde(default = "default_jwks_url")]
    pub jwks_url: String,
    #[serde(default = "default_token_url")]
    pub token_url: String,
    #[serde(default = "default_scope")]
    pub scope: String,
    #[serde(default = "default_webhook_port")]
    pub webhook_port: u16,
    #[serde(default)]
    pub access: AccessPolicy,
    #[serde(default)]
    pub home: Option<Room>,
}

impl Settings {
    fn validate(&self) -> anyhow::Result<()> {
        anyhow::ensure!(
            !self.app_id.trim().is_empty()
                && self.app_id.len() <= 128
                && !self.app_id.chars().any(char::is_control),
            "Microsoft Teams app ID is required"
        );
        if let Some(tenant) = &self.tenant_id {
            anyhow::ensure!(
                !tenant.trim().is_empty() && !tenant.chars().any(char::is_control),
                "Invalid Microsoft Teams tenant ID"
            );
        }
        anyhow::ensure!(
            !self.issuer.trim().is_empty()
                && self.issuer.len() <= 320
                && !self.issuer.chars().any(char::is_control),
            "Microsoft Teams token issuer is required"
        );
        safe_url(&self.jwks_url, "Microsoft Teams signing key URL")?;
        safe_url(&self.token_url, "Microsoft Teams token URL")?;
        anyhow::ensure!(
            !self.scope.trim().is_empty()
                && self.scope.len() <= 512
                && !self.scope.chars().any(char::is_control),
            "Microsoft Teams token scope is required"
        );
        if let Some(home) = &self.home {
            anyhow::ensure!(
                !home.chat.trim().is_empty() && !home.chat.chars().any(char::is_control),
                "Invalid Microsoft Teams home chat"
            );
        }
        Ok(())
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
        "app_id",
        "tenant_id",
        "issuer",
        "jwks_url",
        "token_url",
        "scope",
        "webhook_port",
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
    pub verifier: Verifier,
    pub settings: Settings,
    pub status: Arc<Mutex<Value>>,
}

struct Teams(Arc<Connection>);

impl AdapterFactory for Factory {
    fn descriptor(&self) -> Descriptor {
        Descriptor {
            platform: PLATFORM.into(),
            version: CONTRACT_VERSION,
            capabilities: Capabilities {
                threads: true,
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
            let api = Api::new(
                self.settings.token_url.clone(),
                self.settings.scope.clone(),
                self.settings.app_id.clone(),
                credential.secret().to_owned(),
            );
            api.verify(&cancel).await.map_err(connection_failure)?;
            let verifier = Verifier::new(
                api.client().clone(),
                self.settings.jwks_url.clone(),
                self.settings.issuer.clone(),
                self.settings.app_id.clone(),
            );
            *lock(&self.status) = json!({
                "app_id": self.settings.app_id,
                "webhook_port": self.settings.webhook_port,
                "webhook_path": intake::ACTIVITY_PATH,
                "events": 0,
                "auth_failures": 0,
                "reauthorization_required": false,
                "ready": false,
            });
            let connection = Connection {
                api,
                verifier,
                settings: self.settings.clone(),
                status: self.status.clone(),
            };
            Ok(VerifiedAdapter {
                account: self.settings.app_id.clone(),
                adapter: Arc::new(Teams(Arc::new(connection))),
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

impl Adapter for Teams {
    fn initial_transport_ready(&self) -> bool {
        false
    }

    fn verified_installation(&self) -> Option<VerifiedInstallation> {
        Some(VerifiedInstallation {
            installation: self.0.settings.app_id.clone(),
            tenant: self.0.settings.tenant_id.clone(),
            application: Some(self.0.settings.app_id.clone()),
            receiver: Some(format!("teams:{}", self.0.settings.app_id)),
            origin: None,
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
