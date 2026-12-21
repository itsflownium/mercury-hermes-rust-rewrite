//! Cross-window updates for the active profile. Every writer, including a
//! standalone desktop, commits to the same catalog. Neither a gateway connection
//! nor an open chat is required. A transcript still belongs to its one window.
use super::{
    changes::{Changes, Interest},
    notifications,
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
    fn new(library: Option<&Library>, local: bool) -> Option<Self> {
        Some(Self {
            library: library?.clone(),
            local,
        })
    }

    fn active(&self, library: Option<&Library>, local: bool) -> bool {
        self.local == local
            && library.is_some_and(|live| {
                live.root() == self.library.root() && live.identity() == self.library.identity()
            })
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

fn watch(source: &Source) -> impl iced::futures::Stream<Item = Observation> + use<> {
    let source = source.clone();
    iced::stream::channel(
        1,
        move |mut out: iced::futures::channel::mpsc::Sender<Observation>| async move {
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
                    && out.send(observation).await.is_err()
                {
                    return;
                }
                changes.changed().await;
            }
        },
    )
}

pub(super) fn subscription(library: Option<&Library>, local: bool) -> Subscription<Observation> {
    match Source::new(library, local) {
        Some(source) => Subscription::run_with(source, watch),
        None => Subscription::none(),
    }
}

impl State {
    pub(super) fn observe(
        &mut self,
        library: Option<&Library>,
        local: bool,
        notifications: &mut notifications::State,
        observation: Observation,
    ) {
        if !observation.source.active(library, local) {
            return;
        }
        notifications.apply(observation.started, observation.prefs.clone());
        if observation.catalog.is_some() {
            self.pending = Some(observation);
        }
    }

    pub(super) fn take_catalog(
        &mut self,
        library: Option<&Library>,
        local: bool,
    ) -> Option<Arc<CatalogSnapshot>> {
        let observation = self.pending.take()?;
        if !observation.source.active(library, local)
            || self.last_read.is_some_and(|at| at > observation.started)
        {
            return None;
        }
        self.last_read = Some(observation.started);
        observation.catalog
    }
}

#[cfg(test)]
pub(super) fn tick(app: &mut super::Mercury) {
    if let Some(source) = Source::new(
        app.library.as_ref(),
        app.connections.config.mode == super::connections::Mode::Local,
    ) && let Some(observation) = Seen::default().read(&source)
    {
        app.observe_profile(observation);
        app.flush_profile();
    }
}

#[cfg(test)]
mod tests {
    use super::super::*;
    #[test]
    fn unchanged_reads_stay_silent_and_a_rename_defers_publication() {
        crate::interaction_tests::isolated_ui_test(|| {
            let (mut app, _) = Mercury::new();
            let source = super::Source::new(app.library.as_ref(), true).unwrap();
            let mut seen = super::Seen::default();
            let observation = seen.read(&source).unwrap();
            assert!(seen.read(&source).is_none());
            app.rename = Some("draft".into());
            app.observe_profile(observation);
            app.flush_profile();
            assert!(app.sync.pending.is_some());
            app.rename = None;
            app.flush_profile();
            assert!(app.sync.pending.is_none());
            assert!(app.sync.last_read.is_some());
            let mut stale = super::Seen::default().read(&source).unwrap();
            stale.source.local = !source.local;
            app.observe_profile(stale);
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
