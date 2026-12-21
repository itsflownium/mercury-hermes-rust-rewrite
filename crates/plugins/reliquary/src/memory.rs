//! Capture, processing and retrieval against a mounted Reliquary profile.
use super::hosted::{GeneralDecisionCompletion, HostedRuntime};
use super::switchboard::{ModelSlot, general_decision_route, switchboard_config};
use crate::storage::{Enrollment, Topology};
use crate::{CopiedMessage, CopiedRole};
use anyhow::{Context, Result, ensure};
use mercury_engine::{
    Config, Turn,
    inference::ProviderRoute,
    memory_capture::{CaptureBinding, CaptureReceipt, CapturedEchoKind, PendingMemoryCapture},
    native_ego::{EgoAccess, count_context},
    native_memory::MemoryQuery,
    settings::ProfileSettings,
};
use mercury_library::{
    Project, SessionSource, SessionSummary,
    memory_plugin::{MemorySources, MemoryStore, MemoryTurn, MoveReceipt, UserArchiveHit},
};
use reliquary_memory::{
    ActivePhyRecall, CapabilityRouter, EgoWorkerHandle, Gateway,
    HermesCopiedAuthor as CopiedAuthor, HermesCopiedEcho as CopiedEcho,
    HermesCopiedEchoKind as CopiedEchoKind, HermesCopiedSnapshot as CopiedSnapshot,
    HermesCopiedToolOutcome as CopiedToolOutcome, HermesCopyScope as CopyScope,
    HermesCopySourceChange as CopySourceChange, HostCredentialBinding, Instance, NativeImportPlan,
    NativeImportState, OwnerGrant, OwnerId, OwnerKind, OwnerProcessingJob, PhyPerceptionWorker,
    ProcessOptions, ProductErrorKind, RelDependencyScope, TrustedHostAdmission,
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    io::{ErrorKind, Read, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};
use uuid::Uuid;

#[cfg(test)]
use reliquary_memory::{Phylactery, Rel};

pub fn copied_turn_payload(
    capture: &PendingMemoryCapture,
    turn: &Turn,
    author: Option<(&str, &str)>,
) -> Result<(Vec<CopiedMessage>, Vec<CopiedEcho>)> {
    let rows = capture.verified_rows(turn)?;
    let messages = rows
        .into_iter()
        .map(|row| CopiedMessage {
            author: author
                .filter(|(uid, _)| *uid == row.message_uid)
                .map(|(_, principal)| CopiedAuthor {
                    id: Some(principal.to_owned()),
                    is_bot: Some(false),
                }),
            message_uid: row.message_uid,
            role: if row.role == "user" {
                CopiedRole::User
            } else if row.commentary {
                CopiedRole::Commentary
            } else {
                CopiedRole::Assistant
            },
            timestamp_ns: row.timestamp_ns,
            content: row.content,
        })
        .collect();
    let echo = capture
        .verified_echo(turn)?
        .into_iter()
        .map(|event| {
            Ok(CopiedEcho {
                timestamp_ns: capture.committed_ns,
                message_uid: event.message_uid,
                sequence: event.sequence.try_into()?,
                model_round: event.model_round.try_into()?,
                kind: match event.kind {
                    CapturedEchoKind::ModelRoundStarted => CopiedEchoKind::ModelRoundStarted,
                    CapturedEchoKind::ModelRoundCompleted => CopiedEchoKind::ModelRoundCompleted,
                    CapturedEchoKind::ToolCall => CopiedEchoKind::ToolCall {
                        call_id: event.correlation_id,
                        tool_name: event.name,
                        redacted_arguments: event.content,
                    },
                    CapturedEchoKind::ToolResult => CopiedEchoKind::ToolResult {
                        call_id: event.correlation_id,
                        outcome: if event.succeeded {
                            CopiedToolOutcome::Succeeded
                        } else {
                            CopiedToolOutcome::Failed
                        },
                        redacted_result: event.content,
                    },
                    CapturedEchoKind::ReasoningSummary => CopiedEchoKind::ReasoningSummary {
                        redacted_summary: event.content,
                    },
                },
            })
        })
        .collect::<Result<Vec<_>>>()?;
    Ok((messages, echo))
}

struct HistoricalCaptureOwner {
    path: PathBuf,
    knowledge_manager: Option<Instance>,
    detached: Mutex<bool>,
}

#[derive(Default)]
struct ManagedPerception {
    decision: Option<Arc<GeneralDecisionCompletion>>,
    phy_worker: Option<PhyPerceptionWorker>,
    route: Option<ProviderRoute>,
}

pub(super) struct EmbeddedMemory {
    perception: Mutex<ManagedPerception>,
    ego_worker: Mutex<Option<EgoWorkerHandle>>,
    pub(super) ego_authority: Option<Instance>,
    pub(super) ego_online: std::sync::atomic::AtomicBool,
    phy_perception_authority: Option<Instance>,
    pub(super) recall: ActivePhyRecall,
    pub(super) context_history: crate::query::ContextHistory,
    pub(super) context_router: CapabilityRouter,
    recall_online: std::sync::atomic::AtomicBool,
    profile_id: String,
    principal_id: String,
    cutoff: f64,
    general: OwnerId,
    pub(super) persistent_agent: bool,
    pub(super) phy: OwnerId,
    retention_phy: Option<OwnerId>,
    projects: BTreeMap<String, OwnerId>,
    shared_phy_setting: Option<PathBuf>,
    shared_project_settings: BTreeMap<String, PathBuf>,
    pub(super) instances: BTreeMap<OwnerId, Instance>,
    historical_projects: BTreeMap<String, OwnerId>,
    historical_owners: BTreeMap<OwnerId, HistoricalCaptureOwner>,
    pub(super) notice_instance: Instance,
    pub(super) notice_rel_labels: BTreeMap<OwnerId, String>,
    gateway: Gateway,
    _managers: Vec<Instance>,
    pub(super) home: PathBuf,
    directory: PathBuf,
    managed_projects: Option<Vec<Project>>,
    /// The import each owner is processing.
    jobs: Mutex<BTreeMap<OwnerId, (String, OwnerProcessingJob)>>,
    embeddings: Mutex<()>,
    source_index: Mutex<()>,
    move_authority: Instance,
    // The stock host takes the same lease. Drop after dropping the instances.
    _lease: File,
}

pub(super) fn regular_file(path: &Path) -> Result<Option<File>> {
    match path.symlink_metadata() {
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
        Ok(meta) => {
            ensure!(
                meta.is_file() && !meta.is_symlink(),
                "expected a regular Reliquary state file"
            );
            Ok(Some(File::open(path)?))
        }
    }
}

pub(super) fn read_state<T: DeserializeOwned>(file: File) -> Result<T> {
    const MAX_BYTES: u64 = 1024 * 1024;
    let mut bytes = Vec::new();
    file.take(MAX_BYTES + 1).read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() as u64 <= MAX_BYTES,
        "oversized Reliquary state file"
    );
    Ok(serde_json::from_slice(&bytes)?)
}

impl EmbeddedMemory {
    pub(super) fn mount(
        home: PathBuf,
        directory: PathBuf,
        enrollment: Enrollment,
        topology: Topology,
        managed_projects: Option<Vec<Project>>,
        lease: File,
    ) -> Result<Self> {
        enrollment.validate()?;
        CopyScope::new(topology.profile_id.clone(), "profile-check".into())?;
        let gateway = Gateway::new();
        if topology.persistent_agent {
            let primary = topology.main_rel;
            gateway.set_perception_owner_guard(Arc::new(move |owner| owner == primary))?;
        }
        let settings = ProfileSettings::load(&home)?;
        let ego = settings.memory_ego_enabled;
        let phy_perception =
            settings.memory_phy_perception_enabled && general_decision_route(&home)?.is_some();
        let owner_path = |id: OwnerId, kind: OwnerKind| -> Result<PathBuf> {
            let owner = topology
                .owners
                .get(&id)
                .context("missing registered owner")?;
            ensure!(owner.kind == kind, "invalid registered owner");
            topology.owner_path(&directory, owner)
        };
        let phy_path = owner_path(topology.active_phy, OwnerKind::Phylactery)?;
        let writable_phy = ego || phy_perception;
        let phy = if topology.persistent_agent || settings.memory_shared_phylactery.is_some() {
            gateway.mount_shared_phylactery_path(
                &phy_path,
                writable_phy,
                Some(topology.active_phy),
            )?
        } else {
            gateway.mount_owner_path(
                &phy_path,
                OwnerKind::Phylactery,
                writable_phy,
                Some(topology.active_phy),
            )?
        };
        ensure!(phy == topology.active_phy, "private owner identity changed");
        let projects = topology.project_owners();
        let project_owners = projects.values().copied().collect::<BTreeSet<_>>();
        let mut instances = BTreeMap::new();
        let mut credentials = Vec::new();
        let mut tokens = BTreeMap::new();
        let mut notice_rel_labels = BTreeMap::new();
        for id in std::iter::once(topology.main_rel).chain(projects.values().copied()) {
            if tokens.contains_key(&id) {
                continue;
            }
            let writable = !topology.persistent_agent || id == topology.main_rel;
            let path = owner_path(id, OwnerKind::Rel)?;
            let mounted = gateway.mount_owner_path(&path, OwnerKind::Rel, writable, Some(id))?;
            ensure!(mounted == id, "project owner identity changed");
            let label = path
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default();
            notice_rel_labels.insert(id, label);
            let token = Uuid::new_v4().simple().to_string();
            let rel_grant = if writable {
                OwnerGrant::OperateRel(id)
            } else {
                OwnerGrant::ViewRel(id)
            };
            let dependencies = project_owners
                .iter()
                .copied()
                .filter(|&project| {
                    topology.persistent_agent && id == topology.main_rel && id != project
                })
                .map(OwnerGrant::ViewRel);
            credentials.push(HostCredentialBinding::new(
                &topology.principal_id,
                &token,
                [rel_grant, OwnerGrant::ViewPhylactery(phy)]
                    .into_iter()
                    .chain((writable && writable_phy).then_some(OwnerGrant::OperatePhylactery(phy)))
                    .chain(dependencies.clone()),
            ));
            let manager = writable.then(|| {
                let manager = Uuid::new_v4().simple().to_string();
                credentials.push(HostCredentialBinding::new(
                    &topology.principal_id,
                    &manager,
                    std::iter::once(OwnerGrant::ManageRel(id)).chain(dependencies),
                ));
                manager
            });
            tokens.insert(id, (token, manager));
        }
        // The move-only credential stays private to the committed source adapter.
        let move_token = Uuid::new_v4().simple().to_string();
        credentials.push(HostCredentialBinding::new(
            &topology.principal_id,
            &move_token,
            tokens
                .iter()
                .filter(|(_, (_, manager))| manager.is_some())
                .map(|(owner, _)| OwnerGrant::OperateRel(*owner))
                .chain([OwnerGrant::ViewPhylactery(phy)]),
        ));
        let notice_token = Uuid::new_v4().simple().to_string();
        let notice_grants = tokens
            .keys()
            .copied()
            .map(OwnerGrant::ViewRel)
            .chain([OwnerGrant::ViewPhylactery(phy)]);
        credentials.push(HostCredentialBinding::new(
            &topology.principal_id,
            &notice_token,
            notice_grants,
        ));
        let phy_token = (ego || phy_perception).then(|| Uuid::new_v4().simple().to_string());
        if let Some(token) = &phy_token {
            let grants = std::iter::once(OwnerGrant::OperatePhylactery(phy)).chain(
                tokens
                    .keys()
                    .copied()
                    .filter(|_| ego)
                    .map(OwnerGrant::ViewRel),
            );
            credentials.push(HostCredentialBinding::new(
                &topology.principal_id,
                token,
                grants,
            ));
        }
        // Historical project captures remain owned by this profile even when their REL is now
        // read-only knowledge or is hidden by a shared project assignment. These grants stay private.
        let historical_projects = topology
            .projects
            .iter()
            .filter(|_| topology.persistent_agent)
            .map(|(project, owner)| (project.clone(), owner.rel_id))
            .collect::<BTreeMap<_, _>>();
        let mut historical_tokens = BTreeMap::new();
        for owner in historical_projects
            .values()
            .copied()
            .filter(|owner| *owner != topology.main_rel)
        {
            if historical_tokens.contains_key(&owner) {
                continue;
            }
            let token = tokens
                .contains_key(&owner)
                .then(|| Uuid::new_v4().simple().to_string());
            if let Some(token) = &token {
                credentials.push(HostCredentialBinding::new(
                    &topology.principal_id,
                    token,
                    [OwnerGrant::ManageRel(owner)],
                ));
            }
            historical_tokens.insert(owner, (owner_path(owner, OwnerKind::Rel)?, token));
        }
        let (adapter, _) = TrustedHostAdmission::new(credentials).install(&gateway)?;
        let historical_owners = historical_tokens
            .into_iter()
            .map(|(owner, (path, token))| {
                Ok((
                    owner,
                    HistoricalCaptureOwner {
                        path,
                        knowledge_manager: token
                            .as_deref()
                            .map(|token| adapter.authenticate(token))
                            .transpose()?,
                        detached: Mutex::new(false),
                    },
                ))
            })
            .collect::<Result<BTreeMap<_, _>>>()?;
        let notice_instance = adapter.authenticate(&notice_token)?;
        let context_history = crate::query::ContextHistory::new(directory.join("memory-context"));
        let delivery_status = context_history.clone();
        let context_router =
            adapter.connect_memory_context_host(move |id| delivery_status.status(id));
        let phy_authority = phy_token
            .as_deref()
            .map(|token| adapter.authenticate(token))
            .transpose()?;
        let mut managers = Vec::with_capacity(tokens.len());
        for (id, (token, manager)) in tokens {
            instances.insert(id, adapter.authenticate(&token)?);
            if let Some(manager) = manager {
                let manager = adapter.authenticate(&manager)?;
                if topology.persistent_agent && id == topology.main_rel {
                    let workspace = manager.workspace_management(id)?;
                    let declared = workspace.rel_dependencies()?;
                    let mut dependencies = project_owners.clone();
                    dependencies.extend(declared.dependencies.iter().copied().filter(|owner| {
                        !topology.owners.contains_key(owner) || project_owners.contains(owner)
                    }));
                    let dependencies = dependencies.into_iter().collect::<Vec<_>>();
                    if declared.dependencies != dependencies {
                        workspace.replace_rel_dependencies(declared.generation, &dependencies)?;
                    }
                }
                managers.push(manager);
            }
        }
        Ok(Self {
            perception: Mutex::default(),
            ego_worker: Mutex::new(None),
            ego_authority: phy_authority.clone().filter(|_| ego),
            ego_online: ego.into(),
            phy_perception_authority: phy_authority.filter(|_| phy_perception),
            recall: ActivePhyRecall::new(phy),
            context_history,
            context_router,
            recall_online: true.into(),
            profile_id: topology.profile_id,
            principal_id: topology.principal_id,
            cutoff: enrollment.cutoff,
            general: topology.main_rel,
            persistent_agent: topology.persistent_agent,
            phy,
            retention_phy: writable_phy.then_some(phy),
            projects,
            shared_phy_setting: settings.memory_shared_phylactery,
            shared_project_settings: settings.memory_shared_project_rels,
            instances,
            historical_projects,
            historical_owners,
            notice_instance,
            notice_rel_labels,
            gateway,
            _managers: managers,
            home,
            directory,
            managed_projects,
            jobs: Mutex::new(BTreeMap::new()),
            embeddings: Mutex::new(()),
            source_index: Mutex::new(()),
            move_authority: adapter.authenticate(&move_token)?,
            _lease: lease,
        })
    }

    pub(super) fn route(&self, binding: &CaptureBinding) -> Result<(OwnerId, &Instance)> {
        ensure!(
            binding.principal_id == self.principal_id
                && binding.profile_id == self.profile_id
                && binding.phy_id == self.phy.to_string(),
            "memory belongs to another principal or private owner"
        );
        let owner = binding.rel_id.parse()?;
        ensure!(
            !self.persistent_agent || owner == self.general,
            "This conversation predates the agent's dedicated REL binding"
        );
        let instance = self
            .instances
            .get(&owner)
            .context("original memory owner unavailable")?;
        Ok((owner, instance))
    }

    fn copied_source_owner(&self, binding: &CaptureBinding) -> Result<OwnerId> {
        ensure!(
            binding.profile_id == self.profile_id && binding.principal_id == self.principal_id,
            "Copied source belongs to another profile or principal"
        );
        let owner = binding.rel_id.parse()?;
        if self.persistent_agent && owner != self.general {
            ensure!(
                binding
                    .project_id
                    .as_ref()
                    .and_then(|project| self.historical_projects.get(project))
                    == Some(&owner)
                    && self.historical_owners.contains_key(&owner),
                "Original copied source owner unavailable"
            );
        } else {
            ensure!(
                self.instances.contains_key(&owner),
                "Original memory owner unavailable"
            );
        }
        Ok(owner)
    }

    fn with_copied_source_owner(
        &self,
        owner: OwnerId,
        operation: impl FnOnce(&Instance) -> Result<bool>,
    ) -> Result<bool> {
        if !self.persistent_agent || owner == self.general {
            return operation(
                self.instances
                    .get(&owner)
                    .context("Original memory owner unavailable")?,
            );
        }
        let historical = self
            .historical_owners
            .get(&owner)
            .context("Original copied source owner unavailable")?;
        let mut detached = historical
            .detached
            .lock()
            .expect("historical memory owner lock");
        let knowledge = historical
            .knowledge_manager
            .as_ref()
            .map(|manager| manager.workspace_management(owner))
            .transpose()?;
        if let Some(knowledge) = &knowledge
            && !*detached
        {
            knowledge.quiesce()?;
            *detached = true;
        }
        // Reader and writer leases are mutually exclusive. Release the knowledge reader only
        // during reconciliation, and grant this temporary instance access to this exact owner.
        let result = (|| {
            let gateway = Gateway::new();
            gateway.mount_owner_path(&historical.path, OwnerKind::Rel, true, Some(owner))?;
            let token = Uuid::new_v4().simple().to_string();
            let (admission, _) = TrustedHostAdmission::new([HostCredentialBinding::new(
                &self.principal_id,
                &token,
                [OwnerGrant::OperateRel(owner)],
            )])
            .install(&gateway)?;
            operation(&admission.authenticate(&token)?)
        })();
        // Settled imports may only need their final completion. Release their worker's writer
        // before restoring the read-only knowledge mount, including when deletion needs a retry.
        let job = self.jobs.lock().expect("memory jobs lock").remove(&owner);
        if let Some((_, job)) = job {
            let _ = job.join();
        }
        if let Some(knowledge) = knowledge {
            knowledge.reopen()?;
            *detached = false;
        }
        result
    }

    fn archive_routes<'a>(
        &self,
        projects: &'a [Project],
        project_id: Option<&str>,
        include_related: bool,
    ) -> Result<Vec<(OwnerId, &'a str)>> {
        let mut routes = Vec::new();
        if self.persistent_agent || project_id.is_none() || include_related {
            routes.push((self.general, "General"));
        }
        if let Some(project_id) = project_id {
            let project = projects
                .iter()
                .find(|project| project.id == project_id)
                .context("The current project is unavailable")?;
            if let Some(owner) = self.projects.get(project_id) {
                routes.push((*owner, project.name.as_str()));
            } else if self.managed_projects.is_none() {
                if !routes.iter().any(|(owner, _)| *owner == self.general) {
                    routes.push((self.general, "General"));
                }
            } else {
                anyhow::bail!("The current project has no assigned Archive");
            }
        } else if include_related {
            routes.extend(projects.iter().filter_map(|project| {
                self.projects
                    .get(&project.id)
                    .map(|owner| (*owner, project.name.as_str()))
            }));
        }
        let mut seen = std::collections::BTreeSet::new();
        routes.retain(|(owner, _)| seen.insert(*owner));
        Ok(routes)
    }

    fn archive_source_visible(
        &self,
        source: &CopiedSource,
        projects: &[Project],
        project: Option<&str>,
        related: bool,
    ) -> bool {
        let origin = source.binding.project_id.as_deref();
        source.binding.profile_id == self.profile_id
            && source.binding.principal_id == self.principal_id
            && source.binding.rel_id == self.general.to_string()
            && (origin == project
                || related
                    && (origin.is_none()
                        || project.is_none()
                            && projects.iter().any(|p| Some(p.id.as_str()) == origin)))
    }

    pub(super) fn knowledge_scope(&self, binding: Option<&CaptureBinding>) -> RelDependencyScope {
        if !self.persistent_agent {
            return RelDependencyScope::All;
        }
        binding
            .and_then(|binding| binding.project_id.as_ref())
            .and_then(|project| self.projects.get(project))
            .copied()
            .map_or(RelDependencyScope::PrimaryOnly, RelDependencyScope::Project)
    }

    /// Fence outstanding private access when the profile changes its active PHY.
    pub(super) fn check_active_phy_scope(&self) -> Result<()> {
        if self
            .recall_online
            .load(std::sync::atomic::Ordering::Acquire)
            && self.active_phy_unchanged()?
        {
            return Ok(());
        }
        self.invalidate_recall();
        anyhow::bail!("active private Memory owner changed")
    }

    fn invalidate_recall(&self) {
        self.recall_online
            .store(false, std::sync::atomic::Ordering::Release);
        self.recall.invalidate();
    }

    fn active_phy_unchanged(&self) -> Result<bool> {
        let active = Topology::read(&self.directory)?;
        Ok(active.profile_id == self.profile_id
            && active.principal_id == self.principal_id
            && active.active_phy == self.phy
            && active.persistent_agent == self.persistent_agent
            && active.project_owners() == self.projects)
    }

    #[cfg(test)]
    pub(super) fn runtime(
        &self,
        owner: OwnerId,
        instance: &Instance,
        config: &Config,
    ) -> Result<Option<reliquary_memory::ConfiguredRuntime>> {
        self.runtime_on_route(owner, instance, &ProviderRoute::new(config.clone(), None))
    }

    pub(super) fn runtime_on_route(
        &self,
        owner: OwnerId,
        instance: &Instance,
        route: &ProviderRoute,
    ) -> Result<Option<reliquary_memory::ConfiguredRuntime>> {
        let switchboard = switchboard_config(&self.home)?;
        let Some(hosted) = super::hosted::from_switchboard(&self.home, route, &switchboard)? else {
            return Ok(None);
        };
        self.check_embedding_identity(owner, instance, &hosted.embedding)?;
        Ok(Some(hosted.runtime))
    }

    // A move can be the first operation to populate a project index.
    // Carry the verified provider identity before Core admits any vector rows.
    fn bind_move_embeddings(&self, from: &CaptureBinding, to: &CaptureBinding) -> Result<()> {
        let (source, reader) = self.route(from)?;
        let (destination, target) = self.route(to)?;
        if source == destination || !reader.has_active_vectors(source)? {
            return Ok(());
        }
        let path = self
            .directory
            .join("embedding-identities-v1")
            .join(format!("{source}.json"));
        let recorded: super::hosted::EmbeddingIdentity =
            read_state(regular_file(&path)?.context("Missing source embedding identity")?)?;
        self.check_embedding_identity(destination, target, &recorded)
    }

    fn check_embedding_identity(
        &self,
        owner: OwnerId,
        instance: &Instance,
        identity: &super::hosted::EmbeddingIdentity,
    ) -> Result<()> {
        let _guard = self.embeddings.lock().expect("embedding identity lock");
        let dir = self.directory.join("embedding-identities-v1");
        ensure_directory(&dir)?;
        let path = dir.join(format!("{owner}.json"));
        if let Some(file) = regular_file(&path)? {
            let recorded: super::hosted::EmbeddingIdentity = read_state(file)?;
            ensure!(
                &recorded == identity,
                "incompatible memory embedding profile"
            );
        } else {
            ensure!(
                !instance.has_active_vectors(owner)?,
                "unbound memory embedding profile"
            );
            save_new_state(&path, identity)?;
        }
        Ok(())
    }
}

/// First staged import identity, retained after the native chat is deleted.
/// A terminal record fences all later extensions of this source.
#[derive(Serialize, Deserialize)]
struct CopiedSource {
    binding: CaptureBinding,
    session_id: String,
    source_sha256: [u8; 32],
    import_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    latest_import: Option<String>,
    #[serde(default)]
    terminal: bool,
    #[serde(default)]
    tombstoned: bool,
}

#[derive(Deserialize, Serialize)]
#[serde(untagged)]
enum SourceFence {
    CommittedDelete { session_id: String },
    LegacyArchive(String),
}

impl EmbeddedMemory {
    fn source_dir(&self) -> PathBuf {
        self.directory.join("native-capture-sources-v1")
    }

    fn source_path(&self, session_id: &str) -> Result<PathBuf> {
        let scope = CopyScope::new(self.profile_id.clone(), session_id.to_owned())?;
        let key = scope.conversation_id();
        let digest = key
            .strip_prefix("hermes-copy:")
            .context("invalid copied source identity")?;
        ensure!(
            digest.len() == 64 && digest.bytes().all(|c| c.is_ascii_hexdigit()),
            "invalid copied source digest"
        );
        Ok(self.source_dir().join(format!("{digest}.json")))
    }

    fn remember_source(
        &self,
        capture: &PendingMemoryCapture,
        source_sha256: [u8; 32],
        import_id: &str,
    ) -> Result<()> {
        let path = self.source_path(&capture.session_id)?;
        ensure_directory(&self.source_dir())?;
        ensure!(
            regular_file(&path.with_extension("terminal"))?.is_none(),
            "memory source is terminal"
        );
        if let Some(file) = regular_file(&path)? {
            let mut saved: CopiedSource = read_state(file)?;
            ensure!(
                saved.session_id == capture.session_id
                    && saved.binding == capture.binding
                    && !saved.terminal,
                "memory source is terminal or has changed its route"
            );
            if saved.latest_import.as_deref() != Some(import_id) {
                saved.latest_import = Some(import_id.to_owned());
                save_state(&path, &saved, true)?;
            }
            return Ok(());
        }
        save_new_state(
            &path,
            &CopiedSource {
                binding: capture.binding.clone(),
                session_id: capture.session_id.clone(),
                source_sha256,
                import_id: import_id.to_owned(),
                latest_import: Some(import_id.to_owned()),
                terminal: false,
                tombstoned: false,
            },
        )
    }

    /// Called while holding the source lock. Mark the host fence before asking
    /// Root to reconcile the precise copied source.
    fn tombstone_source(
        &self,
        path: &Path,
        source: &mut CopiedSource,
        config: &Config,
    ) -> Result<bool> {
        if source.tombstoned {
            return Ok(true);
        }
        if !source.terminal {
            source.terminal = true;
            save_state(path, source, true)?;
        }
        // Cleanup operates on the original REL. Chats can outlive the PHY selected for new admissions.
        let Ok(owner) = self.copied_source_owner(&source.binding) else {
            return Ok(false);
        };
        let removed = self.with_copied_source_owner(owner, |instance| {
            self.stop_before_removal(owner, instance, source, config)?;
            let moved = source.import_id.starts_with("move:");
            let status = if moved {
                None
            } else {
                instance.native_import_status(owner, &source.import_id)?
            };
            if moved || status.is_some() {
                if status.is_some_and(|s| {
                    s.source_key != hex(&source.source_sha256) || s.receipt_digest.is_none()
                }) {
                    return Ok(false);
                }
                let scope = CopyScope::new(self.profile_id.clone(), source.session_id.clone())?;
                // An open Root import epoch may defer this operation. The host
                // fence already prevents further source extensions.
                if instance
                    .apply_hermes_copy_source_change(
                        owner,
                        &scope,
                        source.source_sha256,
                        &format!("delete-{}", source.session_id),
                        CopySourceChange::Delete,
                    )
                    .is_err()
                {
                    return Ok(false);
                }
            }
            Ok(true)
        })?;
        if !removed {
            return Ok(false);
        }
        source.tombstoned = true;
        save_state(path, source, true)?;
        Ok(true)
    }

    /// The host fence of a removal that Core has not acknowledged.
    fn removal_pending(&self, path: &Path, source: &CopiedSource) -> Result<bool> {
        Ok(!source.tombstoned
            && (source.terminal || regular_file(&path.with_extension("terminal"))?.is_some()))
    }

    /// Whether a removal of this source has yet to reach Core. Its copies stay undisclosed until then.
    pub(super) fn source_change_pending(
        &self,
        sources: &dyn MemorySources,
        session_id: &str,
    ) -> Result<bool> {
        // Without the source lock, which is held across embedding requests. The fence is written
        // before its removal starts, and each record is replaced as a whole.
        let path = self.source_path(session_id)?;
        if let Some(file) = regular_file(&path)?
            && self.removal_pending(&path, &read_state(file)?)?
        {
            return Ok(true);
        }
        sources.copied_source_change_pending(session_id)
    }

    /// Core records a removal only while no import is open, and cannot cancel one. Stop this
    /// source's work rather than give a model text that its user removed; the removal then stays
    /// pending until Core can close the import. A settled import has nothing left to extract:
    /// closing it checks the embedding route and sends none of the chat.
    fn stop_before_removal(
        &self,
        owner: OwnerId,
        instance: &Instance,
        source: &CopiedSource,
        config: &Config,
    ) -> Result<()> {
        let import_id = source.latest_import.as_deref().unwrap_or(&source.import_id);
        if import_id.starts_with("move:") {
            return Ok(());
        }
        let Some(status) = instance.native_import_status(owner, import_id)? else {
            return Ok(());
        };
        match status.state {
            NativeImportState::Settled if status.receipt_digest.is_some() => {
                self.start_import(owner, instance, import_id, config)
            }
            NativeImportState::Staging | NativeImportState::Staged => {
                let jobs = self.jobs.lock().expect("memory jobs lock");
                if let Some((running, job)) = jobs.get(&owner)
                    && running == import_id
                {
                    job.request_stop();
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }

    fn start_import(
        &self,
        owner: OwnerId,
        instance: &Instance,
        import_id: &str,
        config: &Config,
    ) -> Result<()> {
        self.start_import_on_route(
            owner,
            instance,
            import_id,
            &ProviderRoute::new(config.clone(), None),
        )
    }

    fn start_import_on_route(
        &self,
        owner: OwnerId,
        instance: &Instance,
        import_id: &str,
        route: &ProviderRoute,
    ) -> Result<()> {
        let mut jobs = self.jobs.lock().expect("memory jobs lock");
        if jobs.get(&owner).is_some_and(|(_, job)| !job.is_finished()) {
            return Ok(());
        }
        if let Some((_, job)) = jobs.remove(&owner) {
            let _ = job.join();
        }
        if let Some(runtime) = self.runtime_on_route(owner, instance, route)? {
            let job = instance.start_processing(
                owner,
                &runtime,
                ProcessOptions {
                    import_id: Some(import_id.to_owned()),
                    destination: instance.copied_import_destination(owner, import_id)?,
                    ..ProcessOptions::default()
                },
            )?;
            jobs.insert(owner, (import_id.to_owned(), job));
        }
        Ok(())
    }
}

impl MemoryStore for EmbeddedMemory {
    fn configure_profile_runtime(&self, config: &Config) -> Result<()> {
        self.configure_profile_route(&ProviderRoute::new(config.clone(), None))
    }

    fn configure_profile_route(&self, route: &ProviderRoute) -> Result<()> {
        let mut perception = self.perception.lock().expect("Perception runtime lock");
        self.gateway.set_perception_runtime(None)?;
        perception.decision = None;
        perception.route = None;
        if let Some(mut worker) = perception.phy_worker.take() {
            worker.stop()?;
        }
        let mut ego = self.ego_worker.lock().expect("Ego worker lock");
        ego.take();
        let settings = ProfileSettings::load(&self.home)?;
        let phy_perception = settings.memory_phy_perception_enabled;
        let switchboard = switchboard_config(&self.home)?;
        let decision = switchboard.model(ModelSlot::GeneralDecision);
        let ego_authority = self
            .ego_authority
            .as_ref()
            .filter(|_| settings.memory_ego_enabled);
        if decision.is_none() && ego_authority.is_none() {
            perception.route = Some(route.clone());
            return Ok(());
        }
        let Some(HostedRuntime {
            runtime,
            embedding,
            decision: bound_decision,
        }) = super::hosted::from_switchboard(&self.home, route, &switchboard)?
        else {
            ensure!(
                decision.is_none(),
                "Configure the Reliquary embedding route before enabling Perception"
            );
            perception.route = Some(route.clone());
            return Ok(());
        };
        for (&owner, instance) in &self.instances {
            if !self.persistent_agent || owner == self.general {
                self.check_embedding_identity(owner, instance, &embedding)?;
            }
        }
        if let Some(decision) = bound_decision {
            self.gateway.set_perception_runtime(Some(&runtime))?;
            perception.decision = Some(decision);
        }
        if let Some(authority) = ego_authority {
            let owners = self
                .instances
                .keys()
                .copied()
                .filter(|&owner| !self.persistent_agent || owner == self.general)
                .collect::<Vec<_>>();
            match authority.start_ego_worker(self.phy, &owners, &self.directory, &runtime, |text| {
                count_context(text) as u64
            }) {
                Ok(worker) => *ego = Some(worker),
                Err(error) if error.kind() == ProductErrorKind::Unavailable => {}
                Err(error) => return Err(error.into()),
            }
        }
        if phy_perception
            && perception.decision.is_some()
            && let Some(authority) = &self.phy_perception_authority
        {
            perception.phy_worker = Some(authority.start_phy_perception(self.phy)?);
        }
        perception.route = Some(route.clone());
        Ok(())
    }

    fn refresh_profile_runtime(&self, config: &Config) -> Result<()> {
        self.refresh_profile_route(&ProviderRoute::new(config.clone(), None))
    }

    fn refresh_profile_route(&self, route: &ProviderRoute) -> Result<()> {
        let perception = self.perception.lock().expect("Perception runtime lock");
        let route_changed = perception.route.as_ref() != Some(route);
        let decision = perception.decision.clone();
        drop(perception);
        let changed = route_changed
            || match decision {
                Some(decision) => !decision.is_current(),
                None => general_decision_route(&self.home).is_ok_and(|saved| saved.is_some()),
            };
        if changed {
            self.configure_profile_route(route)?;
        }
        Ok(())
    }

    fn needs_profile_remount(&self) -> Result<bool> {
        let settings = ProfileSettings::load(&self.home)?;
        let ego = settings.memory_ego_enabled;
        let phy_perception =
            settings.memory_phy_perception_enabled && general_decision_route(&self.home)?.is_some();
        Ok(!self.active_phy_unchanged()?
            || settings.memory_persistent_agent && !self.persistent_agent
            || settings.memory_shared_phylactery != self.shared_phy_setting
            || settings.memory_shared_project_rels != self.shared_project_settings
            || !self
                .recall_online
                .load(std::sync::atomic::Ordering::Acquire)
            || ego != self.ego_authority.is_some()
            || ego && !self.ego_online.load(std::sync::atomic::Ordering::Acquire)
            || phy_perception != self.phy_perception_authority.is_some())
    }

    fn pause_for_remount(&self) {
        self.invalidate_recall();
        self.perception
            .lock()
            .expect("Perception runtime lock")
            .phy_worker
            .take();
        self.pause_ego();
    }

    fn pause_ego(&self) {
        self.ego_online
            .store(false, std::sync::atomic::Ordering::Release);
        self.ego_worker.lock().expect("Ego worker lock").take();
    }

    fn ego(
        self: Arc<Self>,
        sources: Arc<dyn MemorySources>,
        session_id: String,
        binding: Option<CaptureBinding>,
    ) -> Result<Option<Arc<dyn EgoAccess>>> {
        super::ego::access(self, sources, session_id, binding)
    }

    fn projects_changed(&self, projects: &[Project]) -> bool {
        self.managed_projects
            .as_deref()
            .is_some_and(|mounted| mounted != projects)
    }

    /// Restoring or opening existing chats uses their saved binding.
    fn binding_for_new_session(&self, summary: &SessionSummary) -> Result<Option<CaptureBinding>> {
        if summary.archived
            || summary.bot.is_some()
            || !matches!(summary.source, SessionSource::Native)
        {
            return Ok(None);
        }
        let created = chrono::DateTime::parse_from_rfc3339(&summary.created_at)?;
        if created
            .timestamp_nanos_opt()
            .context("Invalid chat creation time")? as f64
            / 1e9
            <= self.cutoff
        {
            return Ok(None);
        }
        let workspace_rel = match summary.project_id.as_ref() {
            Some(project) => match self.projects.get(project) {
                Some(owner) => *owner,
                None if self.managed_projects.is_none() => self.general,
                None => anyhow::bail!("Project memory is being prepared. Retry creating the chat."),
            },
            None => self.general,
        };
        let rel = if self.persistent_agent {
            self.general
        } else {
            workspace_rel
        };
        Ok(Some(CaptureBinding {
            principal_id: self.principal_id.clone(),
            profile_id: self.profile_id.clone(),
            project_id: summary.project_id.clone(),
            rel_id: rel.to_string(),
            phy_id: self.phy.to_string(),
        }))
    }

    fn binding_for_bot_chat(&self, summary: &SessionSummary) -> Result<Option<CaptureBinding>> {
        if summary.archived
            || summary.bot.is_none()
            || !matches!(summary.source, SessionSource::Native)
        {
            return Ok(None);
        }
        Ok(Some(CaptureBinding {
            principal_id: self.principal_id.clone(),
            profile_id: self.profile_id.clone(),
            project_id: None,
            rel_id: self.general.to_string(),
            phy_id: self.phy.to_string(),
        }))
    }

    fn prepare_memory_retention(
        &self,
        binding: &CaptureBinding,
        key: [u8; 32],
    ) -> Result<Option<mercury_engine::memory_capture::MemoryRetentionBinding>> {
        self.check_active_phy_scope()?;
        let (owner, instance) = self.route(binding)?;
        let retained = instance.prepare_memory_retention(owner, key, self.retention_phy)?;
        Ok(Some(
            mercury_engine::memory_capture::MemoryRetentionBinding {
                request_id: retained.request_id,
                owner: retained.owner,
                history_generation: retained.history_generation,
                phy: retained.phy,
            },
        ))
    }

    fn memory_retention_status(
        &self,
        binding: &CaptureBinding,
        session: &str,
        request: [u8; 32],
    ) -> Result<Option<serde_json::Value>> {
        self.check_active_phy_scope()?;
        let (owner, instance) = self.route(binding)?;
        let conversation =
            CopyScope::new(self.profile_id.clone(), session.to_owned())?.conversation_id();
        instance
            .memory_retention_status(owner, request, Some(&conversation))?
            .map(|status| serde_json::to_value(status).map_err(Into::into))
            .transpose()
    }

    fn stage(
        &self,
        capture: &PendingMemoryCapture,
        turn: &Turn,
        previous: Option<[u8; 32]>,
    ) -> Result<CaptureReceipt> {
        let (rel, instance) = self.route(&capture.binding)?;
        let explicit_uid = capture
            .memory_retention
            .map(|_| {
                capture
                    .verified_rows(turn)?
                    .into_iter()
                    .find(|row| row.role == "user")
                    .map(|row| row.message_uid)
                    .context("explicit Memory requires the admitted user row")
            })
            .transpose()?;
        let (messages, echo) = copied_turn_payload(
            capture,
            turn,
            explicit_uid
                .as_deref()
                .map(|uid| (uid, instance.principal())),
        )?;
        let snapshot = CopiedSnapshot {
            scope: CopyScope::new(self.profile_id.clone(), capture.session_id.clone())?,
            branch_id: None,
            source_revision: Some(format!("generation-{}", capture.generation)),
            messages,
        };
        let plan = match (previous, echo.is_empty()) {
            (Some(previous), true) => {
                NativeImportPlan::from_hermes_copy_extension(snapshot, previous)?
            }
            (None, true) => NativeImportPlan::from_hermes_copy(snapshot)?,
            (Some(previous), false) => {
                NativeImportPlan::from_hermes_copy_extension_with_echo(snapshot, previous, echo)?
            }
            (None, false) => NativeImportPlan::from_hermes_copy_with_echo(snapshot, echo)?,
        };
        let plan = if let (Some(retention), Some(uid)) = (capture.memory_retention, explicit_uid) {
            let plan = match retention.phy.map(OwnerId::from_bytes) {
                Some(phy) if self.retention_phy == Some(phy) => {
                    plan.bind_hermes_live_source(phy, Some(uid.clone()))?
                }
                Some(_) => anyhow::bail!("the admitted private Memory owner is unavailable"),
                None => plan,
            };
            plan.bind_memory_retention(
                reliquary_memory::MemoryRetentionBinding {
                    request_id: retention.request_id,
                    owner: retention.owner,
                    history_generation: retention.history_generation,
                    phy: retention.phy,
                },
                uid,
            )?
        } else {
            plan
        };
        let source_sha256 = plan.source_sha256();
        let import_id = plan.import_id(rel);
        let _guard = self.source_index.lock().expect("memory source index lock");
        self.remember_source(capture, source_sha256, &import_id)?;
        if let Some(status) = instance.native_import_status(rel, &import_id)? {
            ensure!(
                status.source_key == hex(&source_sha256),
                "stored capture source differs"
            );
            if let Some(receipt_digest) = status.receipt_digest {
                return Ok(CaptureReceipt {
                    source_sha256,
                    import_id,
                    receipt_digest,
                });
            }
        }
        let staged = instance.stage_native_import(rel, plan)?;
        ensure!(
            staged.import_id == import_id && staged.source_sha256 == source_sha256,
            "staged receipt differs from the committed source"
        );
        Ok(CaptureReceipt {
            source_sha256,
            import_id,
            receipt_digest: staged.receipt_digest,
        })
    }

    fn ensure_processing(
        &self,
        binding: &CaptureBinding,
        session_id: &str,
        receipt: &CaptureReceipt,
        config: &Config,
    ) -> Result<bool> {
        self.ensure_processing_on_route(
            binding,
            session_id,
            receipt,
            &ProviderRoute::new(config.clone(), None),
        )
    }

    fn ensure_processing_on_route(
        &self,
        binding: &CaptureBinding,
        session_id: &str,
        receipt: &CaptureReceipt,
        route: &ProviderRoute,
    ) -> Result<bool> {
        let _guard = self.source_index.lock().expect("memory source index lock");
        let path = self.source_path(session_id)?;
        if let Some(state) = regular_file(&path)? {
            let state: CopiedSource = read_state(state)?;
            if state.terminal || regular_file(&path.with_extension("terminal"))?.is_some() {
                return Ok(false);
            }
        }
        let (owner, instance) = self.route(binding)?;
        let status = instance
            .native_import_status(owner, &receipt.import_id)?
            .context("committed capture receipt has no native import")?;
        ensure!(
            status.source_key == hex(&receipt.source_sha256)
                && status.receipt_digest == Some(receipt.receipt_digest),
            "committed memory and archive receipts differ"
        );
        if status.state == NativeImportState::Completed {
            if let Some(runtime) = self.runtime_on_route(owner, instance, route)? {
                instance.publish_archive_vectors(owner, &runtime, None)?;
            }
            return Ok(true);
        }
        self.start_import_on_route(owner, instance, &receipt.import_id, route)?;
        Ok(false)
    }

    fn stop_processing(&self) {
        self.pause_for_remount();
        let _ = self.gateway.set_perception_runtime(None);
        let mut jobs = self.jobs.lock().expect("memory jobs lock");
        for (_, job) in jobs.values() {
            job.request_stop();
        }
        jobs.clear();
    }

    fn release_legacy_archive_fence(
        &self,
        binding: &CaptureBinding,
        session_id: &str,
        initial_proof: Option<(&CaptureReceipt, &str)>,
    ) -> Result<bool> {
        let _guard = self.source_index.lock().expect("memory source index lock");
        let path = self.source_path(session_id)?;
        let marker = path.with_extension("terminal");
        let fenced = match regular_file(&marker)?.map(read_state).transpose()? {
            Some(SourceFence::CommittedDelete { .. }) => return Ok(false),
            Some(SourceFence::LegacyArchive(id)) => {
                ensure!(id == session_id, "invalid copied source fence");
                true
            }
            None => false,
        };
        if let Some(file) = regular_file(&path)? {
            let mut source: CopiedSource = read_state(file)?;
            ensure!(
                &source.binding == binding && source.session_id == session_id,
                "invalid copied source record"
            );
            if fenced || source.terminal {
                let (owner, instance) = self.route(binding)?;
                if let Some(status) = instance.native_import_status(owner, &source.import_id)? {
                    ensure!(
                        status.source_key == hex(&source.source_sha256),
                        "invalid copied source receipt"
                    );
                    if let Some(digest) = status.receipt_digest {
                        let Some((proof, uid)) = initial_proof else {
                            return Ok(false);
                        };
                        if proof.source_sha256 != source.source_sha256
                            || proof.receipt_digest != digest
                        {
                            return Ok(false);
                        }
                        let scope = CopyScope::new(self.profile_id.clone(), session_id.to_owned())?;
                        if instance
                            .read_hermes_copy_source(owner, &scope, proof.source_sha256, uid, uid)?
                            .is_none()
                        {
                            return Ok(false);
                        }
                    }
                }
                source.terminal = false;
                source.tombstoned = false;
                save_state(&path, &source, true)?;
            }
        }
        if fenced {
            fs::remove_file(marker)?;
        }
        Ok(true)
    }

    fn terminal_source(&self, session_id: &str, config: &Config) -> Result<bool> {
        let _guard = self.source_index.lock().expect("memory source index lock");
        let path = self.source_path(session_id)?;
        ensure_directory(&self.source_dir())?;
        let fence = path.with_extension("terminal");
        let existing = regular_file(&fence)?
            .map(read_state::<SourceFence>)
            .transpose()?;
        if let Some(SourceFence::CommittedDelete { session_id: id }) = &existing {
            ensure!(id == session_id, "invalid copied source fence");
        } else {
            save_state(
                &fence,
                &SourceFence::CommittedDelete {
                    session_id: session_id.to_owned(),
                },
                existing.is_some(),
            )?;
        }
        if let Some(file) = regular_file(&path)? {
            let mut source: CopiedSource = read_state(file)?;
            ensure!(
                source.session_id == session_id,
                "invalid copied source record"
            );
            return self.tombstone_source(&path, &mut source, config);
        }
        Ok(true)
    }

    fn unfinished_removals(&self) -> Result<Vec<String>> {
        let _guard = self.source_index.lock().expect("memory source index lock");
        let entries = match self.source_dir().read_dir() {
            Ok(entries) => entries,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(error.into()),
        };
        let mut unfinished = Vec::new();
        for entry in entries {
            let path = entry?.path();
            if path.extension().is_none_or(|extension| extension != "json") {
                continue;
            }
            let Some(file) = regular_file(&path)? else {
                continue;
            };
            let source: CopiedSource = read_state(file)?;
            ensure!(
                path == self.source_path(&source.session_id)?,
                "invalid copied source record"
            );
            if self.removal_pending(&path, &source)? {
                unfinished.push(source.session_id);
            }
        }
        Ok(unfinished)
    }

    fn check_move_source(
        &self,
        from: &CaptureBinding,
        to: &CaptureBinding,
        session_id: &str,
    ) -> Result<()> {
        self.route(from)?;
        self.route(to)?;
        let _guard = self.source_index.lock().expect("memory source index lock");
        let path = self.source_path(session_id)?;
        let state: CopiedSource =
            read_state(regular_file(&path)?.context("Missing copied source")?)?;
        ensure!(
            state.binding == *from
                && state.session_id == session_id
                && !state.terminal
                && !state.tombstoned
                && regular_file(&path.with_extension("terminal"))?.is_none(),
            "Memory source has changed owners or was withdrawn"
        );
        self.bind_move_embeddings(from, to)
    }

    fn move_source(
        &self,
        from: &CaptureBinding,
        to: &CaptureBinding,
        session_id: &str,
        head: [u8; 32],
        move_id: &str,
    ) -> Result<MoveReceipt> {
        let _guard = self.source_index.lock().expect("memory source index lock");
        let (source, _) = self.route(from)?;
        let (destination, _) = self.route(to)?;
        let path = self.source_path(session_id)?;
        let mut saved: CopiedSource =
            read_state(regular_file(&path)?.context("Missing copied source")?)?;
        ensure!(
            saved.session_id == session_id
                && !saved.terminal
                && !saved.tombstoned
                && regular_file(&path.with_extension("terminal"))?.is_none(),
            "Memory source has been withdrawn"
        );
        let receipt_id = format!("move:{move_id}");
        if saved.binding == *to && saved.import_id == receipt_id {
            let scope = CopyScope::new(self.profile_id.clone(), session_id.to_owned())?;
            let proof =
                self.move_authority
                    .move_hermes_copy(source, destination, &scope, head, move_id)?;
            ensure!(
                proof.resulting_head == saved.source_sha256,
                "Saved move receipt changed"
            );
            return Ok(MoveReceipt {
                resulting_head: proof.resulting_head,
                source_work: proof.source_work,
                destination_work: proof.destination_work,
                work_phy: proof.work_phy,
            });
        }
        ensure!(
            saved.binding == *from || (source == destination && saved.binding == *to),
            "Memory source has changed owners"
        );
        let next = if source == destination {
            MoveReceipt::unchanged(head)
        } else {
            let scope = CopyScope::new(self.profile_id.clone(), session_id.to_owned())?;
            self.bind_move_embeddings(from, to)?;
            let receipt =
                self.move_authority
                    .move_hermes_copy(source, destination, &scope, head, move_id)?;
            saved.import_id = receipt_id;
            saved.latest_import = None;
            saved.source_sha256 = receipt.resulting_head;
            MoveReceipt {
                resulting_head: receipt.resulting_head,
                source_work: receipt.source_work,
                destination_work: receipt.destination_work,
                work_phy: receipt.work_phy,
            }
        };
        saved.binding = to.clone();
        save_state(&path, &saved, true)?;
        Ok(next)
    }

    fn resume_move(
        &self,
        binding: &CaptureBinding,
        phy: Option<[u8; 16]>,
        move_id: &str,
        route: &ProviderRoute,
    ) -> Result<bool> {
        let (owner, instance) = self.route(binding)?;
        let destination = phy.map(OwnerId::from_bytes);
        ensure!(
            destination.is_none() || destination == self.retention_phy,
            "Transferred private owner is unavailable"
        );
        let key = format!("move:{move_id}");
        let mut jobs = self.jobs.lock().expect("memory jobs lock");
        if jobs.get(&owner).is_some_and(|(_, job)| !job.is_finished()) {
            return Ok(false);
        }
        if let Some((name, job)) = jobs.remove(&owner) {
            let report = job.join();
            if name == key
                && report.is_ok_and(|r| r.state == reliquary_memory::ProcessingState::Ready)
            {
                return Ok(true);
            }
        }
        if let Some(runtime) = self.runtime_on_route(owner, instance, route)? {
            let job = instance.start_processing(
                owner,
                &runtime,
                ProcessOptions {
                    destination,
                    ..ProcessOptions::default()
                },
            )?;
            jobs.insert(owner, (key, job));
        }
        Ok(false)
    }

    fn rewind_source(
        &self,
        binding: &CaptureBinding,
        session_id: &str,
        event_id: &str,
        preceding_head: [u8; 32],
        last_surviving_message_uid: Option<&str>,
        config: &Config,
    ) -> Result<[u8; 32]> {
        let _guard = self.source_index.lock().expect("memory source index lock");
        let (owner, instance) = self.route(binding)?;
        if let Some(file) = regular_file(&self.source_path(session_id)?)? {
            let source: CopiedSource = read_state(file)?;
            ensure!(
                &source.binding == binding && source.session_id == session_id,
                "invalid copied source record"
            );
            self.stop_before_removal(owner, instance, &source, config)?;
        }
        let scope = CopyScope::new(self.profile_id.clone(), session_id.to_owned())?;
        instance
            .apply_hermes_copy_source_change(
                owner,
                &scope,
                preceding_head,
                event_id,
                CopySourceChange::Rewind {
                    last_surviving_message_uid: last_surviving_message_uid.map(str::to_owned),
                },
            )?
            .resulting_head_sha256
            .context("rewind did not retain a copied source head")
    }
    fn search_user_archive(
        &self,
        sources: &dyn MemorySources,
        projects: &[Project],
        project_id: Option<&str>,
        include_related: bool,
        query: &str,
        config: &Config,
    ) -> Result<Vec<UserArchiveHit>> {
        self.search_user_archive_on_route(
            sources,
            projects,
            project_id,
            include_related,
            query,
            &ProviderRoute::new(config.clone(), None),
        )
    }

    fn search_user_archive_on_route(
        &self,
        sources: &dyn MemorySources,
        projects: &[Project],
        project_id: Option<&str>,
        include_related: bool,
        query: &str,
        route: &ProviderRoute,
    ) -> Result<Vec<UserArchiveHit>> {
        ensure!(
            route.config.api_key.is_empty() || !query.contains(&route.config.api_key),
            "Invalid Archive query"
        );
        let mut hits = Vec::new();
        for (owner, name) in self.archive_routes(projects, project_id, include_related)? {
            let instance = self
                .instances
                .get(&owner)
                .context("Archive owner unavailable")?;
            let runtime = self
                .runtime_on_route(owner, instance, route)?
                .context("Configure an Archive embedding endpoint first")?;
            let options = reliquary_memory::ArchiveSearchOptions {
                limit: Some(3),
                embedding_route: None,
            };
            let search = match instance.search_archive(
                owner,
                &mercury_engine::native_memory::redact_text(query),
                options,
                &runtime,
            ) {
                Ok(search) => search,
                Err(error) if error.kind() == reliquary_memory::ProductErrorKind::Unavailable => {
                    continue;
                }
                Err(error) => return Err(error.into()),
            };
            for hit in search.hits {
                let Some(rows) = instance.read_hermes_archive_range(
                    owner,
                    &hit.conversation_id,
                    &hit.start_node_id,
                    &hit.end_node_id,
                    search.source_archive_version,
                )?
                else {
                    continue;
                };
                let mut pending = false;
                for row in &rows {
                    if self.persistent_agent && owner == self.general {
                        let path = self.source_path(&row.source.session_id)?;
                        let Some(file) = regular_file(&path)? else {
                            pending = true;
                            break;
                        };
                        let copied: CopiedSource = read_state(file)?;
                        if copied.session_id != row.source.session_id
                            || !self.archive_source_visible(
                                &copied,
                                projects,
                                project_id,
                                include_related,
                            )
                        {
                            pending = true;
                            break;
                        }
                    }
                    if row.source.profile_id != self.profile_id
                        || self.source_change_pending(sources, &row.source.session_id)?
                    {
                        pending = true;
                        break;
                    }
                }
                if pending {
                    continue;
                }
                let mut excerpt = rows
                    .into_iter()
                    .map(|row| row.archive.content)
                    .collect::<Vec<_>>()
                    .join("\n");
                if mercury_engine::memory_capture::contains_inline_data(&excerpt)
                    || (!route.config.api_key.is_empty() && excerpt.contains(&route.config.api_key))
                {
                    continue;
                }
                excerpt = mercury_engine::native_memory::redact_text(&excerpt);
                excerpt.truncate(excerpt.floor_char_boundary(excerpt.len().min(2000)));
                hits.push((
                    hit.score,
                    UserArchiveHit {
                        rel: name.into(),
                        text: excerpt,
                    },
                ));
            }
        }
        hits.sort_by(|left, right| right.0.total_cmp(&left.0));
        Ok(hits.into_iter().take(10).map(|(_, hit)| hit).collect())
    }

    fn query(
        self: Arc<Self>,
        sources: Arc<dyn MemorySources>,
        binding: CaptureBinding,
        turn: MemoryTurn,
    ) -> Arc<dyn MemoryQuery> {
        Arc::new(crate::query::GatewayMemoryQuery::new(
            self, sources, binding, turn,
        ))
    }
}

pub(super) fn ensure_directory(dir: &Path) -> Result<()> {
    #[allow(unused_mut)]
    let mut builder = fs::DirBuilder::new();
    // Copied conversations are private to the user.
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    match builder.create(dir) {
        Ok(()) => {}
        Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error.into()),
    }
    let meta = dir.symlink_metadata()?;
    ensure!(
        meta.is_dir() && !meta.is_symlink(),
        "invalid Reliquary state directory"
    );
    Ok(())
}

pub(super) fn save_new_state<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    save_state(path, value, false)
}

pub(super) fn save_state<T: Serialize>(path: &Path, value: &T, replace: bool) -> Result<()> {
    let dir = path.parent().context("Reliquary state has no directory")?;
    let mut file = tempfile::NamedTempFile::new_in(dir)?;
    serde_json::to_writer(&mut file, value)?;
    file.write_all(b"\n")?;
    file.as_file().sync_all()?;
    if replace {
        file.persist(path).map_err(|error| error.error)?;
    } else {
        file.persist_noclobber(path).map_err(|error| error.error)?;
    }
    #[cfg(unix)]
    File::open(dir)?.sync_all()?;
    Ok(())
}

pub(super) fn hex(digest: &[u8; 32]) -> String {
    use std::fmt::Write;
    let mut encoded = String::with_capacity(64);
    for byte in digest {
        write!(encoded, "{byte:02x}").expect("write to String");
    }
    encoded
}

#[cfg(test)]
mod tests;
