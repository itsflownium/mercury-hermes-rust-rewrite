//! Optional LINE Messaging API adapter for the native profile gateway.
mod api;
mod delivery;
mod intake;

#[cfg(test)]
mod tests;

use api::{Api, ApiError, Credential};
use mercury_engine::plugins::{self, PluginSource, ProvenanceState};
use mercury_gateway_core::messaging::{
    AccessPolicy, Adapter, AdapterFactory, AdapterFuture, CONTRACT_VERSION, Capabilities,
    ConnectionFailure, DeliveryIntent, DeliveryPart, DeliveryResult, Descriptor,
    EnrollmentCredential, Ingress, PreparationFailure, PromptText, SendAttempt, StockAdapter,
    StockConfiguration, VerifiedAdapter, VerifiedInstallation,
};
use reqwest::Url;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    net::{IpAddr, SocketAddr},
    path::Path,
    sync::{Arc, Mutex, MutexGuard},
};
use tokio_util::sync::CancellationToken;

const PLATFORM: &str = "line";
const MAX_TEXT: usize = 5_000;
const PROMPT_TEXT: PromptText = PromptText {
    limit: MAX_TEXT,
    escaped: false,
};
const DEFAULT_RECEIVER_BIND: &str = "127.0.0.1:8646";
const DEFAULT_RECEIVER_PATH: &str = "/line/webhook";
const DEFAULT_REPLY_TOKEN_TTL_MS: i64 = 50_000;
const MIN_REPLY_TOKEN_TTL_MS: i64 = 50;
const MAX_REPLY_TOKEN_TTL_MS: i64 = 60_000;

pub const STOCK_ADAPTER: StockAdapter = StockAdapter {
    platform: PLATFORM,
    schema: &[intake::TABLES, delivery::TABLES],
    configure,
    replace_credential,
};

pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

pub(crate) fn hex(bytes: &[u8]) -> String {
    let mut output = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        use std::fmt::Write;
        let _ = write!(output, "{byte:02x}");
    }
    output
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Settings {
    pub bot_id: String,
    #[serde(default)]
    pub api_origin: Option<String>,
    #[serde(default)]
    pub receiver_bind: Option<String>,
    #[serde(default)]
    pub receiver_path: Option<String>,
    #[serde(default)]
    pub public_origin: Option<String>,
    #[serde(default)]
    pub access: AccessPolicy,
    #[serde(default)]
    pub push_fallback: bool,
    #[serde(default)]
    pub reply_token_ttl_ms: Option<i64>,
}

impl Settings {
    fn api_origin(&self) -> anyhow::Result<Url> {
        let Some(origin) = &self.api_origin else {
            return Ok(Url::parse("https://api.line.me/").expect("fixed LINE API origin"));
        };
        let url = Url::parse(origin).map_err(|_| anyhow::anyhow!("Invalid LINE API origin"))?;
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
            "LINE API fixture origin must be a loopback HTTP listener"
        );
        Ok(url)
    }

    fn receiver_bind(&self) -> anyhow::Result<SocketAddr> {
        let value = self
            .receiver_bind
            .as_deref()
            .unwrap_or(DEFAULT_RECEIVER_BIND);
        value
            .parse()
            .map_err(|_| anyhow::anyhow!("Invalid LINE receiver bind address"))
    }

    fn receiver_path(&self) -> anyhow::Result<String> {
        let value = self
            .receiver_path
            .as_deref()
            .unwrap_or(DEFAULT_RECEIVER_PATH);
        anyhow::ensure!(
            value.starts_with('/')
                && value.len() <= 256
                && !value
                    .chars()
                    .any(|ch| ch.is_control() || ch.is_whitespace() || matches!(ch, '?' | '#')),
            "LINE receiver path must be an absolute path without whitespace or query"
        );
        Ok(value.to_owned())
    }

    fn public_origin(&self) -> anyhow::Result<Option<Url>> {
        let Some(origin) = &self.public_origin else {
            return Ok(None);
        };
        let url = Url::parse(origin).map_err(|_| anyhow::anyhow!("Invalid LINE public origin"))?;
        anyhow::ensure!(
            url.scheme() == "https"
                && url.path() == "/"
                && url.query().is_none()
                && url.fragment().is_none()
                && url.username().is_empty()
                && url.password().is_none(),
            "LINE public origin must be an HTTPS origin without credentials or query"
        );
        Ok(Some(url))
    }

    fn reply_token_ttl_ms(&self) -> i64 {
        self.reply_token_ttl_ms
            .unwrap_or(DEFAULT_REPLY_TOKEN_TTL_MS)
            .clamp(MIN_REPLY_TOKEN_TTL_MS, MAX_REPLY_TOKEN_TTL_MS)
    }

    fn validate(&self) -> anyhow::Result<()> {
        anyhow::ensure!(
            !self.bot_id.trim().is_empty()
                && self.bot_id.len() <= 128
                && !self.bot_id.chars().any(char::is_control),
            "LINE bot ID is required"
        );
        self.api_origin()?;
        self.receiver_bind()?;
        self.receiver_path()?;
        self.public_origin()?;
        anyhow::ensure!(
            (MIN_REPLY_TOKEN_TTL_MS..=MAX_REPLY_TOKEN_TTL_MS).contains(&self.reply_token_ttl_ms()),
            "LINE reply token lifetime is outside the provider window"
        );
        Ok(())
    }

    fn receiver_address(&self, addr: SocketAddr, path: &str) -> String {
        match self.public_origin().ok().flatten() {
            Some(origin) => origin
                .join(path)
                .map(|url| url.to_string())
                .unwrap_or_else(|_| format!("http://{addr}{path}")),
            None => format!("http://{addr}{path}"),
        }
    }
}

fn configure(root: &Path, settings: Value) -> anyhow::Result<StockConfiguration> {
    let settings: Settings = serde_json::from_value(settings)?;
    settings.validate()?;
    let package_version = package_version(root)?;
    let policy = settings.access.clone();
    let document = serde_json::to_value(&settings)?;
    Ok(StockConfiguration {
        settings: document,
        policy,
        factory: Arc::new(Factory {
            settings,
            status: Arc::new(Mutex::new(json!({
                "package_version": package_version,
                "ready": false,
            }))),
            package_version,
        }),
    })
}

fn package_version(root: &Path) -> anyhow::Result<String> {
    let catalog = plugins::updates::catalog_for_review(root)
        .map_err(|_| anyhow::anyhow!("LINE catalog package catalog is unavailable"))?;
    let mut rows = catalog.into_iter().filter(|row| row.name == "line");
    let row = rows
        .next()
        .ok_or_else(|| anyhow::anyhow!("LINE catalog package is unavailable"))?;
    anyhow::ensure!(
        rows.next().is_none(),
        "Multiple LINE catalog entries are present"
    );
    anyhow::ensure!(
        row.category == "platform",
        "LINE catalog package is not a platform package"
    );
    let source = PluginSource::from_catalog(&row.entry)
        .map_err(|_| anyhow::anyhow!("LINE catalog package pin is invalid"))?;
    let installed = plugins::installed(root)
        .map_err(|_| anyhow::anyhow!("LINE package index is unavailable"))?;
    let mut matching = installed.into_iter().filter(|plugin| plugin.name == "line");
    let package = matching
        .next()
        .ok_or_else(|| anyhow::anyhow!("LINE catalog package is not installed in this profile"))?;
    anyhow::ensure!(
        matching.next().is_none(),
        "Multiple LINE installations are present"
    );
    anyhow::ensure!(
        package.provenance.as_ref().map(|proof| &proof.source) == Some(&source)
            && plugins::provenance_status(root, &package).state == ProvenanceState::Trusted,
        "LINE catalog package is not trusted"
    );
    anyhow::ensure!(
        package.enabled,
        "LINE catalog package is installed but disabled"
    );
    Ok(package.version)
}

fn replace_credential(previous: &Value, next: &Value) -> bool {
    ["bot_id", "api_origin"]
        .into_iter()
        .any(|key| previous.get(key) != next.get(key))
}

struct Factory {
    settings: Settings,
    status: Arc<Mutex<Value>>,
    package_version: String,
}

struct Connection {
    api: Api,
    settings: Settings,
    status: Arc<Mutex<Value>>,
}

struct Line(Arc<Connection>);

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
            let credential = Credential::parse(credential.secret())
                .map_err(|_| ConnectionFailure::Credentials)?;
            let origin = self
                .settings
                .api_origin()
                .map_err(|_| ConnectionFailure::Configuration)?;
            let api = Api::new(origin, credential);
            let bot = api.bot_info(&cancel).await.map_err(connection_failure)?;
            if bot.user_id != self.settings.bot_id {
                *lock(&self.status) = json!({
                    "bot_id": self.settings.bot_id,
                    "package_version": self.package_version,
                    "verification": "wrong_bot",
                    "ready": false,
                });
                return Err(ConnectionFailure::Credentials);
            }
            *lock(&self.status) = json!({
                "bot_id": self.settings.bot_id,
                "display_name": bot.display_name,
                "package_version": self.package_version,
                "receiver": "starting",
                "ready": false,
            });
            Ok(VerifiedAdapter {
                account: self.settings.bot_id.clone(),
                adapter: Arc::new(Line(Arc::new(Connection {
                    api,
                    settings: self.settings.clone(),
                    status: self.status.clone(),
                }))),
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
        ApiError::Rejected | ApiError::ReplyTokenInvalid | ApiError::DuplicateRetryKey { .. } => {
            ConnectionFailure::Configuration
        }
    }
}

impl Adapter for Line {
    fn initial_transport_ready(&self) -> bool {
        false
    }

    fn verified_installation(&self) -> Option<VerifiedInstallation> {
        let origin = self
            .0
            .settings
            .api_origin()
            .ok()
            .filter(|url| url.scheme() == "https")
            .map(|url| url.origin().ascii_serialization());
        Some(VerifiedInstallation {
            installation: self.0.settings.bot_id.clone(),
            tenant: None,
            application: Some(self.0.settings.bot_id.clone()),
            receiver: Some(format!("line:{}", self.0.settings.bot_id)),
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

pub(crate) fn update_status(connection: &Connection, update: impl FnOnce(&mut Value)) {
    let mut status = lock(&connection.status);
    if !status.is_object() {
        *status = json!({});
    }
    update(&mut status);
}
