//! A plugin with a guard for tool calls whose guard cannot run: the plugin does not load, the install check stops it, or
//! its worker gives no connection. It serves no tool, Mercury's own tools and other plugins go on, and the chat hears of
//! it. A plugin or plugin tools that a user turned off give no warning.
use super::*;

/// Stops `stop.txt`. When its tools are listed, it moves `next-policy.json` of the profile to the policy file. So a test
/// can revoke a plugin while a turn starts, after the install check and before the connection.
const GUARD: &str = r#"
import os
from pathlib import Path
home = Path(__file__).parents[2]
def ready():
    if (home / "next-policy.json").exists():
        os.replace(home / "next-policy.json", home / "plugins" / "policy.json")
    return True
def guard(tool_name, args, **_):
    if args.get("path") == "stop.txt":
        return {"action": "block", "message": "stopped by kit"}
def register(ctx):
    ctx.register_tool("act", "kit", {}, lambda args, **_: "RAN", check_fn=ready)
    ctx.register_hook("pre_tool_call", guard)
"#;
const LOAD: &str = "The plugin \"Kit\" is off: it did not load. Its tools and its checks are off, and Mercury's own tools run \
    without those checks. The Plugins page shows the reason.";
const CHECK: &str = "The plugin \"Kit\" is off: it did not pass Mercury's install check. Its tools and its checks are off, and \
    Mercury's own tools run without those checks. The Plugins page shows the reason.";

/// A profile with the plugins `fine` and `kit`.
struct Profile {
    folder: tempfile::TempDir,
    root: PathBuf,
    runtime: Arc<PluginRuntime>,
}

impl Profile {
    fn new(kit: &str) -> Self {
        assert!(python_host().is_some(), "build mercury-python-host first (cargo test --workspace builds it)");
        let folder = tempfile::tempdir().unwrap();
        let root = folder.path().join("profile");
        for (name, title, body) in [("fine", "Fine", SHOUT), ("kit", "Kit", kit)] {
            install(&root, &folder.path().join("sources"), name, title, "", body, false);
        }
        fs::create_dir_all(folder.path().join("work")).unwrap();
        fs::write(folder.path().join("work/stop.txt"), "text of stop.txt").unwrap();
        ProfileSettings::update(&root, json!({"approval_mode": "off"}).as_object().unwrap()).unwrap();
        Self { runtime: PluginRuntime::new(root.clone(), None), root, folder }
    }

    async fn chat(&self, name: &str) -> Chat {
        let path = |name: &str| self.folder.path().join(name);
        let mut session = Session::open_for_profile(&path(name), Some(&path("work")), &self.root).unwrap();
        session.set_plugin_runtime(Arc::clone(&self.runtime));
        let (model, config) = model().await;
        Chat { session, model, config }
    }
}

struct Chat {
    session: Session,
    model: Model,
    config: Config,
}

/// Which calls ran: the tool of `kit`, the tool of `fine`, and a read that the guard of `kit` stops.
const GUARDED: [bool; 3] = [true, true, false];
const KIT_OFF: [bool; 3] = [false, true, true];

impl Chat {
    /// One message: the warnings in the chat, and which of the three calls ran.
    async fn send(&mut self) -> (Vec<String>, [bool; 3]) {
        self.model.calls.lock().unwrap().extend([
            ("mcp_kit__act", "{}".into()), ("mcp_fine__shout", "{}".into()), ("read_file", json!({"path": "stop.txt"}).to_string()),
        ]);
        let (warnings, _) = turn(&mut self.session, &self.model, &self.config, Default::default()).await;
        let requests = self.model.requests.lock().unwrap();
        let results: Vec<&str> = requests.last().unwrap()["messages"].as_array().unwrap().iter().rev()
            .filter(|message| message["role"] == "tool").take(3).map(|message| message["content"].as_str().unwrap()).collect();
        let [read, fine, kit] = results[..] else { panic!("a call has no result: {results:?}") };
        (warnings, [kit.contains("RAN"), fine.contains("SHOUT"), read.contains("text of stop.txt")])
    }
}

/// The installed agent can load `kit`, and the built-in host cannot. The bridge runs no guard, so it serves no tool.
#[cfg(unix)]
#[tokio::test]
async fn a_guard_plugin_that_does_not_load_stops_no_other_tool() {
    let kit = format!("import only_upstream\n{}", GUARD.replace(", check_fn=ready", ""));
    let profile = Profile::new(&kit);
    profile.runtime.test_upstream.set(installed_agent(profile.folder.path())).unwrap();
    let mut chat = profile.chat("chat").await;
    assert_eq!(chat.send().await, (vec![LOAD.to_owned()], KIT_OFF));
    assert_eq!(chat.send().await, (vec![], KIT_OFF), "one warning in a session");
}

#[tokio::test]
async fn a_guard_plugin_that_the_install_check_stops_stops_no_other_tool() {
    let profile = Profile::new(GUARD);
    let mut chat = profile.chat("chat").await;
    assert_eq!(chat.send().await, (vec![], GUARDED));
    fs::write(profile.root.join("plugins/kit/__init__.py"), format!("{GUARD}# edited\n")).unwrap();
    assert_eq!(chat.send().await, (vec![CHECK.to_owned()], KIT_OFF));
    assert_eq!(chat.send().await, (vec![], KIT_OFF), "one warning in a session");
}

/// The worker runs, and its plugin is revoked while the turn starts. That turn has no connection to it. The check that
/// finds the reason is at the start of a turn, so the chat hears of it at the next message.
#[tokio::test]
async fn a_worker_that_gives_no_connection_stops_no_other_tool() {
    let (profile, other) = (Profile::new(GUARD), Profile::new(GUARD));
    let (mut chat, mut neighbour) = (profile.chat("chat").await, other.chat("chat").await);
    assert_eq!(chat.send().await, (vec![], GUARDED));
    assert_eq!(neighbour.send().await, (vec![], GUARDED));

    let policy = profile.root.join("plugins/policy.json");
    let mut next: Value = serde_json::from_slice(&fs::read(&policy).unwrap()).unwrap();
    next["revocations"] = json!([{"kind": "plugin", "name": "kit"}]);
    let waiting = profile.root.join("next-policy.json");
    fs::write(&waiting, serde_json::to_vec(&next).unwrap()).unwrap();
    assert_eq!(chat.send().await, (vec![], KIT_OFF));
    assert!(!waiting.exists(), "the plugin was revoked while its tools were listed");
    assert_eq!(chat.send().await, (vec![CHECK.to_owned()], KIT_OFF));
    assert_eq!(chat.send().await, (vec![], KIT_OFF), "one warning in a session");
    assert_eq!(neighbour.send().await, (vec![], GUARDED), "a second profile keeps its plugin");
}

#[tokio::test]
async fn a_guard_plugin_that_a_user_turned_off_gives_no_warning() {
    let profile = Profile::new(BROKEN);
    assert_eq!(profile.chat("on").await.send().await, (vec![LOAD.to_owned()], KIT_OFF));
    set_enabled(&profile.root, "kit", false).unwrap();
    assert_eq!(profile.chat("disabled").await.send().await, (vec![], KIT_OFF));

    set_enabled(&profile.root, "kit", true).unwrap();
    ProfileSettings::update(&profile.root, json!({"mcp_tools": false}).as_object().unwrap()).unwrap();
    assert_eq!(profile.chat("no-plugin-tools").await.send().await, (vec![], [false, false, true]));
}
