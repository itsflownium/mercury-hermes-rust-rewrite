//! Bounded storage checks for recurring readiness samples.
use super::Library;
use anyhow::{Context, Result, ensure};
use std::{fs, path::Path, time::SystemTime};

#[derive(Clone, Debug, PartialEq, Eq)]
struct FileStamp {
    modified: SystemTime,
    len: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct DirectoryStamp {
    modified: SystemTime,
    len: u64,
    #[cfg(unix)]
    device: u64,
    #[cfg(unix)]
    inode: u64,
    #[cfg(unix)]
    changed: (i64, i64),
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct StorageMark {
    revision: Option<i64>,
    legacy: Option<FileStamp>,
    sessions: DirectoryStamp,
}

/// Remembers the last validated catalog and directory state for recurring probes.
#[derive(Default)]
pub struct StorageProbe {
    mark: Option<StorageMark>,
}

impl StorageProbe {
    /// Check that the profile store is readable, revalidating the catalog only when its mark changed.
    pub fn check(&mut self, library: &Library) -> Result<()> {
        let result = (|| {
            let mark = library.storage_mark()?;
            if self.mark.as_ref() != Some(&mark) {
                library.validate_storage()?;
                self.mark = Some(mark);
            }
            Ok(())
        })();
        if result.is_err() {
            self.mark = None;
        }
        result
    }
}

impl Library {
    fn storage_mark(&self) -> Result<StorageMark> {
        fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(self.root.join("library.lock"))
            .context("Could not open the native conversation catalog lock")?;
        let sessions = directory_stamp(&self.root.join("sessions"))?;
        let revision = self.probe_catalog_revision()?;
        let legacy = if revision.is_some() {
            None
        } else {
            legacy_stamp(&self.root.join("library.json"))?
        };
        ensure!(
            revision.is_some() || legacy.is_some(),
            "The native conversation catalog is missing"
        );
        Ok(StorageMark {
            revision,
            legacy,
            sessions,
        })
    }

    fn validate_storage(&self) -> Result<()> {
        self.with_catalog(false, |_| Ok(()))?;
        ensure!(
            self.has_catalog()?,
            "The native conversation catalog is missing"
        );
        Ok(())
    }
}

fn directory_stamp(path: &Path) -> Result<DirectoryStamp> {
    let metadata =
        fs::symlink_metadata(path).context("Could not read the profile sessions directory")?;
    ensure!(
        metadata.file_type().is_dir(),
        "The profile sessions path is not a directory"
    );
    let modified = metadata
        .modified()
        .context("Could not read the profile sessions timestamp")?;
    #[cfg(unix)]
    let (device, inode, changed) = {
        use std::os::unix::fs::MetadataExt;
        (
            metadata.dev(),
            metadata.ino(),
            (metadata.ctime(), metadata.ctime_nsec()),
        )
    };
    Ok(DirectoryStamp {
        modified,
        len: metadata.len(),
        #[cfg(unix)]
        device,
        #[cfg(unix)]
        inode,
        #[cfg(unix)]
        changed,
    })
}

fn legacy_stamp(path: &Path) -> Result<Option<FileStamp>> {
    match fs::metadata(path) {
        Ok(metadata) if metadata.is_file() => Ok(Some(FileStamp {
            modified: metadata
                .modified()
                .context("Could not read the native conversation catalog timestamp")?,
            len: metadata.len(),
        })),
        Ok(_) => anyhow::bail!("The native conversation catalog is not a regular file"),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error).context("Could not read the native conversation catalog"),
    }
}

#[cfg(test)]
mod tests;
