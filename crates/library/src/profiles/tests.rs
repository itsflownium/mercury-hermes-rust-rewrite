use super::projection_tests::{claimed, owned_projection};
use super::*;
pub(super) fn listed(library: &Library) -> Vec<String> {
    library
        .profiles()
        .unwrap()
        .into_iter()
        .map(|profile| profile.name)
        .collect()
}
#[test]
fn import_at_the_original_path_leaves_native_memory_ready_for_fresh_enrollment() {
    let root = tempfile::tempdir().unwrap();
    let library = Library::open(root.path()).unwrap();
    let existing = root.path().join("export/work/plugin-data");
    fs::create_dir_all(&existing).unwrap();
    fs::write(
        existing.join("reliquary-storage.json"),
        "retired registration",
    )
    .unwrap();
    fs::write(existing.join("preferences.json"), "{}").unwrap();
    let archive = root.path().join("work.tar.gz");
    assert!(
        Command::new("tar")
            .arg("-czf")
            .arg(&archive)
            .arg("-C")
            .arg(root.path().join("export"))
            .arg("work")
            .status()
            .unwrap()
            .success()
    );
    library.import_profile(&archive).unwrap();
    let data = library.profile_path("work").unwrap().join("plugin-data");
    assert!(!data.join("reliquary-storage.json").exists());
    assert!(data.join("preferences.json").is_file());
}

#[test]
fn an_export_leaves_out_the_native_memory_enrollment() {
    let root = tempfile::tempdir().unwrap();
    let library = Library::open(root.path()).unwrap();
    let data = library
        .create_profile("work")
        .unwrap()
        .path
        .join("plugin-data");
    fs::create_dir_all(&data).unwrap();
    fs::write(
        data.join("reliquary-storage.json"),
        "installation-local registration",
    )
    .unwrap();
    fs::write(data.join("preferences.json"), "{}").unwrap();
    let archive = root.path().join("work.tar.gz");
    library.export_profile("work", &archive).unwrap();
    let listing = Command::new("tar")
        .arg("-tzf")
        .arg(&archive)
        .output()
        .unwrap();
    let listing = String::from_utf8(listing.stdout).unwrap();
    assert!(
        listing
            .lines()
            .any(|path| path == "work/plugin-data/preferences.json")
    );
    assert!(
        !listing
            .lines()
            .any(|path| path == "work/plugin-data/reliquary-storage.json")
    );
}

#[test]
fn profile_archives_leave_host_migration_files_at_the_source() {
    let source = tempfile::tempdir().unwrap();
    let receiver = tempfile::tempdir().unwrap();
    let library = Library::open(source.path()).unwrap();
    let profile = library.create_profile("work").unwrap().path;
    for directory in ["backend_migration", "project/backend_migration"] {
        fs::create_dir_all(profile.join(directory)).unwrap();
        fs::write(profile.join(directory).join("env.bak"), directory).unwrap();
    }
    fs::write(profile.join("Backend_Migration.JSON"), "source state").unwrap();
    let exported = source.path().join("export.tar.gz");
    library.export_profile("work", &exported).unwrap();
    let output = Command::new("tar")
        .arg("-tzf")
        .arg(&exported)
        .output()
        .unwrap();
    assert!(output.status.success());
    let listing = String::from_utf8(output.stdout).unwrap();
    assert!(!listing.lines().any(|line| {
        line.to_ascii_lowercase()
            .starts_with("work/backend_migration")
    }));
    assert!(
        !listing
            .lines()
            .any(|line| line.starts_with(&format!("work/{}", mercury_engine::db::FILE)))
    );
    assert!(
        listing
            .lines()
            .any(|line| line == format!("work/{EXPORTED_DATABASE}"))
    );
    assert!(
        listing
            .lines()
            .any(|line| line == "work/project/backend_migration/env.bak")
    );

    let old = source.path().join("old.tar.gz");
    assert!(
        Command::new("tar")
            .arg("-czf")
            .arg(&old)
            .arg("-C")
            .arg(library.profiles_dir())
            .arg("work")
            .status()
            .unwrap()
            .success()
    );
    let other = Library::open(receiver.path()).unwrap();
    other.import_profile(&old).unwrap();
    let restored = other.profile_path("work").unwrap();
    assert!(!restored.join("backend_migration").exists());
    assert!(!restored.join("Backend_Migration.JSON").exists());
    assert_eq!(
        fs::read_to_string(restored.join("project/backend_migration/env.bak")).unwrap(),
        "project/backend_migration"
    );
    assert!(profile.join("backend_migration/env.bak").is_file());
}

#[test]
fn default_and_named_profiles_see_the_same_registry_sibling() {
    let root = tempfile::tempdir().unwrap();
    let default = Library::open(root.path().join("owner/library")).unwrap();
    let work = Library::open(default.create_profile("work").unwrap().path).unwrap();
    let sibling = default.create_profile("sibling").unwrap();

    for (caller, library) in [("default", &default), ("work", &work)] {
        let profiles = library.registry().unwrap().profiles().unwrap();
        let observed = profiles.iter().find(|profile| profile.name == sibling.name);
        assert_eq!(
            observed.map(|profile| &profile.path),
            Some(&sibling.path),
            "{caller} should see the owning registry's sibling",
        );
    }
}

#[test]
fn simultaneous_profile_creates_publish_one_profile() {
    let root = tempfile::tempdir().unwrap();
    let first = Library::open(root.path()).unwrap();
    let second = Library::open(root.path()).unwrap();
    let start = std::sync::Barrier::new(2);
    let create = |library: &Library| {
        start.wait();
        library.create_profile("work")
    };

    let (a, b) = std::thread::scope(|scope| {
        let contender = scope.spawn(|| create(&first));
        let result = create(&second);
        (contender.join().unwrap(), result)
    });
    let (profile, conflict) = match (a, b) {
        (Ok(profile), Err(conflict)) | (Err(conflict), Ok(profile)) => (profile, conflict),
        _ => panic!("Exactly one profile creation must succeed"),
    };
    assert_eq!(
        conflict.to_string(),
        "A profile with that name already exists"
    );
    assert_eq!(profile.path, first.profile_path("work").unwrap());
    let names: Vec<_> = second
        .profiles()
        .unwrap()
        .into_iter()
        .map(|profile| profile.name)
        .collect();
    assert_eq!(names, ["default", "work"]);
}

#[test]
fn profile_create_error_mapping_preserves_non_duplicate_filesystem_errors() {
    let duplicate = map_profile_create_error(std::io::Error::new(
        std::io::ErrorKind::AlreadyExists,
        "destination already exists",
    ));
    assert_eq!(
        duplicate.to_string(),
        "A profile with that name already exists"
    );
    assert_eq!(
        format!("{duplicate:#}"),
        "A profile with that name already exists"
    );

    let denied = map_profile_create_error(std::io::Error::new(
        std::io::ErrorKind::PermissionDenied,
        "permission denied",
    ));
    assert_ne!(
        denied.to_string(),
        "A profile with that name already exists"
    );
    assert!(denied.to_string().contains("permission denied"));
    assert!(format!("{denied:#}").contains("permission denied"));
    assert_eq!(
        denied
            .downcast_ref::<std::io::Error>()
            .map(std::io::Error::kind),
        Some(std::io::ErrorKind::PermissionDenied),
    );
}

#[cfg(unix)]
#[test]
fn create_profile_reports_unwritable_profiles_directory_instead_of_duplicate() {
    use std::os::unix::fs::PermissionsExt;

    struct RestorePermissions(PathBuf);
    impl Drop for RestorePermissions {
        fn drop(&mut self) {
            let _ = fs::set_permissions(&self.0, fs::Permissions::from_mode(0o700));
        }
    }

    let root = tempfile::tempdir().unwrap();
    let library = Library::open(root.path()).unwrap();
    let profiles_dir = library.profiles_dir();
    fs::create_dir_all(&profiles_dir).unwrap();
    let _restore = RestorePermissions(profiles_dir.clone());
    fs::set_permissions(&profiles_dir, fs::Permissions::from_mode(0o555)).unwrap();

    let error = library.create_profile("work").unwrap_err();
    assert_ne!(error.to_string(), "A profile with that name already exists");
    assert_ne!(
        format!("{error:#}"),
        "A profile with that name already exists"
    );
    assert_eq!(
        error
            .downcast_ref::<std::io::Error>()
            .map(std::io::Error::kind),
        Some(std::io::ErrorKind::PermissionDenied),
    );
}

#[cfg(unix)]
#[test]
fn create_profile_reports_already_exists_for_occupied_destination() {
    let root = tempfile::tempdir().unwrap();
    let library = Library::open(root.path()).unwrap();
    let profiles_dir = library.profiles_dir();
    fs::create_dir_all(&profiles_dir).unwrap();
    // A dangling symlink makes `path.exists()` false while `fs::create_dir` fails with AlreadyExists.
    std::os::unix::fs::symlink(root.path().join("missing"), profiles_dir.join("work")).unwrap();
    let error = library.create_profile("work").unwrap_err();
    assert_eq!(error.to_string(), "A profile with that name already exists");
}

#[test]
fn create_rename_soul_export_import_delete() {
    let dir = tempfile::tempdir().unwrap();
    let library = Library::open(dir.path()).unwrap();
    assert_eq!(library.profiles().unwrap().len(), 1, "just the default");
    let work = library
        .create_profile_with_soul("work", Some("Initial persona."))
        .unwrap();
    assert!(
        library.create_profile("work").is_err()
            && library.create_profile("Bad Name").is_err()
            && library.create_profile("default").is_err()
    );
    let existing_metadata = br#"{"display_name":"Work","id":"user-metadata"}"#;
    fs::write(work.path.join("profile.json"), existing_metadata).unwrap();
    let (soul, identity) = library.profile_soul_snapshot("work").unwrap();
    assert_eq!(soul, "Initial persona.");
    assert!(identity.is_some());
    library
        .set_profile_soul("work", "You are focused.", identity.as_deref())
        .unwrap();
    library.rename_profile("work", "office").unwrap();
    assert_eq!(
        library.profile_soul_snapshot("office").unwrap(),
        ("You are focused.".into(), identity.clone())
    );
    let office = Library::open(library.profile_path("office").unwrap()).unwrap();
    assert_eq!(office.identity(), identity.as_deref());
    let chat = office.create_session(None, Some("Exported chat")).unwrap();
    let (_open, _) = mercury_engine::ConversationWriter::open(&chat.directory).unwrap();
    let archive = dir.path().join("office.tar.gz");
    library.export_profile("office", &archive).unwrap();
    drop(_open);
    library.delete_profile("office").unwrap();
    assert_eq!(library.import_profile(&archive).unwrap(), "office");
    let imported = Library::open(library.profile_path("office").unwrap()).unwrap();
    assert_ne!(imported.identity(), identity.as_deref());
    assert_eq!(
        fs::read(imported.root().join("profile.json"))
            .unwrap()
            .as_slice(),
        existing_metadata
    );
    assert_eq!(imported.session(&chat.id).unwrap().title, "Exported chat");
    assert!(!imported.root().join(EXPORTED_DATABASE).exists());
    assert!(library.import_profile(&archive).is_err(), "no overwrite");
    let names: Vec<_> = library
        .profiles()
        .unwrap()
        .into_iter()
        .map(|p| p.name)
        .collect();
    assert_eq!(names, ["default", "office"]);
    assert!(library.delete_profile("default").is_err());
}

#[test]
#[cfg(unix)]
fn unwritable_registry_reports_the_filesystem_error() {
    use std::os::unix::fs::PermissionsExt;
    let root = tempfile::tempdir().unwrap();
    let library = Library::open(root.path()).unwrap();
    let registry = library.ensure_profiles_dir().unwrap();
    let original = fs::metadata(&registry).unwrap().permissions();
    fs::set_permissions(&registry, fs::Permissions::from_mode(0o555)).unwrap();
    // Privileged test runners may still create entries in a read-only directory.
    let can_create = fs::create_dir(registry.join("permission-probe")).is_ok();
    let result = library.create_profile("work");
    fs::set_permissions(&registry, original).unwrap();
    if can_create {
        assert!(result.is_ok());
        return;
    }
    let error = result.unwrap_err();
    let cause = error.downcast_ref::<std::io::Error>().unwrap();
    assert_eq!(cause.kind(), std::io::ErrorKind::PermissionDenied);
    assert!(error.to_string().contains(&cause.to_string()));
    assert!(!library.profile_path("work").unwrap().exists());
}

#[cfg(unix)]
#[test]
fn an_exported_profile_and_its_imported_chats_stay_private() {
    use std::os::unix::fs::PermissionsExt;
    let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
    let dir = tempfile::tempdir().unwrap();
    let library = Library::open(dir.path()).unwrap();
    library.create_profile("work").unwrap();
    let profile = library.profile_path("work").unwrap();
    Library::open(&profile)
        .unwrap()
        .create_session(None, Some("Private chat"))
        .unwrap();
    let archive = dir.path().join("work.tar.gz");
    library.export_profile("work", &archive).unwrap();
    assert_eq!(
        mode(&archive),
        0o600,
        "the archive holds the profile's chats"
    );
    assert!(!profile.join(EXPORTED_DATABASE).exists());
    library.delete_profile("work").unwrap();
    library.import_profile(&archive).unwrap();
    assert_eq!(mode(&profile.join(mercury_engine::db::FILE)), 0o600);

    // An archive from an earlier version stored its copy readable by everyone.
    let staging = tempfile::tempdir().unwrap();
    fs::create_dir(staging.path().join("old")).unwrap();
    mercury_engine::db::snapshot(
        &profile,
        &staging.path().join("old").join(EXPORTED_DATABASE),
    )
    .unwrap();
    fs::set_permissions(
        staging.path().join("old").join(EXPORTED_DATABASE),
        fs::Permissions::from_mode(0o644),
    )
    .unwrap();
    let old = dir.path().join("old.tar.gz");
    assert!(
        Command::new("tar")
            .arg("-czf")
            .arg(&old)
            .arg("-C")
            .arg(staging.path())
            .arg("old")
            .status()
            .unwrap()
            .success()
    );
    library.import_profile(&old).unwrap();
    assert_eq!(
        mode(
            &library
                .profile_path("old")
                .unwrap()
                .join(mercury_engine::db::FILE)
        ),
        0o600
    );
    assert!(
        mercury_engine::db::open_existing(&library.profile_path("old").unwrap())
            .unwrap()
            .is_some()
    );
}

#[test]
fn concurrent_exports_each_hold_the_chats() {
    let dir = tempfile::tempdir().unwrap();
    let library = Library::open(dir.path()).unwrap();
    library.create_profile("work").unwrap();
    Library::open(library.profile_path("work").unwrap())
        .unwrap()
        .create_session(None, Some("Kept chat"))
        .unwrap();
    let archives: Vec<_> = (0..6)
        .map(|i| dir.path().join(format!("work-{i}.tar.gz")))
        .collect();
    std::thread::scope(|scope| {
        for archive in &archives {
            let root = dir.path();
            scope.spawn(move || {
                Library::open(root)
                    .unwrap()
                    .export_profile("work", archive)
                    .unwrap()
            });
        }
    });
    for archive in &archives {
        let listing = Command::new("tar")
            .arg("-tzf")
            .arg(archive)
            .output()
            .unwrap();
        let entries = String::from_utf8_lossy(&listing.stdout);
        assert!(
            entries
                .lines()
                .any(|l| l.trim_start_matches("./") == format!("work/{EXPORTED_DATABASE}")),
            "{}: {entries}",
            archive.display()
        );
    }
}

#[cfg(unix)]
#[test]
fn an_exported_profile_with_workspace_links_imports_again() {
    let dir = tempfile::tempdir().unwrap();
    let library = Library::open(dir.path()).unwrap();
    let profile = library.create_profile("work").unwrap();
    let bin = profile.path.join("workspace/node_modules/.bin");
    fs::create_dir_all(&bin).unwrap();
    fs::write(bin.join("../tool.js"), "run").unwrap();
    std::os::unix::fs::symlink("../tool.js", bin.join("tool")).unwrap();
    let archive = dir.path().join("work.tar.gz");
    library.export_profile("work", &archive).unwrap();
    library.delete_profile("work").unwrap();
    assert_eq!(library.import_profile(&archive).unwrap(), "work");
    let restored = library.profile_path("work").unwrap();
    assert_eq!(
        fs::read_to_string(restored.join("workspace/node_modules/tool.js")).unwrap(),
        "run"
    );
    assert!(fs::symlink_metadata(restored.join("workspace/node_modules/.bin/tool")).is_err());
}

#[test]
fn a_single_file_archive_reserves_no_profile_name() {
    let dir = tempfile::tempdir().unwrap();
    let library = Library::open(dir.path()).unwrap();
    let staging = tempfile::tempdir().unwrap();
    fs::write(staging.path().join("lonely"), "not a profile").unwrap();
    let archive = dir.path().join("lonely.tar.gz");
    assert!(
        Command::new("tar")
            .arg("-czf")
            .arg(&archive)
            .arg("-C")
            .arg(staging.path())
            .arg("lonely")
            .status()
            .unwrap()
            .success()
    );
    assert!(library.import_profile(&archive).is_err());
    assert!(fs::symlink_metadata(library.profile_path("lonely").unwrap()).is_err());
    library.create_profile("lonely").unwrap();
}

#[cfg(unix)]
#[test]
fn linked_archives_import_without_reaching_outside_the_profile() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let library = Library::open(&dir.path().join("home")).unwrap();
    let outside = dir.path().join("private.txt");
    fs::write(&outside, "secret").unwrap();
    fs::set_permissions(&outside, fs::Permissions::from_mode(0o644)).unwrap();
    let pack = |name: &str, link: &dyn Fn(&Path)| {
        let staging = tempfile::tempdir().unwrap();
        let profile = staging.path().join(name);
        fs::create_dir(&profile).unwrap();
        link(&profile);
        let archive = dir.path().join(format!("{name}.tar.gz"));
        assert!(
            Command::new("tar")
                .arg("-czf")
                .arg(&archive)
                .arg("-C")
                .arg(staging.path())
                .arg(name)
                .status()
                .unwrap()
                .success()
        );
        archive
    };
    let symlinked = pack("symlinked", &|profile| {
        std::os::unix::fs::symlink(&outside, profile.join(EXPORTED_DATABASE)).unwrap();
        std::os::unix::fs::symlink(&outside, profile.join("SOUL.md")).unwrap();
    });
    let hard_linked = pack("hard-linked", &|profile| {
        fs::write(profile.join("notes.md"), "x").unwrap();
        fs::hard_link(profile.join("notes.md"), profile.join("SOUL.md")).unwrap();
    });
    // Symbolic links are left out of the imported profile; hard links refuse the archive.
    assert_eq!(library.import_profile(&symlinked).unwrap(), "symlinked");
    let imported = library.profile_path("symlinked").unwrap();
    for name in ["SOUL.md", EXPORTED_DATABASE, mercury_engine::db::FILE] {
        assert!(
            fs::symlink_metadata(imported.join(name)).is_err(),
            "{name} is not imported as a link"
        );
    }
    // A hard link within the profile imports as two separate files.
    assert_eq!(library.import_profile(&hard_linked).unwrap(), "hard-linked");
    let linked = library.profile_path("hard-linked").unwrap();
    fs::write(linked.join("SOUL.md"), "changed").unwrap();
    assert_eq!(
        fs::read_to_string(linked.join("notes.md")).unwrap(),
        "x",
        "writing one name leaves the other alone"
    );
    assert_eq!(
        fs::metadata(&outside).unwrap().permissions().mode() & 0o777,
        0o644
    );
    assert_eq!(fs::read_to_string(&outside).unwrap(), "secret");
    let names: Vec<_> = library
        .profiles()
        .unwrap()
        .into_iter()
        .map(|p| p.name)
        .collect();
    assert_eq!(names, ["default", "hard-linked", "symlinked"]);
    assert_eq!(
        fs::read_dir(library.root().join("profiles"))
            .unwrap()
            .count(),
        2,
        "no staging left behind"
    );
}

#[test]
fn an_export_keeps_every_user_file_and_restores_a_wal_database() {
    let dir = tempfile::tempdir().unwrap();
    let source = Library::open(dir.path().join("source")).unwrap();
    let named = source.create_profile("work").unwrap();
    let profile = Library::open(&named.path).unwrap();
    let chat = profile.create_session(None, Some("chat")).unwrap();
    let workspace = chat.directory.join("workspace");
    fs::create_dir_all(&workspace).unwrap();
    fs::write(workspace.join("mercury.db.notes"), "important").unwrap();
    fs::write(named.path.join("a link to notes.txt"), "notes").unwrap();
    let archive = dir.path().join("work.tar.gz");
    source.export_profile("work", &archive).unwrap();
    let target = Library::open(dir.path().join("target")).unwrap();
    target.import_profile(&archive).unwrap();
    let home = target.profile_path("work").unwrap();
    let restored = Library::open(&home)
        .unwrap()
        .session(&chat.id)
        .unwrap()
        .directory
        .join("workspace");
    assert_eq!(
        fs::read_to_string(restored.join("mercury.db.notes")).unwrap(),
        "important",
        "a nested file with the database's name"
    );
    assert_eq!(
        fs::read_to_string(home.join("a link to notes.txt")).unwrap(),
        "notes",
        "a regular file whose name says link to"
    );
    let journal = mercury_engine::db::open(&home)
        .unwrap()
        .query_row("PRAGMA journal_mode", [], |row| row.get::<_, String>(0))
        .unwrap();
    assert_eq!(journal, "wal");
}

#[test]
fn an_export_preserves_database_like_filenames_and_excludes_live_database_files() {
    let dir = tempfile::tempdir().unwrap();
    let source = Library::open(dir.path().join("source")).unwrap();
    let named = source.create_profile("work").unwrap();
    let profile = Library::open(&named.path).unwrap();
    let chat = profile.create_session(None, Some("Saved chat")).unwrap();
    let (_writer, _) = mercury_engine::ConversationWriter::open(&chat.directory).unwrap();

    fs::write(named.path.join("mercury.db.setup"), b"live setup").unwrap();
    fs::write(
        named.path.join("mercury.db.notes"),
        b"root db notes\x00\xff",
    )
    .unwrap();
    fs::write(named.path.join("mercury.db-wal.notes"), b"root wal notes").unwrap();
    let project = named.path.join("project");
    fs::create_dir_all(&project).unwrap();
    fs::write(project.join("mercury.db.notes"), b"project db notes").unwrap();
    fs::write(project.join("mercury.db-wal.notes"), b"project wal notes").unwrap();

    let archive = dir.path().join("work.tar.gz");
    source.export_profile("work", &archive).unwrap();
    drop(_writer);

    let output = Command::new("tar")
        .arg("-tzf")
        .arg(&archive)
        .output()
        .unwrap();
    assert!(output.status.success());
    let listing = String::from_utf8(output.stdout).unwrap();
    let entries: Vec<&str> = listing
        .lines()
        .map(|line| line.trim_start_matches("./"))
        .collect();
    for excluded in LIVE_DATABASE_FILES {
        assert!(
            !entries.contains(&format!("work/{excluded}").as_str()),
            "live db file leaked: {excluded}"
        );
    }
    assert!(entries.contains(&format!("work/{EXPORTED_DATABASE}").as_str()));
    assert!(entries.contains(&"work/mercury.db.notes"));
    assert!(entries.contains(&"work/mercury.db-wal.notes"));
    assert!(entries.contains(&"work/project/mercury.db.notes"));
    assert!(entries.contains(&"work/project/mercury.db-wal.notes"));

    let target = Library::open(dir.path().join("target")).unwrap();
    target.import_profile(&archive).unwrap();
    let restored = target.profile_path("work").unwrap();
    assert_eq!(
        fs::read(restored.join("mercury.db.notes")).unwrap(),
        b"root db notes\x00\xff"
    );
    assert_eq!(
        fs::read(restored.join("mercury.db-wal.notes")).unwrap(),
        b"root wal notes"
    );
    assert_eq!(
        fs::read(restored.join("project/mercury.db.notes")).unwrap(),
        b"project db notes"
    );
    assert_eq!(
        fs::read(restored.join("project/mercury.db-wal.notes")).unwrap(),
        b"project wal notes"
    );
    assert_eq!(
        Library::open(&restored)
            .unwrap()
            .session(&chat.id)
            .unwrap()
            .title,
        "Saved chat"
    );

    // A journal mixed into a snapshot must never be replayed on first open.
    let mixed = dir.path().join("mixed");
    fs::create_dir(&mixed).unwrap();
    fs::write(mixed.join(EXPORTED_DATABASE), b"snapshot").unwrap();
    fs::write(mixed.join("mercury.db-wal"), b"foreign journal").unwrap();
    assert!(
        Command::new("tar")
            .current_dir(dir.path())
            .arg("-czf")
            .arg(&archive)
            .arg("mixed")
            .status()
            .unwrap()
            .success()
    );
    assert!(
        target
            .import_profile(&archive)
            .unwrap_err()
            .to_string()
            .contains("mixes a database snapshot")
    );
    assert!(!target.profiles_dir().join("mixed").exists());
}

#[test]
fn an_export_excludes_hard_links_to_the_live_database() {
    let dir = tempfile::tempdir().unwrap();
    let source = Library::open(dir.path().join("source")).unwrap();
    let profile = source.create_profile("hardlink").unwrap().path;
    let chat = Library::open(&profile)
        .unwrap()
        .create_session(None, Some("Hard-linked database"))
        .unwrap();
    // Use a distinct name so this exercises a true hard-link alias on both
    // case-sensitive and case-insensitive filesystems.
    let alias = "db-hardlink-alias.bin";
    fs::hard_link(profile.join(mercury_engine::db::FILE), profile.join(alias)).unwrap();

    let archive = dir.path().join("hardlink.tar.gz");
    source.export_profile("hardlink", &archive).unwrap();
    let output = Command::new("tar")
        .arg("-tzf")
        .arg(&archive)
        .output()
        .unwrap();
    assert!(output.status.success());
    let listing = String::from_utf8(output.stdout).unwrap();
    assert!(
        !listing
            .lines()
            .any(|entry| entry == format!("hardlink/{alias}")),
        "a hard link to the live database must not be copied into the archive"
    );

    let target = Library::open(dir.path().join("target")).unwrap();
    target.import_profile(&archive).unwrap();
    let restored = target.profile_path("hardlink").unwrap();
    assert_eq!(
        Library::open(&restored)
            .unwrap()
            .session(&chat.id)
            .unwrap()
            .title,
        "Hard-linked database"
    );
}

#[test]
fn an_export_distinguishes_case_aliases_from_separate_user_files() {
    let dir = tempfile::tempdir().unwrap();
    let probe_lower = dir.path().join("case-probe.txt");
    let probe_upper = dir.path().join("CASE-PROBE.TXT");
    fs::write(&probe_lower, b"probe").unwrap();
    let case_insensitive = probe_upper.try_exists().unwrap();

    if case_insensitive {
        let source = Library::open(dir.path().join("source")).unwrap();
        let named = source.create_profile("alias").unwrap();
        let chat = Library::open(&named.path)
            .unwrap()
            .create_session(None, Some("Alias chat"))
            .unwrap();
        fs::rename(
            named.path.join(mercury_engine::db::FILE),
            named.path.join("MERCURY.DB"),
        )
        .unwrap();
        fs::write(named.path.join("Mercury.db.setup"), b"setup alias").unwrap();
        let archive = dir.path().join("alias.tar.gz");
        source.export_profile("alias", &archive).unwrap();

        let output = Command::new("tar")
            .arg("-tzf")
            .arg(&archive)
            .output()
            .unwrap();
        assert!(output.status.success());
        let listing = String::from_utf8(output.stdout).unwrap();
        let entries: Vec<&str> = listing
            .lines()
            .map(|line| line.trim_start_matches("./"))
            .collect();
        assert!(
            !entries
                .iter()
                .any(|entry| entry.eq_ignore_ascii_case("alias/mercury.db"))
        );
        assert!(
            !entries
                .iter()
                .any(|entry| entry.eq_ignore_ascii_case("alias/mercury.db.setup"))
        );
        assert!(entries.contains(&format!("alias/{EXPORTED_DATABASE}").as_str()));

        let target = Library::open(dir.path().join("target")).unwrap();
        target.import_profile(&archive).unwrap();
        let restored = target.profile_path("alias").unwrap();
        assert_eq!(
            Library::open(&restored)
                .unwrap()
                .session(&chat.id)
                .unwrap()
                .title,
            "Alias chat"
        );
    } else {
        // Case-sensitive filesystem: distinct differently-cased user files must be preserved.
        let source = Library::open(dir.path().join("source")).unwrap();
        let named = source.create_profile("work").unwrap();
        let chat = Library::open(&named.path)
            .unwrap()
            .create_session(None, Some("Distinct chat"))
            .unwrap();
        fs::write(named.path.join("MERCURY.DB"), b"separate user db").unwrap();
        fs::write(named.path.join("Mercury.db-wal"), b"separate user wal").unwrap();
        let archive = dir.path().join("work.tar.gz");
        source.export_profile("work", &archive).unwrap();

        let target = Library::open(dir.path().join("target")).unwrap();
        target.import_profile(&archive).unwrap();
        let restored = target.profile_path("work").unwrap();
        assert_eq!(
            fs::read(restored.join("MERCURY.DB")).unwrap(),
            b"separate user db"
        );
        assert_eq!(
            fs::read(restored.join("Mercury.db-wal")).unwrap(),
            b"separate user wal"
        );
        assert_eq!(
            Library::open(&restored)
                .unwrap()
                .session(&chat.id)
                .unwrap()
                .title,
            "Distinct chat"
        );

        // A symlink resolving to the same underlying file simulates a case alias and must be excluded.
        #[cfg(unix)]
        {
            let alias = source.create_profile("alias").unwrap();
            let alias_chat = Library::open(&alias.path)
                .unwrap()
                .create_session(None, Some("Aliased chat"))
                .unwrap();
            fs::write(alias.path.join("mercury.db.setup"), b"setup").unwrap();
            std::os::unix::fs::symlink(
                alias.path.join(mercury_engine::db::FILE),
                alias.path.join("MERCURY.DB"),
            )
            .unwrap();
            std::os::unix::fs::symlink(
                alias.path.join("mercury.db.setup"),
                alias.path.join("Mercury.db.setup"),
            )
            .unwrap();
            let alias_archive = dir.path().join("alias.tar.gz");
            source.export_profile("alias", &alias_archive).unwrap();

            let output = Command::new("tar")
                .arg("-tzf")
                .arg(&alias_archive)
                .output()
                .unwrap();
            assert!(output.status.success());
            let listing = String::from_utf8(output.stdout).unwrap();
            let entries: Vec<&str> = listing
                .lines()
                .map(|line| line.trim_start_matches("./"))
                .collect();
            assert!(
                !entries
                    .iter()
                    .any(|entry| entry.eq_ignore_ascii_case("alias/mercury.db"))
            );
            assert!(
                !entries
                    .iter()
                    .any(|entry| entry.eq_ignore_ascii_case("alias/mercury.db.setup"))
            );
            assert!(entries.contains(&format!("alias/{EXPORTED_DATABASE}").as_str()));

            target.import_profile(&alias_archive).unwrap();
            let restored_alias = target.profile_path("alias").unwrap();
            assert_eq!(
                Library::open(&restored_alias)
                    .unwrap()
                    .session(&alias_chat.id)
                    .unwrap()
                    .title,
                "Aliased chat"
            );
        }
    }
}

#[test]
fn a_moved_profile_keeps_its_python_memory_projection() {
    let dir = tempfile::tempdir().unwrap();
    let library = Library::open(dir.path()).unwrap();
    let named = library.create_profile("work").unwrap();
    owned_projection(&named.path, &named.path);
    library.rename_profile("work", "office").unwrap();
    let moved = library.profile_path("office").unwrap();
    assert_eq!(
        claimed(&moved),
        ordinary(&fs::canonicalize(&moved).unwrap()).to_string_lossy()
    );
    let archive = dir.path().join("office.mercury-profile.tar.gz");
    library.export_profile("office", &archive).unwrap();
    let legacy = dir.path().join("office.hermes-profile.tar.gz");
    fs::copy(&archive, &legacy).unwrap();
    let other = Library::open(dir.path().join("legacy")).unwrap();
    assert_eq!(other.import_profile(&legacy).unwrap(), "office");
    let target = Library::open(dir.path().join("elsewhere")).unwrap();
    target.import_profile(&archive).unwrap();
    let imported = target.profile_path("office").unwrap();
    assert_eq!(
        claimed(&imported),
        ordinary(&fs::canonicalize(&imported).unwrap()).to_string_lossy()
    );
    // A file the app did not make is left for the memory host to refuse.
    let foreign = target.create_profile("foreign").unwrap();
    rusqlite::Connection::open(foreign.path.join("state.db")).unwrap().execute_batch("CREATE TABLE projection_owner (home TEXT NOT NULL); INSERT INTO projection_owner VALUES ('/elsewhere');").unwrap();
    target.rename_profile("foreign", "kept").unwrap();
    assert_eq!(claimed(&target.profile_path("kept").unwrap()), "/elsewhere");
}

#[test]
fn a_rename_interrupted_after_the_move_binds_the_projection_on_open() {
    let dir = tempfile::tempdir().unwrap();
    let library = Library::open(dir.path()).unwrap();
    let work = library.create_profile("work").unwrap();
    let office = library.profile_path("office").unwrap();
    // The folder moved and the process stopped before the projection was bound: the state the
    // old order left when it wrote the owner first and stopped before fs::rename.
    let previous = ordinary(&work.path);
    fs::rename(&work.path, &office).unwrap();
    owned_projection(&office, &previous);
    assert_eq!(
        claimed(&office),
        previous.to_string_lossy(),
        "the projection names the folder that moved away"
    );
    Library::open(&office).unwrap();
    assert_eq!(
        claimed(&office),
        ordinary(&fs::canonicalize(&office).unwrap()).to_string_lossy(),
        "the projection follows the folder that exists"
    );
    Library::open(&office).unwrap();
    assert_eq!(
        listed(&library),
        ["default", "office"],
        "one usable profile under the new name"
    );
    assert_eq!(
        claimed(&office),
        ordinary(&fs::canonicalize(&office).unwrap()).to_string_lossy(),
        "recovery repeats without changing anything"
    );
}

#[test]
fn a_rename_interrupted_before_the_move_binds_the_projection_to_the_old_name() {
    let dir = tempfile::tempdir().unwrap();
    let library = Library::open(dir.path()).unwrap();
    let work = library.create_profile("work").unwrap();
    owned_projection(&work.path, dir.path().join("profiles").join("office"));
    assert!(
        !library.profile_path("office").unwrap().exists(),
        "the destination the projection names was never created"
    );
    Library::open(&work.path).unwrap();
    assert_eq!(
        claimed(&work.path),
        ordinary(&work.path).to_string_lossy(),
        "the projection comes back to the folder that exists"
    );
    Library::open(&work.path).unwrap();
    assert_eq!(listed(&library), ["default", "work"]);
    // A rename after the repair still moves the profile and binds the projection.
    library.rename_profile("work", "home").unwrap();
    let home = library.profile_path("home").unwrap();
    assert_eq!(
        claimed(&home),
        ordinary(&fs::canonicalize(&home).unwrap()).to_string_lossy()
    );
}

#[test]
fn a_destination_conflict_leaves_both_profiles_bound_to_their_folders() {
    let dir = tempfile::tempdir().unwrap();
    let library = Library::open(dir.path()).unwrap();
    let work = library.create_profile("work").unwrap();
    let office = library.create_profile("office").unwrap();
    owned_projection(&work.path, ordinary(&work.path));
    owned_projection(&office.path, ordinary(&office.path));
    assert_eq!(
        library
            .rename_profile("work", "office")
            .unwrap_err()
            .to_string(),
        "A profile with that name already exists"
    );
    assert_eq!(
        claimed(&work.path),
        ordinary(&work.path).to_string_lossy(),
        "the refused rename wrote nothing"
    );
    assert!(
        !dir.path().join(RENAME_RECORD).exists(),
        "the refused rename leaves no record"
    );
    assert_eq!(
        claimed(&office.path),
        ordinary(&office.path).to_string_lossy()
    );
    assert_eq!(listed(&library), ["default", "office", "work"]);
    // Neither profile is left asking for a repair.
    Library::open(&work.path).unwrap();
    Library::open(&office.path).unwrap();
    assert_eq!(
        claimed(&office.path),
        ordinary(&office.path).to_string_lossy()
    );
}

#[test]
fn a_projection_that_names_another_profile_is_never_rebound() {
    let dir = tempfile::tempdir().unwrap();
    let library = Library::open(dir.path()).unwrap();
    let work = library.create_profile("work").unwrap();
    owned_projection(&work.path, ordinary(&work.path));
    // A copy inside this store still names the folder it was copied from, so the host refuses it.
    let copy = library.create_profile("copied").unwrap();
    owned_projection(&copy.path, ordinary(&work.path));
    Library::open(&copy.path).unwrap();
    assert_eq!(claimed(&copy.path), ordinary(&work.path).to_string_lossy());
    // A profile restored from another installation names a folder outside this store.
    let elsewhere = library.create_profile("elsewhere").unwrap();
    owned_projection(
        &elsewhere.path,
        dir.path().join("other").join("profiles").join("elsewhere"),
    );
    Library::open(&elsewhere.path).unwrap();
    assert_eq!(
        claimed(&elsewhere.path),
        ordinary(&dir.path().join("other").join("profiles").join("elsewhere")).to_string_lossy()
    );
}

#[test]
fn a_projection_naming_no_single_folder_refuses_the_rename_before_the_move() {
    let dir = tempfile::tempdir().unwrap();
    let library = Library::open(dir.path()).unwrap();
    let work = library.create_profile("work").unwrap();
    owned_projection(&work.path, &work.path);
    rusqlite::Connection::open(work.path.join("state.db"))
        .unwrap()
        .execute("INSERT INTO projection_owner VALUES ('/second')", [])
        .unwrap();
    assert!(
        library
            .rename_profile("work", "office")
            .unwrap_err()
            .to_string()
            .contains("does not name exactly one profile")
    );
    assert!(
        work.path.is_dir() && !library.profile_path("office").unwrap().exists(),
        "the refusal leaves the folder where it was"
    );
    // Opening the profile neither fails on the ambiguity nor clears it behind the host's back.
    Library::open(&work.path).unwrap();
    let rows = rusqlite::Connection::open(work.path.join("state.db"))
        .unwrap()
        .query_row("SELECT count(*) FROM projection_owner", [], |row| {
            row.get::<_, i64>(0)
        })
        .unwrap();
    assert_eq!(rows, 2);
}

#[test]
fn a_damaged_projection_does_not_block_a_rename() {
    let dir = tempfile::tempdir().unwrap();
    let library = Library::open(dir.path()).unwrap();
    let work = library.create_profile("work").unwrap();
    fs::write(work.path.join("state.db"), "not a database").unwrap();
    library.rename_profile("work", "office").unwrap();
    assert_eq!(
        fs::read_to_string(library.profile_path("office").unwrap().join("state.db")).unwrap(),
        "not a database",
        "a file the app did not make moves untouched"
    );
}

#[cfg(windows)]
#[test]
fn a_locked_profile_keeps_its_name_and_its_projection() {
    use std::os::windows::fs::OpenOptionsExt;
    let dir = tempfile::tempdir().unwrap();
    let library = Library::open(dir.path()).unwrap();
    let work = library.create_profile("work").unwrap();
    owned_projection(&work.path, ordinary(&work.path));
    let _held = fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .share_mode(0)
        .open(work.path.join("held.txt"))
        .unwrap();
    assert!(
        library.rename_profile("work", "office").is_err(),
        "the move fails while a file inside the folder is held"
    );
    assert!(work.path.is_dir() && !library.profile_path("office").unwrap().exists());
    assert_eq!(
        claimed(&work.path),
        ordinary(&work.path).to_string_lossy(),
        "nothing was written to the projection before the move"
    );
    assert!(
        !dir.path().join(RENAME_RECORD).exists(),
        "a move that never ran leaves no record"
    );
}

#[test]
fn a_cross_registry_import_binds_the_staged_copy_before_publishing_it() {
    let dir = tempfile::tempdir().unwrap();
    let source = Library::open(dir.path().join("one")).unwrap();
    let work = source.create_profile("work").unwrap();
    owned_projection(&work.path, ordinary(&work.path));
    let archive = dir.path().join("work.tar.gz");
    source.export_profile("work", &archive).unwrap();
    let target = Library::open(dir.path().join("two")).unwrap();
    // The whole staging phase a real import runs before its commit point: unpacked, validated and
    // bound, with nothing published. A stop here leaves no profile at all.
    let (staging, name) = target.stage_import(&archive).unwrap();
    let published = target.profiles_dir().join(&name);
    assert_eq!(
        claimed(&staging.path().join(&name)),
        ordinary(
            &fs::canonicalize(target.profiles_dir())
                .unwrap()
                .join("work")
        )
        .to_string_lossy(),
        "the staged copy names the destination, not the registry it was exported from"
    );
    assert!(
        !published.exists(),
        "nothing is published before its projection is bound"
    );
    // The commit point, exactly as `import_profile` runs it.
    fs::rename(staging.path().join(&name), &published).unwrap();
    drop(staging);
    assert_eq!(
        claimed(&published),
        ordinary(&fs::canonicalize(&published).unwrap()).to_string_lossy(),
        "a stop after the move leaves the import naming its destination"
    );
    Library::open(&published).unwrap();
    assert_eq!(
        claimed(&published),
        ordinary(&fs::canonicalize(&published).unwrap()).to_string_lossy(),
        "reopening the imported profile has nothing to repair"
    );
    // A retry after that stop imports the same archive over the same name.
    fs::remove_dir_all(&published).unwrap();
    assert_eq!(target.import_profile(&archive).unwrap(), "work");
    assert_eq!(
        claimed(&published),
        ordinary(&fs::canonicalize(&published).unwrap()).to_string_lossy()
    );
}

#[test]
fn a_created_name_finishes_the_rename_recorded_under_it() {
    let dir = tempfile::tempdir().unwrap();
    let library = Library::open(dir.path()).unwrap();
    let work = library.create_profile("work").unwrap();
    owned_projection(&work.path, ordinary(&work.path));
    let office = library.profile_path("office").unwrap();
    // A rename records where the profile goes before it moves the folder, then binds the
    // projection. The process stops between the two.
    library.record_rename("work", "office").unwrap();
    fs::rename(&work.path, &office).unwrap();
    assert_eq!(
        claimed(&office),
        ordinary(&work.path).to_string_lossy(),
        "the moved folder still names the name it left"
    );
    // The old name is handed to a new profile through the registry before Office is opened.
    library.create_profile("work").unwrap();
    assert_eq!(
        claimed(&office),
        ordinary(&fs::canonicalize(&office).unwrap()).to_string_lossy(),
        "reusing the name finishes the committed rename first"
    );
    assert!(
        !dir.path().join(RENAME_RECORD).exists(),
        "the finished rename leaves no record"
    );
    assert_eq!(
        listed(&library),
        ["default", "office", "work"],
        "the new Work is a profile in its own right"
    );
    assert!(
        !library
            .profile_path("work")
            .unwrap()
            .join("state.db")
            .exists(),
        "the new Work never received the moved projection"
    );
}

#[test]
fn a_rename_stopped_before_binding_is_finished_by_the_next_open() {
    let dir = tempfile::tempdir().unwrap();
    let library = Library::open(dir.path()).unwrap();
    let work = library.create_profile("work").unwrap();
    owned_projection(&work.path, ordinary(&work.path));
    let office = library.profile_path("office").unwrap();
    library.record_rename("work", "office").unwrap();
    fs::rename(&work.path, &office).unwrap();
    // Opening the destination finishes what the rename recorded, without waiting for the old
    // name to be reused or for another locked change.
    Library::open(&office).unwrap();
    assert_eq!(
        claimed(&office),
        ordinary(&fs::canonicalize(&office).unwrap()).to_string_lossy(),
        "the record names this folder, so opening it binds the projection"
    );
    assert!(
        !dir.path().join(RENAME_RECORD).exists(),
        "the finished rename leaves no record"
    );
}

#[test]
fn a_rename_recorded_but_never_moved_leaves_the_profile_alone() {
    let dir = tempfile::tempdir().unwrap();
    let library = Library::open(dir.path()).unwrap();
    let work = library.create_profile("work").unwrap();
    owned_projection(&work.path, ordinary(&work.path));
    // The record is written, then the process stops before `fs::rename`.
    library.record_rename("work", "office").unwrap();
    Library::open(&work.path).unwrap();
    assert_eq!(
        claimed(&work.path),
        ordinary(&work.path).to_string_lossy(),
        "the folder never moved, so its projection stays"
    );
    // The next locked change resolves the record instead of letting it outlive its move.
    library.rename_profile("work", "office").unwrap();
    let office = library.profile_path("office").unwrap();
    assert_eq!(
        claimed(&office),
        ordinary(&fs::canonicalize(&office).unwrap()).to_string_lossy()
    );
    assert!(
        !dir.path().join(RENAME_RECORD).exists(),
        "a finished rename leaves no record"
    );
}

#[test]
fn an_open_never_clears_a_record_that_names_another_profile() {
    let dir = tempfile::tempdir().unwrap();
    let library = Library::open(dir.path()).unwrap();
    let work = library.create_profile("work").unwrap();
    owned_projection(&work.path, ordinary(&work.path));
    // A rename in flight has recorded its destination but has not moved the folder yet. Opening
    // the source must not decide the move never landed while that rename may still be running.
    library.record_rename("work", "office").unwrap();
    Library::open(&work.path).unwrap();
    assert_eq!(claimed(&work.path), ordinary(&work.path).to_string_lossy());
    assert!(
        dir.path().join(RENAME_RECORD).exists(),
        "the record outlives an open that cannot judge it"
    );
}

#[test]
fn the_app_and_the_memory_host_compare_ordinary_paths() {
    // The rewrite is idempotent wherever it runs, and every form Windows hands back maps to the
    // path the host compares against.
    let cases = [
        (r"C:\Users\me\profiles\work", r"C:\Users\me\profiles\work"),
        (
            r"\\?\C:\Users\me\profiles\work",
            r"C:\Users\me\profiles\work",
        ),
        (r"\\?\C:\", r"C:\"),
        (r"\\?\C:", r"\\?\C:"),
        (r"\\?\C:/Users", r"\\?\C:/Users"),
        (r"\\?\Volume{abc}\profiles", r"\\?\Volume{abc}\profiles"),
        (
            r"\\?\UNC\server\share\profiles\work",
            r"\\server\share\profiles\work",
        ),
        (r"\\?\UNC\", r"\\"),
        ("work", "work"),
        ("/home/me/profiles/work", "/home/me/profiles/work"),
    ];
    for (raw, expected) in cases {
        assert_eq!(ordinary(Path::new(raw)), PathBuf::from(expected), "{raw}");
    }
}

#[test]
fn a_projection_with_the_wrong_markers_is_not_app_owned() {
    let dir = tempfile::tempdir().unwrap();
    let library = Library::open(dir.path()).unwrap();
    let work = library.create_profile("work").unwrap();
    // The app's id, another schema version: not a projection this app may point anywhere.
    rusqlite::Connection::open(work.path.join("state.db")).unwrap().execute_batch(&format!(
        "PRAGMA application_id={PROJECTION_APPLICATION_ID}; PRAGMA user_version={}; CREATE TABLE projection_owner (home TEXT NOT NULL); INSERT INTO projection_owner VALUES ('/elsewhere');",
        PROJECTION_VERSION + 1,
    )).unwrap();
    library.rename_profile("work", "office").unwrap();
    assert_eq!(
        claimed(&library.profile_path("office").unwrap()),
        "/elsewhere",
        "a file with the app's id and another schema version is not bound"
    );
    // The version, another id: likewise left for the host.
    let other = library.create_profile("other").unwrap();
    rusqlite::Connection::open(other.path.join("state.db")).unwrap().execute_batch(&format!(
        "PRAGMA application_id={}; PRAGMA user_version={PROJECTION_VERSION}; CREATE TABLE projection_owner (home TEXT NOT NULL); INSERT INTO projection_owner VALUES ('/elsewhere');",
        PROJECTION_APPLICATION_ID + 1,
    )).unwrap();
    library.rename_profile("other", "kept").unwrap();
    assert_eq!(
        claimed(&library.profile_path("kept").unwrap()),
        "/elsewhere",
        "a file with the version and another id is not bound"
    );
}

#[test]
fn clearing_a_rename_record_that_cannot_be_removed_is_an_error() {
    let dir = tempfile::tempdir().unwrap();
    // Nothing to clear is not an error, so a finished rename can be opened again.
    clear_rename_record(dir.path()).unwrap();
    // A record that cannot be removed is reported instead of being swallowed as "already gone".
    fs::create_dir(dir.path().join(RENAME_RECORD)).unwrap();
    assert!(
        clear_rename_record(dir.path()).is_err(),
        "a record that cannot be removed is an error"
    );
}

#[test]
fn a_record_that_names_no_valid_profile_is_dropped_without_binding() {
    let dir = tempfile::tempdir().unwrap();
    let library = Library::open(dir.path()).unwrap();
    let office = library.create_profile("office").unwrap();
    owned_projection(
        &office.path,
        dir.path().join("elsewhere").join("profiles").join("office"),
    );
    // A record this app never writes (a damaged or hand-edited file) must not drive a binding.
    fs::write(
        dir.path().join(RENAME_RECORD),
        r#"{"from":"../work","to":"office"}"#,
    )
    .unwrap();
    finish_recorded_rename(dir.path(), |_| true).unwrap();
    assert_eq!(
        claimed(&office.path),
        ordinary(&dir.path().join("elsewhere").join("profiles").join("office")).to_string_lossy(),
        "an invalid record binds nothing"
    );
    assert!(
        !dir.path().join(RENAME_RECORD).exists(),
        "an invalid record is dropped"
    );
}

#[test]
fn a_copy_whose_source_was_deleted_is_not_rebound_when_its_name_is_reused() {
    let dir = tempfile::tempdir().unwrap();
    let library = Library::open(dir.path()).unwrap();
    let work = library.create_profile("work").unwrap();
    owned_projection(&work.path, ordinary(&work.path));
    let copy = library.create_profile("copied").unwrap();
    owned_projection(&copy.path, ordinary(&work.path));
    fs::remove_dir_all(&work.path).unwrap();
    // No rename recorded this move, so the reused name says nothing about the copy.
    library.create_profile("work").unwrap();
    Library::open(&copy.path).unwrap();
    assert_eq!(
        claimed(&copy.path),
        ordinary(&work.path).to_string_lossy(),
        "only a recorded rename, never a reused name on its own, rebinds a projection"
    );
}

#[test]
fn an_open_leaves_the_record_of_a_rename_that_replaced_the_one_it_judged() {
    let dir = tempfile::tempdir().unwrap();
    let library = Library::open(dir.path()).unwrap();
    // Office moved off `work` and stopped before binding, so opening Office has a record to finish:
    // this is the record that opener reads before it reaches the registry lock.
    let work = library.create_profile("work").unwrap();
    owned_projection(&work.path, ordinary(&work.path));
    library.record_rename("work", "office").unwrap();
    let office = library.profile_path("office").unwrap();
    fs::rename(&work.path, &office).unwrap();
    let judged = RenameRecord {
        from: "work".into(),
        to: "office".into(),
    };
    // A locked mutation finishes that repair and then starts `studio` -> `lab`, which stops after
    // its move: the shared record now names Lab, and nothing else explains the move.
    finish_recorded_rename(dir.path(), |_| true).unwrap();
    let studio = library.create_profile("studio").unwrap();
    owned_projection(&studio.path, ordinary(&studio.path));
    library.record_rename("studio", "lab").unwrap();
    let lab = library.profile_path("lab").unwrap();
    fs::rename(&studio.path, &lab).unwrap();
    assert_eq!(
        claimed(&lab),
        ordinary(&studio.path).to_string_lossy(),
        "the moved folder still names the name it left"
    );
    // The older opener now clears what it judged, which is no longer there.
    clear_judged_rename_record(dir.path(), &judged).unwrap();
    assert!(
        dir.path().join(RENAME_RECORD).is_file(),
        "an older recovery never removes a newer rename's record"
    );
    // Reusing Studio finishes the newer rename, so Lab's projection follows the folder that exists.
    library.create_profile("studio").unwrap();
    assert_eq!(
        claimed(&lab),
        ordinary(&fs::canonicalize(&lab).unwrap()).to_string_lossy(),
        "the newer repair survived the older opener"
    );
    assert!(
        !dir.path().join(RENAME_RECORD).exists(),
        "the finished rename leaves no record"
    );
    Library::open(&lab).unwrap();
    assert_eq!(
        claimed(&lab),
        ordinary(&fs::canonicalize(&lab).unwrap()).to_string_lossy(),
        "Lab stays usable"
    );
}

#[test]
fn a_soul_that_cannot_be_read_is_an_error_not_an_empty_one() {
    let dir = tempfile::tempdir().unwrap();
    let library = Library::open(dir.path()).unwrap();
    let work = library.create_profile("work").unwrap();
    fs::create_dir(work.path.join("SOUL.md")).unwrap();
    let error = library.profile_soul_snapshot("work").unwrap_err();
    assert!(
        format!("{error:#}").contains("Could not read"),
        "an unreadable SOUL is reported, not shown empty: {error:#}"
    );
}

#[test]
fn healthy_opens_skip_the_lock_but_initialization_and_repair_take_it() {
    let dir = tempfile::tempdir().unwrap();
    let library = Library::open(dir.path()).unwrap();
    let work = library.create_profile("work").unwrap();
    owned_projection(&work.path, ordinary(&work.path));
    let opened = Library::open(&work.path).unwrap();
    let chat = opened.create_session(None, Some("Completed chat")).unwrap();
    let mut history = mercury_engine::History::default();
    history.turns.push(mercury_engine::Turn {
        message_times: vec![],
        prompt: "Summarize these notes".into(),
        model: "fixture".into(),
        context: String::new(),
        attachments: vec![],
        entries: vec![],
        status: mercury_engine::Status::Complete,
    });
    crate::tests::save_history(&chat.directory, &history);
    assert!(
        opened
            .touch_session(&chat.id)
            .unwrap()
            .last_active
            .is_some()
    );
    let idle = opened.create_session(None, Some("Idle chat")).unwrap();
    let first = opened.create_bot("First", "", "", "").unwrap();
    let second = opened.create_bot("Second", "", "", "").unwrap();
    let group = opened
        .create_group("Team", &[first.name, second.name])
        .unwrap();
    let group_chat = opened.group_chat(&group.id).unwrap();
    fs::remove_file(dir.path().join("profiles.lock")).unwrap();
    fs::remove_file(work.path.join("library.lock")).unwrap();
    // Recorded activity, an idle chat and a registered group do not need repairs.
    let reopened = Library::open(&work.path).unwrap();
    assert!(
        !dir.path().join("profiles.lock").exists(),
        "a healthy open takes no lock"
    );
    assert!(
        !work.path.join("library.lock").exists(),
        "a healthy open does not enter the catalog writer"
    );
    assert_eq!(reopened.identity(), opened.identity());
    assert_eq!(reopened.session(&chat.id).unwrap().title, "Completed chat");
    assert_eq!(reopened.session(&idle.id).unwrap().title, "Idle chat");
    assert_eq!(
        reopened.session(&group_chat.id).unwrap().bot,
        group_chat.bot
    );
    assert_eq!(claimed(&work.path), ordinary(&work.path).to_string_lossy());
    // A record to finish makes the same open take it.
    library.record_rename("work", "office").unwrap();
    let office = library.profile_path("office").unwrap();
    fs::rename(&work.path, &office).unwrap();
    assert!(!dir.path().join("profiles.lock").exists());
    Library::open(&office).unwrap();
    assert!(
        dir.path().join("profiles.lock").exists(),
        "an open with a record to finish holds the registry lock"
    );
    assert_eq!(
        claimed(&office),
        ordinary(&fs::canonicalize(&office).unwrap()).to_string_lossy()
    );
    // A profile with no projection at all has nothing to repair either.
    let bare = library.create_profile("bare").unwrap().path;
    fs::remove_file(dir.path().join("profiles.lock")).unwrap();
    Library::open(&bare).unwrap();
    assert!(
        dir.path().join("profiles.lock").exists(),
        "initializing a bare profile takes the lock"
    );
    fs::remove_file(dir.path().join("profiles.lock")).unwrap();
    Library::open(&bare).unwrap();
    assert!(
        !dir.path().join("profiles.lock").exists(),
        "a profile with no projection takes no lock"
    );
}

#[test]
fn named_open_repairs_activity_and_session_deletion_independently() {
    let dir = tempfile::tempdir().unwrap();
    let library = Library::open(dir.path()).unwrap();
    let work = library.create_profile("work").unwrap();
    let opened = Library::open(&work.path).unwrap();
    let lock = dir.path().join("profiles.lock");

    opened
        .with_catalog(true, |catalog| {
            catalog.activity_migrated = false;
            assert!(catalog.pending_deletion.is_empty());
            Ok(())
        })
        .unwrap();
    fs::remove_file(&lock).unwrap();
    let reopened = Library::open(&work.path).unwrap();
    assert!(
        lock.is_file(),
        "an unfinished activity migration takes the registry lock"
    );
    assert!(
        reopened
            .with_catalog(false, |catalog| Ok(catalog.activity_migrated))
            .unwrap()
    );

    let chat = reopened
        .create_session(None, Some("Archived chat"))
        .unwrap();
    // The catalog commit finished before the process could remove the session files.
    reopened
        .with_catalog(true, |catalog| {
            assert!(catalog.activity_migrated);
            catalog.active_session = None;
            catalog.sessions.retain(|record| record.id != chat.id);
            catalog.pending_deletion.push(chat.id.clone());
            Ok(())
        })
        .unwrap();
    assert!(chat.directory.is_dir());
    fs::remove_file(&lock).unwrap();
    let recovered = Library::open(&work.path).unwrap();
    assert!(
        lock.is_file(),
        "a pending session deletion takes the registry lock"
    );
    assert!(!chat.directory.exists());
    assert!(
        recovered
            .with_catalog(false, |catalog| Ok(catalog.pending_deletion.is_empty()))
            .unwrap()
    );
}

#[test]
fn a_registry_lock_must_be_a_regular_file() {
    // A lock that is not a regular file is refused, not opened.
    let hostile = tempfile::tempdir().unwrap();
    fs::create_dir(hostile.path().join("profiles.lock")).unwrap();
    let error = Library::open(hostile.path())
        .unwrap()
        .lock_profiles()
        .unwrap_err();
    assert_eq!(error.to_string(), "Profile lock must be a regular file");
}

#[test]
fn a_cleanup_keeps_a_record_for_the_same_source_and_another_destination() {
    let dir = tempfile::tempdir().unwrap();
    let library = Library::open(dir.path()).unwrap();
    library.create_profile("work").unwrap();
    // The record a pass read was `work` -> `office`; the file now reads `work` -> `home`, another
    // rename of the same profile, so it is a different record and must survive.
    write_rename_record(dir.path(), "work", "office").unwrap();
    let judged = RenameRecord {
        from: "work".into(),
        to: "office".into(),
    };
    write_rename_record(dir.path(), "work", "home").unwrap();
    clear_judged_rename_record(dir.path(), &judged).unwrap();
    assert!(
        dir.path().join(RENAME_RECORD).is_file(),
        "another destination is another record"
    );
    // The record this pass read is the one it clears.
    let judged = RenameRecord {
        from: "work".into(),
        to: "home".into(),
    };
    clear_judged_rename_record(dir.path(), &judged).unwrap();
    assert!(
        !dir.path().join(RENAME_RECORD).exists(),
        "the record that was read is cleared"
    );
}

#[test]
fn an_open_handed_the_registry_lock_takes_no_other() {
    let dir = tempfile::tempdir().unwrap();
    let library = Library::open(dir.path()).unwrap();
    let work = library.create_profile("work").unwrap();
    owned_projection(&work.path, ordinary(&work.path));
    library.record_rename("work", "office").unwrap();
    let office = library.profile_path("office").unwrap();
    fs::rename(&work.path, &office).unwrap();
    fs::remove_file(dir.path().join("profiles.lock")).unwrap();
    // An export hands the registry lock it holds to the open it makes, so the recovery uses that
    // lock and takes no second one: an open never waits for a lock its own caller holds.
    let held = tempfile::tempfile().unwrap();
    Library::open_holding(&office, Some(&held)).unwrap();
    assert!(
        !dir.path().join("profiles.lock").exists(),
        "an open handed a lock takes none"
    );
    assert_eq!(
        claimed(&office),
        ordinary(&fs::canonicalize(&office).unwrap()).to_string_lossy(),
        "the recovery still binds the projection"
    );
    assert!(
        !dir.path().join(RENAME_RECORD).exists(),
        "the finished rename leaves no record"
    );
}

#[test]
fn an_open_clears_a_record_left_after_its_bind() {
    let dir = tempfile::tempdir().unwrap();
    let library = Library::open(dir.path()).unwrap();
    let work = library.create_profile("work").unwrap();
    owned_projection(&work.path, ordinary(&work.path));
    library.record_rename("work", "office").unwrap();
    let office = library.profile_path("office").unwrap();
    fs::rename(&work.path, &office).unwrap();
    // The move ran and the projection was bound, then the process stopped before the record went.
    bind_projection(&office).unwrap();
    assert_eq!(
        claimed(&office),
        ordinary(&fs::canonicalize(&office).unwrap()).to_string_lossy()
    );
    assert!(
        dir.path().join(RENAME_RECORD).is_file(),
        "the record outlived its bind"
    );
    // Nothing is left to bind, but the record still has to go: a later rename must not inherit it.
    Library::open(&office).unwrap();
    assert!(
        !dir.path().join(RENAME_RECORD).exists(),
        "an open clears the record of a bind that already ran"
    );
}

#[test]
fn a_stale_plugin_save_after_deletion_does_not_recreate_the_profile() {
    let dir = tempfile::tempdir().unwrap();
    let library = Library::open(dir.path()).unwrap();
    let work = library.create_profile("work").unwrap().path;
    assert!(
        work.join(mercury_engine::profile_home::IDENTITY_FILE)
            .is_file(),
        "creation records the profile's identity"
    );
    // The window that opened the profile before it was deleted elsewhere.
    let window = Library::open(&work).unwrap();
    library.delete_profile("work").unwrap();
    let empty = serde_json::Map::new();
    let error = window
        .set_plugin_config("kit", &empty)
        .expect_err("a deleted profile refuses a stale save");
    assert!(
        format!("{error:#}").contains("no longer exists"),
        "{error:#}"
    );
    assert!(
        !work.exists(),
        "a stale plugin save must not recreate a deleted profile"
    );
}

#[test]
fn a_stale_soul_edit_after_a_rename_does_not_recreate_the_old_name() {
    let dir = tempfile::tempdir().unwrap();
    let library = Library::open(dir.path()).unwrap();
    let work = library.create_profile("work").unwrap().path;
    let (_, identity) = library.profile_soul_snapshot("work").unwrap();
    library.rename_profile("work", "office").unwrap();
    let error = library
        .set_profile_soul("work", "stale persona", identity.as_deref())
        .expect_err("a renamed profile refuses a stale SOUL edit");
    assert!(
        format!("{error:#}").contains("no longer exists"),
        "{error:#}"
    );
    assert!(
        !work.exists(),
        "a stale SOUL edit must not recreate the old folder"
    );
    assert!(
        !library.profile_soul("office").unwrap().contains("stale"),
        "the renamed profile keeps its own SOUL"
    );
}

#[test]
fn a_recreated_name_is_not_the_profile_a_stale_editor_opened() {
    let dir = tempfile::tempdir().unwrap();
    let library = Library::open(dir.path()).unwrap();
    let work = library.create_profile("work").unwrap().path;
    let (_, identity) = library.profile_soul_snapshot("work").unwrap();
    let window = Library::open(&work).unwrap();
    library
        .set_profile_soul("work", "the first profile", window.identity())
        .unwrap();
    library.delete_profile("work").unwrap();
    library.create_profile("work").unwrap();
    assert_ne!(
        library.profile_soul_snapshot("work").unwrap().1,
        identity,
        "a created profile is a new profile"
    );
    let error = library
        .set_profile_soul("work", "stale persona", identity.as_deref())
        .expect_err("a recreated name refuses a stale SOUL edit");
    assert!(format!("{error:#}").contains("created again"), "{error:#}");
    assert_eq!(
        library.profile_soul("work").unwrap(),
        "",
        "the replacement keeps its own SOUL"
    );
    let error = window
        .set_plugin_config("kit", &serde_json::Map::new())
        .expect_err("a recreated name refuses a stale plugin save");
    assert!(format!("{error:#}").contains("created again"), "{error:#}");
    assert!(
        !work.join("plugin-data").exists(),
        "the replacement's plugin data is untouched"
    );
}

#[test]
fn an_imported_profile_is_not_the_one_an_archive_was_exported_from() {
    let dir = tempfile::tempdir().unwrap();
    let library = Library::open(dir.path()).unwrap();
    library.create_profile("work").unwrap();
    let (_, identity) = library.profile_soul_snapshot("work").unwrap();
    library
        .set_profile_soul("work", "the exported profile", None)
        .unwrap();
    let archive = dir.path().join("work.tar.gz");
    library.export_profile("work", &archive).unwrap();
    library.delete_profile("work").unwrap();
    library.import_profile(&archive).unwrap();
    let error = library
        .set_profile_soul("work", "stale persona", identity.as_deref())
        .expect_err("the restored profile is a new profile");
    assert!(format!("{error:#}").contains("created again"), "{error:#}");
    assert_eq!(
        library.profile_soul("work").unwrap(),
        "the exported profile"
    );
}

#[test]
fn a_soul_read_error_is_not_treated_as_a_missing_file() {
    let dir = tempfile::tempdir().unwrap();
    let library = Library::open(dir.path()).unwrap();
    let work = library.create_profile("work").unwrap().path;
    let soul = work.join("SOUL.md");
    assert!(library.profile_soul_snapshot("work").unwrap().0.is_empty());
    fs::create_dir(&soul).unwrap();

    let error = library.profile_soul_snapshot("work").unwrap_err();
    assert_eq!(
        error.to_string(),
        format!("Could not read {}", soul.display())
    );
    assert_ne!(
        error.downcast_ref::<std::io::Error>().unwrap().kind(),
        std::io::ErrorKind::NotFound
    );
}

#[test]
fn a_current_profile_saves_its_soul_and_plugin_settings() {
    let dir = tempfile::tempdir().unwrap();
    let library = Library::open(dir.path()).unwrap();
    let work = library.create_profile("work").unwrap().path;
    let window = Library::open(&work).unwrap();
    library
        .set_profile_soul("work", "You are focused.", window.identity())
        .unwrap();
    assert_eq!(library.profile_soul("work").unwrap(), "You are focused.");
    let values = serde_json::json!({"volume":"quiet"})
        .as_object()
        .unwrap()
        .clone();
    window.set_plugin_config("kit", &values).unwrap();
    assert_eq!(mercury_engine::plugins::config(&work, "kit"), values);
    let form = std::collections::BTreeMap::from([("volume".into(), "loud".into())]);
    window
        .save_plugin_config_form("kit", &form, &Default::default())
        .unwrap();
    assert_eq!(
        mercury_engine::plugins::config(&work, "kit")["volume"],
        "loud"
    );
    // The default profile's home is the library root: nothing retires it, and a first run creates it.
    let default = Library::open(dir.path()).unwrap();
    default
        .set_profile_soul("default", "root persona", None)
        .unwrap();
    assert_eq!(default.profile_soul("default").unwrap(), "root persona");
    assert!(default.identity().is_none() && window.identity().is_some());
}

#[test]
fn opening_a_retired_profile_does_not_create_it_again() {
    let dir = tempfile::tempdir().unwrap();
    let library = Library::open(dir.path()).unwrap();
    let work = library.create_profile("work").unwrap().path;
    library.delete_profile("work").unwrap();
    let error = Library::open(&work).expect_err("a retired profile is not recreated by an open");
    assert!(
        format!("{error:#}").contains("no longer exists"),
        "{error:#}"
    );
    assert!(
        !work.exists(),
        "an open must not put a retired profile back in the registry"
    );
    // A named folder no registry manages (a first run pointed straight at one) still opens.
    let loose = dir.path().join("elsewhere/profiles/agent");
    Library::open(&loose).unwrap();
    assert!(loose.is_dir());
}
