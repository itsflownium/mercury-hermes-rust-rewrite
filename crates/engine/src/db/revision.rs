//! Reuse a single idle read-only connection per library. The slot holds no
//! transaction, so each lookup observes the latest committed catalog.
use super::*;

#[cfg(unix)]
#[derive(Debug, PartialEq, Eq)]
struct FileId {
    path: PathBuf,
    device: u64,
    inode: u64,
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
    }))
}

/// Clones share one idle handle. Never retain a Windows file handle between
/// probes, since it could prevent profile moves or deletion.
#[derive(Debug, Clone, Default)]
pub struct RevisionReader {
    #[cfg(unix)]
    idle: std::sync::Arc<std::sync::Mutex<Option<(FileId, Connection)>>>,
}

impl RevisionReader {
    #[cfg(not(unix))]
    pub fn read(&self, root: &Path, name: &str) -> Result<Option<i64>> {
        document_revision(root, name)
    }

    #[cfg(unix)]
    pub fn read(&self, root: &Path, name: &str) -> Result<Option<i64>> {
        // Take the connection out before filesystem work or a SQLite busy wait.
        let previous = self.idle.lock().unwrap_or_else(|e| e.into_inner()).take();
        let Some(id) = file_id(root)? else {
            return Ok(None);
        };
        let db = match previous {
            Some((key, db)) if key == id && current_reader(&db)? => db,
            _ => {
                let Some(db) = open_current_read_only(root)? else {
                    // Keep migration and refusal of incompatible databases on the normal path.
                    return document_revision(root, name);
                };
                db
            }
        };
        let value = query_revision(&db, name)?;
        if file_id(root)?.as_ref() != Some(&id) {
            drop(db);
            return document_revision(root, name);
        }
        let old = self
            .idle
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .replace((id, db));
        drop(old);
        Ok(value)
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
                .as_ref()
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
        assert!(probe.idle.lock().unwrap().is_none());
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
