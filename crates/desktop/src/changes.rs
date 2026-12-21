//! Coalesced directory invalidations. The filesystem remains the source of truth.
//! Register before the initial scan so writes during startup cannot fall in a gap.
use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use std::{
    path::{Path, PathBuf},
    time::Duration,
};

const RECONCILE: Duration = Duration::from_secs(60);

#[derive(Clone, Copy)]
pub(super) enum Interest {
    Links,
    Profile,
}

impl Interest {
    fn matches(self, path: &Path) -> bool {
        match self {
            Self::Links => path.extension().is_some_and(|ext| ext == "uri"),
            Self::Profile => matches!(
                path.file_name().and_then(|name| name.to_str()),
                Some(mercury_library::CATALOG_CHANGED | "desktop-notifications.json")
            ),
        }
    }

    fn fallback(self) -> Duration {
        Duration::from_secs(match self {
            Self::Links => 1,
            Self::Profile => 2,
        })
    }
}

struct Native {
    _watcher: RecommendedWatcher,
    changes: async_channel::Receiver<()>,
}

impl Native {
    fn register(path: PathBuf, interest: Interest) -> notify::Result<Self> {
        if matches!(interest, Interest::Links) {
            std::fs::create_dir_all(&path)?;
        }
        let directory = path.canonicalize()?;
        let watched = directory.clone();
        let (tx, changes) = async_channel::bounded(1);
        let mut watcher = notify::recommended_watcher(move |result: notify::Result<Event>| {
            let Ok(event) = result else {
                tx.close();
                return;
            };
            if event.paths.contains(&watched)
                && matches!(
                    event.kind,
                    EventKind::Remove(_) | EventKind::Modify(notify::event::ModifyKind::Name(_))
                )
            {
                tx.close();
                return;
            }
            if event.need_rescan()
                || (!matches!(event.kind, EventKind::Access(_))
                    && event.paths.iter().any(|path| interest.matches(path)))
            {
                let _ = tx.try_send(());
            }
        })?;
        watcher.watch(&directory, RecursiveMode::NonRecursive)?;
        Ok(Self {
            _watcher: watcher,
            changes,
        })
    }
}

pub(super) struct Changes {
    directory: PathBuf,
    interest: Interest,
    native: Option<Native>,
}

impl Changes {
    pub async fn start(directory: PathBuf, interest: Interest) -> Self {
        let mut this = Self {
            directory,
            interest,
            native: None,
        };
        this.connect().await;
        this
    }

    async fn connect(&mut self) {
        let directory = self.directory.clone();
        let interest = self.interest;
        self.native = tokio::task::spawn_blocking(move || Native::register(directory, interest))
            .await
            .ok()
            .and_then(Result::ok);
    }

    /// Use the old cadence only when a native watcher is unavailable. Retry
    /// registration before the next scan, including after a directory move.
    pub async fn changed(&mut self) {
        if let Some(native) = &self.native {
            match tokio::time::timeout(RECONCILE, native.changes.recv()).await {
                Ok(Ok(())) => {
                    if matches!(self.interest, Interest::Profile) {
                        tokio::time::sleep(Duration::from_millis(80)).await;
                        let _ = native.changes.try_recv();
                    }
                    return;
                }
                Err(_) => return,
                Ok(Err(_)) => self.native = None,
            }
        }
        tokio::time::sleep(self.interest.fallback()).await;
        self.connect().await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filters_read_side_effects_and_incomplete_handoffs() {
        for file in [
            "mercury.db",
            "mercury.db-wal",
            "mercury.db-shm",
            "library.lock",
            "new.tmp",
        ] {
            assert!(!Interest::Profile.matches(Path::new(file)));
            assert!(!Interest::Links.matches(Path::new(file)));
        }
        assert!(Interest::Profile.matches(Path::new("desktop-notifications.json")));
        assert!(Interest::Links.matches(Path::new("a.uri")));
    }

    #[tokio::test]
    async fn a_missing_profile_retries_and_recovers() {
        let dir = tempfile::tempdir().unwrap();
        let profile = dir.path().join("profile");
        let mut changes = Changes::start(profile.clone(), Interest::Profile).await;
        assert!(changes.native.is_none());
        std::fs::create_dir(&profile).unwrap();
        tokio::time::pause();
        changes.changed().await;
        assert!(changes.native.is_some());
        let before = tokio::time::Instant::now();
        changes.changed().await;
        assert!(before.elapsed() >= RECONCILE);
    }

    #[tokio::test]
    async fn a_committed_catalog_and_preferences_wake_a_second_client() {
        let dir = tempfile::tempdir().unwrap();
        let library = mercury_library::Library::open(dir.path()).unwrap();
        let mut changes = Changes::start(dir.path().to_owned(), Interest::Profile).await;
        assert!(changes.native.is_some());
        let session = library.create_session(None, None).unwrap();
        library.rename_session(&session.id, "changed").unwrap();
        tokio::time::timeout(Duration::from_secs(5), changes.changed())
            .await
            .unwrap();
        assert_eq!(
            std::fs::metadata(dir.path().join(mercury_library::CATALOG_CHANGED))
                .unwrap()
                .len(),
            0
        );
        std::fs::write(dir.path().join("desktop-notifications.json"), "{}").unwrap();
        tokio::time::timeout(Duration::from_secs(5), changes.changed())
            .await
            .unwrap();
    }
}
