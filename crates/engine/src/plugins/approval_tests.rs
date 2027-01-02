//! The profile owner's approval of a reviewed package's Python requirements.
use super::*;
use serde_json::{Value, json};

const POLICY: &str = "plugins/policy.json";

struct Fixture {
    dir: tempfile::TempDir,
    root: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("profile");
        fs::create_dir_all(root.join("plugins")).unwrap();
        let root = root.canonicalize().unwrap();
        Self { dir, root }
    }

    fn package(&self, requirements: &str) -> PathBuf {
        let source = self.dir.path().join("package");
        fs::create_dir_all(&source).unwrap();
        fs::write(source.join("plugin.yaml"), manifest(requirements)).unwrap();
        fs::write(source.join("__init__.py"), "def register(ctx): pass\n").unwrap();
        source
    }

    fn review(&self, pin: &CatalogEntry, requirements: &str) -> Result<CatalogReview> {
        review_local_fixture(&self.root, pin, &self.package(requirements))
    }

    fn pending(&self) -> PendingApproval {
        waiting(self.review(&pin('a'), "one==1, two==2").unwrap())
    }

    fn write(&self, policy: &Value) {
        fs::write(self.root.join(POLICY), policy.to_string()).unwrap();
    }

    fn saved(&self) -> Value {
        serde_json::from_slice(&fs::read(self.root.join(POLICY)).unwrap()).unwrap()
    }
}

fn manifest(requirements: &str) -> String {
    format!("name: kit\nversion: 1.0.0\npython_dependencies: [{requirements}]\n")
}

fn pin(commit: char) -> CatalogEntry {
    CatalogEntry {
        name: "kit".into(),
        repo: "https://example.test/fixtures/plugins".into(),
        sha: commit.to_string().repeat(40),
        subdir: "kit".into(),
        ..Default::default()
    }
}

fn waiting(review: CatalogReview) -> PendingApproval {
    match review {
        CatalogReview::NeedsApproval(pending) => pending,
        CatalogReview::Ready(_) => panic!("the review offered an unapproved package for installation"),
    }
}

fn shown_entry() -> Value {
    json!({
        "name": "kit",
        "source": {"repository": "https://example.test/fixtures/plugins", "commit": "a".repeat(40), "subdir": "kit"},
        "requirements": ["one==1", "two==2"],
    })
}

fn other_policy() -> Value {
    json!({
        "dependency_approvals": [{
            "name": "other",
            "source": {"repository": "https://example.test/other/plugins", "commit": "b".repeat(40), "subdir": ""},
            "requirements": ["other==1"],
        }],
        "tool_approvals": [{
            "name": "other",
            "revision": 3,
            "provenance": {
                "version": 1,
                "source": {"repository": "https://example.test/other/plugins", "commit": "b".repeat(40), "subdir": ""},
                "checkout_sha256": "c".repeat(64),
                "python_requirements": ["other==1"],
                "python_packages_sha256": null,
            },
            "tools": ["mcp_other__read"],
        }],
        "revocations": [{"kind": "plugin", "name": "retired"}],
    })
}

#[test]
fn approving_adds_only_the_shown_entry_and_makes_the_review_installable() {
    let fixture = Fixture::new();
    let mut expected = other_policy();
    fixture.write(&expected);
    let pending = fixture.pending();
    assert_eq!(serde_json::to_value(pending.approval()).unwrap(), shown_entry());
    assert_eq!(fixture.saved(), expected, "a review saves nothing");

    pending.approve(&fixture.root).unwrap();
    expected["dependency_approvals"].as_array_mut().unwrap().push(shown_entry());
    assert_eq!(fixture.saved(), expected);
    pending.approve(&fixture.root).unwrap();
    assert_eq!(fixture.saved(), expected, "a repeated approval adds no second entry");
    assert!(matches!(fixture.review(&pin('a'), "one==1, two==2").unwrap(), CatalogReview::Ready(_)));
}

#[test]
fn one_approval_covers_one_revision_folder_and_exact_list() {
    let fixture = Fixture::new();
    fixture.pending().approve(&fixture.root).unwrap();
    let moved = CatalogEntry { subdir: "another".into(), ..pin('a') };
    let renamed = CatalogEntry { name: "kit-two".into(), ..pin('a') };
    for (entry, requirements) in [
        (pin('b'), "one==1, two==2"),
        (moved, "one==1, two==2"),
        (renamed, "one==1, two==2"),
        (pin('a'), "one==1, two==3"),
        (pin('a'), "one==1, two==2, three==3"),
        (pin('a'), "one==1"),
        (pin('a'), "two==2, one==1"),
    ] {
        waiting(fixture.review(&entry, requirements).unwrap());
    }
}

#[test]
fn an_absent_or_empty_policy_approves_nothing_outside_the_owner_review() {
    let fixture = Fixture::new();
    for policy in [None, Some(json!({})), Some(json!({"dependency_approvals": []}))] {
        if let Some(policy) = &policy {
            fixture.write(policy);
        }
        // The gateway and automatic updates get this refusal. It does not name the packages.
        let error = fixture.review(&pin('a'), "one==1, two==2").unwrap().approved().unwrap_err();
        assert_eq!(format!("{error:#}"), "Plugin dependencies require approval for this exact source and requirements");
        let update = install_checkout(&fixture.root, &pin('a'), &fixture.package("one==1, two==2"), None, |_, _| {
            panic!("an unapproved download started")
        });
        assert_eq!(format!("{:#}", update.unwrap_err()), format!("{error:#}"));
        assert_eq!(fixture.root.join(POLICY).exists(), policy.is_some(), "a refusal saves nothing");
    }
    assert!(fixture.review(&pin('a'), "").unwrap().approved().is_ok(), "a package with no requirements needs no approval");
}

#[test]
fn an_unusable_policy_is_refused_and_left_as_it_is() {
    let fixture = Fixture::new();
    let pending = fixture.pending();
    let path = fixture.root.join(POLICY);
    for text in ["", "{", r#"{"dependency_approvals": [], "future_rule": true}"#, r#"{"dependency_approvals": [{"name": "kit"}]}"#] {
        fs::write(&path, text).unwrap();
        let error = format!("{:#}", pending.approve(&fixture.root).unwrap_err());
        assert!(error.contains("was not saved. Correct plugins/policy.json"), "{error}");
        assert_eq!(fs::read_to_string(&path).unwrap(), text);
        assert!(fixture.review(&pin('a'), "one==1").is_err(), "{text}");
    }
    fs::remove_file(&path).unwrap();
    fs::create_dir(&path).unwrap();
    assert!(pending.approve(&fixture.root).is_err());
    assert!(path.is_dir());
}

#[cfg(unix)]
#[test]
fn a_linked_policy_is_not_replaced_even_when_its_target_is_missing() {
    let fixture = Fixture::new();
    let pending = fixture.pending();
    let target = fixture.dir.path().join("managed.json");
    let path = fixture.root.join(POLICY);
    std::os::unix::fs::symlink(&target, &path).unwrap();
    assert!(pending.approve(&fixture.root).unwrap_err().to_string().contains("is a link"));
    fs::write(&target, "{}").unwrap();
    assert!(pending.approve(&fixture.root).is_err());
    assert_eq!(fs::read_link(&path).unwrap(), target);
    assert_eq!(fs::read_to_string(&target).unwrap(), "{}");
}

#[test]
fn packages_that_changed_after_the_review_are_not_approved() {
    let fixture = Fixture::new();
    let pending = fixture.pending();
    fs::write(pending.reviewed.checkout.path().join("plugin.yaml"), manifest("one==1, two==2, extra==1")).unwrap();
    let error = pending.approve(&fixture.root).unwrap_err().to_string();
    assert!(error.contains("changed after the review"), "{error}");
    assert!(!fixture.root.join(POLICY).exists());
}

#[test]
fn an_approval_is_bound_to_the_profile_that_reviewed_it() {
    let fixture = Fixture::new();
    let pending = fixture.pending();
    let other = Fixture::new();
    let error = pending.approve(&other.root).unwrap_err().to_string();
    assert!(error.contains("different profile"), "{error}");
    for root in [&fixture.root, &other.root] {
        assert!(!root.join(POLICY).exists());
    }
}

#[test]
fn a_revocation_saved_after_the_review_wins() {
    let fixture = Fixture::new();
    let pending = fixture.pending();
    let revoked = json!({"revocations": [{"kind": "plugin", "name": "kit"}]});
    fixture.write(&revoked);
    assert!(pending.approve(&fixture.root).unwrap_err().to_string().contains("revoked"));
    assert_eq!(fixture.saved(), revoked);
    assert!(fixture.review(&pin('a'), "one==1").is_err(), "a revoked plugin is not offered for approval");
}

#[test]
fn a_review_names_unsupported_desktop_areas_before_and_after_approval() {
    let fixture = Fixture::new();
    let review = || fixture.review(&pin('a'), "one==1").unwrap();
    assert_eq!(review().unavailable_desktop_areas(), None);
    let desktop = fixture.package("one==1").join("desktop");
    fs::create_dir(&desktop).unwrap();
    fs::write(desktop.join("plugin.js"), "ctx.register({ area: 'composer.top' })").unwrap();
    assert_eq!(review().unavailable_desktop_areas(), Some("composer.top"));
    waiting(review()).approve(&fixture.root).unwrap();
    assert!(matches!(review(), CatalogReview::Ready(_)));
    assert_eq!(review().unavailable_desktop_areas(), Some("composer.top"));
}

#[test]
fn an_approval_waits_for_the_policy_lock_and_keeps_what_was_saved_meanwhile() {
    let fixture = Fixture::new();
    let pending = fixture.pending();
    let held = wait_for_installation(&fixture.root).unwrap();
    std::thread::scope(|threads| {
        let (sent, finished) = std::sync::mpsc::channel();
        let (pending, root) = (&pending, &fixture.root);
        threads.spawn(move || sent.send(pending.approve(root).map(|_| ())).unwrap());
        assert!(finished.recv_timeout(std::time::Duration::from_millis(200)).is_err(), "the lock was ignored");
        fixture.write(&other_policy());
        drop(held);
        finished.recv_timeout(std::time::Duration::from_secs(10)).unwrap().unwrap();
    });
    let mut expected = other_policy();
    expected["dependency_approvals"].as_array_mut().unwrap().push(shown_entry());
    assert_eq!(fixture.saved(), expected);
}
