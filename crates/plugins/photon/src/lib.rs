//! Optional Photon/Spectrum adapter for the native profile gateway.
mod api;
mod delivery;
mod storage;
mod stream;

#[cfg(test)]
mod tests;

use api::Api;
pub use api::ApiError;
use mercury_engine::plugins::{self, PluginSource, ProvenanceState};
use mercury_gateway_core::messaging::{
    AccessPolicy, Adapter, AdapterFactory, AdapterFuture, CONTRACT_VERSION, Capabilities,
    ConnectionFailure, DeliveryIntent, DeliveryPart, DeliveryResult, Descriptor,
    EffectCapabilities, EnrollmentCredential, Ingress, PreparationFailure, PromptText, Room,
    SendAttempt, StockAdapter, StockConfiguration, VerifiedAdapter, VerifiedInstallation,
};
use reqwest::Url;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    net::IpAddr,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard},
};
use tokio_util::sync::CancellationToken;

const PLATFORM: &str = "photon";
const MAX_TEXT: usize = 8_000;
const DEFAULT_SIDECAR_PORT: u16 = 8789;
const PROMPT_TEXT: PromptText = PromptText {
    limit: MAX_TEXT,
    escaped: false,
};

pub const STOCK_ADAPTER: StockAdapter = StockAdapter {
    platform: PLATFORM,
    schema: &[storage::TABLE],
    configure,
    replace_credential,
};

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn default_sidecar_port() -> u16 {
    DEFAULT_SIDECAR_PORT
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Settings {
    pub project_id: String,
    #[serde(default)]
    pub phone: Option<String>,
    #[serde(default)]
    pub line: Option<String>,
    #[serde(default)]
    pub sidecar_origin: Option<String>,
    #[serde(default = "default_sidecar_port")]
    pub sidecar_port: u16,
    #[serde(default)]
    pub read_receipts: bool,
    #[serde(default)]
    pub access: AccessPolicy,
    #[serde(default)]
    pub home: Option<Room>,
}

impl Settings {
    pub(crate) fn sidecar_origin(&self) -> anyhow::Result<Url> {
        if let Some(origin) = &self.sidecar_origin {
            let url =
                Url::parse(origin).map_err(|_| anyhow::anyhow!("Invalid Photon sidecar origin"))?;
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
                "Photon sidecar fixture origin must be a loopback HTTP listener"
            );
            return Ok(url);
        }
        anyhow::ensure!(self.sidecar_port != 0, "Invalid Photon sidecar port");
        Url::parse(&format!("http://127.0.0.1:{}/", self.sidecar_port))
            .map_err(|_| anyhow::anyhow!("Invalid Photon sidecar origin"))
    }

    fn validate(&self) -> anyhow::Result<()> {
        anyhow::ensure!(
            !self.project_id.trim().is_empty()
                && self.project_id.len() <= 128
                && !self.project_id.chars().any(char::is_control),
            "Photon Spectrum project ID is required"
        );
        for (label, value) in [("phone", &self.phone), ("line", &self.line)] {
            if let Some(value) = value {
                anyhow::ensure!(
                    !value.trim().is_empty()
                        && value.len() <= 64
                        && !value.chars().any(char::is_control),
                    "Invalid Photon {label}"
                );
            }
        }
        self.sidecar_origin()?;
        if let Some(home) = &self.home {
            anyhow::ensure!(
                !home.chat.trim().is_empty() && !home.chat.chars().any(char::is_control),
                "Invalid Photon home chat"
            );
        }
        Ok(())
    }
}

fn configure(root: &Path, settings: Value) -> anyhow::Result<StockConfiguration> {
    let settings: Settings = serde_json::from_value(settings)?;
    settings.validate()?;
    package_version(root)?;
    let policy = settings.access.clone();
    let document = serde_json::to_value(&settings)?;
    Ok(StockConfiguration {
        settings: document,
        policy,
        factory: Arc::new(Factory {
            root: root.to_owned(),
            settings,
            status: Arc::new(Mutex::new(Value::Null)),
        }),
    })
}

fn package_version(root: &Path) -> anyhow::Result<String> {
    let catalog = plugins::updates::catalog_for_review(root)?;
    let mut rows = catalog
        .iter()
        .filter(|row| row.name == "photon" && row.category == "platform");
    let row = rows
        .next()
        .ok_or_else(|| anyhow::anyhow!("Photon catalog package is unavailable in this profile"))?;
    anyhow::ensure!(
        rows.next().is_none(),
        "Multiple Photon catalog packages are available in this profile"
    );
    let source = PluginSource::from_catalog(&row.entry)?;
    let installed = plugins::installed(root)?;
    let mut packages = installed.iter().filter(|package| package.name == "photon");
    let package = packages.next().ok_or_else(|| {
        anyhow::anyhow!("Photon catalog package is not installed in this profile")
    })?;
    anyhow::ensure!(
        packages.next().is_none(),
        "Multiple Photon catalog packages are installed in this profile"
    );
    anyhow::ensure!(
        package.enabled,
        "Photon catalog package is installed but disabled"
    );
    anyhow::ensure!(
        package
            .provenance
            .as_ref()
            .map(|provenance| &provenance.source)
            == Some(&source),
        "Photon catalog package source does not match its catalog pin"
    );
    anyhow::ensure!(
        plugins::provenance_status(root, package).state == ProvenanceState::Trusted,
        "Photon catalog package is unverified"
    );
    anyhow::ensure!(
        !package.version.trim().is_empty(),
        "Photon catalog package version is unavailable"
    );
    Ok(package.version.clone())
}

fn replace_credential(previous: &Value, next: &Value) -> bool {
    [
        "project_id",
        "phone",
        "line",
        "sidecar_origin",
        "sidecar_port",
    ]
    .into_iter()
    .any(|key| previous.get(key) != next.get(key))
}

struct Factory {
    root: PathBuf,
    settings: Settings,
    status: Arc<Mutex<Value>>,
}

struct Connection {
    api: Api,
    settings: Settings,
    project_id: String,
    line: String,
    account: String,
    status: Arc<Mutex<Value>>,
}

struct Photon(Arc<Connection>);

impl AdapterFactory for Factory {
    fn descriptor(&self) -> Descriptor {
        Descriptor {
            platform: PLATFORM.into(),
            version: CONTRACT_VERSION,
            capabilities: Capabilities {
                text_intake: true,
                text_delivery: true,
                attachments: true,
                threads: false,
                interactive_prompts: true,
                progress: true,
                editing: false,
                wake: false,
                effects: EffectCapabilities::default(),
                prompt_text: PROMPT_TEXT,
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
            let package_version =
                package_version(&self.root).map_err(|_| ConnectionFailure::Configuration)?;
            let origin = self
                .settings
                .sidecar_origin()
                .map_err(|_| ConnectionFailure::Configuration)?;
            let token = api::sidecar_token(&self.settings.project_id, credential.secret());
            let api = Api::new(origin, self.settings.project_id.clone(), token);
            let verified = api.verify(&cancel).await.map_err(connection_failure)?;
            if verified.project_id != self.settings.project_id || verified.line.trim().is_empty() {
                return Err(ConnectionFailure::Credentials);
            }
            if self
                .settings
                .line
                .as_deref()
                .is_some_and(|line| line != verified.line)
            {
                return Err(ConnectionFailure::Credentials);
            }
            if self
                .settings
                .phone
                .as_deref()
                .is_some_and(|phone| verified.phone.as_deref() != Some(phone))
            {
                return Err(ConnectionFailure::Credentials);
            }
            let account = format!("photon:{}:{}", self.settings.project_id, verified.line);
            *lock(&self.status) = json!({
                "project_id": self.settings.project_id,
                "line": verified.line,
                "phone": verified.phone,
                "capabilities": verified.capabilities,
                "package_version": package_version,
                "ready": false,
                "revoked": false,
                "gap": false,
                "stream_offset": Value::Null,
            });
            let connection = Connection {
                api,
                settings: self.settings.clone(),
                project_id: self.settings.project_id.clone(),
                line: verified.line,
                account: account.clone(),
                status: self.status.clone(),
            };
            Ok(VerifiedAdapter {
                account,
                adapter: Arc::new(Photon(Arc::new(connection))),
            })
        })
    }
}

fn connection_failure(error: ApiError) -> ConnectionFailure {
    match error {
        ApiError::Cancelled => ConnectionFailure::Stopped,
        ApiError::Credentials => ConnectionFailure::Credentials,
        ApiError::Configuration | ApiError::Rejected { .. } => ConnectionFailure::Configuration,
        ApiError::Gone
        | ApiError::RateLimited { .. }
        | ApiError::Retryable
        | ApiError::Network
        | ApiError::Uncertain => ConnectionFailure::Retryable,
    }
}

impl Adapter for Photon {
    fn initial_transport_ready(&self) -> bool {
        false
    }

    fn verified_installation(&self) -> Option<VerifiedInstallation> {
        let origin =
            self.0.settings.sidecar_origin().ok().and_then(|url| {
                (url.scheme() == "https").then(|| url.origin().ascii_serialization())
            });
        Some(VerifiedInstallation {
            installation: self.0.account.clone(),
            tenant: None,
            application: Some(self.0.project_id.clone()),
            receiver: Some(self.0.account.clone()),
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
        Box::pin(async move { stream::serve(self.0.clone(), ingress, cancel).await })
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
