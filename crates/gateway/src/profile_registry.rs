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

use Access::*;

const REGISTRY: &[(&str, Access)] = &[
    ("agents.list", Native),
    ("bot_delivery.list", Native),
    ("bot_relay.cancel", Native),
    ("bot_relay.deliver", Native),
    ("bot_relay.outbox.drain", Native),
    ("bot_relay.reply", Native),
    ("bot_relay.roster.sync", Native),
    ("bot_relay.settle", Native),
    ("command.complete", StockRead),
    ("command.dispatch", StockRead),
    ("command.resolve", StockRead),
    ("complete.path", Local),
    ("complete.slash", StockRead),
    ("config.get", Native),
    ("config.set", Local),
    ("config.show", Native),
    ("connectors.catalog", Native),
    ("connectors.list", Native),
    ("connectors.policy.get", Native),
    ("connectors.policy.set", Local),
    ("connectors.tools", Native),
    ("cron.cancel", Local),
    ("cron.manage", Native),
    ("cron.recover", Native),
    ("cron.status", StockRead),
    ("cron.submit", Local),
    ("delegation.pause", Native),
    ("delegation.status", Native),
    ("display.install", Local),
    ("display.lease.acquire", Local),
    ("display.lease.release", Local),
    ("display.start", Local),
    ("display.status", Native),
    ("display.stop", Local),
    ("display.thumbnail", Local),
    ("free_tier.ack_notice", Local),
    ("free_tier.challenge_result", Local),
    ("free_tier.provision", Local),
    ("free_tier.status", Native),
    ("i18n.catalog", Native),
    ("i18n.languages", Native),
    ("image.attach", Local),
    ("image.attach_bytes", Native),
    ("image.detach", Native),
    ("inbox.list", Native),
    ("inbox.read", Native),
    ("insights.get", Native),
    ("llm.oneshot", Member),
    ("machine.facts", Native),
    ("mcp.catalog", Native),
    ("mcp.servers.add", Local),
    ("mcp.servers.list", StockRead),
    ("mcp.servers.oauth.callback", Local),
    ("mcp.servers.oauth.cancel", Local),
    ("mcp.servers.oauth.poll", Local),
    ("mcp.servers.oauth.start", Local),
    ("mcp.servers.remove", Local),
    ("mcp.servers.set_api_key", Local),
    ("mcp.servers.status", Native),
    ("mcp.servers.test", Local),
    ("media.attach", Local),
    ("media.attach_bytes", Native),
    ("memory.notes", Local),
    ("model.options", StockRead),
    ("onboarding.state", Probe),
    ("plugins.catalog.lookup", Native),
    ("plugins.list", StockRead),
    ("plugins.manage", Native),
    ("profiles.configure", Local),
    ("profiles.create", Local),
    ("profiles.describe", StockRead),
    ("profiles.get_asset", Native),
    ("profiles.list", StockRead),
    ("profiles.set_asset", Local),
    ("project.facts", Native),
    ("projects.add_folder", Local),
    ("projects.archive", Local),
    ("projects.create", Local),
    ("projects.delete", Local),
    ("projects.discover_repos", Native),
    ("projects.for_cwd", Native),
    ("projects.get", StockRead),
    ("projects.list", StockRead),
    ("projects.project_sessions", StockRead),
    ("projects.record_repos", Local),
    ("projects.remove_folder", Local),
    ("projects.set_active", Local),
    ("projects.set_primary", Local),
    ("projects.tree", StockRead),
    ("projects.update", Local),
    ("prompt.btw", Native),
    ("reload.env", Native),
    ("reload.mcp", Native),
    ("rollback.diff", Local),
    ("rollback.list", Native),
    ("rollback.session_diff", Native),
    ("rollback.restore", Local),
    ("session.archive", Member),
    ("session.branch_stored", Member),
    ("session.compress", Native),
    ("session.context.refresh", Local),
    ("session.context_breakdown", Native),
    ("session.delete", Member),
    ("session.most_recent", StockRead),
    ("session.prune", Local),
    ("session.save", Member),
    ("session.search", Native),
    ("session.search.rebuild", Local),
    ("session.set_hidden", Member),
    ("session.undo", Native),
    ("session.usage", Native),
    ("session.workspace.move", Member),
    ("setup.runtime_check", Probe),
    ("setup.status", Probe),
    ("skill.curator.configure", Local),
    ("skill.curator.consolidate", Local),
    ("skill.curator.pause", Local),
    ("skill.curator.pin", Local),
    ("skill.curator.restore", Local),
    ("skill.curator.resume", Local),
    ("skill.curator.status", Local),
    ("skill.learning.graph", Local),
    ("skill.protect", Local),
    ("skill.review.approve", Local),
    ("skill.review.get", Local),
    ("skill.review.list", Local),
    ("skill.review.reject", Local),
    ("skill.rollback", Local),
    ("skills.reload", Native),
    ("spawn_tree.list", Native),
    ("spawn_tree.load", Native),
    ("spawn_tree.save", Local),
    ("subagent.interrupt", Native),
    ("subagent.list", Native),
    ("subagent.roster", Native),
    ("subagent.steer", Native),
    ("subagent.tail", Native),
    ("system.battery", Native),
    ("terminal.resize", Member),
    ("tools.configure", Local),
    ("tools.list", Native),
    ("tools.show", Native),
    ("toolsets.list", Native),
    ("usage.bars", Native),
    ("verification.status", Native),
    ("worker.adopt", Local),
    ("worker.persist", Local),
    ("worker.register", Local),
];

const fn names() -> [&'static str; REGISTRY.len()] {
    let mut names = [""; REGISTRY.len()];
    let mut index = 0;
    while index < REGISTRY.len() {
        names[index] = REGISTRY[index].0;
        index += 1;
    }
    names
}

pub(crate) const METHODS: &[&str] = &names();

pub(crate) fn access(method: &str) -> Option<Access> {
    REGISTRY
        .iter()
        .find(|entry| entry.0 == method)
        .map(|entry| entry.1)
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

    #[test]
    fn discovery_is_unique_and_preserves_every_access_rule() {
        let mut seen = std::collections::BTreeSet::new();
        for &(name, rule) in REGISTRY {
            assert!(seen.insert(name), "Duplicate profile method {name}");
            assert_eq!(access(name), Some(rule));
        }
        assert_eq!(seen.len(), METHODS.len());
        assert_eq!(access("unknown.method"), None);
        assert_eq!(access("terminal.resize"), Some(Member));
        assert_eq!(access("plugins.manage"), Some(Native));
        assert_eq!(access("plugins.list"), Some(StockRead));
        assert_eq!(access("cron.submit"), Some(Local));
        assert_eq!(access("setup.status"), Some(Probe));
    }
}
