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
        let library = &source.library;
        // A local refresh can finish while SQLite is opening. Date the read
        // after probing the revision so that refresh cannot supersede a newer
        // revision we are about to mark as seen.
        let revision = source.local.then(|| library.catalog_revision()).flatten();
        let started = Instant::now();
        let prefs = notifications::read(library.root());
        let mut catalog = None;
        if let Some(revision) = revision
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
        if observation.catalog.is_some()
            && self
                .pending
                .as_ref()
                .is_none_or(|pending| pending.started <= observation.started)
        {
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
pub(super) use tests::tick;

#[cfg(test)]
mod tests;
