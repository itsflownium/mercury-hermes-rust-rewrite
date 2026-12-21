//! Settings › Gateways (settings/gateway-settings.tsx): connection mode
//! (Local · Remote · Hermes Cloud · SSH), the remote URL and session token,
//! SSH host details with ~/.ssh/config aliases, saved connections, tests and
//! diagnostics. Tests are real: the remote test calls the gateway's
//! `/api/status`, the SSH test runs `ssh` and checks the remote agent's version.
mod connection_cards;
use connection_cards::{cloud_agents, diagnostics_card, provider_card, saved_connections, segment};
#[cfg(test)]
use connection_cards::{
    diagnostic_snapshot, ordered_rows, row_connected, row_in_use, shows_gateway_search,
};
mod probes;
#[cfg(test)]
use probes::probe_script;
use probes::{provider_set_body, provider_status, test_remote, test_ssh};

use super::{
    Mercury, Message, credential_files,
    gateway_oauth::{self, Status},
    gateway_registry::{Gateway, MAX_LABEL, Registry},
    settings, ui,
};
use crate::appearance::text;
use crate::i18n::tr;
use iced::{
    Alignment, Color, Element, Fill, Length, Task,
    widget::{Space, button, column, container, pick_list, row, text_input},
};
use mercury_engine::secret;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum Mode {
    #[default]
    Local,
    Remote,
    Cloud,
    Ssh,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum HostChoice {
    Alias(String),
    Manual,
}
impl std::fmt::Display for HostChoice {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Alias(host) => host,
            Self::Manual => tr("Custom (enter manually)…"),
        })
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct Ssh {
    pub host: String,
    pub user: String,
    pub port: String,
    pub key: String,
    #[serde(alias = "hermes_path")]
    pub agent_path: String,
    pub profile: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct Config {
    /// The live selection. The rest of the app routes from these four fields, and
    /// `registry.active` names the saved gateway they mirror.
    pub mode: Mode,
    pub url: String,
    pub ssh: Ssh,
    pub tls_ca: String,
    /// Version one's saved connections. Read once by `State::load`, migrated
    /// into `registry`, and never written back.
    #[serde(rename = "saved", skip_serializing)]
    pub legacy: Vec<Gateway>,
    pub registry: Registry,
}

#[derive(Clone, Debug)]
pub(super) enum Action {
    ChooseHost(HostChoice),
    Mode(Mode),
    Url(String),
    Token(String),
    TlsCa(String),
    Host(String),
    User(String),
    Port(String),
    Key(String),
    AgentPath(String),
    RemoteProfile(String),
    Save,
    TestRemote,
    TestSsh,
    ConnectSsh,
    SshConnected(uuid::Uuid, Result<super::ssh_tunnel::Tunnel, String>),
    DisconnectSsh,
    Tested(u64, Result<String, String>),
    SaveAs(String),
    SaveNamed,
    UseSaved(String),
    ConnectSaved(String),
    DisconnectSaved(String),
    ConnectedSaved(PathBuf, String, String, Result<(), String>),
    RemoveSaved(String),
    TestSaved(String),
    RenameStart(String),
    RenameInput(String),
    RenameCommit,
    RenameCancel,
    Filter(String),
    OpenLogs,
    GatewaySignIn(String),
    GatewaySignedIn(
        uuid::Uuid,
        String,
        Result<gateway_oauth::PendingSignIn, String>,
    ),
    GatewaySignOut,
    GatewaySignedOut(PathBuf, String, Result<(), String>),
    CopyEnrollmentCode,
    HandoffUri(String),
    HandoffApprove,
    HandoffApproved(String, Result<(), String>),
    AskResetGatewaySignIns(bool),
    ResetUnreadableGatewaySignIns,
    CloudDiscover(Option<String>),
    CloudLoaded(u64, Result<mercury_engine::portal::CloudDiscovery, String>),
    CloudConnect(String),
    StockProfile(String),
    ProviderLoad,
    ProviderLoaded(u64, Result<serde_json::Value, String>),
    ProviderBaseUrl(String),
    ProviderModel(String),
    ProviderApiKey(String),
    ProviderSave,
    ProviderSaved(u64, Result<serde_json::Value, String>),
}

#[derive(Clone)]
pub(super) struct ProviderForm {
    base_url: String,
    model: String,
    api_key: String,
    kind: mercury_engine::ProviderKind,
    protocol: Option<String>,
    api_base_url: Option<String>,
    reasoning_field: Option<String>,
    reasoning_efforts: Vec<String>,
    zdr: bool,
    has_key: bool,
    source: String,
    loading: bool,
    saving: bool,
    result: Option<Result<String, String>>,
}

impl Default for ProviderForm {
    fn default() -> Self {
        Self {
            base_url: String::new(),
            model: String::new(),
            api_key: String::new(),
            kind: mercury_engine::ProviderKind::default(),
            protocol: None,
            api_base_url: None,
            reasoning_field: None,
            reasoning_efforts: Vec::new(),
            // Command Code's ZDR starts on for a new endpoint.
            zdr: true,
            has_key: false,
            source: String::new(),
            loading: false,
            saving: false,
            result: None,
        }
    }
}

#[derive(Default)]
pub(super) struct State {
    pub config: Config,
    /// The tab currently viewed/edited in Settings › Gateways. Browsing Remote,
    /// Hermes Cloud, or SSH updates this without changing the live `config.mode`
    /// until the user saves, connects, or switches back to Local.
    selected_mode: Mode,
    draft_url: String,
    draft_ssh: Ssh,
    manual_host: bool,
    draft_tls_ca: String,
    route_attempt: Option<(uuid::Uuid, PathBuf)>,
    token: String,
    has_token: bool,
    name: String,
    dirty: bool,
    /// The saved gateway whose label is being edited in place: (id, draft label).
    renaming: Option<(String, String)>,
    /// Narrows the saved-gateway list once it is long enough to need it.
    filter: String,
    testing: bool,
    revision: u64,
    result: Option<Result<String, String>>,
    aliases: Vec<String>,
    /// The live SSH tunnel; chats run through it while it is up.
    pub tunnel: Option<super::ssh_tunnel::Tunnel>,
    connecting: bool,
    signing_in: bool,
    confirm_reset: bool,
    pub(super) handoff_uri: String,
    pending_enrollment: Option<(String, String)>,
    cloud: Option<Result<mercury_engine::portal::CloudDiscovery, String>>,
    cloud_loading: bool,
    cloud_org: Option<String>,
    pub stock_profiles: Vec<super::remote::StockProfile>,
    stock_profile: Option<String>,
    provider: ProviderForm,
    provider_revision: u64,
}

fn path(root: &Path) -> PathBuf {
    root.join("connection.json")
}

/// `connection-display.ts` shows the filter only once the list is long enough
/// that scanning it by eye stops working.
const SEARCH_THRESHOLD: usize = 8;
fn token_path(root: &Path, base: &str) -> PathBuf {
    use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
    let digest = ring::digest::digest(
        &ring::digest::SHA256,
        base.trim().trim_end_matches('/').as_bytes(),
    );
    root.join("connection-tokens")
        .join(URL_SAFE_NO_PAD.encode(digest.as_ref()))
}

/// The pasted session token; empty when there is none.
pub(super) fn saved_token(root: &Path, base: &str) -> Result<String, String> {
    match std::fs::read_to_string(token_path(root, base)) {
        Ok(text) => secret::unseal(text.trim()).map_err(|e| format!("{e:#}")),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        Err(error) => Err(error.to_string()),
    }
}
fn save_token(root: &Path, base: &str, token: &str) -> Result<(), String> {
    let path = token_path(root, base);
    std::fs::create_dir_all(path.parent().unwrap()).map_err(|e| e.to_string())?;
    secret::prepare(root);
    let _lock = credential_files::lock(&path)?;
    let sealed = secret::seal(root, token).map_err(|e| format!("{e:#}"))?;
    credential_files::replace(&path, sealed.as_bytes())
}
#[cfg(test)]
pub(super) fn save_test_token(root: &Path, base: &str, token: &str) -> Result<(), String> {
    save_token(root, base, token)
}

fn delete_token(root: &Path, base: &str) -> Result<(), String> {
    let path = token_path(root, base);
    std::fs::create_dir_all(path.parent().unwrap()).map_err(|e| e.to_string())?;
    let _lock = credential_files::lock(&path)?;
    credential_files::remove(&path)
}

/// Whether two gateway URLs reach the same server: scheme, host and port equal,
/// only the path differs. Credentials are bound to a server, so they may follow a
/// retyped path but never another host.
fn same_authority(left: &str, right: &str) -> bool {
    match (
        reqwest::Url::parse(left.trim()),
        reqwest::Url::parse(right.trim()),
    ) {
        (Ok(left), Ok(right)) => {
            left.scheme() == right.scheme()
                && left.host_str() == right.host_str()
                && left.port_or_known_default() == right.port_or_known_default()
        }
        _ => false,
    }
}

/// Move a sealed token to the URL it now belongs to. A token already saved for
/// the new URL wins, and the one it replaced is retired rather than left behind.
fn move_token(root: &Path, from: &str, to: &str) -> Result<(), String> {
    let (from_path, to_path) = (token_path(root, from), token_path(root, to));
    if from_path == to_path {
        return Ok(());
    }
    std::fs::create_dir_all(to_path.parent().unwrap()).map_err(|e| e.to_string())?;
    let _lock = credential_files::lock(&to_path)?;
    let sealed = match std::fs::read(&from_path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error.to_string()),
    };
    if !to_path.exists() {
        credential_files::replace(&to_path, &sealed)?;
    }
    credential_files::remove(&from_path)?;
    Ok(())
}

/// Retire the credentials a retargeted saved row used to own. A gateway still
/// saved elsewhere keeps them; the same server keeps them under its new path.
fn move_credentials(
    root: &Path,
    registry: &Registry,
    except: Option<&str>,
    previous: &str,
    next: &str,
) -> Result<(), String> {
    let previous = previous.trim();
    if previous.is_empty() || previous == next.trim() {
        return Ok(());
    }
    if registry.sharing_target(previous, except).is_some() {
        return Ok(());
    }
    if same_authority(previous, next) {
        move_token(root, previous, next)
    } else {
        delete_token(root, previous)
    }
}

fn migrate_token(root: &Path) -> Result<(), String> {
    let path = root.join("connection-token");
    if std::fs::read_to_string(&path)
        .is_ok_and(|token| !token.trim().is_empty() && !secret::is_sealed(token.trim()))
    {
        secret::prepare(root);
    }
    let _lock = credential_files::lock(&path)?;
    let token = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error.to_string()),
    };
    let token = token.trim();
    if !token.is_empty() && !secret::is_sealed(token) {
        let sealed = secret::seal(root, token).map_err(|e| format!("{e:#}"))?;
        if secret::is_sealed(&sealed) {
            credential_files::replace(&path, sealed.as_bytes())?;
        }
    }
    Ok(())
}

impl State {
    /// Switch the agent a stock host's socket addresses. The caller rebuilds the route, which
    /// reconnects and lists that agent's own chats.
    pub fn select_agent(&mut self, profile: &str) {
        if self
            .stock_profiles
            .iter()
            .any(|candidate| candidate.name == profile)
        {
            self.stock_profile = Some(profile.to_owned());
        }
    }
    pub fn stock_profile(&self) -> &str {
        self.stock_profile.as_deref().unwrap_or("default")
    }

    pub fn load(root: &Path) -> Self {
        // Protect a token saved by a version that stored it as text.
        let _ = migrate_token(root);
        let mut config: Config = std::fs::read(path(root))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        // Version one kept the saved rows beside the live selection, with no
        // identity and no duplicate rule. Seed the registry from them once; from
        // then on the registry is the only saved list the file carries.
        let stored = std::mem::take(&mut config.legacy);
        if config.registry.gateways.is_empty() {
            config.registry.migrate(
                stored,
                config.mode,
                &config.url,
                &config.ssh,
                &config.tls_ca,
            );
        } else if let Some(entry) = config.registry.active().cloned() {
            // The active row is what the live selection mirrors; a file edited by
            // hand can disagree, and a row the person can see wins over a field
            // they cannot.
            config.mode = entry.mode;
            config.url = entry.url;
            config.ssh = entry.ssh;
            config.tls_ca = entry.tls_ca;
        } else {
            let _ = config
                .registry
                .focus(config.mode, &config.url, &config.ssh, &config.tls_ca);
        }
        // Bind the legacy single token only to the endpoint selected by that version.
        let legacy = root.join("connection-token");
        if !config.url.trim().is_empty() && legacy.is_file() {
            if let Ok(_lock) = credential_files::lock(&legacy) {
                let destination = token_path(root, &config.url);
                if !destination.exists()
                    && let Ok(bytes) = std::fs::read(&legacy)
                {
                    let _ = std::fs::create_dir_all(destination.parent().unwrap());
                    if credential_files::replace(&destination, &bytes).is_ok() {
                        let _ = credential_files::remove(&legacy);
                    }
                }
                if legacy.exists() && destination.exists() {
                    let _ = credential_files::remove(&legacy);
                }
                // Never reinterpret an unmigrated token as belonging to a later selection.
                if legacy.exists() {
                    let _ = std::fs::rename(&legacy, root.join("connection-token.unmigrated"));
                }
            }
        } else if legacy.is_file()
            && let Ok(_lock) = credential_files::lock(&legacy)
        {
            let _ = std::fs::rename(&legacy, root.join("connection-token.unmigrated"));
        }
        let has_token = token_path(root, &config.url).is_file();
        let selected_mode = config.mode;
        let draft_url = config.url.clone();
        let draft_ssh = config.ssh.clone();
        let draft_tls_ca = config.tls_ca.clone();
        Self {
            config,
            selected_mode,
            draft_url,
            draft_ssh,
            draft_tls_ca,
            has_token,
            aliases: ssh_aliases(),
            handoff_uri: std::env::args()
                .find(|a| a.starts_with("mercury://gateway-sign-in?"))
                .unwrap_or_default(),
            ..Default::default()
        }
    }
    fn host_choice(&self) -> Option<HostChoice> {
        let host = &self.draft_ssh.host;
        if self.manual_host {
            return Some(HostChoice::Manual);
        }
        if host.is_empty() {
            return None;
        }
        Some(if self.aliases.contains(host) {
            HostChoice::Alias(host.clone())
        } else {
            HostChoice::Manual
        })
    }
    fn choose_host(&mut self, choice: HostChoice) {
        self.manual_host = matches!(choice, HostChoice::Manual);
        self.draft_ssh.host = match choice {
            HostChoice::Alias(host) => host,
            HostChoice::Manual => String::new(),
        };
    }
    fn select_mode(&mut self, root: &Path, mode: Mode) {
        self.cancel_attempt();
        self.selected_mode = mode;
        self.result = None;
        if mode == Mode::Local {
            if self.config.mode != Mode::Local {
                // Local reaches this computer, so nothing remote is selected any
                // more; leaving the old URL behind would make the saved row and
                // the live selection disagree.
                let config = Config {
                    mode: Mode::Local,
                    url: String::new(),
                    ssh: Ssh::default(),
                    tls_ca: String::new(),
                    ..self.config.clone()
                };
                self.result = Some(
                    self.install_config(root, config)
                        .map(|_| tr("Using local gateway on this computer.").into()),
                );
            } else {
                self.dirty = false;
            }
        } else {
            self.dirty = self.dirty || mode != self.config.mode;
        }
    }
    fn save_selected(&mut self, root: &Path) -> Result<String, String> {
        if self.selected_mode == Mode::Remote && self.draft_url.trim().is_empty() {
            return Err(tr("Enter a remote URL before saving.").into());
        }
        let mut config = self.config.clone();
        config.mode = self.selected_mode;
        config.url = self.draft_url.clone();
        config.ssh = self.draft_ssh.clone();
        config.tls_ca = self.draft_tls_ca.clone();
        // Validate the edit and refuse a collision before anything is written: a
        // rejected save must not replace the token of the row it collided with.
        let (_, previous) =
            config
                .registry
                .follow(config.mode, &config.url, &config.ssh, &config.tls_ca)?;
        self.install_config(root, config)?;
        if !self.token.trim().is_empty() {
            save_token(root, &self.draft_url, self.token.trim())?;
            self.token.clear();
            self.has_token = true;
            self.clear_stock_profiles();
        }
        // Only now that the new selection is committed may the old target's
        // credentials be retired; a failed save leaves them where they were.
        let mut note = String::new();
        if let Some(previous) = previous {
            let except = self.config.registry.active.clone();
            if let Err(error) = move_credentials(
                root,
                &self.config.registry,
                except.as_deref(),
                &previous.url,
                &self.draft_url,
            ) {
                note = crate::tr_format!(
                    " Its previous sign-in could not be retired: {error}",
                    " 无法撤销此前的登录：{error}",
                    " 無法撤銷此前的登入：{error}"
                );
            }
        }
        self.dirty = false;
        Ok(crate::tr_format!(
            "Saved for the next restart.{note}",
            "已保存，将在下次重启时生效。{note}",
            "已儲存，將在下次重新啟動時生效。{note}"
        ))
    }
    fn adopt(&mut self, root: &Path, id: &str) -> Result<Gateway, String> {
        let mut config = self.config.clone();
        let entry = config.registry.activate(id)?;
        config.mode = entry.mode;
        config.url = entry.url.clone();
        config.ssh = entry.ssh.clone();
        config.tls_ca = entry.tls_ca.clone();
        self.install_config(root, config)?;
        self.selected_mode = entry.mode;
        self.draft_url = entry.url.clone();
        self.draft_ssh = entry.ssh.clone();
        self.manual_host = false;
        self.draft_tls_ca = entry.tls_ca.clone();
        self.token.clear();
        self.has_token = token_path(root, &entry.url).is_file();
        Ok(entry)
    }
    fn install_config(&mut self, root: &Path, mut config: Config) -> Result<(), String> {
        // A live selection that is not the active row's target is a switch: adopt
        // the row that already reaches it (or name it in a new row), so a gateway
        // can never be selected without appearing in the list.
        config
            .registry
            .focus(config.mode, &config.url, &config.ssh, &config.tls_ca)?;
        let config = credential_files::try_update_json::<Config>(&path(root), |stored| {
            if stored.registry.gateways.is_empty() || stored.registry == self.config.registry {
                // First migration or no concurrent edits.
                *stored = config;
            } else {
                stored
                    .registry
                    .apply_edits(&self.config.registry, &config.registry)?;
                let active = stored
                    .registry
                    .active()
                    .ok_or(tr("The selected gateway was removed in another window."))?;
                stored.mode = active.mode;
                stored.url = active.url.clone();
                stored.ssh = active.ssh.clone();
                stored.tls_ca = active.tls_ca.clone();
            }
            Ok(())
        })?;
        if (config.mode != Mode::Ssh || config.ssh != self.config.ssh)
            && let Some(tunnel) = self.tunnel.take()
        {
            std::thread::spawn(move || tunnel.close());
        }
        if (&config.mode, &config.url) != (&self.config.mode, &self.config.url) {
            self.clear_stock_profiles();
        }
        self.config = config;
        Ok(())
    }
    fn clear_stock_profiles(&mut self) {
        self.stock_profiles.clear();
        self.stock_profile = None;
    }
    fn start_attempt(&mut self, root: &Path) -> uuid::Uuid {
        self.cancel_attempt();
        let id = uuid::Uuid::new_v4();
        self.route_attempt = Some((id, root.to_owned()));
        id
    }
    fn current_attempt(&self, root: &Path, id: uuid::Uuid) -> bool {
        self.route_attempt
            .as_ref()
            .is_some_and(|(active, owner)| *active == id && owner == root)
    }

    /// Accept asynchronous results before touching pooled connections, Teams
    /// state or saved credentials. Two stores can use the same URL or SSH alias.
    pub(super) fn accept_reply(&self, root: Option<&Path>, mut action: Action) -> Option<Action> {
        match &mut action {
            Action::SshConnected(id, result) => {
                let wrong_target = result
                    .as_ref()
                    .is_ok_and(|tunnel| !tunnel.matches(&self.draft_ssh));
                if !root.is_some_and(|root| self.current_attempt(root, *id))
                    || !self.connecting
                    || wrong_target
                {
                    if let Action::SshConnected(_, Ok(tunnel)) = action {
                        std::thread::spawn(move || tunnel.close());
                    }
                    return None;
                }
            }
            Action::GatewaySignedIn(id, url, result) => {
                let root = root?;
                if !self.current_attempt(root, *id) || !self.signing_in || self.draft_url != *url {
                    return None;
                }
                if let Ok(exchange) = result
                    && let Err(error) = exchange.save(root, url)
                {
                    *result = Err(error);
                }
            }
            Action::GatewaySignedOut(owner, ..) | Action::ConnectedSaved(owner, ..)
                if Some(owner.as_path()) != root =>
            {
                return None;
            }
            _ => {}
        }
        Some(action)
    }

    pub(super) fn switches_gateway(&self, action: &Action) -> bool {
        matches!(
            action,
            Action::Save
                | Action::UseSaved(_)
                | Action::StockProfile(_)
                | Action::Mode(Mode::Local)
                | Action::GatewaySignedIn(_, _, Ok(_))
                | Action::ResetUnreadableGatewaySignIns
                | Action::SshConnected(_, Ok(_))
                | Action::DisconnectSsh
        ) || matches!(action, Action::GatewaySignedOut(_, url, Ok(()))
                if url.trim().trim_end_matches('/') == self.config.url.trim().trim_end_matches('/'))
    }

    fn cancel_attempt(&mut self) {
        self.route_attempt = None;
        self.signing_in = false;
        self.connecting = false;
    }
}

/// `Host` aliases from ~/.ssh/config, skipping wildcard patterns.
fn ssh_aliases() -> Vec<String> {
    let Some(home) = std::env::var_os("HOME") else {
        return vec![];
    };
    let Ok(text) = std::fs::read_to_string(Path::new(&home).join(".ssh/config")) else {
        return vec![];
    };
    let mut out: Vec<String> = text
        .lines()
        .filter_map(|line| {
            let line = line.trim();
            let rest = line
                .strip_prefix("Host ")
                .or_else(|| line.strip_prefix("Host\t"))?;
            Some(
                rest.split_whitespace()
                    .filter(|h| !h.contains(['*', '?', '!']))
                    .map(str::to_owned)
                    .collect::<Vec<_>>(),
            )
        })
        .flatten()
        .collect();
    out.sort();
    out.dedup();
    out
}

/// A browser sign-in link: the gateway the request belongs to, and the request itself.
struct Handoff {
    gateway: String,
    request: String,
}

impl Handoff {
    /// Whether the Remote URL field already names this gateway. Approval does not
    /// depend on it; only the connection this desktop opens does.
    fn is_for(&self, selected: &str) -> bool {
        self.gateway == selected.trim().trim_end_matches('/')
    }
}

const NOT_A_SIGN_IN_LINK: &str = "That is not a Mercury sign-in link. Copy the whole mercury://gateway-sign-in link from the browser.";

/// Reads the link the gateway's sign-in page hands out. Browsers and chat clients
/// re-serialize it, so an empty path ("/"), an empty fragment ("#") and surrounding
/// whitespace all describe the same request.
fn parse_handoff(uri: &str) -> Result<Handoff, String> {
    let url = reqwest::Url::parse(uri.trim()).map_err(|_| tr(NOT_A_SIGN_IN_LINK).to_owned())?;
    if !matches!(
        (url.scheme(), url.host_str(), url.path(), url.fragment()),
        (
            "mercury",
            Some("gateway-sign-in"),
            "" | "/",
            None | Some("")
        )
    ) {
        return Err(tr(NOT_A_SIGN_IN_LINK).into());
    }
    let (mut gateway, mut request) = (None, None);
    for (name, value) in url.query_pairs() {
        let slot = match name.as_ref() {
            "gateway" => &mut gateway,
            "request" => &mut request,
            _ => return Err(tr(NOT_A_SIGN_IN_LINK).into()),
        };
        if slot.replace(value.into_owned()).is_some() {
            return Err(tr(NOT_A_SIGN_IN_LINK).into());
        }
    }
    let gateway = gateway
        .ok_or(tr("The link names no gateway."))?
        .trim()
        .trim_end_matches('/')
        .to_owned();
    let request = request.ok_or(tr("The link carries no request."))?;
    // Approving spends this desktop's sign-in for that gateway, so the link may only
    // name an address such a sign-in could have been saved for.
    let address = reqwest::Url::parse(&gateway)
        .map_err(|_| tr("The link's gateway is not an address.").to_owned())?;
    if !matches!(
        (address.scheme(), address.host_str()),
        ("https", _) | ("http", Some("localhost" | "127.0.0.1" | "[::1]"))
    ) {
        return Err(tr("The link's gateway is not an HTTPS address.").into());
    }
    if request.len() < 8
        || !request
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    {
        return Err(tr("The link's request identifier is not valid.").into());
    }
    Ok(Handoff { gateway, request })
}

pub(super) fn update(app: &mut Mercury, action: Action) -> Task<Message> {
    let Some(root) = app.library.as_ref().map(|l| l.root().to_owned()) else {
        return Task::none();
    };
    if let Action::ConnectSaved(id) = &action {
        let Some(saved) = app.connections.config.registry.get(id).cloned() else {
            return Task::none();
        };
        match saved.mode {
            Mode::Remote => {
                let route = match super::remote::Route::remote(&root, &saved.url, &saved.tls_ca) {
                    Ok(route) => route,
                    Err(error) => {
                        app.connections.result = Some(Err(error));
                        return Task::none();
                    }
                };
                let binding = route.view_key().unwrap_or_default();
                let conn = app.pooled_gateway(root.clone(), route);
                let name = saved.label;
                return Task::perform(
                    async move {
                        conn.request(
                            "session.list",
                            serde_json::json!({"scope":"stored","limit":1}),
                        )
                        .await
                        .map(|_| ())
                    },
                    move |result| {
                        Message::Connection(Action::ConnectedSaved(
                            root.clone(),
                            name.clone(),
                            binding.clone(),
                            result,
                        ))
                    },
                );
            }
            Mode::Ssh => {
                // The tunnel is the connection here, so opening it also selects it.
                if let Err(error) = app.connections.adopt(&root, id) {
                    app.connections.result = Some(Err(error));
                    return Task::none();
                }
                return update(app, Action::ConnectSsh);
            }
            Mode::Cloud => {
                app.connections.result = Some(Err(tr(
                    "Hermes Cloud agents connect from the Cloud tab.",
                )
                .into()));
            }
            Mode::Local => {
                app.connections.result =
                    Some(Err(tr("This computer is already the local gateway.").into()));
            }
        }
        return Task::none();
    }
    if let Action::DisconnectSaved(id) = &action {
        if let Some(saved) = app.connections.config.registry.get(id).cloned() {
            match disconnect_action(
                &saved,
                app.connections.config.mode,
                &app.connections.config.ssh,
            ) {
                // The tunnel's URL is local, so the route sweep would report a
                // disconnect while leaving it running.
                Disconnect::Tunnel => return update(app, Action::DisconnectSsh),
                Disconnect::NotConnected => {
                    app.connections.result = Some(Err(crate::tr_format!(
                        "“{}” is not connected.",
                        "“{}”未连接。",
                        "「{}」未連線。",
                        saved.label
                    )))
                }
                Disconnect::Routes => {
                    let routes: Vec<_> = app
                        .gateway_pool
                        .keys()
                        .filter(|route| saved_route_matches(route, &saved.url))
                        .cloned()
                        .collect();
                    for route in routes {
                        if let Err(error) = app.disconnect_gateway(&route) {
                            app.connections.result = Some(Err(error));
                            return Task::none();
                        }
                    }
                    app.connections.result = Some(Ok(crate::tr_format!(
                        "Disconnected “{}”.",
                        "已断开与“{}”的连接。",
                        "已中斷與「{}」的連線。",
                        saved.label
                    )));
                }
            }
        }
        return Task::none();
    }
    if let Action::ConnectedSaved(_, _, binding, Err(error)) = &action
        && gateway_oauth::expired(error)
    {
        if let Some(route) = app
            .gateway_pool
            .keys()
            .find(|route| route.view_key().as_ref() == Some(binding))
            .cloned()
        {
            return app.gateway_policy(route, true);
        }
    }
    let provider_connection = matches!(&action, Action::ProviderLoad | Action::ProviderSave)
        .then(|| app.chat_connection());
    let state = &mut app.connections;
    let mut changed = true;
    let mut refresh_chat = false;
    let mut tls_origin: Option<String> = None;
    match action {
        Action::Mode(mode) => {
            changed = false;
            state.provider = ProviderForm::default();
            state.select_mode(&root, mode);
            if mode == Mode::Cloud
                && app.portal_connected
                && state.cloud.is_none()
                && !state.cloud_loading
            {
                let org = state.cloud_org.clone();
                return update(app, Action::CloudDiscover(org));
            }
        }
        Action::CloudDiscover(org) => {
            state.revision = state.revision.wrapping_add(1);
            state.cloud_loading = true;
            state.cloud_org = org.clone();
            let revision = state.revision;
            return Task::perform(
                async move {
                    mercury_engine::portal::cloud_agents(org.as_deref())
                        .await
                        .map_err(|e| format!("{e:#}"))
                },
                move |result| Message::Connection(Action::CloudLoaded(revision, result)),
            );
        }
        Action::CloudLoaded(revision, result) if revision == state.revision => {
            changed = false;
            state.cloud_loading = false;
            if let Ok(mercury_engine::portal::CloudDiscovery::Agents { org: Some(org), .. }) =
                &result
            {
                state.cloud_org = Some(org.clone());
            }
            state.cloud = Some(result);
        }
        Action::CloudLoaded(..) => changed = false,
        Action::StockProfile(profile) => {
            if state
                .stock_profiles
                .iter()
                .any(|candidate| candidate.name == profile)
            {
                state.cancel_attempt();
                state.stock_profile = Some(profile);
            }
            return Task::none();
        }
        Action::CloudConnect(url) | Action::GatewaySignIn(url) => {
            // An agent's gateway is a remote gateway: point Remote at it and sign in
            // with its native OAuth flow (one browser approval, then it is silent).
            let attempt = state.start_attempt(&root);
            state.selected_mode = Mode::Remote;
            state.draft_url = url.clone();
            state.signing_in = true;
            state.pending_enrollment = None;
            state.result = Some(Ok(tr("Approve the sign-in in your browser…").into()));
            return Task::perform(
                gateway_oauth::browser_sign_in(root, url.clone(), super::open_url),
                move |r| Message::Connection(Action::GatewaySignedIn(attempt, url.clone(), r)),
            );
        }
        Action::GatewaySignedIn(attempt, url, result) => {
            if !state.current_attempt(&root, attempt) {
                return Task::none();
            }
            state.cancel_attempt();
            changed = false;
            state.result = Some(match result {
                Ok(_) => delete_token(&root, &url).and_then(|()| {
                    state.token.clear();
                    state.has_token = false;
                    state.clear_stock_profiles();
                    state.save_selected(&root).map(|_| {
                        crate::tr_format!("Signed in to {url}.", "已登录 {url}。", "已登入 {url}。")
                    })
                }),
                Err(e) if e.starts_with("TEAM_REQUEST:") => {
                    state.pending_enrollment =
                        Some((url.clone(), e["TEAM_REQUEST:".len()..].to_owned()));
                    Err(tr("This account needs approval. Copy the enrollment code for a gateway administrator, then sign in again after approval.").into())
                }
                Err(e) if e == "NO_NATIVE" => {
                    state.dirty = true;
                    let _ = super::open_url(&url);
                    Err(tr("This gateway has no browser sign-in. Paste the session token from its dashboard, then Save.").into())
                }
                Err(e) => Err(e),
            });
        }
        Action::GatewaySignOut => {
            state.cancel_attempt();
            let url = state.draft_url.clone();
            let owner = root.clone();
            return Task::perform(
                {
                    let url = url.clone();
                    async move { gateway_oauth::sign_out(&root, &url).await }
                },
                move |r| {
                    Message::Connection(Action::GatewaySignedOut(owner.clone(), url.clone(), r))
                },
            );
        }
        Action::GatewaySignedOut(_, url, result) => {
            changed = false;
            if result.is_ok()
                && url.trim().trim_end_matches('/') == state.config.url.trim().trim_end_matches('/')
            {
                state.clear_stock_profiles();
            }
            state.result = Some(result.map(|_| tr("Signed out of this gateway.").into()));
        }
        Action::CopyEnrollmentCode => {
            if let Some((url, code)) = &state.pending_enrollment
                && url.trim().trim_end_matches('/') == state.config.url.trim().trim_end_matches('/')
            {
                return iced::clipboard::write(code.clone());
            }
            return Task::none();
        }
        Action::HandoffUri(uri) => {
            state.handoff_uri = uri;
            changed = false;
        }
        Action::HandoffApprove => {
            let handoff = match parse_handoff(&state.handoff_uri) {
                Ok(handoff) => handoff,
                Err(error) => {
                    state.result = Some(Err(error));
                    return Task::none();
                }
            };
            // The link names the gateway and the request, so approve them there. The Remote
            // URL field only decides which connection this desktop opens afterwards.
            let (root, gateway, request) = (root.clone(), handoff.gateway, handoff.request);
            state.result = Some(Ok(tr("Approving the browser sign-in…").into()));
            let done = gateway.clone();
            return Task::perform(
                async move { gateway_oauth::approve_handoff(&root, &gateway, &request).await },
                move |result| Message::Connection(Action::HandoffApproved(done.clone(), result)),
            );
        }
        Action::HandoffApproved(gateway, result) => {
            changed = false;
            state.result = Some(result.map(|_| {
                crate::tr_format!(
                    "Approved the browser sign-in for {gateway}.",
                    "已批准 {gateway} 的浏览器登录。",
                    "已核准 {gateway} 的瀏覽器登入。"
                )
            }));
            if state.result.as_ref().is_some_and(Result::is_ok) {
                state.handoff_uri.clear();
            }
        }
        Action::AskResetGatewaySignIns(ask) => {
            state.confirm_reset = ask;
            changed = false;
        }
        Action::ResetUnreadableGatewaySignIns => {
            state.cancel_attempt();
            changed = false;
            state.confirm_reset = false;
            state.result = Some(gateway_oauth::reset_unreadable(&root).map(|_| {
                tr("Saved gateway sign-ins were reset. Sign in again with your browser.").into()
            }));
        }
        Action::Url(v) => {
            if state.draft_url != v {
                state.token.clear();
            }
            state.draft_url = v;
            state.has_token = token_path(&root, &state.draft_url).is_file();
        }
        Action::Token(v) => state.token = v,
        Action::TlsCa(v) => state.draft_tls_ca = v,
        Action::ChooseHost(choice) => state.choose_host(choice),
        Action::Host(v) => state.draft_ssh.host = v,
        Action::User(v) => state.draft_ssh.user = v,
        Action::Port(v) => {
            state.draft_ssh.port = v.chars().filter(char::is_ascii_digit).take(5).collect()
        }
        Action::Key(v) => state.draft_ssh.key = v,
        Action::AgentPath(v) => state.draft_ssh.agent_path = v,
        Action::RemoteProfile(v) => state.draft_ssh.profile = v,
        Action::SaveAs(v) => {
            state.name = v;
            changed = false;
        }
        Action::Save => {
            changed = false;
            state.cancel_attempt();
            state.result = Some(state.save_selected(&root));
        }
        Action::SaveNamed => {
            changed = false;
            let gateway = gateway_from_form(
                &state.name,
                state.selected_mode,
                &state.draft_url,
                &state.draft_ssh,
                &state.draft_tls_ca,
            );
            let mut config = state.config.clone();
            let id = match config.registry.add(gateway) {
                Ok(id) => id,
                Err(error) => {
                    state.result = Some(Err(error));
                    return Task::none();
                }
            };
            let label = config
                .registry
                .get(&id)
                .map(|gateway| gateway.label.clone())
                .unwrap_or_default();
            state.result = Some(state.install_config(&root, config).and_then(|_| {
                if stores_token(&state.token) {
                    save_token(&root, &state.draft_url, state.token.trim())?;
                    state.token.clear();
                    state.has_token = true;
                }
                state.name.clear();
                Ok(crate::tr_format!(
                    "Saved “{label}”.",
                    "已保存“{label}”。",
                    "已儲存「{label}」。"
                ))
            }));
        }
        Action::UseSaved(id) => {
            changed = false;
            state.cancel_attempt();
            state.provider = ProviderForm::default();
            state.result = Some(state.adopt(&root, &id).map(|entry| {
                crate::tr_format!(
                    "Using “{}”.",
                    "正在使用“{}”。",
                    "正在使用「{}」。",
                    entry.label
                )
            }));
        }
        Action::ConnectedSaved(_, name, _, result) => {
            changed = false;
            if let Err(error) = &result
                && let Some(origin) = error.strip_prefix("TLS_CERT_REQUIRED:")
            {
                tls_origin = Some(origin.to_owned());
            }
            state.result = Some(result.map(|_| {
                crate::tr_format!(
                    "Connected to “{name}”.",
                    "已连接到“{name}”。",
                    "已連線到「{name}」。"
                )
            }));
        }
        Action::ConnectSaved(_) | Action::DisconnectSaved(_) => unreachable!(),
        Action::RenameStart(id) => {
            changed = false;
            if let Some(entry) = state.config.registry.get(&id) {
                state.renaming = Some((entry.id.clone(), entry.label.clone()));
            }
        }
        Action::RenameInput(label) => {
            changed = false;
            if let Some((_, draft)) = &mut state.renaming {
                *draft = label.chars().take(MAX_LABEL).collect();
            }
        }
        Action::RenameCancel => {
            changed = false;
            state.renaming = None;
        }
        Action::Filter(value) => {
            changed = false;
            state.filter = value;
        }
        Action::RenameCommit => {
            changed = false;
            let Some((id, label)) = state.renaming.clone() else {
                return Task::none();
            };
            let mut config = state.config.clone();
            let outcome = match config.registry.rename(&id, &label) {
                Ok(()) => {
                    state.renaming = None;
                    let label = config
                        .registry
                        .get(&id)
                        .map(|gateway| gateway.label.clone())
                        .unwrap_or_default();
                    state.install_config(&root, config).map(|_| {
                        crate::tr_format!(
                            "Renamed to “{label}”.",
                            "已重命名为“{label}”。",
                            "已重新命名為「{label}」。"
                        )
                    })
                }
                Err(error) => Err(error),
            };
            state.result = Some(outcome);
        }
        Action::RemoveSaved(id) => {
            changed = false;
            let mut config = state.config.clone();
            let Some(removed) = config.registry.remove(&id) else {
                return Task::none();
            };
            // Removing the gateway in use falls back to this computer rather than
            // leaving the live selection pointing at a row that is gone.
            let was_active = state.config.registry.active.as_deref() == Some(id.as_str());
            if was_active {
                config.mode = Mode::Local;
                config.url = String::new();
                config.ssh = Ssh::default();
                config.tls_ca = String::new();
            }
            state.result = Some(state.install_config(&root, config).and_then(|_| {
                if state
                    .renaming
                    .as_ref()
                    .is_some_and(|(renaming, _)| *renaming == id)
                {
                    state.renaming = None;
                }
                if was_active {
                    state.cancel_attempt();
                    state.selected_mode = Mode::Local;
                    state.draft_url.clear();
                    state.draft_ssh = Ssh::default();
                    state.manual_host = false;
                    state.draft_tls_ca.clear();
                    state.has_token = false;
                }
                if owns_token(&removed)
                    && state
                        .config
                        .registry
                        .sharing_target(&removed.url, None)
                        .is_none()
                {
                    delete_token(&root, &removed.url).map_err(|error| {
                        crate::tr_format!(
                            "Gateway removed, but its sign-in could not be cleared: {error}",
                            "已移除网关，但无法清除登录信息：{error}",
                            "已移除閘道，但無法清除登入資訊：{error}"
                        )
                    })?;
                }
                Ok(if was_active {
                    crate::tr_format!(
                        "Removed “{}”. Using this computer.",
                        "已移除“{}”，正在使用此电脑。",
                        "已移除「{}」，正在使用此電腦。",
                        removed.label
                    )
                } else {
                    crate::tr_format!(
                        "Removed “{}”.",
                        "已移除“{}”。",
                        "已移除「{}」。",
                        removed.label
                    )
                })
            }));
        }
        Action::TestSaved(id) => {
            changed = false;
            let Some(entry) = state.config.registry.get(&id).cloned() else {
                return Task::none();
            };
            state.revision = next_revision(state.revision);
            let rev = state.revision;
            state.testing = true;
            state.result = None;
            match entry.mode {
                Mode::Remote | Mode::Cloud => {
                    let token = match saved_token(&root, &entry.url) {
                        Ok(token) => token,
                        Err(error) => {
                            state.testing = false;
                            state.result = Some(Err(error));
                            return Task::none();
                        }
                    };
                    return Task::perform(test_remote(entry.url, token, entry.tls_ca), move |r| {
                        Message::Connection(Action::Tested(rev, r))
                    });
                }
                Mode::Ssh => {
                    let ssh = entry.ssh.clone();
                    return Task::perform(
                        async move {
                            tokio::task::spawn_blocking(move || test_ssh(ssh))
                                .await
                                .map_err(|e| e.to_string())
                                .and_then(|r| r)
                        },
                        move |r| Message::Connection(Action::Tested(rev, r)),
                    );
                }
                Mode::Local => {
                    state.testing = false;
                    state.result = Some(Err(tr("This computer needs no connection test.").into()));
                }
            }
        }
        Action::TestRemote => {
            let token = if state.token.trim().is_empty() {
                match saved_token(&root, &state.draft_url) {
                    Ok(token) => token,
                    Err(error) => {
                        state.result = Some(Err(error));
                        return Task::none();
                    }
                }
            } else {
                state.token.clone()
            };
            state.revision += 1;
            let rev = state.revision;
            state.testing = true;
            state.result = None;
            let url = state.draft_url.clone();
            let tls_ca = state.draft_tls_ca.clone();
            return Task::perform(test_remote(url, token, tls_ca), move |r| {
                Message::Connection(Action::Tested(rev, r))
            });
        }
        Action::TestSsh => {
            state.revision += 1;
            let rev = state.revision;
            state.testing = true;
            state.result = None;
            let ssh = state.draft_ssh.clone();
            return Task::perform(
                async move {
                    tokio::task::spawn_blocking(move || test_ssh(ssh))
                        .await
                        .map_err(|e| e.to_string())
                        .and_then(|r| r)
                },
                move |r| Message::Connection(Action::Tested(rev, r)),
            );
        }
        Action::ConnectSsh => {
            let attempt = state.start_attempt(&root);
            state.selected_mode = Mode::Ssh;
            state.connecting = true;
            state.result = Some(Ok(tr("Starting the agent on the remote machine…").into()));
            let ssh = state.draft_ssh.clone();
            return Task::perform(
                async move {
                    tokio::task::spawn_blocking(move || super::ssh_tunnel::connect(&root, ssh))
                        .await
                        .map_err(|e| e.to_string())
                        .and_then(|r| r)
                },
                move |r| Message::Connection(Action::SshConnected(attempt, r)),
            );
        }
        Action::SshConnected(attempt, result) => {
            changed = false;
            if state.current_attempt(&root, attempt) {
                state.cancel_attempt();
                state.result = Some(match result {
                    Ok(tunnel) => match state.save_selected(&root) {
                        Ok(_) => {
                            let message = crate::tr_format!(
                                "Connected to {}. New messages run there.",
                                "已连接到 {}。新消息将在那里处理。",
                                "已連線到 {}。新訊息將在那裡處理。",
                                tunnel.host
                            );
                            if let Some(previous) = state.tunnel.replace(tunnel) {
                                std::thread::spawn(move || previous.close());
                            }
                            Ok(message)
                        }
                        Err(error) => {
                            std::thread::spawn(move || tunnel.close());
                            Err(error)
                        }
                    },
                    Err(error) => Err(error),
                });
            } else if let Ok(tunnel) = result {
                std::thread::spawn(move || tunnel.close());
            }
        }
        Action::DisconnectSsh => {
            changed = false;
            state.select_mode(&root, Mode::Local);
        }
        Action::Tested(rev, result) => {
            changed = false;
            if rev == state.revision {
                state.testing = false;
                state.result = Some(result);
            }
        }
        Action::ProviderLoad => {
            let conn = match provider_connection {
                Some(Ok(conn)) => conn,
                Some(Err(error)) => {
                    state.provider.result = Some(Err(error));
                    return Task::none();
                }
                None => {
                    state.provider.result =
                        Some(Err(tr("Open a gateway connection first.").into()));
                    return Task::none();
                }
            };
            state.provider_revision = state.provider_revision.wrapping_add(1);
            let revision = state.provider_revision;
            state.provider.loading = true;
            state.provider.result = None;
            return Task::perform(
                async move { conn.request("provider.get", serde_json::json!({})).await },
                move |result| Message::Connection(Action::ProviderLoaded(revision, result)),
            );
        }
        Action::ProviderLoaded(revision, result) if revision == state.provider_revision => {
            changed = false;
            state.provider.loading = false;
            match result {
                Ok(value) => provider_status(
                    &mut state.provider,
                    &value,
                    tr("Loaded the gateway provider."),
                ),
                Err(error) => {
                    if let Some((_, origin)) = error.split_once("TLS_CERT_REQUIRED:") {
                        tls_origin = Some(origin.trim().to_owned());
                    }
                    state.provider.result = Some(Err(error));
                }
            }
        }
        Action::ProviderLoaded(..) => {}
        Action::ProviderBaseUrl(value) => {
            changed = false;
            state.provider.base_url = value;
            state.provider.protocol = None;
            state.provider.api_base_url = None;
            state.provider.reasoning_field = None;
            state.provider.reasoning_efforts.clear();
            state.provider.result = None;
        }
        Action::ProviderModel(value) => {
            changed = false;
            state.provider.model = value;
            state.provider.protocol = None;
            state.provider.api_base_url = None;
            state.provider.reasoning_field = None;
            state.provider.reasoning_efforts.clear();
            state.provider.result = None;
        }
        Action::ProviderApiKey(value) => {
            changed = false;
            state.provider.api_key = value;
        }
        Action::ProviderSave => {
            let conn = match provider_connection {
                Some(Ok(conn)) => conn,
                Some(Err(error)) => {
                    state.provider.result = Some(Err(error));
                    return Task::none();
                }
                None => {
                    state.provider.result =
                        Some(Err(tr("Open a gateway connection first.").into()));
                    return Task::none();
                }
            };
            let base_url = state.provider.base_url.trim().to_owned();
            let model = state.provider.model.trim().to_owned();
            if base_url.is_empty() || model.is_empty() {
                state.provider.result =
                    Some(Err(tr("Enter a provider URL and model first.").into()));
                return Task::none();
            }
            let body = provider_set_body(&state.provider);
            state.provider_revision = state.provider_revision.wrapping_add(1);
            let revision = state.provider_revision;
            state.provider.saving = true;
            state.provider.result = None;
            return Task::perform(
                async move { conn.request("provider.set", body).await },
                move |result| Message::Connection(Action::ProviderSaved(revision, result)),
            );
        }
        Action::ProviderSaved(revision, result) if revision == state.provider_revision => {
            changed = false;
            state.provider.saving = false;
            match result {
                Ok(value) => {
                    provider_status(
                        &mut state.provider,
                        &value,
                        tr("Provider saved. The next turn uses it."),
                    );
                    refresh_chat = true;
                }
                Err(error) => {
                    if let Some((_, origin)) = error.split_once("TLS_CERT_REQUIRED:") {
                        tls_origin = Some(origin.trim().to_owned());
                    }
                    state.provider.result = Some(Err(error));
                }
            }
        }
        Action::ProviderSaved(..) => {}
        Action::OpenLogs => {
            changed = false;
            let opener = if cfg!(target_os = "macos") {
                "open"
            } else if cfg!(windows) {
                "explorer"
            } else {
                "xdg-open"
            };
            if let Err(e) = std::process::Command::new(opener).arg(&root).spawn() {
                state.result = Some(Err(crate::tr_format!(
                    "Could not open the folder: {e}",
                    "无法打开文件夹：{e}",
                    "無法開啟資料夾：{e}"
                )));
            }
        }
    }
    if changed {
        state.cancel_attempt();
        state.dirty = true;
    }
    if let Some(origin) = tls_origin {
        if let Some(prompt) = crate::tls_prompt::load(&root, &origin) {
            app.tls_prompt = Some(prompt);
            state.provider.result = None;
        }
    }
    if refresh_chat {
        return app.refresh_gateway_chat();
    }
    Task::none()
}

/// What Disconnect does for a saved row: close the tunnel it owns, close the
/// routes for a remote origin, or report that nothing is running.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Disconnect {
    Tunnel,
    Routes,
    NotConnected,
}

fn disconnect_action(saved: &Gateway, live_mode: Mode, live_ssh: &Ssh) -> Disconnect {
    match saved.mode {
        Mode::Ssh if live_mode == Mode::Ssh && live_ssh == &saved.ssh => Disconnect::Tunnel,
        Mode::Ssh => Disconnect::NotConnected,
        Mode::Remote | Mode::Cloud | Mode::Local => Disconnect::Routes,
    }
}

/// The row "Save connection" adds, built only from the form.
fn gateway_from_form(label: &str, mode: Mode, url: &str, ssh: &Ssh, tls_ca: &str) -> Gateway {
    Gateway {
        label: label.trim().to_owned(),
        mode,
        url: url.to_owned(),
        ssh: ssh.clone(),
        tls_ca: tls_ca.to_owned(),
        ..Default::default()
    }
}

/// Whether removing this row retires a sealed session token: only the URL kinds
/// have one.
fn owns_token(gateway: &Gateway) -> bool {
    matches!(gateway.mode, Mode::Remote | Mode::Cloud)
}

fn stores_token(token: &str) -> bool {
    !token.trim().is_empty()
}

/// The revision a test result must carry to be current. Saturating: a counter
/// that wrapped would let a stale result overwrite a newer one.
fn next_revision(revision: u64) -> u64 {
    revision.saturating_add(1)
}

// A stock profile can use a different socket from the dashboard saved in this row.
fn saved_route_matches(route: &super::remote::Route, url: &str) -> bool {
    route.auth_origin() == Some(url.trim().trim_end_matches('/'))
}

pub(super) fn view(app: &Mercury) -> Element<'_, Message> {
    let p = ui::palette(app.dark);
    let dark = app.dark;
    let state = &app.connections;
    let mode = state.selected_mode;
    let input = |placeholder: &'static str, value: &str, on: fn(String) -> Action| {
        text_input(placeholder, value)
            .size(13)
            .padding([7, 10])
            .width(280)
            .style(settings::field_style(dark))
            .on_input(move |v| Message::Connection(on(v)))
    };
    let modes = container(
        row![
            segment(
                tr("Local"),
                mode == Mode::Local,
                Message::Connection(Action::Mode(Mode::Local)),
                p
            ),
            segment(
                tr("Remote"),
                mode == Mode::Remote,
                Message::Connection(Action::Mode(Mode::Remote)),
                p
            ),
            segment(
                "Hermes Cloud",
                mode == Mode::Cloud,
                Message::Connection(Action::Mode(Mode::Cloud)),
                p
            ),
            segment(
                "SSH",
                mode == Mode::Ssh,
                Message::Connection(Action::Mode(Mode::Ssh)),
                p
            ),
        ]
        .spacing(2),
    )
    .padding(2)
    .style(move |_| ui::panel(p.ink(0.03), 4.0, Some(p.ink(0.06))));
    let description = match mode {
        Mode::Local => tr(
            "Start a private Mercury backend on localhost. This is the default and works offline.",
        ),
        Mode::Remote => tr("Connect Mercury to a remote gateway."),
        Mode::Cloud => tr(
            "Sign in once to Hermes Cloud and pick from the agents on your account — no URL to paste.",
        ),
        Mode::Ssh => tr("Connect to an agent on another machine over SSH."),
    };
    let mut body = column![
        settings::section_title(tr("Connection mode"), dark),
        modes,
        text(description).size(13).color(p.muted)
    ]
    .spacing(10);
    if mode != Mode::Remote && !state.handoff_uri.is_empty() {
        body = body.push(
            text(tr("Browser sign-in is waiting. Open Remote to approve it."))
                .size(12)
                .color(p.muted),
        );
    }
    match mode {
        Mode::Local => {
            body = body
                .push(Space::new().height(8))
                .push(super::local_gateway::view(app));
        }
        Mode::Remote => {
            let token_hint = if state.has_token {
                tr("saved · paste to replace")
            } else {
                tr("Paste session token")
            };
            body = body.push(Space::new().height(8)).push(settings::card(vec![
                settings::card_row(tr("Remote URL"), tr("Base URL for the remote dashboard backend. Path prefixes are supported, for example /mercury."),
                    input("https://mercury.example.com", &state.draft_url, Action::Url).into(), dark),
                settings::card_row(tr("Session token"), tr("The dashboard session token used for REST and WebSocket access. Leave blank to keep the saved token."),
                    text_input(token_hint, &state.token).secure(true).size(13).padding([7, 10]).width(280).style(settings::field_style(dark))
                        .on_input(|v| Message::Connection(Action::Token(v))).into(), dark),
                settings::card_row(tr("CA certificate"), tr("Optional PEM file for a gateway signed by a private certificate authority."),
                    input(tr("Path to CA certificate"), &state.draft_tls_ca, Action::TlsCa).into(), dark),
            ], dark));
            let url = state.draft_url.trim().to_owned();
            let status = app
                .library
                .as_ref()
                .map(|l| gateway_oauth::status(l.root(), &url))
                .unwrap_or_default();
            let signed = status == Status::SignedIn;
            let mut oauth = row![text(if signed { tr("Signed in with the gateway's browser sign-in.") } else { tr("Hosted gateways sign in with your browser; self-hosted ones may use a session token.") }).size(12).color(p.muted).width(Fill)].spacing(8).align_y(Alignment::Center);
            if signed {
                oauth = oauth.push(
                    button(text(tr("Sign out")).size(12))
                        .padding([5, 10])
                        .style(ui::quiet_button)
                        .on_press(Message::Connection(Action::GatewaySignOut)),
                );
            }
            oauth = oauth.push(
                button(
                    text(if state.signing_in {
                        tr("Waiting for browser…")
                    } else if signed {
                        tr("Sign in again")
                    } else {
                        tr("Sign in with browser")
                    })
                    .size(12),
                )
                .padding([5, 12])
                .on_press_maybe(
                    (!state.signing_in && !url.is_empty() && status != Status::ResetAvailable)
                        .then(|| Message::Connection(Action::GatewaySignIn(url.clone()))),
                ),
            );
            body = body.push(Space::new().height(6)).push(oauth);
            if state.pending_enrollment.as_ref().is_some_and(|(base, _)| {
                base.trim().trim_end_matches('/') == url.trim().trim_end_matches('/')
            }) {
                body = body.push(
                    button(text(tr("Copy enrollment code")).size(12))
                        .padding([5, 10])
                        .style(ui::quiet_button)
                        .on_press(Message::Connection(Action::CopyEnrollmentCode)),
                );
            }
            body = body.push(
                text_input(tr("Paste Mercury browser sign-in link"), &state.handoff_uri)
                    .size(12)
                    .padding([7, 10])
                    .on_input(|v| Message::Connection(Action::HandoffUri(v))),
            );
            if !state.handoff_uri.is_empty() {
                match parse_handoff(&state.handoff_uri) {
                    Ok(handoff) => {
                        body = body.push(
                            text(crate::tr_format!(
                                "Compare this code with the browser: {}",
                                "请与浏览器中的验证码核对：{}",
                                "請與瀏覽器中的驗證碼核對：{}",
                                &handoff.request[..8]
                            ))
                            .size(12)
                            .color(p.muted),
                        );
                        if !handoff.is_for(&url) {
                            body = body.push(text(crate::tr_format!("This link approves a browser sign-in to {}. Set that as the Remote URL to connect here.", "此链接将批准在浏览器中登录 {}。如需在此连接，请将其设为远程 URL。", "此連結將核准在瀏覽器中登入 {}。如需在此連線，請將其設為遠端 URL。", handoff.gateway)).size(12).color(p.muted));
                        }
                        body = body.push(
                            button(text(tr("Codes match — approve browser sign-in")).size(12))
                                .padding([5, 12])
                                .on_press(Message::Connection(Action::HandoffApprove)),
                        );
                    }
                    Err(error) => body = body.push(text(error).size(12).color(p.muted)),
                }
            }

            if status == Status::ResetAvailable {
                let ask = |label, action| {
                    button(text(label).size(12))
                        .padding([5, 10])
                        .style(ui::quiet_button)
                        .on_press_maybe((!state.signing_in).then_some(Message::Connection(action)))
                };
                let (about, controls) = if state.confirm_reset {
                    (
                        tr(
                            "This deletes the sign-ins of every gateway in this profile and cannot be undone. Reset them?",
                        ),
                        row![
                            ask(tr("Cancel"), Action::AskResetGatewaySignIns(false)),
                            ask(
                                tr("Reset all gateway sign-ins"),
                                Action::ResetUnreadableGatewaySignIns
                            )
                        ]
                        .spacing(8),
                    )
                } else {
                    (
                        tr(
                            "Mercury could not open them. If your system's keychain is locked or Mercury was refused access, unlock it and restart Mercury. Reset them only if the key is lost.",
                        ),
                        row![ask(tr("Reset…"), Action::AskResetGatewaySignIns(true))],
                    )
                };
                body = body.push(settings::card(
                    vec![settings::card_row(
                        tr("Saved browser sign-ins are unreadable"),
                        about,
                        controls.into(),
                        dark,
                    )],
                    dark,
                ));
            }
            body = body
                .push(Space::new().height(12))
                .push(provider_card(state, dark));
        }
        Mode::Cloud => {
            let signed_in = app.portal_connected;
            body = body.push(Space::new().height(8)).push(settings::card(vec![settings::card_row(
                if signed_in { tr("Signed in to Hermes Cloud") } else { "Hermes Cloud" },
                if signed_in { tr("Your Nous account is signed in. Cloud agents on this account appear here once Hermes Cloud is enabled for it.") }
                    else { tr("Sign in to Hermes Cloud to discover the agents on your account.") },
                button(text(if signed_in { tr("Account") } else { tr("Sign in to Hermes Cloud") }).size(13)).padding([7, 12])
                    .on_press(Message::SettingsView(settings::View::Accounts)).into(), dark)], dark));
            if signed_in {
                body = body
                    .push(Space::new().height(12))
                    .push(cloud_agents(state, dark));
            }
            body = body.push(Space::new().height(12)).push(settings::card(vec![settings::card_row(
                tr("Remote provider"), tr("Provider changes require the deployment token. Browser sign-ins are read-only."),
                text(tr("Read-only")).size(12).color(p.muted).into(), dark)], dark));
        }
        Mode::Ssh => {
            let host_input = || {
                input(
                    tr("user@host or alias"),
                    &state.draft_ssh.host,
                    Action::Host,
                )
            };
            let host_control: Element<'_, Message> = if state.aliases.is_empty() {
                host_input().into()
            } else {
                let mut hosts: Vec<_> = state
                    .aliases
                    .iter()
                    .cloned()
                    .map(HostChoice::Alias)
                    .collect();
                hosts.push(HostChoice::Manual);
                let selected = state.host_choice();
                let manual = matches!(selected, Some(HostChoice::Manual));
                let picker = pick_list(hosts, selected, |h| {
                    Message::Connection(Action::ChooseHost(h))
                })
                .placeholder(tr("Select a host…"))
                .text_size(13)
                .padding([7, 10])
                .width(280);
                if manual {
                    column![picker, host_input()].spacing(6).into()
                } else {
                    picker.into()
                }
            };
            body = body.push(Space::new().height(8)).push(settings::card(vec![
                settings::card_row(tr("Host"), tr("A Host alias from ~/.ssh/config, or Custom to type one."), host_control, dark),
                settings::card_row(tr("User"), tr("Blank = ~/.ssh/config or your current user."), input(tr("from ~/.ssh/config"), &state.draft_ssh.user, Action::User).into(), dark),
                settings::card_row(tr("Port"), tr("Blank = 22 or the ~/.ssh/config port."), input("22", &state.draft_ssh.port, Action::Port).into(), dark),
                settings::card_row(tr("Identity file"), tr("Private key path. Blank = ssh-agent or ~/.ssh/config."), input("~/.ssh/id_ed25519", &state.draft_ssh.key, Action::Key).into(), dark),
                settings::card_row(tr("Agent path (optional)"), tr("Full path to the remote agent binary. Blank = auto-detect."), input("auto-detect", &state.draft_ssh.agent_path, Action::AgentPath).into(), dark),
                settings::card_row(tr("Remote profile (optional)"), tr("Run a named profile on the remote machine. Blank uses its default profile."), input("default", &state.draft_ssh.profile, Action::RemoteProfile).into(), dark),
            ], dark)).push(text(tr("The first presented host key is trusted and pinned; later changes fail closed.")).size(12).color(p.muted));
            body = body
                .push(Space::new().height(12))
                .push(provider_card(state, dark));
        }
    }
    if let Some(result) = &state.result {
        body = body.push(
            text(match result {
                Ok(s) | Err(s) => s.as_str(),
            })
            .size(13)
            .color(if result.is_ok() {
                p.accent
            } else {
                Color::from_rgb8(232, 98, 98)
            }),
        );
    }
    if mode != Mode::Cloud && mode != Mode::Local {
        let test: Option<(&str, Action)> = match mode {
            Mode::Remote => Some((tr("Test remote"), Action::TestRemote)),
            Mode::Ssh => Some((tr("Test SSH"), Action::TestSsh)),
            _ => None,
        };
        let mut actions = row![].spacing(12).align_y(Alignment::Center);
        if let Some((label, action)) = test {
            actions = actions.push(
                button(
                    text(if state.testing {
                        tr("Testing…")
                    } else {
                        label
                    })
                    .size(13),
                )
                .padding([7, 12])
                .style(ui::quiet_button)
                .on_press_maybe((!state.testing).then_some(Message::Connection(action))),
            );
        }
        if mode == Mode::Ssh {
            actions = actions.push(if state.tunnel.is_some() {
                button(text(tr("Disconnect")).size(13))
                    .padding([7, 14])
                    .style(ui::quiet_button)
                    .on_press(Message::Connection(Action::DisconnectSsh))
            } else {
                button(
                    text(if state.connecting {
                        tr("Connecting…")
                    } else {
                        tr("Connect")
                    })
                    .size(13),
                )
                .padding([7, 14])
                .on_press_maybe(
                    (!state.connecting && !state.draft_ssh.host.trim().is_empty())
                        .then_some(Message::Connection(Action::ConnectSsh)),
                )
            });
        }
        actions = actions.push(Space::new().width(Fill)).push(
            button(text(tr("Save for next restart")).size(13))
                .padding([7, 14])
                .on_press_maybe(state.dirty.then_some(Message::Connection(Action::Save))),
        );
        body = body.push(actions);
        body = body.push(text(match mode {
            Mode::Remote => tr("Once saved with a URL and session token, new messages run on this gateway and their replies are kept in your local chat."),
            _ => tr("Connect starts the agent on that machine over SSH and tunnels to it; while connected, new messages run there and their replies are kept in your local chat."),
        }).size(12).color(p.muted));
    }
    body = body
        .push(Space::new().height(16))
        .push(settings::section_title(tr("Saved connections"), dark))
        .push(saved_connections(app))
        .push(Space::new().height(16))
        .push(settings::section_title(tr("Diagnostics"), dark))
        .push(diagnostics_card(state.config.mode, app.chat.ready, dark));
    settings::settings_content(body.into())
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod attempt_tests;
mod chat_owner;
#[cfg(test)]
mod registry_tests;
