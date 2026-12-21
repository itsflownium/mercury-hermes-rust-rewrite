//! Cross-window updates for the active profile. Every writer, including a
//! standalone desktop, commits to the same catalog. Neither a gateway connection
//! nor an open chat is required. A transcript still belongs to its one window.
use super::{
    Mercury, Message,
    changes::{Changes, Interest},
    connections, notifications,
};
use iced::{Subscription, futures::SinkExt};
use mercury_library::{CatalogSnapshot, Library};
use std::{
    hash::{Hash, Hasher},
    sync::Arc,
    time::Instant,
};

#[derive(Default)]
pub(super) struct State {
    pending: Option<Observation>,
    pub(super) last_read: Option<Instant>,
}

#[derive(Clone)]
struct Source {
    library: Library,
    local: bool,
}

impl Source {
    fn for_app(app: &Mercury) -> Option<Self> {
        Some(Self {
            library: app.library.clone()?,
            local: app.connections.config.mode == connections::Mode::Local,
        })
    }

    fn active(&self, app: &Mercury) -> bool {
        app.library.as_ref().is_some_and(|live| {
            live.root() == self.library.root() && live.identity() == self.library.identity()
        }) && self.local == (app.connections.config.mode == connections::Mode::Local)
    }
}

impl Hash for Source {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.library.root().hash(state);
        self.library.identity().hash(state);
        self.local.hash(state);
    }
}

#[derive(Clone)]
pub(super) struct Observation {
    source: Source,
    started: Instant,
    prefs: Result<notifications::Prefs, String>,
    catalog: Option<Arc<CatalogSnapshot>>,
}

#[derive(Default)]
struct Seen {
    revision: Option<i64>,
    prefs: Option<Result<notifications::Prefs, String>>,
}

impl Seen {
    fn read(&mut self, source: &Source) -> Option<Observation> {
        let started = Instant::now();
        let library = &source.library;
        let prefs = notifications::read(library.root());
        let mut catalog = None;
        if source.local
            && let Some(revision) = library.catalog_revision()
            && self.revision != Some(revision)
            && let Ok(snapshot) = library.catalog_snapshot()
        {
            self.revision = Some(revision);
            catalog = Some(Arc::new(snapshot));
        }
        if catalog.is_none() && self.prefs.as_ref() == Some(&prefs) {
            return None;
        }
        self.prefs = Some(prefs.clone());
        Some(Observation {
            source: source.clone(),
            started,
            prefs,
            catalog,
        })
    }
}

fn watch(source: &Source) -> impl iced::futures::Stream<Item = Message> + use<> {
    let source = source.clone();
    iced::stream::channel(
        1,
        move |mut out: iced::futures::channel::mpsc::Sender<Message>| async move {
            let mut changes =
                Changes::start(source.library.root().to_owned(), Interest::Profile).await;
            let mut seen = Seen::default();
            loop {
                let target = source.clone();
                let scan = tokio::task::spawn_blocking(move || {
                    let result = seen.read(&target);
                    (seen, result)
                })
                .await;
                let Ok((next, observation)) = scan else {
                    return;
                };
                seen = next;
                if let Some(observation) = observation
                    && out.send(Message::Sync(observation)).await.is_err()
                {
                    return;
                }
                changes.changed().await;
            }
        },
    )
}

pub(super) fn subscription(app: &Mercury) -> Subscription<Message> {
    match Source::for_app(app) {
        Some(source) => Subscription::run_with(source, watch),
        None => Subscription::none(),
    }
}

pub(super) fn observe(app: &mut Mercury, observation: Observation) {
    if !observation.source.active(app) {
        return;
    }
    app.notifications
        .apply(observation.started, observation.prefs.clone());
    if observation.catalog.is_some() {
        app.sync.pending = Some(observation);
    }
}

pub(super) fn flush(app: &mut Mercury) {
    if app.rename.is_none()
        && let Some(observation) = app.sync.pending.take()
        && observation.source.active(app)
        && app
            .sync
            .last_read
            .is_none_or(|at| at <= observation.started)
        && let Some(catalog) = observation.catalog
    {
        app.sync.last_read = Some(observation.started);
        app.refresh_local_sessions(&catalog);
    }
}

#[cfg(test)]
pub(super) fn tick(app: &mut Mercury) {
    if let Some(source) = Source::for_app(app)
        && let Some(observation) = Seen::default().read(&source)
    {
        observe(app, observation);
        flush(app);
    }
}

#[cfg(test)]
mod tests {
    use super::super::*;
    #[test]
    fn unchanged_reads_stay_silent_and_a_rename_defers_publication() {
        crate::interaction_tests::isolated_ui_test(|| {
            let (mut app, _) = Mercury::new();
            let source = super::Source::for_app(&app).unwrap();
            let mut seen = super::Seen::default();
            let observation = seen.read(&source).unwrap();
            assert!(seen.read(&source).is_none());
            app.rename = Some("draft".into());
            super::observe(&mut app, observation);
            super::flush(&mut app);
            assert!(app.sync.pending.is_some());
            app.rename = None;
            super::flush(&mut app);
            assert!(app.sync.pending.is_none());
            assert!(app.sync.last_read.is_some());
            let mut stale = super::Seen::default().read(&source).unwrap();
            stale.source.local = !source.local;
            super::observe(&mut app, stale);
            assert!(app.sync.pending.is_none());
        });
    }

    #[test]
    fn a_chat_made_in_another_window_shows_up_here() {
        if !crate::interaction_tests::in_isolated_profile() {
            return;
        }
        let (mut app, _) = Mercury::new();
        let root = app.library.as_ref().unwrap().root().to_owned();
        // This window holds no chat, so the other process may reuse the empty one it made at launch.
        app.current = None;
        app.session = None;
        app.refresh_sessions();
        super::tick(&mut app);
        // Another process opens the same library and makes a chat.
        std::thread::sleep(std::time::Duration::from_millis(20));
        let other = mercury_library::Library::open(&root).unwrap();
        let made = other.create_session(None, None).unwrap();
        other.rename_session(&made.id, "Made elsewhere").unwrap();
        mercury_engine::Session::open(&made.directory)
            .unwrap()
            .record_turn(mercury_engine::Turn {
                message_times: vec![],
                context: String::new(),
                attachments: vec![],
                prompt: "Hi".into(),
                model: "m".into(),
                entries: vec![mercury_engine::Entry::Assistant {
                    continuation: None,
                    text: "Hello".into(),
                    calls: vec![],
                }],
                status: mercury_engine::Status::Complete,
            })
            .unwrap();
        other.touch_session(&made.id).unwrap();
        assert!(!app.sessions.iter().any(|s| s.id == made.id));
        super::tick(&mut app);
        assert!(
            app.sessions
                .iter()
                .any(|s| s.id == made.id && s.title == "Made elsewhere"),
            "the other window's chat is listed"
        );
    }
}
