//! Installation identity shared by authenticated status and profile-scoped uploads.
use anyhow::{Context, Result, ensure};
use std::{fs, io::Write, path::Path};
use tempfile::NamedTempFile;
use uuid::Uuid;

pub(crate) fn install_id(home: &Path) -> Result<String> {
    let root = if home
        .parent()
        .and_then(Path::file_name)
        .is_some_and(|n| n == "profiles")
    {
        home.parent()
            .and_then(Path::parent)
            .context("Invalid profile home")?
    } else {
        home
    };
    let path = root.join("install_id");
    fn read(path: &Path) -> Result<String> {
        let raw = fs::read_to_string(path)?;
        let id = raw
            .trim_start_matches('\u{feff}')
            .trim()
            .to_ascii_lowercase();
        ensure!(
            id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit()),
            "Invalid installation identity"
        );
        Ok(id)
    }
    match fs::symlink_metadata(&path) {
        Ok(meta) => {
            ensure!(meta.is_file(), "Invalid installation identity");
            return read(&path);
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
    }
    let mut file = NamedTempFile::new_in(root)?;
    writeln!(file, "{}", Uuid::new_v4().simple())?;
    file.as_file().sync_all()?;
    match file.persist_noclobber(&path) {
        Ok(_) => {}
        Err(e) if e.error.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(e.into()),
    }
    read(&path)
}
