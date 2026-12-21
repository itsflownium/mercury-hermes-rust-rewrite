//! A round can ask the provider for a first checkpoint and still need the
//! usual local limits. Only a replayable checkpoint can replace those limits.
use crate::{
    Event, Session, SessionInput, TurnControls, context, privacy,
    provider::{self, Provider},
};
use anyhow::{Context, Result, ensure};
use async_channel::Sender;
use serde_json::Value;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum TurnCompaction {
    Local,
    Replay,
}

impl TurnCompaction {
    pub(super) fn begin(
        session: &Session,
        input: SessionInput,
        controls: &TurnControls,
        provider: &mut Provider,
        budget: usize,
    ) -> Self {
        let eligible = session.settings.subscription_compaction
            && session.is_personal(input)
            && !controls.unattended
            && !controls.volatile_history;
        provider.configure_compaction(eligible, budget);
        if provider.can_replay_checkpoint(&session.history) {
            Self::Replay
        } else {
            Self::Local
        }
    }

    pub(super) fn needs_summary(self, size: usize, budget: usize) -> bool {
        self == Self::Local && size > budget
    }

    /// A first request planned for replay must refit if the checkpoint
    /// disappears. The retry already carries the readable transcript.
    pub(super) fn requires_checkpoint(self, retried: bool) -> bool {
        self == Self::Replay && !retried
    }

    /// A retry may use a different route. An opt-out may arrive between
    /// preparing the round and sending it. Both need the readable transcript.
    pub(super) fn for_request(self, provider: &mut Provider, enabled: bool, retried: bool) -> Self {
        if retried || !enabled {
            provider.configure_compaction(false, 0);
            Self::Local
        } else {
            self
        }
    }
}

/// A request that only seals the conversation should not outlast a turn's patience.
const SEAL_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(300);

impl Session {
    pub(super) async fn fit_model_messages(
        &mut self,
        index: usize,
        provider: &Provider,
        messages: &mut Vec<Value>,
        tools: &[Value],
        budget: usize,
        replay: Option<&str>,
        events: &Sender<Event>,
        defer_commit: bool,
    ) -> Result<()> {
        let redact = self.settings.redact_secrets;
        if context::compress(
            &mut self.history,
            index,
            provider,
            budget,
            redact,
            &self.directory,
            self.optimization_plugin,
        )
        .await?
        {
            let entries = self.history.turns[index].entries.len();
            let mut earlier =
                provider::conversation_messages(&self.history, &self.directory, replay)?;
            let prefix = earlier
                .len()
                .checked_sub(entries + 1)
                .context("Missing history prefix")?;
            let current = messages
                .len()
                .checked_sub(entries)
                .context("Missing current turn")?;
            ensure!(prefix > 0 && current > 0, "Missing system instructions");
            earlier.truncate(prefix);
            // The current turn carries its original system snapshot and turn-local input.
            let current = messages.split_off(current);
            earlier[0] = std::mem::take(&mut messages[0]);
            if redact {
                privacy::redact_messages(&mut earlier);
            }
            earlier.extend(current);
            *messages = earlier;
            self.publish(events, defer_commit)?;
        }
        context::shorten_tool_results(messages, tools, budget);
        Ok(())
    }

    /// Only the user's own interactive conversation may use the subscription.
    fn is_personal(&self, input: SessionInput) -> bool {
        input == SessionInput::Native && !self.child && !self.scheduled && self.bot_chat.is_none()
    }

    /// Honor an explicit compression request with a subscription checkpoint
    /// when this idle conversation is allowed one. `history` is the copy the
    /// caller commits. It keeps every readable turn and changes only when a
    /// new checkpoint was attached. Anything but `Ok(true)` means the caller
    /// should summarize locally: the route is not eligible, no turn has a
    /// finished reply yet, or the provider did not seal.
    pub async fn seal_history(
        &self,
        history: &mut crate::History,
        config: crate::Config,
        options: crate::models::GenerationOptions,
    ) -> anyhow::Result<bool> {
        let settings = crate::settings::ProfileSettings::load(&self.profile_root)?;
        if !settings.subscription_compaction || !self.is_personal(self.input) {
            return Ok(false);
        }
        // Seal through the newest finished reply. An unanswered tail stays out of the request,
        // so the checkpoint cannot cover what the next request replays after it.
        let Some(settled) = history.settled_prefix() else {
            return Ok(false);
        };
        let mut provider =
            crate::context::open_chat_route(config, &self.profile_root, &self.directory, options)
                .await?;
        let (messages, tools) = self.seal_request(&settled, &provider, &settings)?;
        tokio::time::timeout(SEAL_TIMEOUT, provider.seal(history, messages, &tools)).await?
    }

    /// The messages and tools a seal sends for `settled`: the prompt and tools this
    /// conversation's turns send, so the provider seals the same prefix it has already read.
    pub(crate) fn seal_request(
        &self,
        settled: &crate::History,
        provider: &Provider,
        settings: &crate::settings::ProfileSettings,
    ) -> anyhow::Result<(Vec<serde_json::Value>, Vec<serde_json::Value>)> {
        let route = provider.continuation_route();
        let mut messages =
            crate::provider::conversation_messages(settled, &self.directory, route.as_deref())?;
        let key = crate::prompt_snapshot::scope(&self.directory, &self.profile_root, "native");
        let mut tools = Vec::new();
        if let Some(pinned) = self.store.prompt_snapshot(&key) {
            let mut system = pinned.with_plugin_prompt(&pinned.system);
            crate::redact_system(&mut system, settings.redact_secrets, provider.config());
            messages[0]["content"] = serde_json::Value::String(system);
            tools = pinned.tools;
        }
        let credentials = provider.failed_credentials();
        anyhow::ensure!(
            tools
                .iter()
                .all(|spec| crate::prompt_snapshot::safe_tool_definition(spec, &credentials)),
            "The active provider credential conflicts with a saved tool definition"
        );
        if settings.redact_secrets {
            crate::privacy::redact_messages(&mut messages);
        }
        Ok((messages, tools))
    }

    pub(super) async fn refit_checkpoint(
        &mut self,
        reason: crate::provider::RefitRequired,
        route: &mut Option<String>,
        index: usize,
        provider: &mut Provider,
        messages: &mut Vec<serde_json::Value>,
        tools: &[serde_json::Value],
        budget: usize,
        events: &async_channel::Sender<crate::Event>,
        defer: bool,
    ) -> anyhow::Result<()> {
        if let crate::provider::RefitRequired::Rejected = reason {
            provider.reject_compaction(&mut self.history, route.as_deref());
        }
        *route = None;
        provider.configure_compaction(false, 0);
        crate::provider::clear_replay(messages);
        crate::context::shorten_tool_results(messages, tools, budget);
        if TurnCompaction::Local.needs_summary(crate::context::estimate(messages, tools), budget) {
            self.fit_model_messages(
                index, provider, messages, tools, budget, None, events, defer,
            )
            .await?;
        }
        anyhow::ensure!(
            crate::context::estimate(messages, tools) <= budget,
            "The readable turn exceeds the context budget after losing checkpoint replay"
        );
        Ok(())
    }
}
