//! Optional Buzz adapter for the native profile gateway.
mod cli;
mod delivery;
mod media;
mod nostr;
mod transport;

#[cfg(test)]
mod tests;

use cli::Cli;
use mercury_gateway_core::messaging::{
    AccessPolicy, Adapter, AdapterFactory, AdapterFuture, CONTRACT_VERSION, Capabilities,
    ConnectionFailure, DeliveryIntent, DeliveryPart, DeliveryResult, Descriptor,
    EnrollmentCredential, Ingress, PreparationFailure, PromptText, Room, SendAttempt, StockAdapter,
    StockConfiguration, VerifiedAdapter, VerifiedInstallation,
};
use mercury_library::MessagingPackageStatus;
use nostr::Signer;
use reqwest::Url;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    net::IpAddr,
    path::Path,
    sync::{Arc, Mutex, MutexGuard},
    time::Duration,
};
use tokio_util::sync::CancellationToken;

const PLATFORM: &str = "buzz";
const MAX_TEXT: usize = 4_000;
const PROMPT_TEXT: PromptText = PromptText {
    limit: MAX_TEXT,
    escaped: false,
};
const DEFAULT_CLI: &str = "buzz";

pub const STOCK_ADAPTER: StockAdapter = StockAdapter {
    platform: PLATFORM,
    schema: &[transport::TABLE],
    configure,
    replace_credential,
};

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn default_true() -> bool {
    true
}

fn default_poll_interval_ms() -> u64 {
    4_000
}

fn default_fetch_limit() -> usize {
    50
}

fn default_cli_timeout_ms() -> u64 {
    30_000
}

fn default_watchdog_ms() -> u64 {
    300_000
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum TransportMode {
    #[default]
    Auto,
    Websocket,
    Poll,
}

impl TransportMode {
    fn label(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Websocket => "websocket",
            Self::Poll => "poll",
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Settings {
    pub relay_url: String,
    pub pubkey: String,
    #[serde(default)]
    pub cli_path: Option<String>,
    #[serde(default)]
    pub channels: Vec<String>,
    #[serde(default)]
    pub transport: TransportMode,
    #[serde(default = "default_poll_interval_ms")]
    pub poll_interval_ms: u64,
    #[serde(default = "default_fetch_limit")]
    pub fetch_limit: usize,
    #[serde(default = "default_cli_timeout_ms")]
    pub cli_timeout_ms: u64,
    #[serde(default = "default_watchdog_ms")]
    pub watchdog_ms: u64,
    #[serde(default)]
    pub attachment_hosts: Vec<String>,
    #[serde(default = "default_true")]
    pub require_mention: bool,
    #[serde(default = "default_true")]
    pub reply_in_thread: bool,
    #[serde(default)]
    pub auth_tag: Option<Vec<String>>,
    #[serde(default)]
    pub access: AccessPolicy,
    #[serde(default)]
    pub home: Option<Room>,
}

#[derive(Clone, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub(crate) struct Origin {
    pub scheme: String,
    pub host: String,
    pub port: u16,
}

impl Origin {
    fn new(url: &Url) -> Option<Self> {
        let host = url
            .host_str()?
            .trim_matches(['[', ']'])
            .to_ascii_lowercase();
        if host.is_empty() {
            return None;
        }
        let port = url.port_or_known_default()?;
        Some(Self {
            scheme: url.scheme().to_owned(),
            host,
            port,
        })
    }

    pub(crate) fn loopback(&self) -> bool {
        self.host == "localhost" || self.host.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback())
    }

    fn authority(&self) -> String {
        if self.host.contains(':') {
            format!("[{}]:{}", self.host, self.port)
        } else {
            format!("{}:{}", self.host, self.port)
        }
    }
}

impl Settings {
    pub(crate) fn relay_url(&self) -> anyhow::Result<Url> {
        let url = Url::parse(self.relay_url.trim())
            .map_err(|_| anyhow::anyhow!("Invalid Buzz relay URL"))?;
        let host = url.host_str().unwrap_or_default();
        let loopback = host == "localhost"
            || host
                .trim_matches(['[', ']'])
                .parse::<IpAddr>()
                .is_ok_and(|ip| ip.is_loopback());
        anyhow::ensure!(
            matches!(url.scheme(), "https" | "http")
                && !host.is_empty()
                && url.username().is_empty()
                && url.password().is_none()
                && url.query().is_none()
                && url.fragment().is_none()
                && (url.path() == "/" || url.path().is_empty()),
            "Buzz relay URL must be an HTTPS origin without credentials, query or path"
        );
        anyhow::ensure!(
            url.scheme() == "https" || (loopback && url.port().is_some()),
            "Buzz fixture relay URL must be a loopback HTTP listener with an explicit port"
        );
        Ok(url)
    }

    pub(crate) fn relay_origin(&self) -> anyhow::Result<Origin> {
        let url = self.relay_url()?;
        Origin::new(&url).ok_or_else(|| anyhow::anyhow!("Invalid Buzz relay URL"))
    }

    pub(crate) fn websocket_url(&self) -> anyhow::Result<String> {
        let mut url = self.relay_url()?;
        let scheme = if url.scheme() == "https" { "wss" } else { "ws" };
        url.set_scheme(scheme)
            .map_err(|_| anyhow::anyhow!("Invalid Buzz WebSocket URL"))?;
        Ok(url.as_str().trim_end_matches('/').to_owned())
    }

    pub(crate) fn attachment_origins(&self) -> anyhow::Result<BTreeSet<Origin>> {
        let relay = self.relay_origin()?;
        let mut origins = BTreeSet::from([relay.clone()]);
        let loopback_fixture = relay.scheme == "http" && relay.loopback();
        for raw in &self.attachment_hosts {
            let raw = raw.trim();
            anyhow::ensure!(!raw.is_empty(), "Invalid Buzz attachment host");
            let candidate = if raw.contains("://") {
                raw.to_owned()
            } else {
                format!("https://{raw}")
            };
            let url = Url::parse(&candidate)
                .map_err(|_| anyhow::anyhow!("Invalid Buzz attachment host"))?;
            let host = url.host_str().unwrap_or_default();
            let loopback = host == "localhost"
                || host
                    .trim_matches(['[', ']'])
                    .parse::<IpAddr>()
                    .is_ok_and(|ip| ip.is_loopback());
            anyhow::ensure!(
                !host.is_empty()
                    && url.username().is_empty()
                    && url.password().is_none()
                    && url.query().is_none()
                    && url.fragment().is_none()
                    && (url.path() == "/" || url.path().is_empty())
                    && (url.scheme() == "https"
                        || (loopback_fixture
                            && url.scheme() == "http"
                            && loopback
                            && url.port().is_some())),
                "Buzz attachment hosts must be exact HTTPS origins"
            );
            let origin =
                Origin::new(&url).ok_or_else(|| anyhow::anyhow!("Invalid Buzz attachment host"))?;
            origins.insert(origin);
        }
        Ok(origins)
    }

    fn validate(&mut self) -> anyhow::Result<()> {
        self.relay_url()?;
        self.pubkey =
            nostr::normalize_pubkey(&self.pubkey).map_err(|error| anyhow::anyhow!(error))?;
        if let Some(path) = &self.cli_path {
            anyhow::ensure!(
                !path.trim().is_empty()
                    && path.len() <= 4096
                    && !path.chars().any(char::is_control),
                "Invalid Buzz CLI path"
            );
        }
        anyhow::ensure!(
            self.channels.len() <= 128
                && self.channels.iter().all(|channel| {
                    !channel.trim().is_empty()
                        && channel.len() <= 512
                        && !channel.chars().any(char::is_control)
                        && !channel.starts_with('-')
                }),
            "Invalid Buzz watched channel"
        );
        anyhow::ensure!(
            (50..=300_000).contains(&self.poll_interval_ms),
            "Buzz poll interval must be between 50 and 300000 ms"
        );
        anyhow::ensure!(
            (1..=200).contains(&self.fetch_limit),
            "Buzz fetch limit must be between 1 and 200"
        );
        anyhow::ensure!(
            (100..=120_000).contains(&self.cli_timeout_ms),
            "Buzz CLI timeout must be between 100 and 120000 ms"
        );
        anyhow::ensure!(
            (100..=3_600_000).contains(&self.watchdog_ms),
            "Buzz watchdog must be between 100 and 3600000 ms"
        );
        self.attachment_origins()?;
        if let Some(tag) = &self.auth_tag {
            anyhow::ensure!(
                tag.len() == 4
                    && tag.first().is_some_and(|value| value == "auth")
                    && tag.iter().all(|value| !value.is_empty()
                        && value.len() <= 4096
                        && !value.chars().any(char::is_control)),
                "Buzz auth tag must be a four-string NIP-OA auth tag"
            );
        }
        if let Some(home) = &self.home {
            anyhow::ensure!(
                !home.chat.trim().is_empty()
                    && home.chat.len() <= 512
                    && !home.chat.chars().any(char::is_control),
                "Invalid Buzz home conversation"
            );
        }
        Ok(())
    }

    pub(crate) fn cli_path(&self) -> String {
        self.cli_path
            .clone()
            .unwrap_or_else(|| DEFAULT_CLI.to_owned())
    }

    pub(crate) fn auth_tag_json(&self) -> Option<String> {
        self.auth_tag
            .as_ref()
            .and_then(|tag| serde_json::to_string(tag).ok())
    }
}

fn configure(root: &Path, settings: Value) -> anyhow::Result<StockConfiguration> {
    let mut settings: Settings = serde_json::from_value(settings)?;
    settings.validate()?;
    let package_version = package_version(root)?;
    let policy = settings.access.clone();
    let document = serde_json::to_value(&settings)?;
    Ok(StockConfiguration {
        settings: document,
        policy,
        factory: Arc::new(Factory {
            settings,
            status: Arc::new(Mutex::new(Value::Null)),
            package_version,
        }),
    })
}

fn package_version(root: &Path) -> anyhow::Result<String> {
    let (status, version) = MessagingPackageStatus::inspect_with_version(root, "buzz")
        .ok_or_else(|| anyhow::anyhow!("Unsupported Buzz catalog package"))?;
    match status {
        MessagingPackageStatus::Enabled => {}
        MessagingPackageStatus::Missing => {
            anyhow::bail!("Buzz catalog package is not installed in this profile")
        }
        MessagingPackageStatus::Disabled => {
            anyhow::bail!("Buzz catalog package is installed but disabled")
        }
        other => anyhow::bail!("Buzz catalog package is unavailable ({other:?})"),
    }
    version.ok_or_else(|| anyhow::anyhow!("Buzz catalog package version is unavailable"))
}

fn replace_credential(previous: &Value, next: &Value) -> bool {
    ["relay_url", "pubkey", "auth_tag", "cli_path"]
        .into_iter()
        .any(|key| previous.get(key) != next.get(key))
}

struct Factory {
    settings: Settings,
    status: Arc<Mutex<Value>>,
    package_version: String,
}

struct Connection {
    cli: Cli,
    signer: Signer,
    settings: Settings,
    status: Arc<Mutex<Value>>,
    pubkey: String,
    display_name: String,
    membership: Mutex<Membership>,
}

#[derive(Default)]
pub(crate) struct Membership {
    pub channels: BTreeSet<String>,
    pub dms: BTreeSet<String>,
    pub revoked: BTreeSet<String>,
    pub membership_since: i64,
}

struct Buzz(Arc<Connection>);

impl AdapterFactory for Factory {
    fn descriptor(&self) -> Descriptor {
        Descriptor {
            platform: PLATFORM.into(),
            version: CONTRACT_VERSION,
            capabilities: Capabilities {
                attachments: true,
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
            let signer = Signer::from_secret(credential.secret())
                .map_err(|_| ConnectionFailure::Credentials)?;
            if signer.public_key() != self.settings.pubkey {
                return Err(ConnectionFailure::Credentials);
            }
            let cli = Cli::new(
                self.settings.cli_path(),
                self.settings.relay_url.clone(),
                credential.secret().to_owned(),
                self.settings.auth_tag_json(),
                Duration::from_millis(self.settings.cli_timeout_ms),
            );
            let profiles = cli
                .users_get(Some(&self.settings.pubkey), &cancel)
                .await
                .map_err(connection_failure)?;
            let profile = profiles
                .into_iter()
                .find(|profile| profile.pubkey == self.settings.pubkey)
                .ok_or(ConnectionFailure::Credentials)?;
            cli.channels_list(&cancel)
                .await
                .map_err(connection_failure)?;
            *lock(&self.status) = json!({
                "relay_url": self.settings.relay_url,
                "pubkey": self.settings.pubkey,
                "display_name": profile.display_name,
                "package_version": self.package_version,
                "transport": self.settings.transport.label(),
                "ready": false,
            });
            let connection = Connection {
                cli,
                signer,
                settings: self.settings.clone(),
                status: self.status.clone(),
                pubkey: self.settings.pubkey.clone(),
                display_name: profile.display_name,
                membership: Mutex::new(Membership {
                    membership_since: transport::now_seconds(),
                    ..Membership::default()
                }),
            };
            Ok(VerifiedAdapter {
                account: self.settings.pubkey.clone(),
                adapter: Arc::new(Buzz(Arc::new(connection))),
            })
        })
    }
}

pub(crate) fn connection_failure(error: cli::CliError) -> ConnectionFailure {
    match error {
        cli::CliError::Cancelled => ConnectionFailure::Stopped,
        cli::CliError::Failed { .. } if error.restricted() => ConnectionFailure::Credentials,
        cli::CliError::Rejected(_) => ConnectionFailure::Credentials,
        cli::CliError::Timeout
        | cli::CliError::Unavailable
        | cli::CliError::OutputTooLarge
        | cli::CliError::InvalidReceipt
        | cli::CliError::Failed { .. } => ConnectionFailure::Retryable,
    }
}

impl Adapter for Buzz {
    fn initial_transport_ready(&self) -> bool {
        false
    }

    fn verified_installation(&self) -> Option<VerifiedInstallation> {
        let relay = self.0.settings.relay_origin().ok()?;
        let origin = (relay.scheme == "https").then(|| {
            let host = if relay.host.contains(':') {
                format!("[{}]", relay.host)
            } else {
                relay.host.clone()
            };
            if relay.port == 443 {
                format!("https://{host}")
            } else {
                format!("https://{host}:{}", relay.port)
            }
        });
        Some(VerifiedInstallation {
            installation: format!("buzz:{}:{}", relay.authority(), self.0.pubkey),
            tenant: Some(relay.authority()),
            application: Some(self.0.pubkey.clone()),
            receiver: None,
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
        Box::pin(async move { transport::serve(self.0.clone(), ingress, cancel).await })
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
