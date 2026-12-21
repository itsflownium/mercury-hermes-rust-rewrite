//! Profiles (app/profiles): each one is its own Mercury — own keys, memory,
//! sessions and settings — living at `<root>/profiles/<name>`. The default
//! profile is the library root itself. Bots are profiles too (Bot Mode), so
//! they are listed, but renamed and deleted from the Bots page.
use crate::Library;
use anyhow::{Context, Result, bail, ensure};
use mercury_engine::profile_home::{
    DELETE_RECORD_PREFIX, is_named_home, lock_named_registries, lock_registry,
};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    process::Command,
};

mod archive;
mod backup_archive;
mod backup_identity;
pub(crate) use backup_identity::open_backup_directory;
#[cfg(test)]
mod delete_tests;
#[cfg(test)]
mod pending_tests;
#[cfg(test)]
mod projection_tests;

#[derive(Clone, Debug, PartialEq)]
pub struct Profile {
    pub name: String,
    pub path: PathBuf,
    pub is_default: bool,
    pub is_bot: bool,
    pub delete_incomplete: bool,
    pub model: String,
    pub skill_count: usize,
    pub sessions: usize,
}

pub fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
        && name != "default"
}

pub fn name_for_home(home: &Path) -> &str {
    home.parent()
        .filter(|parent| parent.file_name().is_some_and(|name| name == "profiles"))
        .and_then(|_| home.file_name()?.to_str())
        .unwrap_or("default")
}

/// The registry root owning a named profile folder (`<root>/profiles/<name>`), when this folder is one.
pub(crate) fn named_registry(home: &Path) -> Option<PathBuf> {
    let parent = home.parent()?;
    if !parent.file_name().is_some_and(|name| name == "profiles") {
        return None;
    }
    parent.parent().map(Path::to_owned)
}

fn is_migration_store(name: &std::ffi::OsStr) -> bool {
    name.eq_ignore_ascii_case("backend_migration")
        || name.eq_ignore_ascii_case("backend_migration.json")
}

const LIVE_DATABASE_FILES: [&str; 5] = [
    mercury_engine::db::FILE,
    "mercury.db-wal",
    "mercury.db-shm",
    "mercury.db-journal",
    "mercury.db.setup",
];

fn omit_profile_archive_member(member: &Path) -> bool {
    // Managed enrollment is installation-local, as is the top-level migration store.
    member == Path::new("plugin-data/reliquary-storage.json")
        || (member.parent() == Some(Path::new(""))
            && member.file_name().is_some_and(|leaf| {
                // Leave out exact installed names even if an optional companion appeared
                // after capturing the protected identities. Do not fold user filenames.
                is_migration_store(leaf) || LIVE_DATABASE_FILES.iter().any(|name| leaf == *name)
            }))
}

fn map_profile_create_error(error: std::io::Error) -> anyhow::Error {
    if error.kind() == std::io::ErrorKind::AlreadyExists {
        anyhow::anyhow!("A profile with that name already exists")
    } else {
        error.into()
    }
}

fn describe(name: &str, path: &Path, is_default: bool, is_bot: bool) -> Profile {
    let prefs: serde_json::Value = fs::read(path.join("desktop-preferences.json"))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default();
    let skill_count = mercury_engine::skill_catalog::status(path)
        .map(|s| s.installed.difference(&s.disabled).count())
        .unwrap_or(0);
    let sessions = crate::session_count(path);
    // A deletion that did not finish is shown as the profile it still is on disk, marked: its
    // remaining files are here, and treating it as a normal profile would start it back up.
    let delete_incomplete = !is_default
        && named_registry(path).is_some_and(|registry| delete_incomplete_in(&registry, name));
    Profile {
        name: name.into(),
        path: path.into(),
        is_default,
        is_bot,
        delete_incomplete,
        model: prefs["model"].as_str().unwrap_or_default().into(),
        skill_count,
        sessions,
    }
}

/// A profile's chat database inside its archive.
const EXPORTED_DATABASE: &str = "mercury-export.db";
/// `_APPLICATION_ID` and `_SCHEMA_VERSION` of the projection in python-host's compat.py.
const PROJECTION_APPLICATION_ID: i64 = 0x4852_5048;
const PROJECTION_VERSION: i64 = 1;
/// A rename records where the profile is going in the registry root before the folder moves and
/// removes the record once the projection is bound. The record is what identifies a moved
/// profile after another profile takes its old name.
const RENAME_RECORD: &str = "profile-rename.json";

/// Locate the registry of a canonical profile home without opening either directory.
pub fn registry_root(home: &Path) -> Result<&Path> {
    if name_for_home(home) == "default" {
        return Ok(home);
    }
    home.parent()
        .and_then(Path::parent)
        .context("A profile folder has no registry")
}

impl mercury_engine::profile_home::ProfileTarget for Library {
    fn lock_for_write(&self) -> Result<mercury_engine::profile_home::ProfileWrite<'_>> {
        if is_named_home(registry_root(self.root())?) {
            return mercury_engine::profile_home::ProfileWrite::named(self.root(), self.identity());
        }
        let registry = lock_registry(registry_root(self.root())?)?;
        Self::refuse_incomplete_deletion(self.root())?;
        mercury_engine::profile_home::ProfileWrite::locked(self.root(), self.identity(), registry)
    }
}

impl Library {
    /// The library that holds every profile. A named profile's home is `<root>/profiles/<name>`;
    /// its own folder holds no other profiles, so listing or creating them there would make a
    /// nested registry.
    pub fn registry(&self) -> Result<Library> {
        let root = registry_root(self.root())?;
        if root == self.root() {
            return Ok(self.clone());
        }
        Library::open(root)
    }
    fn profiles_dir(&self) -> PathBuf {
        self.root().join("profiles")
    }
    /// A named library owns its children but is itself subject to rename or replacement.
    fn lock_soul(&self, name: &str) -> Result<Vec<fs::File>> {
        if name == "default" && is_named_home(self.root()) {
            return lock_named_registries(self.root(), self.identity());
        }
        self.lock_profiles()
    }
    pub(crate) fn lock_profiles(&self) -> Result<Vec<fs::File>> {
        let mut locks = lock_named_registries(self.root(), self.identity())?;
        locks.push(lock_registry(self.root())?);
        Ok(locks)
    }
    pub(crate) fn ensure_profiles_dir(&self) -> Result<PathBuf> {
        let path = self.profiles_dir();
        fs::create_dir_all(&path)?;
        ensure!(
            fs::symlink_metadata(&path)?.file_type().is_dir(),
            "Profiles must be stored in a regular directory"
        );
        Ok(path)
    }
    pub fn profiles(&self) -> Result<Vec<Profile>> {
        let bots: Vec<String> = self
            .bots()
            .unwrap_or_default()
            .into_iter()
            .map(|b| b.name)
            .collect();
        let mut out = vec![describe("default", self.root(), true, false)];
        let mut named: Vec<String> = vec![];
        if let Ok(entries) = fs::read_dir(self.profiles_dir()) {
            named.extend(
                entries
                    .flatten()
                    .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
                    .filter_map(|e| e.file_name().into_string().ok())
                    .filter(|n| valid_name(n)),
            );
        }
        // A deletion whose removal landed but whose record never finished leaves no directory to
        // list. Its incomplete record still names the unfinished deletion, so the profile is listed
        // (marked delete incomplete) until the operator finishes it: without this entry no surface
        // offers the finish, and the name reads as simply gone while create still refuses it.
        if let Ok(entries) = fs::read_dir(self.root()) {
            for entry in entries.flatten() {
                let file = entry.file_name();
                let Some(name) = file
                    .to_str()
                    .and_then(|text| text.strip_prefix(DELETE_RECORD_PREFIX))
                    .filter(|name| {
                        valid_name(name) && !named.iter().any(|existing| existing.as_str() == *name)
                    })
                else {
                    continue;
                };
                if delete_incomplete_in(self.root(), name) {
                    named.push(name.to_owned());
                }
            }
        }
        named.sort();
        for name in named {
            let is_bot = bots.contains(&name);
            out.push(describe(
                &name,
                &self.profiles_dir().join(&name),
                false,
                is_bot,
            ));
        }
        Ok(out)
    }

    /// Describe the profile that owns this library without opening its registry.
    pub fn current_profile(&self) -> Profile {
        let name = name_for_home(self.root());
        describe(name, self.root(), name == "default", false)
    }

    pub fn profile_path(&self, name: &str) -> Result<PathBuf> {
        if name == "default" {
            return Ok(self.root().to_owned());
        }
        ensure!(
            valid_name(name),
            "Lowercase letters, digits, hyphens and underscores. Must start with a letter or digit."
        );
        Ok(self.profiles_dir().join(name))
    }
    pub fn create_profile(&self, name: &str) -> Result<Profile> {
        self.create_profile_with_soul(name, None)
    }
    pub fn create_profile_with_soul(&self, name: &str, soul: Option<&str>) -> Result<Profile> {
        let _lock = self.lock_profiles()?;
        // A rename stopped before it bound its projection is finished before its old name is handed
        // to a new profile, or nothing would identify the profile that moved away.
        self.finish_pending_rename(|record| record.from == name)?;
        let path = self.profile_path(name)?;
        match read_delete_state(self.root(), name) {
            // A deletion that did not finish keeps its remaining files: the name is not handed to a
            // new profile over them. Finish the deletion first; creating the name is then deliberate.
            Some(DeleteState::Incomplete) => bail!(
                "Deleting {name} did not finish and its remaining files are preserved; finish the deletion (delete {name} again) before creating a profile with this name"
            ),
            Some(DeleteState::Finished) => {
                clear_delete_record(self.root(), name)?;
                // Only an empty shell a stale writer remade can be proved to hold none of the deleted
                // profile's data, so only that is removed here. A directory with anything in it is not
                // removed: it may be a replacement profile that claimed the freed name while this
                // record lingered, and deleting it would destroy that profile. Refuse instead.
                if path.is_dir() {
                    ensure!(
                        fs::read_dir(&path)?.next().is_none(),
                        "A profile with that name already exists"
                    );
                    fs::remove_dir(&path)?;
                } else if path.exists() {
                    bail!("A profile with that name already exists");
                }
            }
            None => {}
        }
        ensure!(
            !self.bots()?.iter().any(|bot| bot.name == name),
            "A bot with that name already exists"
        );
        ensure!(name != "default", "A profile with that name already exists");
        self.ensure_profiles_dir()?;
        fs::create_dir(&path).map_err(map_profile_create_error)?;
        // A profile created under a name a deleted one used is a new profile: its id is what tells a
        // stale editor's save apart from this one's.
        let initialized = mercury_engine::profile_home::write_identity(&path)
            .and_then(|_| soul.map_or(Ok(()), |text| write_soul(&path, text)));
        if let Err(error) = initialized {
            let _ = fs::remove_file(path.join(mercury_engine::profile_home::IDENTITY_FILE));
            let _ = fs::remove_dir(&path);
            return Err(error);
        }
        Ok(describe(name, &path, false, false))
    }
    pub fn rename_profile(&self, from: &str, to: &str) -> Result<()> {
        let _lock = self.lock_profiles()?;
        self.finish_pending_rename(|_| true)?;
        ensure!(from != "default", "The default profile can't be renamed");
        ensure!(
            !self.bots()?.iter().any(|b| b.name == from),
            "Rename bots from the Bots page"
        );
        let (a, b) = (self.profile_path(from)?, self.profile_path(to)?);
        ensure!(a.is_dir(), "No such profile");
        ensure!(!b.exists(), "A profile with that name already exists");
        // A profile whose deletion did not finish is not renamed into a fresh start, and a name
        // recorded incomplete is not handed to a rename either: neither move may launder the
        // preserved leftovers into a normal profile, and a refused rename leaves the record as it is.
        ensure!(
            !delete_incomplete_in(self.root(), from),
            "Deleting {from} did not finish; finish the deletion before renaming it"
        );
        ensure!(
            !delete_incomplete_in(self.root(), to),
            "Deleting {to} did not finish; finish that deletion before reusing its name"
        );
        // A finished deletion's record does not survive either name being published over: the profile
        // moving here, or away from a name a finished delete left behind, owns its name now, and a
        // lingering finished record would let a later create read that profile as the old shell.
        for published in [from, to] {
            if read_delete_state(self.root(), published) == Some(DeleteState::Finished) {
                clear_delete_record(self.root(), published)?;
            }
        }
        // The record goes down before the move and the binding finishes after it: everything before
        // the move is undone, everything after it is finished.
        let projection = self.record_rename(from, to)?;
        if let Err(error) = fs::rename(&a, &b) {
            // The move never happened, so the record has nothing to finish.
            if projection {
                let _ = clear_rename_record(self.root());
            }
            return Err(error.into());
        }
        self.bind_rename(to, projection)
    }

    /// Read the projection and record where the profile is going, before its folder moves. The move
    /// stays the commit point; the record is what lets a later open identify the moved profile even
    /// when its old name has been given to a new one in the meantime. Returns whether the projection
    /// has to be bound after the move.
    fn record_rename(&self, from: &str, to: &str) -> Result<bool> {
        // The projection is read, never written, here: one this app cannot bind refuses the rename
        // while the profile is still where it is.
        let projection = projection_owner(&self.profile_path(from)?)?.is_some();
        if projection {
            write_rename_record(self.root(), from, to)?;
        }
        Ok(projection)
    }

    /// Bind the moved profile's projection to the folder that exists, then drop the record.
    fn bind_rename(&self, to: &str, projection: bool) -> Result<()> {
        if !projection {
            return Ok(());
        }
        bind_projection(&self.profile_path(to)?).context("Profile renamed, but its memory session projection could not be bound; reopening the profile finishes it")?;
        let _ = clear_rename_record(self.root());
        Ok(())
    }

    /// Finish a rename this registry recorded and then stopped, and bind a projection left naming a
    /// folder this store no longer has. A rename binds the projection after it moves the folder, so
    /// a process that stops in between leaves the old name behind and the memory host then refuses
    /// the profile. The record names the destination, so the old name being reused cannot hide it.
    /// What the record does not explain is repaired only where the repair is narrow: this app's
    /// projection, a name inside this profile store, and nothing at the recorded name, so a profile
    /// copied from another installation stays as it is for the host to refuse. Repeating either
    /// step does nothing.
    ///
    /// `held` is the registry lock when the caller already holds it: an export opens the profile it
    /// is archiving, and must not wait for a lock it owns. Otherwise the recovery takes the lock and
    /// keeps it across the read, the binding and the cleanup, because a record read without it can be
    /// out of date by the time it is cleared: a locked mutation finishes that repair and records a
    /// newer rename, and removing the record "the one that was read" would delete the newer one.
    pub(crate) fn recover_projection_binding(&self, held: Option<&fs::File>) -> Result<()> {
        if name_for_home(self.root()) == "default" {
            return Ok(());
        }
        let Some(registry) = self.root().parent().and_then(Path::parent) else {
            return Ok(());
        };
        // An open usually has nothing to repair, and taking the registry lock on every profile open
        // would serialize opens behind a running export. This look is read-only; the decision below
        // is made again under the lock, against the record the registry holds then.
        if !self.repair_pending(registry) {
            return Ok(());
        }
        let _lock = match held {
            Some(_) => None,
            None => Some(lock_registry(registry)?),
        };
        // The record sits in the registry root, one level above `profiles/`.
        finish_recorded_rename(registry, |record| record.to == name_for_home(self.root()))?;
        self.repair_stale_projection()
    }

    /// Whether opening this profile has anything to decide at all: a rename record this store holds,
    /// or a projection that names a folder other than this one.
    pub(crate) fn repair_pending(&self, registry: &Path) -> bool {
        if fs::symlink_metadata(rename_record_path(registry)).is_ok() {
            return true;
        }
        // A file this app cannot read names no folder it may bind, so it is not a reason to take the
        // lock: the pass under it reports the file, and the open goes on either way.
        projection_owner(self.root()).is_ok_and(|owner| {
            owner.is_some_and(|owner| ordinary(Path::new(&owner)) != ordinary(self.root()))
        })
    }

    /// The repair that needs no record: this app's projection, a name inside this profile store, and
    /// nothing at the name it still records.
    fn repair_stale_projection(&self) -> Result<()> {
        let Some(owner) = projection_owner(self.root())? else {
            return Ok(());
        };
        let (owner, home) = (ordinary(Path::new(&owner)), ordinary(self.root()));
        if owner == home {
            return Ok(());
        }
        let Some(parent) = home.parent() else {
            return Ok(());
        };
        let recorded = owner
            .parent()
            .and_then(|parent| fs::canonicalize(parent).ok())
            .map(|parent| ordinary(&parent));
        if recorded.as_deref() != Some(parent) {
            return Ok(());
        }
        if owner.exists() {
            return Ok(());
        }
        bind_projection(self.root())
    }

    /// Finish a rename recorded in this library's registry, when `allowed` accepts it. A profile's own
    /// library records nothing, so only the registry acts.
    fn finish_pending_rename(&self, allowed: impl Fn(&RenameRecord) -> bool) -> Result<()> {
        if name_for_home(self.root()) != "default" {
            return Ok(());
        }
        finish_recorded_rename(self.root(), allowed)
    }
    pub fn profile_path_for_deletion(&self, name: &str) -> Result<PathBuf> {
        ensure!(name != "default", "The default profile can't be deleted");
        ensure!(
            !self.bots()?.iter().any(|b| b.name == name),
            "Delete bots from the Bots page"
        );
        let path = self.profile_path(name)?;
        ensure!(path.is_dir(), "No such profile");
        ensure!(
            fs::canonicalize(&path)? == path,
            "The profile directory must be inside the local profile store"
        );
        Ok(path)
    }

    pub fn delete_profile(&self, name: &str) -> Result<()> {
        self.delete_profile_with_cleanup(name, |_| Ok(()))
    }

    /// Whether `name` has a recorded deletion that did not finish. A registry library answers from
    /// its own root; a named profile's library answers from the registry that owns it.
    pub fn profile_delete_incomplete(&self, name: &str) -> bool {
        if name_for_home(self.root()) == "default" {
            return delete_incomplete_in(self.root(), name);
        }
        match named_registry(self.root()) {
            Some(registry) => delete_incomplete_in(&registry, name),
            None => delete_incomplete_in(self.root(), name),
        }
    }

    /// Run host cleanup while profile directory mutations are fenced.
    pub fn delete_profile_with_cleanup(
        &self,
        name: &str,
        cleanup: impl FnOnce(&Path) -> Result<()>,
    ) -> Result<()> {
        let _lock = self.lock_profiles()?;
        let profile = match self.profile_path_for_deletion(name) {
            Ok(profile) => profile,
            Err(error) => {
                // No folder remains to remove. Only a recorded deletion may finish here, by clearing
                // its record under the same lock: the removal already landed, or the record outlived
                // it. A missing profile with no record keeps the refusal it had.
                let absent = self.profile_path(name).is_ok_and(|path| !path.exists());
                if !absent || read_delete_state(self.root(), name).is_none() {
                    return Err(error);
                }
                clear_delete_record(self.root(), name)?;
                return Ok(());
            }
        };
        // The incomplete record goes down before any destructive step, so a cleanup or removal that
        // refuses — or a process that stops — leaves a profile the registry can name as unfinished
        // instead of a partial folder that opens as if nothing happened. Deleting the name again is
        // the finish operation: it re-runs this same path under this same lock.
        write_delete_state(self.root(), name, DeleteState::Incomplete)?;
        cleanup(&profile).with_context(|| format!("Deleting {name} did not finish; its remaining files are preserved. Delete {name} again to finish the deletion"))?;
        mercury_engine::plugins::remove_dir(&profile).with_context(|| format!("Deleting {name} did not finish; its remaining files are preserved. Delete {name} again to finish the deletion"))?;
        // The record is rewritten as finished before it is cleared, under the lock this whole delete
        // holds, so a stop in between leaves a finished record behind — which creating the name
        // clears — instead of an incomplete one over files that are already gone. A rewrite that
        // fails leaves the record unreadable-as-finished, so the name stays refused until the
        // deletion is finished by deleting it again.
        write_delete_state(self.root(), name, DeleteState::Finished)
            .with_context(|| format!("Profile {name} was removed, but its deletion could not be recorded as finished. If {name} later shows as delete incomplete, finish it by deleting {name} again"))?;
        clear_delete_record(self.root(), name)
            .with_context(|| format!("Deleting {name} finished, but its record could not be removed. Delete {name} again to clear it"))?;
        Ok(())
    }
    /// Read the editor's contents and identity together under the same lock as profile mutations.
    pub fn profile_soul_snapshot(&self, name: &str) -> Result<(String, Option<String>)> {
        let _lock = self.lock_soul(name)?;
        let path = self.profile_path(name)?;
        Library::refuse_incomplete_deletion(&path)?;
        let identity = named_home_identity(&path)?;
        let file = path.join("SOUL.md");
        let soul = match fs::read_to_string(&file) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(error) => {
                return Err(error).with_context(|| format!("Could not read {}", file.display()));
            }
        };
        Ok((soul, identity))
    }
    pub fn profile_soul(&self, name: &str) -> Result<String> {
        self.profile_soul_snapshot(name).map(|(text, _)| text)
    }
    /// Save a profile's SOUL.md. `expected` is the id the editor read when it opened the profile, or
    /// `None` for a caller that read nothing; either way a home that no longer exists is refused,
    /// and the whole decision runs under the profile mutation lock so a delete cannot land between
    /// the check and the write.
    pub fn set_profile_soul(&self, name: &str, text: &str, expected: Option<&str>) -> Result<()> {
        let path = self.profile_path(name)?;
        let _lock = self.lock_soul(name)?;
        Library::refuse_incomplete_deletion(&path)?;
        mercury_engine::profile_home::ensure_live(&path, expected)?;
        write_soul(&path, text)
    }
    /// Run a local edit on the profile this handle opened. Do not make network
    /// requests or call another registry operation while this guard is held.
    pub fn with_profile_write<T>(&self, edit: impl FnOnce(&Path) -> Result<T>) -> Result<T> {
        use mercury_engine::profile_home::ProfileTarget;
        let _write = self.lock_for_write()?;
        edit(self.root())
    }
    /// Save plugin settings in this library's profile.
    pub fn set_plugin_config(
        &self,
        name: &str,
        values: &serde_json::Map<String, serde_json::Value>,
    ) -> Result<()> {
        self.with_profile_write(|root| {
            mercury_engine::plugins::set_config(root, name, values, self.identity())
        })
    }
    /// Merge a gateway settings patch into the profile that received the request.
    pub fn merge_plugin_config(
        &self,
        name: &str,
        values: &serde_json::Map<String, serde_json::Value>,
    ) -> Result<()> {
        self.with_profile_write(|root| {
            mercury_engine::plugins::merge_config(root, name, values, self.identity())
        })
    }
    /// Save a validated desktop form for the profile this library opened.
    pub fn save_plugin_config_form(
        &self,
        name: &str,
        inputs: &std::collections::BTreeMap<String, String>,
        cleared_secrets: &std::collections::BTreeSet<String>,
    ) -> Result<()> {
        self.with_profile_write(|root| {
            mercury_engine::plugins::save_config_form(
                root,
                name,
                inputs,
                cleared_secrets,
                self.identity(),
            )
        })
    }
    /// A `.tar.gz` of one named profile (its sessions, memory, settings, keys).
    pub fn export_profile(&self, name: &str, dest: &Path) -> Result<()> {
        ensure!(
            name != "default",
            "Back up the default profile from Settings › Backup"
        );
        // Exports share one database copy inside the profile: another export could remove it while
        // this one archives it, leaving an archive with no chats that still reports success.
        let locks = self.lock_profiles()?;
        let profile = self.profile_path(name)?;
        ensure!(profile.is_dir(), "No such profile");
        // The database and its companions may change while tar reads them, so a copy goes instead.
        let copy = profile.join(EXPORTED_DATABASE);
        // The profile's catalog stays locked from the snapshot until tar has read every chat
        // folder: a chat deleted in between would leave a catalog entry with no folder, which the
        // restored profile refuses to open.
        let archive = Library::open_holding(&profile, locks.last())?.holding_catalog(|| {
            let _copy = archive::snapshot(&profile, &copy)?;
            backup_archive::write(
                &profile,
                name,
                dest,
                &LIVE_DATABASE_FILES,
                omit_profile_archive_member,
            )
        })?;
        archive
            .persist(dest)
            .context("Could not write the profile archive")?;
        Ok(())
    }
    /// Import an archive made by `export_profile`; returns the profile's name.
    pub fn import_profile(&self, archive: &Path) -> Result<String> {
        let _lock = self.lock_profiles()?;
        self.finish_pending_rename(|_| true)?;
        // Everything that can fail runs in staging; the move publishes a profile already bound to the
        // folder it will occupy.
        let (staging, name) = self.stage_import(archive)?;
        fs::rename(staging.path().join(&name), self.profiles_dir().join(&name))
            .context("Could not add the imported profile")?;
        Ok(name)
    }

    /// Unpack an archive beside the profiles, validate it and bind its projection to the name it will
    /// be published under. The caller publishes it with one move; dropping the staging directory
    /// instead leaves no profile behind.
    fn stage_import(&self, archive: &Path) -> Result<(tempfile::TempDir, String)> {
        let listing = Command::new("tar")
            .arg("-tzf")
            .arg(archive)
            .output()
            .context("tar is not available")?;
        ensure!(
            listing.status.success(),
            "That file is not a profile archive"
        );
        let entries = String::from_utf8_lossy(&listing.stdout).into_owned();
        let mut tops = entries
            .lines()
            .filter_map(|l| l.trim_start_matches("./").split('/').next())
            .filter(|t| !t.is_empty())
            .collect::<Vec<_>>();
        tops.sort();
        tops.dedup();
        let [name] = tops.as_slice() else {
            bail!("A profile archive holds exactly one profile folder")
        };
        ensure!(valid_name(name), "The archive's profile name is not valid");
        ensure!(
            !entries
                .lines()
                .any(|l| l.starts_with('/') || l.split('/').any(|p| p == "..")),
            "The archive has unsafe paths"
        );
        // Hard links are checked from the listing, which every platform's tar can report: Windows
        // offers no stable link count to check after unpacking.
        let verbose = Command::new("tar")
            .arg("-tvzf")
            .arg(archive)
            .output()
            .context("tar is not available")?;
        ensure!(
            verbose.status.success(),
            "That file is not a profile archive"
        );
        // A hard link inside the profile (a package cache, say) is safe once unpacked as a copy of
        // its own; one naming anything outside the profile folder is refused.
        // Only a hard-link entry (its mode starts with `h`) names a target. Its own name may also
        // contain " link to ", so every reading of the line must keep the target inside.
        let inside = |target: &str| {
            target
                .trim_start_matches("./")
                .strip_prefix(&format!("{name}/"))
                .is_some_and(|rest| !rest.split('/').any(|part| part == ".."))
        };
        let listing = String::from_utf8_lossy(&verbose.stdout);
        ensure!(
            listing
                .lines()
                .filter(|line| line.starts_with('h'))
                .all(|line| line
                    .match_indices(" link to ")
                    .all(|(at, separator)| inside(line[at + separator.len()..].trim()))),
            "The archive holds a hard link to a file outside its profile"
        );
        ensure!(
            read_delete_state(self.root(), name) != Some(DeleteState::Incomplete),
            "Deleting {name} did not finish and its remaining files are preserved; finish that deletion before importing under this name"
        );
        ensure!(
            !self.profiles_dir().join(name).exists(),
            "A profile named {name} already exists"
        );
        ensure!(
            !self.bots()?.iter().any(|bot| bot.name == *name),
            "A bot with that name already exists"
        );
        // Publishing under this name retires a finished deletion's record with it (as rename does):
        // the imported profile owns the name now, and the record must not outlive it into a later create.
        if read_delete_state(self.root(), name) == Some(DeleteState::Finished) {
            clear_delete_record(self.root(), name)?;
        }
        self.ensure_profiles_dir()?;
        // Unpacked beside the profiles first: a link in the archive would let the profile read,
        // chmod or overwrite a file outside it, so nothing appears until the whole tree passes.
        // The staging name is not a valid profile name, so the profile list never shows it.
        let staging = tempfile::Builder::new()
            .prefix(".import-")
            .tempdir_in(self.profiles_dir())?;
        // The managed store is installation-local. An archive restores the profile, which enrolls anew.
        let status = Command::new("tar")
            .arg(format!(
                "--exclude={name}/plugin-data/reliquary-storage.json"
            ))
            .arg("-xzf")
            .arg(archive)
            .arg("-C")
            .arg(staging.path())
            .status()?;
        ensure!(status.success(), "Could not unpack the profile archive");
        let unpacked = staging.path().join(name);
        ensure!(
            fs::symlink_metadata(&unpacked)?.is_dir(),
            "A profile archive holds one profile folder, not a file"
        );
        // An export keeps workspace links such as npm's executable links. Followed, one could reach
        // outside the profile, so they are left out; npm recreates them.
        drop_links(&unpacked)?;
        for entry in fs::read_dir(&unpacked)? {
            let entry = entry?;
            if is_migration_store(&entry.file_name()) {
                if entry.file_type()?.is_dir() {
                    fs::remove_dir_all(entry.path())?;
                } else {
                    fs::remove_file(entry.path())?;
                }
            }
        }
        separate_hard_links(&unpacked)?;
        ensure!(
            only_folders_and_files(&unpacked)?,
            "The archive holds links, which a profile archive never does"
        );
        // Invalidate old writers for this profile and every nested home.
        mercury_engine::profile_home::write_identity(&unpacked)?;
        archive::renew_nested_identities(&unpacked)?;
        // The profile is finished in staging, so a failure leaves no half-imported profile blocking
        // a retry under the same name.
        let copy = unpacked.join(EXPORTED_DATABASE);
        if copy.try_exists()? {
            ensure!(copy.is_file(), "Invalid profile database snapshot");
            // A live database or its journal could overwrite the exported chats on first open.
            for file in LIVE_DATABASE_FILES
                .iter()
                .filter(|file| !file.ends_with(".setup"))
            {
                ensure!(
                    !unpacked.join(file).try_exists()?,
                    "Profile archive mixes a database snapshot and live database files"
                );
            }
            let database = unpacked.join(mercury_engine::db::FILE);
            fs::rename(copy, &database)?;
            // An archive from an earlier version stored the copy readable by everyone.
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(&database, fs::Permissions::from_mode(0o600))?;
            }
        }
        archive::restore_workspaces(&unpacked, &self.profiles_dir().join(name))?;
        // The staged copy is bound to the folder it will occupy before that folder is published, so a
        // stop after the move can no longer leave the import naming the registry it came from.
        self.bind_staged_import(&unpacked, name)?;
        Ok((staging, name.to_string()))
    }

    /// Bind an imported profile while it is still in staging: the destination does not exist yet, so
    /// its folder is resolved through this store's profiles directory.
    fn bind_staged_import(&self, unpacked: &Path, name: &str) -> Result<()> {
        if projection_owner(unpacked)?.is_none() {
            return Ok(());
        }
        let home = fs::canonicalize(self.profiles_dir())?.join(name);
        bind_projection_at(unpacked, &home)
            .context("Could not bind the imported profile's memory session projection")
    }
}

/// The Python memory host's session projection (`state.db`) records the profile folder it belongs
/// to and refuses to open anywhere else. Reading it never changes it, so a move can validate the
/// projection first and bind it afterwards. `None` means no file, or one this app did not make:
/// both are left where they are for the host to refuse.
fn projection_owner(profile: &Path) -> Result<Option<String>> {
    let path = profile.join("state.db");
    if !fs::symlink_metadata(&path).is_ok_and(|meta| meta.file_type().is_file()) {
        return Ok(None);
    }
    // A damaged file is not a projection this app can bind; the host refuses it either way.
    let Ok(db) =
        rusqlite::Connection::open_with_flags(&path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
    else {
        return Ok(None);
    };
    let owned = db
        .query_row("PRAGMA application_id", [], |row| row.get::<_, i64>(0))
        .is_ok_and(|id| id == PROJECTION_APPLICATION_ID)
        && db
            .query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0))
            .is_ok_and(|version| version == PROJECTION_VERSION);
    if !owned {
        return Ok(None);
    }
    let owners: Vec<String> = db
        .prepare("SELECT home FROM projection_owner")
        .and_then(|mut rows| rows.query_map([], |row| row.get(0))?.collect())
        .unwrap_or_default();
    // One row is the host's own invariant; binding a projection that names no single folder would
    // leave it silent about where the profile now lives.
    let [owner] = owners.as_slice() else {
        bail!("The memory session projection does not name exactly one profile")
    };
    Ok(Some(owner.clone()))
}

/// Validate the source binding before publishing a staged application root.
pub fn relocate_projection(staged: &Path, old: &Path, new: &Path) -> Result<()> {
    if let Some(owner) = projection_owner(staged)? {
        ensure!(
            Path::new(&owner) == ordinary(old),
            "Memory projection belongs to another profile"
        );
        bind_projection_at(staged, new)?;
    }
    Ok(())
}

/// Point an app-owned projection at the folder it occupies now.
fn bind_projection(profile: &Path) -> Result<()> {
    bind_projection_at(profile, &fs::canonicalize(profile)?)
}

/// Point an app-owned projection at `home`. A staged import is bound before it is published, so the
/// folder it names does not exist yet and the caller resolves it.
fn bind_projection_at(profile: &Path, home: &Path) -> Result<()> {
    let home = ordinary(home);
    let db = rusqlite::Connection::open(profile.join("state.db"))
        .context("Could not update the memory session projection")?;
    db.execute(
        "UPDATE projection_owner SET home = ?1",
        [home.to_string_lossy()],
    )
    .context("Could not update the memory session projection")?;
    Ok(())
}

/// A rename's destination, recorded before the folder moves so an interrupted one can still be
/// finished after its old name is reused.
#[derive(serde::Serialize, serde::Deserialize)]
struct RenameRecord {
    from: String,
    to: String,
}

fn write_soul(home: &Path, text: &str) -> Result<()> {
    let file = tempfile::NamedTempFile::new_in(home)?;
    fs::write(file.path(), text)?;
    file.persist(home.join("SOUL.md"))?;
    Ok(())
}

/// Hold the registry through named-home initialization and recovery. Export already owns it.
pub(crate) fn lock_named_open(home: &Path, held: Option<&fs::File>) -> Result<Vec<fs::File>> {
    if !is_named_home(home) {
        return Ok(Vec::new());
    }
    let registry = registry_root(home)?;
    if held.is_none() && is_named_home(registry) {
        return lock_named_registries(home, None);
    }
    let managed = registry.join("profiles.lock").is_file();
    let mut locks = Vec::new();
    if held.is_none() {
        fs::create_dir_all(registry)?;
        locks.push(lock_registry(registry)?);
    }
    Library::refuse_incomplete_deletion(home)?;
    // Only a standalone first run may create a missing home here.
    ensure!(
        home.is_dir() || (!managed && held.is_none() && !registry.join("profiles").exists()),
        "Profile '{}' no longer exists; create it again or open another profile",
        name_for_home(home)
    );
    Ok(locks)
}

/// The id a profile's home records, minting the first one for a profile that predates identity
/// records. The default profile records none: its home is the registry root, which nothing retires.
pub(crate) fn named_home_identity(home: &Path) -> Result<Option<String>> {
    if !is_named_home(home) {
        return Ok(None);
    }
    mercury_engine::profile_home::ensure_identity(home).map(Some)
}

fn rename_record_path(registry: &Path) -> PathBuf {
    registry.join(RENAME_RECORD)
}

fn write_rename_record(registry: &Path, from: &str, to: &str) -> Result<()> {
    // The record only has to be complete before the move. A torn write reads as no record, and at
    // that point the folder has not moved, so there is nothing to finish.
    let body = serde_json::to_vec(&RenameRecord {
        from: from.into(),
        to: to.into(),
    })?;
    fs::write(rename_record_path(registry), body).context("Could not record the profile rename")?;
    Ok(())
}

/// Remove the record this pass read and judged, and only that one. A newer mutation replaces the
/// file with a record of its own, so clearing whatever sits at the path would lose the newer rename's
/// recovery; the registry lock keeps a replacement from landing between the read and the removal, and
/// the comparison keeps a caller that holds no lock from removing a record it never judged.
fn clear_judged_rename_record(registry: &Path, record: &RenameRecord) -> Result<()> {
    let Ok(body) = fs::read(rename_record_path(registry)) else {
        return Ok(());
    };
    match serde_json::from_slice::<RenameRecord>(&body) {
        Ok(current) if current.from == record.from && current.to == record.to => {
            clear_rename_record(registry)
        }
        _ => Ok(()),
    }
}

fn clear_rename_record(registry: &Path) -> Result<()> {
    match fs::remove_file(rename_record_path(registry)) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error.into()),
        _ => Ok(()),
    }
}

/// A recorded profile deletion: still under way (or interrupted), or one whose removal finished.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DeleteState {
    Incomplete,
    Finished,
}

impl DeleteState {
    fn bytes(self) -> &'static [u8] {
        match self {
            DeleteState::Incomplete => b"incomplete\n",
            DeleteState::Finished => b"deleted\n",
        }
    }
}

/// Only a record that reads as a finished delete lets a name be reused: a retry rewrites the record
/// in place, and a stop between the rewrite and the write leaves an empty or torn record that must
/// keep the leftovers, not read as a shell a create may replace.
pub(crate) fn delete_state_of(bytes: &[u8]) -> DeleteState {
    match std::str::from_utf8(bytes) {
        Ok(text) if text.trim() == "deleted" => DeleteState::Finished,
        _ => DeleteState::Incomplete,
    }
}

fn delete_record_path(registry: &Path, name: &str) -> PathBuf {
    registry.join(format!("{DELETE_RECORD_PREFIX}{name}"))
}

/// A failure to reach a deletion record is either "there is no record" or a record this app could
/// not touch. Reading and clearing share the rule: `NotFound` is the only error that says the
/// record is gone, so a read that sees it reports no recorded deletion and a cleanup may count
/// itself finished; every other error means a record may still be there, so a read preserves the
/// incomplete state and a cleanup fails instead of reporting success over a stale record.
fn delete_record_absent(error: &std::io::Error) -> bool {
    matches!(error.kind(), std::io::ErrorKind::NotFound)
}

/// What a failed read of the record means, in either place it can fail: the lookup and the read
/// itself. A record that disappeared between the two is a record none - a reader must not report an
/// incomplete deletion, or refuse to open the profile, for a cleanup that already cleared it.
fn delete_read_failure(error: &std::io::Error) -> Option<DeleteState> {
    if delete_record_absent(error) {
        None
    } else {
        Some(DeleteState::Incomplete)
    }
}

/// The recorded deletion state for `name`, or none when no deletion was recorded. A record that
/// cannot be read still counts as incomplete: preserving the files it may guard costs a retry.
pub(crate) fn read_delete_state(registry: &Path, name: &str) -> Option<DeleteState> {
    let path = delete_record_path(registry, name);
    // A record is a regular file this app wrote. A link or special file at its path is not ours to
    // follow: it counts as incomplete, so the files it may guard stay preserved.
    let metadata = match fs::symlink_metadata(&path) {
        Ok(metadata) => metadata,
        Err(error) => return delete_read_failure(&error),
    };
    if !metadata.file_type().is_file() {
        return Some(DeleteState::Incomplete);
    }
    match fs::read(&path) {
        Ok(bytes) => Some(delete_state_of(&bytes)),
        Err(error) => delete_read_failure(&error),
    }
}

fn delete_incomplete_in(registry: &Path, name: &str) -> bool {
    read_delete_state(registry, name) == Some(DeleteState::Incomplete)
}

fn write_delete_state(registry: &Path, name: &str, state: DeleteState) -> Result<()> {
    let path = delete_record_path(registry, name);
    let context = || format!("Could not record the deletion state of profile {name}");
    // Publish beside the record and rename over it, as a verified regular file: the rename replaces
    // the path itself, never its target, so a link at the record path cannot redirect the update
    // outside the registry.
    let mut record = tempfile::NamedTempFile::new_in(registry).with_context(context.clone())?;
    record
        .write_all(state.bytes())
        .with_context(context.clone())?;
    record.persist(&path).with_context(context)?;
    Ok(())
}

fn clear_delete_record(registry: &Path, name: &str) -> Result<()> {
    // A record that could not be removed is not a record that is gone: propagating that failure is
    // what keeps a delete from reporting a finished cleanup over a stale record. Only `NotFound` -
    // another pass already cleared it - counts as finished.
    match fs::remove_file(delete_record_path(registry, name)) {
        Err(error) if !delete_record_absent(&error) => Err(error.into()),
        _ => Ok(()),
    }
}

/// Finish a rename whose record is still in the registry. The record names the destination, so a
/// destination that exists is the profile that moved there, whatever now sits at the old name; a
/// destination that does not exist means the move never landed and there is nothing to bind.
/// `allowed` decides whether this caller may judge the record at all. Opening a profile has no lock,
/// so it may only finish a record that names it as the destination, and creating a name may only
/// finish one recorded under it; only the locked mutations may finish any record, because a rename
/// in flight has recorded its destination without having moved the folder yet.
fn finish_recorded_rename(registry: &Path, allowed: impl Fn(&RenameRecord) -> bool) -> Result<()> {
    let Ok(body) = fs::read(rename_record_path(registry)) else {
        return Ok(());
    };
    let Ok(record) = serde_json::from_slice::<RenameRecord>(&body) else {
        return Ok(());
    };
    if !valid_name(&record.from) || !valid_name(&record.to) {
        return clear_rename_record(registry);
    }
    if !allowed(&record) {
        return Ok(());
    }
    let destination = registry.join("profiles").join(&record.to);
    if destination.is_dir() {
        if let Some(owner) = projection_owner(&destination)? {
            let home = ordinary(&fs::canonicalize(&destination)?);
            if ordinary(Path::new(&owner)) != home {
                bind_projection_at(&destination, &home)?;
            }
        }
    }
    clear_judged_rename_record(registry, &record)
}

/// The memory host stores and compares the ordinary drive or UNC path, while Windows canonicalizes to
/// the verbatim `\\?\C:\...` form. No real path on another platform carries the prefix, so the rewrite
/// runs everywhere and one test can pin it on every platform.
fn ordinary(path: &Path) -> PathBuf {
    let raw = path.to_string_lossy();
    let bytes = raw.as_bytes();
    if bytes.len() >= 8 && bytes[..8].eq_ignore_ascii_case(b"\\\\?\\UNC\\") {
        return PathBuf::from(format!("\\\\{}", &raw[8..]));
    }
    if let Some(rest) = raw.strip_prefix("\\\\?\\") {
        let bytes = rest.as_bytes();
        if bytes.len() > 2 && bytes[1] == b':' && bytes[2] == b'\\' {
            return PathBuf::from(rest);
        }
    }
    path.to_owned()
}

/// Give every hard-linked file in the tree a copy of its own, so writing one name never changes
/// another. Windows offers no stable link count; there the archive check above is the guard.
fn separate_hard_links(path: &Path) -> Result<()> {
    for entry in fs::read_dir(path)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        if kind.is_dir() {
            separate_hard_links(&entry.path())?;
            continue;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            if kind.is_file() && entry.metadata()?.nlink() > 1 {
                let copy = tempfile::NamedTempFile::new_in(path)?;
                fs::copy(entry.path(), copy.path())?;
                fs::set_permissions(copy.path(), entry.metadata()?.permissions())?;
                copy.persist(entry.path())?;
            }
        }
    }
    Ok(())
}

/// Remove every symbolic link in the tree without following any.
fn drop_links(path: &Path) -> Result<()> {
    for entry in fs::read_dir(path)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        if kind.is_symlink() {
            fs::remove_file(entry.path()).or_else(|_| fs::remove_dir(entry.path()))?;
        } else if kind.is_dir() {
            drop_links(&entry.path())?;
        }
    }
    Ok(())
}

/// Whether the tree holds only folders and files with no other names: a symbolic link, or a file
/// hard-linked to one elsewhere, would reach outside the profile.
fn only_folders_and_files(path: &Path) -> Result<bool> {
    let metadata = fs::symlink_metadata(path)?;
    if metadata.is_dir() {
        for entry in fs::read_dir(path)? {
            if !only_folders_and_files(&entry?.path())? {
                return Ok(false);
            }
        }
        return Ok(true);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if metadata.nlink() > 1 {
            return Ok(false);
        }
    }
    Ok(metadata.is_file())
}

#[cfg(test)]
mod tests;
