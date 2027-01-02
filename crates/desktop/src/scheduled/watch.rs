//! Routines run in the profile's gateway, so the desktop looks for what it saved. Reading every
//! routine and run, and redrawing for it, is worth doing only after something was saved.
use super::Action;
use iced::{Subscription, futures::{Stream, stream}};
use mercury_engine::cron::{Revision, Store};
use std::{hash::{Hash, Hasher}, time::Duration};

const EVERY: Duration = Duration::from_secs(15);

/// One opened profile. Opening another starts a new watch.
struct Opened { store: Store, scope: u64 }

impl Hash for Opened {
    fn hash<H: Hasher>(&self, state: &mut H) { self.scope.hash(state); }
}

pub(super) fn subscription(store: &Store, scope: u64, unread: bool) -> Subscription<Action> {
    if unread { return iced::time::every(EVERY).map(|_| Action::Tick); }
    Subscription::run_with(Opened { store: store.clone(), scope }, |opened| saves(opened.store.clone())).map(|()| Action::Tick)
}

/// Yields after each look that finds something saved since the last one. The first look counts, and
/// so does one that fails, so the page reads for itself and says why.
fn saves(store: Store) -> impl Stream<Item = ()> + Send + 'static {
    stream::unfold((store, None::<Revision>), |(store, last)| async move {
        loop {
            tokio::time::sleep(EVERY).await;
            let look = store.clone();
            let now = tokio::task::spawn_blocking(move || look.revision().ok()).await.ok()?;
            if now.is_none() || now != last { return Some(((), (store, now))); }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use iced::futures::StreamExt;
    use mercury_engine::cron::Draft;

    #[tokio::test(start_paused = true)]
    async fn only_a_save_or_a_failed_look_wakes_the_page() {
        let directory = tempfile::tempdir().unwrap();
        let gateway = Store::open_gateway(directory.path()).unwrap();
        let create = |prompt: &str| gateway.create(Draft { prompt: prompt.into(), ..Draft::default() }, chrono::Utc::now()).unwrap();
        create("Read the news");
        let mut saves = std::pin::pin!(saves(Store::open_view(directory.path()).unwrap()));
        let start = tokio::time::Instant::now();
        assert_eq!(saves.next().await, Some(()), "the first look");
        assert_eq!(start.elapsed().as_secs(), 15);

        let minute = Duration::from_secs(60);
        assert!(tokio::time::timeout(minute, saves.next()).await.is_err(), "nothing was saved");
        create("Check the build");
        assert!(tokio::time::timeout(EVERY * 2, saves.next()).await.is_ok());
        assert!(tokio::time::timeout(minute, saves.next()).await.is_err(), "told once");

        for file in std::fs::read_dir(directory.path()).unwrap().flatten().filter(|entry| entry.path().is_file()) {
            std::fs::write(file.path(), "broken").unwrap();
        }
        for _ in 0..2 {
            assert!(tokio::time::timeout(EVERY * 2, saves.next()).await.is_ok(), "an unreadable profile is read again each time");
        }
    }

    #[test]
    fn another_profile_or_a_failed_read_changes_the_watch() {
        use std::hash::DefaultHasher;
        let directory = tempfile::tempdir().unwrap();
        let store = Store::open_view(directory.path()).unwrap();
        let key = |scope| {
            let mut state = DefaultHasher::new();
            Opened { store: store.clone(), scope }.hash(&mut state);
            state.finish()
        };
        assert_eq!(key(1), key(1));
        assert_ne!(key(1), key(2));
        for unread in [true, false] { assert_eq!(subscription(&store, 1, unread).units(), 1); }

        let mut scheduled = super::super::Scheduled::new();
        for (result, unread) in [(Err("busy".to_owned()), true), (Ok(empty()), false)] {
            let _ = scheduled.update(Action::Loaded(scheduled.request, result), mercury_engine::Config::from_env());
            assert_eq!(scheduled.unread, unread);
        }
    }

    fn empty() -> super::super::Data {
        super::super::Data { jobs: vec![], runs: Default::default(), live: vec![], selected: None, inbox: Default::default() }
    }
}
