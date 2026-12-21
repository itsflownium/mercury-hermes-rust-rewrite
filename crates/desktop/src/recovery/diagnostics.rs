//! Only fixed fields reach the report or clipboard. Panic payloads, thread names,
//! paths, connection settings, and logs may all contain private data.
use crate::updates;
use serde::Serialize;
use std::{
    env::consts::{ARCH, OS},
    panic,
    path::Path,
    time::SystemTime,
};

const REPORT: &str = "desktop-last-panic.json";

#[derive(Serialize)]
struct Report<'a> {
    version: &'a str,
    os: &'static str,
    arch: &'static str,
    pid: u32,
    unix_seconds: Option<u64>,
    source: Option<&'a str>,
    line: Option<u32>,
    column: Option<u32>,
}

fn basename(path: &str) -> Option<&str> {
    let file = path.rsplit(['/', '\\']).next()?;
    let stem = file.strip_suffix(".rs")?;
    (!stem.is_empty()
        && stem.len() <= 96
        && stem
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-')))
    .then_some(file)
}

/// Called once by the primary executable, outside the Iced event loop. Even a
/// caught panic runs this hook, so leave the running and recovery records alone.
pub(crate) fn install(root: &Path) {
    let root = root.to_owned();
    let version = updates::current();
    let previous = panic::take_hook();
    panic::set_hook(Box::new(move |info| {
        let site = info.location();
        let record = Report {
            version: &version,
            os: OS,
            arch: ARCH,
            pid: std::process::id(),
            unix_seconds: SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .ok()
                .map(|d| d.as_secs()),
            source: site.and_then(|at| basename(at.file())),
            line: site.map(|at| at.line()),
            column: site.map(|at| at.column()),
        };
        let _ = super::write(&root, REPORT, &record);
        previous(info);
    }));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_report_keeps_only_the_rust_source_basename() {
        assert_eq!(basename(r"C:\private\project\src\main.rs"), Some("main.rs"));
        assert_eq!(
            basename("/private/project/some_module.rs"),
            Some("some_module.rs")
        );
        for value in [
            "",
            ".rs",
            "a b.rs",
            "key=private.rs",
            "lib.rs\n",
            "file.txt",
        ] {
            assert_eq!(basename(value), None);
        }
    }

    #[test]
    fn a_caught_panic_leaves_one_content_free_report_and_chains_the_hook() {
        crate::interaction_tests::isolated_ui_test(|| {
            use std::sync::{
                Arc,
                atomic::{AtomicUsize, Ordering},
            };
            let home = tempfile::tempdir().unwrap();
            let report = home.path().join(REPORT);
            std::fs::write(&report, "untrusted profile data").unwrap();
            let previous = panic::take_hook();
            let count = Arc::new(AtomicUsize::new(0));
            let seen = count.clone();
            panic::set_hook(Box::new(move |_| {
                seen.fetch_add(1, Ordering::SeqCst);
            }));
            install(home.path());
            let caught = panic::catch_unwind(|| panic!("private input canary"));
            panic::set_hook(previous);
            assert!(caught.is_err());
            assert_eq!(count.load(Ordering::SeqCst), 1);
            assert_eq!(std::fs::read_dir(home.path()).unwrap().count(), 1);
            let raw = std::fs::read_to_string(report).unwrap();
            assert!(raw.len() < 512);
            assert!(!raw.contains("private input") && !raw.contains("untrusted"));
            assert!(!raw.contains(['/', '\\']));
            let value: serde_json::Value = serde_json::from_str(&raw).unwrap();
            assert_eq!(value["version"], updates::current());
            assert_eq!(value["source"], "diagnostics.rs");
            assert!(value["line"].as_u64().is_some_and(|n| n > 0));
            assert_eq!(value["pid"], std::process::id());
        });
    }
}
