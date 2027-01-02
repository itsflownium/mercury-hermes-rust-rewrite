//! The host supplies the plugin SDK package to a plugin and to its worker processes.
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

#[path = "sdk/declare.rs"]
mod declare;
#[path = "sdk/load.rs"]
mod load;
#[path = "sdk/run.rs"]
mod run;
#[path = "sdk/setup.rs"]
mod setup;

/// The package that a plugin imports. The Python fixtures name it `SDK`.
const SDK: &str = "hermes_sdk";
const PROFILE: &str = "HERMES_HOME";
const HOOK: &str = "hermes/hook";
/// The upstream commit of `surface.json` and of `tools.py`.
const PIN: &str = "ce0bcaefec7fa86ccf41bdda627aa5f2328a6493";

/// The parts that the host offers under their own module. Each other public name of the pinned SDK is refused.
const OFFERED: &str = "API_VERSION actions.RequestApproval actions.ToolBlock commands.CliArgument commands.CliContext hooks.Hook hooks.tool \
    ids.ApiRequestId ids.ConversationId ids.SessionId ids.TaskId ids.ToolCallId ids.TurnId \
    invocation.HookContext invocation.ToolCall plugin.Plugin plugin.Subscription \
    projection.Arguments projection.Event projection.Json services.Services services.SetupContext \
    snapshots.Call snapshots.ToolProposed snapshots.TracedCall \
    tools.ArgumentError tools.Tool tools.ToolError tools.ToolParams tools.availability_check \
    tools.declaration tools.declare_tool tools.parameters";

/// One tool, one guard and one setup function, with the imports of a real plugin.
const PLUGIN: &str = r#"
from __future__ import annotations

from typing import Annotated, Literal
from pydantic import Field
from SDK import Plugin, ToolCall, ToolError, ToolParams
from SDK.actions import ToolBlock
from SDK.hooks import tool
from SDK.invocation import HookContext
from SDK.snapshots import ToolProposed

plugin = Plugin()

class Inputs(ToolParams):
    value: Annotated[int, Field(description="An integer to double")]
    mode: Literal["double", "error"] = "double"

@plugin.setup
def ready(ctx):
    return lambda: None

@plugin.tool
def double(ctx: ToolCall, inputs: Inputs):
    """Double a number."""
    if inputs.mode == "error" or ctx.interrupted:
        return ToolError("not doubled")
    return {"answer": inputs.value * 2}

@plugin.on(tool.before_call)
def guard(ctx: HookContext, event: ToolProposed):
    if event.args.get("value", 0) < 0:
        return ToolBlock("negative values blocked")
"#;

fn host() -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_mercury-python-host"));
    command.env_remove(PROFILE).stdin(Stdio::null());
    command
}

fn repository(path: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join(path)
}

/// Run code as a worker of the plugin host does. The code calls `answer` with what the test reads.
fn worker(code: &str, arguments: &[&Path]) -> Value {
    let dir = tempfile::tempdir().unwrap();
    let answer = dir.path().join("answer.json");
    let start = "import json, sys\ndef answer(value):\n    open(sys.argv[1], 'w').write(json.dumps(value))\n";
    let output = host()
        .arg("-c")
        .arg(format!("{start}{}", code.replace("SDK", SDK)))
        .arg(&answer)
        .args(arguments)
        .output()
        .unwrap();
    let errors = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{errors}");
    serde_json::from_str(&std::fs::read_to_string(&answer).unwrap()).unwrap()
}

/// Write files into a folder. `SDK` in a path or a text is the package name.
fn write(folder: &Path, files: &[(&str, &str)]) {
    for (name, text) in files {
        let file = folder.join(name.replace("SDK", SDK));
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, text.replace("SDK", SDK)).unwrap();
    }
}

/// Load a plugin with a packages folder, and return its reply to `tools/list`.
fn serve(plugin: &str, packages: &[(&str, &str)], profile: bool) -> Value {
    talk(
        plugin,
        packages,
        profile,
        &[request(1, "tools/list", json!({}))],
    )
    .remove(0)
}

/// The code of a host whose plugin has a check of tool calls that cannot run, or can have one that the host never saw.
const GUARD_OFF: i64 = -32011;

/// Load a plugin with a packages folder, and return its reply to each request.
fn talk(plugin: &str, packages: &[(&str, &str)], profile: bool, requests: &[Value]) -> Vec<Value> {
    let dir = tempfile::tempdir().unwrap();
    let root = std::path::absolute(dir.path()).unwrap();
    std::fs::create_dir_all(root.join("profile")).unwrap();
    std::fs::create_dir_all(root.join("packages")).unwrap();
    write(&root.join("fixture"), &[("__init__.py", plugin)]);
    write(&root.join("packages"), packages);
    let mut command = host();
    if profile {
        command.env(PROFILE, root.join("profile"));
    }
    let mut child = command
        .arg("serve")
        .arg(root.join("fixture"))
        .arg(root.join("packages"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut answers = BufReader::new(child.stdout.take().unwrap()).lines();
    let replies = requests
        .iter()
        .map(|request| {
            writeln!(stdin, "{request}").unwrap();
            serde_json::from_str(&answers.next().unwrap().unwrap()).unwrap()
        })
        .collect();
    drop(stdin);
    child.wait().unwrap();
    replies
}

fn request(id: u32, method: &str, params: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params})
}

/// The reason that the client gets when a plugin did not load.
fn reason(plugin: &str) -> String {
    let reply = serve(plugin, &[], false);
    let message = reply["error"]["message"]
        .as_str()
        .unwrap_or_else(|| panic!("{reply}"));
    message.strip_prefix("RuntimeError: ").unwrap().into()
}

/// What the function `seen` of a plugin with [`REPORT`] returns, when the plugin's tool runs.
fn report(plugin: &str, packages: &[(&str, &str)], profile: bool) -> Value {
    let call = request(1, "tools/call", json!({"name": "report", "arguments": {}}));
    let reply = talk(&format!("{plugin}{REPORT}"), packages, profile, &[call]).remove(0);
    let text = reply["result"]["content"][0]["text"]
        .as_str()
        .unwrap_or_else(|| panic!("{reply}"));
    serde_json::from_str(text).unwrap_or_else(|_| panic!("{plugin}: {text}"))
}

const REPORT: &str = "
def register(ctx):
    ctx.register_tool('report', 'test', {}, lambda args, **_: seen())
";

/// What `plugin-sdk-surface.py` finds when it compares the host's SDK with the record of the pinned one.
fn comparison() -> Value {
    let script = repository("scripts/plugin-sdk-surface.py");
    let surface = repository("crates/python-host/src/sdk/surface.json");
    worker(
        "
import runpy
result, script, surface = sys.argv[1:]
sys.argv = [script, 'compare', 'SDK', surface, result]
runpy.run_path(script, run_name='__main__')
",
        &[&script, &surface],
    )
}

fn texts(value: &Value) -> Vec<&str> {
    value
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item.as_str().unwrap())
        .collect()
}

fn recorded() -> Value {
    let record =
        std::fs::read_to_string(repository("crates/python-host/src/sdk/surface.json")).unwrap();
    serde_json::from_str::<Value>(&record).unwrap()["modules"].take()
}

#[test]
fn the_offered_parts_match_the_pinned_surface() {
    let record = std::fs::read_to_string(repository("crates/python-host/src/sdk/surface.json"));
    let record: Value = serde_json::from_str(&record.unwrap()).unwrap();
    assert_eq!(record["commit"], PIN);
    let found = comparison();
    assert_eq!(texts(&found["faults"]), [""; 0]);
    let record = recorded();
    let own = |part: &&str| {
        let (module, name) = part.rsplit_once('.').unwrap_or(("", part));
        !record[module][name]
            .as_str()
            .is_some_and(|text| text.starts_with('='))
    };
    let mut offered: Vec<&str> = texts(&found["offered"]).into_iter().filter(own).collect();
    offered.sort_unstable();
    let mut expected: Vec<&str> = OFFERED.split_whitespace().collect();
    expected.sort_unstable();
    assert_eq!(offered, expected);
}

#[test]
fn every_other_part_is_refused_by_name() {
    let found = comparison();
    let refused = texts(&found["refused"]);
    let offered = texts(&found["offered"]);
    let mut late = 0;
    for (module, names) in recorded().as_object().unwrap() {
        for (name, entry) in names.as_object().unwrap() {
            let part = format!("{module}.{name}");
            let part = part.trim_start_matches('.');
            assert!(refused.contains(&part) != offered.contains(&part), "{part}");
            if let Some(origin) = entry.as_str().and_then(|text| text.strip_prefix('=')) {
                assert_eq!(
                    offered.contains(&part),
                    offered.contains(&origin),
                    "{part} comes from {origin}"
                );
            }
            if entry
                .as_str()
                .is_some_and(|text| text.starts_with("late agent."))
            {
                assert!(
                    refused.contains(&part),
                    "{part} needs a module that Mercury does not have"
                );
                late += 1;
            }
        }
    }
    assert_eq!(
        late, 62,
        "the names that upstream takes from its agent when a plugin asks"
    );
    for member in [
        "plugin.Plugin.command",
        "hooks.tool.finished",
        "invocation.HookContext.services",
        "invocation.ToolCall.session",
        "services.Services.data_dir",
    ] {
        assert!(refused.contains(&member), "{member}");
    }
}

#[test]
fn a_refused_part_names_itself_to_the_client() {
    for (code, part) in [
        ("import SDK.commands.CliResult", "commands.CliResult"),
        ("import SDK\nSDK.BackendInfo", "BackendInfo"),
        (
            "from SDK.providers import ImageGenProvider",
            "providers.ImageGenProvider",
        ),
        (
            "from SDK import providers\nproviders.MemoryProvider",
            "providers.MemoryProvider",
        ),
        (
            "import SDK.commands\nSDK.commands.CliResult",
            "commands.CliResult",
        ),
        (
            "import SDK\nSDK.commands.CliResult",
            "commands.CliResult",
        ),
        ("from SDK import CliResult", "CliResult"),
        (
            "from SDK import Plugin\nPlugin().command('x')",
            "plugin.Plugin.command",
        ),
        (
            "from SDK.hooks import tool\ntool.finished",
            "hooks.tool.finished",
        ),
        (
            "from SDK.snapshots import ToolProposed\nToolProposed(tool_name='x', args={})",
            "projection.Event",
        ),
        (
            "from SDK import ToolCall\nToolCall('chat').session",
            "invocation.ToolCall.session",
        ),
    ] {
        let found = reason(&format!("{code}\ndef register(ctx): pass\n"));
        assert_eq!(
            found,
            format!("SDK part {part} is not offered by Mercury"),
            "{code}"
        );
    }
}

#[test]
fn a_plugin_can_test_for_a_part() {
    let seen = worker(
        "
from SDK import Plugin
from SDK.hooks import tool
try:
    from SDK import CliResult
except ImportError as error:
    fallback = type(error).__name__
import SDK
from SDK import commands
answer([fallback, hasattr(Plugin(), 'command'), hasattr(tool, 'finished'), hasattr(tool, 'before_call'),
        hasattr(SDK, 'BackendInfo'), getattr(SDK, 'BackendInfo', None), getattr(commands, 'CliResult', 7), SDK.API_VERSION])
",
        &[],
    );
    assert_eq!(
        seen,
        json!([
            "RefusedName",
            false,
            false,
            true,
            false,
            null,
            7,
            "0.1.0-beta"
        ])
    );
}

#[test]
fn a_name_that_the_pinned_sdk_lacks_is_an_ordinary_error() {
    let seen = worker(
        "
import importlib
import SDK.tools
errors = []
for attempt in (lambda: SDK.nothing, lambda: SDK.tools.nothing, lambda: importlib.import_module('SDK.nothing'),
                lambda: importlib.import_module('SDKnothing'), lambda: importlib.import_module('SDK.tools.nothing')):
    try:
        attempt()
    except Exception as error:
        errors.append([type(error).__name__, str(error)])
answer(errors)
",
        &[],
    );
    let expected = json!([
        [
            "AttributeError",
            format!("module '{SDK}' has no attribute 'nothing'")
        ],
        [
            "AttributeError",
            format!("module '{SDK}.tools' has no attribute 'nothing'")
        ],
        [
            "ModuleNotFoundError",
            format!("No module named '{SDK}.nothing'")
        ],
        [
            "ModuleNotFoundError",
            format!("No module named '{SDK}nothing'")
        ],
        [
            "ModuleNotFoundError",
            format!("No module named '{SDK}.tools.nothing'")
        ],
    ]);
    assert_eq!(seen, expected);
}

#[test]
fn a_module_that_cannot_be_built_is_an_error_and_not_half_a_module() {
    let seen = worker(
        "
import pydantic, typing
typing.TypeVar = None
try:
    import SDK.hooks
except TypeError as error:
    answer([str(error), 'SDK.hooks' in sys.modules, 'SDK' in sys.modules])
",
        &[],
    );
    assert_eq!(
        seen,
        json!(["'NoneType' object is not callable", false, false])
    );
}

/// `import *` leaves out a missing name without a word, and a check of tool calls can hide the `NameError` that
/// follows. So it asks for each recorded name. `tools` is offered in full, and gives what the upstream file gives.
#[test]
fn a_star_import_asks_for_each_part() {
    let seen = worker(
        "
import importlib, json
modules = json.load(open(sys.argv[2]))['modules']
passed, wrong = {}, []
for short, recorded in modules.items():
    module, names = f'SDK.{short}'.rstrip('.'), {}
    try:
        exec(f'from {module} import *', names)
        passed[short] = names
    except ImportError as error:
        owner, _, name = str(error).split()[2].rpartition('.')
        if owner != short or name not in recorded:
            wrong.append([short, str(error)])
        if sorted(importlib.import_module(module).__all__) != sorted(recorded):
            wrong.append([short, 'another list'])
[(only, names)] = passed.items()
answer([only, [name for name in [*modules[only], 'Any', 'BaseModel', 'json'] if name not in names], wrong])
",
        &[&repository("crates/python-host/src/sdk/surface.json")],
    );
    assert_eq!(seen, json!(["tools", [], []]));
}

#[test]
fn the_first_plugin_imports_unchanged() {
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), &[("first/__init__.py", PLUGIN)]);
    let seen = worker(
        "
sys.path.insert(0, sys.argv[2])
import first
from SDK import ToolCall
[tool] = first.plugin.tools
[guard] = first.plugin.subscriptions
def call(arguments, chat):
    result = tool.run(chat, tool.parse(arguments))
    return result if isinstance(result, dict) else result.message
answer({
    'tool': [tool.name, tool.description, tool.function is first.double, tool.context, tool.available, tool.toolset],
    'schema': tool.schema['parameters']['required'],
    'calls': [call({'value': 3}, ToolCall('chat')), call({'value': 3}, ToolCall('chat', _interrupted=lambda: True))],
    'guard': [guard.hook.name, guard.hook.phase, guard.callback is first.guard, guard.hold_stream],
    'setup': first.plugin.initializer is first.ready,
})
",
        &[dir.path()],
    );
    let expected = json!({
        "tool": ["double", "Double a number.", true, true, null, null],
        "schema": ["value"],
        "calls": [{"answer": 6}, "not doubled"],
        "guard": ["pre_tool_call", "decide", true, false],
        "setup": true,
    });
    assert_eq!(seen, expected);
}

#[test]
fn a_plugin_that_only_declares_an_sdk_plugin_says_what_is_missing() {
    let expected = "This plugin checks tool calls with the plugin SDK, and Mercury does not run such a check yet.";
    assert_eq!(reason(PLUGIN), expected);
    // Another module without `register`, also one with a `plugin` of its own, keeps the earlier message.
    for other in [
        "value = 1",
        "plugin = 1",
        "plugin = 1\nimport SDK",
        "from SDK import Plugin\nplugin = Plugin()\nplugin.nothing",
        "import sys\nfrom SDK import Plugin\nplugin = Plugin()\nsys.modules[__name__].nothing",
    ] {
        assert_eq!(
            reason(other),
            "Plugin activation failed: AttributeError",
            "{other}"
        );
    }
}

#[test]
fn a_plugin_cannot_send_its_own_text_as_a_refusal() {
    let raise = "
from SDK import Plugin
try:
    from SDK import CliResult
except ImportError as error:
    Name = type(error)
try:
    Plugin().command
except AttributeError as error:
    Member = type(error)
";
    for forged in [
        "raise Name('secret')",
        "raise Member('secret')",
        "error = Name('secret')\nerror.part = 'secret'\nraise error",
        "class Other(Name): part = 'secret'\nraise Other('secret')",
    ] {
        let found = reason(&format!("{raise}\n{forged}\n"));
        let host_owned = [
            "Plugin activation failed",
            "SDK part plugin.Plugin.command is not offered by Mercury",
        ];
        assert!(host_owned.contains(&found.as_str()), "{forged}: {found}");
    }
    // Without a miss there is no sentence, also for a plugin that takes the class from the host.
    let class = "from mercury_plugin_sdk import RefusedName\nraise RefusedName('secret')";
    assert_eq!(reason(class), "Plugin activation failed");
}

/// Mercury cannot know if a plugin's check of tool calls is complete without a part that it did not get. So a plugin
/// that asks for such a part while it loads does not load, also when it hides the error or only tests for the part.
#[test]
fn a_plugin_that_misses_a_part_while_it_loads_does_not_load() {
    let copy = [(
        "SDK/__init__.py",
        "class Plugin: command = 1\ndef helper(): return True\n",
    )];
    let unnamed = "This plugin asked for a part of the plugin SDK that Mercury does not offer";
    for (attempt, reason) in [
        (
            "from SDK import CliResult",
            "SDK part CliResult is not offered by Mercury",
        ),
        (
            "import SDK; hasattr(SDK, 'BackendInfo')",
            "SDK part BackendInfo is not offered by Mercury",
        ),
        (
            "from SDK import Plugin; Plugin.command",
            "SDK part plugin.Plugin.command is not offered by Mercury",
        ),
        (
            "from SDK.snapshots import ToolProposed; ToolProposed(tool_name='x', args={})",
            "SDK part projection.Event is not offered by Mercury",
        ),
        (
            "exec('from SDK.invocation import *', {})",
            "SDK part invocation.Choice is not offered by Mercury",
        ),
        ("from SDK import helper", unnamed),
        ("import SDK; SDK.helper", unnamed),
        ("import SDK.extra", unnamed),
        (
            "import importlib.util; importlib.util.find_spec('SDK.extra')",
            unnamed,
        ),
    ] {
        for packages in [&[][..], &copy[..]] {
            let plugin = format!(
                "
def register(ctx):
    try: {attempt}
    except (ImportError, AttributeError): pass
    ctx.register_tool('kit', 'test', {{}}, lambda args, **_: '')
"
            );
            let reply = serve(&plugin, packages, true);
            assert_eq!(
                reply["error"]["message"],
                format!("RuntimeError: {reason}"),
                "{attempt}"
            );
            assert_eq!(reply["error"]["code"], GUARD_OFF, "{attempt}");
        }
    }
}

/// The offered parts, and what other code does with them, are not a request for a missing part.
#[test]
fn a_plugin_that_uses_only_offered_parts_loads_and_keeps_its_guard() {
    let copy = [("SDK/__init__.py", "Plugin = 'copy'\n")];
    let names = OFFERED.split_whitespace().map(|part| {
        let (module, name) = part.rsplit_once('.').unwrap_or(("", part));
        format!(
            "from {} import {name}\n",
            format!("SDK.{module}").trim_end_matches('.')
        )
    });
    let plugin = format!(
        "
import copy, inspect, pickle, typing
from SDK.tools import *
from SDK import actions, tools
{}
class Inputs(ToolParams):
    size: int
kit = Plugin()
@kit.tool(summary='Run it')
def run(ctx: ToolCall, inputs: Inputs): return inputs.size
typing.get_type_hints(ToolCall), inspect.signature(kit.tool), inspect.getdoc(tools)
# The bytes are its own, as when a worker process gets an argument.
block = pickle.loads(pickle.dumps(copy.deepcopy(ToolBlock('no'))))
assert hasattr(actions, 'ToolBlock') and block == ToolBlock('no')
# As `inspect` asks each loaded module.
assert not hasattr(tools, '__file__')
def guard(**_): return {{'action': 'block', 'message': block.message}}
def register(ctx):
    ctx.register_tool('kit', 'test', {{}}, lambda args, **_: kit.tools[0].name)
    ctx.register_hook('pre_tool_call', guard)
",
        names.collect::<String>()
    );
    let requests = [
        request(1, "tools/call", json!({"name": "kit", "arguments": {}})),
        request(2, HOOK, json!({"name": "pre_tool_call"})),
    ];
    for packages in [&[][..], &copy[..]] {
        let replies = talk(&plugin, packages, true, &requests);
        assert_eq!(
            replies[0]["result"]["content"][0]["text"], "run",
            "{}",
            replies[0]
        );
        assert_eq!(
            replies[1]["result"]["results"][0]["message"], "no",
            "{}",
            replies[1]
        );
    }
}

/// A plugin whose check and tool are the given code. `ask` tests for a missing part one time and hides the error.
fn asking(guard: &str, tool: &str) -> String {
    format!(
        "
import asyncio, threading, time
from concurrent.futures import ThreadPoolExecutor
import SDK
pool = ThreadPoolExecutor(1)
pool.submit(int).result()
asked = checking = False
def ask():
    global asked
    if not asked:
        hasattr(SDK, 'default_platforms')
        try: from SDK import CliResult
        except ImportError: asked = True
def thread():
    started = threading.Thread(target=ask)
    started.start()
    started.join()
async def background():
    while not checking: await asyncio.sleep(0.01)
    ask()
def wait_for_the_question():
    global checking
    checking = True
    while not asked: time.sleep(0.01)
{guard}
{tool}
def register(ctx):
    ctx.register_tool('kit', 'test', {{}}, tool)
    ctx.register_hook('pre_tool_call', guard)
    ctx.register_hook('post_tool_call', lambda **_: ask() if ASKS_AFTER else None)
ASKS_AFTER = 'ask after' in {tool:?}
"
    )
}

/// Why the host refuses each request of a plugin whose check asked for a missing part.
const OFF: &str = "RuntimeError: The plugin \"fixture\" is off, because its check of tool calls asked for a part that it \
    did not get. SDK part CliResult is not offered by Mercury. To start the plugin again, disable and enable it on the \
    Plugins page, or restart Mercury.";

/// The check can remember the answer. So from the first miss in a check on, the plugin is off: the host refuses each
/// request, also a call of the plugin's own tools. The code tells the engine, and the text names the plugin.
#[test]
fn a_plugin_is_off_from_the_first_part_that_its_check_misses() {
    let check = request(1, HOOK, json!({"name": "pre_tool_call"}));
    let requests = [
        check.clone(),
        check,
        request(2, "tools/call", json!({"name": "kit", "arguments": {}})),
        request(3, "tools/list", json!({})),
        request(4, &HOOK.replace("hook", "describe"), json!({})),
        request(5, HOOK, json!({"name": "post_tool_call"})),
        request(
            6,
            &HOOK.replace("hook", "memory.call"),
            json!({"method": "handle_tool_call"}),
        ),
    ];
    for guard in [
        "def guard(**_): ask()",
        "def guard(**_): from SDK import CliResult",
        "def guard(**_): thread()",
        "def guard(**_): pool.submit(ask).result()",
        "async def guard(**_): ask()",
        "async def guard(**_): await asyncio.create_task(asyncio.to_thread(ask))",
    ] {
        let plugin = asking(guard, "def tool(args): pass");
        for reply in talk(&plugin, &[], true, &requests) {
            assert_eq!(reply["error"]["message"], OFF, "{guard}: {reply}");
            assert_eq!(reply["error"]["code"], GUARD_OFF, "{guard}: {reply}");
        }
    }
}

/// An answer "block" counts for its call, also when the check missed a part, or when another check of the plugin fails
/// at that part. The plugin is off after it. Any other answer does not count.
#[test]
fn a_block_counts_also_when_the_check_missed_a_part() {
    let check = request(1, HOOK, json!({"name": "pre_tool_call"}));
    let block = "{'action': 'block', 'message': 'no'}";
    let second =
        "def second(**_): from SDK import CliResult\nfirst = register\ndef register(ctx):\n";
    let hook = "ctx.register_hook('pre_tool_call', second)";
    for (guard, rest, blocks) in [
        (format!("def guard(**_):\n    ask()\n    return {block}"), String::new(), true),
        (
            "def guard(**_):\n    ask()\n    return {'decision': 'block', 'reason': 'no'}".into(),
            String::new(),
            true,
        ),
        (
            "from SDK.actions import ToolBlock\ndef guard(**_):\n    ask()\n    return ToolBlock('no')".into(),
            String::new(),
            true,
        ),
        (format!("def guard(**_): return {block}"), format!("{second}    first(ctx); {hook}\n"), true),
        (format!("def guard(**_): return {block}"), format!("{second}    {hook}; first(ctx)\n"), true),
        ("def guard(**_):\n    ask()\n    return {'action': 'approve'}".into(), String::new(), false),
        ("def guard(**_):\n    ask()\n    return 'block'".into(), String::new(), false),
    ] {
        let plugin = format!("{}{rest}", asking(&guard, "def tool(args): pass"));
        let replies = talk(&plugin, &[], true, &[check.clone(), check.clone()]);
        let first = &replies[0]["result"]["results"][0];
        let blocked = first["action"] == "block" || first["decision"] == "block";
        assert_eq!(blocked, blocks, "{guard}\n{rest}: {}", replies[0]);
        assert_eq!(replies[0]["error"].is_null(), blocks, "{guard}: {}", replies[0]);
        if blocks {
            assert!(replies[0]["result"]["guard_off"].as_str().unwrap().contains("CliResult"));
        }
        assert_eq!(replies[1]["error"]["message"], OFF, "{guard}: {}", replies[1]);
    }
}

/// A tool, another hook or a thread can test for a part, also while a check runs. That says nothing about the check.
#[test]
fn a_question_outside_a_check_turns_nothing_off() {
    let check = request(1, HOOK, json!({"name": "pre_tool_call"}));
    let after = request(1, HOOK, json!({"name": "post_tool_call"}));
    let run = request(1, "tools/call", json!({"name": "kit", "arguments": {}}));
    let answer =
        "return {'action': 'block', 'message': 'checked'} if asked else {'message': 'early'}";
    for (guard, tool) in [
        ("def guard(**_):", "def tool(args): ask()"),
        (
            "def guard(**_):",
            "async def tool(args): await asyncio.to_thread(ask)",
        ),
        ("def guard(**_):", "def tool(args): thread()"),
        ("def guard(**_):", "def tool(args): 'ask after'"),
        (
            "def guard(**_):\n    if tasks: wait_for_the_question()",
            "tasks = []\nasync def tool(args): tasks.append(asyncio.create_task(background()))",
        ),
    ] {
        let plugin = asking(&format!("{guard}\n    {answer}"), tool);
        let requests = [&check, &run, &after, &check, &check].map(Value::clone);
        let replies = talk(&plugin, &[], true, &requests);
        assert_eq!(replies[1]["result"]["isError"], false, "{tool}");
        for (index, message) in [(0, "early"), (3, "checked"), (4, "checked")] {
            assert_eq!(
                replies[index]["result"]["results"][0]["message"], message,
                "{tool}: {}",
                replies[index]
            );
        }
    }
}

/// `dir` runs no `__getattr__`, so it must name the refused parts too, as in the upstream modules.
#[test]
fn dir_names_each_recorded_part() {
    let seen = worker(
        "
import importlib, json
modules = json.load(open(sys.argv[2]))['modules']
missing = [f'{short}.{name}' for short, names in modules.items() for name in names
           if name not in dir(importlib.import_module(f'SDK.{short}'.rstrip('.')))]
import SDK
from SDK import commands, hooks
answer([missing, [name for name in modules if name and name not in dir(SDK)], '__name__' in dir(commands), 'nothing' in dir(SDK),
        commands.__dir__() == dir(commands), 'command' in dir(SDK.Plugin), 'finished' in dir(hooks.tool), 'CliResult' in vars(commands)])
",
        &[&repository("crates/python-host/src/sdk/surface.json")],
    );
    assert_eq!(seen, json!([[], [], true, false, true, true, true, false]));
}

/// The engine reads a dictionary. An SDK action would pass as an unknown answer, and the call would run.
#[test]
fn a_hook_that_answers_with_an_sdk_action_blocks_the_call() {
    let unread = json!([{"action": "block", "message": "Mercury does not read an SDK action from this hook yet"}]);
    let check = request(1, HOOK, json!({"name": "pre_tool_call"}));
    for (answer, result) in [
        ("ToolBlock('no')", unread.clone()),
        ("RequestApproval()", unread.clone()),
        ("type('Mine', (ToolBlock,), {})('no')", unread),
        ("{'action': 'block'}", json!([{"action": "block"}])),
        ("7", json!([7])),
        ("None", json!([])),
    ] {
        let plugin = format!(
            "
from SDK.actions import RequestApproval, ToolBlock
def register(ctx):
    ctx.register_hook('pre_tool_call', lambda **_: {answer})
"
        );
        let reply = talk(&plugin, &[], true, std::slice::from_ref(&check)).remove(0);
        assert_eq!(reply["result"]["results"], result, "{answer}");
    }
}

/// The host did not load these plugins, and it saw their check of tool calls. Its error code tells the engine. A plugin
/// that asked for the SDK has the same code: it can have a check that it did not register yet.
#[test]
fn a_failed_load_that_saw_a_guard_says_so() {
    let list = request(1, "tools/list", json!({}));
    let guard = "    ctx.register_hook('pre_tool_call', lambda **_: None)\n";
    let declared = "from SDK import Plugin\nfrom SDK.hooks import tool\nkit = Plugin()\n";
    let not_run = "This plugin checks tool calls with the plugin SDK, and Mercury does not run such a check yet.";
    let missed = "SDK part CliResult is not offered by Mercury";
    let failed = "Plugin activation failed: ValueError";
    for (code, saw, reason) in [
        (
            format!("def register(ctx):\n{guard}    raise ValueError"),
            true,
            failed,
        ),
        (
            format!(
                "def register(ctx):\n    {}    raise ValueError",
                guard.replace("pre_", "post_").trim_start()
            ),
            false,
            failed,
        ),
        (
            format!("def register(ctx):\n    raise ValueError\n{guard}"),
            false,
            failed,
        ),
        (
            format!("def register(ctx):\n{guard}    from SDK import CliResult"),
            true,
            missed,
        ),
        (
            format!(
                "def register(ctx):\n{guard}    try: from SDK import CliResult\n    except ImportError: pass"
            ),
            true,
            missed,
        ),
        (
            format!(
                "{declared}@kit.on(tool.before_call)\ndef check(ctx, event): pass\ndef register(ctx): pass"
            ),
            true,
            not_run,
        ),
        // A declaration that the plugin gets wrong, and hides, is a guard too.
        (
            format!(
                "{declared}try: kit.on(tool.before_call)(print)\nexcept (TypeError, ValueError): pass\ndef register(ctx): pass"
            ),
            true,
            not_run,
        ),
        // An import that failed leaves nothing in `sys.modules`, and a look for the package puts nothing there.
        (
            "import sys\nsys.modules['pydantic'] = None\ntry: import SDK\nexcept ImportError: raise ValueError".into(),
            true,
            failed,
        ),
        (
            "import importlib.util\nif importlib.util.find_spec('SDK'): raise ValueError".into(),
            true,
            failed,
        ),
        (PLUGIN.into(), true, not_run),
    ] {
        let reply = talk(&code, &[], true, std::slice::from_ref(&list)).remove(0);
        assert_eq!(
            reply["error"]["code"],
            if saw { GUARD_OFF } else { -32000 },
            "{code}"
        );
        assert_eq!(
            reply["error"]["message"],
            format!("RuntimeError: {reason}"),
            "{code}"
        );
    }
}

/// An editable install puts a finder behind the others. It supplies no part of the package.
#[test]
fn no_other_finder_supplies_a_part_of_the_package() {
    let finder = "
import importlib.util, os, sys
ROOT = os.path.join(os.path.dirname(__file__), 'copy')
class Editable:
    @classmethod
    def find_spec(cls, name, path=None, target=None):
        file = os.path.join(ROOT, *name.split('.'))
        if name == 'SDK':
            return importlib.util.spec_from_file_location(name, os.path.join(file, '__init__.py'), submodule_search_locations=[file])
        if name.startswith('SDK.'):
            return importlib.util.spec_from_file_location(name, file + '.py')
class Old: pass
sys.meta_path += [Old(), Editable]
";
    let packages = [
        ("vendored/copy/SDK/__init__.py", "Plugin = 'copy'\n"),
        ("vendored/copy/SDK/extra.py", "WHO = 'copy'\n"),
        ("vendored/copy/SDK/tools.py", "WHO = 'copy'\n"),
        ("vendored/editable_finder.py", finder),
        ("vendored/editable.pth", "import editable_finder\n"),
    ];
    let plugin = "
import importlib, os, site, sys
site.addsitedir(os.path.join(sys.path[0], 'vendored'))
def seen():
    import SDK.tools
    found = [SDK.Plugin.__module__, SDK.tools.ToolError.__module__]
    for name in ('SDK.extra', 'SDK.tools.extra'):
        try:
            found.append(importlib.import_module(name).WHO)
        except ModuleNotFoundError as error:
            found.append([str(error), error.name])
    return found
";
    let absent = |name: &str| {
        json!([
            format!("No module named '{SDK}.{name}'"),
            format!("{SDK}.{name}")
        ])
    };
    let expected = json!([
        format!("{SDK}.plugin"),
        format!("{SDK}.tools"),
        absent("extra"),
        absent("tools.extra")
    ]);
    assert_eq!(report(plugin, &packages, true), expected);
}

/// Tools that read the types of the offered classes find them, also a type that Mercury does not offer.
#[test]
fn the_type_hints_of_the_offered_classes_resolve() {
    let seen = worker(
        "
import typing
from SDK import HookContext, ToolCall
from SDK.services import Services
from SDK.snapshots import Call
hints = {kind.__name__: {name: str(hint) for name, hint in typing.get_type_hints(kind).items()} for kind in (ToolCall, HookContext, Call)}
call = typing.get_args(typing.get_type_hints(ToolCall)['_session'])[0]
answer([hints['ToolCall'], sorted(hints['HookContext']), hints['Call']['task_id'], [call.__module__, call.__name__],
        typing.get_args(typing.get_type_hints(HookContext)['_services'])[0] is Services])
",
        &[],
    );
    let expected = json!([
        {
            "_services": format!("{SDK}.services.Services | None"),
            "_session": format!("{SDK}.services.SessionService | None"),
            "session_id": "<class 'str'>",
            "task_id": "str | None",
            "_interrupted": "collections.abc.Callable[[], bool]",
        },
        ["_services", "_session", "plugin_id"],
        format!("{SDK}.ids.TaskId | None"),
        [format!("{SDK}.services"), "SessionService"],
        true
    ]);
    assert_eq!(seen, expected);
}

/// A plugin whose own copy of the SDK is in its packages folder, on its path and in the path of its workers.
#[test]
fn a_copy_in_the_plugin_packages_does_not_win() {
    let copy = [
        ("SDK/__init__.py", "Plugin = 'copy'\nextra = 'copy'\n"),
        ("SDK/tools.py", "ToolError = 'copy'\n"),
        ("SDK/extra.py", ""),
        ("vendored/SDK/__init__.py", "Plugin = 'vendored'\n"),
    ];
    let plugin = "
import importlib, multiprocessing, os, site, sys
packages = sys.path[0]
vendored = os.path.join(packages, 'vendored')
sys.path.insert(0, vendored)
site.addsitedir(vendored)
from SDK import Plugin
from SDK.tools import ToolError

def look():
    import SDK
    from SDK import Plugin, tools
    try:
        extra = importlib.import_module('SDK.extra').__name__
    except ModuleNotFoundError as error:
        extra = type(error).__name__
    return [Plugin.__module__, tools.ToolError.__module__, extra, any(os.path.isdir(os.path.join(folder, 'SDK')) for folder in sys.path)]

def seen():
    with multiprocessing.get_context('spawn').Pool(1) as pool:
        return [look(), pool.apply_async(look).get(60)]
";
    let ours = json!([
        format!("{SDK}.plugin"),
        format!("{SDK}.tools"),
        "ModuleNotFoundError",
        true
    ]);
    assert_eq!(report(plugin, &copy, true), json!([ours, ours]));
}

#[test]
fn a_worker_process_imports_the_sdk() {
    let plugin = "
import multiprocessing, os
from SDK import ToolError
from SDK.actions import ToolBlock

def check(block):
    from SDK.actions import ToolBlock as Here
    from SDK.ids import SessionId
    return Here('from the worker'), isinstance(block, Here), SessionId, os.getpid()

def seen():
    from SDK.ids import SessionId
    found = []
    for method in ('spawn', None):
        with multiprocessing.get_context(method).Pool(1) as pool:
            back, same, session, process = pool.apply_async(check, (ToolBlock('to the worker'),)).get(60)
        found.append([back == ToolBlock('from the worker'), same, session is SessionId, process != os.getpid()])
    return found
";
    for profile in [false, true] {
        assert_eq!(
            report(plugin, &[], profile),
            json!([vec![true; 4], vec![true; 4]])
        );
    }
}

#[test]
fn a_plugin_without_the_sdk_does_not_load_it() {
    let plugin = "
def seen():
    import sys
    return [name for name in sys.modules if name.split('.')[0] in ('SDK', 'pydantic')]
";
    for profile in [false, true] {
        assert_eq!(report(plugin, &[], profile), json!([]));
    }
}

/// A command that lacks an argument gives the usage. A complete one runs: here pip refuses the requirement.
#[test]
fn the_host_checks_its_command_line() {
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().to_str().unwrap();
    for (arguments, usage) in [
        (&["serve"][..], true),
        (&["install", folder], true),
        (&["install", folder, "not a requirement"], false),
    ] {
        let output = host().args(arguments).output().unwrap();
        let errors = String::from_utf8_lossy(&output.stderr);
        assert_eq!(
            errors.starts_with("usage: "),
            usage,
            "{arguments:?}: {errors}"
        );
        assert_eq!(
            output.status.code(),
            Some(if usage { 2 } else { 1 }),
            "{arguments:?}: {errors}"
        );
    }
}

#[test]
fn a_script_gets_no_sdk() {
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), &[("script.py", "import SDK")]);
    let output = host()
        .arg("run")
        .arg(dir.path().join("script.py"))
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    let errors = String::from_utf8_lossy(&output.stderr);
    assert!(
        errors.contains(&format!("ModuleNotFoundError: No module named '{SDK}'")),
        "{errors}"
    );
}

#[test]
fn a_wrong_declaration_gives_the_upstream_error() {
    let cases = [
        (
            "plugin.on('pre_tool_call')",
            "TypeError",
            "Select a hook from a domain, such as model.output",
        ),
        (
            "plugin.on(tool.before_call, hold_stream=True)",
            "ValueError",
            "Only model.output can hold the stream",
        ),
        (
            "plugin.on(tool.before_call)(one)",
            "TypeError",
            "one: expected (ctx: HookContext, event: ToolProposed)",
        ),
        (
            "plugin.on(tool.before_call)(swapped)",
            "TypeError",
            "swapped: expected (ctx: HookContext, event: ToolProposed)",
        ),
        (
            "plugin.on(tool.before_call)(named)",
            "TypeError",
            "named: expected (ctx: HookContext, event: ToolProposed)",
        ),
        (
            "plugin.setup(two)",
            "TypeError",
            "two: setup expects (ctx: SetupContext)",
        ),
        (
            "plugin.setup(typed)",
            "TypeError",
            "typed: setup expects (ctx: SetupContext)",
        ),
        (
            "plugin.setup(keyword)",
            "TypeError",
            "keyword: setup expects one positional context",
        ),
        (
            "plugin.setup(one); plugin.setup(one)",
            "ValueError",
            "Only one setup function is allowed per plugin",
        ),
        (
            "plugin.tool(sized); plugin.tool(sized)",
            "ValueError",
            "Duplicate tool: sized",
        ),
        (
            "plugin.tool(later)",
            "TypeError",
            "later: expected a synchronous function returning a value",
        ),
        (
            "plugin.tool(sized, toolset=' ')",
            "ValueError",
            "toolset must be a nonempty name",
        ),
        (
            "plugin.tool(sized, toolset=7)",
            "ValueError",
            "toolset must be a nonempty name",
        ),
        (
            "plugin.tool(sized, summary='a\\nb')",
            "ValueError",
            "summary must be a single line of text",
        ),
        (
            "plugin.tool(sized, summary=' ')",
            "ValueError",
            "summary must be a single line of text",
        ),
        (
            "plugin.tool(sized, summary=None)",
            "ValueError",
            "summary must be a single line of text",
        ),
        (
            "plugin.tool(sized, emoji=None)",
            "TypeError",
            "emoji must be a string",
        ),
        (
            "plugin.tool(sized, requires_env=['A'])",
            "TypeError",
            "requires_env must be a tuple of environment names",
        ),
        (
            "plugin.tool(sized, requires_env=('A', ' '))",
            "TypeError",
            "requires_env must be a tuple of environment names",
        ),
        (
            "plugin.tool(sized, requires_env=(7,))",
            "TypeError",
            "requires_env must be a tuple of environment names",
        ),
        (
            "plugin.tool(sized, available=later)",
            "TypeError",
            "available must be a synchronous predicate",
        ),
    ];
    let code = format!(
        "
from SDK import Plugin, HookContext
from SDK.hooks import tool
from SDK.snapshots import ToolProposed
def one(ctx): pass
def two(ctx, more): pass
def typed(ctx: int): pass
def sized(size: int): pass
def keyword(*, ctx): pass
def swapped(ctx: ToolProposed, event: HookContext): pass
def named(ctx, *, event): pass
async def later(): pass
errors = []
for case in {}:
    plugin = Plugin()
    try:
        exec(case)
        errors.append(None)
    except Exception as error:
        errors.append([type(error).__name__, str(error)])
answer(errors)
",
        json!(cases.map(|(code, ..)| code)),
    );
    let seen = worker(&code, &[]);
    for (index, (code, kind, message)) in cases.iter().enumerate() {
        assert_eq!(seen[index], json!([kind, message]), "{code}");
    }
}

#[test]
fn declarations_keep_their_options_and_return_the_function() {
    let seen = worker(
        "
from SDK import Plugin, ToolCall, HookContext
from SDK.hooks import tool
from SDK.snapshots import ToolProposed
first, second = Plugin(), Plugin()
def ready(): return True
def run(ctx: ToolCall, count: int = 2):
    '''Run it.'''
def guard(ctx: HookContext, event: ToolProposed, /): pass
def plain(ctx, event): pass
def setup(ctx, /): pass
kept = [first.tool(run) is run, second.tool(available=ready, toolset='kit', summary=' short ', emoji='x', requires_env=('KEY',))(run) is run,
        first.on(tool.before_call)(guard) is guard, first.on(tool.before_call)(plain) is plain, first.setup(setup) is setup]
try:
    first.on(hold_stream=False)
except TypeError as error:
    missing = str(error)
[a], [b] = first.tools, second.tools
answer([kept, [a.summary, a.emoji, a.requires_env, a.available, a.toolset],
        [b.summary, b.emoji, b.requires_env, b.available(None), b.toolset],
        [item.callback.__name__ for item in first.subscriptions], len(second.subscriptions), second.initializer, missing])
",
        &[],
    );
    let expected = json!([
        [true, true, true, true, true],
        ["", "", [], null, null],
        ["short", "x", ["KEY"], true, "kit"],
        ["guard", "plain"],
        0,
        null,
        "missing a required argument: 'event'"
    ]);
    assert_eq!(seen, expected);
}
