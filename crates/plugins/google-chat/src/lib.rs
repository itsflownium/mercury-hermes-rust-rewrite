//! Optional Google Chat adapter for the native profile gateway.
mod api;
mod auth;
mod delivery;
mod intake;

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

const PLATFORM: &str = "google_chat";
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

fn default_issuer() -> String {
    "chat@system.gserviceaccount.com".into()
}

fn default_jwks_url() -> String {
    "https://www.googleapis.com/service_accounts/v1/jwk/chat@system.gserviceaccount.com".into()
}

fn default_token_url() -> String {
    "https://oauth2.googleapis.com/token".into()
}

fn default_api_origin() -> String {
    "https://chat.googleapis.com/".into()
}

fn default_webhook_port() -> u16 {
    8767
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Settings {
    pub project_number: String,
    pub service_account_email: String,
    #[serde(default = "default_issuer")]
    pub issuer: String,
    #[serde(default = "default_jwks_url")]
    pub jwks_url: String,
    #[serde(default = "default_token_url")]
    pub token_url: String,
    #[serde(default = "default_api_origin")]
    pub api_origin: String,
    #[serde(default = "default_webhook_port")]
    pub webhook_port: u16,
    #[serde(default)]
    pub app_user_id: Option<String>,
    #[serde(default)]
    pub access: AccessPolicy,
    #[serde(default)]
    pub home: Option<Room>,
}

impl Settings {
    fn api_origin(&self) -> anyhow::Result<Url> {
        let mut url = safe_url(&self.api_origin, "Google Chat API origin")?;
        if !url.path().ends_with('/') {
            let path = format!("{}/", url.path());
            url.set_path(&path);
        }
        Ok(url)
    }

    fn validate(&self) -> anyhow::Result<()> {
        anyhow::ensure!(
            !self.project_number.trim().is_empty()
                && self.project_number.len() <= 64
                && self.project_number.chars().all(|c| c.is_ascii_digit()),
            "Google Chat project number is required"
        );
        anyhow::ensure!(
            !self.service_account_email.trim().is_empty()
                && self.service_account_email.len() <= 320
                && self.service_account_email.contains('@')
                && !self.service_account_email.chars().any(char::is_control),
            "Google Chat service account email is required"
        );
        anyhow::ensure!(
            !self.issuer.trim().is_empty()
                && self.issuer.len() <= 320
                && !self.issuer.chars().any(char::is_control),
            "Google Chat token issuer is required"
        );
        safe_url(&self.jwks_url, "Google Chat signing key URL")?;
        safe_url(&self.token_url, "Google Chat token URL")?;
        self.api_origin()?;
        if let Some(app_user_id) = &self.app_user_id {
            anyhow::ensure!(
                !app_user_id.trim().is_empty() && !app_user_id.chars().any(char::is_control),
                "Invalid Google Chat app user ID"
            );
        }
        if let Some(home) = &self.home {
            anyhow::ensure!(
                !home.chat.trim().is_empty() && !home.chat.chars().any(char::is_control),
                "Invalid Google Chat home chat"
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
        "project_number",
        "service_account_email",
        "issuer",
        "jwks_url",
        "token_url",
        "api_origin",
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

struct GoogleChat(Arc<Connection>);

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
            let origin = self
                .settings
                .api_origin()
                .map_err(|_| ConnectionFailure::Configuration)?;
            let api = Api::new(
                origin,
                self.settings.token_url.clone(),
                self.settings.service_account_email.clone(),
                credential.secret(),
            )
            .map_err(|_| ConnectionFailure::Configuration)?;
            api.verify(&cancel).await.map_err(connection_failure)?;
            let verifier = Verifier::new(
                api.client().clone(),
                self.settings.jwks_url.clone(),
                self.settings.issuer.clone(),
                self.settings.project_number.clone(),
            );
            *lock(&self.status) = json!({
                "project_number": self.settings.project_number,
                "service_account_email": self.settings.service_account_email,
                "webhook_port": self.settings.webhook_port,
                "webhook_path": intake::WEBHOOK_PATH,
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
                account: self.settings.service_account_email.clone(),
                adapter: Arc::new(GoogleChat(Arc::new(connection))),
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

impl Adapter for GoogleChat {
    fn initial_transport_ready(&self) -> bool {
        false
    }

    fn verified_installation(&self) -> Option<VerifiedInstallation> {
        let origin =
            self.0.settings.api_origin().ok().and_then(|url| {
                (url.scheme() == "https").then(|| url.origin().ascii_serialization())
            });
        Some(VerifiedInstallation {
            installation: self.0.settings.service_account_email.clone(),
            tenant: Some(self.0.settings.project_number.clone()),
            application: Some(self.0.settings.service_account_email.clone()),
            receiver: Some(format!("google_chat:{}", self.0.settings.project_number)),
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
