//! Profile-owned activations of the embedded Python plugin host.
use super::{
    Fault, InstallationLock, Installed, RefusedPlugin, StartupBusy, config, config_schema, connect_mcp, dir, installed,
    legacy, lock_plugin_startup, prefix, python_host, python_packages, stays_stopped, valid_name, yaml_field,
    provenance::{PluginAdmission, ProvenanceState, provenance_status},
};
use crate::{
    Config, inference::ProviderRoute,
    mcp::{Mcp, Stdio},
    plugin_worker::{GuardOff, StalePackages, Worker, WorkerAdmission},
    settings::{MemoryProvider, ProfileSettings},
};
use anyhow::{Context, Result, ensure};
use futures_util::{StreamExt, stream};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
    sync::{Arc, atomic::{AtomicBool, Ordering}},
    time::{Duration, Instant},
};
use tokio::sync::{Mutex, OnceCell};
use tokio_util::sync::CancellationToken;
#[cfg(test)]
use tokio::sync::Notify;

#[derive(Clone, Deserialize, Serialize)]
pub struct PluginCommand {
    pub name: String,
    pub description: String,
    #[serde(default)]
    pub args_hint: String,
    pub argument_mode: Option<String>,
}

pub struct PluginStatus {
    pub id: String,
    pub title: String,
    pub commands: Vec<PluginCommand>,
    pub provider: Option<String>,
    pub issue: Option<String>,
    pub unsupported: Vec<String>,
    pub report: Vec<String>, // legacy: what does not work, why, and what is missing
    pub contributions: Vec<PluginContribution>,
    pub handle: Option<PythonPlugin>,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ContributionKind {
    Tool,
    Command,
    Hook,
    Provider,
    Platform,
    ContextReference,
    SystemPromptSection,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct PluginContribution {
    pub kind: ContributionKind,
    pub key: String,
}

impl PluginStatus {
    pub fn contribution_catalog(&self) -> Vec<Value> {
        self.contributions.iter().map(|entry| {
            let activation = match entry.kind {
                ContributionKind::Tool | ContributionKind::ContextReference | ContributionKind::SystemPromptSection => "next_session",
                ContributionKind::Provider | ContributionKind::Platform => "reload",
                ContributionKind::Command | ContributionKind::Hook => "now",
            };
            json!({"owner":self.id,"kind":entry.kind,"key":entry.key,"activation":activation})
        }).collect()
    }
}

#[cfg(test)]
mod contribution_catalog_tests {
    use super::*;

    #[test]
    fn catalog_reports_owner_kind_and_activation_for_each_registration() {
        use ContributionKind::*;
        let types = [
            (Tool, "tool", "next_session"),
            (Command, "command", "now"),
            (Hook, "hook", "now"),
            (Provider, "provider", "reload"),
            (Platform, "platform", "reload"),
            (ContextReference, "context_reference", "next_session"),
            (SystemPromptSection, "system_prompt_section", "next_session"),
        ];
        let status = PluginStatus {
            id: "fixture".into(), title: "Fixture".into(), commands: vec![], provider: None,
            issue: None, unsupported: vec![], report: vec![], handle: None, // legacy: `report`
            contributions: types.iter().map(|&(kind, key, _)| PluginContribution { kind, key: key.into() }).collect(),
        };
        let expected: Vec<_> = types.into_iter().map(|(_, kind, activation)| {
            json!({"owner":"fixture","kind":kind,"key":kind,"activation":activation})
        }).collect();
        assert_eq!(status.contribution_catalog(), expected);
    }
}

#[derive(Clone, Default, Deserialize)]
struct Registration {
    #[serde(default)]
    commands: Vec<PluginCommand>,
    provider: Option<String>,
    #[serde(default)]
    unsupported: Vec<String>,
    #[serde(default)]
    contributions: Vec<DeclaredContribution>,
    // legacy: the lines of the host about parts that do not run, and its word for the chat warning
    #[serde(default)]
    report: Vec<String>,
    #[serde(default)]
    state: String,
}

#[derive(Clone, Deserialize)]
struct DeclaredContribution {
    kind: String,
    key: String,
}

impl Registration {
    fn into_catalog(self) -> (Vec<PluginContribution>, Vec<String>) {
        let mut unsupported = self.unsupported;
        let mut known = Vec::new();
        for entry in self.contributions {
            match ContributionKind::deserialize(Value::String(entry.kind.clone())) {
                Ok(kind) => known.push(PluginContribution { kind, key: entry.key }),
                Err(_) => {
                    let label = format!("contribution:{}", entry.kind);
                    if !unsupported.contains(&label) {
                        unsupported.push(label);
                    }
                }
            }
        }
        (known, unsupported)
    }
}

#[test]
fn registration_reports_unrecognized_parts_and_rejects_malformed_kinds() {
    let parse = |kind: Value| serde_json::from_value::<Registration>(json!({
        "contributions": [{"kind":kind, "key":"x"}]
    }));
    assert!(parse(json!(42)).is_err());
    let (known, unsupported) = parse(json!("new_kind")).unwrap().into_catalog();
    assert!(known.is_empty());
    assert_eq!(unsupported, ["contribution:new_kind"]);
}

#[derive(Clone)]
pub struct PythonPlugin(Arc<Activation>, Option<ProviderRoute>);

impl PythonPlugin {
    pub fn id(&self) -> &str {
        &self.0.id
    }

    pub fn same_activation(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }

    pub(crate) fn memory_tool_owner(&self, selection_revision: u64) -> String {
        crate::prompt_snapshot::identity(&[
            "Python memory", self.id(), &self.0.key.sha, &self.0.key.revision.to_string(),
            &selection_revision.to_string(),
        ])
    }

    pub fn for_chat(&self, chat: Config) -> Self { self.for_route(ProviderRoute::new(chat, None)) }

    pub fn for_route(&self, chat: ProviderRoute) -> Self { Self(self.0.clone(), Some(chat)) }

    pub(crate) fn follow_active_route(&self) -> Self { Self(self.0.clone(), None) }

    pub(crate) fn contribution_owner(&self) -> String {
        let revision = &self.0.key;
        let configuration = serde_json::to_string(&revision.env)
            .expect("plugin environment contains strings");
        crate::prompt_snapshot::identity(&[
            "plugin contributions", self.id(), &revision.sha, &revision.revision.to_string(),
            revision.python_package_generation.as_deref().unwrap_or_default(), &configuration,
        ])
    }

    /// Associate nested inference with the session that issued a callback.
    pub async fn request_for_chat(&self, chat: Config, method: &str, params: Value) -> Result<Value> {
        self.for_chat(chat).request(method, params).await
    }

    pub async fn request(&self, method: &str, params: Value) -> Result<Value> {
        ensure!(self.0.active.load(Ordering::Acquire), "Plugin activation has ended");
        let result = self.0.running.get().context("Plugin activation is still starting")?;
        let running = result.as_ref().map_err(|error| anyhow::anyhow!("{error}"))?;
        let request = running.worker.request(method, params);
        match &self.1 {
            Some(chat) => crate::plugin_worker::scope_route(chat.clone(), request).await,
            None => request.await,
        }
    }
}

#[derive(Clone)]
pub struct PythonMemory {
    pub plugin: PythonPlugin,
    pub session_id: String,
    pub selection_revision: u64,
}

/// What a test runs when a plugin start has failed, with that plugin's name.
#[cfg(test)]
type StartFailed = Box<dyn Fn(&str) + Send + Sync>;

pub struct PluginRuntime {
    root: PathBuf,
    profile_identity: Option<String>,
    name: String,
    chat: Option<ProviderRoute>,
    activations: Mutex<ActivationRegistry>,
    /// The id and commit of each plugin that failed to start after the host saw its check of tool calls, or a request
    /// for the upstream SDK. A later start can fail before that: the plugin can install the check one time and remember
    /// it in a file.
    guards_off: Mutex<BTreeSet<(String, String)>>,
    closed: AtomicBool,
    /// Tests name their own installed agent here; a build otherwise looks it up on this machine.
    #[cfg(test)]
    pub(super) test_upstream: std::sync::OnceLock<(PathBuf, PathBuf)>,
    /// Runs when a plugin start has failed, before anything acts on the failure.
    #[cfg(test)]
    pub(super) test_start_failed: std::sync::OnceLock<StartFailed>,
}

// Connector refreshes and plugin startup belong to the profile that opened the runtime.
impl crate::profile_home::ProfileTarget for PluginRuntime {
    fn lock_for_write(&self) -> Result<crate::profile_home::ProfileWrite<'_>> {
        lock_runtime_profile(&self.root, self.profile_identity.as_deref())
    }
}

fn lock_runtime_profile<'a>(root: &'a Path, identity: Option<&'a str>) -> Result<crate::profile_home::ProfileWrite<'a>> {
    use crate::profile_home::{self, ProfileTarget, ProfileWrite};
    if !profile_home::is_named_home(root) {
        return root.lock_for_write();
    }
    ProfileWrite::named(root, identity)
}

/// Session identity used by local plugin commands and the tool callbacks they control.
pub fn local_session_key(profile_name: &str, session_id: &str) -> String {
    let profile = match profile_name {
        "default" => "main",
        "main" => "main~",
        other => other,
    };
    format!("agent:{profile}:local:dm:{session_id}")
}

#[derive(Default)]
struct ActivationRegistry {
    active: BTreeMap<String, Arc<Activation>>,
    retired: Vec<Arc<Activation>>,
}

#[derive(PartialEq)]
struct Revision {
    sha: String,
    revision: u64,
    python_package_generation: Option<String>,
    env: Vec<(String, String)>,
}

impl Revision {
    fn read(root: &Path, installed: &Installed) -> Self {
        Self {
            sha: installed.sha.clone(),
            revision: installed.revision,
            python_package_generation: installed.python_package_generation.clone(),
            env: python_env(root, &installed.name),
        }
    }
}

struct Activation {
    id: String,
    key: Revision,
    exclusive: bool,
    admission: PluginAdmission,
    active: AtomicBool,
    allow_unload: AtomicBool,
    created: Instant,
    running: OnceCell<Result<Running, anyhow::Error>>,
    lifecycle: Mutex<()>,
    worker: Mutex<Option<Worker>>,
    startup_cancel: CancellationToken,
    #[cfg(test)]
    test_start_gate: Option<Arc<Notify>>,
    #[cfg(test)]
    test_unload_gate: Option<(Arc<Notify>, Arc<Notify>)>,
}

struct Running {
    worker: Worker,
    connection: Mcp,
    described: Mutex<Registration>,
}

impl Running {
    /// A worker that is busy in a callback keeps its last known registrations.
    async fn describe(&self) -> Result<Registration> {
        let request = self.worker.request("hermes/describe", json!({}));
        let described = tokio::time::timeout(Duration::from_secs(5), request).await;
        self.worker.check_admission()?;
        match described {
            Ok(reply) => {
                let registration: Registration = serde_json::from_value(reply?).context("Invalid plugin registration")?;
                *self.described.lock().await = registration.clone();
                Ok(registration)
            }
            Err(_) => Ok(self.described.lock().await.clone()),
        }
    }

    /// legacy: this turn's connection, as `plugin_view` gives it, and what the chat hears about a plugin that is on. The
    /// description never takes the connection away: without an answer the last one counts.
    async fn turn_view(&self) -> (Option<Mcp>, Option<Fault>) {
        let (view, described) = tokio::join!(self.connection.plugin_view(), self.describe());
        let state = match described {
            Ok(registration) => registration.state,
            Err(_) => self.described.lock().await.state.clone(),
        };
        let fault = view.as_ref().and_then(|_| legacy::fault(&state));
        (view, fault)
    }
}

struct Candidate {
    installed: Installed,
    exclusive: bool,
    policy_issue: Option<String>,
    activation: Option<Arc<Activation>>,
}

impl PluginRuntime {
    pub fn new(root: PathBuf, chat: Option<Config>) -> Arc<Self> {
        let name = root.parent().and_then(Path::file_name)
            .filter(|part| *part == "profiles")
            .and_then(|_| root.file_name()).and_then(|name| name.to_str())
            .unwrap_or("default").to_owned();
        Self::for_profile(root, name, chat)
    }

    pub fn new_route(root: PathBuf, chat: Option<ProviderRoute>) -> Arc<Self> {
        let name = root.parent().and_then(Path::file_name)
            .filter(|part| *part == "profiles")
            .and_then(|_| root.file_name()).and_then(|name| name.to_str())
            .unwrap_or("default").to_owned();
        Self::for_profile_route(root, name, chat)
    }

    pub fn for_profile(root: PathBuf, name: String, chat: Option<Config>) -> Arc<Self> {
        Self::for_profile_route(root, name, chat.map(|config| ProviderRoute::new(config, None)))
    }

    fn for_profile_route(root: PathBuf, name: String, chat: Option<ProviderRoute>) -> Arc<Self> {
        Arc::new(Self {
            // Missing or unreadable IDs fail closed for named-profile writes.
            profile_identity: crate::profile_home::identity(&root).ok().flatten(),
            root,
            name,
            chat,
            activations: Mutex::new(ActivationRegistry::default()),
            guards_off: Mutex::default(),
            closed: AtomicBool::new(false),
            #[cfg(test)]
            test_upstream: Default::default(),
            #[cfg(test)]
            test_start_failed: Default::default(),
        })
    }

    async fn reconcile(&self) -> Vec<Candidate> {
        let mut registry = self.activations.lock().await;
        if self.closed.load(Ordering::Acquire) {
            return Vec::new();
        }
        let active = &mut registry.active;
        // A file that cannot be read right now says nothing about what is installed. Keep the
        // running plugins instead of ending their sessions.
        let (Ok(listed), Ok(settings)) = (installed(&self.root), ProfileSettings::load(&self.root)) else {
            return Vec::new();
        };
        let selected = match settings.memory_provider {
            MemoryProvider::Plugin(id) => Some(id),
            _ => None,
        };
        let mut present = BTreeSet::new();
        let mut blocked = BTreeSet::new();
        let mut retired = Vec::new();
        let mut candidates = Vec::new();
        let root = self.root.clone();
        let Ok(verified) = tokio::task::spawn_blocking(move || {
            listed.into_iter().filter(|plugin| valid_name(&plugin.name) && plugin.servers.iter().any(|kind| kind == "python")).map(|plugin| {
                let provenance = provenance_status(&root, &plugin);
                (plugin, provenance)
            }).collect::<Vec<_>>()
        }).await else {
            return Vec::new();
        };
        if self.closed.load(Ordering::Acquire) {
            return Vec::new();
        }
        for (installed, provenance) in verified {
            let id = installed.name.clone();
            let policy_issue = (!matches!(provenance.state, ProvenanceState::Trusted))
                .then(|| provenance.reason.unwrap_or_else(|| "Plugin provenance could not be verified".into()));
            if policy_issue.is_some() {
                blocked.insert(id.clone());
            }
            let plugin_root = dir(&self.root).join(&id);
            let exclusive = policy_issue.is_none() && ["plugin.yaml", "plugin.yml"].iter().find_map(|file| {
                fs::read_to_string(plugin_root.join(file)).ok()
            }).is_some_and(|manifest| yaml_field(&manifest, "kind") == "exclusive");
            let activation = if policy_issue.is_none() && installed.enabled && (!exclusive || selected.as_ref() == Some(&id)) {
                present.insert(id.clone());
                let key = Revision::read(&self.root, &installed);
                let reusable = active.get(&id).filter(|slot| {
                    slot.key == key && slot.admission.check().is_ok() && slot.reusable()
                }).cloned();
                Some(reusable.unwrap_or_else(|| {
                    let activation = Arc::new(Activation {
                        id: id.clone(),
                        key,
                        exclusive,
                        admission: PluginAdmission::new(&self.root, &installed),
                        active: true.into(),
                        allow_unload: true.into(),
                        created: Instant::now(),
                        running: OnceCell::new(),
                        lifecycle: Mutex::new(()),
                        worker: Mutex::new(None),
                        startup_cancel: CancellationToken::new(),
                        #[cfg(test)]
                        test_start_gate: None,
                        #[cfg(test)]
                        test_unload_gate: None,
                    });
                    if let Some(previous) = active.insert(id.clone(), activation.clone()) {
                        retired.push(previous);
                    }
                    activation
                }))
            } else {
                None
            };
            candidates.push(Candidate { installed, exclusive, policy_issue, activation });
        }
        active.retain(|id, activation| {
            if present.contains(id) {
                return true;
            }
            retired.push(activation.clone());
            false
        });
        for slot in &retired {
            if blocked.contains(&slot.id) {
                slot.allow_unload.store(false, Ordering::Release);
            }
            slot.revoke();
        }
        registry.retired.extend(retired.iter().cloned());
        drop(registry);
        let _ = self.unload_slots(retired).await;
        candidates.sort_by(|a, b| a.installed.name.cmp(&b.installed.name));
        candidates
    }

    /// Stop the workers of plugins that were disabled, replaced or removed.
    pub async fn retire_stale(&self) {
        let mut registry = self.activations.lock().await;
        if registry.active.is_empty() {
            return;
        }
        // A failed index or settings read cannot authorize work or establish an uninstall.
        let (Ok(listed), Ok(settings)) = (installed(&self.root), ProfileSettings::load(&self.root)) else {
            return;
        };
        let mut retired = Vec::new();
        registry.active.retain(|id, slot| {
            let configured = listed.iter().any(|plugin| {
                plugin.name == *id
                    && plugin.enabled
                    && (!slot.exclusive || settings.memory_provider == MemoryProvider::Plugin(id.clone()))
                    && slot.key == Revision::read(&self.root, plugin)
            });
            if configured {
                if slot.admission.check().is_ok() {
                    return true;
                }
                // Current configuration with unreadable or denied policy cannot run cleanup code.
                slot.allow_unload.store(false, Ordering::Release);
            }
            slot.revoke();
            retired.push(slot.clone());
            false
        });
        registry.retired.extend(retired.iter().cloned());
        drop(registry);
        let _ = self.unload_slots(retired).await;
    }

    pub async fn is_current(&self, plugin: &PythonPlugin) -> bool {
        self.retire_stale().await;
        self.activations.lock().await.active.get(plugin.id()).is_some_and(|slot| {
            Arc::ptr_eq(slot, &plugin.0) && slot.admission.check().is_ok()
        })
    }

    pub async fn inventory(&self) -> Vec<PluginStatus> {
        stream::iter(self.reconcile().await).map(|candidate| async move {
            let installed = candidate.installed;
            let mut status = PluginStatus {
                id: installed.name,
                title: installed.title,
                commands: vec![],
                provider: None,
                issue: candidate.policy_issue.or_else(|| (!installed.enabled).then(|| "Plugin is disabled".into())),
                unsupported: vec![],
                report: vec![], // legacy
                contributions: vec![],
                handle: None,
            };
            if candidate.exclusive {
                status.provider = Some(status.title.clone());
            }
            if let Some(slot) = candidate.activation {
                let result = async {
                    let running = slot.open(self).await?;
                    running.describe().await
                }.await;
                match result {
                    Ok(mut registration) => {
                        status.commands = std::mem::take(&mut registration.commands);
                        status.provider = registration.provider.take();
                        status.report = std::mem::take(&mut registration.report); // legacy
                        (status.contributions, status.unsupported) = registration.into_catalog();
                        status.handle = Some(PythonPlugin(slot, None));
                    }
                    Err(error) => status.issue = Some(error.to_string()),
                }
            }
            status
        }).buffered(4).collect().await
    }

    pub(crate) fn callback_context(&self, id: &str, workspace: &Path, scope: &str) -> Arc<Value> {
        let platform = match scope {
            "child" => "delegate",
            "scheduled" => "cron",
            _ if scope.starts_with("channel") => "channel",
            _ => "local",
        };
        Arc::new(serde_json::json!({
            "session_id": id, "session_key": local_session_key(&self.name, id),
            "cwd": workspace, "platform": platform,
        }))
    }

    pub(crate) async fn tool_connections(&self) -> (Vec<Mcp>, Vec<String>, Vec<RefusedPlugin>) {
        let candidates = self.reconcile().await;
        // Python plugin tools keep their prefix (a running worker cannot be renamed), so servers
        // avoid it: no two tools may share a name.
        let reserved = candidates.iter().filter(|candidate| candidate.activation.is_some()).map(|candidate| prefix(&candidate.installed.name)).collect();
        let (mut live, mut errors) = connect_mcp(self, &self.root, reserved).await;
        let mut refused = Vec::new();
        for candidate in candidates {
            if let Some(issue) = candidate.policy_issue
                && candidate.installed.enabled && candidate.installed.servers.iter().any(|kind| kind == "python")
            {
                errors.push(format!("{}: {issue}", candidate.installed.title));
                // An install can replace the files between the record and the check: only a check under the lock counts.
                let (root, id) = (self.root.clone(), candidate.installed.name.clone());
                if tokio::task::spawn_blocking(move || stays_stopped(&root, &id)).await.unwrap_or(false) {
                    refused.push(RefusedPlugin::new(&candidate.installed, Fault::CheckFailed));
                }
            }
            let Some(slot) = candidate.activation else { continue };
            let connection = match slot.open(self).await {
                Ok(running) => {
                    let (view, fault) = running.turn_view().await; // legacy: `plugin_view` of the connection before
                    if let Some(reason) = running.worker.guard_off() {
                        errors.push(format!("{}: {reason}", candidate.installed.title));
                        refused.push(RefusedPlugin::new(&candidate.installed, Fault::GuardOff));
                        None
                    } else {
                        refused.extend(fault.map(|fault| RefusedPlugin::new(&candidate.installed, fault))); // legacy
                        view
                    }
                }
                // The installed agent would serve these tools without the plugin's hooks.
                Err(error) if !candidate.exclusive && error.is::<StalePackages>() => {
                    errors.push(format!("{}: {error}", candidate.installed.title));
                    refused.push(RefusedPlugin::new(&candidate.installed, Fault::OldPackages));
                    None
                }
                // A busy lock means that nothing checked the packages: no bridge either.
                Err(error) if !candidate.exclusive && !error.is::<StartupBusy>() && slot.admission.check().is_ok() => {
                    // The agent would run the plugin's tools without its check.
                    let guard_off = self.guards_off.lock().await.contains(&slot.commit());
                    let bridge = if guard_off { Err(anyhow::anyhow!("an installed agent could run it without its check of tool calls")) } else { slot.bridge(self).await };
                    match bridge {
                        Ok(bridge) => Some(bridge),
                        Err(bridge) => {
                            errors.push(format!("{}: {error}; {bridge}", candidate.installed.title));
                            // It can have a guard, and nothing that failed to load can tell.
                            refused.push(RefusedPlugin::new(&candidate.installed, Fault::NotLoaded));
                            None
                        }
                    }
                }
                Err(error) => {
                    errors.push(format!("{}: {error}", candidate.installed.title));
                    None
                }
            };
            if let Some(connection) = connection {
                let plugin = candidate.installed;
                let exclusive = candidate.exclusive;
                let stamp = super::tool_config_stamp(&self.root, &plugin.name).ok();
                let owner = super::tool_owner(&plugin.name, "python", &plugin.sha, plugin.revision,
                    stamp.as_ref().and_then(|expected| expected.as_deref()));
                live.push(connection.bound(&self.root, owner, move |root, settings| {
                    slot.active.load(Ordering::Acquire)
                        && super::tool_install_is_current(root, &plugin)
                        && stamp.as_ref().is_some_and(|expected| {
                            super::tool_config_stamp(root, &plugin.name).is_ok_and(|actual| actual == *expected)
                        })
                        && python_env(root, &plugin.name) == slot.key.env
                        && (!exclusive || matches!(&settings.memory_provider, MemoryProvider::Plugin(id) if id == &plugin.name))
                }));
            }
        }
        (live, errors, refused)
    }

    /// The installed upstream agent: its interpreter and its folder. legacy: a function because two places ask.
    fn installed_agent(&self) -> Option<(PathBuf, PathBuf)> {
        let upstream = super::upstream_python();
        #[cfg(test)]
        let upstream = self.test_upstream.get().cloned().or(upstream);
        upstream
    }

    pub async fn unload(&self) {
        let _ = self.unload_all().await;
    }

    /// Permanently closes this profile's embedded Python workers. Stale runtime
    /// and activation handles cannot start another worker after this returns.
    pub async fn close(&self) -> Result<()> {
        self.closed.store(true, Ordering::Release);
        self.unload_all()
            .await
            .context("Could not confirm all embedded Python workers exited")
    }

    async fn unload_all(&self) -> Result<()> {
        let retiring = {
            let mut registry = self.activations.lock().await;
            let slots = std::mem::take(&mut registry.active);
            for slot in slots.values() {
                slot.revoke();
            }
            registry.retired.extend(slots.into_values());
            registry.retired.clone()
        };
        self.unload_slots(retiring).await
    }

    async fn unload_slots(&self, slots: Vec<Arc<Activation>>) -> Result<()> {
        let results = stream::iter(slots)
            .map(|slot| async move {
                let result = slot.unload().await;
                (slot, result)
            })
            .buffer_unordered(4)
            .collect::<Vec<_>>()
            .await;
        let mut first_error = None;
        let mut registry = self.activations.lock().await;
        for (slot, result) in results {
            match result {
                Ok(()) => registry.retired.retain(|candidate| !Arc::ptr_eq(candidate, &slot)),
                Err(error) if first_error.is_none() => first_error = Some(error),
                Err(_) => {}
            }
        }
        first_error.map_or(Ok(()), Err)
    }
}

impl Activation {
    fn reusable(&self) -> bool {
        self.reusable_at(Instant::now())
    }

    /// `now` is an argument so that a test can name the exact end of the failed-start window.
    fn reusable_at(&self, now: Instant) -> bool {
        match self.running.get() {
            Some(Ok(running)) => running.worker.is_live(),
            // A busy lock ends with the other plugin operation, so the next turn tries again.
            Some(Err(error)) => !error.is::<StartupBusy>() && now.saturating_duration_since(self.created) < Duration::from_secs(5),
            None => true,
        }
    }

    fn commit(&self) -> (String, String) {
        (self.id.clone(), self.key.sha.clone())
    }

    async fn open(&self, runtime: &PluginRuntime) -> Result<&Running> {
        let _activation_lifecycle = self.lifecycle.lock().await;
        ensure!(!runtime.closed.load(Ordering::Acquire), "Plugin runtime is closed");
        ensure!(self.active.load(Ordering::Acquire), "Plugin activation has ended");
        if self.running.get().is_some() {
            self.admission.check()?;
        }
        let result = self.running.get_or_init(|| self.start(runtime)).await;
        if matches!(result, Err(error) if error.is::<GuardOff>()) {
            runtime.guards_off.lock().await.insert(self.commit());
        }
        #[cfg(test)]
        if result.is_err() && let Some(then) = runtime.test_start_failed.get() {
            then(&self.id);
        }
        result.as_ref().map_err(load_error)
    }

    async fn lock_packages(
        &self,
        runtime: &PluginRuntime,
        prepare: impl FnOnce(&Path) -> Result<()> + Send + 'static,
    ) -> Result<(InstallationLock, PathBuf)> {
        ensure!(self.active.load(Ordering::Acquire), "Plugin activation has ended");
        let root = runtime.root.clone();
        let identity = runtime.profile_identity.clone();
        let id = self.id.clone();
        let generation = self.key.python_package_generation.clone();
        let admission = self.admission.clone();
        let verify = tokio::task::spawn_blocking(move || -> Result<_> {
            // Take the registry before the installation lock, as publication does.
            // Both the lock file and the host's data may need creating.
            let _write = lock_runtime_profile(&root, identity.as_deref())?;
            let lock = lock_plugin_startup(&root)?;
            admission.verify()?;
            let data = root.join("plugin-data").join(id);
            let packages = python_packages::selected(&data, generation.as_deref())?;
            prepare(&data)?;
            Ok((lock, packages))
        });
        let (lock, packages) = tokio::select! {
            _ = self.startup_cancel.cancelled() => anyhow::bail!("Plugin activation has ended"),
            result = verify => result.context("Could not verify plugin startup artifacts")??,
        };
        ensure!(self.active.load(Ordering::Acquire), "Plugin activation has ended");
        Ok((lock, packages))
    }

    async fn start(&self, runtime: &PluginRuntime) -> Result<Running> {
        ensure!(self.active.load(Ordering::Acquire), "Plugin activation has ended");
        #[cfg(test)]
        if let Some(started) = &self.test_start_gate {
            started.notify_one();
            self.startup_cancel.cancelled().await;
            anyhow::bail!("Plugin activation has ended");
        }
        let mut worker_slot = self.worker.lock().await;
        if let Some(previous) = worker_slot.clone() {
            previous.stop_and_wait().await.context("Could not join an abandoned Python plugin startup")?;
            *worker_slot = None;
        }
        drop(worker_slot); // legacy: `launch` takes it again
        let path = python_host().context("The bundled Python host is unavailable")?;
        let (_installation, packages) = self.lock_packages(runtime, |data| Ok(fs::create_dir_all(data)?)).await?;
        let plugin = dir(&runtime.root).join(&self.id);
        let data = runtime.root.join("plugin-data").join(&self.id);
        let mut env = self.key.env.clone();
        env.extend([
            ("PLUGIN_ROOT".into(), plugin.to_string_lossy().into_owned()),
            ("PLUGIN_DATA".into(), data.to_string_lossy().into_owned()),
            ("HERMES_HOME".into(), runtime.root.to_string_lossy().into_owned()),
            ("HERMES_PROFILE_NAME".into(), runtime.name.clone()),
        ]);
        if runtime.chat.is_some() {
            env.push(("HERMES_PLUGIN_SERVICES".into(), "1".into()));
        }
        let host = Stdio { // legacy: the argument of `Worker::start` before
            command: path.to_string_lossy().into_owned(),
            args: vec!["serve".into(), plugin.to_string_lossy().into_owned(), packages.to_string_lossy().into_owned()],
            env,
            // Windows cannot replace or remove a folder that a running process works in, and
            // this worker outlives the turn: updating the plugin must be able to.
            cwd: data,
            inherit: crate::environment::Inherit::Plugin,
        };
        let agent = runtime.installed_agent().is_some() && !self.exclusive; // legacy: from here to `launch`
        let first_load = Instant::now();
        let error = match self.launch(runtime, legacy::first(host.clone(), agent), Duration::MAX).await {
            Ok(running) => return Ok(running),
            Err(error) => error,
        };
        let Some(offer) = error.downcast_ref::<legacy::SecondLoad>() else { return Err(error) };
        let second = self.launch(runtime, offer.process(host), legacy::time_left(first_load.elapsed())).await;
        second.map_err(|error| offer.failed(error))
    }

    /// Start one host process and wait until it serves the plugin. A process that fails is stopped before this returns.
    /// legacy: the end of `start`, in its own function because an old plugin can need two processes.
    async fn launch(&self, runtime: &PluginRuntime, host: Stdio, limit: Duration) -> Result<Running> {
        let mut worker_slot = self.worker.lock().await;
        let worker = Worker::start(host, runtime.root.clone(), runtime.chat.clone(), Some(WorkerAdmission {
            plugin: self.admission.clone(),
            retired: self.startup_cancel.clone(),
        }))?;
        *worker_slot = Some(worker.clone());
        drop(worker_slot);
        let plugin_prefix = prefix(&self.id);
        let (connection, registration) = match tokio::select! {
            _ = self.startup_cancel.cancelled() => {
                worker.stop_and_wait().await.context("Could not stop a revoked Python plugin startup")?;
                *self.worker.lock().await = None;
                anyhow::bail!("Plugin activation has ended");
            }
            result = tokio::time::timeout(limit, async { // legacy: `limit` is only for the second process
                let connection = Mcp::connect_plugin(worker.clone(), &plugin_prefix).await?;
                let description = worker.request("hermes/describe", json!({})).await?;
                let registration = serde_json::from_value(description).context("Invalid plugin registration")?;
                Ok::<_, anyhow::Error>((connection, registration))
            }) => result.unwrap_or_else(|_| Err(anyhow::anyhow!("The plugin did not start in time"))), // legacy
        } {
            Ok(started) => started,
            Err(error) => {
                // The host can have loaded the plugin, so it gets to run its cleanup. A host whose load failed
                // has run it already and does not run it again.
                self.run_cleanup(&worker).await;
                worker.stop_and_wait().await.context("Could not stop a failed Python plugin startup")?;
                *self.worker.lock().await = None;
                return Err(error);
            }
        };
        if !self.active.load(Ordering::Acquire) {
            worker.stop_and_wait().await.context("Could not stop a retired Python plugin startup")?;
            *self.worker.lock().await = None;
            anyhow::bail!("Plugin activation has ended");
        }
        Ok(Running { worker, connection, described: Mutex::new(registration) })
    }

    async fn bridge(&self, runtime: &PluginRuntime) -> Result<Mcp> {
        let _lifecycle = self.lifecycle.lock().await;
        ensure!(!runtime.closed.load(Ordering::Acquire), "Plugin runtime is closed");
        ensure!(self.active.load(Ordering::Acquire), "Plugin activation has ended");
        let (python, agent) = runtime.installed_agent().context("The installed upstream agent is unavailable")?;
        let (_installation, packages) = self.lock_packages(runtime, super::prepare_python_bridge).await?;
        let plugin = dir(&runtime.root).join(&self.id);
        let data = runtime.root.join("plugin-data").join(&self.id);
        let env = super::bridge_env(&plugin, &data, &self.key.env, (&runtime.root, &runtime.name));
        let args = vec![
            "-I".to_owned(), "-B".to_owned(), data.join(super::BRIDGE_FILE).to_string_lossy().into_owned(),
            agent.to_string_lossy().into_owned(), plugin.to_string_lossy().into_owned(), packages.to_string_lossy().into_owned(),
        ];
        let bridge = Mcp::connect_installed_stdio(
            Stdio { command: python.to_string_lossy().into_owned(), args, env, cwd: plugin, inherit: crate::environment::Inherit::Plugin },
            &prefix(&self.id), self.admission.clone(),
        ).await.context("Installed upstream agent tool bridge failed")?;
        ensure!(!runtime.closed.load(Ordering::Acquire), "Plugin runtime is closed");
        ensure!(self.active.load(Ordering::Acquire), "Plugin activation has ended");
        Ok(bridge)
    }

    /// The plugin's cleanup, while its code may still run. Three seconds, then the caller stops the host.
    async fn run_cleanup(&self, worker: &Worker) {
        if self.allow_unload.load(Ordering::Acquire) {
            let _ = tokio::time::timeout(Duration::from_secs(3), worker.unload()).await;
        }
    }

    fn revoke(&self) {
        self.active.store(false, Ordering::Release);
        self.startup_cancel.cancel();
    }

    async fn unload(&self) -> Result<()> {
        let _lifecycle = self.lifecycle.lock().await;
        #[cfg(test)]
        if let Some((started, resume)) = &self.test_unload_gate {
            started.notify_one();
            resume.notified().await;
        }
        let worker = self.worker.lock().await.clone();
        if let Some(worker) = worker {
            if self.running.get().is_some_and(Result::is_ok) {
                self.run_cleanup(&worker).await;
            }
            worker.stop_and_wait().await?;
            *self.worker.lock().await = None;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;
    use tokio::time::timeout;

    #[test]
    fn callback_platform_tracks_the_turn_scope_without_changing_the_chat() {
        let home = tempdir().unwrap();
        let runtime = PluginRuntime::new(home.path().to_owned(), None);
        for (scope, expected) in [
            ("native", "local"), ("native-bot-chat", "local"), ("child", "delegate"),
            ("scheduled", "cron"), ("channel", "channel"), ("channel-tools", "channel"),
            ("channel-interactive", "channel"), ("channel-questions", "channel"),
        ] {
            let context = runtime.callback_context("chat", home.path(), scope);
            assert_eq!(context["platform"], expected, "{scope}");
            assert_eq!(context["session_key"], "agent:main:local:dm:chat");
        }
    }

    fn activation(id: &str) -> Arc<Activation> {
        Arc::new(Activation {
            id: id.into(),
            exclusive: false,
            admission: PluginAdmission::new(Path::new(""), &Installed { name: id.into(), ..Default::default() }),
            key: Revision {
                sha: "test".into(),
                revision: 0,
                python_package_generation: None,
                env: vec![],
            },
            active: true.into(),
            allow_unload: true.into(),
            created: Instant::now(),
            running: OnceCell::new(),
            lifecycle: Mutex::new(()),
            worker: Mutex::new(None),
            startup_cancel: CancellationToken::new(),
            test_start_gate: None,
            test_unload_gate: None,
        })
    }

    #[test]
    fn a_failed_start_is_kept_for_less_than_five_seconds() {
        let failed = |error: anyhow::Error| {
            let slot = activation("kit");
            assert!(slot.running.set(Err(error)).is_ok());
            slot
        };
        let broken = failed(anyhow::anyhow!("load failed"));
        let kept_at = |age| broken.reusable_at(broken.created + age);
        assert!(kept_at(Duration::ZERO));
        assert!(kept_at(Duration::from_secs(5) - Duration::from_nanos(1)));
        assert!(!kept_at(Duration::from_secs(5)));
        // A busy lock is not kept at all: the next turn starts the plugin again.
        let busy = failed(anyhow::Error::msg(StartupBusy));
        assert!(!busy.reusable_at(busy.created));
        assert!(!busy.reusable());
        assert!(activation("kit").reusable(), "a start that has not run yet is kept");
    }

    #[tokio::test]
    async fn nested_bot_preparation_holds_the_ancestor_rename_lock_until_data_is_ready() {
        use crate::profile_home::ensure_identity;
        let store = tempdir().unwrap();
        let parent = store.path().join("profiles/team");
        let root = parent.join("profiles/worker");
        let checkout = root.join("plugins/kit");
        fs::create_dir_all(&checkout).unwrap();
        ensure_identity(&parent).unwrap();
        ensure_identity(&root).unwrap();
        fs::write(checkout.join("plugin.json"), r#"{"name":"kit"}"#).unwrap();
        let plugin = super::super::stamp_fixture(&root, Installed { name: "kit".into(), enabled: true, ..Default::default() });
        super::super::save(&root, std::slice::from_ref(&plugin)).unwrap();
        let mut slot = activation("kit");
        Arc::get_mut(&mut slot).unwrap().admission = PluginAdmission::new(&root, &plugin);
        let runtime = PluginRuntime::new(root.clone(), None);
        let path = store.path().join("profiles.lock");
        fs::write(&path, b"").unwrap();
        let rename = fs::OpenOptions::new().read(true).write(true).open(&path).unwrap();
        slot.lock_packages(&runtime, move |data| {
            let busy = fs2::FileExt::try_lock_exclusive(&rename).unwrap_err();
            assert_eq!(busy.raw_os_error(), fs2::lock_contended_error().raw_os_error());
            Ok(fs::create_dir_all(data)?)
        }).await.unwrap();
        assert!(root.join("plugin-data/kit").is_dir());
        crate::profile_home::lock_registry(store.path()).unwrap();
    }

    // legacy
    #[cfg(unix)]
    #[tokio::test]
    async fn a_second_process_that_does_not_answer_is_stopped_at_its_limit() {
        let home = tempdir().unwrap();
        let checkout = home.path().join("plugins/kit");
        fs::create_dir_all(&checkout).unwrap();
        fs::write(checkout.join("plugin.json"), r#"{"name":"kit"}"#).unwrap();
        let plugin = super::super::stamp_fixture(home.path(), Installed { name: "kit".into(), enabled: true, ..Default::default() });
        super::super::save(home.path(), std::slice::from_ref(&plugin)).unwrap();
        let mut slot = activation("kit");
        Arc::get_mut(&mut slot).unwrap().admission = PluginAdmission::new(home.path(), &plugin);
        let runtime = PluginRuntime::new(home.path().to_owned(), None);
        let host = Stdio {
            command: "sleep".into(), args: vec!["60".into()], env: vec![], cwd: home.path().to_owned(),
            inherit: crate::environment::Inherit::Plugin,
        };
        let started = timeout(Duration::from_secs(10), slot.launch(&runtime, host, Duration::from_millis(200))).await.unwrap();
        assert_eq!(started.err().unwrap().to_string(), "The plugin did not start in time");
        assert!(slot.worker.lock().await.is_none(), "the process is stopped");
    }

    #[tokio::test]
    async fn replacement_stops_host_preparation_before_opening_the_installation_lock() {
        let home = tempdir().unwrap();
        let profile = super::super::profile_tests::NamedProfile::open(home.path());
        let root = home.path().join("profiles/work");
        let runtime = PluginRuntime::new(root.clone(), None);
        profile.replace();
        fs::create_dir_all(root.join("plugins")).unwrap();
        let result = activation("kit").lock_packages(&runtime, |_| panic!("prepared a retired host")).await;
        assert!(result.err().unwrap().to_string().contains("created again"));
        assert!(!root.join("plugins/.install.lock").exists());
        assert!(!root.join("plugin-data").exists());
    }

    #[tokio::test]
    async fn inventory_blocks_and_retires_an_unverified_installation() {
        let home = tempdir().unwrap();
        super::super::save(home.path(), &[Installed {
            name: "example".into(),
            enabled: true,
            servers: vec!["python".into()],
            ..Default::default()
        }]).unwrap();
        let runtime = PluginRuntime::for_profile(home.path().into(), "test".into(), None);
        let slot = activation("example");
        runtime.activations.lock().await.active.insert(slot.id.clone(), slot.clone());

        let inventory = runtime.inventory().await;
        assert_eq!(inventory.len(), 1);
        assert!(inventory[0].issue.is_some());
        assert!(inventory[0].handle.is_none());
        assert!(inventory[0].provider.is_none());
        assert!(inventory[0].commands.is_empty());
        assert!(!slot.active.load(Ordering::Acquire));
        assert!(!slot.allow_unload.load(Ordering::Acquire));
    }

    #[tokio::test]
    async fn unload_revokes_startup_and_stale_handles_cannot_restart_it() {
        let home = tempdir().unwrap();
        let runtime = PluginRuntime::for_profile(home.path().into(), "test".into(), None);
        let started = Arc::new(Notify::new());
        let slot = Arc::new(Activation {
            test_start_gate: Some(started.clone()),
            ..Arc::try_unwrap(activation("example")).ok().unwrap()
        });
        runtime.activations.lock().await.active.insert(slot.id.clone(), slot.clone());
        let stale = PythonPlugin(slot.clone(), None);

        let opening = {
            let slot = slot.clone();
            let runtime = runtime.clone();
            tokio::spawn(async move { slot.open(&runtime).await.map(|_| ()) })
        };
        started.notified().await;
        let unloading = {
            let runtime = runtime.clone();
            tokio::spawn(async move { runtime.unload().await })
        };
        assert!(timeout(Duration::from_secs(2), opening).await.unwrap().unwrap().is_err());
        unloading.await.unwrap();
        assert!(stale.request("tools/list", json!({})).await.is_err());
        assert!(slot.open(&runtime).await.is_err());
    }

    /// The host gets no request to unload: it answers after that, and the cleanup of the plugin did not run.
    #[tokio::test]
    async fn a_cleanup_that_is_not_allowed_is_not_asked_for() {
        let home = tempdir().unwrap();
        let (plugin, mark) = (home.path().join("kit"), home.path().join("mark"));
        fs::create_dir(&plugin).unwrap();
        let code = format!("def end(): open({mark:?}, 'w').close()\ndef register(ctx): ctx.on_unload(end)\n");
        fs::write(plugin.join("__init__.py"), code).unwrap();
        let host = python_host().expect("build mercury-python-host first (cargo test --workspace builds it)");
        let worker = Worker::start(Stdio {
            command: host.to_string_lossy().into_owned(),
            args: vec!["serve".into(), plugin.to_string_lossy().into_owned()],
            env: vec![],
            cwd: home.path().into(),
            inherit: crate::environment::Inherit::Plugin,
        }, home.path().into(), None, None).unwrap();
        let slot = activation("kit");
        slot.allow_unload.store(false, Ordering::Release);
        slot.run_cleanup(&worker).await;
        worker.request("ping", json!({})).await.expect("the host was asked to unload");
        assert!(!mark.exists(), "the cleanup ran");
        slot.allow_unload.store(true, Ordering::Release);
        slot.run_cleanup(&worker).await;
        assert!(mark.exists(), "the cleanup did not run");
        worker.stop_and_wait().await.unwrap();
    }

    #[tokio::test]
    async fn close_waits_for_a_retirement_already_in_progress() {
        let home = tempdir().unwrap();
        let runtime = PluginRuntime::for_profile(home.path().into(), "test".into(), None);
        let started = Arc::new(Notify::new());
        let resume = Arc::new(Notify::new());
        let mut slot = Arc::try_unwrap(activation("retired")).ok().unwrap();
        slot.active.store(false, Ordering::Release);
        slot.test_unload_gate = Some((started.clone(), resume.clone()));
        runtime.activations.lock().await.retired.push(Arc::new(slot));

        let retiring = {
            let runtime = runtime.clone();
            tokio::spawn(async move { runtime.unload().await })
        };
        timeout(Duration::from_secs(10), started.notified()).await.expect("the retirement does not unload the plugin");
        let closing = {
            let runtime = runtime.clone();
            tokio::spawn(async move { runtime.close().await })
        };
        tokio::task::yield_now().await;
        assert!(!closing.is_finished(), "close must wait for the retirement lock");

        resume.notify_one();
        resume.notify_one();
        retiring.await.unwrap();
        closing.await.unwrap().unwrap();
        assert!(runtime.closed.load(Ordering::Acquire));
    }

    #[tokio::test]
    async fn close_permanently_rejects_stale_activation_handles() {
        let home = tempdir().unwrap();
        let runtime = PluginRuntime::for_profile(home.path().into(), "test".into(), None);
        let slot = activation("example");
        runtime.activations.lock().await.active.insert(slot.id.clone(), slot.clone());
        let stale = PythonPlugin(slot.clone(), None);

        runtime.close().await.unwrap();

        assert!(stale.request("tools/list", json!({})).await.is_err());
        assert!(slot.open(&runtime).await.is_err());
        assert!(runtime.reconcile().await.is_empty());
    }

}

/// The kept load failure, with a busy lock and the host's refusal of old packages still told apart.
fn load_error(error: &anyhow::Error) -> anyhow::Error {
    if error.is::<StartupBusy>() {
        return anyhow::Error::msg(StartupBusy);
    }
    error.downcast_ref::<StalePackages>().map_or_else(|| anyhow::anyhow!("{error}"), |stale| stale.clone().into())
}

fn python_env(root: &Path, id: &str) -> Vec<(String, String)> {
    let defaults = config_schema(root, id);
    let mut values: BTreeMap<String, String> = defaults.into_iter()
        .map(|field| (field.key, field.default)).collect();
    for (name, value) in config(root, id) {
        let text = value.as_str().map_or_else(|| value.to_string(), str::to_owned);
        if !text.contains('\0') {
            values.insert(name, text);
        }
    }
    values.into_iter().map(|(name, value)| {
        let key = name.to_uppercase().replace(|c: char| !c.is_ascii_alphanumeric(), "_");
        (format!("PLUGIN_CONFIG_{key}"), value)
    }).collect()
}
