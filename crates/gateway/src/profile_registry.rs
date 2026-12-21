//! One entry per profile RPC binds its wire name, handler, transport rule,
//! and required Teams actions in discovery order. Dispatch still validates
//! the peer, the live resource and the supplied parameters.
use serde_json::Value;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Access {
    Native,
    /// Readable before an authenticated stock desktop opens a native chat.
    StockRead,
    /// Readiness probe available before profile authentication.
    Probe,
    /// Changes or sensitive reads reserved for the local profile client.
    Local,
    /// A local operation also available to an explicitly authorized member.
    Member,
}

impl Access {
    pub(crate) fn restricted(self) -> bool {
        matches!(self, Self::Local | Self::Member)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Target {
    Public,
    Admission,
    Profile,
    ProviderAdministration,
    UnscopedProfile,
    Session,
    SessionCreate,
    SessionCollection,
    BulkSessions,
    Project,
    ProjectCollection,
    ProjectPath,
    Bot,
    BotCollection,
    Group,
    GroupCollection,
    Workspace,
    Routine,
    Messaging,
    Slash,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Operation {
    pub target: Target,
    pub actions: &'static [&'static str],
}

pub(crate) const fn on(target: Target, actions: &'static [&'static str]) -> Operation {
    Operation { target, actions }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ClassificationError {
    UnknownMethod,
    UnknownAction,
}

use Target::*;

// Parameterized entries use the same typed parsers as their dispatch gates.
// Duplicate names fail here. The handler match has no catch-all, so a new
// registration must also supply a handler.
macro_rules! profile_methods {
    ($params:ident; $($variant:ident => ($name:literal, $rule:ident, $effect:expr),)+) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        pub(crate) enum Method {
            $($variant,)+
        }

        impl Method {
            pub(crate) fn team_operation(
                self,
                $params: &Value,
            ) -> Result<Operation, ClassificationError> {
                Ok(match self {
                    $(Self::$variant => $effect,)+
                })
            }
        }

        pub(crate) const METHODS: &[&str] = &[$($name,)+];

        #[deny(unreachable_patterns)]
        pub(crate) fn resolve(name: &str) -> Option<(Method, Access)> {
            match name {
                $($name => Some((Method::$variant, Access::$rule)),)+
                _ => None,
            }
        }
    };
}

profile_methods! {
    params;
    AgentsList => ("agents.list", Native, on(BotCollection, &["view_bots"])),
    // The desktop relay spans profiles and has no member resource boundary.
    BotDeliveryList => ("bot_delivery.list", Native, on(UnscopedProfile, &[])),
    BotRelayCancel => ("bot_relay.cancel", Native, on(UnscopedProfile, &[])),
    BotRelayDeliver => ("bot_relay.deliver", Native, on(UnscopedProfile, &[])),
    BotRelayOutboxDrain => ("bot_relay.outbox.drain", Native, on(UnscopedProfile, &[])),
    BotRelayReply => ("bot_relay.reply", Native, on(UnscopedProfile, &[])),
    BotRelayRosterSync => ("bot_relay.roster.sync", Native, on(UnscopedProfile, &[])),
    BotRelaySettle => ("bot_relay.settle", Native, on(UnscopedProfile, &[])),
    CommandComplete => ("command.complete", StockRead, on(Profile, &["discover_commands"])),
    // The handler rechecks the target command's own access and session grant.
    CommandDispatch => ("command.dispatch", StockRead, on(Profile, &["discover_commands"])),
    CommandResolve => ("command.resolve", StockRead, on(Profile, &["discover_commands"])),
    CompletePath => ("complete.path", Local, on(Workspace, &["browse_workspace_paths"])),
    CompleteSlash => ("complete.slash", StockRead, on(Profile, &["discover_commands"])),
    ConfigGet => ("config.get", Native, on(Profile, &["read_configuration"])),
    ConfigSet => ("config.set", Local, on(Profile, &["set_configuration"])),
    ConfigShow => ("config.show", Native, on(Profile, &["read_configuration"])),
    // Classification names the effect. Connector administration stays off
    // the member discovery list, including the read operations.
    ConnectorsCatalog => ("connectors.catalog", Native, on(Profile, &["view_connector_state"])),
    ConnectorsList => ("connectors.list", Native, on(Profile, &["view_connector_state"])),
    ConnectorsPolicyGet => ("connectors.policy.get", Native, on(Profile, &["view_connector_state"])),
    ConnectorsPolicySet => ("connectors.policy.set", Local, on(Profile, &["configure_connector_policy"])),
    ConnectorsTools => ("connectors.tools", Native, on(Profile, &["view_connector_state"])),
    CronCancel => ("cron.cancel", Local, on(Routine, &["cancel_routine", "view_routines"])),
    CronManage => ("cron.manage", Native, cron_operation(params)?),
    CronRecover => ("cron.recover", Native, recover_operation(params)),
    CronStatus => ("cron.status", StockRead, on(Routine, &["view_routines"])),
    CronSubmit => ("cron.submit", Local, submit_operation(params)),
    DelegationPause => ("delegation.pause", Native, on(UnscopedProfile, &[])),
    DelegationStatus => ("delegation.status", Native, on(UnscopedProfile, &[])),
    DisplayInstall => ("display.install", Local, on(UnscopedProfile, &[])),
    DisplayLeaseAcquire => ("display.lease.acquire", Local, on(UnscopedProfile, &[])),
    DisplayLeaseRelease => ("display.lease.release", Local, on(UnscopedProfile, &[])),
    DisplayStart => ("display.start", Local, on(UnscopedProfile, &[])),
    DisplayStatus => ("display.status", Native, on(UnscopedProfile, &[])),
    DisplayStop => ("display.stop", Local, on(UnscopedProfile, &[])),
    DisplayThumbnail => ("display.thumbnail", Local, on(UnscopedProfile, &[])),
    FreeTierAckNotice => ("free_tier.ack_notice", Local, on(UnscopedProfile, &[])),
    FreeTierChallengeResult => ("free_tier.challenge_result", Local, on(UnscopedProfile, &[])),
    FreeTierProvision => ("free_tier.provision", Local, on(UnscopedProfile, &[])),
    FreeTierStatus => ("free_tier.status", Native, on(UnscopedProfile, &[])),
    I18nCatalog => ("i18n.catalog", Native, on(Public, &[])),
    I18nLanguages => ("i18n.languages", Native, on(Public, &[])),
    // Host paths require the local client. Inline bytes carry a session grant.
    ImageAttach => ("image.attach", Local, on(UnscopedProfile, &[])),
    ImageAttachBytes => ("image.attach_bytes", Native, on(Session, &["attach_files"])),
    ImageDetach => ("image.detach", Native, on(Session, &["attach_files"])),
    InboxList => ("inbox.list", Native, on(UnscopedProfile, &[])),
    InboxRead => ("inbox.read", Native, on(UnscopedProfile, &[])),
    InsightsGet => ("insights.get", Native, on(Profile, &["view_gateway_diagnostics"])),
    LlmOneshot => ("llm.oneshot", Member, on(Profile, &["invoke_model"])),
    MachineFacts => ("machine.facts", Native, on(Profile, &["view_system_status"])),
    McpCatalog => ("mcp.catalog", Native, on(Profile, &["discover_mcp_servers"])),
    McpServersAdd => ("mcp.servers.add", Local, on(UnscopedProfile, &[])),
    McpServersList => ("mcp.servers.list", StockRead, on(Profile, &["discover_mcp_servers"])),
    McpServersOauthCallback => ("mcp.servers.oauth.callback", Local, on(UnscopedProfile, &[])),
    McpServersOauthCancel => ("mcp.servers.oauth.cancel", Local, on(UnscopedProfile, &[])),
    McpServersOauthPoll => ("mcp.servers.oauth.poll", Local, on(UnscopedProfile, &[])),
    McpServersOauthStart => ("mcp.servers.oauth.start", Local, on(UnscopedProfile, &[])),
    McpServersRemove => ("mcp.servers.remove", Local, on(UnscopedProfile, &[])),
    McpServersSetApiKey => ("mcp.servers.set_api_key", Local, on(UnscopedProfile, &[])),
    McpServersStatus => ("mcp.servers.status", Native, on(Profile, &["discover_mcp_servers"])),
    McpServersTest => ("mcp.servers.test", Local, on(Profile, &["discover_mcp_servers"])),
    MediaAttach => ("media.attach", Local, on(UnscopedProfile, &[])),
    MediaAttachBytes => ("media.attach_bytes", Native, on(Session, &["attach_files"])),
    MemoryNotes => ("memory.notes", Local, on(UnscopedProfile, &[])),
    ModelOptions => ("model.options", StockRead, on(Profile, &["view_model_options"])),
    OnboardingState => ("onboarding.state", Probe, on(UnscopedProfile, &[])),
    PdfAttach => ("pdf.attach", Native, pdf_attach_operation(params)),
    PluginsCatalogLookup => ("plugins.catalog.lookup", Native, on(Profile, &["discover_plugins"])),
    PluginsList => ("plugins.list", StockRead, on(Profile, &["discover_plugins"])),
    PluginsManage => ("plugins.manage", Native, plugin_operation(params)?),
    ProfilesConfigure => ("profiles.configure", Local, on(Profile, &["edit_profile"])),
    ProfilesCreate => ("profiles.create", Local, on(Profile, &["create_profile"])),
    ProfilesDescribe => ("profiles.describe", StockRead, on(Profile, &["view_profile"])),
    ProfilesGetAsset => ("profiles.get_asset", Native, on(Profile, &["view_profile"])),
    ProfilesList => ("profiles.list", StockRead, on(Profile, &["view_profile"])),
    ProfilesSetAsset => ("profiles.set_asset", Local, on(Profile, &["edit_profile"])),
    ProjectFacts => ("project.facts", Native, on(Profile, &["view_setup"])),
    ProjectsAddFolder => ("projects.add_folder", Local, on(Project, &["edit_project"])),
    ProjectsArchive => ("projects.archive", Local, on(Project, &["archive_project"])),
    ProjectsCreate => ("projects.create", Local, create_project_operation(params)),
    ProjectsDelete => ("projects.delete", Local, on(Project, &["delete_project"])),
    ProjectsDiscoverRepos => ("projects.discover_repos", Native, on(ProjectCollection, &["view_project"])),
    ProjectsForCwd => ("projects.for_cwd", Native, on(ProjectPath, &["view_project"])),
    ProjectsGet => ("projects.get", StockRead, on(Project, &["view_project"])),
    ProjectsList => ("projects.list", StockRead, on(ProjectCollection, &["view_project"])),
    ProjectsProjectSessions => ("projects.project_sessions", StockRead, on(Project, &["view_project"])),
    ProjectsRecordRepos => ("projects.record_repos", Local, on(UnscopedProfile, &[])),
    ProjectsRemoveFolder => ("projects.remove_folder", Local, on(Project, &["edit_project"])),
    ProjectsSetActive => ("projects.set_active", Local, on(Project, &["select_project"])),
    ProjectsSetPrimary => ("projects.set_primary", Local, on(Project, &["edit_project"])),
    ProjectsTree => ("projects.tree", StockRead, on(ProjectCollection, &["view_project"])),
    ProjectsUpdate => ("projects.update", Local, on(Project, &["edit_project"])),
    PromptBtw => ("prompt.btw", Native, on(Session, &["view_session", "use_session"])),
    ReloadEnv => ("reload.env", Native, on(Profile, &["reload_env"])),
    ReloadMcp => ("reload.mcp", Native, on(Profile, &["reload_mcp"])),
    RollbackDiff => ("rollback.diff", Local, on(Session, &["view_diffs"])),
    RollbackList => ("rollback.list", Native, on(Session, &["view_snapshots"])),
    RollbackSessionDiff => ("rollback.session_diff", Native, on(Session, &["view_session"])),
    RollbackRestore => ("rollback.restore", Local, on(Session, &["restore_snapshot"])),
    SessionArchive => ("session.archive", Member, on(Session, &["archive_session"])),
    SessionBranchStored => ("session.branch_stored", Member, on(SessionCreate, &["create_session", "view_session"])),
    SessionCompress => ("session.compress", Native, on(Session, &["compress_session"])),
    SessionContextRefresh => ("session.context.refresh", Local, on(UnscopedProfile, &[])),
    SessionContextBreakdown => ("session.context_breakdown", Native, on(Session, &["view_session"])),
    SessionDelete => ("session.delete", Member, on(Session, &["delete_session"])),
    SessionMostRecent => ("session.most_recent", StockRead, on(SessionCollection, &["view_session"])),
    SessionPrune => ("session.prune", Local, on(BulkSessions, &["delete_session"])),
    SessionSave => ("session.save", Member, on(Session, &["view_session"])),
    SessionSearch => ("session.search", Native, on(UnscopedProfile, &[])),
    SessionSearchRebuild => ("session.search.rebuild", Local, on(UnscopedProfile, &[])),
    SessionSetHidden => ("session.set_hidden", Member, on(Session, &["archive_session"])),
    SessionUndo => ("session.undo", Native, on(Session, &["rewind_session"])),
    SessionUsage => ("session.usage", Native, on(Session, &["view_session"])),
    SessionWorkspaceMove => ("session.workspace.move", Member, on(Session, &["set_session_cwd"])),
    SetupRuntimeCheck => ("setup.runtime_check", Probe, on(Profile, &["check_runtime"])),
    SetupStatus => ("setup.status", Probe, on(Profile, &["view_setup"])),
    SkillCuratorConfigure => ("skill.curator.configure", Local, on(UnscopedProfile, &[])),
    SkillCuratorConsolidate => ("skill.curator.consolidate", Local, on(UnscopedProfile, &[])),
    SkillCuratorPause => ("skill.curator.pause", Local, on(UnscopedProfile, &[])),
    SkillCuratorPin => ("skill.curator.pin", Local, on(UnscopedProfile, &[])),
    SkillCuratorRestore => ("skill.curator.restore", Local, on(UnscopedProfile, &[])),
    SkillCuratorResume => ("skill.curator.resume", Local, on(UnscopedProfile, &[])),
    SkillCuratorStatus => ("skill.curator.status", Local, on(UnscopedProfile, &[])),
    SkillLearningGraph => ("skill.learning.graph", Local, on(UnscopedProfile, &[])),
    SkillProtect => ("skill.protect", Local, on(UnscopedProfile, &[])),
    SkillReviewApprove => ("skill.review.approve", Local, on(UnscopedProfile, &[])),
    SkillReviewGet => ("skill.review.get", Local, on(UnscopedProfile, &[])),
    SkillReviewList => ("skill.review.list", Local, on(UnscopedProfile, &[])),
    SkillReviewReject => ("skill.review.reject", Local, on(UnscopedProfile, &[])),
    SkillRollback => ("skill.rollback", Local, on(UnscopedProfile, &[])),
    SkillsReload => ("skills.reload", Native, on(Profile, &["reload_skills"])),
    SpawnTreeList => ("spawn_tree.list", Native, on(Profile, &["view_profile"])),
    SpawnTreeLoad => ("spawn_tree.load", Native, on(Profile, &["view_profile"])),
    SpawnTreeSave => ("spawn_tree.save", Local, on(Profile, &["edit_profile"])),
    SubagentInterrupt => ("subagent.interrupt", Native, on(Session, &["interrupt_turn"])),
    SubagentList => ("subagent.list", Native, on(Session, &["view_session"])),
    SubagentRoster => ("subagent.roster", Native, on(Profile, &["view_profile"])),
    SubagentSteer => ("subagent.steer", Native, on(Session, &["steer_turn"])),
    SubagentTail => ("subagent.tail", Native, on(Session, &["view_session"])),
    SystemBattery => ("system.battery", Native, on(Profile, &["view_system_status"])),
    TerminalResize => ("terminal.resize", Member, resize_operation(params)),
    ToolsConfigure => ("tools.configure", Local, on(Profile, &["configure_tools"])),
    ToolsList => ("tools.list", Native, on(Profile, &["discover_tools"])),
    ToolsShow => ("tools.show", Native, on(Profile, &["discover_tools"])),
    ToolsetsList => ("toolsets.list", Native, on(Profile, &["discover_tools"])),
    UsageBars => ("usage.bars", Native, on(Profile, &["view_gateway_diagnostics"])),
    VerificationStatus => ("verification.status", Native, on(Profile, &["view_setup"])),
    WorkerAdopt => ("worker.adopt", Local, on(UnscopedProfile, &[])),
    WorkerPersist => ("worker.persist", Local, on(UnscopedProfile, &[])),
    WorkerRegister => ("worker.register", Local, on(UnscopedProfile, &[])),
}

fn nonempty(params: &Value, field: &str) -> bool {
    params
        .get(field)
        .and_then(Value::as_str)
        .is_some_and(|value| !value.trim().is_empty())
}

fn inline_pdf(params: &Value) -> bool {
    nonempty(params, "content_base64") || nonempty(params, "data")
}

pub(crate) fn host_pdf_path(params: &Value) -> bool {
    !inline_pdf(params) && nonempty(params, "path")
}

fn pdf_attach_operation(params: &Value) -> Operation {
    if inline_pdf(params) {
        on(Session, &["attach_files"])
    } else {
        on(UnscopedProfile, &[])
    }
}

fn resize_operation(params: &Value) -> Operation {
    if params["cols"].is_null() {
        on(Session, &["view_session"])
    } else {
        on(Session, &["control_session"])
    }
}

fn create_project_operation(params: &Value) -> Operation {
    if params["use"] == true {
        on(Profile, &["create_project", "select_project"])
    } else {
        on(Profile, &["create_project"])
    }
}

fn plugin_operation(params: &Value) -> Result<Operation, ClassificationError> {
    let action = PluginAction::parse(params).ok_or(ClassificationError::UnknownAction)?;
    Ok(if action.writes() {
        on(Profile, &["manage_plugins"])
    } else {
        on(Profile, &["discover_plugins"])
    })
}

fn cron_operation(params: &Value) -> Result<Operation, ClassificationError> {
    let action = match params.get("action") {
        None | Some(Value::Null) => "list",
        Some(value) => value.as_str().ok_or(ClassificationError::UnknownAction)?,
    };
    Ok(match action {
        "list" => on(Routine, &["view_routines"]),
        "activate_import" | "resume" => on(Routine, &["resume_routine", "view_routines"]),
        "add" | "create" => on(Routine, &["create_routine", "view_routines"]),
        "pause" => on(Routine, &["pause_routine", "view_routines"]),
        "remove" | "delete" => on(Routine, &["delete_routine", "view_routines"]),
        "run" | "arm" | "fire" => on(Routine, &["run_routine", "view_routines"]),
        _ => return Err(ClassificationError::UnknownAction),
    })
}

fn submit_operation(params: &Value) -> Operation {
    if params
        .get("request_id")
        .is_some_and(|value| !value.is_null())
    {
        on(Routine, &["run_routine", "view_routines"])
    } else {
        on(Routine, &["create_routine", "view_routines"])
    }
}

pub(crate) fn observes_recovery(params: &Value) -> bool {
    params.get("job_id").is_some_and(|value| !value.is_null())
        || params
            .get("request_id")
            .is_some_and(|value| !value.is_null())
}

fn recover_operation(params: &Value) -> Operation {
    if observes_recovery(params) {
        on(Routine, &["view_routines"])
    } else {
        on(Routine, &["cancel_routine", "view_routines"])
    }
}

pub(crate) fn access(method: &str) -> Option<Access> {
    resolve(method).map(|(_, rule)| rule)
}

/// One parser for discovery, team classification and the actual handler.
/// Unknown or ill-typed actions never turn into list requests.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PluginAction {
    List,
    Inspect,
    Onboarding,
    Presence,
    Toggle,
    Install,
    InstallDesktop,
    RemoveDesktop,
    Update,
    Remove,
    Settings,
    UpdateAll,
    AutoUpdate,
}

impl PluginAction {
    pub(crate) fn parse(params: &Value) -> Option<Self> {
        let name = match params.get("action") {
            None | Some(Value::Null) => "list",
            Some(value) => value.as_str()?.trim(),
        };
        Some(match name {
            "" | "list" => Self::List,
            "inspect" => Self::Inspect,
            "onboarding" => Self::Onboarding,
            "presence" => Self::Presence,
            "toggle" => Self::Toggle,
            "install" => Self::Install,
            "install_desktop" => Self::InstallDesktop,
            "remove_desktop" => Self::RemoveDesktop,
            "update" => Self::Update,
            "remove" => Self::Remove,
            "settings" => Self::Settings,
            "update_all" => Self::UpdateAll,
            "auto_update" => Self::AutoUpdate,
            _ => return None,
        })
    }

    pub(crate) fn writes(self) -> bool {
        match self {
            Self::List | Self::Inspect | Self::Onboarding | Self::Presence => false,
            Self::Toggle
            | Self::Install
            | Self::InstallDesktop
            | Self::RemoveDesktop
            | Self::Update
            | Self::Remove
            | Self::Settings
            | Self::UpdateAll
            | Self::AutoUpdate => true,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Access::*;

    #[test]
    fn discovery_is_unique_and_preserves_every_access_rule() {
        let mut seen = std::collections::BTreeSet::new();
        for &name in METHODS {
            let (_, rule) = resolve(name).expect("every advertised name resolves");
            assert!(seen.insert(name), "Duplicate profile method {name}");
            assert_eq!(access(name), Some(rule));
            let (method, _) = resolve(name).unwrap();
            assert!(
                method.team_operation(&serde_json::json!({})).is_ok(),
                "{name}"
            );
        }
        assert_eq!(seen.len(), 149);
        assert_eq!(access("unknown.method"), None);
        assert_eq!(access("terminal.resize"), Some(Member));
        assert_eq!(access("plugins.manage"), Some(Native));
        assert_eq!(access("plugins.list"), Some(StockRead));
        assert_eq!(access("cron.submit"), Some(Local));
        assert_eq!(access("setup.status"), Some(Probe));
    }
}
