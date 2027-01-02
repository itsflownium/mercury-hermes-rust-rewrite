//! Cross-client sync: every window and process on one library (secondary
//! "Open in new window" windows, scheduled runs, webhooks, the quick-entry
//! window, a second launch) writes through the same catalog, so a chat made,
//! renamed, archived or advanced elsewhere shows up here. Every 2 seconds the
//! catalog's revision is compared, and the chat list reloads when it moved. An open chat's transcript needs no polling: each conversation is
//! locked to the one window that has it open, so nobody else writes it.
//!
//! Every message rebuilds and redraws each window. While a chat sits idle on screen, a worker makes
//! these checks and sends a message only for a difference. Any other screen keeps the plain timers,
//! because it may show a running clock or a file.
use super::{HANDOFF_PRIMARY, Mercury, Message, Screen, connections, date_groups, handoff_ipc, onboarding, statusbar};
use iced::{Subscription, futures::{Stream, stream}};
use mercury_library::Library;
use std::{hash::{Hash, Hasher}, io::ErrorKind, path::Path, time::Duration};

const SYNC_EVERY: Duration = Duration::from_secs(2);
const HANDOFF_EVERY: Duration = Duration::from_secs(1);
/// Ages are shown in minutes at the finest.
const CLOCK_EVERY: Duration = Duration::from_secs(1);

#[derive(Default)]
pub(super) struct State { catalog: Option<i64> }

pub(super) fn subscription(app: &Mercury) -> Subscription<Message> {
    let primary = HANDOFF_PRIMARY.load(std::sync::atomic::Ordering::Relaxed);
    let Some(library) = app.library.clone().filter(|_| quiet(app)) else {
        let handoff = if primary { iced::time::every(HANDOFF_EVERY).map(|_| Message::HandoffTick) } else { Subscription::none() };
        return Subscription::batch([iced::time::every(SYNC_EVERY).map(|_| Message::SyncTick), handoff]);
    };
    let handoff = if primary {
        Subscription::run_with(library.root().to_owned(), |root| due(HANDOFF_EVERY, root.clone(), |root| handoff_ipc::waiting(root)))
            .map(|()| Message::HandoffTick)
    } else {
        Subscription::none()
    };
    Subscription::batch([
        Subscription::run_with(Profile { library, local: local(app) }, |profile| due(SYNC_EVERY, Changes { library: profile.library.clone(), last: None }, Changes::moved))
            .map(|()| Message::SyncTick),
        Subscription::run_with(moments(app), |moments| due(CLOCK_EVERY, Ages::new(moments.clone(), now()), |ages| ages.moved(now())))
            .map(|()| Message::Statusbar(statusbar::Action::Tick)),
        handoff,
    ])
}

/// Whether the window only waits: an idle chat with nothing on it that follows the clock by the
/// second or needs a check repeated. What it does show is covered by `Changes` and `moments`.
pub(crate) fn quiet(app: &Mercury) -> bool {
    let goal = app.chat.goal.current(app.chat.session_id(), app.run_id).is_some_and(|snapshot| snapshot.goal.is_some());
    // The one-time offer is tried again until no other window holds the profile.
    let offer = app.billing.enabled() && app.free_tier.status.as_ref().is_some_and(|status| status.notice_pending);
    // Suggestions follow the gateway socket, which can reconnect without a message.
    #[cfg(feature = "prompt-history")]
    let offer = offer || app.profile_settings.recall.enabled();
    let covered = app.commands.is_open() || app.models.picker || app.onboarding.open || app.tray.open || app.statusbar.menu.is_some();
    app.screen == Screen::Chat && !app.running && !app.chat.pause.active() && !goal && !offer && !covered
}

fn local(app: &Mercury) -> bool {
    !app.chat.is_remote() && app.connections.config.mode == connections::Mode::Local
}

/// What one watcher follows. A different profile or route starts a new one, whose first look counts
/// as a change.
struct Profile { library: Library, local: bool }

impl Hash for Profile {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.library.root().hash(state);
        self.local.hash(state);
    }
}

/// Yields when `poll` says so. It looks on a worker thread, after each wait of `every`, and stops
/// with the subscription.
fn due<S: Send + 'static>(every: Duration, state: S, poll: fn(&mut S) -> bool) -> impl Stream<Item = ()> + Send + 'static {
    stream::unfold(state, move |mut state| async move {
        loop {
            tokio::time::sleep(every).await;
            let (next, due) = tokio::task::spawn_blocking(move || { let due = poll(&mut state); (state, due) }).await.ok()?;
            state = next;
            if due { return Some(((), state)); }
        }
    })
}

/// Everything a sync tick reads, or an idle chat shows, that another window can write.
#[derive(PartialEq)]
struct Seen {
    catalog: Option<i64>,
    billing: Option<u64>,
    alerts: Result<Vec<u8>, ErrorKind>,
    introduced: bool,
    #[cfg(feature = "prompt-history")]
    suggestions: Option<uuid::Uuid>,
}

impl Seen {
    fn read(library: &Library) -> Self {
        let root: &Path = library.root();
        Self {
            catalog: library.catalog_revision(),
            billing: super::billing_plugin::revision(root),
            alerts: std::fs::read(root.join("desktop-notifications.json")).map_err(|error| error.kind()),
            introduced: onboarding::finished(root),
            #[cfg(feature = "prompt-history")]
            suggestions: mercury_local_prompt_history_plugin::consent(root),
        }
    }
}

struct Changes { library: Library, last: Option<Seen> }

impl Changes {
    fn moved(&mut self) -> bool {
        let seen = Some(Seen::read(&self.library));
        let moved = seen != self.last;
        self.last = seen;
        moved
    }
}

fn now() -> i64 { chrono::Utc::now().timestamp_millis() }

/// The times, in milliseconds, an idle chat shows as an age or a countdown: its chats and routines.
fn moments(app: &Mercury) -> Vec<i64> {
    let chats = app.sessions.iter().chain(&app.current).map(|chat| chat.recency());
    let routines = app.scheduled.jobs().iter().filter_map(|job| job.next_run_at.as_deref());
    chats.chain(routines).map(date_groups::millis).collect()
}

/// The units a label for a moment `ms` ago, or `-ms` ahead, can be written in: overdue, then days,
/// hours or minutes. Two times in the same step read the same.
fn step(ms: i64) -> (bool, i64, i64) {
    let seconds = ms / 1000;
    let (unit, size) = match seconds.abs() { s if s < 3600 => (0, 60), s if s < 86_400 => (1, 3600), _ => (2, 86_400) };
    (seconds > 60, unit, seconds.abs() / size)
}

struct Ages { moments: Vec<i64>, last: (chrono::NaiveDate, Vec<(bool, i64, i64)>) }

impl Ages {
    fn new(moments: Vec<i64>, now: i64) -> Self { Self { last: Self::read(&moments, now), moments } }
    /// The day decides the chat list's date dividers.
    fn read(moments: &[i64], now: i64) -> (chrono::NaiveDate, Vec<(bool, i64, i64)>) {
        (date_groups::nominal_day(now), moments.iter().map(|at| step(now - at)).collect())
    }
    fn moved(&mut self, now: i64) -> bool {
        let read = Self::read(&self.moments, now);
        let moved = read != self.last;
        self.last = read;
        moved
    }
}

pub(super) fn tick(app: &mut Mercury) {
    let Some(library) = app.library.clone() else { return };
    super::notifications::refresh(app);
    super::billing::sync(app);
    let catalog = library.catalog_revision();
    if catalog == app.sync.catalog { return }
    let first = app.sync.catalog.is_none();
    app.sync.catalog = catalog;
    if !first && app.rename.is_none() { app.refresh_sessions(); }
}

#[cfg(test)]
mod tests {
    use super::super::*;
    #[test]
    fn a_chat_made_in_another_window_shows_up_here() {
        if !crate::interaction_tests::in_isolated_profile() {
            return;
        }
        let (mut app, _) = Mercury::new();
        let root = app.library.as_ref().unwrap().root().to_owned();
        // This window holds no chat, so the other process may reuse the empty one it made at launch.
        app.current = None; app.session = None;
        app.refresh_sessions();
        super::tick(&mut app);
        // Another process opens the same library and makes a chat.
        std::thread::sleep(std::time::Duration::from_millis(20));
        let other = mercury_library::Library::open(&root).unwrap();
        let made = other.create_session(None, None).unwrap();
        other.rename_session(&made.id, "Made elsewhere").unwrap();
        mercury_engine::Session::open(&made.directory).unwrap().record_turn(mercury_engine::Turn { message_times: vec![], context: String::new(), attachments: vec![], prompt: "Hi".into(),
            model: "m".into(), entries: vec![mercury_engine::Entry::Assistant { continuation: None, text: "Hello".into(), calls: vec![] }], status: mercury_engine::Status::Complete }).unwrap();
        other.touch_session(&made.id).unwrap();
        assert!(!app.sessions.iter().any(|s| s.id == made.id));
        super::tick(&mut app);
        assert!(app.sessions.iter().any(|s| s.id == made.id && s.title == "Made elsewhere"), "the other window's chat is listed");
    }

    fn idle_chat() -> Mercury {
        let (mut app, _) = Mercury::new();
        app.onboarding.open = false;
        app.screen = Screen::Chat;
        assert!(super::quiet(&app));
        app
    }

    #[test]
    fn only_an_idle_chat_waits_for_a_difference() {
        if !crate::interaction_tests::in_isolated_profile() { return; }
        let mut app = idle_chat();
        let quiet = super::quiet;
        for screen in [Screen::Agents, Screen::Cron, Screen::Provider] {
            app.screen = screen;
            assert!(!quiet(&app), "{screen:?} can show a running clock");
        }
        app.screen = Screen::Chat;
        app.running = true;
        assert!(!quiet(&app));
        app.running = false;
        app.chat.pause.completed(true, Some(1));
        assert!(!quiet(&app), "a paused reply gives up after a while");
        app.chat.pause = Default::default();
        app.models.picker = true;
        assert!(!quiet(&app));
        app.models.picker = false;
        app.onboarding.open = true;
        assert!(!quiet(&app));
        app.onboarding.open = false;
        app.tray.open = true;
        assert!(!quiet(&app));
        app.tray.open = false;
        app.statusbar.menu = Some(statusbar::Menu::Resources);
        assert!(!quiet(&app));
        app.statusbar.menu = None;
        let _ = app.commands.open();
        assert!(!quiet(&app));
        app.commands.close();

        let status = app.free_tier.status.as_mut().unwrap();
        status.notice_pending = true;
        app.billing.revision = Some(0);
        assert!(!quiet(&app), "the offer is retried while another window holds the profile");
        app.billing.revision = None;
        assert!(quiet(&app), "no offer is due while billing is off");
    }

    #[test]
    fn a_first_window_also_watches_for_links() {
        if !crate::interaction_tests::in_isolated_profile() { return; }
        let mut app = idle_chat();
        let units = |app: &Mercury| super::subscription(app).units();
        for screen in [Screen::Chat, Screen::Agents] {
            app.screen = screen;
            HANDOFF_PRIMARY.store(false, std::sync::atomic::Ordering::Relaxed);
            let without = units(&app);
            HANDOFF_PRIMARY.store(true, std::sync::atomic::Ordering::Relaxed);
            assert_eq!(units(&app), without + 1, "{screen:?}");
        }
        HANDOFF_PRIMARY.store(false, std::sync::atomic::Ordering::Relaxed);
        app.library = None;
        app.screen = Screen::Chat;
        assert_eq!(units(&app), 1, "without a library there is only the plain timer");
    }

    #[test]
    fn a_watcher_restarts_for_another_profile_or_route() {
        use std::hash::{DefaultHasher, Hash, Hasher};
        let folders = [tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap()];
        let key = |folder: usize, local: bool| {
            let mut state = DefaultHasher::new();
            super::Profile { library: mercury_library::Library::open(folders[folder].path()).unwrap(), local }.hash(&mut state);
            state.finish()
        };
        assert_eq!(key(0, true), key(0, true));
        assert_ne!(key(0, true), key(1, true));
        assert_ne!(key(0, true), key(0, false));

        if !crate::interaction_tests::in_isolated_profile() { return; }
        let mut app = idle_chat();
        assert!(super::local(&app));
        app.connections.config.mode = connections::Mode::Remote;
        assert!(!super::local(&app));
    }

    #[test]
    fn the_worker_reports_each_change_once_and_never_blocks_a_save() {
        let folder = tempfile::tempdir().unwrap();
        let library = mercury_library::Library::open(folder.path()).unwrap();
        let chat = library.create_session(None, Some("First")).unwrap();
        let mut changes = super::Changes { library: library.clone(), last: None };
        let mut once = |why: &str| {
            assert!(changes.moved(), "{why}");
            assert!(!changes.moved(), "{why}, already told");
        };
        once("the first look");
        library.rename_session(&chat.id, "Second").unwrap();
        once("another window renamed a chat");
        std::fs::write(folder.path().join("desktop-notifications.json"), r#"{"enabled":false}"#).unwrap();
        once("notification settings changed");
        std::fs::write(folder.path().join("onboarding-complete"), "").unwrap();
        once("the introduction was finished");
        if billing_plugin::AVAILABLE {
            std::fs::write(folder.path().join("desktop-portal-billing.json"), r#"{"disabled":true,"revision":1}"#).unwrap();
            once("billing was switched off");
        }

        let reader = library.clone();
        let watching = std::thread::spawn(move || {
            let mut changes = super::Changes { library: reader, last: None };
            for _ in 0..200 { changes.moved(); }
        });
        for name in 0..20 { library.rename_session(&chat.id, &format!("Name {name}")).unwrap(); }
        watching.join().unwrap();
        assert_eq!(library.session(&chat.id).unwrap().title, "Name 19");
    }

    #[test]
    fn an_age_on_screen_moves_exactly_when_its_label_does() {
        let second = 1000;
        for s in 1..200_000 {
            if portal_shell::chat_age(s) != portal_shell::chat_age(s - 1) {
                assert_ne!(super::step(s * second), super::step((s - 1) * second), "the label changes at {s} seconds");
            }
        }
        // A routine counts down in the same units and turns overdue after a minute.
        for (before, after) in [(-120, -119), (-60, -59), (60, 61), (-3600, -3599), (-86_400, -86_399)] {
            assert_ne!(super::step(before * second), super::step(after * second), "{before} to {after}");
        }
        for (before, after) in [(-119, -100), (0, 59), (61, 119), (7200, 10_799)] {
            assert_eq!(super::step(before * second), super::step(after * second), "{before} to {after} reads the same");
        }

        let start = 1_700_000_000_000;
        let mut ages = super::Ages::new(vec![start], start);
        assert!(!ages.moved(start + 59 * second));
        assert!(ages.moved(start + 60 * second));
        assert!(!ages.moved(start + 60 * second));
        let mut day = super::Ages::new(vec![], start);
        assert!(!day.moved(start));
        assert!(day.moved(start + 86_400 * second), "the date dividers follow the day");
    }

    #[test]
    fn the_times_on_an_idle_chat_are_its_chats_and_routines() {
        if !crate::interaction_tests::in_isolated_profile() { return; }
        let mut app = idle_chat();
        let listed = app.library.as_ref().unwrap().create_session(None, Some("Listed")).unwrap();
        let open = app.library.as_ref().unwrap().create_session(None, Some("Open")).unwrap();
        app.sessions = vec![listed.clone()];
        app.current = Some(open.clone());
        assert_eq!(super::moments(&app), [&listed, &open].map(|chat| date_groups::millis(chat.recency())));
    }

    #[tokio::test(start_paused = true)]
    async fn a_watcher_speaks_only_when_something_is_due() {
        use iced::futures::StreamExt;
        let start = tokio::time::Instant::now();
        let mut ticks = std::pin::pin!(super::due(std::time::Duration::from_secs(1), 0, |looks: &mut u32| { *looks += 1; *looks % 3 == 0 }));
        for seconds in [3, 6] {
            assert_eq!(ticks.next().await, Some(()));
            assert_eq!(start.elapsed().as_secs(), seconds);
        }
    }
}
