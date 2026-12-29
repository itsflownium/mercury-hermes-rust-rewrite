use super::*;
use crate::{
    CATALOG_LOCK_NANOS, DIRECTORY_CHECKS, SessionSource, atomic_json,
    catalog_snapshot::CATALOG_READS,
};
use std::{
    fs,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

fn reset_probe_stats() {
    CATALOG_READS.set(0);
    DIRECTORY_CHECKS.set(0);
    CATALOG_LOCK_NANOS.set(0);
}

fn probe_stats() -> (usize, usize, u128) {
    (
        CATALOG_READS.get(),
        DIRECTORY_CHECKS.get(),
        CATALOG_LOCK_NANOS.get(),
    )
}

fn rename_and_advance(from: &Path, to: &Path, sessions: &Path) {
    let before = directory_stamp(sessions).unwrap();
    fs::rename(from, to).unwrap();
    if directory_stamp(sessions).unwrap() == before {
        fs::rename(to, from).unwrap();
        std::thread::sleep(Duration::from_millis(1_100));
        fs::rename(from, to).unwrap();
    }
    assert_ne!(
        directory_stamp(sessions).unwrap(),
        before,
        "the filesystem did not advance the sessions directory stamp"
    );
}

fn move_database(root: &Path, parked: &Path) -> Vec<(PathBuf, PathBuf)> {
    fs::create_dir_all(parked).unwrap();
    ["mercury.db", "mercury.db-wal", "mercury.db-shm"]
        .into_iter()
        .map(|name| root.join(name))
        .filter(|path| path.exists())
        .map(|path| {
            let destination = parked.join(path.file_name().unwrap());
            fs::rename(&path, &destination).unwrap();
            (path, destination)
        })
        .collect()
}

#[test]
fn unchanged_library_skips_catalog_reads_and_directory_checks() {
    let temporary = tempfile::tempdir().unwrap();
    let library = Library::open(temporary.path()).unwrap();
    for title in ["One", "Two", "Three"] {
        library.create_session(None, Some(title)).unwrap();
    }
    let mut probe = StorageProbe::default();
    reset_probe_stats();
    probe.check(&library).unwrap();
    let (reads, checks, lock) = probe_stats();
    assert_eq!(reads, 1);
    assert_eq!(checks, 3);
    assert!(lock > 0, "the first validation takes the catalog lock");

    reset_probe_stats();
    probe.check(&library).unwrap();
    let (reads, checks, lock) = probe_stats();
    assert_eq!((reads, checks, lock), (0, 0, 0));
}

#[test]
fn external_catalog_change_revalidates_once() {
    let temporary = tempfile::tempdir().unwrap();
    let library = Library::open(temporary.path()).unwrap();
    let mut probe = StorageProbe::default();
    probe.check(&library).unwrap();

    let other = Library::open(temporary.path()).unwrap();
    other.create_session(None, Some("External")).unwrap();
    reset_probe_stats();
    probe.check(&library).unwrap();
    let (reads, checks, _) = probe_stats();
    assert_eq!(reads, 1);
    assert_eq!(checks, 1);

    reset_probe_stats();
    probe.check(&library).unwrap();
    assert_eq!(probe_stats().0, 0);
}

#[test]
fn external_directory_change_revalidates_and_reports_the_damaged_chat() {
    let temporary = tempfile::tempdir().unwrap();
    let library = Library::open(temporary.path()).unwrap();
    let chat = library.create_session(None, Some("Chat")).unwrap();
    let mut probe = StorageProbe::default();
    probe.check(&library).unwrap();

    let sessions = library.root().join("sessions");
    let parked = temporary.path().join("parked-chat");
    rename_and_advance(&chat.directory, &parked, &sessions);
    reset_probe_stats();
    probe.check(&library).unwrap();
    let (reads, checks, _) = probe_stats();
    assert_eq!(reads, 1);
    assert_eq!(checks, 1);
    let error = format!("{:#}", library.session(&chat.id).unwrap_err());
    assert!(error.contains("missing or damaged"), "{error}");

    rename_and_advance(&parked, &chat.directory, &sessions);
    reset_probe_stats();
    probe.check(&library).unwrap();
    let (reads, checks, _) = probe_stats();
    assert_eq!(reads, 1);
    assert_eq!(checks, 1);
    assert_eq!(library.session(&chat.id).unwrap().id, chat.id);
}

#[test]
fn unreadable_store_fails_and_repair_revalidates_even_with_the_previous_mark() {
    let temporary = tempfile::tempdir().unwrap();
    let library = Library::open(temporary.path()).unwrap();
    let chat = library.create_session(None, Some("Chat")).unwrap();
    let mut probe = StorageProbe::default();
    probe.check(&library).unwrap();

    let parked = temporary.path().join("parked-db");
    let moved = move_database(library.root(), &parked);
    assert!(probe.check(&library).is_err());
    assert!(
        !library.root().join("mercury.db").exists(),
        "a failed probe must not create an empty database"
    );
    for (path, destination) in moved {
        fs::rename(destination, path).unwrap();
    }
    reset_probe_stats();
    probe.check(&library).unwrap();
    let (reads, checks, _) = probe_stats();
    assert_eq!(reads, 1, "a failed probe must not trust the previous mark");
    assert_eq!(checks, 1);
    assert_eq!(library.session(&chat.id).unwrap().id, chat.id);
}

#[test]
fn damaged_catalog_reports_failure_and_recovers_after_repair() {
    let temporary = tempfile::tempdir().unwrap();
    let library = Library::open(temporary.path()).unwrap();
    let chat = library.create_session(None, Some("Chat")).unwrap();
    let mut probe = StorageProbe::default();
    probe.check(&library).unwrap();

    let connection = rusqlite::Connection::open(library.root().join("mercury.db")).unwrap();
    let (body, revision): (String, i64) = connection
        .query_row(
            "SELECT body, revision FROM documents WHERE name = 'catalog'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    connection
        .execute(
            "UPDATE documents SET body = '{', revision = revision + 1 WHERE name = 'catalog'",
            [],
        )
        .unwrap();
    drop(connection);
    assert!(probe.check(&library).is_err());

    let connection = rusqlite::Connection::open(library.root().join("mercury.db")).unwrap();
    connection
        .execute(
            "UPDATE documents SET body = ?1, revision = ?2 WHERE name = 'catalog'",
            rusqlite::params![body, revision + 2],
        )
        .unwrap();
    drop(connection);
    reset_probe_stats();
    probe.check(&library).unwrap();
    assert_eq!(probe_stats().0, 1);
    assert_eq!(library.session(&chat.id).unwrap().id, chat.id);
}

#[test]
fn missing_sessions_directory_and_unusable_lock_file_are_reported_and_recovered() {
    let temporary = tempfile::tempdir().unwrap();
    let library = Library::open(temporary.path()).unwrap();
    library.create_session(None, Some("Chat")).unwrap();
    let mut probe = StorageProbe::default();
    probe.check(&library).unwrap();

    let sessions = library.root().join("sessions");
    let parked = temporary.path().join("parked-sessions");
    fs::rename(&sessions, &parked).unwrap();
    assert!(probe.check(&library).is_err());
    fs::write(&sessions, "not a directory").unwrap();
    assert!(probe.check(&library).is_err());
    fs::remove_file(&sessions).unwrap();
    fs::rename(&parked, &sessions).unwrap();
    reset_probe_stats();
    probe.check(&library).unwrap();
    assert_eq!(probe_stats().0, 1);

    let lock = library.root().join("library.lock");
    fs::remove_file(&lock).unwrap();
    fs::create_dir(&lock).unwrap();
    assert!(probe.check(&library).is_err());
    fs::remove_dir(&lock).unwrap();
    reset_probe_stats();
    probe.check(&library).unwrap();
    assert_eq!(probe_stats().0, 1);
}

#[test]
fn validation_rejects_a_catalog_that_disappeared() {
    let temporary = tempfile::tempdir().unwrap();
    let library = Library::open(temporary.path()).unwrap();
    library.create_session(None, Some("Chat")).unwrap();
    let connection = rusqlite::Connection::open(library.root().join("mercury.db")).unwrap();
    connection.execute("DELETE FROM documents WHERE name = 'catalog'", []).unwrap();
    drop(connection);
    let mut probe = StorageProbe::default();
    assert!(library.validate_storage().is_err());
    assert!(probe.check(&library).is_err());
}

#[test]
fn legacy_catalog_fallback_is_bounded_and_detects_file_changes() {
    let temporary = tempfile::tempdir().unwrap();
    let library = Library::open(temporary.path()).unwrap();
    library.create_session(None, Some("Chat")).unwrap();
    let mut probe = StorageProbe::default();
    probe.check(&library).unwrap();

    let file = library.root().join("library.json");
    let mut catalog = crate::tests::catalog_as_file(library.root());
    atomic_json(&file, &catalog).unwrap();
    reset_probe_stats();
    probe.check(&library).unwrap();
    assert_eq!(probe_stats().0, 1);

    reset_probe_stats();
    probe.check(&library).unwrap();
    assert_eq!(probe_stats().0, 0);

    catalog["sessions"][0]["title"] = serde_json::json!("Renamed externally");
    let before = fs::metadata(&file).unwrap().modified().unwrap();
    atomic_json(&file, &catalog).unwrap();
    if fs::metadata(&file).unwrap().modified().unwrap() == before {
        std::thread::sleep(Duration::from_millis(1_100));
        atomic_json(&file, &catalog).unwrap();
    }
    reset_probe_stats();
    probe.check(&library).unwrap();
    assert_eq!(probe_stats().0, 1);

    fs::remove_file(&file).unwrap();
    assert!(probe.check(&library).is_err());
}

#[test]
#[ignore = "manual readiness probe benchmark"]
fn compare_readiness_store_probe() {
    use std::hint::black_box;

    for count in [1usize, 100, 500] {
        let temporary = tempfile::tempdir().unwrap();
        let library = Library::open(temporary.path()).unwrap();
        library
            .with_catalog(true, |catalog| {
                for _ in 0..count {
                    let row = library.new_record(None, Some("Chat"), SessionSource::Native);
                    fs::create_dir(library.root().join("sessions").join(&row.id))?;
                    catalog.sessions.push(row);
                }
                Ok(())
            })
            .unwrap();

        reset_probe_stats();
        let started = Instant::now();
        black_box(library.projects().unwrap());
        let old_latency = started.elapsed();
        let (old_reads, old_checks, old_lock) = probe_stats();

        let mut probe = StorageProbe::default();
        reset_probe_stats();
        let started = Instant::now();
        probe.check(&library).unwrap();
        let initial_latency = started.elapsed();
        let (initial_reads, initial_checks, initial_lock) = probe_stats();

        let mut routine_latencies = Vec::new();
        let mut routine_stats = (0, 0, 0);
        for _ in 0..5 {
            reset_probe_stats();
            let started = Instant::now();
            probe.check(&library).unwrap();
            routine_latencies.push(started.elapsed());
            routine_stats = probe_stats();
        }
        routine_latencies.sort_unstable();
        let routine_median = routine_latencies[routine_latencies.len() / 2];

        let started = Instant::now();
        black_box(fs2::available_space(library.root()).unwrap());
        let disk_latency = started.elapsed();

        eprintln!(
            "{count} chats: projects() reads={old_reads} checks={old_checks} lock={:.3} ms latency={:.3} ms; initial probe reads={initial_reads} checks={initial_checks} lock={:.3} ms latency={:.3} ms; routine probe reads={} checks={} lock={:.3} ms median latency={:.3} ms; available_space={:.3} ms",
            old_lock as f64 / 1e6,
            old_latency.as_secs_f64() * 1e3,
            initial_lock as f64 / 1e6,
            initial_latency.as_secs_f64() * 1e3,
            routine_stats.0,
            routine_stats.1,
            routine_stats.2 as f64 / 1e6,
            routine_median.as_secs_f64() * 1e3,
            disk_latency.as_secs_f64() * 1e3,
        );
    }
}
