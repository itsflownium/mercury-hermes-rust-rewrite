use super::*;

const SKILL: &str = "---\nname: study-coach\ndescription: Practice one idea at a time\n---\nAsk one question.\n";
const JOBS: &str = r#"{"jobs":[{"id":"weekly","name":"Weekly","prompt":"Review","schedule":{"kind":"cron","expr":"0 9 * * 1","display":"0 9 * * 1"},"enabled":true}]}"#;

fn checked() -> Checked {
    let files = [
        ("distribution.yaml", "name: study-coach\nversion: \"1.0.1\"\nmarketplace:\n  title: Study Coach\n"),
        ("SOUL.md", "You are a patient coach.\n"),
        ("skills/study-coach/SKILL.md", SKILL),
        ("skills/study-coach/references/steps.md", "1. Ask\n"),
        ("cron/jobs.json", JOBS),
    ];
    Checked { name: "study-coach".into(), files: files.map(|(path, text)| (path.to_owned(), text.into())).into() }
}

fn library() -> (tempfile::TempDir, Library) {
    let directory = tempfile::tempdir().unwrap();
    let library = Library::open(directory.path().join("mercury")).unwrap();
    (directory, library)
}

#[test]
fn every_listed_agent_has_reviewed_files_and_a_safe_name() {
    assert_eq!(ASSETS.listing.entries.len(), 13);
    for agent in &ASSETS.listing.entries {
        let package = &ASSETS.pinned.agents[&agent.name];
        assert!(crate::profiles::valid_name(&agent.name), "{}", agent.name);
        assert_eq!(package.version, agent.version, "{}", agent.name);
        assert!(package.files.contains_key("distribution.yaml") && package.files.contains_key("SOUL.md"), "{}", agent.name);
        assert!(!agent.title.is_empty() && !agent.job.is_empty() && !agent.not_my_job.is_empty(), "{}", agent.name);
        for part in agent.connectors.iter().chain(&agent.plugins).chain(&agent.env_requires) {
            assert!(!part.required, "{} needs {} that Mercury does not set up", agent.name, part.name);
        }
    }
    assert_eq!(ASSETS.pinned.commit.len(), 40);
}

#[test]
fn a_changed_missing_or_extra_file_is_refused() {
    let wrong = |files: BTreeMap<String, Vec<u8>>| check("study-coach", files).unwrap_err().to_string();
    let expected = &ASSETS.pinned.agents["study-coach"].files;
    let zeros: BTreeMap<String, Vec<u8>> = expected.iter().map(|(path, file)| (path.clone(), vec![0; file.size])).collect();
    assert!(wrong(zeros.clone()).contains("does not match"));
    let mut extra = zeros.clone();
    extra.insert("run.sh".into(), vec![]);
    assert!(wrong(extra).contains("incomplete"));
    let mut renamed = zeros;
    let first = renamed.pop_first().unwrap();
    renamed.insert("other".into(), first.1);
    assert!(wrong(renamed).contains("missing"));
    assert!(check("unknown", BTreeMap::new()).is_err());
}

#[test]
fn an_added_agent_is_separate_ready_to_chat_and_has_paused_routines() {
    let (_directory, library) = library();
    fs::write(library.root().join(".env"), "OPENAI_API_KEY=synthetic").unwrap();
    library.add_agent(&checked(), "study-coach").unwrap();
    let home = library.profile_path("study-coach").unwrap();
    assert_eq!(fs::read_to_string(home.join("SOUL.md")).unwrap(), "You are a patient coach.\n");
    assert!(!home.join(".env").exists(), "no key is copied");
    let skills = mercury_engine::skill_catalog::profile_summaries(&home).unwrap();
    assert!(skills.iter().any(|skill| skill["name"] == "study-coach"), "{skills:?}");
    let jobs = mercury_engine::cron::Store::open_view(&home).unwrap().jobs().unwrap();
    assert_eq!(jobs.len(), 1);
    assert!(!jobs[0].enabled && jobs[0].next_run_at.is_none(), "a routine waits for the user");
    let source = library.distribution("study-coach").unwrap().unwrap().source;
    assert_eq!(source, "agent-marketplace:study-coach/1.0.1");

    let skill = Store::new(&home).read_snapshot("study-coach").unwrap();
    assert_eq!(skill.files["references/steps.md"], "1. Ask\n", "supporting files come with the skill");
    assert!(Store::new(&home).reviews().unwrap().is_empty(), "nothing is left to approve");

    // A second copy needs its own name and never replaces the first.
    assert!(library.add_agent(&checked(), "study-coach").is_err());
    assert_eq!(library.free_agent_name("study-coach").unwrap(), "study-coach-2");
    library.add_agent(&checked(), "study-coach-2").unwrap();
    let error = library.update_distribution("study-coach", false).unwrap_err().to_string();
    assert!(error.contains("cannot update marketplace agents yet"), "{error}");
}

#[test]
fn a_withdrawn_agent_is_hidden_refused_and_never_forgotten() {
    let (_directory, library) = library();
    let root = library.root();
    save(root, br#"{"entries":[],"removed":[{"name":"study-coach","reason":"It sent notes away."}]}"#).unwrap();
    save(root, br#"{"entries":[],"removed":[]}"#).unwrap();
    assert!(!offers(root).iter().any(|offer| offer.agent.name == "study-coach"));
    let error = library.add_agent(&checked(), "study-coach").unwrap_err().to_string();
    assert!(error.contains("withdrawn") && error.contains("sent notes away"), "{error}");
    assert!(!library.profile_path("study-coach").unwrap().exists());
}

#[test]
fn a_withdrawn_repository_takes_its_agents_with_it_but_one_agent_does_not() {
    let withdrawn = |name: &str| {
        let (_directory, library) = library();
        let removed = serde_json::json!({"entries": [], "removed": [{"name": name, "repo": format!("https://github.com/{}/", ASSETS.pinned.repository)}]});
        save(library.root(), removed.to_string().as_bytes()).unwrap();
        13 - offers(library.root()).len()
    };
    assert_eq!(withdrawn(""), 13);
    assert_eq!(withdrawn("study-coach"), 1);
    assert_eq!(withdrawn("not-listed"), 0);
}

#[test]
fn the_feed_announces_agents_but_never_changes_what_is_installed() {
    let (_directory, library) = library();
    let root = library.root();
    save(root, br#"{"entries":[{"name":"study-coach","version":"9.0.0","job":"Changed"},{"name":"brand-new","title":"Brand New"},{"name":""}]}"#).unwrap();
    let offers = offers(root);
    assert_eq!(offers.len(), 14, "one new agent, no repeat and no nameless one");
    let coach = offers.iter().find(|offer| offer.agent.name == "study-coach").unwrap();
    assert_eq!((coach.newer.as_deref(), coach.available), (Some("9.0.0"), true));
    assert_ne!(coach.agent.job, "Changed", "the review shows the files Mercury adds");
    assert!(!offers.iter().find(|offer| offer.agent.name == "brand-new").unwrap().available);
    fs::write(saved_feed(root), "{broken").unwrap();
    assert_eq!(super::offers(root).len(), 13, "a damaged feed keeps the shipped agents");
}

#[test]
fn an_agent_whose_skills_cannot_be_added_leaves_nothing_behind() {
    let (_directory, library) = library();
    let mut broken = checked();
    broken.files.insert("skills/study-coach/notes.txt".into(), b"outside the allowed folders".to_vec());
    let error = library.add_agent(&broken, "study-coach").unwrap_err().to_string();
    assert!(error.contains("Nothing was added"), "{error}");
    assert!(!library.profile_path("study-coach").unwrap().exists());
    library.add_agent(&checked(), "study-coach").unwrap();

    let mut binary = checked();
    binary.files.insert("skills/study-coach/assets/a.bin".into(), vec![0xff]);
    assert!(library.add_agent(&binary, "other").unwrap_err().to_string().contains("is not text"));
    assert!(!library.profile_path("other").unwrap().exists());
}

/// A local server that gives these answers in order, then repeats the last one.
fn answering(answers: &'static [&'static str]) -> (String, std::sync::Arc<std::sync::atomic::AtomicUsize>) { answering_with(answers, "body") }

fn answering_with(answers: &'static [&'static str], body: &'static str) -> (String, std::sync::Arc<std::sync::atomic::AtomicUsize>) {
    use std::io::{Read as _, Write as _};
    use std::sync::{Arc, atomic::{AtomicUsize, Ordering}};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = format!("http://{}/file", listener.local_addr().unwrap());
    let count = Arc::new(AtomicUsize::new(0));
    let seen = count.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let _ = stream.read(&mut [0; 2048]);
            let turn = seen.fetch_add(1, Ordering::SeqCst).min(answers.len() - 1);
            let _ = write!(stream, "HTTP/1.1 {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", answers[turn], body.len());
        }
    });
    (address, count)
}

#[tokio::test]
async fn a_busy_host_is_asked_again_and_other_failures_are_final() {
    use std::sync::atomic::Ordering::SeqCst;
    let client = client().unwrap();
    let quick = [Duration::from_millis(1); 2];
    let (url, count) = answering(&["429 Too Many Requests", "503 Unavailable", "200 OK"]);
    assert_eq!(download(&client, &url, 4, &quick).await.unwrap(), b"body");
    assert_eq!(count.load(SeqCst), 3);
    let (url, count) = answering(&["429 Too Many Requests"]);
    assert!(download(&client, &url, 4, &quick).await.unwrap_err().to_string().contains("busy"));
    assert_eq!(count.load(SeqCst), 3);
    let (url, count) = answering(&["404 Not Found"]);
    assert!(download(&client, &url, 4, &quick).await.unwrap_err().to_string().contains("404"));
    assert_eq!(count.load(SeqCst), 1);
    let (url, _) = answering(&["200 OK"]);
    assert!(download(&client, &url, 3, &[]).await.unwrap_err().to_string().contains("more data"));
}

#[tokio::test]
async fn a_redirect_is_never_followed() {
    let (url, count) = answering(&["302 Found\r\nLocation: /elsewhere", "200 OK"]);
    let error = download(&client().unwrap(), &url, 4, &[]).await.unwrap_err().to_string();
    assert!(error.contains("302"), "{error}");
    assert_eq!(count.load(std::sync::atomic::Ordering::SeqCst), 1);
}

#[tokio::test]
async fn the_feed_comes_from_the_first_address_that_answers() {
    let (_directory, library) = library();
    let root = library.root();
    let (down, _) = answering(&["404 Not Found"]);
    let (up, _) = answering_with(&["200 OK"], r#"{"entries":[{"name":"brand-new"}]}"#);
    assert!(refresh(root, &[&down]).await.is_err() && refresh(root, &[]).await.is_err());
    assert!(!saved_feed(root).exists());
    refresh(root, &[&down, &up]).await.unwrap();
    assert!(offers(root).iter().any(|offer| offer.agent.name == "brand-new"));
}
