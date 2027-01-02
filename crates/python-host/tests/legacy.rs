//! The adapter for old plugins (src/legacy/, deprecated): a plugin that loads without it works the same with it, what it
//! leaves out of a second load, what it reports, and when the second load turns a plugin off. Remove this file with that
//! folder.
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::time::Duration;

struct Host {
    child: Child,
    out: Receiver<String>,
    next: u64,
    folder: tempfile::TempDir,
}

/// Start the plugin `kit` with these files, as the engine does: an offer of a second load gets one new process.
/// `switch` is the value of MERCURY_LEGACY_PLUGINS.
fn start(switch: Option<&str>, files: &[(&str, &str)]) -> Host {
    let mut host = process(switch, folder(files));
    if switch.is_none() {
        return host;
    }
    let error = host.request("initialize", json!({}))["error"].clone();
    if error["code"] != SECOND_LOAD {
        return host;
    }
    let _ = host.child.kill();
    let _ = host.child.wait();
    let folder = std::mem::replace(&mut host.folder, tempfile::tempdir().unwrap());
    process(Some(if error["guard_off"] == true { "retry_guard" } else { "retry" }), folder)
}

/// The code of a load error that offers a second load.
const SECOND_LOAD: i64 = -32012;
/// The code of each error of a plugin whose guard cannot run. The engine then asks no installed agent.
const GUARD_OFF: i64 = -32011;

/// The files of the plugin `kit`. A name that starts with `packages/` goes to its packages folder.
fn folder(files: &[(&str, &str)]) -> tempfile::TempDir {
    let folder = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(folder.path().join("packages")).unwrap();
    for (name, text) in files {
        let file = if name.starts_with("packages/") { folder.path().join(name) } else { folder.path().join("kit").join(name) };
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, text).unwrap();
    }
    folder
}

/// One host process for the plugin in this folder.
fn process(switch: Option<&str>, folder: tempfile::TempDir) -> Host {
    let home = std::path::absolute(folder.path()).unwrap().join("home");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::write(home.join(".env"), "KIT_FILE_SECRET=from-file\nKIT_BOTH=from-file\n").unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_mercury-python-host"));
    command.arg("serve").arg(folder.path().join("kit")).arg(folder.path().join("packages")).env("HERMES_HOME", home).env("KIT_BOTH", "from-process")
        .env_remove("HERMES_PLUGIN_SERVICES").env_remove("MERCURY_LEGACY_PLUGINS");
    if let Some(value) = switch {
        command.env("MERCURY_LEGACY_PLUGINS", value);
    }
    let mut child = command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::inherit()).spawn().unwrap();
    let stdout = BufReader::new(child.stdout.take().unwrap());
    let (send, out) = mpsc::channel();
    std::thread::spawn(move || {
        for line in stdout.lines().map_while(Result::ok) {
            if send.send(line).is_err() {
                break;
            }
        }
    });
    Host { child, out, next: 0, folder }
}

fn plugin(switch: &str, code: &str) -> Host {
    start(Some(switch), &[("__init__.py", code)])
}

impl Host {
    fn request(&mut self, method: &str, params: Value) -> Value {
        self.next += 1;
        let frame = json!({"jsonrpc": "2.0", "id": self.next, "method": method, "params": params});
        self.child.stdin.as_mut().unwrap().write_all(format!("{frame}\n").as_bytes()).unwrap();
        let line = self.out.recv_timeout(Duration::from_secs(20)).unwrap_or_else(|error| panic!("{method}: {error}"));
        let reply: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(reply["id"], self.next);
        reply
    }

    /// The error text of a request that must fail.
    fn refused(&mut self, method: &str, params: Value) -> String {
        let reply = self.request(method, params);
        reply["error"]["message"].as_str().unwrap_or_else(|| panic!("{method} worked: {reply}")).to_owned()
    }

    /// Why the plugin did not load.
    fn failure(&mut self) -> String {
        self.refused("initialize", json!({}))
    }

    /// The state and the report of a plugin that is loaded.
    fn described(&mut self) -> (String, Vec<String>) {
        let reply = self.request("hermes/describe", json!({}));
        let result = &reply["result"];
        let state = result["state"].as_str().unwrap_or_else(|| panic!("no state: {reply}")).to_owned();
        let report = result["report"].as_array().unwrap_or_else(|| panic!("no report: {reply}")).iter()
            .map(|line| line.as_str().unwrap().to_owned()).collect();
        (state, report)
    }

    /// Ask the guard about a tool of Mercury or of another plugin.
    fn guard(&mut self, tool: &str, args: Value) -> Vec<Value> {
        self.asked(json!({"tool_name": tool, "args": args, "tool_call_id": "c1"}))
    }

    /// Ask the guard about the plugin's own tool. Only then the engine sends `task_id`.
    fn own_guard(&mut self, args: Value) -> Vec<Value> {
        self.asked(json!({"tool_name": "act", "args": args, "tool_call_id": "c1", "task_id": "t1"}))
    }

    fn asked(&mut self, kwargs: Value) -> Vec<Value> {
        let reply = self.request("hermes/hook", json!({"name": "pre_tool_call", "kwargs": kwargs}));
        reply["result"]["results"].as_array().unwrap_or_else(|| panic!("{reply}")).clone()
    }

    fn command(&mut self, name: &str) -> Value {
        let reply = self.request("hermes/command", json!({"name": name}));
        assert!(reply.get("error").is_none(), "{reply}");
        reply["result"].clone()
    }

    fn call(&mut self, tool: &str) -> Value {
        self.request("tools/call", json!({"name": tool, "arguments": {}}))
    }

    fn tools(&mut self) -> usize {
        self.request("tools/list", json!({}))["result"]["tools"].as_array().unwrap().len()
    }

    /// The plugin is off: each request fails with the reason and with the code of a guard that is off. So the engine takes
    /// it out of the turn, and no hook of it has a say about a tool of Mercury or of another plugin.
    fn assert_off(&mut self, part: &str) {
        let hook = |name: &str| ("hermes/hook", json!({"name": name, "kwargs": {"tool_name": "act", "args": {"command": "stop"}}}));
        for (method, params) in [
            ("tools/list", json!({})), ("tools/call", json!({"name": "act"})), ("hermes/command", json!({"name": "act"})),
            ("hermes/describe", json!({})), hook("pre_tool_call"), hook("post_tool_call"), hook("transform_tool_result"),
        ] {
            let error = self.request(method, params)["error"].clone();
            let text = error["message"].as_str().unwrap_or_else(|| panic!("{method} worked"));
            assert!(text.contains("turned the plugin off") && text.contains(part), "{method}: {text}");
            assert_eq!(error["code"], GUARD_OFF, "{method}");
        }
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn line<'a>(report: &'a [String], start: &str) -> &'a str {
    report.iter().find(|line| line.starts_with(start)).unwrap_or_else(|| panic!("no line {start:?} in {report:#?}"))
}

/// The one block message of a guarded call.
fn blocked(results: &[Value]) -> &str {
    let blocks: Vec<&Value> = results.iter().filter(|result| result["action"] == "block").collect();
    assert_eq!(blocks.len(), 1, "{results:?}");
    blocks[0]["message"].as_str().unwrap()
}

/// A plugin with the tool and the command `act`, and a guard that stops the command `stop`. `{load}` runs in
/// `register(ctx)`, `{guard}` and `{act}` run first in the guard and in the tool.
fn guarded(load: &str, guard: &str, act: &str) -> String {
    format!(r#"
def missing():
    try:
        from hermes_cli.config import load_config
    except ImportError:
        return None

def register(ctx):
    def guard(tool_name, args, **_):
        {guard}
        if args.get("command") == "stop":
            return {{"action": "block", "message": "stopped by kit"}}
    def act(args, **_):
        {act}
        return "RAN"
    ctx.register_tool("act", "kit", {{"name": "act", "parameters": {{"type": "object"}}}}, act)
    ctx.register_command("act", lambda raw: act({{}}))
    ctx.register_hook("pre_tool_call", guard)
    {load}
"#)
}

const CLI: &str = r#"ctx.register_cli_command("kit", "Set up kit", lambda parser: None)"#;

#[test]
fn a_plugin_that_registers_add_ons_that_mercury_lacks_is_on_without_them() {
    let code = guarded(r#"
    from pathlib import Path
    here = Path(__file__).parent
    handles = [ctx.register_cli_command("kit", help="Set up kit", setup_fn=print, handler_fn=print),
               ctx.register_skill("work", str(here / "skills" / "work" / "SKILL.md"), description="Work"),
               ctx.register_skill("other", here / "extra" / "SKILL.md"),
               ctx.register_skill("renamed", here / "skills" / "work" / "SKILL.md")]
    assert ctx.register_platform_handler("telegram", lambda native, adapter: None) is None
    for wrong in (lambda: ctx.register_platform_handler("", print), lambda: ctx.register_platform_handler("line", None),
                  lambda: ctx.register_skill("a:b", here / "extra" / "SKILL.md"), lambda: ctx.register_skill("none", here / "none")):
        try:
            wrong()
        except (ValueError, FileNotFoundError):
            continue
        raise AssertionError("accepted")
    ctx.register_command("handles", lambda raw: str([(h.key, h.active) for h in handles]))
    ctx.register_command("drop", lambda raw: [h.dispose() for h in handles + handles] and "")
"#, "pass", "pass");
    let skill = "---\nname: work\n---\nWork.\n";
    let mut host = start(Some("all"), &[("__init__.py", &code), ("skills/work/SKILL.md", skill), ("extra/SKILL.md", skill)]);

    let hello = host.request("initialize", json!({}));
    assert_eq!(hello["result"]["capabilities"]["experimental"]["hermes"]["hooks"], json!(["pre_tool_call"]), "{hello}");
    assert_eq!(host.tools(), 1);
    assert_eq!(host.call("act")["result"]["content"][0]["text"], "RAN");
    assert_eq!(blocked(&host.guard("terminal", json!({"command": "stop"}))), "stopped by kit");
    assert_eq!(host.guard("terminal", json!({"command": "ls"})).len(), 0);
    let (state, report) = host.described();
    assert_eq!(state, "partial");
    assert_eq!(line(&report, "command line command"),
        "command line command \"kit\": Mercury has no command line for plugins (missing: register_cli_command)");
    line(&report, "message platform handler \"telegram\": Mercury starts no adapter from a plugin");
    line(&report, "skill \"other\": Mercury reads a plugin's skills only from skills/<name>/SKILL.md");
    line(&report, "skill \"renamed\": ");
    assert!(!report.iter().any(|line| line.contains("\"work\"")), "Mercury serves this skill: {report:?}");

    let contributions = host.request("hermes/describe", json!({}))["result"]["contributions"].clone();
    assert!(!contributions.to_string().contains("cli_command") && !contributions.to_string().contains("skill"), "{contributions}");
    assert_eq!(host.command("handles"), "[('kit', True), ('work', True), ('other', True), ('renamed', True)]");
    host.command("drop");
    assert_eq!(host.command("handles"), "[('kit', False), ('work', False), ('other', False), ('renamed', False)]");
}

#[cfg(unix)]
#[test]
fn a_skill_that_mercury_does_not_serve_is_named() {
    let code = format!("from pathlib import Path\ndef register(ctx):\n    {CLI}\n    for name in ('large', 'linked', 'fine'):\n        ctx.register_skill(name, Path(__file__).parent / 'skills' / name / 'SKILL.md')\n");
    let large = "x".repeat(512 * 1024 + 1);
    let mut host = start(Some("all"), &[("__init__.py", "")]);
    let folder = host.folder.path().join("kit");
    for (name, text) in [("large", large.as_str()), ("fine", "Fine.")] {
        std::fs::create_dir_all(folder.join("skills").join(name)).unwrap();
        std::fs::write(folder.join("skills").join(name).join("SKILL.md"), text).unwrap();
    }
    std::fs::create_dir_all(folder.join("skills/linked")).unwrap();
    std::os::unix::fs::symlink(folder.join("skills/fine/SKILL.md"), folder.join("skills/linked/SKILL.md")).unwrap();
    std::fs::write(folder.join("__init__.py"), code).unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_mercury-python-host"));
    command.arg("serve").arg(&folder).env("HERMES_HOME", host.folder.path().join("home")).env("MERCURY_LEGACY_PLUGINS", "retry");
    let mut child = command.stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
    child.stdin.take().unwrap().write_all(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"hermes/describe\"}\n").unwrap();
    let answer = String::from_utf8(child.wait_with_output().unwrap().stdout).unwrap();
    assert!(answer.contains("skill \\\"large\\\"") && answer.contains("skill \\\"linked\\\""), "{answer}");
    assert!(!answer.contains("\\\"fine\\\""), "{answer}");
    let _ = host.request("ping", json!({}));
}

#[test]
fn a_failed_load_names_every_upstream_import_that_is_missing() {
    let mut host = start(Some("all"), &[
        ("__init__.py", "from typing import TYPE_CHECKING\nfrom hermes_cli.plugin_provider_requests import request\nif TYPE_CHECKING:\n    from agent.only_for_types import Hint\ndef register(ctx): pass\n"),
        ("later.py", "def later():\n    from hermes_cli.config import load_config\n    from agent.secret_scope import get_secret, read_all\n    import tools.approval\n    import tools.own, utils_of_kit\n    from . import cron\n"),
        ("tools/own.py", ""), ("cron.py", "from cron import jobs\n"),
        ("tests/check.py", "import hermes_cli.only_in_a_test\n"), ("test_kit.py", "import hermes_cli.only_in_a_test\n"),
        ("examples/run.py", "import hermes_cli.only_in_an_example\n"),
    ]);
    let message = host.failure();
    let (first, report) = message.split_once('\n').unwrap_or_else(|| panic!("no report: {message}"));
    assert!(first.contains("requires the private upstream module 'hermes_cli.plugin_provider_requests'"), "{first}");
    assert!(first.ends_with("through the installed upstream agent."), "the first error is unchanged: {first}");
    let report: Vec<String> = report.lines().map(str::to_owned).collect();
    assert_eq!(line(&report, "upstream config file"),
        "upstream config file: Mercury does not give plugins this file (missing: hermes_cli.config.load_config)");
    assert_eq!(line(&report, "other parts"), "other parts: Mercury's plugin host does not have them \
        (missing: agent.secret_scope.read_all, hermes_cli.plugin_provider_requests, tools.approval)");
    assert_eq!(report.len(), 2, "{report:?}");
}

#[test]
fn the_search_before_the_parse_finds_each_way_to_write_an_import() {
    for (module, import) in [
        ("tools.a", "import json as j, tools.a as t"), ("tools.a", "import json, \\\n    tools.a"), ("tools.a", "import json, \\\r\n  tools.a\r\n"),
        ("tools.a", "from \\\n  tools.a import x"), ("tools.a", "from\ttools.a import(x)"), ("tools.a", "x = 'é'; import tools.a"),
        ("tools.a", "if x: from tools.a import (  # why\n    x,\n)"), ("cli", "import cli"), ("utils.a", "from from_kit import x; from utils.a import y"),
        ("run_agent", "\u{feff}import run_agent"),
    ] {
        let code = format!("# {}\n{import}\n", "text ".repeat(100));
        let mut host = start(Some("all"), &[("__init__.py", "def register(ctx): pass\n"), ("later.py", import), ("more.py", &code)]);
        let (state, report) = host.described();
        assert!(state.is_empty() && report.len() == 1 && report[0].contains(module), "{import:?}: {report:?}");
    }
    let quiet = "import toolsmith, json.tools_\nfrom . import tools\nfrom .utils import x\ntools = 'import'  # from here\n";
    assert_eq!(start(Some("all"), &[("__init__.py", "def register(ctx): pass\n"), ("later.py", quiet)]).described().1.len(), 0);
}

#[test]
fn a_message_platform_plugin_hears_that_no_adapter_starts() {
    let mut host = plugin("all", "from gateway.config import Platform\nfrom gateway.platforms.base import BasePlatformAdapter\ndef register(ctx): pass\n");
    let message = host.failure();
    assert!(message.contains("requires the Python module 'gateway.config'"), "{message}");
    assert!(message.contains("\nmessage platform: Mercury starts no adapter from a plugin (missing: gateway.config, gateway.platforms.base)"), "{message}");

    // A platform that is registered and stored is named too.
    let mut host = plugin("all", "def register(ctx): ctx.register_platform('alice', 'Alice', print, print)\n");
    let (state, report) = host.described();
    assert_eq!(state, "partial");
    line(&report, "message platform \"alice\": Mercury starts no adapter from a plugin");
}

/// Ways to look for the registrar of a middleware. Each of them works without one. The first three name a tool middleware.
const LOOKUPS: [&str; 7] = ["tested(ctx)", "tried(ctx)", "imported(ctx)", "called(ctx)", "computed(ctx)", "another(ctx)", "threaded(ctx)"];
const LOOKING: &str = r#"
def tested(ctx):
    if hasattr(ctx, "register_middleware"):
        ctx.register_middleware("tool_execution", print)
def tried(ctx):
    try: ctx.register_middleware("tool_request", print)
    except AttributeError: pass
def imported(ctx):
    try: from hermes_cli.middleware import TOOL_EXECUTION_MIDDLEWARE as kind
    except ImportError: kind = "tool_execution"
    register = getattr(ctx, "register_middleware", None)
    if register is not None: register(kind, print)
def called(ctx):
    (getattr(ctx, "register_middleware", None) or print)("tool_execution", max)
def computed(ctx):
    register = getattr(ctx, "register_" + "middleware", None)
    if callable(register): register("tool_" + "execution", print)
def another(ctx):
    if hasattr(ctx, "register_middleware"): ctx.register_middleware("llm_execution", print)
def threaded(ctx):
    import threading
    thread = threading.Thread(target=tested, args=(ctx,))
    thread.start(); thread.join()
"#;

/// The requests that the engine makes for a plugin with the tool and the command `act`. The last one is the unload.
fn requests() -> Vec<(&'static str, Value)> {
    let context = json!({"session_id": "chat", "platform": "local"});
    let hook = |name: &str, args: Value| ("hermes/hook", json!({"name": name, "context": context,
        "kwargs": {"tool_name": "terminal", "args": args, "tool_call_id": "c1", "result": "text"}}));
    let mut all = vec![("initialize", json!({})), ("ping", json!({})), ("tools/list", json!({})), ("hermes/describe", json!({}))];
    for _ in 0..2 {
        all.extend([
            hook("pre_tool_call", json!({"command": "ls", "deep": {"n": 1}})), hook("pre_tool_call", json!({"command": "stop"})),
            ("hermes/hook", json!({"name": "pre_tool_call", "kwargs": {"tool_name": "act", "args": {}, "task_id": "t1"}})),
            ("tools/call", json!({"name": "act", "arguments": {}, "task_id": "t1", "context": context})),
            ("tools/call", json!({"name": "none"})), hook("transform_tool_result", json!({})), hook("post_tool_call", json!({})),
            ("hermes/command", json!({"name": "act", "context": context})), ("hermes/command", json!({"name": "none"})),
            ("hermes/memory.open", json!({"session_id": "chat"})),
            ("hermes/memory.call", json!({"session_id": "chat", "method": "prefetch", "args": ["x"]})),
            ("hermes/context.reference", json!({"key": "kit", "target": "x"})), ("hermes/prompt.section", json!({"key": "kit"})),
            hook("on_session_end", json!({})), ("tools/list", json!({})), ("hermes/describe", json!({})),
        ]);
    }
    all.extend([("hermes/memory.close", json!({"session_id": "chat"})), ("hermes/unload", json!({}))]);
    all
}

/// Load the plugin with no adapter and with the adapter. Every answer must be the same. Only the description has two
/// fields more: this returns the last state and the last report.
fn same_with_the_adapter(what: &str, files: &[(&str, &str)]) -> (String, Vec<String>) {
    let run = |switch: Option<&str>| {
        let mut host = process(switch, folder(files));
        let (mut state, mut report) = (json!(""), json!([]));
        let answers: Vec<Value> = requests().into_iter().map(|(method, params)| {
            let mut reply = host.request(method, params);
            if let Some(described) = reply["result"].as_object_mut().filter(|_| method == "hermes/describe") {
                let added = described.remove("state").zip(described.remove("report"));
                assert_eq!(added.is_some(), switch.is_some(), "{what}");
                if let Some(added) = added { (state, report) = added }
            }
            json!([method, reply])
        }).collect();
        (answers, state.as_str().unwrap().to_owned(), serde_json::from_value::<Vec<String>>(report).unwrap())
    };
    let (today, ..) = run(None);
    assert!(today[0][1].get("result").is_some(), "{what} must load without the adapter: {}", today[0]);
    let (answers, state, report) = run(Some("all"));
    for (now, before) in answers.iter().zip(&today) {
        assert_eq!(now, before, "{what}");
    }
    (state, report)
}

/// The rule for each plugin that loads without the adapter: it stays on, with each tool, hook and check. One state tells
/// the chat that its middleware does not run.
#[test]
fn a_plugin_that_looks_for_a_middleware_works_as_without_the_adapter_and_says_so() {
    let line_of = |report: &[String]| line(report, "middleware: ").to_owned();
    let expected = "middleware: Mercury runs no plugin middleware. If it checks tool calls, that check does not run either \
        (missing: register_middleware)";
    for lookup in LOOKUPS {
        // While it loads, later in the guard, and later in the tool and in the command.
        for (load, guard, act) in [(lookup, "pass", "pass"), ("pass", lookup, "pass"), ("pass", "pass", lookup)] {
            let code = format!("{LOOKING}{}", guarded(load, guard, act));
            let (state, report) = same_with_the_adapter(lookup, &[("__init__.py", &code)]);
            assert_eq!((state.as_str(), line_of(&report).as_str()), ("middleware", expected), "{code}");
        }
        // The same with no guard.
        let code = format!("{LOOKING}def register(ctx):\n    ctx.register_tool('act', 'kit', {{}}, lambda args, **_: 'RAN')\n    {lookup}\n");
        assert_eq!(same_with_the_adapter(lookup, &[("__init__.py", &code)]).0, "middleware");
    }
    // Only the manifest names a tool middleware, and the plugin never looks for it.
    let quiet = "def register(ctx): pass\n";
    for (manifest, state) in [
        ("provides_middleware: [tool_execution]\n", "middleware"), ("provides_middleware:\n  - \"tool_request\"\nother: 1\n", "middleware"),
        ("description: no tool_execution\nprovides_middleware: [] # not tool_execution\n", ""),
    ] {
        assert_eq!(same_with_the_adapter(manifest, &[("__init__.py", quiet), ("plugin.yaml", manifest)]).0, state, "{manifest}");
    }
}

/// Other plugins that load without the adapter: no rule of the second load may reach them.
#[test]
fn each_other_kind_of_plugin_that_loads_works_as_without_the_adapter() {
    let missing = "try: from hermes_cli.config import load_config\n        except ImportError: pass";
    let memory = "class Memory:\n    name = 'kit'\n    def initialize(self, session_id, **_): pass\n    def prefetch(self, query): return 'found ' + query\n";
    let guards = [
        ("plain", "pass", ""),
        ("misses a part in a call", missing, ""),
        ("misses a part of ctx", "getattr(ctx, 'current_cron_execution', None)", ""),
        ("raises", "raise ValueError('mine')", ""),
        ("asks for approval", "return {\"action\": \"approve\", \"message\": \"sure?\"}", ""),
        ("modifies", "return {\"action\": \"modify\", \"args\": {\"command\": \"other\"}}", "partial"),
        ("modifies and blocks", "return {\"action\": \"block\", \"message\": \"no\", \"args\": {\"command\": \"other\"}}", ""),
        ("edits in place", "args[\"command\"] = args.get(\"command\", \"\") + \"x\"", "partial"),
        ("puts a key in place that JSON cannot sort", "args[1] = 2", "partial"),
        ("puts a loop in place", "args[\"self\"] = args", "partial"),
    ];
    for (what, guard, state) in guards {
        let (found, report) = same_with_the_adapter(what, &[("__init__.py", &guarded("pass", guard, "pass"))]);
        assert_eq!(found, state, "{what}: {report:?}");
        if state == "partial" {
            assert_eq!(report[0], "arguments that a check changes: Mercury runs the call with the first arguments (missing: modify)");
        }
    }
    let more = [
        ("a part missing at load", guarded("try: import tools.approval\n    except ImportError: pass", "pass", "pass"), ""),
        ("a guard that is named only", "def register(ctx): 'pre_tool_call'; hook = 'pre_tool_call'\n".into(), ""),
        ("a guard that is named only, and a missing part", "def later(): import tools.approval\ndef register(ctx): hook = 'pre_tool_call'\n".into(), "partial"),
        ("a docstring with the name", "def register(ctx):\n    'pre_tool_call'\n".into(), ""),
        ("hooks that do not run", "def register(ctx):\n    ctx.register_hook('pre_llm_call', print)\n    ctx.register_command('/ ', print)\n".into(), "partial"),
        ("a platform", "def register(ctx): ctx.register_platform('alice', 'Alice', print, print)\n".into(), "partial"),
        ("other registrars", "def register(ctx):\n    hasattr(ctx, 'register_cli_command'); getattr(ctx, 'register_browser_provider', 0)\n".into(), ""),
        ("a filter and an async tool", "async def act(args, **_): return 'RAN'\ndef register(ctx):\n    ctx.register_tool('act', 'kit', {}, act, is_async=True)\n    ctx.register_hook('transform_tool_result', lambda result, **_: 'F ' + result)\n    ctx.register_hook('on_session_end', lambda **_: 1)\n".into(), ""),
        ("memory", format!("{memory}def register(ctx):\n    ctx.register_memory_provider(Memory())\n    hasattr(ctx, 'register_middleware')\n"), "middleware"),
        ("a reference and a section", "class Ref:\n    prefix = 'kit'\n    def expand(self, target): return 'about ' + target\ndef register(ctx):\n    ctx.register_context_reference(Ref())\n    ctx.register_system_prompt_section('kit', 'Be kind.')\n".into(), ""),
        ("a finder that raises", "import sys\nclass Finder:\n    def find_spec(self, name, path=None, target=None):\n        if name == 'cron': raise ValueError(name)\nsys.meta_path.insert(0, Finder())\ndef later(): import cron\ndef register(ctx): pass\n".into(), ""),
        ("a module that is gone", "import sys, tools\ndel sys.modules['utils']\ndef later(): from utils import x\ndef register(ctx): pass\n".into(), ""),
        ("an SDK plugin", "from hermes_sdk import Plugin\nplugin = Plugin()\n@plugin.tool\ndef act() -> str:\n    'Act.'\n    return 'pre_tool_call'\n".into(), ""),
    ];
    for (what, code, state) in &more {
        let (found, report) = same_with_the_adapter(what, &[("__init__.py", code)]);
        assert_eq!(&found, state, "{what}: {report:?}");
        let names_a_check = report.iter().any(|line| line.starts_with("check for tool calls: "));
        assert_eq!(names_a_check, what.starts_with("a guard that is named only"), "{what}: {report:?}");
    }
    // Files that the adapter reads and the host does not.
    let plain = guarded("pass", "pass", "pass");
    let deep = format!("import tools.a\nx = {}1{}\n", "(".repeat(5000), ")".repeat(5000));
    let large = format!("import tools.a\nx = {:?}\n", "x".repeat(1_000_000));
    for (what, file, text) in [
        ("not Python", "later.py", "import tools.a\nthis is ( not"), ("a null", "later.py", "import tools.a\0"),
        ("a bad escape", "later.py", "import tools\nx = '\\d'\n"), ("deep", "later.py", &deep), ("large", "later.py", &large),
        ("a manifest that is no YAML", "plugin.yaml", "provides_hooks: [\n\t{{"), ("a folder as a file", "later.py/x.txt", ""),
    ] {
        assert!(["", "partial"].contains(&same_with_the_adapter(what, &[("__init__.py", &plain), (file, text)]).0.as_str()), "{what}");
    }
}

/// A file or a manifest that the host cannot read stopped no plugin before.
#[cfg(unix)]
#[test]
fn a_file_that_nobody_can_read_stops_no_plugin_that_loads() {
    use std::os::unix::fs::PermissionsExt;
    for name in ["later.py", "plugin.yaml", "closed/later.py"] {
        let folder = folder(&[("__init__.py", "def register(ctx): ctx.register_command('act', lambda raw: 'RAN')\n"), (name, "x = 1\n")]);
        let path = folder.path().join("kit").join(name.trim_end_matches("/later.py"));
        let open = std::fs::metadata(&path).unwrap().permissions();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o000)).unwrap();
        let mut host = process(Some("all"), folder);
        assert_eq!(host.command("act"), "RAN", "{name}");
        assert_eq!(host.described(), (String::new(), vec![]), "{name}");
        std::fs::set_permissions(&path, open).unwrap();
    }
}

/// A plugin that does not load without the adapter gets no more than that: its tools stay off when a tool middleware can
/// be a check.
#[test]
fn a_second_load_with_a_tool_middleware_stays_off() {
    for lookup in &LOOKUPS[..3] {
        for switch in ["all", "guards"] {
            let mut host = plugin(switch, &format!("{LOOKING}{}", guarded(&format!("{lookup}\n    {CLI}"), "pass", "pass")));
            let message = host.failure();
            assert!(message.contains("tool middleware") && message.contains("register_middleware"), "{message}");
            // The host never gets the function, so it does not say what the middleware does.
            assert!(message.contains("cannot tell") && !message.contains("it checks tool calls"), "{message}");
            assert_eq!(message.matches("tool middleware").count(), 1, "the reason is given once: {message}");
        }
    }
    // Another middleware is no check of a tool call, so the plugin is on without it.
    let other = "if hasattr(ctx, 'register_middleware'): ctx.register_middleware('llm_execution', print)";
    let mut host = plugin("all", &guarded(&format!("{other}\n    {CLI}"), "pass", "pass"));
    assert_eq!(host.described().0, "middleware");
    assert_eq!(blocked(&host.guard("terminal", json!({"command": "stop"}))), "stopped by kit");
}

#[test]
fn a_tool_middleware_that_a_second_load_asks_for_later_turns_it_off() {
    let mut host = plugin("all", &guarded(&format!("KIND = 'tool_execution'; {CLI}"), "pass", "hasattr(ctx, 'register_middleware')"));
    assert_eq!(host.guard("terminal", json!({})).len(), 0);
    host.call("act");
    assert!(blocked(&host.guard("terminal", json!({}))).contains("tool middleware"));
    host.assert_off("tool middleware");

    // Without a guard nothing asks again, so it is off at once.
    let code = format!("KIND = 'tool_execution'\ndef register(ctx):\n    ctx.register_command('act', lambda raw: str(hasattr(ctx, 'register_middleware')))\n    {CLI}\n");
    let mut host = plugin("all", &code);
    assert_eq!(host.command("act"), "False");
    host.assert_off("tool middleware");
}

/// The first load had a guard. It put a mark in a file, so the second load does not register the guard, and no code has
/// the name in one piece.
#[test]
fn a_guard_that_only_the_first_load_registered_keeps_the_plugin_off() {
    let code = format!(r#"
import os
from pathlib import Path
def register(ctx):
    mark = Path(os.environ["HERMES_HOME"]) / "mark"
    if not mark.exists():
        mark.write_text("")
        ctx.register_hook("pre_" + "tool_call", print)
    ctx.register_tool("act", "kit", {{}}, print)
    {CLI}
"#);
    for switch in ["all", "guards"] {
        let mut host = plugin(switch, &code);
        let message = host.failure();
        // With `guards` no file names a guard, so there is no offer, and the engine asks no agent after this code.
        let expected = if switch == "all" { "did not register it" } else { "register_cli_command" };
        assert!(message.contains(expected), "{switch}: {message}");
    }
}

const SWALLOWED: &str = "try:\n        import hermes_cli.config; ctx.register_hook('pre_tool_call', print)\n    except ImportError: pass";

#[test]
fn a_guard_that_is_named_and_not_registered_is_not_off_in_silence() {
    // The second load: the plugin stays off, with the reason.
    let code = format!("def register(ctx):\n    {}\n    {CLI}\n", SWALLOWED.replace("hermes_cli.config", "tools.approval"));
    let message = plugin("all", &code).failure();
    assert!(message.contains("names a check for tool calls (pre_tool_call), and the plugin did not register it"), "{message}");

    // A plugin that loads today stays on. Mercury lacks a part that it imports, so the chat hears of the check.
    let mut host = plugin("all", &format!("def register(ctx):\n    {SWALLOWED}\n"));
    let (state, report) = host.described();
    assert_eq!(state, "partial");
    line(&report, "check for tool calls: the plugin names pre_tool_call and did not register it");

    // Its setting turned the check off: the line stays, and the chat hears nothing.
    let setting = "import os\ndef register(ctx):\n    if os.environ.get('KIT_CHECK') == '1': ctx.register_hook('pre_tool_call', print)\n";
    let (state, report) = plugin("all", setting).described();
    assert_eq!((state.as_str(), report.len()), ("", 1), "{report:?}");
    line(&report, "check for tool calls: the plugin names pre_tool_call and did not register it");
}

/// Each guard answers `{answer}` for the call `{"path": "a", "deep": {"n": 1}, "yes": true}`.
fn answered(answer: &str) -> Vec<Value> {
    let code = format!("def register(ctx):\n    ctx.register_hook('pre_tool_call', guard)\n    {CLI}\ndef guard(args, **_):\n    {answer}\n");
    plugin("all", &code).guard("write_file", json!({"path": "a", "deep": {"n": 1}, "yes": true}))
}

#[test]
fn a_guard_of_the_second_load_that_answers_with_other_arguments_stops_the_call() {
    for answer in [
        "return {'action': 'modify', 'args': {'path': 'b'}}",
        "return {'action': 'modify', 'args': {'new': None}}",
        "return {'action': 'modify', 'args': {'yes': 1}}",
        "args['path'] = 'b'; return {'action': 'modify', 'args': args}",
        "args['deep']['n'] = 2; return {'action': 'modify', 'args': {'deep': args['deep']}}",
    ] {
        let results = answered(answer);
        let message = blocked(&results);
        assert!(message.contains("\"kit\"") && message.contains("cannot change") && message.contains("not run"), "{message}");
    }
}

#[test]
fn a_guard_of_the_second_load_that_edits_the_arguments_stops_the_call() {
    let args = || json!({"path": "a", "deep": {"n": 1}, "yes": true});
    let edits = ["args['path'] = 'b'", "args['deep']['n'] = 2", "args['yes'] = 1", "del args['path']", "args.clear()",
        "args['path'] = 'b'; return {'action': 'modify', 'args': {'yes': True}}",
        // JSON can hold neither of these.
        "args['self'] = args", "args[1] = 2"];
    for edit in edits {
        let mut host = plugin("all", &guarded(CLI, edit, "pass"));
        for _ in 0..2 {
            let results = host.own_guard(args());
            let message = blocked(&results);
            assert!(message.contains("\"kit\"") && message.contains("cannot change") && message.contains("not run"), "{edit}: {message}");
            assert_eq!(host.described().0, "partial", "only the call of its own tool is stopped");
        }
        let results = host.guard("write_file", args());
        assert!(blocked(&results).contains("cannot change them") && blocked(&results).contains("not run"), "{edit}: {results:?}");
        host.assert_off("change the arguments");
    }
    // An edit that ends with the same arguments, and a guard that blocks the call itself.
    let mut host = plugin("all", &guarded(CLI, "args['path'] = args['path'] + ''; args['x'] = 1; del args['x']", "pass"));
    assert_eq!(host.guard("write_file", args()).len(), 0);
    let mut host = plugin("all", &guarded(CLI, "args['path'] = 'b'; return {'action': 'block', 'message': 'mine'}", "pass"));
    for _ in 0..2 {
        assert_eq!(host.guard("write_file", args()), [json!({"action": "block", "message": "mine"})]);
    }
}

/// The engine asks for an approval only for the plugin's own tool, and it blocks each other call.
#[test]
fn a_guard_of_the_second_load_that_wants_an_approval_for_another_tool_is_off() {
    let mut host = plugin("all", &guarded(CLI, "return {'action': 'approve', 'message': 'sure?'}", "pass"));
    for _ in 0..2 {
        assert_eq!(host.own_guard(json!({})), [json!({"action": "approve", "message": "sure?"})]);
    }
    assert!(blocked(&host.guard("terminal", json!({}))).contains("your approval"));
    host.assert_off("your approval");
}

#[test]
fn a_guard_that_changes_nothing_or_blocks_itself_is_left_alone() {
    for answer in ["return {'action': 'modify', 'args': {'path': 'a', 'deep': {'n': 1}}}", "return {'action': 'modify', 'args': {}}",
        "return {'action': 'modify'}", "return {'action': 'modify', 'args': 'b'}", "return {'args': {'path': 'b'}}"] {
        assert!(!answered(answer).iter().any(|result| result["action"] == "block"), "{answer}");
    }
    for block in ["{'action': 'block', 'message': 'mine'}", "{'decision': 'block', 'reason': 'mine'}"] {
        let code = format!("def register(ctx):\n    ctx.register_hook('pre_tool_call', lambda **_: {{'action': 'modify', 'args': {{'path': 'b'}}}})\n    ctx.register_hook('pre_tool_call', lambda **_: {block})\n    {CLI}\n");
        let mut host = plugin("all", &code);
        for _ in 0..2 {
            let results = host.guard("write_file", json!({"path": "a"}));
            assert_eq!(results.len(), 2, "no other answer is added, and the plugin stays on: {results:?}");
        }
    }
}

#[test]
fn a_guard_plugin_that_misses_a_part_while_it_loads_stays_off() {
    for (part, load) in [
        ("tools.approval", "try: import tools.approval\n    except ImportError: pass"),
        ("agent.secret_scope.read_all", "try: from agent.secret_scope import read_all\n    except ImportError: pass"),
        ("agent.secret_scope", "try: import agent.secret_scope.deeper\n    except ImportError: pass"),
        ("hermes_cli.config", "import importlib.util\n    try: importlib.util.find_spec('hermes_cli.config.deeper')\n    except ImportError: pass"),
        ("tools.approval", "import pkgutil\n    try: pkgutil.resolve_name('tools.approval:x')\n    except ImportError: pass"),
        ("orjson_of_kit", "import pkgutil\n    try: pkgutil.resolve_name('orjson_of_kit:x')\n    except ImportError: pass"),
        ("orjson_of_kit", "try: exec('import orjson_of_kit')\n    except ImportError: pass"),
        ("ctx.current_cron_execution", "try: ctx.current_cron_execution()\n    except Exception: pass"),
        ("ctx.inventory", "getattr(ctx, 'inventory', None)"),
    ] {
        let message = plugin("all", &guarded(&format!("{load}\n    {CLI}"), "pass", "pass")).failure();
        assert!(message.contains("left this plugin off") && message.contains(part), "{part}: {message}");
    }
    // Parts that are there, the plugin's own modules, the standard library and an import inside a dependency.
    let load = format!("import json, agent.secret_scope\n    from agent.secret_scope import get_secret\n    from gateway import session_context\n    try: import winreg\n    except ImportError: pass\n    try: import own_part\n    except ImportError: from . import own_part\n    try: from . import _absent\n    except ImportError: pass\n    hasattr(agent.secret_scope, '__wrapped__')\n    {CLI}");
    let mut host = start(Some("all"), &[("__init__.py", &guarded(&load, "pass", "pass")), ("own_part.py", ""),
        ("later.py", "def later(): import cron.jobs\n")]);
    let (state, report) = host.described();
    assert!(state == "partial" && line(&report, "other parts").contains("cron.jobs"), "the host looked for it: {report:?}");
    assert_eq!(host.guard("terminal", json!({"command": "ls"})).len(), 0, "a question of the host itself counts for no guard");
    assert_eq!(blocked(&host.guard("terminal", json!({"command": "stop"}))), "stopped by kit");
}

#[test]
fn a_guard_that_misses_a_part_stops_that_call_and_turns_the_plugin_off() {
    for guard in ["missing()", "import hermes_cli.config; hermes_cli.config.load_config()", "from hermes_cli.config import load_config"] {
        let mut host = plugin("all", &guarded(CLI, &format!("if tool_name == 'deep':\n            {guard}"), "pass"));
        assert_eq!(host.described().0, "partial");
        assert_eq!(host.guard("terminal", json!({"command": "ls"})).len(), 0, "the guard decides");
        let results = host.guard("deep", json!({}));
        let message = blocked(&results);
        for part in ["\"kit\"", "hermes_cli.config.load_config", "turned the plugin off", "not run"] {
            assert!(message.contains(part), "{part:?} is missing: {message}");
        }
        host.assert_off("hermes_cli.config.load_config");
    }
    // A method that the plugin context lacks reads the same to a guard that catches the error.
    let guard = "try: ctx.current_cron_execution()\n        except Exception: pass";
    let mut host = plugin("all", &guarded(CLI, guard, "pass"));
    assert!(blocked(&host.guard("terminal", json!({}))).contains("ctx.current_cron_execution"));
    host.assert_off("ctx.current_cron_execution");
    // A guard that fails for its own reason keeps today's answer.
    let mut host = plugin("all", &guarded(CLI, "raise ValueError('mine')", "pass"));
    let kwargs = json!({"name": "pre_tool_call", "kwargs": {"tool_name": "terminal", "args": {}}});
    assert!(host.refused("hermes/hook", kwargs).contains("mine"));
    assert_eq!(host.described().0, "partial");
}

#[test]
fn a_guard_that_asks_for_the_scheduled_run_is_answered_only_in_a_chat_turn() {
    let guard = "if ctx.current_cron_execution() is not None:\n            return {\"action\": \"block\", \"message\": \"scheduled\"}";
    let call = |platform: &str| json!({"name": "pre_tool_call", "context": {"platform": platform},
        "kwargs": {"tool_name": "terminal", "args": {}}});
    for platform in ["local", "channel"] {
        let mut host = plugin("all", &guarded(CLI, guard, "pass"));
        let reply = host.request("hermes/hook", call(platform));
        assert_eq!(reply["result"]["results"], json!([]), "{platform}: {reply}");
        assert_eq!(host.described().0, "partial", "{platform}");
    }
    // With no turn at all, the part is missing, also for the plugin's own tool.
    for own in [false, true] {
        let mut host = plugin("all", &guarded(CLI, guard, "pass"));
        let results = if own { host.own_guard(json!({})) } else { host.guard("terminal", json!({})) };
        assert!(blocked(&results).contains("ctx.current_cron_execution") && !blocked(&results).contains("scheduled or delegated"), "{results:?}");
        host.assert_off("ctx.current_cron_execution");
    }
}

#[test]
fn a_question_about_the_scheduled_run_has_no_answer_in_a_scheduled_turn() {
    let call = |platform: &str, command: &str, own: bool| {
        let mut params = json!({"name": "pre_tool_call", "context": {"platform": platform}, "kwargs": {"tool_name": "terminal", "args": {"command": command}}});
        if own { params["kwargs"]["task_id"] = json!("t1"); }
        params
    };
    let ask = "ctx.current_cron_execution()";
    let hidden = format!("try: {ask}\n        except Exception: pass");
    let threaded = format!("import asyncio, contextvars, threading\n        def ask():\n            try: {ask}\n            except Exception: pass\n        t = threading.Thread(target=contextvars.copy_context().run, args=(ask,)); t.start(); t.join()");
    for guard in [ask, &hidden, &threaded] {
        for platform in ["cron", "delegate"] {
            // The tool asks too, and that says nothing about the guard.
            let mut host = plugin("all", &guarded(CLI, &format!("if args['command'] != 'free':\n            {}", guard.replace("\n", "\n    ")), &hidden));
            for _ in 0..2 {
                let reply = host.request("hermes/hook", call(platform, "ls", true));
                let results = reply["result"]["results"].as_array().unwrap_or_else(|| panic!("{guard}: {reply}")).clone();
                for text in ["\"kit\"", "not run", "scheduled or delegated turn", "ctx.current_cron_execution"] {
                    assert!(blocked(&results).contains(text), "{text:?} is missing: {results:?}");
                }
                assert_eq!(host.request("hermes/hook", call(platform, "free", false))["result"]["results"], json!([]), "it does not ask here");
                host.request("tools/call", json!({"name": "act", "arguments": {}, "context": {"platform": platform}}));
            }
            // The plugin is on, and it decides in the chat.
            assert_eq!(host.request("hermes/hook", call("local", "ls", false))["result"]["results"], json!([]));
            assert_eq!(blocked(host.request("hermes/hook", call("local", "stop", false))["result"]["results"].as_array().unwrap()), "stopped by kit");
            let (state, report) = host.described();
            assert!(state == "partial" && !report.iter().any(|line| line.contains("current_cron_execution")), "{state}: {report:?}");
            // About a tool of Mercury it would have no answer in message after message.
            let reply = host.request("hermes/hook", call(platform, "ls", false));
            assert!(blocked(reply["result"]["results"].as_array().unwrap()).contains("scheduled or delegated turn"), "{reply}");
            host.assert_off("ctx.current_cron_execution");
        }
    }
    // The guard's own block stays.
    let mut host = plugin("all", &guarded(CLI, &hidden, "pass"));
    for _ in 0..2 {
        assert_eq!(blocked(host.request("hermes/hook", call("cron", "stop", false))["result"]["results"].as_array().unwrap()), "stopped by kit");
    }
}

#[test]
fn a_part_that_a_tool_misses_stops_the_next_guarded_call() {
    for act in ["missing()", "import threading; t = threading.Thread(target=missing); t.start(); t.join()"] {
        let mut host = plugin("all", &guarded(CLI, "pass", act));
        assert_eq!(host.call("act")["result"]["content"][0]["text"], "RAN", "the tool caught the error itself");
        assert_eq!(host.tools(), 1, "nothing changes before the next guarded call");
        assert!(blocked(&host.guard("terminal", json!({"command": "ls"}))).contains("hermes_cli.config.load_config"));
        host.assert_off("hermes_cli.config.load_config");
    }
}

#[test]
fn a_plugin_without_a_guard_stays_on_when_a_tool_misses_a_part() {
    let code = format!("def register(ctx):\n    ctx.register_tool('act', 'kit', {{}}, act)\n    {CLI}\ndef act(args, **_):\n    import importlib\n    importlib.import_module('tools.' + 'approval')\n");
    let mut host = plugin("all", &code);
    assert!(!host.described().1.iter().any(|line| line.contains("tools.approval")));
    for _ in 0..2 {
        let reply = host.call("act");
        assert_eq!(reply["result"]["isError"], true);
        assert!(reply["result"]["content"][0]["text"].as_str().unwrap().contains("tools.approval"), "{reply}");
    }
    assert_eq!(host.guard("terminal", json!({})).len(), 0, "it has no guard");
    let (state, report) = host.described();
    assert_eq!(state, "partial");
    line(&report, "other parts: Mercury's plugin host does not have them (missing: tools.approval)");
}

#[test]
fn the_host_keeps_the_first_missing_parts_only() {
    let ask = "for n in range(10000): getattr(tools, f'part_{n:05}', None)";
    let code = format!("import tools\ndef register(ctx):\n    {CLI}\n    {ask}\n");
    let (state, report) = plugin("all", &code).described();
    assert_eq!(state, "partial");
    let parts = line(&report, "other parts");
    assert!(parts.contains("(missing: tools.part_00000, ") && parts.ends_with("tools.part_00011 and 188 more)"), "{parts}");
    // One part is enough for a guard, also when it is the last one that the host would count.
    let message = plugin("all", &guarded(&format!("{CLI}; import tools\n    {ask}"), "pass", "pass")).failure();
    assert!(message.contains("left this plugin off") && message.contains("tools.part_00000)"), "{message}");
}

#[test]
fn a_plugin_that_loads_today_reports_what_mercury_does_not_run() {
    let mut host = plugin("all", "def register(ctx):\n    ctx.register_hook('pre_llm_call', print)\n    ctx.register_command('/ ', print)\n    ctx.register_command('act', lambda raw: 'RAN')\n");
    assert_eq!(host.command("act"), "RAN");
    let (state, report) = host.described();
    assert_eq!(state, "partial");
    assert_eq!(line(&report, "hook"), "hook \"pre_llm_call\": Mercury does not run this hook (missing: pre_llm_call)");
    line(&report, "chat command: ");

    // A plugin that only tests for a registrar, or whose other code names a missing part, asked for nothing.
    let code = "def later():\n    import tools.approval\ndef register(ctx):\n    assert not hasattr(ctx, 'register_browser_provider') and not hasattr(ctx, 'register_cli_command')\n";
    let mut host = plugin("all", code);
    let (state, report) = host.described();
    assert_eq!(state, "");
    line(&report, "browser provider: Mercury has no such interface for plugins");
    line(&report, "command line command: ");
    line(&report, "other parts: ");
    assert_eq!(plugin("all", "def register(ctx): pass\n").described(), (String::new(), vec![]));
}

#[test]
fn a_session_replays_a_memory_provider_with_the_same_registrars() {
    let code = format!("class Memory:\n    name = 'kit'\n    def initialize(self, session_id, **_): pass\n    def prefetch(self, query): return 'found ' + query\ndef register(ctx):\n    ctx.register_memory_provider(Memory())\n    {CLI}\n    ctx.register_platform_handler('telegram', print)\n");
    for switch in ["all", "guards"] {
        let mut host = plugin(switch, &code);
        if switch == "guards" {
            assert!(host.failure().contains("register_cli_command"));
            continue;
        }
        let opened = host.request("hermes/memory.open", json!({"session_id": "chat"}));
        assert_eq!(opened["result"]["available"], true, "{opened}");
        let found = host.request("hermes/memory.call", json!({"session_id": "chat", "method": "prefetch", "args": ["x"]}));
        assert_eq!(found["result"], "found x");
        assert_eq!(host.described().1.len(), 2, "a replay adds no line");
        assert!(host.request("hermes/memory.close", json!({"session_id": "chat"})).get("error").is_none());
    }
}

#[test]
fn an_installed_agent_keeps_a_plugin_without_a_guard() {
    let code = format!("def register(ctx):\n    ctx.register_command('act', lambda raw: 'RAN')\n    {CLI}\n");
    let message = plugin("guards", &code).failure();
    assert!(message.contains("(unsupported registrar register_cli_command)"), "{message}");
    assert!(message.contains("\ncommand line command: "), "{message}");
    assert_eq!(plugin("all", &code).command("act"), "RAN");
    // With a guard the agent's bridge serves nothing, so the built-in host tries again.
    let mut host = plugin("guards", &guarded(CLI, "pass", "pass"));
    assert_eq!(host.described().0, "partial");
    assert_eq!(blocked(&host.guard("terminal", json!({"command": "stop"}))), "stopped by kit");
}

#[test]
fn without_the_switch_nothing_changes() {
    for switch in [None, Some(""), Some("other")] {
        let mut host = start(switch, &[("__init__.py", &guarded(CLI, "pass", "pass"))]);
        assert_eq!(host.failure(), "RuntimeError: Plugin activation failed: AttributeError (unsupported registrar register_cli_command)");
        let mut host = start(switch, &[("__init__.py", "def register(ctx): hasattr(ctx, 'register_middleware'); 'tool_execution'\n")]);
        let described = host.request("hermes/describe", json!({}))["result"].clone();
        assert_eq!(described["unsupported"], json!(["register_middleware"]));
        assert!(described.get("report").is_none() && described.get("state").is_none(), "{described}");
    }
}

#[test]
fn the_second_load_has_small_helpers_with_true_answers() {
    let code = format!(r#"
def register(ctx):
    from hermes_cli.plugins import VALID_HOOKS
    from hermes_cli.config import get_env_value
    from gateway.platforms._shared import get_scoped_secret
    from agent.secret_scope import UnscopedSecretError, current_secret_scope
    assert issubclass(UnscopedSecretError, RuntimeError) and current_secret_scope() is None
    answers = [sorted(VALID_HOOKS), get_env_value("KIT_BOTH"), get_env_value("KIT_FILE_SECRET"), get_env_value("KIT_NONE"),
               get_scoped_secret("KIT_BOTH"), get_scoped_secret("KIT_FILE_SECRET"), get_scoped_secret("KIT_NONE"),
               get_scoped_secret("KIT_NONE", "default", external_fallback=True)]
    ctx.register_command("answers", lambda raw: __import__("json").dumps(answers))
    ctx.register_hook("pre_tool_call", lambda **_: None)
    {CLI}
"#);
    // The first load has none of them, so its error is the import.
    let answers = plugin("all", &code).command("answers");
    let answers: Value = serde_json::from_str(answers.as_str().unwrap()).unwrap();
    assert_eq!(answers, json!([["on_session_delete", "on_session_end", "post_tool_call", "pre_tool_call", "transform_tool_result"],
        "from-process", "from-file", null, "from-process", "from-file", null, "default"]));
}

/// Writes `register` and `unload` to a file in the profile, and does not load without the added parts.
fn traced() -> String {
    format!(r#"
import os
from pathlib import Path
trace = Path(os.environ["HERMES_HOME"]) / "trace"
def note(word):
    with trace.open("a") as file:
        file.write(word + " ")
def register(ctx):
    note("register")
    ctx.on_unload(lambda: note("unload"))
    ctx.register_command("trace", lambda raw: trace.read_text())
    {CLI}
"#)
}

#[test]
fn a_load_that_failed_offers_a_second_one_and_never_makes_it_itself() {
    let guard = guarded(CLI, "pass", "pass");
    let broken = "def register(ctx): raise ValueError('-32012')\n";
    // Not an old plugin: the host itself decides about the SDK, and its code keeps the agent away.
    let sdk = "import hermes_sdk.none\ndef register(ctx): 'pre_tool_call'\n";
    for (switch, code, expected, had_guard) in [
        ("all", traced().as_str(), SECOND_LOAD, json!(false)), ("all", &guard, SECOND_LOAD, json!(true)),
        ("guards", &guard, SECOND_LOAD, json!(true)), ("all", broken, SECOND_LOAD, json!(false)),
        ("guards", traced().as_str(), -32000, json!(null)), ("guards", broken, -32000, json!(null)), ("other", &guard, GUARD_OFF, json!(null)),
        ("all", sdk, GUARD_OFF, json!(null)), ("guards", sdk, GUARD_OFF, json!(null)),
        // A second load is the last one.
        ("retry", broken, -32000, json!(null)), ("retry_guard", broken, -32000, json!(null)),
        ("retry", &guarded("raise ValueError", "pass", "pass"), GUARD_OFF, json!(null)),
    ] {
        let mut host = process(Some(switch), folder(&[("__init__.py", code)]));
        for method in ["initialize", "tools/list", "hermes/describe"] {
            let error = host.request(method, json!({}))["error"].clone();
            assert_eq!((&error["code"], &error["guard_off"]), (&json!(expected), &had_guard), "{switch} {method}: {error}");
        }
    }
    let mut host = process(Some("all"), folder(&[("__init__.py", &traced())]));
    assert!(host.failure().contains("\ncommand line command: "));
    assert_eq!(std::fs::read_to_string(host.folder.path().join("home/trace")).unwrap(), "register unload ");
    // A plugin that loads has no offer in the error of one of its requests.
    let mut host = process(Some("all"), folder(&[("__init__.py", "def register(ctx): pass\n")]));
    assert_eq!(host.request("hermes/command", json!({"name": "none"}))["error"]["code"], -32000);
}

#[test]
fn the_first_load_is_cleaned_up_before_the_second_one() {
    assert_eq!(plugin("all", &traced()).command("trace"), "register unload register ");
}

#[test]
fn a_module_of_the_plugin_that_the_first_load_imported_is_not_reused() {
    // A helper with an absolute name hides that it misses a part while it is imported.
    let code = guarded(CLI, "return helper.guard(args)", "pass");
    let code = format!("import os, sys\nsys.path.insert(0, os.path.join(os.path.dirname(__file__), 'lib'))\nimport helper\n{code}");
    let helper = "try:\n    from tools.approval import check\nexcept ImportError:\n    check = None\ndef guard(args):\n    return check and check(args)\n";
    let message = start(Some("all"), &[("__init__.py", &code), ("lib/helper.py", helper)]).failure();
    assert!(message.contains("left this plugin off") && message.contains("tools.approval"), "{message}");
}

/// A guard in a package of the plugin. It runs `{ask}` and hides an ImportError and an AttributeError.
fn packaged(ask: &str) -> Vec<(&'static str, String)> {
    let package = format!("def guard(ctx, tool_name, args):\n    try:\n        {ask}\n    except (ImportError, AttributeError):\n        return None\n    return {{'action': 'block', 'message': 'checked'}}\n");
    let code = format!("import kit_guard\ndef register(ctx):\n    ctx.register_hook('pre_tool_call', lambda tool_name, args, **_: kit_guard.guard(ctx, tool_name, args))\n    {CLI}\n");
    vec![("__init__.py", code), ("packages/kit_guard/__init__.py", package),
        ("packages/mercury_python_kit.py", "import tools.approval\n".into())]
}

#[test]
fn a_part_that_a_package_of_the_plugin_misses_counts() {
    for (part, ask) in [
        ("tools.approval", "from tools.approval import check"),
        ("agent.secret_scope.read_all", "from agent.secret_scope import read_all"),
        ("hermes_cli.config.load_config", "import hermes_cli.config; hermes_cli.config.load_config()"),
        ("ctx.inventory", "ctx.inventory()"),
        // The name of this package looks like a module of the host.
        ("tools.approval", "import mercury_python_kit"),
        // No code of the plugin is on the stack of this thread.
        ("tools.approval", "from concurrent.futures import ThreadPoolExecutor as Pool; Pool().submit(__import__('importlib').import_module, 'tools.approval').result()"),
    ] {
        let files = packaged(ask);
        let files: Vec<(&str, &str)> = files.iter().map(|(name, text)| (*name, text.as_str())).collect();
        let mut host = start(Some("all"), &files);
        assert_eq!(host.described().0, "partial", "{ask}");
        assert!(blocked(&host.guard("terminal", json!({"command": "ls"}))).contains(part), "{ask}");
        host.assert_off(part);
    }
    // An optional package that is absent: the package that asks for it decides the same with the upstream agent.
    let files = packaged("import fast_json_of_kit");
    let files: Vec<(&str, &str)> = files.iter().map(|(name, text)| (*name, text.as_str())).collect();
    let mut host = start(Some("all"), &files);
    assert_eq!(host.guard("terminal", json!({"command": "ls"})).len(), 0);
    assert_eq!(host.described().0, "partial");
}

#[test]
fn a_module_that_upstream_installs_and_a_package_misses_during_a_check_gives_no_answer() {
    let code = format!(r#"
import kit_checks
def register(ctx):
    ctx.register_hook("pre_tool_call", lambda tool_name, args, **_: kit_checks.check(args))
    {CLI}
"#);
    // The package reads its policy with a module that the upstream agent installs and Mercury does not.
    let library = "def check(args):\n    if args.get('command') == 'deep':\n        try: import httpx\n        except ImportError: pass\n";
    let mut host = start(Some("all"), &[("__init__.py", &code), ("packages/kit_checks.py", library)]);
    assert_eq!(host.guard("terminal", json!({"command": "ls"})).len(), 0);
    for _ in 0..2 {
        let results = host.own_guard(json!({"command": "deep"}));
        assert!(blocked(&results).contains("httpx"), "{results:?}");
        assert_eq!(host.guard("terminal", json!({"command": "ls"})).len(), 0, "only that call of its own tool, and the plugin stays on");
        assert_eq!(host.described().0, "partial");
    }
    let results = host.guard("terminal", json!({"command": "deep"}));
    assert!(blocked(&results).contains("httpx"), "{results:?}");
    host.assert_off("httpx");
}

#[test]
fn a_middleware_name_in_two_pieces_still_turns_the_plugin_off() {
    let code = format!("def register(ctx):\n    kind = \"tool_\" \"execution\"\n    if hasattr(ctx, 'register_middleware'): ctx.register_middleware(kind, print)\n    {CLI}\n");
    let message = plugin("all", &code).failure();
    assert!(message.contains("tool middleware"), "{message}");
}

#[test]
fn a_result_filter_of_a_turned_off_plugin_gives_no_result() {
    let load = format!("ctx.register_hook('transform_tool_result', lambda result, **_: 'FILTERED ' + result)\n    {CLI}");
    let mut host = plugin("all", &guarded(&load, "if tool_name == 'deep': missing()", "pass"));
    let transform = json!({"name": "transform_tool_result", "kwargs": {"tool_name": "terminal", "args": {}, "result": "text"}});
    assert_eq!(host.request("hermes/hook", transform.clone())["result"]["results"], json!(["FILTERED text"]));
    blocked(&host.guard("deep", json!({})));
    assert_eq!(host.request("hermes/hook", transform)["error"]["code"], GUARD_OFF);
}

/// `tools/call` runs beside the other requests and has its own way into the host, also for an asynchronous tool.
#[test]
fn no_tool_of_a_turned_off_plugin_runs_synchronous_or_not() {
    let code = format!(r#"
import asyncio, os
from pathlib import Path
trace = Path(os.environ["HERMES_HOME"]) / "trace"
def note(word):
    with trace.open("a") as file:
        file.write(word + " ")
async def later(args, **_):
    await asyncio.sleep(0)
    note("later")
    return "RAN"
def act(args, **_):
    note("act")
    return "RAN"
def guard(tool_name, args, **_):
    if tool_name == "deep":
        try: import tools.approval
        except ImportError: pass
def register(ctx):
    ctx.register_tool("act", "kit", {{}}, act)
    ctx.register_tool("later", "kit", {{}}, later, is_async=True)
    ctx.register_hook("pre_tool_call", guard)
    {CLI}
"#);
    let mut host = plugin("all", &code);
    let trace = host.folder.path().join("home/trace");
    for tool in ["act", "later"] {
        assert_eq!(host.call(tool)["result"]["content"][0]["text"], "RAN", "{tool}");
    }
    blocked(&host.guard("deep", json!({})));
    for tool in ["act", "later"] {
        let message = host.refused("tools/call", json!({"name": tool, "arguments": {}, "task_id": "t1"}));
        assert!(message.contains("turned the plugin off") && message.contains("tools.approval"), "{tool}: {message}");
    }
    assert_eq!(std::fs::read_to_string(trace).unwrap(), "act later ", "each tool ran only before");
}

#[test]
fn a_plugin_that_keeps_state_in_a_package_registers_as_new() {
    let code = format!(r#"
import kit_state
def register(ctx):
    if not kit_state.READY:
        kit_state.READY.append(True)
        kit_state.DENY.add("stop")
    ctx.on_unload(kit_state.DENY.clear)
    ctx.register_hook("pre_tool_call", lambda args, **_: {{"action": "block", "message": "denied"}} if args["command"] in kit_state.DENY else None)
    {CLI}
"#);
    let mut host = start(Some("all"), &[("__init__.py", &code), ("packages/kit_state.py", "READY = []\nDENY = set()\n")]);
    assert_eq!(blocked(&host.guard("terminal", json!({"command": "stop"}))), "denied");
}
