//! An SDK plugin in the engine, from the install to its unload: what a chat turn, the user and the Plugins page get.
use super::*;
use std::time::Duration;

/// `mark` adds a word to the file `marks` in the data folder of the plugin.
const START: &str = "import os, time\nfrom SDK import Plugin, ToolCall\nplugin = Plugin()\ndef mark(word):\n    with open(os.path.join(os.environ['PLUGIN_DATA'], 'marks'), 'a') as out: out.write(word + ' ')\n";
const ACT: &str = "@plugin.tool\ndef act(ctx: ToolCall, value: int) -> dict:\n    'Double it.'\n    mark('tool')\n    return {'answer': value * 2, 'session': ctx.session_id, 'task': ctx.task_id}\n";
/// Runs until its caller stops. The test fails when it runs to its end.
const WAIT: &str = "@plugin.tool\ndef wait(ctx: ToolCall) -> str:\n    'Wait until the caller stops.'\n    mark('early' if ctx.interrupted else 'started')\n    end = time.monotonic() + 60\n    while not ctx.interrupted and time.monotonic() < end: time.sleep(0.01)\n    mark('interrupted' if ctx.interrupted else 'ended')\n    return 'over'\n";

fn sdk(parts: &str) -> String {
    format!("{START}{parts}").replace("SDK", SDK)
}

/// A profile with plugins, whose installed agent would serve each of them when the engine asks it. The approval mode is
/// the default one.
struct Profile {
    fixture: tempfile::TempDir,
    root: PathBuf,
    runtime: Arc<PluginRuntime>,
    model: Model,
    config: Config,
}

/// What one turn gave: the offered plugin tools, the calls that the user was asked about, the results and the warnings.
struct Turn {
    offered: Vec<String>,
    asked: Vec<String>,
    results: Vec<String>,
    warnings: Vec<String>,
}

impl Profile {
    async fn new(plugins: &[(&str, String)]) -> Self {
        let fixture = tempfile::tempdir().unwrap();
        let (root, sources, runtime) = with_agent(fixture.path());
        fs::create_dir_all(fixture.path().join("work")).unwrap();
        for (id, code) in plugins {
            install(&root, &sources, id, id, "", code, false);
        }
        let (model, config) = model().await;
        Self { fixture, root, runtime, model, config }
    }

    fn open(&self, chat: &str) -> Session {
        let at = |name: &str| self.fixture.path().join(name);
        let mut session = Session::open_for_profile(&at(chat), Some(&at("work")), &self.root).unwrap();
        session.set_plugin_runtime(Arc::clone(&self.runtime));
        session
    }

    /// The model makes these calls. Each has its arguments and the answer of the user when Mercury asks.
    async fn turn(&self, session: &mut Session, calls: &[(&'static str, Value, bool)], cancel: crate::CancellationToken) -> Turn {
        self.model.calls.lock().unwrap().extend(calls.iter().map(|(name, arguments, _)| (*name, arguments.to_string())));
        let first = self.model.requests.lock().unwrap().len();
        let (events, received) = async_channel::unbounded();
        let run = session.run_controlled_turn(self.config.clone(), Default::default(), "Go".into(), vec![], events, cancel, Default::default());
        let user = async {
            let (mut asked, mut warnings) = (vec![], vec![]);
            while let Ok(event) = received.recv().await {
                match event {
                    Event::Approval { call, answer, .. } => {
                        let known = calls.iter().find(|(name, arguments, _)| {
                            *name == call.name && serde_json::from_str::<Value>(&call.arguments).unwrap() == *arguments
                        });
                        answer.send(known.expect("an approval for another call").2).await.unwrap();
                        asked.push(format!("{} {}", call.name, call.arguments));
                    }
                    Event::Warning(message) => warnings.push(message),
                    _ => {}
                }
            }
            (asked, warnings)
        };
        let (done, (asked, warnings)) = tokio::time::timeout(Duration::from_secs(50), async { tokio::join!(run, user) }).await.expect("the turn hangs");
        done.unwrap();
        let requests = self.model.requests.lock().unwrap();
        let offered = requests[first]["tools"].as_array().unwrap().iter()
            .map(|tool| tool["function"]["name"].as_str().unwrap().to_owned()).filter(|name| name.starts_with("mcp_")).collect();
        let results = requests.last().unwrap()["messages"].as_array().unwrap().iter().rev().take_while(|message| message["role"] == "tool")
            .map(|message| message["content"].as_str().unwrap().to_owned()).collect::<Vec<_>>().into_iter().rev().collect();
        Turn { offered, asked, results, warnings }
    }

    fn marks(&self, id: &str) -> String {
        fs::read_to_string(self.root.join("plugin-data").join(id).join("marks")).unwrap_or_default()
    }

    async fn wait_for_marks(&self, id: &str, expected: &str) {
        for _ in 0..3000 {
            if self.marks(id) == expected { return }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("expected the marks {expected:?}, got {:?}", self.marks(id));
    }
}

/// The object that a tool of the plugin returned, out of the result that the model gets.
fn returned(result: &str) -> (Value, bool) {
    let result: Value = serde_json::from_str(result).unwrap();
    let text = result["content"][0]["text"].as_str().unwrap_or_else(|| panic!("{result}"));
    (serde_json::from_str(text).unwrap(), result["isError"].as_bool().unwrap())
}

/// The plugin is installed as a user installs it, and the page shows its tool. The user is asked before each call, and
/// the function runs only for a call that is allowed and has good arguments.
#[tokio::test]
async fn an_installed_sdk_tool_runs_when_the_user_approves_it() {
    let profile = Profile::new(&[("kit", sdk(ACT))]).await;
    for _ in 0..2 {
        let status = profile.runtime.inventory().await.remove(0);
        assert_eq!((status.id.as_str(), status.issue), ("kit", None));
        assert_eq!(status.contributions, [PluginContribution { kind: ContributionKind::Tool, key: "act".into() }]);
        assert_eq!(status.unsupported, [""; 0]);
    }
    let mut first = profile.open("first");
    let calls = [
        ("mcp_kit__act", json!({"value": 4}), true),
        ("mcp_kit__act", json!({"value": 5}), false),
        ("mcp_kit__act", json!({"value": "x"}), true),
    ];
    let turn = profile.turn(&mut first, &calls, Default::default()).await;
    assert_eq!(turn.offered, ["mcp_kit__act"], "the installed agent serves nothing");
    assert_eq!(turn.asked, [r#"mcp_kit__act {"value":4}"#, r#"mcp_kit__act {"value":5}"#, r#"mcp_kit__act {"value":"x"}"#]);
    assert_eq!(turn.warnings, [""; 0]);
    let (answer, failed) = returned(&turn.results[0]);
    assert_eq!((&answer["answer"], failed), (&json!(8), false), "{answer}");
    assert!(turn.results[1].contains("The user denied this tool request"), "{}", turn.results[1]);
    let refused = "act: invalid arguments. value: Input should be a valid integer; got str 'x'. The tool was NOT invoked.";
    assert_eq!(returned(&turn.results[2]), (json!({"error": refused, "error_type": "invalid_arguments"}), true));
    assert_eq!(profile.marks("kit"), "tool ", "the function ran for a denied call or for bad arguments");

    let turn = profile.turn(&mut profile.open("second"), &calls[..1], Default::default()).await;
    let (other, _) = returned(&turn.results[0]);
    for key in ["session", "task"] {
        assert!(answer[key].as_str().is_some_and(|id| !id.is_empty()), "no {key}: {answer}");
        assert_ne!(answer[key], other[key], "each chat and each call has its own {key}");
    }
}

/// The user stops the reply while the tool runs. The function sees that, and its plugin goes on.
#[tokio::test]
async fn an_sdk_tool_sees_that_the_user_stopped_the_turn() {
    let profile = Profile::new(&[("kit", sdk(&format!("{ACT}{WAIT}")))]).await;
    let cancel = crate::CancellationToken::new();
    let mut chat = profile.open("chat");
    let wait = [("mcp_kit__wait", json!({}), true)];
    let turn = profile.turn(&mut chat, &wait, cancel.clone());
    let stop = async {
        profile.wait_for_marks("kit", "started ").await;
        cancel.cancel();
    };
    let (turn, ()) = tokio::join!(turn, stop);
    assert_eq!(turn.offered, ["mcp_kit__act", "mcp_kit__wait"]);
    profile.wait_for_marks("kit", "started interrupted ").await;
    let turn = profile.turn(&mut chat, &[("mcp_kit__act", json!({"value": 1}), true)], Default::default()).await;
    assert_eq!(returned(&turn.results[0]).0["answer"], 2);
    assert_eq!(profile.marks("kit"), "started interrupted tool ");
}

/// The prefix `mcp_fit__` has 9 characters, so a name of 55 is the longest that fits. One name that is too long turns the
/// whole plugin off, with a message that has the name and the limit.
#[tokio::test]
async fn an_sdk_tool_name_of_55_letters_runs_and_56_turn_the_plugin_off() {
    let (fits, over) = ("a".repeat(55), "a".repeat(56));
    let named = |name: &str| ACT.replace("def act(", &format!("def {name}("));
    let profile = Profile::new(&[("big", sdk(&format!("{ACT}{}", named(&over)))), ("fit", sdk(&named(&fits)))]).await;
    let issues: Vec<_> = profile.runtime.inventory().await.into_iter().map(|status| (status.id, status.issue)).collect();
    let limit = format!("MCP tool name \"{over}\" is too long: 65 characters with its prefix, and the limit is 64");
    assert_eq!(issues, [("big".to_owned(), Some(limit)), ("fit".to_owned(), None)]);
    let called: &'static str = Box::leak(format!("mcp_fit__{fits}").into_boxed_str());
    let turn = profile.turn(&mut profile.open("chat"), &[(called, json!({"value": 3}), true)], Default::default()).await;
    assert!(turn.offered.iter().any(|name| name == called), "{:?}", turn.offered);
    assert!(!turn.offered.iter().any(|name| name == "mcp_big__act" || name.ends_with(&over)), "{:?}", turn.offered);
    assert_eq!(returned(&turn.results[0]).0["answer"], 6);
}

/// The host is healthy when the engine refuses the name, so the engine asks the bridge. The bridge finds the SDK import
/// and runs no code of the plugin. The chat hears that the plugin is off, and the plugin beside it works.
#[cfg(unix)]
#[tokio::test]
async fn the_installed_agent_does_not_run_an_sdk_plugin_with_a_name_that_is_too_long() {
    let marks = tempfile::tempdir().unwrap();
    let mark = marks.path().join("imports");
    let import = format!("import sys\nwith open({mark:?}, 'a') as out: out.write('host ' if 'mercury_plugin_sdk' in sys.modules else 'agent ')\n");
    let act = ACT.replace("value: int", "path: str").replace("value * 2", "path");
    let over = act.replace("def act(", &format!("def {}(", "a".repeat(56)));
    let (served, results, warnings) = bridged(&[
        ("big", "", sdk(&format!("{act}{over}{import}"))), ("fit", "", sdk(&act)),
    ], &[], &["mcp_fit__act"]).await;
    assert_eq!(served, ["fit"]);
    assert_eq!(returned(&results[0]).0["answer"], "note.txt");
    assert_eq!(warnings, ["The plugin \"big\" is off: it did not load. Its tools and its checks are off, and Mercury's own \
        tools run without those checks. The Plugins page shows the reason."]);
    let imports = fs::read_to_string(mark).unwrap();
    assert!(imports.contains("host") && !imports.contains("agent"), "{imports}");
}

/// Another plugin checks tool calls. Its check is asked for an SDK tool too, as for each tool.
#[tokio::test]
async fn a_check_of_another_plugin_blocks_an_sdk_tool() {
    let check = "def check(tool_name, args, **_):\n    if tool_name.endswith('act') and args.get('value') == 1: return {'action': 'block', 'message': 'GUARDED'}\ndef register(ctx): ctx.register_hook('pre_tool_call', check)\n";
    let profile = Profile::new(&[("guard", check.into()), ("kit", sdk(ACT))]).await;
    let calls = [("mcp_kit__act", json!({"value": 1}), true), ("mcp_kit__act", json!({"value": 2}), true)];
    let turn = profile.turn(&mut profile.open("chat"), &calls, Default::default()).await;
    assert!(turn.results[0].contains("GUARDED"), "{}", turn.results[0]);
    assert_eq!(returned(&turn.results[1]).0["answer"], 4);
    assert_eq!((turn.asked.len(), profile.marks("kit").as_str()), (1, "tool "), "a blocked call needs no approval");
}

const SETUP: &str = "@plugin.setup\ndef ready(ctx):\n    mark('setup')\n    ctx.on_cleanup(lambda: mark('cleanup'))\n    return lambda: mark('returned')\n";
/// A background task that runs until the plugin unloads. The tool waits for its start.
const TASK: &str = "import asyncio, threading\nbeats = threading.Event()\nasync def beat():\n    beats.set()\n    try: await asyncio.sleep(600)\n    finally: mark('task-ended')\n";

/// All chats of a profile share one process, so `setup` runs one time for them. The unload runs each cleanup one time,
/// and ends the background task after that. The next message starts the plugin again.
#[tokio::test]
async fn setup_runs_one_time_for_two_chats_and_the_unload_cleans_up_one_time() {
    let setup = SETUP.replace("    mark('setup')\n", "    mark('setup')\n    ctx.spawn(beat())\n");
    let act = ACT.replace("mark('tool')", "beats.wait(20); mark('tool')");
    let profile = Profile::new(&[("kit", sdk(&format!("{TASK}{setup}{act}")))]).await;
    let call = [("mcp_kit__act", json!({"value": 4}), true)];
    let (mut first, mut second) = (profile.open("first"), profile.open("second"));
    for session in [&mut first, &mut second] {
        let turn = profile.turn(session, &call, Default::default()).await;
        assert_eq!((returned(&turn.results[0]).0["answer"].clone(), turn.warnings.len()), (json!(8), 0));
    }
    let status = profile.runtime.inventory().await.remove(0);
    assert_eq!((status.issue, status.unsupported), (None, vec![]));
    profile.turn(&mut first, &call, Default::default()).await;
    let used = "setup tool tool tool ";
    assert_eq!(profile.marks("kit"), used);
    let ended = format!("{used}returned cleanup task-ended ");
    for _ in 0..2 {
        profile.runtime.unload().await;
        assert_eq!(profile.marks("kit"), ended);
    }
    profile.turn(&mut second, &call, Default::default()).await;
    assert_eq!(profile.marks("kit"), format!("{ended}setup tool "));
}

/// The host started the plugin, and the engine then refuses a tool name. The plugin beside it stays on.
#[tokio::test]
async fn cleanup_of_an_sdk_plugin_runs_one_time_after_a_refused_name() {
    let over = ACT.replace("def act(", &format!("def {}(", "a".repeat(56)));
    let profile = Profile::new(&[("big", sdk(&format!("{SETUP}{over}"))), ("fit", sdk(&format!("{SETUP}{ACT}")))]).await;
    let ended = "setup returned cleanup ";
    for _ in 0..2 {
        let [big, fit] = profile.runtime.inventory().await.try_into().ok().unwrap();
        assert!(big.issue.is_some_and(|issue| issue.contains("the limit is 64")));
        assert_eq!((fit.issue, profile.marks("big").as_str(), profile.marks("fit").as_str()), (None, ended, "setup "));
    }
    profile.runtime.unload().await;
    assert_eq!([profile.marks("big"), profile.marks("fit")], [ended, ended]);
}

/// The installed agent would serve the plugin when the engine asks it. It is not asked, also not after the engine forgot
/// the failed start. Each chat hears of it one time, and the plugin beside it works.
#[tokio::test]
async fn a_failed_setup_closes_the_bridge_and_warns_each_chat_one_time() {
    let fails = SETUP.replace("return lambda: mark('returned')", "raise ValueError('text of the plugin')");
    let profile = Profile::new(&[("kit", sdk(&format!("{fails}{ACT}"))), ("other", sdk(ACT))]).await;
    let off = "The plugin \"kit\" is off: it did not load. Its tools and its checks are off, and Mercury's own tools run \
        without those checks. The Plugins page shows the reason.";
    let (mut first, mut second) = (profile.open("first"), profile.open("second"));
    for session in [&mut first, &mut second] {
        let turn = profile.turn(session, &[("mcp_other__act", json!({"value": 4}), true)], Default::default()).await;
        assert_eq!(turn.offered, ["mcp_other__act"]);
        assert_eq!(returned(&turn.results[0]).0["answer"], 8);
        assert_eq!(turn.warnings, [off]);
    }
    tokio::time::sleep(Duration::from_millis(5100)).await;
    let calls = [("mcp_kit__act", json!({"value": 4}), true), ("mcp_kit__bridged", json!({}), true)];
    let turn = profile.turn(&mut first, &calls, Default::default()).await;
    assert_eq!((turn.offered, turn.warnings), (vec!["mcp_other__act".to_owned()], vec![]));
    assert!(turn.results.iter().all(|result| result.contains("Tool is unavailable for this turn")), "{:?}", turn.results);
    let issue = profile.runtime.inventory().await.remove(0).issue;
    assert_eq!(issue.as_deref(), Some("RuntimeError: Plugin activation failed: ValueError"), "no text of the plugin");
    let marks = profile.marks("kit");
    let starts = marks.matches("setup ").count();
    assert!(starts > 1, "it did not start again: {marks}");
    assert_eq!(marks, "setup cleanup ".repeat(starts));
}
