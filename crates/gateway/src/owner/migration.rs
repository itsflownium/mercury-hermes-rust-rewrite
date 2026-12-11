//! Native upgrades never open the new catalog until every profile validates.
use super::{canonical_profile_id, discover, profile_id, try_local_owner_lock};
use anyhow::{Context, Result, ensure};
use mercury_engine::{
    db,
    native_root::{backup, pending, populated, resolve},
};
use std::{
    fs::{self, File, OpenOptions},
    path::{Path, PathBuf},
    time::Duration,
};

/// Commands inspecting or controlling an owner must not drain it as a side effect.
pub(super) fn existing_dir() -> Result<PathBuf> {
    let (new, old) = resolve()?;
    if let Some(old) = old {
        ensure!(
            !populated(&new)? && !pending(&old).try_exists()?,
            "Select an explicit data directory or finish the profile upgrade"
        );
        return Ok(old);
    }
    Ok(new)
}

pub async fn default_dir() -> Result<PathBuf> {
    let (new, old) = resolve()?;
    if let Some(old) = old {
        migrate(&old, &new).await.with_context(|| {
            format!("Could not migrate {} to {}. Close earlier app instances and retry", old.display(), new.display())
        })?;
    }
    Ok(new)
}

fn check_regular(path: &Path) -> Result<()> {
    match path.symlink_metadata() {
        Ok(meta) => ensure!(meta.is_file(), "Invalid file {}", path.display()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
        Err(e) => return Err(e.into()),
    }
    Ok(())
}

fn lock(path: &Path) -> Result<File> {
    check_regular(path)?;
    let file = OpenOptions::new().read(true).write(true).create(true).truncate(false).open(path)?;
    file.try_lock().with_context(|| format!("{} is in use", path.display()))?;
    Ok(file)
}

fn profiles(root: &Path) -> Result<Vec<PathBuf>> {
    let mut homes = vec![PathBuf::new()];
    let registry = root.join("profiles");
    if registry.try_exists()? {
        ensure!(registry.symlink_metadata()?.is_dir(), "Invalid profile registry");
        for entry in fs::read_dir(registry)? {
            let entry = entry?;
            if entry.file_type()?.is_dir() {
                let name = entry.file_name().into_string().map_err(|_| anyhow::anyhow!("Invalid profile name"))?;
                ensure!(
                    mercury_library::profiles::valid_name(&name),
                    "Unfinished profile operation in profiles/{name}"
                );
                homes.push(Path::new("profiles").join(name));
            }
        }
    }
    homes.sort();
    Ok(homes)
}

// Only a matching source/destination pair can finish an interrupted publish.
const RECEIPT: &str = ".mercury-upgrade.json";

fn receipt(home: &Path, old: &Path, new: &Path) -> Result<uuid::Uuid> {
    let path = home.join(RECEIPT);
    check_regular(&path)?;
    let (from, to, id): (PathBuf, PathBuf, String) = serde_json::from_reader(File::open(path)?)?;
    ensure!(from == old && to == new, "Unexpected native migration paths");
    Ok(uuid::Uuid::parse_str(&id)?)
}

fn mark_source(old: &Path, new: &Path) -> Result<()> {
    let path = old.join(RECEIPT);
    if path.try_exists()? {
        receipt(old, old, new)?;
    } else {
        let file = tempfile::NamedTempFile::new_in(old)?;
        serde_json::to_writer(file.as_file(), &(old, new, uuid::Uuid::new_v4().to_string()))?;
        file.as_file().sync_all()?;
        file.persist_noclobber(path)?;
    }
    Ok(())
}

// Joining an empty component adds a trailing separator, changing the Windows
// verbatim path hashed by the control pipe.
fn home_at(root: &Path, relative: &Path) -> PathBuf {
    if relative.as_os_str().is_empty() { root.to_owned() } else { root.join(relative) }
}

fn verify_publish(pending: &Path, old: &Path, new: &Path) -> Result<()> {
    ensure!(receipt(pending, old, new)? == receipt(new, old, new)?, "Conflicting upgrade receipts");
    let target = new
        .parent()
        .context("Missing data directory parent")?
        .canonicalize()?
        .join(new.file_name().context("Missing data directory")?);
    for relative in profiles(pending)? {
        let home = home_at(new, &relative);
        let expected = home_at(&target, &relative);
        ensure!(profile_id(&home)? == canonical_profile_id(&expected)?, "Unexpected published profile identity");
        check_regular(&home.join("gateway-owner.lock"))?;
        let _owner = try_local_owner_lock(&home)?.context("Published profile in use")?;
        if let Some(plugin) = crate::stock_plugins::memory_plugin() {
            plugin.registered_capture_owner(&home, None)?;
        }
    }
    Ok(())
}

async fn migrate(old: &Path, new: &Path) -> Result<()> {
    let pending = pending(old);
    let backup = backup(old);
    let _upgrade = lock(&old.with_file_name(".mercury-upgrade.lock"))?;
    // Windows requires the owner handles closed during both directory moves.
    // A crash between moves leaves the complete source at the pending name.
    if pending.try_exists()? {
        ensure!(
            populated(&pending)? && !backup.try_exists()? && !populated(old)?,
            "Conflicting migration recovery folders"
        );
        if populated(new)? {
            verify_publish(&pending, old, new)?;
            fs::rename(&pending, &backup)?;
            return Ok(());
        }
        receipt(&pending, old, new)?;
        fs::rename(&pending, old)?;
    }
    if !populated(old)? {
        return Ok(());
    }
    ensure!(!populated(new)?, "Both native data directories contain data. Select one with MERCURY_DATA_DIR");
    ensure!(!backup.try_exists()?, "Previous upgrade backup exists at {}", backup.display());
    let source = old.canonicalize()?;
    let parent = new.parent().context("Missing data directory parent")?;
    fs::create_dir_all(parent)?;
    let target = parent.canonicalize()?.join(new.file_name().context("Invalid data directory")?);
    ensure!(!target.starts_with(&source), "Overlapping application roots");
    let homes = profiles(&source)?;
    for relative in &homes {
        let home = home_at(&source, relative);
        if home.join("mercury-handoff.lock").try_exists()? {
            drop(lock(&home.join("mercury-handoff.lock"))?);
        }
        if let Some(owner) = discover(&home).await? {
            ensure!(owner.is_native(), "A stock gateway owns {}", home.display());
            owner.drain(Duration::from_secs(30)).await?;
        }
    }
    let mut locks = vec![lock(&source.join("profiles.lock"))?];
    ensure!(profiles(&source)? == homes, "Profiles changed during gateway drain");
    if source.join("profiles").is_dir() {
        for name in [".gateway-profile-renames.lock", ".reliquary-legacy-renames.lock"] {
            locks.push(lock(&source.join("profiles").join(name))?);
        }
    }
    for relative in &homes {
        let home = home_at(&source, relative);
        locks.push(lock(&home.join("mercury-handoff.lock"))?);
        check_regular(&home.join("gateway-owner.lock"))?;
        locks.push(try_local_owner_lock(&home)?.context("A gateway is still running")?);
        locks.push(lock(&home.join("library.lock"))?);
    }
    let stage = tempfile::Builder::new().prefix(".mercury-upgrade-").tempdir_in(parent)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(stage.path(), fs::Permissions::from_mode(0o700))?;
    }
    let staged = stage.path().canonicalize()?;
    mark_source(old, new)?;
    let mut files = Vec::new();
    plan_copy(&source, &mut locks, &homes, Path::new(""), &mut files)?;
    // Hold all session and worker leases before copying any database pages.
    for relative in files {
        let path = source.join(&relative);
        let out = staged.join(&relative);
        let meta = path.symlink_metadata()?;
        if meta.is_dir() {
            fs::create_dir(&out)?;
            continue;
        }
        ensure!(meta.is_file(), "Unexpected file type at {}", path.display());
        ensure!(fs::copy(&path, &out)? == meta.len(), "Incomplete copy of {}", path.display());
        if !meta.permissions().readonly() {
            OpenOptions::new().write(true).open(&out)?.sync_all()?;
        }
        let digest =
            |file: &Path| -> Result<_> { Ok(blake3::Hasher::new().update_reader(File::open(file)?)?.finalize()) };
        ensure!(digest(&path)? == digest(&out)?, "Copy verification failed for {}", path.display());
    }
    for relative in &homes {
        let home = home_at(&staged, relative);
        let from = home_at(&source, relative);
        let to = home_at(&target, relative);
        let _owner = try_local_owner_lock(&home)?.context("Staged profile in use")?;
        ensure!(
            mercury_engine::profile_home::identity(&home)? == mercury_engine::profile_home::identity(&from)?,
            "Profile identity changed during migration"
        );
        mercury_library::Library::validate_staged_catalog(&home)?;
        if let Some(db) = db::open_existing(&home)? {
            let status: String = db.query_row("PRAGMA quick_check", [], |row| row.get(0))?;
            ensure!(status == "ok", "Invalid chat database at {}", from.display());
        }
        mercury_library::profiles::relocate_projection(&home, &from, &to)?;
        #[cfg(feature = "reliquary")]
        mercury_reliquary_plugin::relocate_native_profile(&home, &from, &to)?;
        #[cfg(not(feature = "reliquary"))]
        ensure!(
            !home.join("plugin-data/reliquary-storage.json").try_exists()? && !home.join("reliquary").try_exists()?,
            "Use a build with Reliquary to upgrade this installation"
        );
    }
    if new.try_exists()? {
        fs::remove_dir(new)?;
    } // empty only
    #[cfg(windows)]
    drop(locks);
    fs::rename(old, &pending)?;
    ensure!(!populated(old)?, "The previous app restarted during migration");
    if let Err(error) = fs::rename(&staged, new) {
        fs::rename(&pending, old).context("Source preserved in the pending upgrade directory")?;
        return Err(error.into());
    }
    verify_publish(&pending, old, new)?;
    fs::rename(pending, backup)?;
    Ok(())
}

fn plan_copy(
    source: &Path,
    locks: &mut Vec<File>,
    homes: &[PathBuf],
    relative: &Path,
    files: &mut Vec<PathBuf>,
) -> Result<()> {
    let profile = homes.iter().any(|home| home == relative);
    for entry in fs::read_dir(source)? {
        let entry = entry?;
        let path = entry.path();
        let name = entry.file_name();
        let item = relative.join(&name);
        let kind = entry.file_type()?;
        if kind.is_dir() {
            files.push(item.clone());
            plan_copy(&path, locks, homes, &item, files)?;
            continue;
        }
        let name = name.to_str().unwrap_or_default();
        if profile && matches!(name, "gateway.sock" | "gateway.sock.path") {
            continue;
        }
        ensure!(kind.is_file(), "Cannot migrate link or special file {}", path.display());
        // Locked files cannot be copied on Windows. These coordination files
        // carry no persistent data and get recreated by the next owner.
        if profile && matches!(name, "gateway-owner.lock" | "library.lock" | "mercury-handoff.lock")
            || relative.as_os_str().is_empty() && name == "profiles.lock"
            || relative == Path::new("profiles")
                && matches!(name, ".gateway-profile-renames.lock" | ".reliquary-legacy-renames.lock")
        {
            ensure!(entry.metadata()?.len() == 0, "Unexpected state in {}", path.display());
            continue;
        }
        if name == "session.lock" && relative.parent().is_some_and(|p| p.ends_with("sessions"))
            || matches!(name, ".runner.lock" | ".jobs.lock") && relative.ends_with("cron")
            || name == "service.lock"
                && (relative.ends_with("reliquary")
                    || relative.parent().is_some_and(|p| p.ends_with("reliquary_store")))
            || name == ".profiles.lock" && relative.ends_with("reliquary_store")
            || relative == Path::new("status-report-leases")
        {
            locks.push(lock(&path)?);
            ensure!(entry.metadata()?.len() == 0, "Unexpected state in {}", path.display());
            continue;
        }
        files.push(item);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn migration_only_drains_native_control_endpoints() -> Result<()> {
        use super::super::{read_line, send_line, transport};
        let dir = tempfile::tempdir()?;
        let old = dir.path().join("earlier");
        let new = dir.path().join("new");
        fs::create_dir(&old)?;
        fs::write(old.join("connection.json"), "{}")?;
        for implementation in ["stock", "mercury"] {
            let mut listener = transport::Listener::bind(&old)?;
            let owner = try_local_owner_lock(&old)?.unwrap();
            let id = profile_id(&old)?;
            let responder = async move {
                let mut stream = listener.accept().await.unwrap();
                let request = read_line(&mut stream, 4096).await.unwrap();
                assert_eq!(request["verb"], "resolve-profile");
                send_line(
                    &mut stream,
                    &serde_json::json!({"protocol":1,"id":request["id"],"ok":true,
                        "result":{"resolve_protocol":1,"attachable":true,"endpoint":{
                            "profile_id":id,"runtime_protocol":1,"ws_protocol":crate::PROTOCOL,
                            "ticket_protocol_prefix":crate::TICKET_PREFIX,"api_origin":"http://127.0.0.1:12345",
                            "instance_id":"running-owner","authority_epoch":1, "implementation":implementation
                        }}
                    }),
                )
                .await
                .unwrap();
                if implementation == "mercury" {
                    let mut stream = listener.accept().await.unwrap();
                    let request = read_line(&mut stream, 4096).await.unwrap();
                    assert_eq!(request["verb"], "rust.drain");
                    assert_eq!(request["params"]["profile_id"], id);
                    send_line(
                        &mut stream,
                        &serde_json::json!({"protocol":1,"id":request["id"],
                        "ok":true,"result":{"remaining_ms":0}}),
                    )
                    .await
                    .unwrap();
                }
                drop(owner);
                Ok(())
            };
            let result =
                tokio::time::timeout(Duration::from_secs(15), async { tokio::try_join!(migrate(&old, &new), responder) })
                    .await?;
            if implementation == "stock" {
                let error = result.unwrap_err();
                assert!(error.to_string().contains("stock gateway"), "{error:#}");
                assert!(!new.exists());
                assert!(old.join("connection.json").is_file());
            } else {
                result?;
                assert!(new.join("connection.json").is_file());
            }
        }
        Ok(())
    }

    #[tokio::test]
    async fn upgrade_retries_between_directory_moves_and_keeps_the_source() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let old = dir.path().join("earlier");
        let new = dir.path().join("new");
        let profile = old.join("profiles/work");
        fs::create_dir_all(&profile)?;
        fs::write(old.join("connection.json"), "{}")?;
        fs::write(profile.join("SOUL.md"), "work")?;
        fs::create_dir(profile.join("project"))?;
        fs::write(profile.join("project/gateway.sock"), "user file")?;
        let id = mercury_engine::profile_home::ensure_identity(&profile)?;
        drop(db::open(&profile)?);
        let previous = profile_id(&profile)?;
        mark_source(&old, &new)?;
        fs::rename(&old, pending(&old))?;
        migrate(&old, &new).await?;
        assert!(!old.exists());
        assert_eq!(fs::read_to_string(backup(&old).join("connection.json"))?, "{}");
        let moved = new.join("profiles/work");
        assert_eq!(fs::read_to_string(moved.join("SOUL.md"))?, "work");
        assert_eq!(fs::read_to_string(moved.join("project/gateway.sock"))?, "user file");
        assert_ne!(previous, profile_id(&moved)?);
        assert_eq!(mercury_engine::profile_home::identity(&moved)?, Some(id));
        assert!(db::open_current_read_only(&moved)?.is_some());
        assert!(try_local_owner_lock(&moved)?.is_some());
        fs::rename(backup(&old), pending(&old))?;
        let proof = fs::read(new.join(RECEIPT))?;
        fs::write(new.join(RECEIPT), "{}")?;
        assert!(migrate(&old, &new).await.is_err());
        assert!(pending(&old).is_dir());
        fs::write(new.join(RECEIPT), proof)?;
        migrate(&old, &new).await?;
        assert!(backup(&old).is_dir());
        Ok(())
    }

    #[tokio::test]
    async fn conflicts_busy_profiles_and_invalid_databases_do_not_publish() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let old = dir.path().join("earlier");
        let new = dir.path().join("new");
        let profile = old.join("profiles/work");
        fs::create_dir_all(&profile)?;
        fs::create_dir(&new)?;
        fs::write(new.join("keep"), "new")?;
        assert!(migrate(&old, &new).await.is_err());
        assert_eq!(fs::read_to_string(new.join("keep"))?, "new");
        fs::remove_file(new.join("keep"))?;
        let owner = try_local_owner_lock(&profile)?.unwrap();
        assert!(migrate(&old, &new).await.is_err());
        drop(owner);
        fs::write(old.join("library.json"), "{")?;
        assert!(migrate(&old, &new).await.is_err());
        fs::remove_file(old.join("library.json"))?;
        fs::write(old.join(db::FILE), "broken")?;
        assert!(migrate(&old, &new).await.is_err());
        assert_eq!(fs::read_to_string(old.join(db::FILE))?, "broken");
        assert!(!populated(&new)?);
        assert!(!pending(&old).exists());
        Ok(())
    }
}
