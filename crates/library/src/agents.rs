//! Ready-made agents from the upstream marketplace.
//!
//! Each agent is a profile distribution in the upstream repository. Mercury ships the listing it
//! reviewed and the digest of every file at one commit, so an agent is added only when each
//! downloaded byte matches. The published feed can withdraw an agent or announce a newer one. It
//! never changes what Mercury installs.
use crate::{Library, distribution::Report, native_backup::sha256};
use anyhow::{Context, Result, bail, ensure};
use mercury_engine::managed_skills::{FileEdit, Operation, ProposalOrigin, ProposalSource, SkillAction, Store};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
    sync::LazyLock,
    time::Duration,
};

/// Where the feed is published, in the order to ask.
pub const FEEDS: &[&str] = &[
    "https://hermes-assets.nousresearch.com/api/agent-catalog.json",
    "https://hermes-agent.nousresearch.com/docs/api/agent-catalog.json",
];
/// 8 MiB.
const MAX_FEED: usize = 8_388_608;
/// Waits before asking again when the file host limits requests.
const RETRIES: [Duration; 3] = [Duration::from_secs(2), Duration::from_secs(6), Duration::from_secs(15)];
/// What an added agent records as its source. It is not a path or a repository.
pub(crate) const SOURCE_PREFIX: &str = "agent-marketplace:";

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default)]
pub struct Starter {
    pub label: String,
    pub prompt: String,
}

/// A skill, routine, connection or variable an agent lists.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default)]
pub struct Part {
    pub name: String,
    pub title: String,
    pub description: String,
    pub schedule: String,
    pub required: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default)]
pub struct Agent {
    pub name: String,
    pub title: String,
    pub description: String,
    pub maintainer: String,
    pub tier: String,
    pub category: String,
    pub version: String,
    pub toolsets: Vec<String>,
    pub job: String,
    pub not_my_job: String,
    pub instructions: String,
    pub starters: Vec<Starter>,
    /// The agent's skills.
    pub playbooks: Vec<Part>,
    pub routines: Vec<Part>,
    pub connectors: Vec<Part>,
    pub plugins: Vec<Part>,
    pub mcp_servers: Vec<Part>,
    pub env_requires: Vec<Part>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize)]
#[serde(default)]
pub struct Removed {
    pub name: String,
    pub repo: String,
    pub reason: String,
    pub date: String,
}

#[derive(Clone, Default, Deserialize, Serialize)]
struct Feed {
    entries: Vec<Agent>,
    #[serde(default)]
    removed: BTreeSet<Removed>,
}

/// An agent as this Mercury can offer it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Offer {
    pub agent: Agent,
    /// Mercury has reviewed these files and can add the agent.
    pub available: bool,
    /// A newer version the feed lists and this Mercury has not reviewed.
    pub newer: Option<String>,
}

#[derive(Deserialize)]
struct Pinned {
    repository: String,
    commit: String,
    folder: String,
    agents: BTreeMap<String, Package>,
}

#[derive(Deserialize)]
struct Package {
    version: String,
    files: BTreeMap<String, File>,
}

#[derive(Deserialize)]
struct File {
    sha256: String,
    size: usize,
}

#[derive(Deserialize)]
struct Assets {
    listing: Feed,
    pinned: Pinned,
}

/// The reviewed listing and file digests, compressed like the other shipped catalogs.
static ASSETS: LazyLock<Assets> = LazyLock::new(|| {
    let packed = flate2::read::GzDecoder::new(&include_bytes!("../assets/agents.json.gz")[..]);
    serde_json::from_reader(packed).expect("the shipped agent catalog is valid")
});

fn saved_feed(root: &Path) -> PathBuf {
    root.join("cache").join("agent-catalog.json")
}

fn parse(bytes: &[u8]) -> Result<Feed> {
    ensure!(bytes.len() <= MAX_FEED, "The agent list is too large");
    serde_json::from_slice(bytes).context("The agent list could not be read")
}

/// The saved feed, or an empty one. Damage never hides the shipped agents.
fn saved(root: &Path) -> Feed {
    fs::read(saved_feed(root)).ok().and_then(|bytes| parse(&bytes).ok()).unwrap_or_default()
}

fn withdrawn<'a>(feed: &'a Feed, name: &str) -> Option<&'a Removed> {
    let own = format!("github.com/{}", ASSETS.pinned.repository.to_lowercase());
    ASSETS.listing.removed.iter().chain(&feed.removed).find(|entry| {
        entry.name == name || (entry.name.is_empty() && entry.repo.to_lowercase().trim_end_matches('/').ends_with(&own))
    })
}

/// Every agent to show: the reviewed ones first, then any the feed lists and Mercury cannot add yet.
pub fn offers(root: &Path) -> Vec<Offer> {
    let feed = saved(root);
    let live = |name: &str| feed.entries.iter().find(|agent| agent.name == name);
    let reviewed = ASSETS.listing.entries.iter().map(|agent| Offer {
        newer: live(&agent.name).filter(|live| live.version != agent.version).map(|live| live.version.clone()),
        available: true,
        agent: agent.clone(),
    });
    let later = feed
        .entries
        .iter()
        .filter(|agent| !agent.name.is_empty() && !ASSETS.pinned.agents.contains_key(&agent.name))
        .map(|agent| Offer { agent: agent.clone(), available: false, newer: None });
    reviewed.chain(later).filter(|offer| withdrawn(&feed, &offer.agent.name).is_none()).collect()
}

/// Keep a downloaded feed. A withdrawal is never forgotten, whatever a later feed says.
fn save(root: &Path, bytes: &[u8]) -> Result<()> {
    use std::io::Write as _;
    let mut feed = parse(bytes)?;
    feed.removed.extend(saved(root).removed);
    let path = saved_feed(root);
    let folder = path.parent().context("The profile has no cache folder")?;
    fs::create_dir_all(folder)?;
    let mut file = tempfile::NamedTempFile::new_in(folder)?;
    file.write_all(&serde_json::to_vec(&feed)?)?;
    file.persist(&path).context("Could not save the agent list")?;
    Ok(())
}

fn client() -> Result<reqwest::Client> {
    // Every address is a fixed one, so a redirect is never expected.
    Ok(reqwest::Client::builder().timeout(Duration::from_secs(60)).redirect(reqwest::redirect::Policy::none()).build()?)
}

/// A busy answer is worth another try. Every other failure is final.
fn busy(status: reqwest::StatusCode) -> bool {
    status == reqwest::StatusCode::TOO_MANY_REQUESTS || status.is_server_error()
}

async fn request(client: &reqwest::Client, url: &str, retries: &[Duration]) -> Result<reqwest::Response> {
    for wait in retries {
        let response = client.get(url).send().await.context("Could not reach the marketplace")?;
        if !busy(response.status()) {
            return Ok(response);
        }
        tokio::time::sleep(*wait).await;
    }
    client.get(url).send().await.context("Could not reach the marketplace")
}

async fn download(client: &reqwest::Client, url: &str, limit: usize, retries: &[Duration]) -> Result<Vec<u8>> {
    let mut response = request(client, url, retries).await?;
    ensure!(!busy(response.status()), "The marketplace is busy. Try again in a few minutes");
    ensure!(response.status().is_success(), "The marketplace answered {}", response.status());
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        ensure!(chunk.len() <= limit - body.len(), "The marketplace sent more data than expected");
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

/// Read the feed from the first address that answers and keep it for this installation.
pub async fn refresh(root: &Path, feeds: &[&str]) -> Result<()> {
    let client = client()?;
    let mut failure = None;
    for url in feeds {
        match download(&client, url, MAX_FEED, &[]).await.and_then(|bytes| save(root, &bytes)) {
            Ok(()) => return Ok(()),
            Err(error) => failure = Some(error),
        }
    }
    Err(failure.context("No marketplace address is set")?)
}

/// The downloaded files of one reviewed agent, each already matched to its digest.
#[derive(Debug)]
pub struct Checked {
    name: String,
    files: BTreeMap<String, Vec<u8>>,
}

fn check(name: &str, files: BTreeMap<String, Vec<u8>>) -> Result<Checked> {
    let package = ASSETS.pinned.agents.get(name).with_context(|| format!("Mercury cannot add {name} yet"))?;
    ensure!(files.len() == package.files.len(), "{name} is incomplete. Nothing was added");
    for (path, expected) in &package.files {
        let bytes = files.get(path).with_context(|| format!("{name} is missing {path}. Nothing was added"))?;
        ensure!(bytes.len() == expected.size && sha256(bytes) == expected.sha256, "{path} does not match the reviewed {name}. Nothing was added");
    }
    Ok(Checked { name: name.to_owned(), files })
}

/// Download a reviewed agent and check every file. This writes nothing.
pub async fn fetch(name: &str) -> Result<Checked> {
    let package = ASSETS.pinned.agents.get(name).with_context(|| format!("Mercury cannot add {name} yet"))?;
    let client = client()?;
    let mut files = BTreeMap::new();
    for (path, file) in &package.files {
        let url = format!("https://raw.githubusercontent.com/{}/{}/{}/{name}/{path}", ASSETS.pinned.repository, ASSETS.pinned.commit, ASSETS.pinned.folder);
        files.insert(path.clone(), download(&client, &url, file.size, &RETRIES).await.with_context(|| format!("Could not download {path}"))?);
    }
    check(name, files)
}

/// The agent's skill folders as new managed skills. Mercury reads skills from that library, not
/// from files in the profile.
fn skill_operations(files: &BTreeMap<String, Vec<u8>>) -> Result<Vec<Operation>> {
    let folders = files.keys().filter_map(|path| path.strip_suffix("SKILL.md")).filter(|folder| folder.starts_with("skills/"));
    folders
        .map(|folder| {
            let name = folder.trim_end_matches('/').rsplit('/').next().unwrap_or_default().to_owned();
            let inside = files.iter().filter_map(|(path, bytes)| Some((path.strip_prefix(folder)?, bytes)));
            let files = inside
                .map(|(path, bytes)| {
                    let content = String::from_utf8(bytes.clone()).with_context(|| format!("{folder}{path} is not text"))?;
                    Ok(FileEdit::Put { path: path.to_owned(), content })
                })
                .collect::<Result<_>>()?;
            Ok(Operation { name, action: SkillAction::Create, expected_revision: None, files })
        })
        .collect()
}

/// Turn on the agent's skills in its new profile. The user approved them by adding the agent.
fn add_skills(home: &Path, agent: &str, operations: Vec<Operation>) -> Result<()> {
    if operations.is_empty() {
        return Ok(());
    }
    let store = Store::new(home);
    let key = sha256(format!("{SOURCE_PREFIX}{agent}").as_bytes());
    let fingerprint = sha256(&serde_json::to_vec(&operations)?);
    let source = ProposalSource { origin: ProposalOrigin::ProfileImport, session_id: None };
    let review = store.propose_command_from(&key, &fingerprint, operations, source)?;
    store.resolve(&review.id, &review.revision, true)?;
    Ok(())
}

/// The source an update must not treat as a folder or repository.
pub(crate) fn refuse_update(source: &str) -> Result<()> {
    if source.starts_with(SOURCE_PREFIX) {
        bail!("Mercury cannot update marketplace agents yet. Add the agent again under another name to get a newer version");
    }
    Ok(())
}

impl Library {
    /// Add a checked agent as its own profile. Its routines arrive paused and no account, key or
    /// setting is copied from another profile.
    pub fn add_agent(&self, checked: &Checked, name: &str) -> Result<Report> {
        let registry = self.registry()?;
        if let Some(entry) = withdrawn(&saved(registry.root()), &checked.name) {
            let reason = if entry.reason.is_empty() { "No reason was given." } else { &entry.reason };
            bail!("{} was withdrawn from the marketplace. {reason}", checked.name);
        }
        let stage = tempfile::tempdir()?;
        for (path, bytes) in &checked.files {
            let file = stage.path().join(path);
            fs::create_dir_all(file.parent().context("An agent file has no folder")?)?;
            fs::write(file, bytes)?;
        }
        let version = &ASSETS.pinned.agents[&checked.name].version;
        let skills = skill_operations(&checked.files)?;
        let report = registry.install_package(stage.path(), format!("{SOURCE_PREFIX}{}/{version}", checked.name), name)?;
        if let Err(error) = add_skills(&registry.profile_path(name)?, &checked.name, skills) {
            registry.delete_profile(name).context("The agent is incomplete and could not be removed. Delete it from Agents")?;
            return Err(error.context("The agent's skills could not be added. Nothing was added"));
        }
        Ok(report)
    }

    /// A free profile name for an agent: its own, or the next numbered one.
    pub fn free_agent_name(&self, agent: &str) -> Result<String> {
        let taken: BTreeSet<String> = self.registry()?.profiles()?.into_iter().map(|profile| profile.name).collect();
        let numbered = (2..1000).map(|number| format!("{agent}-{number}"));
        std::iter::once(agent.to_owned()).chain(numbered).find(|name| !taken.contains(name)).context("Choose another name for this agent")
    }
}

#[cfg(test)]
mod tests;
