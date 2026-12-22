//! Profile-scoped controls used by native sessions, including sessions opened
//! through the gateway. The field names correspond to the desktop settings.
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use std::{
    borrow::Cow,
    collections::BTreeMap,
    fs,
    io::Write,
    path::{Path, PathBuf},
    sync::LazyLock,
};

pub static PERSONALITIES: LazyLock<BTreeMap<String, String>> = LazyLock::new(|| {
    serde_json::from_str(include_str!("personalities.json"))
        .expect("built-in personality resources")
});

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub enum MemoryProvider {
    #[default]
    Auto,
    Reliquary,
    Notes,
    External,
    Off,
    Plugin(String),
}

impl MemoryProvider {
    pub fn resolve(&self, native_enrolled: bool) -> Self {
        match self {
            Self::Auto if native_enrolled => Self::Reliquary,
            Self::Auto => Self::Notes,
            explicit => explicit.clone(),
        }
    }

    pub fn as_id(&self) -> Cow<'_, str> {
        match self {
            Self::Auto => "auto".into(),
            Self::Reliquary => "reliquary".into(),
            Self::Notes => "notes".into(),
            Self::External => "external".into(),
            Self::Off => "off".into(),
            Self::Plugin(id) => format!("plugin:{id}").into(),
        }
    }

    pub fn from_id(value: &str) -> Result<Self> {
        Ok(match value {
            "auto" => Self::Auto,
            "reliquary" => Self::Reliquary,
            "notes" => Self::Notes,
            "external" => Self::External,
            "off" => Self::Off,
            _ => {
                let id = value
                    .strip_prefix("plugin:")
                    .context("Unknown memory provider")?;
                ensure!(crate::plugins::valid_name(id), "Invalid memory plugin ID");
                Self::Plugin(id.into())
            }
        })
    }
}

impl Serialize for MemoryProvider {
    fn serialize<S: serde::Serializer>(
        &self,
        serializer: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_id().as_ref())
    }
}

impl<'de> Deserialize<'de> for MemoryProvider {
    fn deserialize<D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> std::result::Result<Self, D::Error> {
        Self::from_id(&String::deserialize(deserializer)?).map_err(serde::de::Error::custom)
    }
}

impl std::fmt::Display for MemoryProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Auto => "Automatic",
            Self::Reliquary => "Reliquary",
            Self::Notes => "Markdown notes",
            Self::External => "External (MCP)",
            Self::Off => "Off",
            Self::Plugin(id) => id,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProfileSettings {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fallback_providers: Option<Vec<crate::fallback::FallbackProvider>>,
    pub delegation_fallback_providers: Option<Vec<crate::fallback::FallbackProvider>>,
    pub credential_pool: Option<crate::fallback::CredentialPool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_routing: Option<crate::fallback::ProviderRoutingPolicy>,
    pub delegation: crate::subagents::DelegationSettings,
    pub memory_provider: MemoryProvider,
    pub memory_provider_revision: u64,
    /// Reserve this profile's HTTP MCP connector for the External memory setting.
    pub external_memory_connector: bool,
    /// Legacy embedding selection used before the profile saves Switchboard routes.
    pub memory_embedding: Option<MemoryEmbedding>,
    /// Permit Perception to publish Observations in the active private PHY.
    pub memory_phy_perception_enabled: bool,
    /// Enable the native profile Ego package and writable active PHY.
    pub memory_ego_enabled: bool,
    /// Enroll this profile as a persistent agent with its own primary REL.
    pub memory_persistent_agent: bool,
    /// Registered owner path explicitly shared with this profile.
    pub memory_shared_phylactery: Option<PathBuf>,
    /// Shared read-only knowledge, keyed by the profile's workspace IDs.
    pub memory_shared_project_rels: BTreeMap<String, PathBuf>,
    /// Route native Reliquary recall through the Context Agent by default.
    pub memory_context_enabled: bool,
    /// Allow the signed-in subscription route to compact Responses input.
    pub subscription_compaction: bool,
    pub checkpoints_enabled: bool,
    pub checkpoint_max_snapshots: usize,
    pub redact_secrets: bool,
    pub clock_tools: bool,
    pub file_tools: bool,
    pub terminal_tools: bool,
    pub skill_tools: bool,
    pub memory_tool: bool,
    pub mcp_tools: bool,
    /// Whether an attached audio clip is sent to the model as audio.
    pub audio_input: AudioInput,
    /// Enables the linked Warlock plugin for this profile when present.
    pub warlock: Option<WarlockSettings>,
    /// Tool-call scheduling by canonical MCP endpoint URL in this profile.
    pub mcp_server_settings: BTreeMap<String, McpServerSettings>,
    pub personality: String,
    pub timezone: String,
    pub default_directory: Option<PathBuf>,
    pub memory_enabled: bool,
    pub user_profile_enabled: bool,
    pub memory_char_limit: usize,
    pub user_char_limit: usize,
    pub approval_timeout: u64,
    /// `manual` asks before every tool; `smart` runs read-only tools and asks before
    /// changes; `off` never asks (approval-mode-menu.tsx).
    pub approval_mode: String,
    /// Ask before `reload.mcp` refreshes a conversation's tools, which re-sends its full prompt.
    pub mcp_reload_confirm: bool,
    pub max_turns: usize,
    pub file_read_max_chars: usize,
    pub tool_output_bytes: usize,
    pub tool_output_lines: usize,
    pub tool_output_line_length: usize,
    pub auto_archive: bool,
    pub auto_archive_days: u32,
    pub keep_awake: bool,
    /// Refresh the plugin catalog at launch and daily, and move installed plugins to its newest pins.
    pub plugin_auto_update: bool,
    /// `auto`, `5m` or `1h`: how long prompt cache marks ask the provider to keep the prefix.
    pub prompt_cache_ttl: String,
    pub prompt_cache_prices: Vec<crate::prompt_cache::Rates>,
    /// Which defaults the saved file was written with. Not a user setting.
    pub settings_version: u32,
}
/// Saved files hold every field, so a changed default must be told apart from a choice.
const SETTINGS_VERSION: u32 = 1;
const DEFAULT_MAX_TURNS: usize = 90;
/// The default before version 1, too few rounds for most tasks.
const FORMER_MAX_TURNS: usize = 8;
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MemoryEmbedding {
    pub endpoint_id: String,
    pub dimensions: u32,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct WarlockSettings {
    pub enabled: bool,
    pub use_mcp: bool,
    pub mcp_executable: Option<PathBuf>,
    pub bundle: Option<PathBuf>,
    pub consumer_presets: Option<PathBuf>,
    pub embedding_endpoint: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct McpServerSettings {
    pub supports_parallel_tool_calls: bool,
    pub sampling: McpCallbackSettings,
    pub elicitation: McpCallbackSettings,
    pub tools: McpToolFilter,
}

/// Which of a server's tools the agent may use, by the server's own tool names. Entries are exact
/// names or `*`/`?` patterns. `include` keeps only matching tools (an empty list keeps none) and
/// wins over `exclude`, which drops matching tools.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct McpToolFilter {
    // Keep explicit clears visible when config.set checks the round trip.
    pub include: Option<Vec<String>>,
    pub exclude: Vec<String>,
}

impl McpToolFilter {
    pub(crate) fn validate(&self) -> Result<()> {
        let entries: Vec<&String> = self.include.iter().flatten().chain(&self.exclude).collect();
        ensure!(
            entries.len() <= 256,
            "An MCP tool filter can hold at most 256 names"
        );
        ensure!(
            entries
                .iter()
                .all(|entry| !entry.trim().is_empty() && entry.len() <= 128),
            "MCP tool filter names must be 1 to 128 characters"
        );
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct McpCallbackSettings {
    pub enabled: bool,
}

impl Default for McpCallbackSettings {
    fn default() -> Self {
        Self { enabled: true }
    }
}

/// How an attached audio clip reaches the model. `auto` sends it to a model whose catalog entry
/// lists audio input, `native` sends it to any model on a protocol that carries audio, and `text`
/// never sends it: the model is told a clip was left out.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AudioInput {
    #[default]
    Auto,
    Native,
    Text,
}

impl Default for ProfileSettings {
    fn default() -> Self {
        Self {
            fallback_providers: None,
            credential_pool: None,
            delegation_fallback_providers: None,
            provider_routing: None,
            memory_provider: MemoryProvider::Auto,
            memory_provider_revision: 0,
            external_memory_connector: false,
            memory_embedding: None,
            memory_phy_perception_enabled: false,
            memory_ego_enabled: false,
            memory_persistent_agent: false,
            memory_shared_phylactery: None,
            memory_shared_project_rels: BTreeMap::new(),
            memory_context_enabled: true,
            checkpoints_enabled: false,
            checkpoint_max_snapshots: 20,
            redact_secrets: true,
            clock_tools: true,
            terminal_tools: true,
            file_tools: true,
            skill_tools: true,
            memory_tool: true,
            mcp_tools: true,
            personality: "default".into(),
            timezone: String::new(),
            default_directory: None,
            mcp_server_settings: BTreeMap::new(),
            audio_input: AudioInput::Auto,
            subscription_compaction: false,
            warlock: None,
            memory_enabled: true,
            user_profile_enabled: true,
            memory_char_limit: crate::memory::DEFAULT_MEMORY_CHAR_LIMIT,
            user_char_limit: crate::memory::DEFAULT_USER_CHAR_LIMIT,
            approval_timeout: 300,
            approval_mode: "smart".into(),
            mcp_reload_confirm: true,
            max_turns: DEFAULT_MAX_TURNS,
            settings_version: SETTINGS_VERSION,
            file_read_max_chars: 100_000,
            tool_output_bytes: 50000,
            tool_output_lines: 2000,
            tool_output_line_length: 2000,
            delegation: crate::subagents::DelegationSettings::default(),
            auto_archive: false,
            auto_archive_days: 3,
            keep_awake: false,
            plugin_auto_update: true,
            prompt_cache_ttl: "auto".into(),
            prompt_cache_prices: Vec::new(),
        }
    }
}
// A typed setting may add defaults. No requested field may disappear,
// including fields inside map entries or lists of objects.
fn settings_retained(want: &serde_json::Value, got: &serde_json::Value) -> bool {
    use serde_json::Value;
    match (want, got) {
        (Value::Object(fields), Value::Object(saved)) => fields.iter().all(|(k, v)| {
            saved
                .get(k)
                .is_some_and(|value| settings_retained(v, value))
        }),
        (Value::Array(items), Value::Array(saved)) => {
            items.len() == saved.len()
                && items
                    .iter()
                    .zip(saved)
                    .all(|(a, b)| settings_retained(a, b))
        }
        _ => want == got,
    }
}

impl ProfileSettings {
    /// Use the same model-specific routing rule as a foreground turn.
    pub(crate) fn openrouter_provider_for(&self, model: &str) -> Option<serde_json::Value> {
        self.provider_routing
            .as_ref()?
            .openrouter_provider_json(model)
    }

    /// Sample current settings for a turn without blocking the runtime on profile IO.
    pub(crate) async fn load_for_turn(root: &Path) -> Result<Self> {
        let root = root.to_owned();
        tokio::task::spawn_blocking(move || Self::load(&root))
            .await
            .context("Could not read the current agent settings")?
    }

    pub fn load(root: &Path) -> Result<Self> {
        match fs::File::open(root.join("agent-settings.json")) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            file => {
                let saved: serde_json::Value = serde_json::from_reader(file?)?;
                let version = saved["settings_version"].as_u64().unwrap_or(0);
                let mut value: Self = serde_json::from_value(saved)?;
                if version == 0 && value.max_turns == FORMER_MAX_TURNS {
                    value.max_turns = DEFAULT_MAX_TURNS;
                }
                value.settings_version = SETTINGS_VERSION;
                value.validate()?;
                Ok(value)
            }
        }
    }
    pub fn validate(&self) -> Result<()> {
        for (url, server) in &self.mcp_server_settings {
            let endpoint =
                crate::connector::validated(url).context("Invalid MCP server settings URL")?;
            ensure!(
                endpoint.as_str() == url,
                "Use the canonical MCP server settings URL {endpoint}"
            );
            server.tools.validate()?;
        }
        if let Some(pool) = &self.credential_pool {
            pool.validate()?;
        }
        if let Some(routes) = &self.fallback_providers {
            crate::fallback::validate(routes)?;
        }
        if let Some(routes) = &self.delegation_fallback_providers {
            crate::fallback::validate(routes)?;
        }
        if let Some(routing) = &self.provider_routing {
            routing.validate()?;
        }
        self.delegation.validate()?;
        if let Some(warlock) = &self.warlock {
            ensure!(
                warlock
                    .bundle
                    .iter()
                    .chain(&warlock.consumer_presets)
                    .chain(&warlock.mcp_executable)
                    .all(|path| path.is_absolute()),
                "Warlock bundle, consumer preset and MCP executable paths must be absolute"
            );
        }
        ensure!(
            (1..=100).contains(&self.checkpoint_max_snapshots),
            "Checkpoint retention must be between 1 and 100 snapshots"
        );
        ensure!(
            self.personality == "default" || PERSONALITIES.contains_key(&self.personality),
            "Unknown assistant personality"
        );
        ensure!(
            self.timezone.is_empty() || self.timezone.parse::<chrono_tz::Tz>().is_ok(),
            "Enter an IANA timezone, for example Australia/Sydney"
        );
        if let Some(dir) = &self.default_directory {
            ensure!(
                dir.is_absolute(),
                "The default project folder must be an absolute path"
            );
        }
        ensure!(
            (1..=1_000_000).contains(&self.memory_char_limit)
                && (1..=1_000_000).contains(&self.user_char_limit),
            "Memory limits must be between 1 and 1,000,000 characters"
        );
        ensure!(
            ["manual", "smart", "off"].contains(&self.approval_mode.as_str()),
            "Approval mode must be manual, smart or off"
        );
        ensure!(
            crate::prompt_cache::SETTINGS.contains(&self.prompt_cache_ttl.as_str()),
            "Prompt cache lifetime must be auto, 5m or 1h"
        );
        crate::prompt_cache::validate(&self.prompt_cache_prices)?;
        ensure!(
            (1..=86400).contains(&self.approval_timeout),
            "Approval timeout must be between 1 and 86,400 seconds"
        );
        ensure!(
            (1..=1000).contains(&self.max_turns),
            "Maximum iterations must be between 1 and 1,000"
        );
        ensure!(
            (1..=1_000_000).contains(&self.file_read_max_chars),
            "File read limit must be between 1 and 1,000,000 characters"
        );
        ensure!(
            (512..=4_194_304).contains(&self.tool_output_bytes),
            "Tool output size must be between 512 bytes and 4 MiB"
        );
        ensure!(
            (1..=100_000).contains(&self.tool_output_lines)
                && (32..=1_000_000).contains(&self.tool_output_line_length),
            "Enter 1–100,000 output lines and 32–1,000,000 characters per line"
        );
        ensure!(
            (1..=36500).contains(&self.auto_archive_days),
            "Auto-archive requires a positive number of days (up to 36,500)"
        );
        Ok(())
    }
    pub(crate) fn allows_parallel_mcp(&self, url: &reqwest::Url) -> bool {
        self.mcp_tools
            && self
                .mcp_server_settings
                .get(url.as_str())
                .is_some_and(|server| {
                    server.supports_parallel_tool_calls
                        && !server.sampling.enabled
                        && !server.elicitation.enabled
                })
    }
    pub fn update(
        profile: &(impl crate::profile_home::ProfileTarget + ?Sized),
        changes: &serde_json::Map<String, serde_json::Value>,
    ) -> Result<Self> {
        Self::transact(profile, |previous| {
            let mut current = serde_json::to_value(previous)?;
            let fields = current
                .as_object_mut()
                .context("Invalid profile settings")?;
            for (key, value) in changes {
                ensure!(
                    !matches!(
                        key.as_str(),
                        "memory_provider_revision" | "settings_version"
                    ) && (matches!(key.as_str(), "fallback_providers" | "provider_routing")
                        || fields.contains_key(key)),
                    "Unknown profile setting {key}"
                );
                fields.insert(key.clone(), value.clone());
            }
            let mut next: Self = serde_json::from_value(current)?;
            if next.memory_provider != previous.memory_provider {
                next.advance_memory_provider_revision()?;
            }
            Ok(next)
        })
    }

    /// Set one dotted key against the settings re-read inside the file lock, so
    /// sibling edits made concurrently are never overwritten by a stale copy.
    /// Supported fields omitted from the serialized settings while unset
    /// (`fallback_providers`, `provider_routing`) may be set first.
    pub fn update_dotted(
        profile: &(impl crate::profile_home::ProfileTarget + ?Sized),
        key: &str,
        value: serde_json::Value,
    ) -> Result<Self> {
        Self::transact(profile, |previous| {
            let mut current = serde_json::to_value(previous)?;
            let mut segments = key.split('.');
            let top = segments.next().unwrap_or_default();
            ensure!(
                !matches!(top, "memory_provider_revision" | "settings_version"),
                "Unknown config key {key}"
            );
            let path: Vec<&str> = segments.collect();
            let expected = value.clone();
            // A clear of a saved leaf whose type omits it when unset (e.g.
            // FallbackProvider::provider_group) round-trips to absent, not
            // null. Support is proven by the leaf existing before the clear.
            let prior_present = {
                let mut node = current.get(top);
                for segment in &path {
                    node = node
                        .and_then(serde_json::Value::as_object)
                        .and_then(|fields| fields.get(*segment));
                }
                node.is_some()
            };
            let fields = current
                .as_object_mut()
                .context("Invalid profile settings")?;
            if path.is_empty() {
                ensure!(
                    fields.contains_key(top)
                        || matches!(top, "fallback_providers" | "provider_routing"),
                    "Unknown config key {key}"
                );
                fields.insert(top.to_owned(), value);
            } else {
                if !fields.contains_key(top) {
                    bail!("Unknown config key {key}");
                }
                let mut node = fields.get_mut(top).expect("checked above");
                for segment in &path[..path.len() - 1] {
                    node = match node {
                        serde_json::Value::Object(fields) => fields
                            .get_mut(*segment)
                            .ok_or_else(|| anyhow::anyhow!("Unknown config key {key}"))?,
                        _ => bail!("Unknown config key {key}"),
                    };
                }
                match (path.last(), node) {
                    (Some(leaf), serde_json::Value::Object(fields)) => {
                        fields.insert((*leaf).to_owned(), value);
                    }
                    _ => bail!("Unknown config key {key}"),
                }
            }
            let mut next: Self = serde_json::from_value(current)?;
            if next.memory_provider != previous.memory_provider {
                next.advance_memory_provider_revision()?;
            }
            let serialized_next = serde_json::to_value(&next)?;
            let mut found = serialized_next.get(top);
            for segment in &path {
                found = found
                    .and_then(serde_json::Value::as_object)
                    .and_then(|fields| fields.get(*segment));
            }
            let valid = match (&expected, found) {
                (_, Some(actual)) if path.is_empty() => settings_retained(&expected, actual),
                (_, Some(actual)) => actual == &expected,
                (serde_json::Value::Null, None) => prior_present,
                _ => false,
            };
            ensure!(valid, "Unknown config key {key}");
            Ok(next)
        })
    }

    /// Apply a Warlock control to the current settings under the profile settings lock.
    #[cfg(feature = "warlock")]
    pub fn update_warlock(
        profile: &(impl crate::profile_home::ProfileTarget + ?Sized),
        edit: impl FnOnce(&mut WarlockSettings),
    ) -> Result<Self> {
        Self::transact(profile, |previous| {
            let mut next = previous.clone();
            edit(next.warlock.get_or_insert_with(WarlockSettings::default));
            Ok(next)
        })
    }

    /// Set one MCP server's tool filter against the settings re-read inside
    /// the settings lock, so sibling edits made concurrently are never
    /// overwritten by a load taken outside the lock.
    pub fn set_mcp_server_tools(
        profile: &(impl crate::profile_home::ProfileTarget + ?Sized),
        url: &str,
        tools: McpToolFilter,
    ) -> Result<Self> {
        Self::transact(profile, |previous| {
            let mut next = previous.clone();
            next.mcp_server_settings
                .entry(url.to_owned())
                .or_default()
                .tools = tools;
            Ok(next)
        })
    }

    /// Retain the saved choice while invalidating deliveries admitted under a removed activation.
    pub(crate) fn invalidate_plugin_memory(root: &Path, plugin_id: &str) -> Result<Self> {
        Self::update_locked(root, |previous| {
            let mut next = previous.clone();
            if matches!(&next.memory_provider, MemoryProvider::Plugin(id) if id == plugin_id) {
                next.advance_memory_provider_revision()?;
            }
            Ok(next)
        })
    }

    /// Apply a checked edit under the profile settings lock: `modify` sees
    /// the settings re-read inside the lock, so a caller-side revision
    /// check inside it cannot race a concurrent writer between the check
    /// and the save. The save (validate, sync, atomic persist) is the
    /// existing `update_locked` path; a no-change result writes nothing.
    pub fn transact(
        profile: &(impl crate::profile_home::ProfileTarget + ?Sized),
        modify: impl FnOnce(&Self) -> Result<Self>,
    ) -> Result<Self> {
        Self::transact_at(profile, |_, settings| modify(settings))
    }

    /// Pass only the home whose registry and settings are locked to the operation.
    pub(crate) fn transact_at(
        profile: &(impl crate::profile_home::ProfileTarget + ?Sized),
        modify: impl FnOnce(&Path, &Self) -> Result<Self>,
    ) -> Result<Self> {
        let write = profile.lock_for_write()?;
        Self::update_locked(write.root, |settings| modify(write.root, settings))
    }

    fn advance_memory_provider_revision(&mut self) -> Result<()> {
        self.memory_provider_revision = self
            .memory_provider_revision
            .checked_add(1)
            .context("Memory provider revision is exhausted")?;
        Ok(())
    }

    fn update_locked(root: &Path, modify: impl FnOnce(&Self) -> Result<Self>) -> Result<Self> {
        let lock = fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(root.join("agent-settings.lock"))?;
        fs2::FileExt::lock_exclusive(&lock)?;
        let previous = Self::load(root)?;
        let next = modify(&previous)?;
        if next != previous {
            next.save(root)?;
        }
        Ok(next)
    }
    fn save(&self, root: &Path) -> Result<()> {
        self.validate()?;
        let mut file = tempfile::NamedTempFile::new_in(root)?;
        serde_json::to_writer_pretty(&mut file, self)?;
        file.write_all(b"\n")?;
        file.as_file().sync_all()?;
        crate::history::persist_with_retry(file, &root.join("agent-settings.json"))
            .context("Could not save profile settings")?;
        Ok(())
    }
    /// Whether a tool call must wait for the user's answer under the approval mode.
    pub fn needs_approval(&self, name: &str, mutates: bool, external: bool) -> bool {
        if !mercury_policy::current().is_ok_and(|p| !p.approval(name)) {
            return true;
        }
        match self.approval_mode.as_str() {
            "off" => false,
            "smart" => mutates || external || name == "memory",
            _ => true,
        }
    }
    pub fn tool_enabled(&self, name: &str) -> bool {
        if mercury_policy::current()
            .and_then(|p| p.tool(name))
            .is_err()
        {
            return false;
        }
        match name {
            "get_current_time" => self.clock_tools,
            "terminal" | "process_manage" => self.terminal_tools,
            "list_directory"
            | "read_file"
            | "write_file"
            | "patch"
            | "search_files"
            | crate::channel_attachments::TOOL => self.file_tools,
            "skills_list" | "skill_view" | "skill_manage" => self.skill_tools,
            "memory"
            | "memory_query"
            | "refine_query"
            | "traverse_graph"
            | "archive_search"
            | "archive_read"
            | "echo_read"
            | "create_memory"
            | "memory_context_retrieval"
            | "memory_read"
            | "memory_traverse"
            | "list_pins"
            | "pin_anchor"
            | "modify_anchor"
            | "delete_anchor" => self.memory_tool,
            "delegate_task" => true,
            name if name.starts_with("warlock_") && self.warlock_available() => true,
            _ => self.mcp_tools,
        }
    }
    pub fn warlock_available(&self) -> bool {
        cfg!(feature = "warlock")
            && self.file_tools
            && self.warlock.as_ref().is_some_and(|warlock| warlock.enabled)
    }

    pub fn connect_profile_mcp(&self) -> bool {
        self.mcp_tools
            && (!self.external_memory_connector
                || (self.memory_provider == MemoryProvider::External && self.memory_tool))
    }

    pub(crate) fn memory_config(
        &self,
        scheduled: bool,
        native_enrolled: bool,
    ) -> crate::memory::MemoryConfig {
        let notes =
            !scheduled && self.memory_provider.resolve(native_enrolled) == MemoryProvider::Notes;
        crate::memory::MemoryConfig {
            memory_enabled: notes && self.memory_enabled,
            user_profile_enabled: notes && self.user_profile_enabled,
            memory_char_limit: self.memory_char_limit,
            user_char_limit: self.user_char_limit,
        }
    }
    /// Compose the preview of one tool result within the profile's output budget.
    ///
    /// A bounded result keeps both ends of every oversized field, so a failing
    /// command's last diagnostic is not the part the preview drops. The byte
    /// limit applies to the serialized preview, elision markers included, and a
    /// marker names the retained process log only when the result carries a
    /// handle `process_manage` accepts.
    pub(crate) fn bound_tool_result(&self, text: String) -> String {
        let Ok(data) = serde_json::from_str::<serde_json::Value>(&text) else {
            return self
                .preview_text(&text, self.tool_output_bytes, None)
                .unwrap_or(text);
        };
        if text.len() <= self.tool_output_bytes && self.within_limits(&data) {
            return text;
        }
        let hint = log_hint(&data);
        // The keys, the scalars and the JSON syntax keep their bytes; the rest
        // of the budget is split between the text fields by size, so the
        // largest output keeps the largest window.
        let text_bytes = string_bytes(&data);
        let mut available = self.tool_output_bytes.saturating_sub(overhead(&data));
        for _ in 0..8 {
            let encoded = self
                .windowed(&data, available, text_bytes, hint.as_deref())
                .to_string();
            if encoded.len() <= self.tool_output_bytes {
                return encoded;
            }
            // Escaping scales with the text kept and whole lines only move the
            // envelope in line-sized steps, so step below the overrun.
            let over = encoded.len() - self.tool_output_bytes;
            available = available
                .saturating_sub(over + over / 8)
                .saturating_sub(available / 32)
                .saturating_sub(1);
            if available <= PREVIEW_MARKER_BYTES {
                break;
            }
        }
        self.compact(&data, hint.as_deref())
    }
    pub(super) fn within_limits(&self, value: &serde_json::Value) -> bool {
        match value {
            serde_json::Value::String(text) => {
                text.lines().count() <= self.tool_output_lines
                    && text
                        .lines()
                        .all(|line| line.chars().count() <= self.tool_output_line_length)
            }
            serde_json::Value::Array(values) => {
                values.iter().all(|value| self.within_limits(value))
            }
            serde_json::Value::Object(values) => values.iter().all(|(key, value)| {
                // A terminal ID is a continuation handle, even below its 43-character width.
                matches!(key.as_str(), "session_id" | "terminal_id")
                    && value.as_str().is_some_and(crate::herdr::valid_id)
                    || self.within_limits(value)
            }),
            _ => true,
        }
    }
    /// Rewrite every oversized field into a head-and-tail window whose size is
    /// its share of `available`.
    fn windowed(
        &self,
        value: &serde_json::Value,
        available: usize,
        text_bytes: usize,
        hint: Option<&str>,
    ) -> serde_json::Value {
        match value {
            serde_json::Value::String(text) => {
                let share = share_of(text.len(), available, text_bytes, hint);
                self.preview_text(text, share, hint)
                    .map_or_else(|| value.clone(), serde_json::Value::String)
            }
            serde_json::Value::Array(values) => serde_json::Value::Array(
                values
                    .iter()
                    .map(|value| self.windowed(value, available, text_bytes, hint))
                    .collect(),
            ),
            serde_json::Value::Object(values) => serde_json::Value::Object(
                values
                    .iter()
                    .map(|(key, value)| {
                        // A terminal ID is a continuation handle, even below its 43-character width.
                        if matches!(key.as_str(), "session_id" | "terminal_id")
                            && value.as_str().is_some_and(crate::herdr::valid_id)
                        {
                            return (key.clone(), value.clone());
                        }
                        (
                            key.clone(),
                            self.windowed(value, available, text_bytes, hint),
                        )
                    })
                    .collect(),
            ),
            _ => value.clone(),
        }
    }
    /// The visible window over one text field, or `None` when the whole field fits.
    fn preview_text(&self, text: &str, window: usize, hint: Option<&str>) -> Option<String> {
        let lines: Vec<&str> = text.split_inclusive('\n').collect();
        let over_lines = lines.len() > self.tool_output_lines;
        let over_columns = lines
            .iter()
            .any(|line| line.trim_end_matches('\n').chars().count() > self.tool_output_line_length);
        if !over_lines && !over_columns && text.len() <= window {
            return None;
        }
        let hint = hint.map(|hint| format!("; {hint}")).unwrap_or_default();
        let budget = window.saturating_sub(PREVIEW_MARKER_BYTES + hint.len());
        // The end of the output carries the diagnostic and the start its
        // provenance, so the window is split instead of truncated at the head.
        let tail_cap = if over_lines {
            (self.tool_output_lines / PREVIEW_TAIL_SHARE).max(1)
        } else {
            usize::MAX
        };
        // The marker takes a line of its own below the configured line limit.
        let head_cap = if over_lines {
            self.tool_output_lines
                .saturating_sub(tail_cap.min(self.tool_output_lines) + 1)
        } else {
            lines.len()
        };
        let tail_budget = budget / PREVIEW_TAIL_SHARE;
        let head_budget = budget - tail_budget;
        let (mut head, mut kept) = (String::new(), 0);
        for line in lines.iter().take(head_cap.min(lines.len())) {
            let line = clip_line(line, self.tool_output_line_length);
            if head.len() + line.len() > head_budget {
                break;
            }
            head.push_str(&line);
            kept += 1;
        }
        let (mut tail, mut kept_tail) = (String::new(), 0);
        for line in lines.iter().rev().take(tail_cap.min(lines.len() - kept)) {
            let line = clip_line(line, self.tool_output_line_length);
            if tail.len() + line.len() > tail_budget {
                break;
            }
            tail.insert_str(0, &line);
            kept_tail += 1;
        }
        // The end of the field carries the diagnostic, so it keeps whatever the head
        // did not use — the whole window when no whole line fits in the head's share.
        let room = if head.is_empty() { budget } else { tail_budget };
        if tail.is_empty() && text.len().saturating_sub(head.len()) > room {
            tail = tail_of(text, room).to_owned();
        }
        let omitted = text.len().saturating_sub(head.len() + tail.len());
        let skipped = lines.len() - kept - kept_tail;
        let mut marker = String::new();
        if !head.is_empty() && !head.ends_with('\n') {
            marker.push('\n');
        }
        marker.push_str(&format!("[… {omitted} bytes"));
        match skipped {
            0 => {}
            skipped => marker.push_str(&format!(" ({skipped} of {} lines)", lines.len())),
        }
        marker.push_str(" omitted");
        marker.push_str(&hint);
        marker.push_str(" …]\n");
        let preview = format!("{head}{marker}{tail}");
        // A marker longer than the field it replaces hides more than it shows.
        if preview.len() >= text.len() {
            return None;
        }
        Some(preview)
    }
    /// A budget too small for per-field windows still keeps the identity, the
    /// exit status and the head of the largest text field, and says what it cut.
    fn compact(&self, data: &serde_json::Value, hint: Option<&str>) -> String {
        let mut object = serde_json::Map::new();
        for (key, value) in data.as_object().into_iter().flatten() {
            match value {
                // The handles and cursors a follow-up call needs keep their bytes.
                serde_json::Value::String(_)
                    if matches!(key.as_str(), "session_id" | "terminal_id") =>
                {
                    object.insert(key.clone(), value.clone());
                }
                // Text lives in `output` and containers are searched for it, so
                // cloning either would spend the budget twice.
                serde_json::Value::String(_)
                | serde_json::Value::Array(_)
                | serde_json::Value::Object(_) => {}
                _ => {
                    object.insert(key.clone(), value.clone());
                }
            }
        }
        object.insert("truncated".into(), serde_json::Value::Bool(true));
        let text = largest_text(data);
        let mut room = self
            .tool_output_bytes
            .saturating_sub(serde_json::Value::Object(object.clone()).to_string().len());
        for _ in 0..8 {
            let mut candidate = object.clone();
            let preview = self
                .preview_text(&text, room, hint)
                .unwrap_or_else(|| head_of(&text, room).to_owned());
            candidate.insert("output".into(), serde_json::Value::String(preview));
            let encoded = serde_json::Value::Object(candidate).to_string();
            if encoded.len() <= self.tool_output_bytes {
                return encoded;
            }
            // A quote or a backslash costs two bytes, so the window is scaled by
            // how far the serialized envelope overshot rather than stepped below it.
            room = room
                .saturating_mul(self.tool_output_bytes)
                .checked_div(encoded.len())
                .unwrap_or_default()
                .saturating_sub(1);
        }
        // No window fits beside the scalars: keep the handles and say the rest went.
        object.insert("output".into(), serde_json::Value::String(String::new()));
        serde_json::Value::Object(object).to_string()
    }
}

/// Bytes a mid-field elision marker adds beyond the counts it interpolates.
const PREVIEW_MARKER_BYTES: usize = 128;
/// The share of a window kept for the end of the output.
const PREVIEW_TAIL_SHARE: usize = 5;

/// One field's share of the room left for text, never less than its marker.
fn share_of(length: usize, available: usize, text_bytes: usize, hint: Option<&str>) -> usize {
    let marker = PREVIEW_MARKER_BYTES + hint.map_or(0, str::len);
    available
        .saturating_mul(length)
        .checked_div(text_bytes)
        .unwrap_or_default()
        .max(marker)
}

/// Bytes every string in a value holds: the denominator of the shares.
fn string_bytes(value: &serde_json::Value) -> usize {
    match value {
        serde_json::Value::String(text) => text.len(),
        serde_json::Value::Array(values) => values.iter().map(string_bytes).sum(),
        serde_json::Value::Object(values) => values.values().map(string_bytes).sum(),
        _ => 0,
    }
}

/// The serialized envelope with every string emptied: the bytes no window can use.
fn overhead(value: &serde_json::Value) -> usize {
    fn blank(value: &serde_json::Value) -> serde_json::Value {
        match value {
            serde_json::Value::String(_) => String::new().into(),
            serde_json::Value::Array(values) => values.iter().map(blank).collect::<Vec<_>>().into(),
            serde_json::Value::Object(values) => values
                .iter()
                .map(|(key, value)| (key.clone(), blank(value)))
                .collect::<serde_json::Map<_, _>>()
                .into(),
            _ => value.clone(),
        }
    }
    blank(value).to_string().len()
}

/// One line within the profile's character limit, both of its ends kept.
fn clip_line(line: &str, columns: usize) -> String {
    let body = line.trim_end_matches('\n');
    if body.chars().count() <= columns {
        return line.to_owned();
    }
    let keep = columns.saturating_sub(1);
    let head: String = body.chars().take(keep * 3 / 4).collect();
    let tail: String = body
        .chars()
        .rev()
        .take(keep - keep * 3 / 4)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    format!(
        "{head}…{tail}{}",
        if line.ends_with('\n') { "\n" } else { "" }
    )
}

/// The first `bytes` of `text`, never inside a character.
fn head_of(text: &str, bytes: usize) -> &str {
    let end = text
        .char_indices()
        .map(|(index, ch)| index + ch.len_utf8())
        .take_while(|&end| end <= bytes)
        .last()
        .unwrap_or_default();
    &text[..end]
}

/// The last `bytes` of `text`, never inside a character.
fn tail_of(text: &str, bytes: usize) -> &str {
    let start = text
        .char_indices()
        .map(|(index, _)| index)
        .find(|&index| text.len() - index <= bytes)
        .unwrap_or(text.len());
    &text[start..]
}

/// Name the retained process log only when the result carries a handle
/// `process_manage` accepts and an outcome that exists to page. A terminal
/// result is committed to its receipt before it is returned, so the handle is
/// the evidence that the log survived the result.
fn log_hint(data: &serde_json::Value) -> Option<String> {
    let id = data.get("session_id")?.as_str()?;
    let handle = id
        .strip_prefix("proc_")
        .is_some_and(|token| token.len() == 24 && token.bytes().all(|b| b.is_ascii_hexdigit()))
        || crate::herdr::valid_id(id);
    if !handle || data.get("status").and_then(serde_json::Value::as_str) == Some("unknown") {
        return None;
    }
    Some(format!(
        "read the retained output with process_manage {{\"action\":\"log\",\"session_id\":\"{id}\"}}"
    ))
}

/// The longest string anywhere in a result: the output worth keeping.
fn largest_text(value: &serde_json::Value) -> String {
    match value {
        serde_json::Value::String(text) => text.clone(),
        serde_json::Value::Array(values) => values
            .iter()
            .map(largest_text)
            .max_by_key(String::len)
            .unwrap_or_default(),
        serde_json::Value::Object(values) => values
            .values()
            .map(largest_text)
            .max_by_key(String::len)
            .unwrap_or_default(),
        _ => String::new(),
    }
}

#[cfg(test)]
mod memory_provider_tests;

#[cfg(test)]
mod approval_tests {
    use super::*;
    #[test]
    fn the_former_iteration_limit_is_replaced_only_where_it_was_the_default() {
        let root = tempfile::tempdir().unwrap();
        let write =
            |text: &str| std::fs::write(root.path().join("agent-settings.json"), text).unwrap();
        write(r#"{"max_turns":8}"#);
        assert_eq!(ProfileSettings::load(root.path()).unwrap().max_turns, 90);
        write(r#"{"max_turns":20}"#);
        assert_eq!(ProfileSettings::load(root.path()).unwrap().max_turns, 20);
        let chosen = serde_json::json!({"max_turns":8});
        ProfileSettings::update(root.path(), chosen.as_object().unwrap()).unwrap();
        assert_eq!(ProfileSettings::load(root.path()).unwrap().max_turns, 8);
    }
    #[test]
    fn approval_modes() {
        let mut s = ProfileSettings::default();
        assert_eq!(s.approval_mode, "smart");
        assert!(!s.needs_approval("read_file", false, false));
        assert!(s.needs_approval("write_file", true, false));
        assert!(s.needs_approval("remote_tool", false, true));
        assert!(s.needs_approval("memory", false, false));
        s.approval_mode = "manual".into();
        assert!(s.needs_approval("get_current_time", false, false));
        s.approval_mode = "off".into();
        assert!(!s.needs_approval("write_file", true, true));
        s.approval_mode = "sometimes".into();
        assert!(s.validate().is_err());
    }
}
#[cfg(test)]
mod tool_result_preview_tests;

#[cfg(test)]
mod mcp_tool_filter_tests {
    use super::*;

    #[test]
    fn patterns_match_whole_names() {
        for (pattern, name, matches) in [
            ("delete_*", "delete_file", true),
            ("delete_*", "undelete_file", false),
            ("*_file", "read_file", true),
            ("read_?ile", "read_file", true),
            ("read", "read_file", false),
            ("*", "anything", true),
            ("a*b*c", "aXbYc", true),
            ("a*b*c", "aXbY", false),
            ("*ab", "aaab", true),
            ("*ab", "aaa", false),
            ("read_?ile", "read_ile", false),
            ("read_*", "read_", true),
        ] {
            let filter = McpToolFilter {
                include: Some(vec![pattern.into()]),
                exclude: vec![],
            };
            assert_eq!(filter.allows(name), matches, "{pattern} {name}");
        }
    }

    #[test]
    fn an_empty_or_oversized_filter_is_refused() {
        let filter = |include: Option<Vec<&str>>, exclude: Vec<&str>| McpToolFilter {
            include: include.map(|names| names.into_iter().map(str::to_owned).collect()),
            exclude: exclude.into_iter().map(str::to_owned).collect(),
        };
        assert!(filter(None, vec![" "]).validate().is_err());
        assert!(filter(None, vec!["x"; 257]).validate().is_err());
        assert!(filter(Some(vec![]), vec!["write_*"]).validate().is_ok());
        assert!(!filter(Some(vec![]), vec![]).allows("read_file"));
        assert!(filter(None, vec![]).allows("read_file"));
    }
}
