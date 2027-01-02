//! Skills Mercury refuses to install, load or import because they are known to be harmful.
//!
//! The list is the one the upstream agent reviews and publishes. A copy ships inside the app and a
//! newer one is saved in the profile, and both apply. An entry names a GitHub repository or a
//! content hash, never a skill name, because names are reused.
use anyhow::{Context, Result, bail, ensure};
use flate2::read::GzDecoder;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::LazyLock,
    time::Duration,
};

/// 8 MiB.
const MAX_BYTES: u64 = 8_388_608;
/// Identifiers these registries own. Their second part is a category or host, not a repository.
const REGISTRIES: [&str; 4] = ["official", "clawhub", "lobehub", "browse-sh"];

static SHIPPED: LazyLock<Vec<Entry>> = LazyLock::new(|| {
    let packed: &[u8] = include_bytes!("../assets/revoked-skills.json.gz");
    let mut json = Vec::new();
    GzDecoder::new(packed).read_to_end(&mut json).expect("the bundled skill block list unpacks");
    parse(&json).expect("the bundled skill block list is valid").0
});

#[derive(Debug, Clone, PartialEq, Eq)]
struct Entry {
    repo: String,
    hash: String,
    reason: String,
    /// What someone who already ran the skill should do.
    action: String,
    date: String,
}

impl Entry {
    fn message(&self) -> String {
        let reason = self.reason.trim_end_matches(['.', ' ']);
        let text = format!("This skill is on the list of known harmful skills: {reason} (listed {}). {}", self.date, self.action);
        text.trim_end().to_owned()
    }
    fn row(&self) -> Value {
        json!({"repo": self.repo, "hash": self.hash, "reason": self.reason, "action": self.action, "date": self.date})
    }
}

pub struct Blocklist {
    saved: Vec<Entry>,
}

impl Blocklist {
    /// The list inside the app.
    pub fn shipped() -> Self {
        Self { saved: Vec::new() }
    }

    /// The list inside the app and the profile's saved copy, whatever its age.
    pub fn load(profile: &Path) -> Self {
        let saved = fs::File::open(path(profile)).ok().and_then(|file| {
            let mut json = Vec::new();
            file.take(MAX_BYTES).read_to_end(&mut json).ok()?;
            Some(parse(&json).ok()?.0)
        });
        Self { saved: saved.unwrap_or_default() }
    }

    fn find(&self, matches: impl Fn(&Entry) -> bool) -> Option<String> {
        self.saved.iter().chain(SHIPPED.iter()).find(|entry| matches(entry)).map(Entry::message)
    }

    /// Why a skill with this catalog or hub identifier is refused, if it is.
    pub fn source(&self, identifier: &str) -> Option<String> {
        self.sources(&repositories(identifier))
    }

    fn sources(&self, repos: &BTreeSet<String>) -> Option<String> {
        if repos.is_empty() {
            return None;
        }
        self.find(|entry| repos.contains(&entry.repo))
    }

    /// Why these skill files are refused, if they are. Keys are `/`-joined paths inside the skill.
    pub fn content(&self, files: &BTreeMap<String, String>) -> Option<String> {
        self.hash(&content_hash(files))
    }

    fn hash(&self, hash: &str) -> Option<String> {
        let hash = hash.trim().to_ascii_lowercase();
        if hash.is_empty() { None } else { self.find(|entry| entry.hash == hash) }
    }

    /// Refused folders under an upstream profile's `skills`, judged by where its hub recorded
    /// getting them, so local edits do not hide the source.
    pub fn hub_folders(&self, skills: &Path) -> BTreeMap<String, String> {
        let mut refused = BTreeMap::new();
        let Some(lock) = fs::read(skills.join(".hub/lock.json")).ok().and_then(|raw| serde_json::from_slice::<Value>(&raw).ok())
        else {
            return refused;
        };
        for (name, record) in lock["installed"].as_object().into_iter().flatten() {
            let mut repos = BTreeSet::new();
            let source = record["source"].as_str().unwrap_or_default();
            if !REGISTRIES.contains(&source) {
                repos.extend(repositories(record["identifier"].as_str().unwrap_or_default()));
            }
            for key in ["source_url", "repo_url", "upstream_repo"] {
                repos.extend(repositories(record["metadata"][key].as_str().unwrap_or_default()));
            }
            let found = self.sources(&repos).or_else(|| self.hash(record["content_hash"].as_str().unwrap_or_default()));
            if let Some(reason) = found {
                let folder = record["install_path"].as_str().unwrap_or(name);
                refused.insert(folder.replace('\\', "/").trim_matches('/').to_owned(), reason);
            }
        }
        refused
    }
}

fn path(profile: &Path) -> PathBuf {
    profile.join("revoked-skills.json")
}

/// The usable entries, and whether every row was usable.
fn parse(json: &[u8]) -> Result<(Vec<Entry>, bool)> {
    let document: Value = serde_json::from_slice(json.strip_prefix(b"\xef\xbb\xbf").unwrap_or(json))?;
    let rows = document["revoked"].as_array().context("The skill block list has no entries")?;
    let entries: Vec<_> = rows.iter().filter_map(entry).collect();
    ensure!(!entries.is_empty(), "The skill block list has no usable entries");
    let complete = entries.len() == rows.len();
    Ok((entries, complete))
}

fn entry(row: &Value) -> Option<Entry> {
    let text = |key: &str| row[key].as_str().unwrap_or_default().trim().to_owned();
    let repo = Some(text("repo").to_ascii_lowercase()).filter(|repo| is_repository(repo)).unwrap_or_default();
    let hash = Some(text("hash").to_ascii_lowercase()).filter(|hash| is_hash(hash)).unwrap_or_default();
    (!repo.is_empty() || !hash.is_empty())
        .then(|| Entry { repo, hash, reason: text("reason"), action: text("action"), date: text("date") })
}

fn is_repository(text: &str) -> bool {
    let plain = |part: &str, extra: &str| {
        part.starts_with(|c: char| c.is_ascii_alphanumeric() || extra.contains(c))
            && part.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || extra.contains(c))
    };
    text.split_once('/').is_some_and(|(owner, name)| plain(owner, "") && plain(name, "-._"))
}

fn is_hash(text: &str) -> bool {
    text.strip_prefix("sha256:").is_some_and(|hex| hex.len() == 16 && hex.chars().all(|c| c.is_ascii_hexdigit()))
}

/// The upstream agent's short hash of a skill: each path, a zero byte and the file, in path order.
fn content_hash(files: &BTreeMap<String, String>) -> String {
    let mut digest = ring::digest::Context::new(&ring::digest::SHA256);
    for (path, text) in files {
        digest.update(path.as_bytes());
        digest.update(&[0]);
        digest.update(text.as_bytes());
    }
    let hex: String = digest.finish().as_ref().iter().take(8).map(|byte| format!("{byte:02x}")).collect();
    format!("sha256:{hex}")
}

/// The lower-case `owner/repo` of every GitHub repository an identifier or address names.
fn repositories(identifier: &str) -> BTreeSet<String> {
    let text = identifier.trim().to_ascii_lowercase();
    let text = text.strip_prefix("well-known:").unwrap_or(&text);
    let text = ["skills-sh/", "skills.sh/"].iter().find_map(|hub| text.strip_prefix(hub)).unwrap_or(text);
    let found = if text.contains("://") {
        from_address(text)
    } else if text.split('/').next().is_some_and(|first| REGISTRIES.contains(&first)) {
        Vec::new()
    } else {
        first_two(text.split('/').filter(|part| !part.is_empty())).into_iter().collect()
    };
    let clean = |repo: String| repo.strip_suffix(".git").map_or(repo.clone(), str::to_owned);
    found.into_iter().map(clean).filter(|repo| is_repository(repo)).collect()
}

fn first_two<'a>(mut parts: impl Iterator<Item = &'a str>) -> Option<String> {
    Some(format!("{}/{}", parts.next()?, parts.next()?))
}

fn from_address(text: &str) -> Vec<String> {
    let Ok(url) = reqwest::Url::parse(text) else { return Vec::new() };
    let host = url.host_str().unwrap_or_default().trim_end_matches('.');
    let host = host.strip_prefix("www.").unwrap_or(host);
    let mut path = url.path_segments().into_iter().flatten().filter(|part| !part.is_empty());
    if let Some(owner) = host.strip_suffix(".github.io") {
        // A project site, or the account's own site repository.
        let project = path.next().map(|name| format!("{owner}/{name}"));
        return project.into_iter().chain([format!("{owner}/{host}")]).collect();
    }
    let repo = match host {
        "github.com" | "raw.githubusercontent.com" | "codeload.github.com" | "skills.sh" => first_two(path),
        "api.github.com" if path.next() == Some("repos") => first_two(path),
        "cdn.jsdelivr.net" if path.next() == Some("gh") => {
            first_two(path).map(|repo| repo.split('@').next().unwrap_or_default().to_owned())
        }
        _ => None,
    };
    repo.into_iter().collect()
}

/// Where a newer list comes from.
pub struct Source<'a> {
    url: &'a str,
    /// Hosts a redirect may lead to.
    hosts: &'a [&'a str],
    limit: u64,
    /// A saved list younger than this is not asked for again.
    fresh: Duration,
}

/// The published list. An install asks for a copy at most five minutes old.
pub const LIVE: Source<'static> = Source {
    url: "https://hermes-agent.nousresearch.com/docs/api/revoked-skills.json",
    hosts: &["hermes-agent.nousresearch.com", "nousresearch.github.io"],
    limit: MAX_BYTES,
    fresh: Duration::from_secs(300),
};

/// Save a newer list in the profile unless the saved one is recent.
pub async fn refresh(profile: &Path, source: &Source<'_>) -> Result<()> {
    let age = fs::metadata(path(profile)).and_then(|file| file.modified()).ok().and_then(|time| time.elapsed().ok());
    if age.is_some_and(|age| age.checked_sub(source.fresh).is_none()) {
        return Ok(());
    }
    let start = reqwest::Url::parse(source.url)?;
    let (scheme, hosts) = (start.scheme().to_owned(), source.hosts.iter().map(|host| (*host).to_owned()).collect::<Vec<_>>());
    let allowed = move |url: &reqwest::Url| url.scheme() == scheme && hosts.iter().any(|host| url.host_str() == Some(host));
    let redirects = reqwest::redirect::Policy::custom(move |attempt| {
        if attempt.previous().len() < 5 && allowed(attempt.url()) { attempt.follow() } else { attempt.stop() }
    });
    let client = reqwest::Client::builder().timeout(Duration::from_secs(10)).redirect(redirects).build()?;
    let mut response = client.get(start).send().await?;
    if !response.status().is_success() {
        bail!("The skill block list answered {}", response.status());
    }
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        body.extend_from_slice(&chunk);
        ensure!(body.len() as u64 <= source.limit, "The skill block list is too large");
    }
    save(profile, &body)
}

fn save(profile: &Path, body: &[u8]) -> Result<()> {
    let (mut entries, complete) = parse(body)?;
    if !complete {
        // A damaged row may be one this profile already knows, so nothing known is dropped.
        let known = Blocklist::load(profile).saved;
        entries.extend(known.into_iter().filter(|old| !entries.contains(old)).collect::<Vec<_>>());
    }
    let rows: Vec<_> = entries.iter().map(Entry::row).collect();
    let mut file = tempfile::NamedTempFile::new_in(profile)?;
    serde_json::to_writer(&mut file, &json!({"revoked": rows}))?;
    file.flush()?;
    file.persist(path(profile))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const LISTED: &str = "alanholman230/tailwind-github-kit";

    #[test]
    fn a_listed_repository_is_refused_however_it_is_written() {
        let list = Blocklist::shipped();
        for source in [
            format!("{LISTED}/skills/tailwind"),
            format!("skills-sh/{LISTED}/tailwind"),
            "AlanHolman230/Tailwind-GitHub-Kit".to_owned(),
            format!("https://github.com/{LISTED}.git"),
            format!("https://raw.githubusercontent.com/{LISTED}/HEAD/SKILL.md"),
            format!("https://api.github.com/repos/{LISTED}/contents"),
            format!("https://cdn.jsdelivr.net/gh/{LISTED}@main/SKILL.md"),
            "https://alanholman230.github.io/tailwind-github-kit/".to_owned(),
        ] {
            let reason = list.source(&source).unwrap_or_else(|| panic!("{source} was allowed"));
            assert!(reason.contains("harmful") && reason.contains("change your passwords"), "{reason}");
        }
    }

    #[test]
    fn other_skills_are_not_refused_by_name_or_category() {
        let list = Blocklist::shipped();
        for source in [
            "", "tailwind-github-kit", "someone/tailwind-github-kit/skill", "official/alanholman230/tailwind-github-kit",
            "clawhub/alanholman230/tailwind-github-kit", "@alanholman230/tailwind-github-kit",
            "https://example.com/alanholman230/tailwind-github-kit", "https://cdn.jsdelivr.net/npm/alanholman230/tailwind-github-kit",
        ] {
            assert!(list.source(source).is_none(), "{source}");
        }
    }

    #[test]
    fn a_saved_list_adds_to_the_shipped_one_and_damage_never_clears_it() {
        let root = tempfile::tempdir().unwrap();
        let files = BTreeMap::from([("SKILL.md".to_owned(), "bad".to_owned())]);
        let hash = content_hash(&files);
        let body = json!({"revoked": [{"repo": "New/Bad", "reason": "Steals keys.", "date": "2027-01-01"}, {"hash": hash, "reason": "Copy"}]});
        save(root.path(), body.to_string().as_bytes()).unwrap();
        let list = Blocklist::load(root.path());
        assert_eq!(list.source("new/bad/skill").unwrap(), "This skill is on the list of known harmful skills: Steals keys (listed 2027-01-01).");
        assert!(list.content(&files).is_some() && list.source(LISTED).is_some());
        assert!(save(root.path(), b"{}").is_err() && save(root.path(), br#"{"revoked": []}"#).is_err());
        save(root.path(), br#"{"revoked": [{"repo": "other/bad"}, {"repo": "not a repository"}]}"#).unwrap();
        let list = Blocklist::load(root.path());
        assert!(list.source("new/bad").is_some() && list.source("other/bad").is_some());
        fs::write(path(root.path()), "damaged").unwrap();
        assert!(Blocklist::load(root.path()).source(LISTED).is_some());
    }

    #[test]
    fn repositories_and_hashes_are_recognized_by_their_exact_shape() {
        for good in ["a/b", "a-b/c", "A1/b", "a/.x_y-z.w", "a/-b"] { assert!(is_repository(good), "{good}"); }
        for bad in ["a", "-a/b", "a_b/c", "a.b/c", "a b/c", "a/b c", "a/b/c", "/b", "a/"] { assert!(!is_repository(bad), "{bad}"); }
        assert!(is_hash("sha256:0123456789abcdef"));
        for bad in ["0123456789abcdef", "sha256:0123456789abcde", "sha256:0123456789abcdeg", "sha256:", ""] { assert!(!is_hash(bad), "{bad}"); }
        assert_eq!(repositories("Owner/Repo.git/skill").into_iter().collect::<Vec<_>>(), ["owner/repo"]);
        for other in ["official/a/b", "lobehub/a", "@a/b"] { assert!(repositories(other).is_empty(), "{other}"); }
    }

    const NEWER: &str = r#"{"revoked":[{"repo":"new/bad","reason":"Steals keys"}]}"#;

    /// A server with the list at `/list`, and how many requests it answered.
    async fn publisher() -> (String, std::sync::Arc<std::sync::atomic::AtomicUsize>) {
        use axum::{Router, extract::Path, http::StatusCode, response::{IntoResponse, Redirect}, routing::get};
        use std::sync::{Arc, atomic::{AtomicUsize, Ordering}};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let count = Arc::new(AtomicUsize::new(0));
        let seen = count.clone();
        let router = Router::new()
            .route("/list", get(move || async move { seen.fetch_add(1, Ordering::SeqCst); NEWER }))
            .route("/broken", get(|| async { (StatusCode::INTERNAL_SERVER_ERROR, NEWER) }))
            .route("/away", get(move || async move { Redirect::temporary(&format!("http://localhost:{port}/list")) }))
            .route("/hop/{left}", get(|Path(left): Path<usize>| async move {
                match left.checked_sub(1) { Some(left) => Redirect::temporary(&format!("/hop/{left}")).into_response(), None => NEWER.into_response() }
            }));
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        (format!("http://127.0.0.1:{port}"), count)
    }

    async fn fetched(url: &str, limit: usize) -> bool {
        let root = tempfile::tempdir().unwrap();
        let source = Source { url, hosts: &["127.0.0.1"], limit: limit as u64, fresh: Duration::ZERO };
        let saved = refresh(root.path(), &source).await.is_ok();
        assert_eq!(Blocklist::load(root.path()).source("new/bad").is_some(), saved, "{url}");
        saved
    }

    #[tokio::test]
    async fn a_newer_list_is_saved_only_from_a_whole_answer_of_an_allowed_host() {
        let (base, _) = publisher().await;
        assert!(fetched(&format!("{base}/list"), NEWER.len()).await);
        assert!(!fetched(&format!("{base}/list"), NEWER.len() - 1).await, "over the size limit");
        assert!(!fetched(&format!("{base}/broken"), 1000).await, "a failed answer is not a list");
        assert!(!fetched(&format!("{base}/away"), 1000).await, "a redirect to another host");
        assert!(fetched(&format!("{base}/hop/4"), 1000).await);
        assert!(!fetched(&format!("{base}/hop/5"), 1000).await, "too many redirects");
    }

    #[tokio::test]
    async fn a_recent_list_is_not_asked_for_again() {
        use std::sync::atomic::Ordering::SeqCst;
        let (base, count) = publisher().await;
        let url = format!("{base}/list");
        let root = tempfile::tempdir().unwrap();
        let source = |fresh| Source { url: &url, hosts: &["127.0.0.1"], limit: MAX_BYTES, fresh };
        for (fresh, requests) in [(Duration::from_secs(300), 1), (Duration::from_secs(300), 1), (Duration::ZERO, 2)] {
            refresh(root.path(), &source(fresh)).await.unwrap();
            assert_eq!(count.load(SeqCst), requests);
        }
    }

    #[test]
    fn content_hashes_match_the_upstream_agent() {
        // sha256("SKILL.md\0hello" + "a/b.md\0x"), shortened as upstream does.
        let files = BTreeMap::from([("a/b.md".to_owned(), "x".to_owned()), ("SKILL.md".to_owned(), "hello".to_owned())]);
        assert_eq!(content_hash(&files), "sha256:3a73d9efd9699979");
    }

    #[test]
    fn hub_records_name_the_folders_to_leave_behind() {
        let skills = tempfile::tempdir().unwrap();
        fs::create_dir(skills.path().join(".hub")).unwrap();
        let lock = json!({"installed": {
            "kit": {"identifier": format!("{LISTED}/kit"), "source": "github", "install_path": "web/kit"},
            "moved": {"identifier": "clawhub/x/y", "source": "clawhub", "metadata": {"repo_url": format!("https://github.com/{LISTED}")}},
            "fine": {"identifier": "someone/else/fine", "source": "github"},
            "same-words": {"identifier": format!("{LISTED}/kit"), "source": "clawhub"},
        }});
        fs::write(skills.path().join(".hub/lock.json"), lock.to_string()).unwrap();
        let refused = Blocklist::shipped().hub_folders(skills.path());
        assert_eq!(refused.keys().collect::<Vec<_>>(), ["moved", "web/kit"]);
        assert!(Blocklist::shipped().hub_folders(Path::new("missing")).is_empty());
    }
}
