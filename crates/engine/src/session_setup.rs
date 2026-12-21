use super::*;

impl Session {
    /// Grant this gateway-owned conversation its own local process registry.
    pub fn enable_local_processes(&mut self, conversation: &str) -> Result<ProcessControls> {
        let registry = self.processes.get_or_insert_with(|| {
            processes::Registry::new(self.tools.workspace_root(), &self.directory)
        });
        registry.bind_terminals(&self.profile_root, conversation)?;
        Ok(registry.controls())
    }
    pub fn allow_terminal_checkpoints(&mut self, conversation: &str) {
        if let Some(registry) = self.processes.as_mut() {
            registry.allow_checkpoints(conversation);
        }
    }
    pub fn set_process_rewind_epoch(&mut self, epoch: u64) {
        if let Some(registry) = self.processes.as_mut() {
            registry.set_rewind_epoch(epoch);
        }
    }
    pub fn process_controls(&self) -> Option<ProcessControls> {
        self.processes.as_ref().map(|registry| registry.controls())
    }
    /// The workspace root the file tools read. This is the root fixed at open
    /// unless `set_workspace_root` moved it.
    pub fn workspace_root(&self) -> &Path {
        self.tools.workspace_root()
    }
    /// Move the file tools (and the default directory for new process
    /// launches) to a new workspace root. History, memory and checkpoint
    /// stores are unaffected, so an idle session keeps its conversation.
    pub fn set_workspace_root(&mut self, workspace: &Path) -> Result<()> {
        self.adopt_workspace(&tools::Context::new(workspace)?);
        Ok(())
    }

    /// Publish a pre-opened workspace to this session without another fallible
    /// filesystem lookup. The gateway can switch a chat and its members together.
    pub fn adopt_workspace(&mut self, opened: &tools::Context) {
        self.tools.adopt_workspace(opened);
        if let Some(registry) = self.processes.as_mut() {
            registry.set_cwd(self.tools.workspace_root());
        }
    }
    pub(super) fn delegates(&self) -> bool {
        self.input == SessionInput::Native
            && (!self.child
                || self
                    .delegation_grant
                    .as_ref()
                    .is_some_and(subagents::ChildGrant::may_delegate))
    }
    pub fn delegation_controls(&self) -> subagents::DelegationControls {
        self.delegation.clone()
    }
    /// Mark this session as the bot's canonical Bot Chat (gateway-opened):
    /// the roster protocol section and the `message_agent` tool exist only here.
    pub fn set_bot_chat(&mut self, name: String) {
        self.bot_chat = Some(name);
    }
    /// A delegated child of a parent that runs commands gets its own registry: builds and tests are
    /// most of what delegated coding work needs. Its jobs end with the child.
    pub(crate) fn enable_child_processes(&mut self, terminals: processes::Terminals) {
        self.processes = Some(
            processes::Registry::new(self.tools.workspace_root(), &self.directory)
                .with_terminals(terminals),
        );
    }
    /// Release jobs launched by an abandoned turn, without touching earlier jobs.
    pub async fn release_abandoned_turn(&self, turn: usize) -> Result<usize> {
        match &self.processes {
            Some(registry) => registry.controls().release_turn(turn).await,
            None => Ok(0),
        }
    }
    pub fn default_dir() -> Result<PathBuf> {
        Store::default_dir()
    }
    /// Save a turn that ran on another backend (a remote gateway) into this transcript.
    pub fn record_turn(&mut self, turn: Turn) -> Result<()> {
        self.history.turns.push(turn);
        self.store
            .save(&self.history)
            .context("Could not save conversation")
    }
    pub fn open(dir: &Path) -> Result<Self> {
        Self::open_for_profile(dir, None, dir)
    }
    pub fn open_in(dir: &Path, workspace: &Path) -> Result<Self> {
        Self::open_for_profile(dir, Some(workspace), dir)
    }
    /// Profile storage is selected by the native catalog, independently of the
    /// user-selected project directory exposed to file tools.
    pub fn open_for_profile(
        dir: &Path,
        workspace: Option<&Path>,
        profile_root: &Path,
    ) -> Result<Self> {
        Self::open_for_profile_with_enrollment(dir, workspace, profile_root, false)
    }
    pub fn open_for_profile_with_enrollment(
        dir: &Path,
        workspace: Option<&Path>,
        profile_root: &Path,
        native_enrolled: bool,
    ) -> Result<Self> {
        Self::open_with_memory(
            dir,
            workspace,
            profile_root,
            false,
            native_enrolled,
            SessionInput::Native,
        )
    }
    /// Set the authenticated turn's provider binding. A group or child receives its own profile view.
    pub fn set_native_memory(
        &mut self,
        native_enrolled: bool,
        query: Option<Arc<dyn native_memory::MemoryQuery>>,
    ) {
        self.native_enrolled = native_enrolled;
        self.native_query = query;
    }
    pub fn set_native_ego(&mut self, ego: Option<Arc<dyn native_ego::EgoAccess>>) {
        self.native_ego = ego;
    }
    pub fn set_memory_retention(
        &mut self,
        retention: Option<Arc<dyn Fn() -> Result<String> + Send + Sync>>,
    ) {
        self.memory_retention = retention;
    }
    pub fn clear_native_query(&mut self) {
        self.native_query = None;
        self.native_ego = None;
        self.memory_retention = None;
    }
    /// Use the profile gateway's shared plugin activations.
    pub fn set_plugin_runtime(&mut self, runtime: Arc<plugins::PluginRuntime>) {
        self.plugin_runtime = Some(runtime);
    }
    /// Bind the selected provider instance to the next admitted turn.
    pub fn set_python_memory(&mut self, memory: Option<plugins::PythonMemory>) {
        self.python_memory = memory;
    }
    pub fn take_reasoning_summaries(&mut self) -> Vec<memory_capture::CapturedReasoningSummary> {
        std::mem::take(&mut self.reasoning_summaries)
    }
    pub fn open_scheduled(dir: &Path, workspace: &Path, profile_root: &Path) -> Result<Self> {
        Self::open_with_memory(
            dir,
            Some(workspace),
            profile_root,
            true,
            false,
            SessionInput::Native,
        )
    }
    /// A channel is a separate conversation, with literal inbound text and no profile recall.
    pub fn open_channel(dir: &Path, profile_root: &Path) -> Result<Self> {
        Self::open_with_memory(dir, None, profile_root, false, false, SessionInput::Channel)
    }

    /// Open an isolated conversation for a text channel with no tool or memory access.
    pub fn open_text_only(
        dir: &Path,
        workspace: Option<&Path>,
        profile_root: &Path,
    ) -> Result<Self> {
        Self::open_with_memory(
            dir,
            workspace,
            profile_root,
            false,
            false,
            SessionInput::TextOnly,
        )
    }
    pub(super) fn open_notes(
        root: &Path,
        config: memory::MemoryConfig,
    ) -> Result<Option<memory::MemoryStore>> {
        if config.memory_enabled || config.user_profile_enabled {
            return memory::MemoryStore::with_config(&root.join("memories"), config).map(Some);
        }
        Ok(None)
    }
    pub(super) fn open_with_memory(
        dir: &Path,
        workspace: Option<&Path>,
        profile_root: &Path,
        scheduled: bool,
        native_enrolled: bool,
        input: SessionInput,
    ) -> Result<Self> {
        let settings = settings::ProfileSettings::load(profile_root)?;
        let config =
            settings.memory_config(scheduled || input != SessionInput::Native, native_enrolled);
        let default_workspace = dir.join("workspace");
        let workspace = match workspace {
            Some(path) => path,
            None => {
                std::fs::create_dir_all(&default_workspace)?;
                &default_workspace
            }
        };
        let workspace = workspace
            .canonicalize()
            .context("Could not open the project folder")?;
        ensure!(workspace.is_dir(), "Project path must be a folder");
        let (store, history) = Store::open(dir)?;
        let delegation = subagents::DelegationControls::open(dir)?;
        let memory = Self::open_notes(profile_root, config.clone())?;
        let mut tools = tools::Context::new(&workspace)?.with_checkpoints(
            profile_root,
            settings.checkpoints_enabled && input != SessionInput::TextOnly,
            settings.checkpoint_max_snapshots,
        )?;
        tools.configure(&settings);
        Ok(Self {
            #[cfg(feature = "warlock")]
            warlock: None,
            processes: None,
            child: false,
            profile_root: profile_root.into(),
            scheduled,
            input,
            settings,
            directory: dir.into(),
            store: Arc::new(store),
            history,
            tools,
            memory,
            notes_config: config,
            native_enrolled,
            native_query: None,
            native_ego: None,
            memory_retention: None,
            plugin_runtime: None,
            python_memory: None,
            reasoning_summaries: Vec::new(),
            effective_route: None,
            cache_clock: None,
            optimization_plugin: None,
            summary_plan: None,
            delegation,
            delegation_grant: None,
            bot_chat: None,
            dm_chain: Default::default(),
        })
    }
    /// Create an independently configured profile view over this session's
    /// exclusive writer and transcript. The caller serializes all turns.
    pub fn profile_variant(&self, profile_root: &Path, conversation: &str) -> Result<Self> {
        ensure!(profile_root.is_dir(), "Bot profile no longer exists");
        let settings = settings::ProfileSettings::load(profile_root)?;
        let notes_config = settings.memory_config(false, false);
        let memory = Self::open_notes(profile_root, notes_config.clone())?;
        let mut tools = tools::Context::new(self.tools.workspace_root())?.with_checkpoints(
            profile_root,
            settings.checkpoints_enabled,
            settings.checkpoint_max_snapshots,
        )?;
        tools.configure(&settings);
        let mut session = Self {
            #[cfg(feature = "warlock")]
            warlock: None,
            processes: None,
            child: false,
            profile_root: profile_root.into(),
            scheduled: false,
            input: SessionInput::Native,
            settings,
            directory: self.directory.clone(),
            store: self.store.clone(),
            history: self.history.clone(),
            tools,
            memory,
            notes_config,
            native_enrolled: false,
            native_query: None,
            native_ego: None,
            memory_retention: None,
            plugin_runtime: None,
            python_memory: None,
            reasoning_summaries: Vec::new(),
            effective_route: None,
            cache_clock: None,
            optimization_plugin: None,
            summary_plan: None,
            delegation: self.delegation.clone(),
            delegation_grant: None,
            bot_chat: None,
            dm_chain: Default::default(),
        };
        // Terminals belong to the gateway's authorized profile while tools and
        // memory continue to use the member's profile.
        let mut registry =
            processes::Registry::new(session.tools.workspace_root(), &session.directory);
        registry.bind_terminals(&self.profile_root, conversation)?;
        session.processes = Some(registry);
        Ok(session)
    }
    pub fn history(&self) -> &History {
        &self.history
    }

    /// OpenCode Go's `x-opencode-session`, stable for this conversation. It hashes the profile
    /// root and conversation directory, so compaction cannot change it and delegated children
    /// inherit the parent's value through `GenerationOptions`.
    pub fn opencode_session_id(&self) -> String {
        opencode_conversation_session(&self.profile_root, &self.directory)
    }

    /// The actual conversational route attempted most recently in this turn.
    pub fn effective_route(&self) -> Option<&inference::ModelIdentity> {
        self.effective_route.as_ref()
    }

    /// Install a snapshot already written through this session's exclusive writer.
    pub fn accept_committed_history(&mut self, history: History) {
        if self.cache_clock.is_some() && self.history != history {
            self.clear_prompt_cache();
        }
        self.history = history;
    }

    pub fn clear_prompt_cache(&mut self) {
        self.cache_clock = None;
    }
    pub fn writer(&self) -> Arc<ConversationWriter> {
        self.store.clone()
    }

    pub(super) fn system_instructions(&self, input: SessionInput, persona: &str) -> String {
        let base = if input == SessionInput::TextOnly {
            "You are Mercury, a helpful conversation assistant. Reply with plain text."
        } else {
            provider::SYSTEM_PROMPT
        };
        let mut system = base.to_owned();
        system.push_str(" When the user writes in Chinese, reply in the same script (Simplified or Traditional) unless they request another language or script. Preserve code, identifiers, and quoted text.");
        if let Some(style) = settings::PERSONALITIES.get(&self.settings.personality) {
            system.push_str("\n\n");
            system.push_str(style);
        }
        if !persona.is_empty() {
            system.push_str("\n\n");
            system.push_str(persona);
        }
        if self.bot_chat.is_some() && input == SessionInput::Native {
            system.push_str("\n\n");
            system.push_str(&bot_relay::roster_section(&self.profile_root));
        }
        if let Ok(zone) = self.settings.timezone.parse::<chrono_tz::Tz>() {
            system.push_str(&format!("\nUser timezone: {zone}."));
        } else {
            system.push_str(&format!(
                "\nSystem local UTC offset: {}.",
                chrono::Local::now().format("%:z")
            ));
        }
        system
    }

    pub(super) fn publish(&self, events: &Sender<Event>, defer_commit: bool) -> Result<()> {
        if !defer_commit {
            self.store
                .save(&self.history)
                .context("Could not save conversation")?;
        }
        events
            .try_send(Event::Snapshot(self.history.clone()))
            .context("Conversation window closed")
    }
}
