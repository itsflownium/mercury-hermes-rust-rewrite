//! Derive a turn's prompt surface and live tool catalog together. A saved
//! snapshot does not grant permission to execute a tool later in the turn.
use super::*;

pub(super) struct TurnPlan {
    pub(super) input: SessionInput,
    pub(super) scope: &'static str,
    pub(super) allow_tools: bool,
    pub(super) bot_dm: bool,
    pub(super) scoped_memory: bool,
    pub(super) native_contributions: bool,
    pub(super) interactive_native: bool,
    pub(super) managed_skill_available: bool,
    pub(super) clarify: bool,
}

impl TurnPlan {
    pub(super) fn prepare(session: &Session, controls: &TurnControls) -> Self {
        let input = session.turn_input(controls);
        let allow_tools = input == SessionInput::Native
            || (input == SessionInput::Channel && controls.channel_tools);
        let scoped_memory = controls.restricted && session.native_query.is_some();
        let scope = Self::surface(input, session, controls, allow_tools, scoped_memory);
        let interactive_native = input == SessionInput::Native
            && !session.child
            && !session.scheduled
            && !controls.unattended;
        Self {
            input,
            scope,
            allow_tools,
            scoped_memory,
            interactive_native,
            native_contributions: scope == "native" && session.settings.mcp_tools,
            bot_dm: input == SessionInput::Native && session.bot_chat.is_some() && !session.child,
            managed_skill_available: interactive_native && session.settings.skill_tools,
            clarify: input != SessionInput::TextOnly
                && controls.clarify
                && session.settings.tool_enabled("clarify"),
        }
    }

    fn surface(
        input: SessionInput,
        session: &Session,
        controls: &TurnControls,
        allow_tools: bool,
        scoped_memory: bool,
    ) -> &'static str {
        match input {
            SessionInput::Native if session.child => "child",
            SessionInput::Native if session.scheduled => "scheduled",
            // Bot Chats pin a distinct snapshot surface: the roster section and
            // message_agent tool must not be shadowed by a pre-Bot-Mode pin.
            SessionInput::Native if session.bot_chat.is_some() => "native-bot-chat",
            SessionInput::Native => "native",
            SessionInput::Channel if allow_tools && controls.clarify => "channel-interactive",
            SessionInput::Channel if allow_tools => "channel-tools",
            SessionInput::Channel if controls.clarify => "channel-questions",
            SessionInput::Channel => "channel",
            SessionInput::TextOnly if scoped_memory => "scoped-memory",
            SessionInput::TextOnly if controls.restricted => "restricted",
            SessionInput::TextOnly => "text",
        }
    }

    // Read once on a cache miss. Keep both the profile read and the walk up
    // the workspace tree off the async worker. Restricted turns do neither.
    pub(super) async fn prompt_files(
        &self,
        controls: &TurnControls,
        profile: &Path,
        workspace: &Path,
    ) -> Result<(String, String)> {
        if controls.restricted {
            return Ok((String::new(), String::new()));
        }
        let profile = profile.to_owned();
        let workspace = (self.input != SessionInput::TextOnly).then(|| workspace.to_owned());
        tokio::task::spawn_blocking(move || {
            let soul = std::fs::read_to_string(profile.join("SOUL.md")).unwrap_or_default();
            let project = workspace
                .as_deref()
                .and_then(project_instructions::load)
                .map(|section| format!("\n\n{section}"))
                .unwrap_or_default();
            (soul, project)
        })
        .await
        .context("Could not read the conversation instructions")
    }

    pub(super) async fn connect(
        &self,
        profile_root: &Path,
        settings: &settings::ProfileSettings,
        controls: &TurnControls,
        events: &Sender<Event>,
    ) -> Result<Vec<mcp::Mcp>> {
        let mut mcp = connector::client_servers(
            &controls.client_mcp,
            profile_root,
            self.native_contributions,
            self.allow_tools,
        )
        .await?;
        if self.allow_tools && settings.connect_profile_mcp() {
            match connector::connect_all(profile_root).await {
                Ok((connected, failed)) => {
                    mcp.extend(connected);
                    if failed {
                        let _ = events.try_send(Event::Warning(
                            "The profile MCP server is unavailable for this turn.".into(),
                        ));
                    }
                }
                Err(error) => {
                    eprintln!("profile MCP server unavailable: {error:#}");
                    let _ = events.try_send(Event::Warning(
                        "The profile MCP server is unavailable for this turn.".into(),
                    ));
                }
            }
        }

        Ok(mcp)
    }

    pub(super) fn live_tools(
        &self,
        session: &Session,
        mcp: &[mcp::Mcp],
        memory_spec: Option<&Value>,
        #[cfg(feature = "warlock")] warlock: Option<&native_warlock::Turn>,
    ) -> PromptSnapshot {
        let mut live = PromptSnapshot {
            system: String::new(),
            host_system: None,
            plugin_prompt: String::new(),
            plugin_references: Vec::new(),
            tools: Vec::new(),
            owners: Default::default(),
        };
        if self.allow_tools {
            prompt_snapshot::add_tools(
                &mut live,
                "stock",
                tools::tool_specs().into_iter().filter(|spec| {
                    spec["function"]["name"].as_str().is_some_and(|name| {
                        session.settings.tool_enabled(name)
                            && (name != "skill_manage" || self.managed_skill_available)
                    })
                }),
            );
            // A child turn runs as a native session, so it cannot carry a channel's approval,
            // skill and memory limits: only native turns delegate.
            if session.delegates() {
                prompt_snapshot::add_tools(&mut live, "delegate", [subagents::spec()]);
            }
            // message_agent exists only in a canonical Bot Chat (upstream gate).
            if self.bot_dm {
                prompt_snapshot::add_tools(&mut live, "bot-dm", [bot_relay::spec()]);
            }
            prompt_snapshot::add_tools(&mut live, "notes", memory_spec.into_iter().cloned());
            if session.processes.is_some() && session.settings.terminal_tools {
                prompt_snapshot::add_tools(
                    &mut live,
                    "processes",
                    processes::specs(session.settings.checkpoints_enabled),
                );
            }
            #[cfg(feature = "warlock")]
            if let Some(turn) = warlock {
                prompt_snapshot::add_tools(&mut live, "native-warlock", turn.tool_specs());
            }
            for server in mcp {
                if let Some(owner) = server.owner()
                    && server.current(&session.profile_root, &session.settings)
                {
                    prompt_snapshot::add_tools(
                        &mut live,
                        owner,
                        server.model_specs().into_iter().filter(|spec| {
                            spec["function"]["name"] != "skill_manage"
                                && (session.processes.is_none()
                                    || !matches!(
                                        spec["function"]["name"].as_str(),
                                        Some("terminal" | "process_manage")
                                    ))
                        }),
                    );
                }
            }
        }
        if self.allow_tools
            && self.input == SessionInput::Channel
            && session.settings.tool_enabled(channel_attachments::TOOL)
        {
            prompt_snapshot::add_tools(
                &mut live,
                "channel-attachment",
                [channel_attachments::spec()],
            );
        }

        live
    }

    pub(super) fn finish_catalog(
        &self,
        session: &Session,
        live: &mut PromptSnapshot,
        selected: &settings::MemoryProvider,
        scoped_tools: Vec<native_memory::MemoryTool>,
        has_ego: bool,
    ) {
        if self.clarify {
            prompt_snapshot::add_tools(
                live,
                "clarification",
                [turn_controls::clarification_spec()],
            );
        }
        if has_ego && session.settings.memory_tool {
            prompt_snapshot::add_tools(live, "ego", native_ego::specs());
        }
        let native_catalog = self.input == SessionInput::Native
            && !session.scheduled
            && !session.child
            && session.native_enrolled
            && *selected == settings::MemoryProvider::Reliquary
            && session.settings.memory_tool;
        if native_catalog {
            prompt_snapshot::add_tools(live, "retention", [memory_capture::retention_tool()]);
            prompt_snapshot::add_tools(
                live,
                "native-memory",
                native_memory::MemoryTool::catalog(session.settings.memory_context_enabled)
                    .into_iter()
                    .map(native_memory::MemoryTool::spec),
            );
        } else {
            prompt_snapshot::add_tools(
                live,
                "native-memory",
                scoped_tools
                    .into_iter()
                    .map(native_memory::MemoryTool::spec),
            );
        }
    }
}

impl Session {
    pub(super) fn turn_input(&self, controls: &TurnControls) -> SessionInput {
        if controls.restricted {
            SessionInput::TextOnly
        } else {
            self.input
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn prompt_files_obey_the_input_and_current_restriction() {
        let profile = tempfile::tempdir().unwrap();
        let workspace = tempfile::tempdir().unwrap();
        let mut session = Session::open(profile.path()).unwrap();
        std::fs::write(profile.path().join("SOUL.md"), "personality").unwrap();
        std::fs::write(workspace.path().join("MERCURY.md"), "workspace guidance").unwrap();
        let mut controls = TurnControls::default();
        let native = TurnPlan::prepare(&session, &controls);
        let (soul, project) = native
            .prompt_files(&controls, profile.path(), workspace.path())
            .await
            .unwrap();
        assert_eq!(soul, "personality");
        assert!(project.contains("workspace guidance"));
        session.input = SessionInput::TextOnly;
        let text = TurnPlan::prepare(&session, &controls);
        let (soul, project) = text
            .prompt_files(&controls, profile.path(), workspace.path())
            .await
            .unwrap();
        assert_eq!(soul, "personality");
        assert!(project.is_empty());
        controls.restricted = true;
        let restricted = TurnPlan::prepare(&session, &controls);
        assert_eq!(
            restricted
                .prompt_files(&controls, profile.path(), workspace.path())
                .await
                .unwrap(),
            (String::new(), String::new())
        );
    }

    #[test]
    fn restricted_turns_cannot_inherit_bot_tools_or_channel_clarification() {
        let home = tempfile::tempdir().unwrap();
        let mut session = Session::open(home.path()).unwrap();
        session.set_bot_chat("test-bot".to_owned());
        let mut controls = TurnControls {
            channel_tools: true,
            clarify: true,
            ..Default::default()
        };
        let bot = TurnPlan::prepare(&session, &controls);
        assert_eq!(bot.scope, "native-bot-chat");
        assert!(bot.bot_dm && bot.allow_tools);
        session.input = SessionInput::Channel;
        let channel = TurnPlan::prepare(&session, &controls);
        assert_eq!(channel.scope, "channel-interactive");
        assert!(channel.allow_tools && !channel.bot_dm && !channel.managed_skill_available);
        controls.restricted = true;
        let restricted = TurnPlan::prepare(&session, &controls);
        assert_eq!(restricted.scope, "restricted");
        assert!(!restricted.allow_tools && !restricted.clarify && !restricted.bot_dm);
        let live = restricted.live_tools(
            &session,
            &[],
            None,
            #[cfg(feature = "warlock")]
            None,
        );
        assert!(live.tools.is_empty());
    }

    #[test]
    fn each_native_or_channel_policy_keeps_its_own_snapshot_surface() {
        let home = tempfile::tempdir().unwrap();
        let mut session = Session::open(home.path()).unwrap();
        let mut controls = TurnControls::default();
        session.input = SessionInput::Native;
        for (child, scheduled, expected) in [
            (true, true, "child"),
            (false, true, "scheduled"),
            (false, false, "native"),
        ] {
            session.child = child;
            session.scheduled = scheduled;
            let plan = TurnPlan::prepare(&session, &controls);
            assert_eq!(plan.scope, expected);
            assert_eq!(plan.interactive_native, !child && !scheduled);
        }
        controls.unattended = true;
        assert!(!TurnPlan::prepare(&session, &controls).interactive_native);
        session.input = SessionInput::Channel;
        for (tools, clarify, expected) in [
            (false, false, "channel"),
            (true, false, "channel-tools"),
            (false, true, "channel-questions"),
            (true, true, "channel-interactive"),
        ] {
            controls.channel_tools = tools;
            controls.clarify = clarify;
            let plan = TurnPlan::prepare(&session, &controls);
            assert_eq!(plan.scope, expected);
            assert_eq!(plan.allow_tools, tools);
            assert!(!plan.interactive_native);
        }
    }
}
