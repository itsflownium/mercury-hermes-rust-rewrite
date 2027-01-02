//! Optional Matrix adapter for the native profile gateway.
mod api;
mod crypto;
mod delivery;
mod intake;
mod state;
mod sync;

#[cfg(test)]
mod tests;

use api::{Api, ApiError};
use mercury_gateway_core::messaging::{
    AccessPolicy, Adapter, AdapterFactory, AdapterFuture, CONTRACT_VERSION, Capabilities,
    ConnectionFailure, DeliveryIntent, DeliveryPart, DeliveryResult, Descriptor,
    EffectCapabilities, EnrollmentCredential, Ingress, PreparationFailure, PromptText, Room,
    SendAttempt, StockAdapter, StockConfiguration, VerifiedAdapter, VerifiedInstallation,
};
use mercury_matrix_protocol::{
    crypto::{KEY_LEN, hex, sha256},
    events,
    ids::{valid_device_id, valid_event_id, valid_room_id, valid_user_id},
};
use reqwest::Url;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    net::IpAddr,
    path::Path,
    sync::{Arc, Mutex, MutexGuard},
};
use tokio_util::sync::CancellationToken;

const PLATFORM: &str = "matrix";
pub(crate) const MAX_TEXT_BYTES: usize = 15_000;
const PROMPT_TEXT: PromptText = PromptText {
    limit: MAX_TEXT_BYTES,
    escaped: false,
};
pub(crate) const MAX_MEDIA_BYTES: usize = 100 * 1024 * 1024;
const DEFAULT_SYNC_TIMEOUT_MS: u64 = 1_000;
const DEFAULT_BACKFILL_LIMIT: usize = 50;
pub(crate) const MAX_PARTS: usize = 128;

pub const STOCK_ADAPTER: StockAdapter = StockAdapter {
    platform: PLATFORM,
    schema: &[state::TABLES],
    configure,
    replace_credential,
};

pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EncryptionMode {
    #[default]
    Off,
    Optional,
    Required,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TrustPolicy {
    #[default]
    Verified,
    Any,
}

fn default_join_invites() -> bool {
    true
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Settings {
    pub homeserver: String,
    pub user_id: String,
    pub device_id: String,
    #[serde(default)]
    pub encryption: EncryptionMode,
    #[serde(default)]
    pub device_fingerprint: Option<String>,
    #[serde(default)]
    pub trust_policy: TrustPolicy,
    #[serde(default)]
    pub access: AccessPolicy,
    #[serde(default)]
    pub home: Option<Room>,
    #[serde(default)]
    pub direct_rooms: BTreeSet<String>,
    #[serde(default)]
    pub auto_thread_direct: bool,
    #[serde(default)]
    pub auto_thread_rooms: BTreeSet<String>,
    #[serde(default)]
    pub thread_mention_required: bool,
    #[serde(default)]
    pub ignored_users: BTreeSet<String>,
    #[serde(default)]
    pub allow_notices: bool,
    #[serde(default)]
    pub max_media_bytes: Option<usize>,
    #[serde(default)]
    pub sync_timeout_ms: Option<u64>,
    #[serde(default)]
    pub backfill_limit: Option<usize>,
    #[serde(default = "default_join_invites")]
    pub join_invites: bool,
    #[serde(default)]
    pub two_member_dm: bool,
}

impl Settings {
    pub(crate) fn homeserver_url(&self) -> anyhow::Result<Url> {
        let url = Url::parse(&self.homeserver)
            .map_err(|_| anyhow::anyhow!("Invalid Matrix homeserver URL"))?;
        let host = url.host_str().unwrap_or_default();
        let loopback = host == "localhost"
            || host
                .trim_matches(['[', ']'])
                .parse::<IpAddr>()
                .is_ok_and(|ip| ip.is_loopback());
        let base_valid = url.path() == "/"
            && url.query().is_none()
            && url.fragment().is_none()
            && url.username().is_empty()
            && url.password().is_none();
        match url.scheme() {
            "https" if base_valid && !host.is_empty() => Ok(url),
            "http" if base_valid && loopback && url.port().is_some() => Ok(url),
            _ => anyhow::bail!(
                "Matrix homeserver must be an HTTPS origin, or an explicit loopback HTTP fixture with a port"
            ),
        }
    }

    pub(crate) fn homeserver_scope(&self) -> String {
        self.homeserver_url()
            .map(|url| url.origin().ascii_serialization())
            .unwrap_or_else(|_| self.homeserver.clone())
    }

    pub(crate) fn max_media_bytes(&self) -> usize {
        self.max_media_bytes.unwrap_or(MAX_MEDIA_BYTES)
    }

    pub(crate) fn sync_timeout_ms(&self) -> u64 {
        self.sync_timeout_ms
            .unwrap_or(DEFAULT_SYNC_TIMEOUT_MS)
            .min(30_000)
    }

    pub(crate) fn backfill_limit(&self) -> usize {
        self.backfill_limit
            .unwrap_or(DEFAULT_BACKFILL_LIMIT)
            .clamp(1, 200)
    }

    pub(crate) fn direct_room(&self, room_id: &str) -> bool {
        self.direct_rooms.contains(room_id)
    }

    pub(crate) fn auto_thread(
        &self,
        room_id: &str,
        kind: mercury_gateway_core::messaging::RoomKind,
    ) -> bool {
        match kind {
            mercury_gateway_core::messaging::RoomKind::Direct => self.auto_thread_direct,
            mercury_gateway_core::messaging::RoomKind::Group => {
                self.auto_thread_rooms.contains(room_id)
            }
        }
    }

    pub(crate) fn validate(&self) -> anyhow::Result<()> {
        self.homeserver_url()?;
        anyhow::ensure!(
            self.homeserver.len() <= 256,
            "Matrix homeserver URL is too long"
        );
        anyhow::ensure!(
            valid_user_id(&self.user_id),
            "Matrix user ID must be a full @localpart:server MXID"
        );
        anyhow::ensure!(
            valid_device_id(&self.device_id),
            "Matrix device ID is required"
        );
        if let Some(fingerprint) = &self.device_fingerprint {
            anyhow::ensure!(
                fingerprint.len() == 64 && fingerprint.chars().all(|ch| ch.is_ascii_hexdigit()),
                "Matrix device fingerprint must be a 64-character SHA-256 hex value"
            );
        }
        for room in self
            .direct_rooms
            .iter()
            .chain(self.auto_thread_rooms.iter())
        {
            anyhow::ensure!(valid_room_id(room), "Invalid Matrix room ID");
        }
        for user in &self.ignored_users {
            anyhow::ensure!(valid_user_id(user), "Invalid ignored Matrix user ID");
        }
        if let Some(home) = &self.home {
            anyhow::ensure!(valid_room_id(&home.chat), "Invalid Matrix home room ID");
            anyhow::ensure!(
                home.thread.as_deref().is_none_or(valid_event_id),
                "Invalid Matrix home thread event ID"
            );
        }
        if let Some(limit) = self.max_media_bytes {
            anyhow::ensure!(
                (1..=MAX_MEDIA_BYTES).contains(&limit),
                "Matrix media limit must be between 1 byte and 100 MiB"
            );
        }
        if let Some(timeout) = self.sync_timeout_ms {
            anyhow::ensure!(
                timeout <= 30_000,
                "Matrix sync timeout must be at most 30 seconds"
            );
        }
        if let Some(limit) = self.backfill_limit {
            anyhow::ensure!(
                (1..=200).contains(&limit),
                "Matrix backfill limit must be 1 to 200"
            );
        }
        Ok(())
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
            status: Arc::new(Mutex::new(Value::Null)),
            package_version,
        }),
    })
}

fn package_version(root: &Path) -> anyhow::Result<String> {
    mercury_gateway_core::stock_plugins::verified_platform_version(root, PLATFORM)?
        .ok_or_else(|| anyhow::anyhow!("matrix catalog package is unavailable"))
}

fn replace_credential(previous: &Value, next: &Value) -> bool {
    ["homeserver", "user_id", "device_id"]
        .into_iter()
        .any(|key| previous.get(key) != next.get(key))
}

struct Factory {
    settings: Settings,
    status: Arc<Mutex<Value>>,
    package_version: String,
}

pub(crate) struct Connection {
    pub(crate) api: Api,
    pub(crate) settings: Settings,
    pub(crate) status: Arc<Mutex<Value>>,
    pub(crate) package_version: String,
    pub(crate) homeserver: Url,
    pub(crate) connection_key: [u8; KEY_LEN],
    pub(crate) crypto_ready: bool,
    pub(crate) device_fingerprint: Option<String>,
    pub(crate) device_curve25519: Option<String>,
}

struct Matrix(Arc<Connection>);

fn crypto_backend_supported(scope: &str) -> bool {
    #[cfg(test)]
    {
        !crate::tests::crypto_unsupported(scope)
    }
    #[cfg(not(test))]
    {
        let _ = scope;
        false
    }
}

fn base_status(settings: &Settings, package_version: &str) -> Value {
    json!({
        "homeserver": settings.homeserver_scope(),
        "user_id": settings.user_id,
        "device_id": settings.device_id,
        "package_version": package_version,
        "ready": false,
        "crypto": {
            "mode": settings.encryption,
            "backend": "unavailable",
            "ready": false,
            "device_verified": false,
            "fingerprint": null,
            "recovery": "none",
        },
        "sync": {
            "continuity": "connecting",
            "gap": false,
            "pending": 0,
            "staged_batches": 0,
        },
        "send_ready": false,
        "last_refusal": null,
    })
}

pub(crate) fn set_status(connection: &Connection, update: impl FnOnce(&mut Value)) {
    let mut status = lock(&connection.status);
    if !status.is_object() {
        *status = base_status(&connection.settings, &connection.package_version);
    }
    update(&mut status);
}

pub(crate) fn set_ready(connection: &Connection, ingress: &Ingress, ready: bool) {
    let _ = ingress.report_transport_ready(ready);
    set_status(connection, |status| {
        status["ready"] = json!(ready);
        status["send_ready"] = json!(ready);
        if let Some(sync) = status.get_mut("sync").and_then(Value::as_object_mut) {
            sync.insert(
                "continuity".into(),
                json!(if ready { "ready" } else { "backoff" }),
            );
        }
    });
}

pub(crate) fn set_refusal(connection: &Connection, reason: Option<&str>) {
    set_status(connection, |status| {
        status["last_refusal"] = reason.map_or(Value::Null, |value| json!(value));
    });
}

impl AdapterFactory for Factory {
    fn descriptor(&self) -> Descriptor {
        Descriptor {
            platform: PLATFORM.into(),
            version: CONTRACT_VERSION,
            capabilities: Capabilities {
                text_intake: true,
                text_delivery: true,
                attachments: true,
                threads: true,
                interactive_prompts: false,
                progress: false,
                editing: false,
                wake: false,
                effects: EffectCapabilities {
                    prepare_resources: false,
                    durable_presentation: false,
                    submitted: false,
                    recipient_subsets: false,
                    retransmission: true,
                },
                prompt_text: PROMPT_TEXT,
            },
        }
    }

    fn verification_status(&self) -> Option<Value> {
        let status = lock(&self.status);
        Some(if status.is_object() {
            status.clone()
        } else {
            base_status(&self.settings, &self.package_version)
        })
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
            let homeserver = self
                .settings
                .homeserver_url()
                .map_err(|_| ConnectionFailure::Configuration)?;
            let api = Api::new(homeserver.clone(), credential.secret().to_owned());
            let versions = api.versions(&cancel).await.map_err(crypto::map_api_error)?;
            if !versions
                .iter()
                .any(|version| version.starts_with('v') || version.starts_with('r'))
            {
                update_factory_status(
                    &self.status,
                    &self.settings,
                    &self.package_version,
                    |status| {
                        status["last_refusal"] = json!("unsupported_server");
                    },
                );
                return Err(ConnectionFailure::Configuration);
            }
            let who = api.whoami(&cancel).await.map_err(crypto::map_api_error)?;
            if who.user_id != self.settings.user_id
                || who.device_id.as_deref() != Some(self.settings.device_id.as_str())
                || who.is_guest
            {
                update_factory_status(
                    &self.status,
                    &self.settings,
                    &self.package_version,
                    |status| {
                        status["last_refusal"] = json!("whoami_mismatch");
                        status["crypto"]["recovery"] = json!("reauthorization_required");
                    },
                );
                return Err(ConnectionFailure::Credentials);
            }
            let keys = match api
                .keys_query(std::slice::from_ref(&self.settings.user_id), &cancel)
                .await
            {
                Ok(response) => events::parse_device_keys(
                    &response,
                    &self.settings.user_id,
                    &self.settings.device_id,
                ),
                Err(ApiError::Cancelled) => return Err(ConnectionFailure::Stopped),
                Err(_) => None,
            };
            let fingerprint = keys.as_ref().map(crypto::fingerprint);
            let verified = keys.as_ref().is_some_and(|keys| keys.verified);
            let fingerprint_matches = match (&self.settings.device_fingerprint, &fingerprint) {
                (Some(expected), Some(actual)) => expected.eq_ignore_ascii_case(actual),
                (Some(_), None) => false,
                (None, _) => true,
            };
            let trust_ok = keys
                .as_ref()
                .is_some_and(|keys| match self.settings.trust_policy {
                    TrustPolicy::Verified => keys.verified,
                    TrustPolicy::Any => true,
                });
            let scope = self.settings.homeserver_scope();
            let backend_supported = crypto_backend_supported(&scope);
            let crypto_ready = backend_supported
                && self.settings.encryption != EncryptionMode::Off
                && keys.is_some()
                && trust_ok
                && fingerprint_matches;
            if self.settings.encryption == EncryptionMode::Required && !crypto_ready {
                let reason = if !backend_supported {
                    "encryption_unavailable"
                } else if !fingerprint_matches {
                    "device_fingerprint_mismatch"
                } else if keys.is_none() {
                    "device_keys_unavailable"
                } else {
                    "device_unverified"
                };
                update_factory_status(
                    &self.status,
                    &self.settings,
                    &self.package_version,
                    |status| {
                        status["last_refusal"] = json!(reason);
                        status["crypto"]["backend"] = json!(if backend_supported {
                            "fixture"
                        } else {
                            "unavailable"
                        });
                        status["crypto"]["ready"] = json!(false);
                        status["crypto"]["device_verified"] = json!(verified);
                        status["crypto"]["fingerprint"] = json!(fingerprint);
                        status["crypto"]["recovery"] = json!(if backend_supported {
                            "reauthorization_required"
                        } else {
                            "encryption_unavailable"
                        });
                    },
                );
                return Err(ConnectionFailure::Configuration);
            }
            let connection_key = crypto::connection_key(
                credential.secret(),
                &scope,
                &self.settings.user_id,
                &self.settings.device_id,
            );
            let device_curve25519 = keys.as_ref().map(|keys| keys.curve25519.clone());
            let connection = Connection {
                api,
                settings: self.settings.clone(),
                status: self.status.clone(),
                package_version: self.package_version.clone(),
                homeserver,
                connection_key,
                crypto_ready,
                device_fingerprint: fingerprint.clone(),
                device_curve25519,
            };
            *lock(&connection.status) = base_status(&self.settings, &self.package_version);
            set_status(&connection, |status| {
                status["crypto"]["backend"] = json!(if backend_supported {
                    "fixture"
                } else {
                    "unavailable"
                });
                status["crypto"]["ready"] = json!(crypto_ready);
                status["crypto"]["device_verified"] = json!(verified);
                status["crypto"]["fingerprint"] = json!(fingerprint);
                status["crypto"]["recovery"] = json!(if crypto_ready
                    || self.settings.encryption == EncryptionMode::Off
                {
                    "none"
                } else {
                    "crypto_unavailable"
                });
            });
            Ok(VerifiedAdapter {
                account: self.settings.user_id.clone(),
                adapter: Arc::new(Matrix(Arc::new(connection))),
            })
        })
    }
}

fn update_factory_status(
    status: &Arc<Mutex<Value>>,
    settings: &Settings,
    package_version: &str,
    update: impl FnOnce(&mut Value),
) {
    let mut status = lock(status);
    if !status.is_object() {
        *status = base_status(settings, package_version);
    }
    update(&mut status);
}

fn scope_hash(value: &str) -> String {
    let digest = sha256(value.as_bytes());
    hex(&digest[..16])
}

impl Adapter for Matrix {
    // The engine only reads this at adapter spawn to seed health; the first
    // sync result overwrites it within the same poll cycle, so the constant
    // is not observable through the messaging contract.
    #[cfg_attr(test, mutants::skip)]
    fn initial_transport_ready(&self) -> bool {
        false
    }

    fn verified_installation(&self) -> Option<VerifiedInstallation> {
        let homeserver = self.0.settings.homeserver_scope();
        let device = self.0.settings.device_id.clone();
        let user = self.0.settings.user_id.clone();
        let origin = (self.0.homeserver.scheme() == "https")
            .then(|| self.0.homeserver.origin().ascii_serialization());
        Some(VerifiedInstallation {
            installation: format!("matrix-{}", scope_hash(&format!("{homeserver}|{device}"))),
            tenant: Some(user.clone()),
            application: Some(user),
            receiver: Some(format!("matrix-{}", scope_hash(&homeserver))),
            origin,
            device: Some(device),
            local_client: None,
        })
    }

    fn listen(
        &self,
        ingress: Ingress,
        cancel: CancellationToken,
    ) -> AdapterFuture<'_, ConnectionFailure> {
        Box::pin(async move { sync::serve(self.0.clone(), ingress, cancel).await })
    }

    fn prepare(&self, intent: &DeliveryIntent) -> Result<Vec<DeliveryPart>, PreparationFailure> {
        delivery::prepare(&self.0, intent)
    }

    fn prepare_with_ingress(
        &self,
        intent: &DeliveryIntent,
        ingress: &Ingress,
    ) -> Result<Vec<DeliveryPart>, PreparationFailure> {
        match state::room(ingress, &intent.room.chat) {
            Ok(Some(room)) => {
                if room.encrypted && !self.0.crypto_ready {
                    set_refusal(&self.0, Some("crypto_unavailable"));
                    return Err(PreparationFailure::Rejected);
                }
            }
            Ok(None) => {
                set_refusal(&self.0, Some("room_state_missing"));
                return Err(PreparationFailure::Rejected);
            }
            Err(_) => {
                set_refusal(&self.0, Some("room_state_unavailable"));
                return Err(PreparationFailure::Rejected);
            }
        }
        delivery::prepare(&self.0, intent)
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

#[cfg(test)]
mod unit {
    use super::*;
    use mercury_gateway_core::messaging::{DeliveryBody, DeliveryIntent, Message};

    pub(crate) fn test_connection() -> Connection {
        let homeserver = Url::parse("http://127.0.0.1:8448/").unwrap();
        let settings: Settings = serde_json::from_value(serde_json::json!({
            "homeserver": "http://127.0.0.1:8448/",
            "user_id": "@bot:example.org",
            "device_id": "BOTDEV",
        }))
        .unwrap();
        Connection {
            api: Api::new(homeserver.clone(), "token".into()),
            settings,
            status: Arc::new(Mutex::new(serde_json::Value::Null)),
            package_version: "1.0.0".into(),
            homeserver,
            connection_key: [7; KEY_LEN],
            crypto_ready: true,
            device_fingerprint: None,
            device_curve25519: None,
        }
    }

    pub(crate) fn reply_intent(
        room: &str,
        thread: Option<&str>,
        anchor: Option<&str>,
    ) -> DeliveryIntent {
        DeliveryIntent {
            id: "delivery-1".into(),
            room: mercury_gateway_core::messaging::Room {
                kind: mercury_gateway_core::messaging::RoomKind::Group,
                chat: room.into(),
                thread: thread.map(str::to_owned),
            },
            reply_anchor: anchor.map(str::to_owned),
            edit_target: None,
            body: DeliveryBody::Reply(Message::text("hello")),
        }
    }

    #[test]
    fn media_and_text_limits_stay_at_their_documented_sizes() {
        assert_eq!(MAX_MEDIA_BYTES, 100 * 1024 * 1024);
        assert_eq!(MAX_TEXT_BYTES, 15_000);
    }

    #[test]
    fn auto_thread_defaults_off_and_prepare_reports_parts() {
        let settings: Settings = serde_json::from_value(serde_json::json!({
            "homeserver": "http://127.0.0.1:8448/",
            "user_id": "@bot:example.org",
            "device_id": "BOTDEV",
        }))
        .unwrap();
        assert!(!settings.auto_thread(
            "!room:example.org",
            mercury_gateway_core::messaging::RoomKind::Direct
        ));
        assert!(!settings.auto_thread(
            "!room:example.org",
            mercury_gateway_core::messaging::RoomKind::Group
        ));

        let adapter = Matrix(Arc::new(test_connection()));
        assert!(!adapter.initial_transport_ready());
        let parts = adapter
            .prepare(&reply_intent("!room:example.org", None, None))
            .unwrap();
        assert_eq!(parts.len(), 1);
    }

    #[test]
    fn factory_status_update_seeds_the_base_document() {
        let status = Arc::new(Mutex::new(serde_json::Value::Null));
        let settings: Settings = serde_json::from_value(serde_json::json!({
            "homeserver": "http://127.0.0.1:8448/",
            "user_id": "@bot:example.org",
            "device_id": "BOTDEV",
        }))
        .unwrap();
        update_factory_status(&status, &settings, "9.9.9", |status| {
            status["last_refusal"] = serde_json::json!("unsupported_server");
        });
        let status = status.lock().unwrap().clone();
        assert_eq!(status["ready"], false);
        assert_eq!(status["last_refusal"], "unsupported_server");
        assert_eq!(status["package_version"], "9.9.9");
    }
}
