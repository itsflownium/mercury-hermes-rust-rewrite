//! Share read-only catalog connections across clones. A read owns its handle
//! until the statement or snapshot transaction has finished.
use super::*;

#[cfg(unix)]
#[derive(Debug, PartialEq, Eq)]
struct FileId {
    path: PathBuf,
    device: u64,
    inode: u64,
    mode: u32,
    owner: u32,
    group: u32,
}

#[cfg(unix)]
fn file_id(root: &Path) -> Result<Option<FileId>> {
    use std::os::unix::fs::MetadataExt;
    let path = root.join(FILE);
    let meta = match fs::symlink_metadata(&path) {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        other => other?,
    };
    ensure!(
        meta.file_type().is_file(),
        "The chat database must be a regular file"
    );
    Ok(Some(FileId {
        path: path.canonicalize()?,
        device: meta.dev(),
        inode: meta.ino(),
        mode: meta.mode(),
        owner: meta.uid(),
        group: meta.gid(),
    }))
}

/// The catalog and its change watcher can read concurrently. Keep at most
/// one idle handle for each. Windows closes every handle to allow profile moves.
#[derive(Debug, Clone, Default)]
pub struct RevisionReader {
    #[cfg(unix)]
    idle: std::sync::Arc<std::sync::Mutex<Vec<(FileId, Connection)>>>,
}

impl RevisionReader {
    pub fn read(&self, root: &Path, name: &str) -> Result<Option<i64>> {
        #[cfg(unix)]
        if let Some(revision) = self.with_reader(root, |db| query_revision(db, name))? {
            return Ok(revision);
        }
        document_revision(root, name)
    }

    /// Read all records in one snapshot. Initialization and migrations use
    /// the same open path as a catalog writer.
    pub fn read_catalog(&self, root: &Path, name: &str) -> Result<Option<Document>> {
        #[cfg(unix)]
        if let Some(document) = self.with_reader(root, |db| read_document(db, name))? {
            return Ok(document);
        }
        read_document(&mut open(root)?, name)
    }

    // Close every stale handle outside the lock. SQLite can keep file descriptors
    // alive until the last connection closes, including after a permission change.
    #[cfg(unix)]
    fn checkout(&self, id: Option<&FileId>) -> Option<Connection> {
        let mut idle = self.idle.lock().unwrap_or_else(|e| e.into_inner());
        if idle.iter().any(|(old, _)| Some(old) != id) {
            let stale = std::mem::take(&mut *idle);
            drop(idle);
            drop(stale);
            return None;
        }
        idle.pop().map(|(_, db)| db)
    }

    #[cfg(unix)]
    fn with_reader<T>(
        &self,
        root: &Path,
        read: impl FnOnce(&mut Connection) -> Result<T>,
    ) -> Result<Option<T>> {
        // Only hold the mutex while moving handles. Opening, dropping and
        // checking a connection can all touch the filesystem.
        let identity = file_id(root);
        let previous = self.checkout(identity.as_ref().ok().and_then(Option::as_ref));
        let Some(id) = identity? else {
            return Ok(None);
        };
        let mut db = match previous {
            Some(db) if db.is_autocommit() && current_reader(&db)? => db,
            _ => {
                let Some(db) = open_current_read_only(root)? else {
                    return Ok(None);
                };
                db
            }
        };
        let value = read(&mut db)?;
        if file_id(root)?.as_ref() != Some(&id) {
            return Ok(None);
        }
        if db.is_autocommit() && id.mode & 0o222 != 0 {
            let mut idle = self.idle.lock().unwrap_or_else(|e| e.into_inner());
            if idle.len() < 2 {
                idle.push((id, db));
            }
        }
        Ok(Some(value))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seed(root: &Path) -> Connection {
        let db = open(root).unwrap();
        db.execute(
            "INSERT INTO documents (name, revision, body) VALUES ('catalog', 1, '{}')",
            [],
        )
        .unwrap();
        db
    }

    #[test]
    fn revision_probe_tracks_commits_and_refuses_future_schemas() {
        let dir = tempfile::tempdir().unwrap();
        let probe = RevisionReader::default();
        let read = || probe.read(dir.path(), "catalog");
        assert_eq!(read().unwrap(), None);
        assert!(!dir.path().join(FILE).exists());
        let db = seed(dir.path());
        assert_eq!(read().unwrap(), Some(1));
        db.execute("UPDATE documents SET revision = 2", []).unwrap();
        assert_eq!(probe.clone().read(dir.path(), "catalog").unwrap(), Some(2));
        db.pragma_update(None, "user_version", SCHEMA_VERSION + 1)
            .unwrap();
        assert!(read().is_err());
    }

    #[cfg(unix)]
    #[test]
    fn revision_probe_releases_replaced_profiles_and_rejects_links() {
        let parent = tempfile::tempdir().unwrap();
        let dir = parent.path().join("active");
        let saved = parent.path().join("archived");
        fs::create_dir(&dir).unwrap();
        drop(seed(&dir));
        let probe = RevisionReader::default();
        assert_eq!(probe.read(&dir, "catalog").unwrap(), Some(1));
        assert!(
            probe
                .idle
                .lock()
                .unwrap()
                .last()
                .unwrap()
                .1
                .is_readonly("main")
                .unwrap()
        );
        fs::rename(&dir, &saved).unwrap();
        fs::create_dir(&dir).unwrap();
        drop(open(&dir).unwrap());
        assert_eq!(probe.read(&dir, "catalog").unwrap(), None);
        let third = parent.path().join("other");
        fs::create_dir(&third).unwrap();
        std::os::unix::fs::symlink(saved.join(FILE), third.join(FILE)).unwrap();
        assert!(probe.read(&third, "catalog").is_err());
        assert!(probe.idle.lock().unwrap().is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn read_only_profiles_do_not_keep_previously_writable_descriptors() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        drop(seed(dir.path()));
        let reader = RevisionReader::default();
        let read = || reader.read_catalog(dir.path(), "catalog").unwrap().unwrap();
        assert_eq!(read().body, "{}");
        assert_eq!(reader.idle.lock().unwrap().len(), 1);
        fs::set_permissions(dir.path().join(FILE), fs::Permissions::from_mode(0o400)).unwrap();
        assert_eq!(read().body, "{}");
        assert!(reader.idle.lock().unwrap().is_empty());
    }

    #[test]
    fn catalog_and_watcher_see_the_same_commits_and_reject_newer_schemas() {
        let dir = tempfile::tempdir().unwrap();
        let reader = RevisionReader::default();
        let writer = seed(dir.path());
        let snapshot = || reader.read_catalog(dir.path(), "catalog");
        assert_eq!(snapshot().unwrap().unwrap().body, "{}");
        writer
            .execute("UPDATE documents SET body = 'changed', revision = 2", [])
            .unwrap();
        assert_eq!(reader.clone().read(dir.path(), "catalog").unwrap(), Some(2));
        assert_eq!(snapshot().unwrap().unwrap().body, "changed");
        writer
            .pragma_update(None, "user_version", SCHEMA_VERSION + 1)
            .unwrap();
        assert!(snapshot().is_err());
    }

    #[cfg(unix)]
    #[test]
    fn overlapping_snapshots_return_only_two_idle_read_only_handles() {
        let dir = tempfile::tempdir().unwrap();
        let _writer = seed(dir.path());
        let reader = RevisionReader::default();
        let other = reader.clone();
        reader
            .with_reader(dir.path(), |first| {
                let tx = first.transaction()?;
                other.with_reader(dir.path(), |_| {
                    assert_eq!(reader.read(dir.path(), "catalog")?, Some(1));
                    Ok(())
                })?;
                tx.commit()?;
                Ok(())
            })
            .unwrap()
            .unwrap();
        let idle = reader.idle.lock().unwrap();
        assert_eq!(idle.len(), 2);
        assert!(
            idle.iter()
                .all(|(_, db)| db.is_autocommit() && db.is_readonly("main").unwrap())
        );
    }

    #[cfg(unix)]
    #[test]
    #[ignore = "compare short-lived SQLite connections to a warm revision probe"]
    fn revision_probe_timings() {
        let root = tempfile::tempdir().unwrap();
        let _writer = seed(root.path());
        let probe = RevisionReader::default();
        for reuse in [false, true] {
            let mut samples = Vec::new();
            for i in 0..101 {
                let start = std::time::Instant::now();
                let revision = if reuse {
                    probe.read(root.path(), "catalog")
                } else {
                    document_revision(root.path(), "catalog")
                };
                let elapsed = start.elapsed();
                assert_eq!(revision.unwrap(), Some(1));
                if i != 0 {
                    samples.push(elapsed);
                }
            }
            samples.sort();
            eprintln!(
                "Catalog revision reuse={reuse} median {:?} p95 {:?}",
                (samples[49] + samples[50]) / 2,
                samples[94]
            );
        }
    }
}
