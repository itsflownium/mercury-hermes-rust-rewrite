//! Resolve native data before any caller initializes a new profile.
use anyhow::{Context, Result, ensure};
use directories::ProjectDirs;
use std::{
    fs, io,
    path::{Path, PathBuf},
};

pub(crate) fn application_dir() -> Result<PathBuf> {
    Ok(ProjectDirs::from("io.github", "itsflownium", "Mercury")
        .context("Could not locate Mercury data")?
        .data_local_dir()
        .to_owned())
}

pub(crate) fn legacy_dir() -> Result<PathBuf> {
    Ok(ProjectDirs::from("org", "HermesRust", "Hermes Rust Desktop")
        .context("Could not locate earlier native data")?
        .data_local_dir()
        .to_owned())
}

pub fn backup(legacy: &Path) -> PathBuf {
    legacy.with_file_name("mercury-upgrade-backup")
}

pub fn pending(legacy: &Path) -> PathBuf {
    legacy.with_file_name("mercury-upgrade-pending")
}

pub fn populated(root: &Path) -> Result<bool> {
    match fs::symlink_metadata(root) {
        Ok(meta) => ensure!(meta.is_dir(), "Expected a regular profile directory at {}", root.display()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e.into()),
    }
    // Mixed versions must elect a single reporter even for custom data roots.
    for entry in fs::read_dir(root)? {
        if entry?.file_name() != "status-report-leases" {
            return Ok(true);
        }
    }
    Ok(false)
}

/// The gateway owns draining and memory relocation. Other consumers must wait.
pub fn resolve() -> Result<(PathBuf, Option<PathBuf>)> {
    if let Some(path) = crate::environment::var_os("MERCURY_DATA_DIR") {
        ensure!(!path.is_empty(), "MERCURY_DATA_DIR must not be empty");
        return Ok((path.into(), None));
    }
    let root = application_dir()?;
    let old = legacy_dir()?;
    let needs_upgrade = populated(&old)? || pending(&old).try_exists()?;
    Ok((root, needs_upgrade.then_some(old)))
}
