//! Item C2: `setup`, cleanup and background tasks of an SDK plugin, and the services that `setup` and a tool get. The
//! first tests are the safety rule: no `setup` runs for a plugin that Mercury refuses after its import.
use super::{GUARD_OFF, HOOK, request, talk, worker};
use serde_json::{Value, json};
use std::time::{SystemTime, UNIX_EPOCH};

/// `mark` leaves a name in the file `MARKS`, which the test reads.
const START: &str = "
import asyncio, threading, time
import SDK
from SDK import Plugin, SetupContext, ToolCall
from SDK.hooks import tool
plugin = Plugin()
def mark(name):
    with open(MARKS, 'a') as file: file.write(name + ' ')
";

const SETUP: &str = "
@plugin.setup
def ready(ctx):
    mark('setup')
    return lambda: mark('cleanup')
";

/// A tool with code of the plugin at the start too: a function for its schema.
const ACT: &str = "
from typing import Annotated
from pydantic import Field
def extra(schema): mark('schema')
@plugin.tool
def act(value: Annotated[int, Field(json_schema_extra=extra)]) -> int:
    'Act.'
    mark('tool')
    return value
";

const COMMAND: &str = "
@plugin.cli_command('kit')
def info(ctx, args): mark('command')
";

const MEMORY: &str = "
def make(): mark('memory')
plugin.memory(make)
";

const GUARD_REASON: &str = "RuntimeError: This plugin checks tool calls with the plugin SDK, and Mercury does not run such a check yet.";
const SETTINGS: &str = "SDK part services.Services.settings is not offered by Mercury";

/// Load a plugin, and return its reply to each request and the marks that it left until its process ended.
fn run(plugin: &str, requests: &[Value]) -> (Vec<Value>, String) {
    let dir = tempfile::tempdir().unwrap();
    let marks = dir.path().join("marks");
    let path = format!("{:?}", marks.to_str().unwrap());
    let code = format!("{START}{plugin}").replace("MARKS", &path);
    let replies = talk(&code, &[], true, requests);
    (replies, std::fs::read_to_string(marks).unwrap_or_default())
}

fn act() -> Value {
    let params = json!({"name": "act", "arguments": {"value": 4}});
    request(1, "tools/call", params)
}

fn list() -> Value {
    request(2, "tools/list", json!({}))
}

fn host_request(method: &str, params: Value) -> Value {
    request(3, &HOOK.replace("hook", method), params)
}

fn describe() -> Value {
    host_request("describe", json!({}))
}

fn unload() -> Value {
    host_request("unload", json!({}))
}

fn names(reply: &Value) -> Vec<&str> {
    let tools = reply["result"]["tools"].as_array();
    tools
        .unwrap_or_else(|| panic!("{reply}"))
        .iter()
        .map(|tool| tool["name"].as_str().unwrap())
        .collect()
}

/// The text of a tool result.
fn text(reply: &Value) -> &str {
    reply["result"]["content"][0]["text"]
        .as_str()
        .unwrap_or_else(|| panic!("{reply}"))
}

/// The plugin is off for this reason and serves nothing. Returns its marks.
fn refused(plugin: &str, reason: &str) -> String {
    let (replies, marks) = run(plugin, &[list(), act(), describe()]);
    assert_eq!(replies[0]["error"]["message"], reason, "{plugin}");
    for reply in replies {
        assert_eq!(reply["error"]["code"], GUARD_OFF, "{plugin}: {reply}");
    }
    marks
}

/// Stays: the import shows a guard, or misses a part. Then no more code of the plugin runs.
#[test]
fn no_setup_runs_for_a_declared_guard_or_a_part_missed_at_import() {
    let guard = "@plugin.on(tool.before_call)\ndef guard(ctx, event): mark('guard')\n";
    let group = guard.replace("plugin.", "group.");
    for refusal in [
        guard.to_owned(),
        format!("group = Plugin()\n{group}plugin.include(group)\n"),
        // The declaration fails, and the plugin hides that.
        "try: plugin.on(tool.before_call)(print)\nexcept (TypeError, ValueError): pass\n".into(),
        "try: plugin.command\nexcept AttributeError: pass\n".into(),
        "try: from SDK import CliResult\nexcept ImportError: pass\n".into(),
    ] {
        for plugin in [
            format!("{SETUP}{ACT}{refusal}"),
            format!("{refusal}{SETUP}{ACT}"),
            format!("{refusal}{SETUP}"),
        ] {
            let (replies, marks) = run(&plugin, &[list(), act()]);
            for reply in replies {
                assert_eq!(reply["error"]["code"], GUARD_OFF, "{plugin}: {reply}");
            }
            assert_eq!(marks, "", "{plugin}");
        }
    }
}

/// `setup` ran, so its cleanup runs. No code of a tool runs, and no tool is served.
#[test]
fn a_guard_or_a_missed_part_in_setup_turns_the_plugin_off_after_its_cleanup() {
    let settings = format!("RuntimeError: {SETTINGS}");
    let command = "RuntimeError: SDK part plugin.Plugin.command is not offered by Mercury";
    for (step, reason) in [
        (
            "plugin.on(tool.before_call)(lambda ctx, event: None)",
            GUARD_REASON,
        ),
        // A task can miss a part, but it cannot hide a guard.
        (
            "seen = threading.Event()
    async def late():
        plugin.on(tool.before_call)(lambda ctx, event: None)
        seen.set()
    ctx.spawn(late())
    seen.wait(5)",
            GUARD_REASON,
        ),
        ("ctx.services.settings.get('x')", &settings),
        ("hasattr(ctx.services.settings, 'get')", &settings),
        (
            "\n    try: plugin.command\n    except AttributeError: pass",
            command,
        ),
    ] {
        let setup = format!(
            "
@plugin.setup
def ready(ctx):
    mark('setup')
    ctx.on_cleanup(lambda: mark('cleanup'))
    {step}
"
        );
        let marks = refused(&format!("{setup}{ACT}"), reason);
        assert_eq!(marks, "setup cleanup ", "{step}");
    }
}

/// The start has ended before the tool runs, so this guard comes too late. The next call runs, and no one asks the guard.
#[test]
fn a_guard_that_a_task_or_a_thread_declares_after_the_start_has_no_effect() {
    for start in [
        "async def wait(): await asyncio.to_thread(late)
    ctx.spawn(wait())",
        "async def wait():
        while not again.is_set(): await asyncio.sleep(0.01)
        late()
    ctx.spawn(wait())",
        "threading.Thread(target=late, daemon=True).start()",
    ] {
        let plugin = format!(
            "
again, done = threading.Event(), threading.Event()
def late():
    again.wait(20)
    plugin.on(tool.before_call)(lambda ctx, event: mark('guard'))
    mark('declared')
    done.set()
@plugin.setup
def ready(ctx):
    {start}
@plugin.tool
def act(value: int) -> bool:
    'Let the guard come.'
    again.set()
    return done.wait(20)
"
        );
        let (replies, marks) = run(&plugin, &[list(), act(), list(), act(), describe()]);
        for (tools, called) in [(0, 1), (2, 3)] {
            assert_eq!(names(&replies[tools]), ["act"], "{start}");
            assert_eq!(text(&replies[called]), "true", "{start}");
        }
        assert_eq!(replies[4]["result"]["unsupported"], json!([]), "{start}");
        assert_eq!(marks, "declared ", "{start}");
    }
}

#[test]
fn setup_runs_one_time_before_the_tools_are_read() {
    let memory = |chat| host_request("memory.open", json!({"session_id": chat}));
    let requests = [
        list(),
        describe(),
        memory("first"),
        memory("second"),
        act(),
        unload(),
    ];
    let (replies, marks) = run(&format!("{SETUP}{ACT}"), &requests);
    assert_eq!(names(&replies[0]), ["act"]);
    let described = &replies[1]["result"];
    let tool = json!([{"kind": "tool", "key": "act"}]);
    assert_eq!(described["contributions"], tool);
    assert_eq!(described["unsupported"], json!([]));
    assert_eq!(replies[2]["result"]["available"], false);
    assert_eq!(text(&replies[4]), "4");
    assert!(replies[5]["error"].is_null(), "{}", replies[5]);
    assert_eq!(marks, "setup schema tool cleanup ");
}

/// The host reads the declarations after `setup`.
#[test]
fn setup_can_declare_a_tool_and_a_command() {
    let body = format!("{COMMAND}{ACT}").replace('\n', "\n    ");
    let setup = format!(
        "
@plugin.setup
def ready(ctx: SetupContext):
    mark('setup-' + ctx.plugin_id)
    ctx.on_cleanup(lambda: mark('cleanup'))
{body}
"
    );
    let (replies, marks) = run(&setup, &[list(), describe(), act()]);
    assert_eq!(names(&replies[0]), ["act"]);
    let unsupported = &replies[1]["result"]["unsupported"];
    assert_eq!(*unsupported, json!(["sdk:cli_command"]));
    assert_eq!(text(&replies[2]), "4");
    assert_eq!(marks, "setup-fixture schema tool cleanup ");
}

/// The returned function, then the others from last to first, then the tasks. An error does not stop the next one.
#[test]
fn cleanup_runs_from_last_to_first_and_then_ends_the_tasks() {
    let setup = "
started = threading.Event()
@plugin.setup
def ready(ctx):
    async def beat():
        mark('beat')
        started.set()
        try: await asyncio.sleep(60)
        finally: mark('beat-ended')
    ctx.spawn(beat(), 'beat')
    started.wait(5)
    def bad():
        mark('returned')
        raise ValueError('x')
    ctx.on_cleanup(lambda: mark('first'))
    ctx.on_cleanup(lambda: mark('second'))
    return bad
";
    for requests in [&[list(), unload()][..], &[list()]] {
        let (replies, marks) = run(&format!("{setup}{ACT}"), requests);
        assert_eq!(names(&replies[0]), ["act"]);
        assert_eq!(marks, "beat schema returned second first beat-ended ");
    }
}

#[test]
fn a_setup_that_fails_is_cleaned_up_one_time() {
    for (step, kind) in [
        (
            "raise ValueError('secret text of the plugin')",
            "ValueError",
        ),
        ("return 5", "TypeError"),
        ("ctx.on_cleanup(5)", "TypeError"),
        ("ctx.spawn(5)", "TypeError"),
    ] {
        let setup = format!(
            "
@plugin.setup
def ready(ctx):
    mark('setup')
    ctx.on_cleanup(lambda: mark('cleanup'))
    {step}
"
        );
        let reason = format!("RuntimeError: Plugin activation failed: {kind}");
        let marks = refused(&format!("{setup}{ACT}"), &reason);
        assert_eq!(marks, "setup cleanup ", "{step}");
        let (_, marks) = run(&setup, &[list(), unload()]);
        assert_eq!(marks, "setup cleanup ", "{step}");
    }
}

/// A plugin with a memory factory and no tool waits for the item that runs its memory.
#[test]
fn a_plugin_without_a_tool_runs_its_setup_unless_it_has_a_memory() {
    let ran = "setup cleanup ";
    for (parts, listed, expected) in [
        ("", json!([]), ran),
        (COMMAND, json!(["sdk:cli_command"]), ran),
        (MEMORY, json!(["sdk:memory"]), ""),
        (
            &format!("{MEMORY}{COMMAND}"),
            json!(["sdk:cli_command", "sdk:memory"]),
            "",
        ),
    ] {
        let (replies, marks) = run(&format!("{SETUP}{parts}"), &[list(), describe()]);
        assert_eq!(names(&replies[0]), [""; 0], "{parts}");
        let described = &replies[1]["result"];
        assert_eq!(described["unsupported"], listed, "{parts}");
        assert_eq!(described["contributions"], json!([]), "{parts}");
        assert_eq!(marks, expected, "{parts}");
    }
}

#[test]
fn a_memory_beside_a_tool_does_not_stop_setup() {
    let requests = [list(), describe(), act()];
    let (replies, marks) = run(&format!("{SETUP}{ACT}{MEMORY}"), &requests);
    assert_eq!(names(&replies[0]), ["act"]);
    let unsupported = &replies[1]["result"]["unsupported"];
    assert_eq!(*unsupported, json!(["sdk:memory"]));
    assert_eq!(text(&replies[2]), "4");
    assert_eq!(marks, "setup schema tool cleanup ");
}

/// `setup` keeps a service, and the tool uses it. Only that use fails, and the plugin stays on.
#[test]
fn a_service_that_is_not_ready_fails_the_tool_that_uses_it() {
    let plugin = "
kept = []
@plugin.setup
def ready(ctx):
    kept.extend([ctx.services, ctx.services.settings])
@plugin.tool
def act(ctx: ToolCall, value: int) -> bool:
    'Use a service.'
    mark(str(ctx.services is kept[0] and ctx.services.settings is kept[1]))
    return USE.get('x', 'default')
";
    for used in ["ctx.services.settings", "kept[1]"] {
        let requests = [act(), act(), list()];
        let (replies, marks) = run(&plugin.replace("USE", used), &requests);
        for reply in &replies[..2] {
            assert_eq!(text(reply), format!(r#"{{"error": "{SETTINGS}"}}"#));
            assert_eq!(reply["result"]["isError"], true);
        }
        assert_eq!(names(&replies[2]), ["act"], "{used}");
        assert_eq!(marks, "True True ");
    }
}

/// As upstream: a call that the plugin makes itself has no services.
#[test]
fn a_call_without_services_says_so() {
    let seen = worker(
        "
from SDK import ToolCall
from SDK.services import Services
services = Services._stand_ins()
try:
    ToolCall('chat').services
except RuntimeError as error:
    answer([str(error), ToolCall('chat', _services=services).services is services])
",
        &[],
    );
    let message = "No profile services bound to this invocation";
    assert_eq!(seen, json!([message, true]));
}

#[test]
fn an_availability_check_that_uses_a_service_hides_the_tool_and_lists_the_service() {
    let plugin = "
@plugin.tool(available=lambda services: services.settings.get('on', True) is True)
def act(value: int) -> int:
    'Act.'
    return value
";
    let (replies, _) = run(plugin, &[list(), describe(), act()]);
    assert_eq!(names(&replies[0]), [""; 0]);
    let unsupported = &replies[1]["result"]["unsupported"];
    assert_eq!(*unsupported, json!(["sdk:services.Services.settings"]));
    assert!(replies[2]["error"].is_object(), "{}", replies[2]);
}

/// A task misses a part while `setup` waits for it, and again when a tool runs. Each time only the task gets the error.
#[test]
fn a_part_that_a_task_misses_fails_only_that_task() {
    for step in [
        "ctx.services.settings.get('x')",
        "from SDK import CliResult",
        "await asyncio.to_thread(getattr, SDK, 'BackendInfo')",
        "await asyncio.create_task(child(ctx))",
    ] {
        let plugin = format!(
            "
first, again, done = threading.Event(), threading.Event(), threading.Event()
async def child(ctx): ctx.services.settings.get('x')
@plugin.setup
def ready(ctx):
    async def ask():
        for name in ('one', 'two'):
            try: {step}
            except (AttributeError, ImportError): mark('missed-' + name)
            first.set()
            while not again.is_set(): await asyncio.sleep(0.01)
        done.set()
        {step}
    ctx.spawn(ask())
    first.wait(5)
@plugin.tool
def act(value: int) -> bool:
    'Let the task ask again.'
    again.set()
    return done.wait(5)
"
        );
        let requests = [list(), act(), list(), describe()];
        let (replies, marks) = run(&plugin, &requests);
        assert_eq!(names(&replies[0]), ["act"], "{step}");
        assert_eq!(text(&replies[1]), "true", "{step}");
        assert_eq!(names(&replies[2]), ["act"], "{step}");
        assert_eq!(replies[3]["result"]["unsupported"], json!([]), "{step}");
        assert_eq!(marks, "missed-one missed-two ", "{step}");
    }
}

/// The tasks share one event loop. One that fails leaves the others and the plugin on. A tool can start one later.
#[test]
fn tasks_run_beside_the_tools_on_one_event_loop() {
    let plugin = "
kept, loops, done = [], [], threading.Semaphore(0)
async def work(fails):
    loops.append(asyncio.get_running_loop())
    done.release()
    if fails: raise ValueError('x')
@plugin.setup
def ready(ctx):
    kept.append(ctx)
    ctx.spawn(work(True), 'fails')
    ctx.spawn(work(False))
@plugin.tool
def act(value: int) -> list:
    'Start one more.'
    kept[0].spawn(work(False), name='later')
    return [all([done.acquire(timeout=5) for _ in range(3)]), len(set(map(id, loops)))]
";
    let (replies, _) = run(plugin, &[act(), list()]);
    assert_eq!(text(&replies[0]), "[true, 1]");
    assert_eq!(names(&replies[1]), ["act"]);
}

/// The end waits for what a cancelled task still does, also for a task that the first one started.
#[test]
fn the_unload_waits_for_the_end_of_a_cancelled_task() {
    let setup = "
started = threading.Event()
async def slow(name):
    if name == 'outer': inner = asyncio.create_task(slow('inner'))
    else: started.set()
    try: await asyncio.sleep(60)
    except asyncio.CancelledError:
        await asyncio.sleep(0.3)
        mark(name)
        raise
@plugin.setup
def ready(ctx):
    ctx.spawn(slow('outer'))
    started.wait(5)
";
    let (_, marks) = run(setup, &[unload()]);
    let mut ended: Vec<&str> = marks.split_whitespace().collect();
    ended.sort_unstable();
    assert_eq!(ended, ["inner", "outer"]);
}

/// After a start that fails, the process goes on without the plugin. So no task can start after the end.
#[test]
fn no_task_starts_after_the_end() {
    let setup = "
started = threading.Event()
async def late(): mark('late')
@plugin.setup
def ready(ctx):
    async def beat():
        started.set()
        try: await asyncio.sleep(60)
        finally:
            try: ctx.spawn(late())
            except RuntimeError: mark('refused')
    ctx.spawn(beat())
    started.wait(5)
    raise ValueError('x')
";
    let reason = "RuntimeError: Plugin activation failed: ValueError";
    assert_eq!(refused(setup, reason), "refused ");
}

/// A task holds the event loop until the end has begun. The coroutines that wait behind it must not start then.
#[test]
fn a_task_that_waits_for_the_event_loop_does_not_start_after_the_end() {
    let setup = "
started = threading.Event()
async def late(): mark('late')
@plugin.setup
def ready(ctx):
    async def hold():
        ctx.spawn(late())
        started.set()
        for _ in range(1000):
            time.sleep(0.01)
            try: ctx.spawn(late())
            except RuntimeError: return mark('ended')
    ctx.spawn(hold())
    started.wait(20)
";
    let (_, marks) = run(setup, &[unload()]);
    assert_eq!(marks, "ended ");
}

/// The engine waits three seconds for all of the unload. The time counts from the cleanup, not from the start.
#[test]
fn the_unload_waits_two_seconds_at_most_for_a_task_that_does_not_stop() {
    let ignores = "while True:
            try: await asyncio.sleep(20)
            except asyncio.CancelledError: pass";
    for step in ["time.sleep(20)", ignores] {
        let setup = format!(
            "
started = threading.Event()
@plugin.setup
def ready(ctx):
    async def stuck():
        started.set()
        {step}
    ctx.on_cleanup(lambda: mark(str(time.time())))
    ctx.spawn(stuck())
    started.wait(5)
"
        );
        let (replies, marks) = run(&setup, &[unload()]);
        let end = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
        assert!(replies[0]["error"].is_null(), "{step}: {}", replies[0]);
        // One number: the cleanup ran one time.
        let time = end.as_secs_f64() - marks.trim_end().parse::<f64>().unwrap();
        assert!((1.9..8.0).contains(&time), "{step}: {time}");
    }
}
