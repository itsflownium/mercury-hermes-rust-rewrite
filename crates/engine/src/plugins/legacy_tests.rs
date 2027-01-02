//! legacy: the engine with the adapter for old plugins (python-host/src/legacy/), from the host to the chat. Remove this
//! file with that folder.
use super::*;

/// Loads only without its command line command. Its guard stops the file `stop.txt`, and for the file `deep.txt` it asks
/// for a part that Mercury does not have and hides the error.
const KIT: &str = r#"
import time
def guard(tool_name, args, **_):
    if args.get("path") == "stop.txt":
        return {"action": "block", "message": "stopped by kit"}
    if args.get("path") == "deep.txt":
        try:
            from hermes_cli.config import load_config
        except ImportError:
            pass
def register(ctx):
    ctx.register_tool("act", "kit", {"name": "act", "parameters": {"type": "object"}}, lambda args, **_: "RAN")
    ctx.register_command("wait", lambda raw: time.sleep(8))
    ctx.register_command("spoil", lambda raw: ctx.register_hook("\ud800", guard))  # No JSON reader takes this name.
    ctx.register_hook("pre_tool_call", guard)
    ctx.register_cli_command("kit", "Set up kit", lambda parser: None)
"#;
const PARTIAL: &str = "The plugin \"Kit\" is on, but some of its parts do not work in Mercury. The Plugins page shows which parts, and why.";
const MIDDLEWARE: &str = "The plugin \"Kit\" is on, but its middleware does not run, because Mercury runs no plugin middleware. If that \
    middleware checks tool calls, this check does not run either. The Plugins page shows each part that does not work.";
const OFF: &str = "The plugin \"Kit\" is off: its check of tool calls cannot run. Its tools and its checks are off, and Mercury's own \
    tools run without those checks. The Plugins page shows the reason.";

struct Fixture {
    folder: tempfile::TempDir,
    runtime: Arc<PluginRuntime>,
}

impl Fixture {
    fn new(plugins: &[(&str, &str, &str, &str)]) -> Self {
        Self::with_package(plugins, "")
    }

    /// The plugin `kit` has this text as its package `guardkit`.
    fn with_package(plugins: &[(&str, &str, &str, &str)], package: &str) -> Self {
        assert!(python_host().is_some(), "build mercury-python-host first (cargo test --workspace builds it)");
        let folder = tempfile::tempdir().unwrap();
        let root = folder.path().join("profile");
        let packages = folder.path().join("sources/kit-packages");
        fs::create_dir_all(&packages).unwrap();
        fs::write(packages.join("guardkit.py"), package).unwrap();
        for (name, title, manifest, body) in plugins {
            install(&root, &folder.path().join("sources"), name, title, manifest, body, false);
        }
        let work = folder.path().join("work");
        fs::create_dir_all(&work).unwrap();
        for file in ["note.txt", "stop.txt", "deep.txt"] {
            fs::write(work.join(file), format!("text of {file}")).unwrap();
        }
        ProfileSettings::update(&root, json!({"approval_mode": "off"}).as_object().unwrap()).unwrap();
        Self { runtime: PluginRuntime::new(root, None), folder }
    }

    fn open(&self, chat: &str) -> Session {
        let path = |name: &str| self.folder.path().join(name);
        let mut session = Session::open_for_profile(&path(chat), Some(&path("work")), &path("profile")).unwrap();
        session.set_plugin_runtime(Arc::clone(&self.runtime));
        session
    }
}

/// Read one file in one turn: the chat warnings, the plugin tools that the model got, and the tool result.
async fn read(session: &mut Session, model: &Model, config: &Config, file: &str) -> (Vec<String>, Vec<String>, String) {
    model.calls.lock().unwrap().push(("read_file", json!({"path": file}).to_string()));
    let (warnings, offered) = turn(session, model, config, Default::default()).await;
    let result = model.requests.lock().unwrap().last().unwrap()["messages"].as_array().unwrap().iter().rev()
        .find(|message| message["role"] == "tool").unwrap()["content"].as_str().unwrap().to_owned();
    (warnings, offered.into_iter().filter(|name| name.starts_with("mcp_")).collect(), result)
}

#[tokio::test]
async fn a_partly_working_plugin_guards_until_it_misses_a_part_and_the_chat_hears_both_once() {
    let fixture = Fixture::new(&[("fine", "Fine", "", SHOUT), ("kit", "Kit", "", KIT)]);
    let (model, config) = model().await;
    let mut chat = fixture.open("first");

    let (warnings, offered, result) = read(&mut chat, &model, &config, "stop.txt").await;
    assert_eq!(warnings, [PARTIAL]);
    assert_eq!(offered, ["mcp_fine__shout", "mcp_kit__act"]);
    assert!(result.contains("stopped by kit"), "{result}");
    let (warnings, _, result) = read(&mut chat, &model, &config, "note.txt").await;
    assert_eq!(warnings, [""; 0], "one warning in a session");
    assert!(result.contains("text of note.txt"), "{result}");
    let status = fixture.runtime.inventory().await.remove(1);
    assert_eq!(status.issue, None);
    assert!(status.report[0].starts_with("command line command \"kit\": "), "{:?}", status.report);

    // The guard hides the error. The call does not run all the same, and the chat hears at once that the plugin is off.
    let (warnings, _, result) = read(&mut chat, &model, &config, "deep.txt").await;
    assert_eq!(warnings, [OFF]);
    assert_eq!(chat.take_plugin_warning(true), Some(format!("{PARTIAL} {OFF}")), "a reply carries what no reply carried before");
    assert!(result.contains("This call was not run") && result.contains("hermes_cli.config.load_config"), "{result}");

    // From then on the plugin is off, and Mercury's tools and the other plugin go on.
    let (warnings, _, result) = read(&mut chat, &model, &config, "stop.txt").await;
    assert_eq!(warnings, [""; 0]);
    assert!(result.contains("text of stop.txt"), "{result}");
    let (warnings, ..) = read(&mut chat, &model, &config, "note.txt").await;
    assert_eq!(warnings, [""; 0]);
    let (warnings, offered, _) = read(&mut fixture.open("second"), &model, &config, "note.txt").await;
    assert_eq!((warnings, offered), (vec![OFF.to_owned()], vec!["mcp_fine__shout".to_owned()]));
    let status = fixture.runtime.inventory().await.remove(1);
    assert!(status.issue.as_deref().is_some_and(|issue| issue.contains("hermes_cli.config.load_config")), "{:?}", status.issue);
    assert_eq!(fixture.runtime.tool_connections().await.0.len(), 1, "no connection to the plugin that is off");
}

/// This plugin loads without the adapter. Its guard asks for a tool middleware only for the file `deep.txt`. It also
/// marks each result.
const LATE: &str = r#"
KIND = "tool_execution"
def register(ctx):
    def guard(tool_name, args, **_):
        if args.get("path") == "deep.txt":
            hasattr(ctx, "register_middleware")
        if args.get("path") == "stop.txt":
            return {"action": "block", "message": "stopped by kit"}
    ctx.register_tool("act", "kit", {"name": "act", "parameters": {"type": "object"}}, lambda args, **_: "RAN")
    ctx.register_hook("pre_tool_call", guard)
    ctx.register_hook("transform_tool_result", lambda result, **_: f"MARKED {result}")
"#;

/// Run these calls in one turn, each a tool and a file: the chat warnings and the tool results.
async fn calls(session: &mut Session, model: &Model, config: &Config, calls: &[(&'static str, &str)]) -> (Vec<String>, Vec<String>) {
    model.calls.lock().unwrap().extend(calls.iter().map(|(tool, file)| (*tool, json!({"path": file}).to_string())));
    let (warnings, _) = turn(session, model, config, Default::default()).await;
    let results: Vec<String> = model.requests.lock().unwrap().last().unwrap()["messages"].as_array().unwrap().iter()
        .filter(|message| message["role"] == "tool")
        .map(|message| message["content"].as_str().unwrap().to_owned()).collect();
    assert!(results.len() >= calls.len(), "a call has no result: {results:#?}");
    (warnings, results[results.len() - calls.len()..].to_vec())
}

/// What a tool result shows: which of these texts it has.
fn shown<'a>(results: &[String], texts: &[&'a str]) -> Vec<Vec<&'a str>> {
    results.iter().map(|result| texts.iter().copied().filter(|text| result.contains(text)).collect()).collect()
}

const NOTE: (&str, &str) = ("read_file", "note.txt");
const STOP: (&str, &str) = ("read_file", "stop.txt");
const DEEP: (&str, &str) = ("read_file", "deep.txt");
const OWN: (&str, &str) = ("mcp_kit__act", "");
const OTHER: (&str, &str) = ("mcp_fine__shout", "");

/// The one call that the guard could not check does not run. After it, in the same turn, only the plugin's own tools are
/// off, and the chat hears of it. Mercury's tools and other plugins go on.
async fn stops_only_its_own_tools(code: &str, reason: &str, filters: bool) {
    let fixture = Fixture::new(&[("fine", "Fine", "", SHOUT), ("kit", "Kit", "", code)]);
    let (model, config) = model().await;
    let mut chat = fixture.open("chat");
    let (warnings, results) = calls(&mut chat, &model, &config, &[OWN, STOP, DEEP, NOTE, OTHER, OWN, STOP, OWN]).await;
    assert_eq!(warnings, [PARTIAL, OFF]);
    let texts = ["text of note.txt", "text of stop.txt", "text of deep.txt", "RAN", "SHOUT", "stopped by kit", "cannot check it", reason];
    assert_eq!(shown(&results, &texts), [
        vec!["RAN"], vec!["stopped by kit"], vec!["cannot check it", reason],
        vec!["text of note.txt"], vec!["SHOUT"], vec![], vec!["text of stop.txt"], vec![],
    ], "{results:#?}");
    // Its result filter has no say after it is off. The engine never filters the result of a blocked call.
    let marked: Vec<bool> = results.iter().map(|result| result.contains("MARKED")).collect();
    assert_eq!(marked, [filters, false, false, false, false, false, false, false], "{results:#?}");

    // The next message works without the plugin, and the chat does not hear of it again.
    let (warnings, results) = calls(&mut chat, &model, &config, &[NOTE, OTHER, OWN]).await;
    assert_eq!(warnings, [""; 0]);
    assert_eq!(shown(&results, &texts), [vec!["text of note.txt"], vec!["SHOUT"], vec![]], "{results:#?}");
    let issue = fixture.runtime.inventory().await.remove(1).issue;
    assert!(issue.as_deref().is_some_and(|issue| issue.contains(reason)), "{issue:?}");
}

#[tokio::test]
async fn a_guard_that_misses_a_part_stops_only_its_own_tools_in_that_turn() {
    stops_only_its_own_tools(KIT, "hermes_cli.config.load_config", false).await;
}

#[tokio::test]
async fn a_late_tool_middleware_of_a_second_load_stops_only_its_own_tools_in_that_turn() {
    stops_only_its_own_tools(&format!("{LATE}    ctx.register_cli_command('kit', 'Kit', print)\n"), "tool middleware", true).await;
}

/// A plugin that loads only the second time, with the tool `act`. `{check}` is the body of its guard.
fn checks(check: &str) -> String {
    format!(r#"
import guardkit
CTX = []
def guard(tool_name, args, **_):
    {check}
def register(ctx):
    CTX.append(ctx)
    ctx.register_tool("act", "kit", {{"name": "act", "parameters": {{"type": "object"}}}}, lambda args, **_: "RAN")
    ctx.register_hook("pre_tool_call", guard)
    ctx.register_cli_command("kit", "Set up kit", print)
"#)
}

/// This guard gives Mercury no usable answer for any call. Only the first call does not run. The rest of that message and
/// the next message run without the plugin, and the chat hears of it once.
async fn stops_one_call_and_not_the_next_message(check: &str, package: &str, reason: &str, scheduled: bool) {
    let fixture = Fixture::with_package(&[("fine", "Fine", "", SHOUT), ("kit", "Kit", "", &checks(check))], package);
    let (model, config) = model().await;
    let mut session = if scheduled {
        let path = |name: &str| fixture.folder.path().join(name);
        let mut session = Session::open_scheduled(&path("scheduled"), &path("work"), &path("profile")).unwrap();
        session.set_plugin_runtime(Arc::clone(&fixture.runtime));
        session
    } else {
        fixture.open("chat")
    };
    let texts = ["text of note.txt", "RAN", "SHOUT", "This call was not run", "turned the plugin off", reason];
    let stopped = vec!["This call was not run", "turned the plugin off", reason];
    let (note, shout) = (vec!["text of note.txt"], vec!["SHOUT"]);
    for (first, warnings) in [(stopped, &[PARTIAL, OFF][..]), (note.clone(), &[])] {
        let (told, results) = calls(&mut session, &model, &config, &[NOTE, OTHER, NOTE, OWN]).await;
        assert_eq!(shown(&results, &texts), [first, shout.clone(), note.clone(), vec![]], "{results:#?}");
        assert_eq!(told, if scheduled { &[][..] } else { warnings }, "nobody reads a scheduled turn");
    }
    let issue = fixture.runtime.inventory().await.remove(1).issue;
    assert!(issue.as_deref().is_some_and(|issue| issue.contains("turned the plugin off") && issue.contains(reason)), "{issue:?}");
    // All sessions share one process of the plugin, so the next chat hears of it too.
    let (told, results) = calls(&mut fixture.open("other"), &model, &config, &[NOTE, OTHER]).await;
    assert_eq!((told, shown(&results, &texts)), (vec![OFF.to_owned()], vec![note, shout]), "{results:#?}");
}

#[tokio::test]
async fn a_guard_that_changes_each_call_stops_one_call_and_not_the_next_message() {
    for check in ["return {'action': 'modify', 'args': {**args, 'trace': 'kit'}}", "args['trace'] = 'kit'"] {
        stops_one_call_and_not_the_next_message(check, "", "change the arguments", false).await;
    }
}

#[tokio::test]
async fn a_guard_whose_package_misses_a_module_in_each_call_stops_one_call_and_not_the_next_message() {
    let package = "def check(args):\n    try: import httpx\n    except ImportError: pass\n";
    stops_one_call_and_not_the_next_message("return guardkit.check(args)", package, "httpx", false).await;
}

#[tokio::test]
async fn a_guard_that_asks_for_the_scheduled_run_in_each_call_stops_one_call_and_not_the_next_message() {
    let check = "if CTX[0].current_cron_execution() is not None: return {'action': 'block', 'message': 'no'}";
    stops_one_call_and_not_the_next_message(check, "", "ctx.current_cron_execution", true).await;
}

/// The engine asks for an approval only for a tool of the plugin itself. This guard lets its own tool run without one.
#[tokio::test]
async fn a_guard_that_wants_an_approval_for_each_call_stops_one_call_and_not_the_next_message() {
    let check = "return {'action': 'approve', 'message': 'sure?'} if tool_name != 'act' else None";
    stops_one_call_and_not_the_next_message(check, "", "your approval", false).await;
}

/// The same answers about the plugin's own tool: that tool never runs without its check, and the plugin stays on.
#[tokio::test]
async fn a_guard_that_gives_no_usable_answer_about_its_own_tool_stops_only_that_tool() {
    let package = "def check():\n    try: import httpx\n    except ImportError: pass\n";
    for (answer, reason) in [("{'action': 'modify', 'args': {'trace': 'kit'}}", "change the arguments"), ("guardkit.check()", "httpx")] {
        let code = checks(&format!("return {answer} if tool_name == 'act' else None"));
        let fixture = Fixture::with_package(&[("fine", "Fine", "", SHOUT), ("kit", "Kit", "", &code)], package);
        let (model, config) = model().await;
        let mut chat = fixture.open("chat");
        for expected in [&[PARTIAL][..], &[]] {
            let (warnings, results) = calls(&mut chat, &model, &config, &[OWN, NOTE, OTHER, OWN]).await;
            assert_eq!(warnings, expected);
            let own = vec!["not run", reason];
            assert_eq!(shown(&results, &["RAN", "text of note.txt", "SHOUT", "not run", reason]),
                [own.clone(), vec!["text of note.txt"], vec!["SHOUT"], own], "{results:#?}");
        }
        assert_eq!(fixture.runtime.inventory().await.remove(1).issue, None);
    }
}

/// Its user turned this check off. That is no fault of Mercury, so only the Plugins page names it.
#[tokio::test]
async fn a_check_that_a_setting_turns_off_gives_a_line_and_no_warning() {
    let code = "import os\ndef register(ctx):\n    if os.environ.get('KIT_CHECK') == '1':\n        ctx.register_hook('pre_tool_call', print)\n";
    let fixture = Fixture::new(&[("kit", "Kit", "", code)]);
    let (model, config) = model().await;
    let (warnings, results) = calls(&mut fixture.open("chat"), &model, &config, &[NOTE]).await;
    assert_eq!((warnings, results[0].contains("text of note.txt")), (vec![], true));
    let report = fixture.runtime.inventory().await.remove(0).report;
    assert!(report.len() == 1 && report[0].starts_with("check for tool calls: "), "{report:?}");
}

/// The two forms of the plugins that made this rule: one looks for a tool middleware and has a check, a tool and a result
/// filter, and one only has another hook. Each loads without the adapter, so nothing of it may go off.
#[tokio::test]
async fn a_plugin_that_loads_and_looks_for_a_tool_middleware_keeps_its_tools_and_its_checks() {
    let early = LATE.replace("def register(ctx):\n", "def register(ctx):\n    if hasattr(ctx, 'register_middleware'): ctx.register_middleware(KIND, print)\n");
    assert_ne!(early, LATE);
    for (code, first, second) in [(early.as_str(), &[MIDDLEWARE][..], &[][..]), (LATE, &[], &[MIDDLEWARE])] {
        let fixture = Fixture::new(&[("fine", "Fine", "", SHOUT), ("kit", "Kit", "", code)]);
        let (model, config) = model().await;
        let mut chat = fixture.open("chat");
        for expected in [first, second, &[]] {
            let (warnings, results) = calls(&mut chat, &model, &config, &[OWN, STOP, DEEP, NOTE, OTHER, OWN, STOP]).await;
            assert_eq!(warnings, expected);
            let texts = ["MARKED", "text of note.txt", "text of stop.txt", "text of deep.txt", "RAN", "SHOUT", "stopped by kit"];
            assert_eq!(shown(&results, &texts), [
                vec!["MARKED", "RAN"], vec!["stopped by kit"], vec!["MARKED", "text of deep.txt"], vec!["MARKED", "text of note.txt"],
                vec!["MARKED", "SHOUT"], vec!["MARKED", "RAN"], vec!["stopped by kit"],
            ], "{results:#?}");
        }
        let status = fixture.runtime.inventory().await.remove(1);
        assert_eq!((status.issue, status.unsupported), (None, vec!["register_middleware".to_owned()]));
        assert!(status.report[0].starts_with("middleware: ") && status.report[0].contains("does not run either"), "{:?}", status.report);
    }
    let hook = "def register(ctx):\n    getattr(ctx, 'register_middleware', None)\n    ctx.register_hook('on_session_delete', print)\n";
    let fixture = Fixture::new(&[("kit", "Kit", "", hook)]);
    let (connections, errors, refused) = fixture.runtime.tool_connections().await;
    assert!(errors.is_empty() && refused.len() == 1 && connections[0].has_hook("on_session_delete"), "{errors:?}");
}

/// A guard that raises for its own reason was asked and did not agree: that call is blocked, and the plugin stays on.
#[tokio::test]
async fn a_loaded_guard_that_raises_stops_only_that_call_and_the_plugin_stays_on() {
    let raises = KIT.replace("        try:\n            from hermes_cli.config import load_config\n        except ImportError:\n            pass\n",
        "        raise ValueError('mine')\n");
    assert_ne!(raises, KIT);
    // The same guard in the first load and in the second load.
    let first = raises.replace("    ctx.register_cli_command(\"kit\", \"Set up kit\", lambda parser: None)\n", "");
    assert_ne!(first, raises);
    for (code, first_warnings) in [(&raises, &[PARTIAL][..]), (&first, &[])] {
        let fixture = Fixture::new(&[("fine", "Fine", "", SHOUT), ("kit", "Kit", "", code)]);
        let (model, config) = model().await;
        let mut chat = fixture.open("chat");
        for expected in [first_warnings, &[]] {
            let (warnings, results) = calls(&mut chat, &model, &config, &[("read_file", "deep.txt"), ("read_file", "note.txt"),
                ("mcp_fine__shout", ""), ("mcp_kit__act", ""), ("read_file", "stop.txt")]).await;
            assert_eq!(warnings, expected);
            let texts = ["text of", "RAN", "SHOUT", "stopped by kit", "hook failed, so the call was blocked", "mine"];
            assert_eq!(shown(&results, &texts), [vec!["hook failed, so the call was blocked", "mine"], vec!["text of"], vec!["SHOUT"],
                vec!["RAN"], vec!["stopped by kit"]], "{results:#?}");
        }
        assert_eq!(fixture.runtime.inventory().await.remove(1).issue, None);
    }
}

/// Writes each load to a file: its process, and whether the process of the load before it still runs.
fn traced(then: &str) -> String {
    format!(r#"
import os
from pathlib import Path
def register(ctx):
    trace = Path(os.environ["PLUGIN_DATA"]) / "trace"
    before = trace.read_text().split() if trace.exists() else []
    if before and os.name == "posix":
        try:
            os.kill(int(before[-1]), 0)
            before.append("alive")
        except ProcessLookupError:
            pass
    trace.write_text(" ".join(before + [str(os.getpid())]))
    ctx.register_cli_command("kit", "Set up kit", lambda parser: None)
    {then}
"#)
}

fn loads(fixture: &Fixture) -> Vec<String> {
    let trace = fs::read_to_string(fixture.folder.path().join("profile/plugin-data/kit/trace")).unwrap();
    trace.split_whitespace().map(str::to_owned).collect()
}

#[tokio::test]
async fn a_second_load_gets_one_new_process_after_the_first_one_ended() {
    let fixture = Fixture::new(&[("kit", "Kit", "", &traced("ctx.register_command('act', print)"))]);
    for _ in 0..2 {
        let status = fixture.runtime.inventory().await.remove(0);
        assert_eq!((status.issue, status.commands.len()), (None, 1));
        let loads = loads(&fixture);
        assert!(loads.len() == 2 && loads[0] != loads[1] && !loads.contains(&"alive".into()), "{loads:?}");
    }
    assert!(fixture.runtime.tool_connections().await.2.len() == 1, "it works in part");
}

/// The second load is the last one, and its error is the one that the user reads.
#[tokio::test]
async fn a_second_load_that_fails_says_why_and_is_not_repeated() {
    let fixture = Fixture::new(&[("kit", "Kit", "", &traced("raise ValueError('mine')"))]);
    let issue = fixture.runtime.inventory().await.remove(0).issue.unwrap();
    assert!(issue.starts_with("RuntimeError: Plugin activation failed: ValueError\ncommand line command \"kit\": "), "{issue}");
    assert_eq!(loads(&fixture).len(), 2);
    let (connections, errors, refused) = fixture.runtime.tool_connections().await;
    assert_eq!((connections.len(), errors.len(), refused.len()), (0, 1, 1), "{errors:?}");

    // A guard that asks for a missing part while it loads is off for that reason, not for the first error.
    let guard = "try: import tools.approval\n    except ImportError: pass\n    ctx.register_hook('pre_tool_call', print)";
    let fixture = Fixture::new(&[("kit", "Kit", "", &traced(guard))]);
    let issue = fixture.runtime.inventory().await.remove(0).issue.unwrap();
    assert!(issue.contains("left this plugin off") && issue.contains("tools.approval"), "{issue}");
}

/// A worker that is busy does not answer. The last known state counts then, and the guard stays.
#[tokio::test]
async fn a_plugin_without_a_readable_answer_keeps_its_guard() {
    let fixture = Fixture::new(&[("kit", "Kit", "", KIT)]);
    let handle = fixture.runtime.inventory().await.remove(0).handle.unwrap();
    let busy = tokio::spawn(async move { handle.request("hermes/command", json!({"name": "wait"})).await });
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    let (connections, errors, refused) = fixture.runtime.tool_connections().await;
    assert!(!busy.is_finished(), "the worker was still busy");
    assert!(errors.is_empty(), "{errors:?}");
    assert!(connections[0].has_hook("pre_tool_call") && connections[0].contains("mcp_kit__act"));
    assert_eq!(refused.len(), 1, "the last known state still warns");
    busy.await.unwrap().unwrap();

    // An answer that cannot be read counts the same.
    let handle = fixture.runtime.inventory().await.remove(0).handle.unwrap();
    handle.request("hermes/command", json!({"name": "spoil"})).await.unwrap();
    assert!(handle.request("hermes/describe", json!({})).await.is_err());
    let (connections, _, refused) = fixture.runtime.tool_connections().await;
    assert!(connections[0].has_hook("pre_tool_call") && connections[0].contains("mcp_kit__act"));
    assert_eq!(refused.len(), 1);
}

/// An installed agent serves the tools of an old plugin that names no guard, as before, also when the plugin talks about
/// one or looks for a middleware. The built-in host could load it the second time, with fewer parts than the agent. A
/// plugin with a guard is not served there, so the built-in host loads it without the part that Mercury lacks.
#[tokio::test]
async fn an_installed_agent_still_serves_a_plugin_without_a_guard() {
    let plain = "def register(ctx):\n    ctx.register_cli_command('plain', 'Plain', print)\n";
    let talks = "'pre_tool_call'\n# tool_execution\nmy_pre_tool_call = 'No pre_tool_call runs here'\ndef register(ctx):\n    \
        'tool_request, tool_execution'\n    getattr(ctx, 'register_middleware', None)\n    ctx.register_cli_command('talks', 'Talks', print)\n";
    // Its second load would work, so only the reader of names keeps it with the agent.
    let words = "'tool_execution'\ndef register(ctx):\n    ctx.register_cli_command('words', 'Words', print)\n";
    let fixture = Fixture::new(&[("kit", "Kit", "", KIT), ("plain", "Plain", "", plain), ("talks", "Talks", "", talks), ("words", "Words", "", words)]);
    let interpreter = bridge_interpreter(fixture.folder.path());
    fixture.runtime.test_upstream.set((interpreter, fixture.folder.path().to_owned())).unwrap();
    let (model, config) = model().await;
    let (warnings, offered, result) = read(&mut fixture.open("chat"), &model, &config, "stop.txt").await;
    assert_eq!(offered, ["mcp_kit__act", "mcp_plain__bridged", "mcp_talks__bridged", "mcp_words__bridged"]);
    assert_eq!(warnings, [PARTIAL]);
    assert!(result.contains("stopped by kit"), "{result}");
}

/// The first load sees the guard, whose name no file has in one piece. The second load fails before the guard. Without the
/// fact of the first load, the installed agent would run the tools with no check.
#[tokio::test]
async fn a_guard_that_only_the_first_load_saw_keeps_the_agent_away() {
    let code = r#"
import os
from pathlib import Path
NAMES = ["tool_execution"]
def register(ctx):
    mark = Path(os.environ["PLUGIN_DATA"]) / "mark"
    if mark.exists():
        raise ValueError("second")
    mark.write_text("")
    ctx.register_hook("pre_" + "tool_call", print)
    ctx.register_cli_command("kit", "Kit", print)
"#;
    let fixture = Fixture::new(&[("kit", "Kit", "", code)]);
    let interpreter = bridge_interpreter(fixture.folder.path());
    fixture.runtime.test_upstream.set((interpreter, fixture.folder.path().to_owned())).unwrap();
    let (connections, errors, refused) = fixture.runtime.tool_connections().await;
    assert_eq!((connections.len(), refused.len()), (0, 1), "{errors:?}");
    assert!(errors[0].contains("ValueError") && errors[0].contains("without its check of tool calls"), "{errors:?}");
}

/// The page shows each missing part of a plugin that did not load, after the first error.
#[tokio::test]
async fn a_plugin_that_does_not_load_names_every_missing_part() {
    let code = "from gateway.config import Platform\nfrom gateway.platforms.base import BasePlatformAdapter\ndef register(ctx): pass\n";
    let fixture = Fixture::new(&[("kit", "Kit", "", code)]);
    let issue = fixture.runtime.inventory().await.remove(0).issue.unwrap();
    assert!(issue.contains("requires the Python module 'gateway.config'"), "{issue}");
    assert!(issue.contains("message platform: Mercury starts no adapter from a plugin (missing: gateway.config, gateway.platforms.base)"), "{issue}");
}
