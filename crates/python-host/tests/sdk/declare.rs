//! Item C2: declarations of an SDK plugin (`include`, the setup types, a service that is not ready).
use super::{GUARD_OFF, HOOK, reason, request, talk, worker};
use serde_json::{Value, json};

/// A tool in the root, and a group with a tool of each other kind.
const GROUPED: &str = "
from SDK import Plugin
from SDK.hooks import tool
plugin, group = Plugin(), Plugin()
@plugin.tool
def first(value: int):
    'First.'
@group.tool
def second(value: int):
    'Second.'
@group.tool
def third(value: int):
    'Third.'
@group.cli_command('kit')
def info(ctx, args): pass
def make(): pass
group.memory(make)
def declared(plugin):
    return [[tool.name for tool in plugin.tools], len(plugin.subscriptions),
            [function.__name__ for function in plugin._commands + plugin._memory]]
def error_of(group):
    try:
        plugin.include(group)
    except ValueError as error:
        return str(error)
";

#[test]
fn include_copies_the_parts_of_a_group_in_order() {
    let code = "
@group.on(tool.before_call)
def guard(ctx, event): pass
plugin.include(group)
answer([declared(plugin), [a is b for a, b in zip(plugin.tools[1:], group.tools)],
        plugin.subscriptions == group.subscriptions, declared(group)])
";
    let seen = worker(&format!("{GROUPED}{code}"), &[]);
    let copied = json!([["first", "second", "third"], 1, ["info", "make"]]);
    let kept = json!([["second", "third"], 1, ["info", "make"]]);
    assert_eq!(seen, json!([copied, [true, true], true, kept]));
}

/// A function of a group is a part of the plugin, so the host does not call it as the entry of the module.
#[test]
fn an_included_function_with_the_name_register_is_no_entry() {
    let plugin = "
from SDK import Plugin
plugin, group = Plugin(), Plugin()
@group.cli_command('kit')
def register(ctx, args): pass
plugin.include(group)
";
    let describe = request(1, &HOOK.replace("hook", "describe"), json!({}));
    let described = talk(plugin, &[], true, &[describe]).remove(0);
    assert_eq!(
        described["result"]["unsupported"],
        json!(["sdk:cli_command"]),
        "{described}"
    );
}

#[test]
fn include_refuses_itself_and_a_group_with_setup() {
    let code = "
itself = error_of(plugin)
group.setup(lambda ctx: None)
answer([itself, error_of(group), declared(plugin)])
";
    let seen = worker(&format!("{GROUPED}{code}"), &[]);
    let refused = "Include a separate feature group without setup";
    assert_eq!(seen, json!([refused, refused, [["first"], 0, []]]));
}

/// Nothing of the group is copied, also not a part with another name.
#[test]
fn include_refuses_a_tool_name_that_exists() {
    let code = "
for name in ('third', 'second'):
    def function(value: int):
        'Again.'
    function.__name__ = name
    plugin.tool(function)
answer([error_of(group), declared(plugin)])
";
    let seen = worker(&format!("{GROUPED}{code}"), &[]);
    assert_eq!(
        seen,
        json!([
            "Duplicate tools: ['second', 'third']",
            [["first", "third", "second"], 0, []]
        ])
    );
}

/// Stays: the guard counts from its declaration, in each `Plugin` of the module.
#[test]
fn a_guard_in_an_included_group_keeps_the_plugin_off() {
    let marks = tempfile::tempdir().unwrap();
    let mark = marks.path().join("ran");
    let plugin = "
from SDK import Plugin
from SDK.hooks import tool
plugin, group = Plugin(), Plugin()
def ran(*_): open(MARK, 'w').close()
@group.on(tool.before_call)
def guard(ctx, event): ran()
@plugin.setup
def ready(ctx): ran()
@plugin.tool
def act(value: int):
    'Act.'
    ran()
plugin.include(group)
";
    let requests = [
        request(1, "tools/list", json!({})),
        request(
            2,
            "tools/call",
            json!({"name": "act", "arguments": {"value": 1}}),
        ),
    ];
    let plugin = plugin.replace("MARK", &format!("{:?}", mark.to_str().unwrap()));
    for reply in talk(&plugin, &[], true, &requests) {
        assert_eq!(reply["error"]["code"], GUARD_OFF, "{reply}");
    }
    assert!(!mark.exists());
}

#[test]
fn a_plugin_can_name_setup_context_as_the_type_of_setup() {
    for head in ["", "from __future__ import annotations\n"] {
        let plugin = format!(
            "{head}
from SDK import Plugin, SetupContext
plugin = Plugin()
@plugin.setup
def ready(ctx: SetupContext): pass
@plugin.tool
def act(value: int):
    'Act.'
"
        );
        let list = request(1, "tools/list", json!({}));
        let reply = talk(&plugin, &[], true, &[list]).remove(0);
        assert!(reply["result"]["tools"].is_array(), "{head}: {reply}");
    }
    let seen = worker(
        "
import SDK, SDK.plugin, SDK.services
from SDK import Plugin, SetupContext
plugin = Plugin()
def ready(ctx: SetupContext): pass
plugin.setup(ready)
answer([plugin.initializer is ready, SetupContext is SDK.services.SetupContext, SetupContext is SDK.plugin.SetupContext])
",
        &[],
    );
    assert_eq!(seen, json!([true, true, true]));
}

/// The host gives the context the two functions that do the work.
#[test]
fn a_setup_context_passes_cleanup_and_tasks_to_the_host() {
    let seen = worker(
        "
from SDK import SetupContext
from SDK.services import Services
cleanups, tasks = [], []
services = Services._stand_ins()
ctx = SetupContext('kit', services, cleanups.append, lambda coro, name: tasks.append([coro, name]))
ctx.on_cleanup('release')
ctx.spawn('work')
ctx.spawn('more', name='poll')
try:
    ctx.plugin_id = 'other'
except AttributeError as error:
    frozen = type(error).__name__
answer([ctx.plugin_id, ctx.services is services, cleanups, tasks, frozen, 'append' in repr(ctx)])
",
        &[],
    );
    assert_eq!(
        seen,
        json!([
            "kit",
            true,
            ["release"],
            [["work", null], ["more", "poll"]],
            "FrozenInstanceError",
            false
        ])
    );
}

/// The services that the pinned SDK shows as fields. None of them is ready in Mercury.
const SERVICES: [&str; 15] = [
    "settings",
    "secrets",
    "llm",
    "redaction",
    "policy",
    "oauth",
    "sessions",
    "backends",
    "http",
    "models",
    "tools",
    "cron",
    "mcp",
    "host_settings",
    "state",
];

fn refused(name: &str) -> Value {
    let message = format!("SDK part services.Services.{name} is not offered by Mercury");
    json!(["RefusedMember", message])
}

#[test]
fn each_service_that_is_not_ready_names_itself() {
    let seen = worker(
        "
import dataclasses
from SDK.services import Services
services = Services._stand_ins()
def error_of(use):
    try:
        use()
    except AttributeError as error:
        return [type(error).__name__, str(error)]
fields = [field.name for field in dataclasses.fields(Services)]
public = [name for name in fields if not name.startswith('_')]
answer({
    'public': public,
    'used': [error_of(lambda: getattr(services, name).get) for name in public],
    'called': [error_of(getattr(services, name)) for name in public],
    'hidden': [[name, error_of(getattr(services, name))] for name in fields if name not in public],
    'properties': [error_of(lambda: getattr(services, name)) for name in ('data_dir', 'media', 'profile')],
})
",
        &[],
    );
    assert_eq!(seen["public"], json!(SERVICES));
    let each: Vec<Value> = SERVICES.into_iter().map(refused).collect();
    assert_eq!(seen["used"], json!(each));
    assert_eq!(seen["called"], json!(each));
    let hidden = seen["hidden"].as_array().unwrap();
    assert_eq!(hidden.len(), 9);
    for row in hidden {
        assert_eq!(row[1], refused(row[0].as_str().unwrap()));
    }
    let properties = ["data_dir", "media", "profile"].map(refused);
    assert_eq!(seen["properties"], json!(properties));
}

/// A plugin can keep a service for later. Only a use is a part that it did not get.
#[test]
fn a_kept_service_is_missed_at_its_first_use() {
    let seen = worker(
        "
import inspect
import mercury_plugin_sdk as host
from SDK.services import Services
services = Services._stand_ins()
kept = services.settings
looks = [repr(services) != '', hasattr(kept, '__wrapped__'), inspect.isawaitable(kept), host.load_fault()]
answer([looks, hasattr(kept, 'get'), host.load_fault()])
",
        &[],
    );
    let message = refused("settings")[1].clone();
    assert_eq!(seen, json!([[true, false, false, null], false, message]));
}

#[test]
fn a_service_that_stops_the_load_names_itself_to_the_client() {
    let plugin = "
from SDK.services import Services
Services._stand_ins().http.request
def register(ctx): pass
";
    assert_eq!(
        reason(plugin),
        "SDK part services.Services.http is not offered by Mercury"
    );
}
