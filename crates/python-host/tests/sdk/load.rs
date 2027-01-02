//! What the host does with a plugin that declares its parts on an SDK `Plugin`: it serves its tools (see `run.rs`),
//! runs its `setup` (see `setup.rs`), lists the other parts that it recognises and runs none of them, and refuses each
//! other part by name. A module with its own `register` keeps it.
use super::{GUARD_OFF, HOOK, request, talk};
use serde_json::{Value, json};

const START: &str = "
from SDK import Plugin
plugin = Plugin()
def ran(*_): open(MARK, 'w').close()
";
const SETUP: &str = "
@plugin.setup
def ready(ctx): ran()
";
const TOOL: &str = "
@plugin.tool
def act(value: str) -> str:
    'Act.'
    ran()
    return value
";
const COMMAND: &str = "
@plugin.cli_command('kit info')
def info(ctx, args): ran()
";
const MEMORY: &str = "
def make(): ran()
plugin.memory(make)
";
const GUARD: &str = "
from SDK.hooks import tool
@plugin.on(tool.before_call)
def guard(ctx, event): ran()
";
const NOT_RUN: &str = "RuntimeError: This plugin checks tool calls with the plugin SDK, and Mercury does not run such a check yet.";
const NOTHING: &str = "RuntimeError: This plugin uses the plugin SDK, but it declares nothing that Mercury can run or list.";

/// Load a plugin with a profile. Returns its replies to `tools/list`, `describe`, a call of the tool `act` and two
/// openings of its memory. No code of a declared part may run in that time.
fn load(plugin: &str) -> [Value; 5] {
    let marks = tempfile::tempdir().unwrap();
    let mark = marks.path().join("ran");
    let memory = |chat| {
        request(
            4,
            &HOOK.replace("hook", "memory.open"),
            json!({"session_id": chat}),
        )
    };
    let requests = [
        request(1, "tools/list", json!({})),
        request(2, &HOOK.replace("hook", "describe"), json!({})),
        request(
            3,
            "tools/call",
            json!({"name": "act", "arguments": {"value": "x"}}),
        ),
        memory("first"),
        memory("second"),
    ];
    let code = plugin.replace("MARK", &format!("{:?}", mark.to_str().unwrap()));
    let replies = talk(&code, &[], true, &requests);
    assert!(!mark.exists(), "a declared part ran: {plugin}");
    replies.try_into().unwrap()
}

/// The plugin is on. It serves nothing, and it lists exactly these parts as not supported.
fn lists(plugin: &str, parts: &[&str]) {
    let [tools, described, called, memory, _] = load(plugin);
    assert_eq!(tools["result"]["tools"], json!([]), "{plugin}: {tools}");
    let described = &described["result"];
    assert_eq!(described["unsupported"], json!(parts), "{plugin}");
    assert_eq!(described["contributions"], json!([]), "{plugin}");
    assert_eq!(described["provider"], Value::Null, "{plugin}");
    assert!(called["error"].is_object(), "{plugin}: {called}");
    assert_eq!(memory["result"]["available"], false, "{plugin}: {memory}");
}

/// The plugin is off for this reason. The code tells the engine to ask no installed agent.
fn refuses(plugin: &str, reason: &str) {
    let replies = load(plugin);
    assert_eq!(replies[0]["error"]["message"], reason, "{plugin}");
    for reply in replies {
        assert_eq!(reply["error"]["code"], GUARD_OFF, "{plugin}: {reply}");
    }
}

#[test]
fn a_plugin_with_a_cli_command_is_on_and_lists_it() {
    lists(&format!("{START}{COMMAND}"), &["sdk:cli_command"]);
}

/// The plugin is on. It serves one tool, which returns its argument, and it lists exactly these parts as not
/// supported.
fn serves(plugin: &str, tool: &str, parts: &[&str]) {
    let [tools, described, called, ..] = load(plugin);
    assert_eq!(
        tools["result"]["tools"][0]["name"], tool,
        "{plugin}: {tools}"
    );
    let described = &described["result"];
    assert_eq!(described["unsupported"], json!(parts), "{plugin}");
    let contributions = json!([{"kind": "tool", "key": tool}]);
    assert_eq!(described["contributions"], contributions, "{plugin}");
    if tool == "act" {
        let text = &called["result"]["content"][0]["text"];
        assert_eq!(*text, "x", "{plugin}: {called}");
    }
}

/// The function of the served tool leaves no mark, so `load` still sees that no other part ran.
#[test]
fn a_plugin_with_a_tool_is_on_and_serves_it() {
    let tool = TOOL.replace("    ran()\n", "");
    serves(&format!("{START}{tool}"), "act", &[]);
    let listed = ["sdk:cli_command", "sdk:memory"];
    serves(&format!("{START}{tool}{MEMORY}{COMMAND}"), "act", &listed);
}

#[test]
fn a_memory_package_is_on_and_lists_its_memory() {
    lists(&format!("{START}{MEMORY}"), &["sdk:memory"]);
}

/// Beside a memory factory and no tool, the setup function does not run.
#[test]
fn a_memory_package_with_a_setup_function_is_on_and_does_not_run_it() {
    lists(&format!("{START}{SETUP}{MEMORY}"), &["sdk:memory"]);
}

/// The imports of the upstream guide: a command with an argument and typed parameters.
#[test]
fn the_cli_command_of_the_upstream_guide_is_listed() {
    let plugin = "
from SDK import CliArgument, CliContext, Plugin
plugin = Plugin()
def ran(*_): open(MARK, 'w').close()
@plugin.cli_command('notes watch', arguments=(CliArgument('--seconds', kind=int, default=5),))
def watch(ctx: CliContext, args): ran()
";
    lists(plugin, &["sdk:cli_command"]);
}

/// The imports of the upstream guide: a provider class with the SDK's base class.
#[test]
fn the_memory_package_of_the_upstream_guide_is_listed() {
    let plugin = "
from SDK import Plugin
from SDK.providers import MemoryProvider
def ran(*_): open(MARK, 'w').close()
class Notes(MemoryProvider):
    name = 'notes'
    def __init__(self): ran()
    def is_available(self): return True
    def initialize(self, session_id, **_): pass
    def get_tool_schemas(self): return []
    def handle_tool_call(self, name, args, **_): return ''
plugin = Plugin()
plugin.memory(Notes)
";
    lists(plugin, &["sdk:memory"]);
}

#[test]
fn a_plugin_with_middleware_is_off_and_the_reason_names_it() {
    for target in ["tool_request", "tool_execution", "llm_request"] {
        let plugin = format!(
            "{START}{SETUP}{TOOL}
from SDK import middleware
@plugin.middleware(middleware.{target})
def edit(ctx, event): return None
"
        );
        let reason = "RuntimeError: SDK part plugin.Plugin.middleware is not offered by Mercury";
        refuses(&plugin, reason);
    }
}

/// A part that Mercury can list does not turn on a plugin that has a guard, or a part that Mercury does not know.
#[test]
fn a_guard_and_a_refused_part_count_more_than_a_listed_part() {
    for listed in [COMMAND, MEMORY] {
        refuses(&format!("{START}{SETUP}{listed}{GUARD}"), NOT_RUN);
        refuses(&format!("{START}{SETUP}{GUARD}{listed}"), NOT_RUN);
        let refused = "RuntimeError: SDK part plugin.Plugin.command is not offered by Mercury";
        for attempt in [
            "plugin.command('x')",
            "try: plugin.command\nexcept AttributeError: pass",
        ] {
            refuses(&format!("{START}{SETUP}{listed}{attempt}\n"), refused);
        }
    }
}

/// `register` serves the tool and gives each chat its memory. The declarations beside it are neither run nor listed.
#[test]
fn a_module_with_its_own_register_uses_it() {
    let own = "
class Notes:
    def initialize(self, chat, **_): self.chat = chat
def register(ctx):
    ctx.register_tool('act', 'kit', {}, lambda args, **_: 'own ' + args['value'])
    ctx.register_memory_provider(Notes())
";
    let [_, described, called, first, second] = load(&format!("{START}{SETUP}{TOOL}{own}"));
    assert_eq!(called["result"]["content"][0]["text"], "own x", "{called}");
    assert_eq!(described["result"]["unsupported"], json!([]), "{described}");
    for memory in [first, second] {
        assert_eq!(memory["result"]["available"], true, "{memory}");
    }
}

/// A declared function can have the name `register`. It is a part of the plugin and no entry of the module.
#[test]
fn a_declared_function_with_the_name_register_is_no_entry() {
    // These two functions leave no mark, because the host runs them.
    let setup = SETUP.replace("ready", "register") + TOOL;
    let setup = setup.replace("ran()", "pass");
    serves(&format!("{START}{setup}"), "act", &[]);
    let tool = TOOL.replace("act(", "register(");
    serves(&format!("{START}{tool}"), "register", &[]);
}

/// The availability check of a tool is a part too. The SDK keeps a check with no parameter in a wrapper, and a decorator
/// of the plugin can wrap the function too.
#[test]
fn an_availability_check_with_the_name_register_is_no_entry() {
    for check in [
        "def register(services): return True\navailable = register",
        "def register(): return True\navailable = register",
        "from functools import wraps\ndef register(services): return True\n\
         @wraps(register)\ndef available(services): return True",
    ] {
        let tool = TOOL
            .replace("@plugin.tool", "@plugin.tool(available=available)")
            .replace("    ran()\n", "");
        serves(&format!("{START}{check}{tool}"), "act", &[]);
    }
}

/// A variable `plugin` that holds no SDK `Plugin` declares nothing, with and without an import of the SDK.
#[test]
fn another_value_with_the_name_plugin_is_no_declaration() {
    let own = "
plugin = 'kit'
def register(ctx): ctx.register_tool('act', 'kit', {}, lambda args, **_: 'own ' + args['value'])
";
    for import in ["", "from SDK import Plugin"] {
        let [_, described, called, ..] = load(&format!("{import}{own}"));
        assert_eq!(
            called["result"]["content"][0]["text"], "own x",
            "{import}: {called}"
        );
        assert_eq!(
            described["result"]["unsupported"],
            json!([]),
            "{import}: {described}"
        );
    }
}

/// With nothing to run or to list, the plugin would look ready and do nothing. So it stays off. A setup function is
/// something to run, whatever its name is.
#[test]
fn a_plugin_that_declares_nothing_stays_off() {
    refuses(START, NOTHING);
    refuses(&format!("{START}{GUARD}"), NOT_RUN);
    let setup = SETUP.replace("ran()", "pass");
    for name in ["ready", "register"] {
        let plugin = format!("{START}{}", setup.replace("ready", name));
        lists(&plugin, &[]);
    }
}
