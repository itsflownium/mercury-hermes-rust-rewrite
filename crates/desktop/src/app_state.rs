//! Data owned by a desktop window, shared by its feature controllers.
use super::*;

/// Sidebar › Cron jobs section state.
#[derive(Default)]
pub(super) struct CronSidebar {
    pub(super) open: bool,
    pub(super) visible: usize,
    pub(super) hover: Option<String>,
    pub(super) peek: Option<String>,
    pub(super) menu: Option<String>,
}
#[derive(Debug, Clone)]
pub(super) enum CronUi {
    Toggle,
    More,
    Hover(Option<String>),
    Peek(String),
    Menu(String),
    Trigger(String),
    Pause(String, bool),
    Manage(String),
    Delete(String),
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Screen {
    Chat,
    Provider,
    Workspaces,
    Tools,
    Files,
    Git,
    Terminal,
    Import,
    Messaging,
    Artifacts,
    Cron,
    Bots,
    About,
    CommandCenter,
    Agents,
    Webhooks,
    Profiles,
    Starmap,
    Pets,
    PluginPage,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum RightPane {
    Files,
    Review,
    Terminal,
}

/// A drag in the sidebar's pinned list: started on a row's grip, over a slot (above a pinned row,
/// or the strip under the last one), dropped there when the button comes up.
#[derive(Debug, Clone)]
pub(super) enum PinDrag {
    Start(String),
    Over(PinSlot),
    Leave(PinSlot),
    Drop,
}

pub(super) struct PinReorder {
    pub(super) id: String,
    pub(super) target: Option<PinSlot>,
    pub(super) epoch: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum PinSlot {
    Before(String),
    End,
}

pub(super) struct Approval {
    pub(super) preview: Option<String>,
    pub(super) call: ToolCall,
    pub(super) generation: u64,
}
pub(super) struct Banner {
    pub(super) text: String,
    pub(super) error: bool,
    pub(super) undo: Option<archive_undo::Archived>,
}

/// Connection mode, gateway route and profile folder.
pub(super) type ProjectOwner = (connections::Mode, String, Option<PathBuf>);

#[derive(Clone, PartialEq, Eq)]
pub(super) struct ArchiveScope {
    pub(super) profile_root: PathBuf,
    pub(super) session_id: Option<String>,
    pub(super) project_id: Option<String>,
    pub(super) gateway: Option<(String, u64)>,
}

pub(super) struct Mercury {
    pub(super) intro_width: f32,
    pub(super) backdrop: bool,
    pub(super) backdrop_image: Option<iced::widget::image::Handle>,
    pub(super) portal_connected: bool,
    pub(super) draft_revision: u64,
    pub(super) draft_save_pending: bool,
    /// Identifies the composer draft. It advances whenever the draft is replaced or ended, so a
    /// delayed clipboard read or attachment capture can tell it no longer belongs here.
    pub(super) draft_epoch: u64,
    pub(super) library: Option<Library>,
    pub(super) sessions: Vec<SessionSummary>,
    pub(super) current: Option<SessionSummary>,
    pub(super) project: Option<Project>,
    pub(super) projects: Vec<Project>,
    pub(super) session: Option<Arc<tokio::sync::Mutex<Session>>>,
    pub(super) history: History,
    pub(super) mounted_turns: Range<usize>,
    pub(super) rendered: Vec<MarkdownRow>,
    pub(super) composer: text_editor::Content,
    pub(super) config: Config,
    pub(super) screen: Screen,
    pub(super) search: String,
    pub(super) workspace_path: String,
    pub(super) workspace_rename: Option<(String, String)>,
    pub(super) archive_results: Option<(ArchiveScope, Vec<(String, String)>)>,
    pub(super) banner: Option<Banner>,
    pub(super) archive_restore: Option<archive_undo::Archived>,
    pub(super) approvals: Vec<Approval>,
    pub(super) chat: chat_view::View,
    pub(super) tls_prompt: Option<tls_prompt::Prompt>,
    pub(super) run_id: u64,
    pub(super) running: bool,
    pub(super) stopping: bool,
    pub(super) follow_stream: bool,
    pub(super) chat_scroll: Option<widget::scrollable::AbsoluteOffset>,
    pub(super) chat_anchor: Option<chat_scroll::Anchor>,
    pub(super) pending_scroll_restore: bool,
    pub(super) scroll_restore_epoch: u64,
    pub(super) rename: Option<String>,
    pub(super) project_folder: project_folder::Picker<ProjectOwner>,
    pub(super) portal_login: Option<portal::DeviceLogin>,
    pub(super) portal_cancel: Option<CancellationToken>,
    pub(super) portal_starting: bool,
    pub(super) portal_id: u64,
    pub(super) files: files::Files,
    pub(super) git: git::GitPanel,
    pub(super) imports: imports::ImportPanel,
    pub(super) terminal: terminal::TerminalPane,
    pub(super) artifacts: artifacts::Artifacts,
    pub(super) dark: bool,
    pub(super) sidebar_open: bool,
    pub(super) flipped: bool,
    pub(super) right_pane: Option<RightPane>,
    pub(super) layout_menu: bool,
    pub(super) attach_menu: bool,
    pub(super) capabilities: capabilities::State,
    pub(super) billing: billing::State,
    pub(super) notifications: notifications::State,
    pub(super) profile_settings: profile_settings::State,
    pub(super) settings_view: settings::View,
    pub(super) settings_query: String,
    pub(super) settings_navigation_open: bool,
    pub(super) fresh_draft: bool,
    pub(super) models: models::State,
    pub(super) voice: voice::State,
    pub(super) draft_files: attachments::DraftFiles,
    pub(super) agents_menu: bool,
    pub(super) code_blocks: ui::code_blocks::State,
    pub(super) thinking_open: std::collections::BTreeSet<(usize, usize)>,
    pub(super) session_menu: Option<String>,
    pub(super) composer_menu: bool,
    pub(super) message_menu: Option<(u64, usize, usize)>,
    pub(super) tool_runs_open: std::collections::HashMap<(u64, usize, usize), bool>,
    pub(super) pinned_collapsed: bool,
    pub(super) agent_chats_folded: Option<String>,
    pub(super) folded_folders: std::collections::BTreeSet<String>,
    pub(super) pin_drag: Option<PinReorder>,
    pub(super) free_tier: free_tier::State,
    pub(super) reveal: motion::Reveal,
    pub(super) session_filter_menu: bool,
    pub(super) archive_filter: ArchiveFilter,
    pub(super) session_order: session_order::SessionOrder,
    pub(super) has_archived_sessions: bool,
    pub(super) modifiers: keyboard::Modifiers,
    pub(super) command_search: String,
    pub(super) command_source: command_center::Source,
    pub(super) command_sessions: Vec<SessionSummary>,
    pub(super) command_error: Option<String>,
    pub(super) reasoning: reasoning::State,
    pub(super) return_to_composer: bool,
    /// Group chat: the members still to reply to the current message, in order.
    pub(super) hud: hud::State,
    pub(super) sync: sync::State,
    /// A window opened with `--open-session`: it keeps no tab list and runs no background services.
    pub(super) secondary: bool,
    /// The notice a previous unexpected exit left, shown once the window is usable.
    pub(super) recovery: Option<recovery::Record>,
    /// A previous unexpected exit's notice, above every screen until dismissed.
    pub(super) recovery_notice: Option<String>,
    pub(super) main_window_ready: bool,
    pub(super) stream_mode: tokio::sync::watch::Sender<stream_pacing::Mode>,
    pub(super) visibility_revision: u64,
    pub(super) minimized: bool,
    pub(super) accounts: accounts::State,
    pub(super) webhooks: webhooks::State,
    pub(super) profiles: profiles::State,
    pub(super) starmap: starmap::State,
    /// Live child agents of the current chat's turn (Agents page spawn tree).
    pub(super) tool_output: Option<String>,
    pub(super) subagents: Vec<mercury_engine::subagents::Progress>,
    pub(super) subagent_open: Option<String>,
    pub(super) quick_entry: quick_entry::State,
    pub(super) overlays: overlays::State,
    pub(super) window_frame: window_frame::State,
    pub(super) pets: pets::State,
    pub(super) cron_ui: CronSidebar,
    pub(super) statusbar: statusbar::State,
    pub(super) bots: bots::State,
    pub(super) artwork: Option<shell_art::Artwork>,
    pub(super) chat_search: bool,
    pub(super) connections: connections::State,
    pub(super) onboarding: onboarding::State,
    pub(super) slash: slash::State,
    pub(super) webview: webview::Host,
    pub(super) plugin_page: Option<(String, PathBuf)>,
    pub(super) updates: updates::State,
    pub(super) machine_versions: machine_versions::State,
    pub(super) tray: tray::State,
    pub(super) starter: starter::State,
    pub(super) usage_stats: usage_stats::State,
    pub(super) usage_frames: usage_frames::State,
    pub(super) bot_screen: bot_screen::State,
    pub(super) appearance: appearance::State,
    pub(super) system_dark: bool,
    pub(super) color_picker: color_picker::State,
    /// The last mode the portal reported, kept as the fallback for when KDE's
    /// scheme file becomes unavailable.
    pub(super) portal_dark: bool,
    pub(super) tabs: tabs::State,
    pub(super) commands: commands::Commands,
    pub(super) shortcuts: shortcuts::State,
    pub(super) vault: vault::State,
    pub(super) scheduled: scheduled::Scheduled,
    pub(super) gateway_pool: std::collections::HashMap<remote::Route, Arc<remote::Connection>>,
    pub(super) machines: chat_view::machines::List,
    pub(super) teams: teams::State,
    pub(super) local_gateway: local_gateway::State,
    pub(super) checkpoints: checkpoint_ui::State,
    pub(super) messaging: messaging::Messaging,
    pub(super) backup: backup::State,
    pub(super) project_discovery: project_discovery::State,
}

impl Mercury {
    pub(super) fn toggle_thinking(&mut self, turn: usize, entry: usize) {
        if !self.thinking_open.remove(&(turn, entry)) {
            self.thinking_open.insert((turn, entry));
        }
    }

    pub(super) fn is_portal(&self) -> bool {
        self.config.kind.is_auto() && portal::is_portal(&self.config.base_url)
    }
}
