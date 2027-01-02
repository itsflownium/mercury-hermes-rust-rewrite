//! What a window that lists every routine needs: one read of the saved document, and a cheap way to
//! tell whether it changed.
use super::*;

/// Every routine, run and Inbox item, all from the same moment.
#[derive(Debug, Clone)]
pub struct Overview {
    pub jobs: Vec<Job>,
    /// Newest first.
    pub runs: Vec<Run>,
    pub inbox: InboxPage,
}

/// Which saved routines these are: equal while nothing was saved in between. Routines that never
/// moved into the database are told apart by when their file changed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Revision(Option<i64>, Option<std::time::SystemTime>);

impl Store {
    /// The same answers as `jobs`, `all_runs` and `inbox_snapshot`, which each read the document.
    pub fn overview(&self) -> Result<Overview> {
        let mut document = self.read()?;
        document.runs.reverse();
        Ok(Overview {
            jobs: running(document.jobs, &document.runs),
            runs: document.runs,
            inbox: newest_first(document.inbox),
        })
    }

    /// Reads one number, not the document.
    pub fn revision(&self) -> Result<Revision> {
        let saved = db::document_revision(&self.profile, DOCUMENT)?;
        let changed = || fs::metadata(self.root.join(LEGACY)).and_then(|file| file.modified()).ok();
        Ok(Revision(saved, if saved.is_none() { changed() } else { None }))
    }
}

/// Show a routine with a live run as running.
pub(super) fn running(mut jobs: Vec<Job>, runs: &[Run]) -> Vec<Job> {
    for job in &mut jobs {
        if runs.iter().any(|run| run.job_id == job.id && run.status.live()) {
            job.state = "running".into();
        }
    }
    jobs
}

/// The whole Inbox as one page.
pub(super) fn newest_first(mut items: Vec<InboxItem>) -> InboxPage {
    items.sort_by(|a, b| b.delivered_at.cmp(&a.delivered_at).then_with(|| b.id.cmp(&a.id)));
    let total_count = items.len();
    let unread_count = items.iter().filter(|item| item.unread).count();
    InboxPage { items, unread_count, total_count, offset: 0, next_offset: None }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_read_gives_the_same_routines_runs_and_inbox() {
        let directory = tempfile::tempdir().unwrap();
        let store = Store::open_gateway(directory.path()).unwrap();
        let now = Utc::now();
        let draft = |prompt: &str| Draft { prompt: prompt.into(), ..Draft::default() };
        let live = store.create(draft("Still running"), now).unwrap();
        let done = store.create(draft("Finished"), now).unwrap();
        for request in ["first", "second"] {
            let claim = store.claim_gateway_now(&done.id, request, now).unwrap();
            store.finish(&claim, Outcome::Completed { output: request.into() }, now).unwrap();
        }
        store.claim_gateway_now(&live.id, "third", now).unwrap();

        let overview = store.overview().unwrap();
        let state = |job: &Job| overview.jobs.iter().find(|listed| listed.id == job.id).unwrap().state.clone();
        assert_eq!(state(&live), "running");
        assert_ne!(state(&done), "running");
        assert_eq!(overview.runs.iter().map(|run| run.job_id.as_str()).collect::<Vec<_>>(), [&live.id, &done.id, &done.id]);
        let value = |value: serde_json::Result<serde_json::Value>| value.unwrap();
        assert_eq!(value(serde_json::to_value(&overview.jobs)), value(serde_json::to_value(store.jobs().unwrap())));
        assert_eq!(value(serde_json::to_value(&overview.runs)), value(serde_json::to_value(store.all_runs().unwrap())));
        assert_eq!(overview.inbox, store.inbox_snapshot().unwrap());
    }

    #[test]
    fn the_revision_moves_with_every_save_and_only_then() {
        let directory = tempfile::tempdir().unwrap();
        let store = Store::open_gateway(directory.path()).unwrap();
        let empty = store.revision().unwrap();
        assert_eq!(store.revision().unwrap(), empty);

        let legacy = store.root.join(LEGACY);
        fs::write(&legacy, r#"{"jobs":[]}"#).unwrap();
        let unmoved = store.revision().unwrap();
        assert_ne!(unmoved, empty, "routines still in their old file are watched too");
        let later = std::time::SystemTime::now() + std::time::Duration::from_secs(60);
        File::options().write(true).open(&legacy).unwrap().set_modified(later).unwrap();
        assert_ne!(store.revision().unwrap(), unmoved);

        let job = store.create(Draft { prompt: "Read the news".into(), ..Draft::default() }, Utc::now()).unwrap();
        let created = store.revision().unwrap();
        assert!(created.0.is_some() && created.1.is_none(), "the saved number is enough on its own");
        store.pause(&job.id, Utc::now()).unwrap();
        let paused = store.revision().unwrap();
        assert_ne!(paused, created);
        store.overview().unwrap();
        assert_eq!(store.revision().unwrap(), paused, "reading changes nothing");
    }
}
