//! Desktop messages and payload-free diagnostic labels. Never derive Debug
//! on this enum. Credentials, clipboard text and provider replies cross it.
use super::*;
use std::fmt;

#[derive(Clone, strum_macros::IntoStaticStr)]
pub(super) enum Message {
    Hud(hud::Action),
    Sync(sync::Observation),
    #[cfg(feature = "ui-test")]
    HudTestInput,
    WindowClose(iced::window::Id),
    WindowFrame(window_frame::Action),
    Account(accounts::Action),
    OpenInWindow(String),
    SubagentOpen(Option<String>),
    QuickEntry(quick_entry::Action),
    Overlay(overlays::Action),
    Pet(pets::Action),
    OpenRoutineChat(String),
    Cron(CronUi),
    Webhook(webhooks::Action),
    Profile(profiles::Action),
    Starmap(starmap::Action),
    WindowId(Option<iced::window::Id>),
    WebviewBounds(Option<iced::Rectangle>),
    WebviewTick,
    Slash(slash::Action),
    Onboarding(onboarding::Action),
    PortalAccent(shell_art::Accent),
    PortalBackground(shell_art::Ground),
    PortalArtwork(shell_art::Artwork),
    PortalLayout {
        classic: bool,
    },
    ColorPicker(color_picker::Action),
    Connection(connections::Action),
    Tls(tls_prompt::Action),
    Bot(bots::Action),
    Reasoning(reasoning::Action),
    Notification(notifications::Action),
    Billing(billing::Action),
    Capability(capabilities::Action),
    Tray(tray::Action),
    Starter(starter::Action),
    UsageStats(usage_stats::Action),
    UsageFrames(usage_frames::Action),
    BotScreen(bot_screen::Action),
    Edit(text_editor::Action),
    Send,
    Stop,
    GatewayListing(chat_view::listing::Event),
    MachineChats(chat_view::machines::Event),
    ApprovalResult(chat_view::approval_mode::Reply),
    Goal(chat_view::approval_mode::goal::Action),
    Approve(String, u64, bool),
    Gateway(u64, remote::Update),
    GatewayPolicy(remote::Route, bool),
    GatewayOffline(std::sync::Weak<remote::Connection>),
    Teams(teams::Action),
    NewChat,
    SelectChat(String),
    Search(String),
    Navigate(Screen),
    GatewayScope(Option<String>),
    GatewayQueue(String, String, chat_view::QueueAction),
    ChoosePortal(bool),
    BaseUrl(String),
    Model(String),
    #[strum(serialize = "ApiKey([redacted])")]
    ApiKey(String),
    SaveProvider,
    #[strum(serialize = "ProviderAction")]
    Models(models::Action),
    #[strum(serialize = "VoiceAction")]
    Voice(voice::Action),
    PortalStart,
    PortalBegun(u64, Result<portal::DeviceLogin, String>),
    PortalFinished(u64, Result<(), String>),
    PortalCancel,
    WorkspacePath(String),
    AddWorkspace,
    SelectWorkspace(Option<String>),
    BrowseWorkspace,
    ProjectDiscovery(project_discovery::Action),
    RenameWorkspace(String),
    MoveWorkspace(String, bool),
    WorkspaceName(String),
    SaveWorkspaceName,
    CancelWorkspaceRename,
    WorkspaceMemorySynced(Result<serde_json::Value, String>),
    ArchiveResults(ArchiveScope, Result<serde_json::Value, String>),
    DismissArchiveResults,
    OpenPluginPage(plugin_pages::Page),
    OpenPluginLink(String),
    Updates(updates::Action),
    MachineVersions(machine_versions::Action),
    FolderChosen(u64, Result<Option<PathBuf>, String>),
    Dismiss,
    #[strum(serialize = "Dismiss")]
    DismissRecovery,
    RenameStart,
    RenameChanged(String),
    RenameSave,
    Copy(String),
    CodeBlock(ui::code_blocks::Action),
    Link(String),
    Scrolled(bool, bool, widget::scrollable::AbsoluteOffset),
    HistoryPage(u64, chat_scroll::Direction),
    ChatAnchorMeasured(bool, Option<chat_scroll::Anchor>),
    RestoreChatScroll(u64),
    ApplyChatScroll(u64, bool, Option<widget::scrollable::AbsoluteOffset>),
    FinishChatScrollRestore(u64),
    Files(files::Action),
    Git(git::GitMessage),
    Import(imports::Message),
    Close,
    SystemTheme(iced::theme::Mode),
    SystemThemePoll,
    ToggleSidebar,
    ToggleChatSearch,
    FlipPanes,
    ToggleLayout,
    ToggleAttach,
    DragWindow,
    SettingsView(settings::View),
    ToggleSettingsNavigation,
    Handoff(PathBuf, String),
    /// System motion changes and frames during a floating surface's reveal.
    Motion(motion::Event),
    WindowMinimized(u64, Option<bool>),
    SettingsSearch(String),
    ProfileSetting(profile_settings::Action),
    Checkpoint(checkpoint_ui::Action),
    Terminal(terminal::Action),
    OpenAgentTerminal(String),
    Artifacts(artifacts::Message),
    Scheduled(scheduled::Action),
    Messaging(messaging::Message),
    LocalGateway(local_gateway::Action),
    Backup(backup::Action),
    Attachment(attachments::Action),
    ToggleBackdrop,
    BackdropLoaded(Result<iced::widget::image::Handle, String>),
    DraftIdle(u64),
    IntroSize(iced::Size),
    Submit(chat_view::Delivery),
    QueueResume,
    QueuePause,
    SessionMenu(String),
    TogglePin(String),
    ArchiveSession(String, bool),
    #[strum(serialize = "ArchiveSession")]
    UndoArchive(String),
    #[strum(serialize = "ArchiveSession")]
    ArchiveUndoDone(String, Result<serde_json::Value, String>),
    MessageMenu(u64, usize, usize),
    Resend(u64, usize),
    ToggleToolRun(u64, usize, usize, bool),
    TogglePinnedSection,
    ToggleAgentChats(String),
    ToggleFolder(String),
    ComposerMenu,
    ComposerCut,
    ComposerCopy,
    ComposerPaste,
    ComposerSelectAll,
    PasteIntoComposer(u64, u64, Option<String>),
    CatalogPinned(u64, String, bool, Result<serde_json::Value, String>),
    /// Reordering pinned chats by dragging (reorderable-list.tsx).
    PinDrag(PinDrag),
    FreeTier(free_tier::Action),
    PinMoved(u64, Result<serde_json::Value, String>),
    CatalogSessionChanged(u64, String, bool, Result<serde_json::Value, String>),
    RenameFor(String),
    CommandSearch(String),
    CommandSource(command_center::Source),
    CommandRefresh,
    CommandOpenSession(String),
    ToggleSessionFilter,
    ToggleAgentsMenu,
    PickAgent(String),
    ToggleThinking(usize, usize),
    PasteImageCheck(iced::window::Id),
    PastedImage(u64, u64, bool, Result<Option<std::path::PathBuf>, String>),
    ArchiveFilter(ArchiveFilter),
    SessionOrder(session_order::SessionOrder),
    Statusbar(statusbar::Action),
    Appearance(appearance::Action),
    #[strum(serialize = "SessionTab")]
    Tab(tabs::Action),
    OpenCommands,
    Commands(commands::Message),
    FocusCommands,
    Shortcuts(shortcuts::Message),
    GlobalKey(keyboard::Event, iced::event::Status),
    #[strum(serialize = "Vault([redacted])")]
    Vault(vault::Message),
    #[cfg(feature = "ui-test")]
    Capture,
    #[cfg(feature = "ui-test")]
    #[strum(serialize = "Capture")]
    Captured(iced::window::Screenshot),
}

impl fmt::Debug for Message {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Self::Submit(delivery) = self {
            return write!(f, "Submit({delivery:?})");
        }
        if let Self::FreeTier(action) = self {
            return fmt::Debug::fmt(action, f);
        }
        let label: &'static str = self.into();
        f.write_str(label)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diagnostic_labels_never_include_contents() {
        let secret = "private-diagnostic-fixture-8395";
        for (message, expected) in [
            (Message::ApiKey(secret.into()), "ApiKey([redacted])"),
            (
                Message::PasteIntoComposer(7, 11, Some(secret.into())),
                "PasteIntoComposer",
            ),
            (
                Message::PastedImage(7, 11, true, Err(secret.into())),
                "PastedImage",
            ),
            (Message::SettingsSearch(secret.into()), "SettingsSearch"),
            (
                Message::FreeTier(free_tier::Action::Polled(Err(secret.into()))),
                "FreeTierPolled",
            ),
        ] {
            assert_eq!(format!("{message:?}"), expected);
        }
    }
}
