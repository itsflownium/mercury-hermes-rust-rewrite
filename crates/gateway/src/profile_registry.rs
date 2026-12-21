//! Static transport rules for the profile RPC namespace. Each method is
//! declared once, in discovery order. Session grants, team policy and
//! parameter-dependent writes still require checks at dispatch.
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

// Keep the wire name, Rust dispatch variant and transport rule together.
// Duplicate names fail here. The handler match has no catch-all, so a new
// registration must also supply a handler.
macro_rules! profile_methods {
    ($($variant:ident => ($name:literal, $rule:ident),)+) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        pub(crate) enum Method {
            $($variant,)+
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
    AgentsList => ("agents.list", Native),
    BotDeliveryList => ("bot_delivery.list", Native),
    BotRelayCancel => ("bot_relay.cancel", Native),
    BotRelayDeliver => ("bot_relay.deliver", Native),
    BotRelayOutboxDrain => ("bot_relay.outbox.drain", Native),
    BotRelayReply => ("bot_relay.reply", Native),
    BotRelayRosterSync => ("bot_relay.roster.sync", Native),
    BotRelaySettle => ("bot_relay.settle", Native),
    CommandComplete => ("command.complete", StockRead),
    CommandDispatch => ("command.dispatch", StockRead),
    CommandResolve => ("command.resolve", StockRead),
    CompletePath => ("complete.path", Local),
    CompleteSlash => ("complete.slash", StockRead),
    ConfigGet => ("config.get", Native),
    ConfigSet => ("config.set", Local),
    ConfigShow => ("config.show", Native),
    ConnectorsCatalog => ("connectors.catalog", Native),
    ConnectorsList => ("connectors.list", Native),
    ConnectorsPolicyGet => ("connectors.policy.get", Native),
    ConnectorsPolicySet => ("connectors.policy.set", Local),
    ConnectorsTools => ("connectors.tools", Native),
    CronCancel => ("cron.cancel", Local),
    CronManage => ("cron.manage", Native),
    CronRecover => ("cron.recover", Native),
    CronStatus => ("cron.status", StockRead),
    CronSubmit => ("cron.submit", Local),
    DelegationPause => ("delegation.pause", Native),
    DelegationStatus => ("delegation.status", Native),
    DisplayInstall => ("display.install", Local),
    DisplayLeaseAcquire => ("display.lease.acquire", Local),
    DisplayLeaseRelease => ("display.lease.release", Local),
    DisplayStart => ("display.start", Local),
    DisplayStatus => ("display.status", Native),
    DisplayStop => ("display.stop", Local),
    DisplayThumbnail => ("display.thumbnail", Local),
    FreeTierAckNotice => ("free_tier.ack_notice", Local),
    FreeTierChallengeResult => ("free_tier.challenge_result", Local),
    FreeTierProvision => ("free_tier.provision", Local),
    FreeTierStatus => ("free_tier.status", Native),
    I18nCatalog => ("i18n.catalog", Native),
    I18nLanguages => ("i18n.languages", Native),
    ImageAttach => ("image.attach", Local),
    ImageAttachBytes => ("image.attach_bytes", Native),
    ImageDetach => ("image.detach", Native),
    InboxList => ("inbox.list", Native),
    InboxRead => ("inbox.read", Native),
    InsightsGet => ("insights.get", Native),
    LlmOneshot => ("llm.oneshot", Member),
    MachineFacts => ("machine.facts", Native),
    McpCatalog => ("mcp.catalog", Native),
    McpServersAdd => ("mcp.servers.add", Local),
    McpServersList => ("mcp.servers.list", StockRead),
    McpServersOauthCallback => ("mcp.servers.oauth.callback", Local),
    McpServersOauthCancel => ("mcp.servers.oauth.cancel", Local),
    McpServersOauthPoll => ("mcp.servers.oauth.poll", Local),
    McpServersOauthStart => ("mcp.servers.oauth.start", Local),
    McpServersRemove => ("mcp.servers.remove", Local),
    McpServersSetApiKey => ("mcp.servers.set_api_key", Local),
    McpServersStatus => ("mcp.servers.status", Native),
    McpServersTest => ("mcp.servers.test", Local),
    MediaAttach => ("media.attach", Local),
    MediaAttachBytes => ("media.attach_bytes", Native),
    MemoryNotes => ("memory.notes", Local),
    ModelOptions => ("model.options", StockRead),
    OnboardingState => ("onboarding.state", Probe),
    PdfAttach => ("pdf.attach", Native),
    PluginsCatalogLookup => ("plugins.catalog.lookup", Native),
    PluginsList => ("plugins.list", StockRead),
    PluginsManage => ("plugins.manage", Native),
    ProfilesConfigure => ("profiles.configure", Local),
    ProfilesCreate => ("profiles.create", Local),
    ProfilesDescribe => ("profiles.describe", StockRead),
    ProfilesGetAsset => ("profiles.get_asset", Native),
    ProfilesList => ("profiles.list", StockRead),
    ProfilesSetAsset => ("profiles.set_asset", Local),
    ProjectFacts => ("project.facts", Native),
    ProjectsAddFolder => ("projects.add_folder", Local),
    ProjectsArchive => ("projects.archive", Local),
    ProjectsCreate => ("projects.create", Local),
    ProjectsDelete => ("projects.delete", Local),
    ProjectsDiscoverRepos => ("projects.discover_repos", Native),
    ProjectsForCwd => ("projects.for_cwd", Native),
    ProjectsGet => ("projects.get", StockRead),
    ProjectsList => ("projects.list", StockRead),
    ProjectsProjectSessions => ("projects.project_sessions", StockRead),
    ProjectsRecordRepos => ("projects.record_repos", Local),
    ProjectsRemoveFolder => ("projects.remove_folder", Local),
    ProjectsSetActive => ("projects.set_active", Local),
    ProjectsSetPrimary => ("projects.set_primary", Local),
    ProjectsTree => ("projects.tree", StockRead),
    ProjectsUpdate => ("projects.update", Local),
    PromptBtw => ("prompt.btw", Native),
    ReloadEnv => ("reload.env", Native),
    ReloadMcp => ("reload.mcp", Native),
    RollbackDiff => ("rollback.diff", Local),
    RollbackList => ("rollback.list", Native),
    RollbackSessionDiff => ("rollback.session_diff", Native),
    RollbackRestore => ("rollback.restore", Local),
    SessionArchive => ("session.archive", Member),
    SessionBranchStored => ("session.branch_stored", Member),
    SessionCompress => ("session.compress", Native),
    SessionContextRefresh => ("session.context.refresh", Local),
    SessionContextBreakdown => ("session.context_breakdown", Native),
    SessionDelete => ("session.delete", Member),
    SessionMostRecent => ("session.most_recent", StockRead),
    SessionPrune => ("session.prune", Local),
    SessionSave => ("session.save", Member),
    SessionSearch => ("session.search", Native),
    SessionSearchRebuild => ("session.search.rebuild", Local),
    SessionSetHidden => ("session.set_hidden", Member),
    SessionUndo => ("session.undo", Native),
    SessionUsage => ("session.usage", Native),
    SessionWorkspaceMove => ("session.workspace.move", Member),
    SetupRuntimeCheck => ("setup.runtime_check", Probe),
    SetupStatus => ("setup.status", Probe),
    SkillCuratorConfigure => ("skill.curator.configure", Local),
    SkillCuratorConsolidate => ("skill.curator.consolidate", Local),
    SkillCuratorPause => ("skill.curator.pause", Local),
    SkillCuratorPin => ("skill.curator.pin", Local),
    SkillCuratorRestore => ("skill.curator.restore", Local),
    SkillCuratorResume => ("skill.curator.resume", Local),
    SkillCuratorStatus => ("skill.curator.status", Local),
    SkillLearningGraph => ("skill.learning.graph", Local),
    SkillProtect => ("skill.protect", Local),
    SkillReviewApprove => ("skill.review.approve", Local),
    SkillReviewGet => ("skill.review.get", Local),
    SkillReviewList => ("skill.review.list", Local),
    SkillReviewReject => ("skill.review.reject", Local),
    SkillRollback => ("skill.rollback", Local),
    SkillsReload => ("skills.reload", Native),
    SpawnTreeList => ("spawn_tree.list", Native),
    SpawnTreeLoad => ("spawn_tree.load", Native),
    SpawnTreeSave => ("spawn_tree.save", Local),
    SubagentInterrupt => ("subagent.interrupt", Native),
    SubagentList => ("subagent.list", Native),
    SubagentRoster => ("subagent.roster", Native),
    SubagentSteer => ("subagent.steer", Native),
    SubagentTail => ("subagent.tail", Native),
    SystemBattery => ("system.battery", Native),
    TerminalResize => ("terminal.resize", Member),
    ToolsConfigure => ("tools.configure", Local),
    ToolsList => ("tools.list", Native),
    ToolsShow => ("tools.show", Native),
    ToolsetsList => ("toolsets.list", Native),
    UsageBars => ("usage.bars", Native),
    VerificationStatus => ("verification.status", Native),
    WorkerAdopt => ("worker.adopt", Local),
    WorkerPersist => ("worker.persist", Local),
    WorkerRegister => ("worker.register", Local),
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
