use super::*;
use crate::Library;
use std::path::{Path, PathBuf};

const JOB: &str = r#"{"jobs":[{"id":"daily","name":"Daily","prompt":"Summarize","schedule":{"kind":"interval","minutes":1440,"display":"every day"},"enabled":true}]}"#;
const SECRET: &str = "fixture-value-never-reported";

fn write_files(root: &Path, files: &[(&str, &str)]) {
    for (path, body) in files {
        let file = root.join(path);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(&file, body).unwrap();
    }
}

/// One authored distribution, with the installer's own data mixed in: a credential store at the
/// root and another inside a skill folder, plus a user-data root and a file the manifest does not
/// own.
fn authored(root: &Path) {
    write_files(
        root,
        &[
            (
                "distribution.yaml",
                "name: research-agent\nversion: 1.0.0\ndescription: Research agent\nauthor: Ada\nsource: /srv/research\n",
            ),
            ("SOUL.md", "You research carefully.\n"),
            ("config.yaml", "model: one\n"),
            ("mcp.json", "{}\n"),
            ("notes.txt", "not authored\n"),
            (
                "skills/arxiv/SKILL.md",
                "---\nname: arxiv\n---\nSearch papers.\n",
            ),
            ("skills/arxiv/references/guide.md", "guide\n"),
            (".env", &format!("OPENAI_API_KEY={SECRET}\n")),
            ("skills/arxiv/.env", &format!("SHARED_SECRET={SECRET}\n")),
            ("memories/MEMORY.md", "installer memory\n"),
            ("cron/jobs.json", JOB),
            ("cron/locks/daily.lock", "runtime state\n"),
        ],
    );
}

fn directory(parent: &Path, name: &str) -> PathBuf {
    let root = parent.join(name);
    fs::create_dir_all(&root).unwrap();
    root
}

fn manifest(name: &str) -> String {
    format!("name: {name}\nversion: 1.0.0\n")
}

const FULL: &str = r#"name: research-agent
version: 2.1.0
description: Research
hermes_requires: ">=0.12.0"
author: Ada
license: MIT
env_requires:
  - name: OPENAI_API_KEY
    description: Model access
  - name: SERPAPI_KEY
    required: false
    default: ""
distribution_owned:
  - SOUL.md
  - skills/research/
"#;

#[test]
fn a_manifest_reads_its_declared_fields_and_the_defaults_it_inherits() {
    let full = Manifest::parse(FULL).unwrap();
    assert_eq!(
        (
            full.name.as_str(),
            full.version.as_str(),
            full.author.as_str(),
            full.license.as_str()
        ),
        ("research-agent", "2.1.0", "Ada", "MIT"),
        "declared fields"
    );
    assert_eq!(full.hermes_requires, ">=0.12.0");
    assert_eq!(
        full.env_requires,
        vec![
            EnvRequirement {
                name: "OPENAI_API_KEY".to_owned(),
                description: "Model access".to_owned(),
                required: true,
                default: None
            },
            EnvRequirement {
                name: "SERPAPI_KEY".to_owned(),
                description: String::new(),
                required: false,
                default: Some(String::new())
            },
        ],
        "environment requirements, a required entry by default"
    );
    assert_eq!(
        full.owned_roots(),
        vec!["SOUL.md".to_owned(), "skills/research".to_owned()]
    );

    let minimal = Manifest::parse("name: \"  lonely  \"\n").unwrap();
    assert_eq!(minimal.name, "lonely", "the name is trimmed");
    assert_eq!(
        minimal.version, "0.1.0",
        "a manifest without a version is version 0.1.0"
    );
    assert!(minimal.env_requires.is_empty() && minimal.distribution_owned.is_empty());
    assert!(minimal.source.is_empty() && minimal.installed_at.is_empty());
    assert_eq!(
        minimal.owned_roots(),
        DEFAULT_OWNED
            .iter()
            .map(|root| (*root).to_owned())
            .collect::<Vec<_>>(),
        "the inherited ownership list"
    );
}

#[test]
fn a_manifest_without_a_name_or_a_named_environment_entry_is_refused() {
    let unnamed = format!("{:#}", Manifest::parse("version: 1.0.0\n").unwrap_err());
    assert!(unnamed.contains("names no distribution"), "{unnamed}");
    let nameless_entry = format!(
        "{:#}",
        Manifest::parse("name: agent\nenv_requires:\n  - description: no name\n").unwrap_err()
    );
    assert!(
        nameless_entry.contains("env_requires entry with no name"),
        "{nameless_entry}"
    );
}

#[test]
fn a_manifest_round_trips_and_omits_an_empty_install_record() {
    let installed = Manifest::parse(
        "name: agent\nversion: 1.2.3\nsource: /srv/dist\ninstalled_at: 2026-01-02T03:04:05Z\n",
    )
    .unwrap();
    let body = serde_yaml::to_string(&installed).unwrap();
    assert_eq!(Manifest::parse(&body).unwrap(), installed);
    assert!(body.contains("source: /srv/dist"), "{body}");
    let fresh = Manifest::parse("name: agent\n").unwrap();
    let body = serde_yaml::to_string(&fresh).unwrap();
    assert!(
        !body.contains("source") && !body.contains("installed_at"),
        "an uninstalled manifest records neither: {body}"
    );
}

#[test]
fn a_declared_ownership_list_is_trimmed_and_a_blank_one_inherits_the_defaults() {
    let declared = Manifest::parse(
        "name: agent\ndistribution_owned:\n  - \" /skills/ \"\n  - \"\"\n  - SOUL.md\n",
    )
    .unwrap();
    assert_eq!(
        declared.owned_roots(),
        vec!["skills".to_owned(), "SOUL.md".to_owned()]
    );
    let inherited =
        Manifest::parse("name: agent\ndistribution_owned:\n  - \"  \"\n  - \"/\"\n").unwrap();
    assert_eq!(
        inherited.owned_roots(),
        DEFAULT_OWNED
            .iter()
            .map(|root| (*root).to_owned())
            .collect::<Vec<_>>()
    );
}

fn ownership_of(path: &str) -> Ownership {
    ownership(&path.split('/').map(str::to_owned).collect::<Vec<_>>())
}

#[test]
fn the_ownership_table_separates_authored_content_from_the_installers_own_data() {
    let rows = [
        ("SOUL.md", Ownership::Managed),
        ("mcp.json", Ownership::Managed),
        ("skills", Ownership::Managed),
        ("skills/arxiv", Ownership::Managed),
        ("skills/arxiv/SKILL.md", Ownership::Managed),
        ("config.yaml", Ownership::Overridden),
        ("cron", Ownership::Managed),
        ("cron/jobs.json", Ownership::Managed),
        ("cron/locks/daily.lock", Ownership::Preserved),
        ("skills/.usage.json", Ownership::Preserved),
        ("skills/arxiv/.env", Ownership::Preserved),
        ("skills/config.yaml", Ownership::Managed),
        ("memories/MEMORY.md", Ownership::Preserved),
        ("sessions/one.json", Ownership::Preserved),
        ("workspace/notes.md", Ownership::Preserved),
        ("plugin-data/state.json", Ownership::Preserved),
        (".env", Ownership::Preserved),
        ("auth.json", Ownership::Preserved),
        ("mercury.db-wal", Ownership::Preserved),
    ];
    for (path, expected) in rows {
        assert_eq!(ownership_of(path), expected, "{path}");
    }
}

#[test]
fn a_declared_root_cannot_leave_the_profile() {
    assert_eq!(
        parts_of("skills/research").unwrap(),
        vec!["skills".to_owned(), "research".to_owned()]
    );
    for refused in [
        "/etc/passwd",
        "C:\\outside",
        "../outside",
        "skills/../../outside",
    ] {
        let error = format!("{:#}", parts_of(refused).unwrap_err());
        assert!(
            error.contains("cannot leave the profile"),
            "{refused}: {error}"
        );
    }
    assert!(
        format!("{:#}", parts_of("").unwrap_err())
            .contains("A distribution-owned path is required")
    );
}

#[test]
fn a_source_is_a_repository_or_a_directory() {
    for repository in [
        "github.com/acme/bot",
        "github.com/acme/bot/",
        "https://github.com/acme/bot.git",
        "http://example.com/bot",
        "git@github.com:acme/bot.git",
        "ssh://git@example.com/bot",
        "git://example.com/bot",
        "file:///srv/bot",
        "bot.git",
    ] {
        assert!(is_git_source(repository), "{repository} names a repository");
    }
    for folder in [
        "/srv/bot",
        "../bot",
        "github.com/acme",
        "github.com/acme/bot/extra",
        "",
    ] {
        assert!(!is_git_source(folder), "{folder} names no repository");
    }
    assert_eq!(
        github_url("github.com/acme/bot/"),
        "https://github.com/acme/bot"
    );
    assert_eq!(
        github_url(" git@example.com:acme/bot.git "),
        "git@example.com:acme/bot.git"
    );
}

/// Moves the process to a directory for the length of a fixture and puts it back on drop.
struct CurrentDir(std::path::PathBuf);

impl CurrentDir {
    fn set(path: &Path) -> Self {
        let before = std::env::current_dir().unwrap();
        std::env::set_current_dir(path).unwrap();
        Self(before)
    }

    fn again(&mut self, path: &Path) {
        std::env::set_current_dir(path).unwrap();
    }
}

impl Drop for CurrentDir {
    fn drop(&mut self) {
        let _ = std::env::set_current_dir(&self.0);
    }
}

/// The source a directory install records: the canonical path, the way `durable` spells it.
fn installed_source(path: &Path) -> String {
    durable(&path.canonicalize().unwrap())
}

fn install(library: &Library, root: &Path) -> Report {
    library
        .install_distribution(&root.to_string_lossy(), None)
        .unwrap()
}

#[test]
fn an_install_copies_the_authored_paths_and_leaves_the_installers_data_alone() {
    let temporary = tempfile::tempdir().unwrap();
    let source = directory(temporary.path(), "source");
    authored(&source);
    let library = Library::open(temporary.path().join("library")).unwrap();

    let report = install(&library, &source);
    let home = library.profile_path("research-agent").unwrap();
    assert_eq!(
        (report.name.as_str(), report.version.as_str()),
        ("research-agent", "1.0.0")
    );
    assert_eq!(
        report.jobs,
        vec!["daily".to_owned()],
        "the shipped job is merged"
    );
    assert_eq!(
        fs::read_to_string(home.join("SOUL.md")).unwrap(),
        "You research carefully.\n"
    );
    assert_eq!(
        fs::read_to_string(home.join("config.yaml")).unwrap(),
        "model: one\n"
    );
    assert!(
        home.join("mcp.json").is_file() && home.join("skills/arxiv/references/guide.md").is_file()
    );
    assert_eq!(
        report.written,
        vec![
            "SOUL.md".to_owned(),
            "config.yaml".to_owned(),
            "mcp.json".to_owned(),
            "skills/arxiv/SKILL.md".to_owned(),
            "skills/arxiv/references/guide.md".to_owned(),
        ],
        "only the authored paths are written"
    );
    assert_eq!(
        report.excluded,
        vec![
            ".env".to_owned(),
            "cron/locks".to_owned(),
            "memories".to_owned(),
            "skills/arxiv/.env".to_owned()
        ],
        "credential stores and user data are reported as excluded"
    );
    assert!(
        !home.join(".env").exists() && !home.join("skills/arxiv/.env").exists(),
        "no credential store is written"
    );
    assert!(
        !home.join("memories").exists()
            && !home.join("notes.txt").exists()
            && !home.join("cron/locks").exists()
    );
    let serialized = serde_json::to_string(&report).unwrap();
    assert!(
        !serialized.contains(SECRET),
        "the report never carries a shipped value: {serialized}"
    );
    assert!(!serialized.contains("installer memory") && !serialized.contains("runtime state"));

    let recorded = library.distribution("research-agent").unwrap().unwrap();
    let expected = installed_source(&source);
    assert_eq!(
        (recorded.name.as_str(), recorded.source.as_str()),
        ("research-agent", expected.as_str())
    );
    assert!(
        recorded.installed_at.ends_with('Z') && recorded.installed_at.contains('T'),
        "{}",
        recorded.installed_at
    );
    let job: serde_json::Value =
        serde_json::from_slice(&fs::read(home.join("cron/jobs.json")).unwrap()).unwrap();
    assert_eq!(
        job["jobs"][0]["enabled"],
        serde_json::json!(false),
        "a shipped job arrives paused"
    );
    assert_eq!(job["jobs"][0]["state"], serde_json::json!("paused"));
}

#[test]
fn an_install_can_name_the_profile_itself() {
    let temporary = tempfile::tempdir().unwrap();
    let source = directory(temporary.path(), "source");
    authored(&source);
    let library = Library::open(temporary.path().join("library")).unwrap();

    let report = library
        .install_distribution(&source.to_string_lossy(), Some(" second-team "))
        .unwrap();
    assert_eq!(report.name, "second-team");
    assert_eq!(
        library.distribution("second-team").unwrap().unwrap().name,
        "second-team"
    );
    assert!(
        !library.profile_path("research-agent").unwrap().is_dir(),
        "the manifest name is not used as well"
    );

    let blank = library
        .install_distribution(&source.to_string_lossy(), Some("   "))
        .unwrap();
    assert_eq!(
        blank.name, "research-agent",
        "a blank name falls back to the manifest's"
    );
    assert!(
        library
            .profile_path("research-agent")
            .unwrap()
            .join("SOUL.md")
            .is_file()
    );
}

#[test]
fn an_install_refuses_a_source_without_a_manifest_and_a_profile_that_already_exists() {
    let temporary = tempfile::tempdir().unwrap();
    let bare = directory(temporary.path(), "bare");
    write_files(&bare, &[("SOUL.md", "no manifest here\n")]);
    let library = Library::open(temporary.path().join("library")).unwrap();
    let error = format!(
        "{:#}",
        library
            .install_distribution(&bare.to_string_lossy(), None)
            .unwrap_err()
    );
    assert!(error.contains("distribution.yaml"), "{error}");
    let missing = format!(
        "{:#}",
        library
            .install_distribution(&temporary.path().join("nowhere").to_string_lossy(), None)
            .unwrap_err()
    );
    assert!(missing.contains("No directory at"), "{missing}");
    for blank in ["", "   "] {
        let required = format!(
            "{:#}",
            library.install_distribution(blank, None).unwrap_err()
        );
        assert!(
            required.contains("A distribution source is required"),
            "{blank:?}: {required}"
        );
    }

    let source = directory(temporary.path(), "source");
    authored(&source);
    install(&library, &source);
    let again = format!(
        "{:#}",
        library
            .install_distribution(&source.to_string_lossy(), None)
            .unwrap_err()
    );
    assert!(
        again.contains("already exists; update it instead"),
        "{again}"
    );
    let invalid = format!(
        "{:#}",
        library
            .install_distribution(&source.to_string_lossy(), Some("Not A Name"))
            .unwrap_err()
    );
    assert!(invalid.contains("Invalid profile name"), "{invalid}");
    let default = format!(
        "{:#}",
        library
            .install_distribution(&source.to_string_lossy(), Some("default"))
            .unwrap_err()
    );
    assert!(default.contains("Invalid profile name"), "{default}");
}

/// Point `link` at `target`, so a fixture can ship one. A folder gets a directory symlink (a
/// junction where that is what the host allows without a privilege), a file a file symlink; `false`
/// when neither is possible, and the fixture then reports that it could not run instead of passing
/// quietly.
fn point_at(target: &Path, link: &Path) -> bool {
    let folder = target.is_dir();
    #[cfg(unix)]
    {
        let _ = folder;
        std::os::unix::fs::symlink(target, link).is_ok()
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::{symlink_dir, symlink_file};
        if !folder {
            return symlink_file(target, link).is_ok();
        }
        if symlink_dir(target, link).is_ok() {
            return true;
        }
        let target = target.to_string_lossy().replace('/', "\\");
        let link = link.to_string_lossy().replace('/', "\\");
        std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(&link)
            .arg(&target)
            .output()
            .is_ok_and(|output| output.status.success())
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = (target, link);
        false
    }
}

/// Remove a link the fixture made: a file symlink, or a directory junction on Windows.
/// A hard directory junction on Windows (`mklink /J`), a symlink elsewhere. `point_at` prefers
/// `symlink_dir`, which on a host with Developer Mode is a real symlink and reports as one; a
/// junction is the reparse point that `file_type().is_symlink()` may not report on Windows.
fn mount_point(target: &Path, link: &Path) -> bool {
    #[cfg(windows)]
    {
        let target = target.to_string_lossy().replace('/', "\\");
        let link = link.to_string_lossy().replace('/', "\\");
        std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(&link)
            .arg(&target)
            .output()
            .is_ok_and(|output| output.status.success())
    }
    #[cfg(not(windows))]
    {
        point_at(target, link)
    }
}

fn unlink(link: &Path) {
    if fs::remove_file(link).is_err() {
        fs::remove_dir(link).unwrap();
    }
}

#[test]
fn a_distribution_may_not_ship_a_link_inside_a_skill_folder() {
    let temporary = tempfile::tempdir().unwrap();
    let outside = directory(temporary.path(), "outside");
    write_files(&outside, &[("secret.txt", "outside\n")]);
    let source = directory(temporary.path(), "source");
    write_files(
        &source,
        &[
            ("distribution.yaml", "name: demo\nversion: 1.0.0\n"),
            ("skills/demo/SKILL.md", "---\nname: demo\n---\nUse it.\n"),
        ],
    );
    if !point_at(
        &outside.join("secret.txt"),
        &source.join("skills/demo/leak"),
    ) {
        eprintln!("skipped: this host does not allow creating a link");
        return;
    }
    let library = Library::open(temporary.path().join("library")).unwrap();

    let error = format!(
        "{:#}",
        library
            .install_distribution(&source.to_string_lossy(), None)
            .unwrap_err()
    );
    assert!(
        error.contains("cannot contain links: skills/demo/leak"),
        "{error}"
    );
    assert!(
        !library.profile_path("demo").unwrap().exists(),
        "a refused payload publishes no profile"
    );

    unlink(&source.join("skills/demo/leak"));
    install(&library, &source);
    let home = library.profile_path("demo").unwrap();
    let before = fs::read_to_string(home.join("skills/demo/SKILL.md")).unwrap();
    write_files(
        &source,
        &[("skills/demo/SKILL.md", "---\nname: demo\n---\nChanged.\n")],
    );
    assert!(point_at(
        &outside.join("secret.txt"),
        &source.join("skills/demo/leak")
    ));

    let error = format!(
        "{:#}",
        library.update_distribution("demo", false).unwrap_err()
    );
    assert!(
        error.contains("cannot contain links: skills/demo/leak"),
        "{error}"
    );
    assert_eq!(
        fs::read_to_string(home.join("skills/demo/SKILL.md")).unwrap(),
        before,
        "a refused update leaves the installed skill folder as it was"
    );
    assert!(
        !home.join("skills/demo/leak").exists(),
        "nothing is copied out of the link"
    );
    assert!(
        !home.join("skills/demo/secret.txt").exists(),
        "the link's target never reaches the profile"
    );
}

#[test]
fn a_linked_folder_inside_a_replaced_skill_is_refused() {
    let temporary = tempfile::tempdir().unwrap();
    let source = directory(temporary.path(), "source");
    authored(&source);
    let library = Library::open(temporary.path().join("library")).unwrap();
    install(&library, &source);
    let home = library.profile_path("research-agent").unwrap();
    // The operator keeps a skill folder behind a link.
    let outside = directory(temporary.path(), "outside");
    write_files(
        &outside,
        &[("leak/SKILL.md", "---\nname: leak\n---\nOutside.\n")],
    );
    if !point_at(&outside.join("leak"), &home.join("skills/arxiv/leak")) {
        eprintln!("skipped: this host does not allow creating a link");
        return;
    }
    let before = fs::read_to_string(home.join("skills/arxiv/SKILL.md")).unwrap();
    authored_second(&source);
    // The ship takes over the skills root and carries a skill of that name too, so the marker
    // check alone would see a skill on both sides and descend through the link.
    write_files(
        &source,
        &[
            ("skills/SKILL.md", "---\nname: root\n---\nRoot skill.\n"),
            (
                "skills/arxiv/leak/SKILL.md",
                "---\nname: leak\n---\nShipped.\n",
            ),
        ],
    );

    let error = format!(
        "{:#}",
        library
            .update_distribution("research-agent", false)
            .unwrap_err()
    );
    assert!(
        error.contains("skills/arxiv/leak is a link in this profile"),
        "{error}"
    );
    assert_eq!(
        fs::read_to_string(home.join("skills/arxiv/SKILL.md")).unwrap(),
        before,
        "nothing was written before the refusal"
    );
    assert!(
        is_link_path(&home.join("skills/arxiv/leak")).unwrap(),
        "the operator's link is still there"
    );
    assert_eq!(
        fs::read_to_string(outside.join("leak/SKILL.md")).unwrap(),
        "---\nname: leak\n---\nOutside.\n",
        "the link's target is untouched"
    );
}

#[test]
fn a_failed_publish_keeps_the_retired_folder_and_leaves_the_other_writer_alone() {
    let temporary = tempfile::tempdir().unwrap();
    let parent = directory(temporary.path(), "profile");
    let dest = parent.join("skills/demo");

    // The profile's folder is moved aside, as `replace_tree` does before the publish.
    let retired = tempfile::Builder::new()
        .prefix(".retired-")
        .tempdir_in(&parent)
        .unwrap();
    let old = retired.path().join("tree");
    write_files(
        &old,
        &[
            (
                "SKILL.md",
                "---
name: demo
---
Old.
",
            ),
            ("state.db-wal", "sentinel state bytes"),
        ],
    );
    // The fresh tree is built beside it.
    let staging = tempfile::Builder::new()
        .prefix(".replace-")
        .tempdir_in(&parent)
        .unwrap();
    let fresh = staging.path().join("tree");
    write_files(
        &fresh,
        &[(
            "SKILL.md",
            "---
name: demo
---
New.
",
        )],
    );
    // Another writer recreates the destination with a file of its own before the publish lands.
    write_files(&dest, &[("concurrent.txt", "written by another writer")]);

    let error = format!(
        "{:#}",
        swap_in(
            &fresh,
            &dest,
            &old,
            retired,
            &local_tree(&old, "retired").unwrap()
        )
        .unwrap_err()
    );
    assert!(
        error.contains("could not be moved back"),
        "the restore failure is reported: {error}"
    );
    assert!(
        error.contains("is kept at"),
        "the recovery path is reported: {error}"
    );

    let kept: Vec<PathBuf> = fs::read_dir(&parent)
        .unwrap()
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name()
                .is_some_and(|name| name.to_string_lossy().starts_with(".retired-"))
        })
        .collect();
    assert_eq!(
        kept.len(),
        1,
        "the retired folder is still on disk: {kept:?}"
    );
    assert!(
        error.contains(&kept[0].display().to_string()),
        "the error names where it is kept: {error}"
    );
    assert_eq!(
        fs::read_to_string(kept[0].join("tree/state.db-wal")).unwrap(),
        "sentinel state bytes",
        "the old bytes are recoverable"
    );
    assert_eq!(
        fs::read_to_string(kept[0].join("tree/SKILL.md")).unwrap(),
        "---
name: demo
---
Old.
"
    );

    // The other writer's file is intact and nothing of the failed publish landed.
    assert_eq!(
        fs::read_to_string(dest.join("concurrent.txt")).unwrap(),
        "written by another writer"
    );
    assert!(!dest.join("SKILL.md").exists(), "the new tree did not land");
}

#[test]
fn a_database_and_its_sidecars_are_protected_but_a_lookalike_is_ordinary() {
    for name in [
        "state.db",
        "state.db-wal",
        "state.db-shm",
        "state.db-journal",
        "STATE.DB-WAL",
        "mercury.db",
        "mercury.db-wal",
        "mercury.db-shm",
        "mercury.db-journal",
        "Mercury.DB-Shm",
        ".mercury-storage-key",
        ".mercury-storage-key.lock",
    ] {
        assert_eq!(
            ownership(&[name.to_owned()]),
            Ownership::Preserved,
            "{name}"
        );
        assert_eq!(
            ownership(&["skills".to_owned(), "arxiv".to_owned(), name.to_owned()]),
            Ownership::Preserved,
            "nested {name}"
        );
    }
    for ordinary in [
        "mercury.db.notes",
        "state.db.bak",
        "state.db2",
        "mercury.db-wal.bak",
        ".mercury-storage-keys",
    ] {
        assert_eq!(
            ownership(&[ordinary.to_owned()]),
            Ownership::Managed,
            "{ordinary} is an ordinary file"
        );
    }
}

#[test]
fn a_distribution_never_writes_a_database_or_its_sidecars() {
    let temporary = tempfile::tempdir().unwrap();
    let source = directory(temporary.path(), "source");
    authored(&source);
    write_files(
        &source,
        &[
            (
                "distribution.yaml",
                "name: research-agent\nversion: 1.0.0\ndistribution_owned:\n  - SOUL.md\n  - skills\n  - state.db\n  - state.db-wal\n  - state.db.notes\n  - skills/arxiv/state.db-shm\n",
            ),
            ("state.db", "shipped database\n"),
            ("state.db-wal", "shipped wal\n"),
            ("skills/arxiv/state.db-shm", "shipped shm\n"),
            ("state.db.notes", "an ordinary file the distribution owns\n"),
        ],
    );
    let library = Library::open(temporary.path().join("library")).unwrap();
    let report = library
        .install_distribution(&source.to_string_lossy(), None)
        .unwrap();
    let home = library.profile_path("research-agent").unwrap();
    for path in ["state.db", "state.db-wal", "skills/arxiv/state.db-shm"] {
        assert!(!home.join(path).exists(), "{path} is never written");
        assert!(
            report.excluded.contains(&path.to_owned()),
            "{path} is reported: {:?}",
            report.excluded
        );
    }
    assert_eq!(
        fs::read_to_string(home.join("state.db.notes")).unwrap(),
        "an ordinary file the distribution owns\n"
    );

    // Bytes the profile already keeps in a database or a sidecar survive an update that ships the
    // same names, at the root and inside a skill folder the ship replaces.
    write_files(
        &home,
        &[
            ("state.db-wal", "profile wal bytes"),
            ("state.db-shm", "profile shm bytes"),
            ("mercury.db-journal", "profile journal bytes"),
            ("skills/arxiv/state.db-journal", "nested journal bytes"),
            ("skills/arxiv/mercury.db-wal", "nested wal bytes"),
        ],
    );
    let report = library
        .update_distribution("research-agent", false)
        .unwrap();
    for (path, bytes) in [
        ("state.db-wal", "profile wal bytes"),
        ("state.db-shm", "profile shm bytes"),
        ("mercury.db-journal", "profile journal bytes"),
        ("skills/arxiv/state.db-journal", "nested journal bytes"),
        ("skills/arxiv/mercury.db-wal", "nested wal bytes"),
    ] {
        assert_eq!(
            fs::read_to_string(home.join(path)).unwrap(),
            bytes,
            "{path} is untouched"
        );
    }
    assert!(
        report
            .written
            .iter()
            .all(|path| !path.split('/').any(is_protected_file)),
        "no database or sidecar is written: {:?}",
        report.written
    );
}

#[test]
fn a_shipped_link_is_refused_before_the_first_write_not_only_at_copy_time() {
    let temporary = tempfile::tempdir().unwrap();
    let outside = directory(temporary.path(), "outside");
    write_files(&outside, &[("secret.txt", "outside\n")]);
    let source = directory(temporary.path(), "source");
    write_files(
        &source,
        &[
            ("distribution.yaml", "name: demo\nversion: 1.0.0\n"),
            ("SOUL.md", "first\n"),
            ("skills/demo/SKILL.md", "---\nname: demo\n---\nUse it.\n"),
        ],
    );
    let library = Library::open(temporary.path().join("library")).unwrap();
    install(&library, &source);
    let home = library.profile_path("demo").unwrap();

    // The next version changes SOUL.md and carries a link inside the skill folder.
    write_files(&source, &[("SOUL.md", "second\n")]);
    if !point_at(&outside, &source.join("skills/demo/leak")) {
        eprintln!("skipped: this host does not allow creating a link");
        return;
    }
    let error = format!(
        "{:#}",
        library.update_distribution("demo", false).unwrap_err()
    );
    assert!(
        error.contains("cannot contain links: skills/demo/leak"),
        "{error}"
    );
    assert_eq!(
        fs::read_to_string(home.join("SOUL.md")).unwrap(),
        "first\n",
        "nothing was written before the refusal, so the scan in the plan saw the link"
    );
    assert!(!home.join("skills/demo/leak").exists());
}

#[test]
fn the_copy_helper_refuses_a_link_when_no_preflight_saw_it() {
    let temporary = tempfile::tempdir().unwrap();
    let shipped = directory(temporary.path(), "shipped");
    write_files(&shipped, &[("SKILL.md", "---\nname: demo\n---\nUse it.\n")]);
    let outside = directory(temporary.path(), "outside");
    write_files(&outside, &[("secret.txt", "outside\n")]);
    if !point_at(&outside, &shipped.join("leak")) {
        eprintln!("skipped: this host does not allow creating a link");
        return;
    }
    let dest = directory(temporary.path(), "dest");
    let mut report = Report::default();

    let error = format!(
        "{:#}",
        copy_tree(
            &shipped,
            &dest,
            &["skills".to_owned(), "demo".to_owned()],
            &mut report
        )
        .unwrap_err()
    );
    assert!(
        error.contains("cannot contain links: skills/demo/leak"),
        "{error}"
    );
    assert!(
        !dest.join("leak").exists() && !dest.join("secret.txt").exists(),
        "nothing is copied out of the link"
    );
}

#[test]
fn a_link_below_a_shipped_folder_is_refused_at_any_depth() {
    let temporary = tempfile::tempdir().unwrap();
    let outside = directory(temporary.path(), "outside");
    write_files(&outside, &[("secret.txt", "outside\n")]);
    let source = directory(temporary.path(), "source");
    write_files(
        &source,
        &[
            ("distribution.yaml", "name: demo\nversion: 1.0.0\n"),
            ("skills/demo/SKILL.md", "---\nname: demo\n---\nUse it.\n"),
            ("skills/demo/references/guide.md", "guide\n"),
        ],
    );
    if !point_at(&outside, &source.join("skills/demo/references/host")) {
        eprintln!("skipped: this host does not allow creating a link");
        return;
    }
    let library = Library::open(temporary.path().join("library")).unwrap();

    let error = format!(
        "{:#}",
        library
            .install_distribution(&source.to_string_lossy(), None)
            .unwrap_err()
    );
    assert!(
        error.contains("cannot contain links: skills/demo/references/host"),
        "{error}"
    );
    assert!(!library.profile_path("demo").unwrap().exists());

    // The same link as a parent of a root the manifest names explicitly: the leaf check alone
    // cannot see it, so every selected directory is checked before it is descended.
    let second = directory(temporary.path(), "second");
    write_files(
        &second,
        &[(
            "distribution.yaml",
            "name: demo\nversion: 1.0.0\ndistribution_owned:\n  - skills/demo/references\n",
        )],
    );
    if !point_at(&outside, &second.join("skills")) {
        return;
    }
    let error = format!(
        "{:#}",
        library
            .install_distribution(&second.to_string_lossy(), None)
            .unwrap_err()
    );
    assert!(error.contains("cannot contain links: skills"), "{error}");
    assert!(!library.profile_path("demo").unwrap().exists());
}

#[test]
fn a_junction_inside_a_managed_folder_is_refused() {
    let temporary = tempfile::tempdir().unwrap();
    let outside = directory(temporary.path(), "outside");
    write_files(
        &outside,
        &[(
            "secret.txt",
            "outside
",
        )],
    );
    let source = directory(temporary.path(), "source");
    write_files(
        &source,
        &[
            (
                "distribution.yaml",
                "name: demo
version: 1.0.0
distribution_owned:
  - docs
",
            ),
            (
                "docs/guide.md",
                "guide
",
            ),
        ],
    );
    let library = Library::open(temporary.path().join("library")).unwrap();

    // A directory the manifest owns holds a folder the walk has to descend into: on Windows that
    // folder is a junction, which `file_type().is_symlink()` does not report.
    if !mount_point(&outside, &source.join("docs/leak")) {
        eprintln!("skipped: this host does not allow creating a link");
        return;
    }
    let error = format!(
        "{:#}",
        library
            .install_distribution(&source.to_string_lossy(), None)
            .unwrap_err()
    );
    assert!(error.contains("cannot contain links: docs/leak"), "{error}");
    assert!(
        !library.profile_path("demo").unwrap().exists(),
        "a refused payload publishes nothing"
    );

    // Installed cleanly first, the next version with the same junction is refused and the profile
    // keeps the bytes it had: nothing is read out of the link on the way.
    unlink(&source.join("docs/leak"));
    install(&library, &source);
    let home = library.profile_path("demo").unwrap();
    write_files(
        &source,
        &[(
            "docs/guide.md",
            "guide two
",
        )],
    );
    if !mount_point(&outside, &source.join("docs/leak")) {
        return;
    }
    let error = format!(
        "{:#}",
        library.update_distribution("demo", false).unwrap_err()
    );
    assert!(error.contains("cannot contain links: docs/leak"), "{error}");
    assert_eq!(
        fs::read_to_string(home.join("docs/guide.md")).unwrap(),
        "guide
",
        "the profile is unchanged"
    );
    assert!(
        !home.join("docs/leak").exists() && !home.join("docs/secret.txt").exists(),
        "nothing was read out of the link"
    );
    unlink(&source.join("docs/leak"));
}

#[test]
fn a_distribution_that_cannot_be_applied_publishes_no_profile_and_can_be_retried() {
    let temporary = tempfile::tempdir().unwrap();
    let source = directory(temporary.path(), "source");
    authored(&source);
    write_files(&source, &[("cron/jobs.json", "{ not json")]);
    let library = Library::open(temporary.path().join("library")).unwrap();

    let error = format!(
        "{:#}",
        library
            .install_distribution(&source.to_string_lossy(), None)
            .unwrap_err()
    );
    assert!(
        error.contains("cron/jobs.json is not valid JSON"),
        "{error}"
    );
    assert!(
        !library.profile_path("research-agent").unwrap().exists(),
        "a refused payload publishes nothing"
    );
    let leftovers: Vec<_> = fs::read_dir(library.root().join("profiles"))
        .unwrap()
        .flatten()
        .collect();
    assert!(
        leftovers.is_empty(),
        "the staging directory is removed: {} entries",
        leftovers.len()
    );

    write_files(&source, &[("cron/jobs.json", JOB)]);
    assert_eq!(
        install(&library, &source).jobs,
        vec!["daily".to_owned()],
        "the same source installs once it is valid"
    );
}

#[cfg(unix)]
#[test]
fn a_distribution_may_not_ship_a_link() {
    let temporary = tempfile::tempdir().unwrap();
    let outside = directory(temporary.path(), "outside");
    write_files(&outside, &[("secret.txt", "outside\n")]);
    let source = directory(temporary.path(), "source");
    authored(&source);
    std::os::unix::fs::symlink(
        outside.join("secret.txt"),
        source.join("skills/arxiv/linked.md"),
    )
    .unwrap();
    let library = Library::open(temporary.path().join("library")).unwrap();

    let error = format!(
        "{:#}",
        library
            .install_distribution(&source.to_string_lossy(), None)
            .unwrap_err()
    );
    assert!(
        error.contains("cannot contain links: skills/arxiv/linked.md"),
        "{error}"
    );
    assert!(!library.profile_path("research-agent").unwrap().exists());
}

/// Re-author the source as version two: a new SOUL, a new configuration, a retired reference and a
/// second cron job.
fn authored_second(root: &Path) {
    write_files(
        root,
        &[
            (
                "distribution.yaml",
                "name: research-agent\nversion: 2.0.0\n",
            ),
            ("SOUL.md", "You research and cite.\n"),
            ("config.yaml", "model: two\n"),
            (
                "skills/arxiv/SKILL.md",
                "---\nname: arxiv\n---\nSearch papers and cite them.\n",
            ),
            (
                "cron/jobs.json",
                r#"{"jobs":[{"id":"daily","name":"Daily","prompt":"Summarize and cite","schedule":{"kind":"interval","minutes":60,"display":"hourly"},"enabled":true},{"id":"weekly","name":"Weekly","prompt":"Digest","schedule":{"kind":"interval","minutes":10080,"display":"weekly"}}]}"#,
            ),
        ],
    );
    fs::remove_file(root.join("skills/arxiv/references/guide.md")).unwrap();
}

#[path = "tests/updates.rs"]
mod updates;

#[path = "tests/bundles.rs"]
mod bundles;
