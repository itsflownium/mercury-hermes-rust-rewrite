//! Item C2: the tools of an SDK plugin run (result, errors, cancel, availability). These are the plugins with no guard
//! and no `setup` function. Arguments, results, errors, cancel and `available` are those of the upstream agent.
use super::{GUARD_OFF, HOOK, host, request, talk, write};
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Lines, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, ChildStdout, Stdio};
use std::time::{Duration, Instant};

/// `mark` leaves a name in the file `MARKS`, which the test reads.
const START: &str = "
import os, time
from SDK import Plugin, ToolCall, ToolError
plugin = Plugin()
def mark(name):
    with open(MARKS, 'a') as file: file.write(name + ' ')
";

const ACT: &str = "
@plugin.tool
def act(value: int) -> dict:
    'Double it.'
    mark('tool')
    return {'answer': value * 2}
";

/// A tool with code of the plugin at each later step: a function for its schema and an availability check.
const HOOKED: &str = "
from typing import Annotated
from pydantic import Field
def extra(schema): mark('schema')
def there():
    mark('check')
    return True
@plugin.tool(available=there)
def act(value: Annotated[int, Field(json_schema_extra=extra)]) -> int:
    'Act.'
    mark('tool')
    return value
";

/// A tool that runs until its caller stops, or until the test makes the file `MARKS.go`.
const WAIT: &str = "
@plugin.tool
def wait(ctx: ToolCall, name: str) -> dict:
    'Wait until the caller stops.'
    first = ctx.interrupted
    mark('started-' + name)
    end = time.monotonic() + 8
    while not ctx.interrupted and not os.path.exists(MARKS + '.go') and time.monotonic() < end:
        time.sleep(0.01)
    return {'name': name, 'first': first, 'interrupted': ctx.interrupted}
";

fn code(plugin: &str, marks: &Path) -> String {
    plugin.replace("MARKS", &format!("{:?}", marks.to_str().unwrap()))
}

/// Load a plugin, and return its reply to each request and the marks that it left.
fn run(plugin: &str, requests: &[Value]) -> (Vec<Value>, String) {
    let dir = tempfile::tempdir().unwrap();
    let marks = dir.path().join("marks");
    let replies = talk(
        &code(&format!("{START}{plugin}"), &marks),
        &[],
        true,
        requests,
    );
    let marks = std::fs::read_to_string(marks).unwrap_or_default();
    (replies, marks)
}

/// A call as the engine sends it, from a chat and with a task.
fn call(id: u32, name: &str, arguments: Value) -> Value {
    let params = json!({"name": name, "arguments": arguments, "task_id": "task-1",
        "context": {"session_id": "chat-1"}});
    request(id, "tools/call", params)
}

fn list() -> Value {
    request(90, "tools/list", json!({}))
}

fn describe() -> Value {
    request(91, &HOOK.replace("hook", "describe"), json!({}))
}

/// The text of a tool result, and whether it is an error.
fn text(reply: &Value) -> (&str, bool) {
    let result = &reply["result"];
    let text = result["content"][0]["text"].as_str();
    let failed = result["isError"].as_bool();
    text.zip(failed).unwrap_or_else(|| panic!("{reply}"))
}

fn names(reply: &Value) -> Vec<&str> {
    let tools = reply["result"]["tools"].as_array();
    tools
        .unwrap_or_else(|| panic!("{reply}"))
        .iter()
        .map(|tool| tool["name"].as_str().unwrap())
        .collect()
}

#[test]
fn a_tool_is_listed_with_its_schema_and_runs() {
    let requests = [
        list(),
        describe(),
        call(1, "act", json!({"value": 4})),
        // JSON Schema counts a whole float as an integer.
        call(2, "act", json!({"value": 2.0})),
    ];
    let (replies, marks) = run(ACT, &requests);
    let schema = json!({"additionalProperties": false, "properties": {"value": {"type": "integer"}},
        "required": ["value"], "type": "object"});
    let listed = json!([{"name": "act", "description": "Double it.", "inputSchema": schema}]);
    assert_eq!(replies[0]["result"]["tools"], listed, "{}", replies[0]);
    let described = &replies[1]["result"];
    assert_eq!(
        described["contributions"],
        json!([{"kind": "tool", "key": "act"}])
    );
    assert_eq!(described["unsupported"], json!([]), "{described}");
    assert_eq!(text(&replies[2]), (r#"{"answer": 8}"#, false));
    assert_eq!(text(&replies[3]), (r#"{"answer": 4}"#, false));
    assert_eq!(marks, "tool tool ");
}

#[test]
fn arguments_that_do_not_match_give_a_tool_error_and_the_function_does_not_run() {
    let cases = [
        (
            json!({"value": "x"}),
            "value: Input should be a valid integer; got str 'x'",
        ),
        (json!({}), "value: Field required"),
        (
            json!({"value": 1, "more": 2}),
            "more: Extra inputs are not permitted; got int 2",
        ),
    ];
    let requests = cases.clone().map(|(sent, _)| call(1, "act", sent));
    let (replies, marks) = run(ACT, &requests);
    for (reply, (sent, problem)) in replies.iter().zip(cases) {
        let error = format!(
            r#"{{"error": "act: invalid arguments. {problem}. The tool was NOT invoked.", "error_type": "invalid_arguments"}}"#
        );
        assert_eq!(text(reply), (error.as_str(), true), "{sent}");
    }
    assert_eq!(marks, "");
}

#[test]
fn a_call_gets_its_session_and_task() {
    let tool = "
@plugin.tool
def who(ctx: ToolCall) -> dict:
    'Who calls.'
    return {'session': ctx.session_id, 'task': ctx.task_id, 'interrupted': ctx.interrupted}
";
    let alone = request(2, "tools/call", json!({"name": "who", "arguments": {}}));
    let (replies, _) = run(tool, &[call(1, "who", json!({})), alone]);
    let full = r#"{"session": "chat-1", "task": "task-1", "interrupted": false}"#;
    assert_eq!(text(&replies[0]), (full, false));
    let none = r#"{"session": "", "task": null, "interrupted": false}"#;
    assert_eq!(text(&replies[1]), (none, false));
}

#[test]
fn each_kind_of_result_has_the_text_of_the_agent() {
    let tool = "
@plugin.tool
def act(kind: str) -> object:
    'Act.'
    if kind == 'refuse': return ToolError('no such thing', {'code': 7})
    if kind == 'letters': return ToolError('pas trouv\u{e9}')
    if kind == 'raise': raise RuntimeError('boom')
    if kind == 'object': return object()
    if kind == 'nan': return float('nan')
    if kind == 'list': return ['\u{e9}', 1]
    return 'plain text \u{e9}'
";
    let cases = [
        ("refuse", r#"{"error": "no such thing", "code": 7}"#, true),
        ("letters", "{\"error\": \"pas trouv\u{e9}\"}", true),
        ("raise", r#"{"error": "boom"}"#, true),
        (
            "object",
            r#"{"error": "Object of type object is not JSON serializable"}"#,
            true,
        ),
        ("list", "[\"\u{e9}\", 1]", false),
        ("text", "plain text \u{e9}", false),
    ];
    let mut requests: Vec<Value> = cases
        .iter()
        .map(|(kind, ..)| call(1, "act", json!({"kind": kind})))
        .collect();
    requests.push(call(2, "act", json!({"kind": "nan"})));
    let (replies, _) = run(tool, &requests);
    for (reply, (kind, expected, failed)) in replies.iter().zip(cases) {
        assert_eq!(text(reply), (expected, failed), "{kind}");
    }
    let (nan, failed) = text(&replies[6]);
    assert!(failed && nan.contains("Out of range float"), "{nan}");
}

#[test]
fn a_validator_of_the_plugin_runs_before_the_function() {
    let tool = "
from typing import Annotated
from pydantic import AfterValidator
def check(value):
    mark('validator')
    if value < 0: raise ValueError('below zero')
    return value
@plugin.tool
def act(value: Annotated[int, AfterValidator(check)]) -> int:
    'Checked.'
    mark('tool')
    return value
";
    let requests = [
        call(1, "act", json!({"value": 4})),
        call(2, "act", json!({"value": -1})),
    ];
    let (replies, marks) = run(tool, &requests);
    assert_eq!(text(&replies[0]), ("4", false));
    let (refused, failed) = text(&replies[1]);
    assert!(
        failed && refused.contains("value: below zero; got int -1. The tool was NOT invoked."),
        "{refused}"
    );
    assert_eq!(marks, "validator tool validator ");
}

/// The plugin has a fault. The model must not hear that its arguments are wrong.
#[test]
fn a_validator_that_fails_is_no_problem_of_the_arguments() {
    let tool = "
from typing import Annotated
from pydantic import AfterValidator
def check(value): raise RuntimeError('boom')
@plugin.tool
def act(value: Annotated[int, AfterValidator(check)]) -> int:
    'Checked.'
    mark('tool')
    return value
";
    let (replies, marks) = run(tool, &[call(1, "act", json!({"value": 4}))]);
    assert_eq!(text(&replies[0]), (r#"{"error": "boom"}"#, true));
    assert_eq!(marks, "");
}

/// A host that takes requests and notifications while earlier requests run.
struct Live {
    dir: tempfile::TempDir,
    child: Child,
    stdin: Option<ChildStdin>,
    answers: Lines<BufReader<ChildStdout>>,
}

impl Live {
    fn start(plugin: &str) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = std::path::absolute(dir.path()).unwrap();
        let plugin = code(&format!("{START}{plugin}"), &root.join("marks"));
        write(&root.join("fixture"), &[("__init__.py", &plugin)]);
        let mut child = host()
            .arg("serve")
            .arg(root.join("fixture"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let stdin = child.stdin.take();
        let answers = BufReader::new(child.stdout.take().unwrap()).lines();
        Self {
            dir,
            child,
            stdin,
            answers,
        }
    }

    fn send(&mut self, message: &Value) {
        writeln!(self.stdin.as_mut().unwrap(), "{message}").unwrap();
    }

    fn cancel(&mut self, id: u32) {
        self.send(
            &json!({"jsonrpc": "2.0", "method": "notifications/cancelled",
            "params": {"requestId": id}}),
        );
    }

    fn answer(&mut self) -> Value {
        serde_json::from_str(&self.answers.next().unwrap().unwrap()).unwrap()
    }

    /// Wait until the plugin leaves this mark.
    fn marked(&self, name: &str) {
        let marks = self.dir.path().join("marks");
        let end = Instant::now() + Duration::from_secs(10);
        while !std::fs::read_to_string(&marks).is_ok_and(|text| text.contains(name)) {
            assert!(Instant::now() < end, "no mark {name}");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// Let each waiting tool return.
    fn go(&self) {
        std::fs::write(self.dir.path().join("marks.go"), "").unwrap();
    }
}

impl Drop for Live {
    fn drop(&mut self) {
        drop(self.stdin.take());
        let _ = self.child.wait();
    }
}

/// The answer of a waiting tool: its name, what it saw at its start, and what it saw at its end.
fn waited(reply: &Value) -> Value {
    let (text, failed) = text(reply);
    assert!(!failed, "{text}");
    serde_json::from_str(text).unwrap()
}

#[test]
fn a_cancel_while_the_tool_runs_shows_interrupted() {
    let mut live = Live::start(WAIT);
    live.send(&call(1, "wait", json!({"name": "a"})));
    live.marked("started-a");
    live.cancel(1);
    let expected = json!({"name": "a", "first": false, "interrupted": true});
    assert_eq!(waited(&live.answer()), expected);
}

#[test]
fn a_call_that_is_cancelled_before_it_starts_is_interrupted_from_the_start() {
    // The availability check holds up the thread that takes the requests, so the call stays in the queue.
    let slow = "
def slow():
    mark('listing')
    time.sleep(1)
    return True
@plugin.tool(available=slow)
def other() -> str:
    'Other.'
    return ''
";
    let mut live = Live::start(&format!("{WAIT}{slow}"));
    live.send(&list());
    live.marked("listing");
    live.send(&call(1, "wait", json!({"name": "a"})));
    live.cancel(1);
    assert_eq!(names(&live.answer()), ["wait", "other"]);
    let expected = json!({"name": "a", "first": true, "interrupted": true});
    assert_eq!(waited(&live.answer()), expected);
}

#[test]
fn a_cancel_stops_only_its_own_call() {
    let mut live = Live::start(WAIT);
    live.send(&call(1, "wait", json!({"name": "a"})));
    live.send(&call(2, "wait", json!({"name": "b"})));
    live.marked("started-a");
    live.marked("started-b");
    live.cancel(1);
    let first = live.answer();
    assert_eq!(first["id"], 1, "{first}");
    assert_eq!(waited(&first)["interrupted"], true);
    live.go();
    let second = live.answer();
    let expected = json!({"name": "b", "first": false, "interrupted": false});
    assert_eq!(waited(&second), expected);
}

#[test]
fn only_true_from_available_shows_a_tool() {
    let tools = "
def fails(): raise ValueError('no')
for name, check in [('yes', lambda: True), ('no', lambda: False), ('text', lambda: 'yes'), ('one', lambda: 1),
                    ('none', lambda: None), ('raises', fails), ('asks', lambda services: True)]:
    def tool() -> str:
        'Act.'
        mark('tool')
        return 'RAN'
    tool.__name__ = name
    plugin.tool(tool, available=check)
";
    let requests = [
        list(),
        call(1, "yes", json!({})),
        call(2, "text", json!({})),
    ];
    let (replies, marks) = run(tools, &requests);
    assert_eq!(names(&replies[0]), ["yes", "asks"]);
    assert_eq!(text(&replies[1]), ("RAN", false));
    // Mercury refuses a direct call of a hidden tool. The upstream agent runs it.
    assert!(replies[2]["error"].is_object(), "{}", replies[2]);
    assert_eq!(marks, "tool ");
}

#[test]
fn available_is_asked_for_a_list_and_not_at_the_start() {
    let (_, marks) = run(HOOKED, &[request(1, "ping", json!({}))]);
    assert_eq!(marks, "schema ");
    let (replies, marks) = run(HOOKED, &[list(), list()]);
    assert_eq!(names(&replies[1]), ["act"]);
    assert_eq!(marks, "schema check check ");
}

#[test]
fn a_part_that_an_availability_check_misses_shows_in_the_report() {
    let tool = "
import SDK
def there():
    hasattr(SDK, 'BackendInfo')
    return True
@plugin.tool(available=there)
def act() -> str:
    'Act.'
    return 'RAN'
";
    let requests = [describe(), list(), describe(), call(1, "act", json!({}))];
    let (replies, _) = run(tool, &requests);
    assert_eq!(replies[0]["result"]["unsupported"], json!([]));
    assert_eq!(names(&replies[1]), ["act"]);
    assert_eq!(
        replies[2]["result"]["unsupported"],
        json!(["sdk:BackendInfo"])
    );
    assert_eq!(text(&replies[3]), ("RAN", false));
}

#[test]
fn requires_env_only_describes_the_tool() {
    let tool = "
@plugin.tool(requires_env=('KIT_KEY_THAT_IS_NOT_SET',))
def act() -> str:
    'Act.'
    return 'RAN'
";
    let (replies, _) = run(tool, &[list(), call(1, "act", json!({}))]);
    assert_eq!(names(&replies[0]), ["act"]);
    assert_eq!(text(&replies[1]), ("RAN", false));
}

/// A tool name keeps the rule of the host: ASCII letters, digits, `_` and `-`.
#[test]
fn a_tool_name_with_a_letter_outside_ascii_turns_the_plugin_off() {
    let tool = "
@plugin.tool
def a\u{f1}adir() -> str:
    'Act.'
    return ''
";
    let (replies, _) = run(tool, &[list()]);
    let message = "RuntimeError: Plugin activation failed: ValueError";
    assert_eq!(replies[0]["error"]["message"], message, "{}", replies[0]);
    assert_eq!(replies[0]["error"]["code"], GUARD_OFF);
}

/// Stays: a guard, or a missed part, turns the plugin off before code of a tool runs.
#[test]
fn no_code_of_a_refused_plugin_runs_past_its_import() {
    for refused in [
        "from SDK.hooks import tool\n@plugin.on(tool.before_call)\ndef guard(ctx, event): mark('guard')\n",
        "try: plugin.command\nexcept AttributeError: pass\n",
    ] {
        let requests = [list(), call(1, "act", json!({"value": 1}))];
        let (replies, marks) = run(&format!("{HOOKED}{refused}"), &requests);
        for reply in replies {
            assert_eq!(reply["error"]["code"], GUARD_OFF, "{refused}: {reply}");
        }
        assert_eq!(marks, "", "{refused}");
    }
}

/// A tool can need what `setup` makes, so `setup` runs first.
#[test]
fn a_plugin_with_a_setup_function_serves_its_tool() {
    let setup = "@plugin.setup\ndef ready(ctx): mark('setup')\n";
    let requests = [list(), describe(), call(1, "act", json!({"value": 1}))];
    let (replies, marks) = run(&format!("{HOOKED}{setup}"), &requests);
    assert_eq!(names(&replies[0]), ["act"]);
    let described = &replies[1]["result"];
    assert_eq!(described["unsupported"], json!([]));
    assert_eq!(described["contributions"][0]["key"], "act");
    assert_eq!(text(&replies[2]), ("1", false));
    assert_eq!(marks, "setup schema check check tool ");
}

/// Stays: the session and the cancel mark of a call go to SDK tools only.
#[test]
fn a_handler_of_a_register_function_gets_the_same_arguments() {
    let plugin = "
import json
def register(ctx):
    ctx.register_tool('act', 'kit', {}, lambda args, **more: json.dumps([args, more]))
";
    let (replies, _) = run(plugin, &[call(1, "act", json!({"value": 1}))]);
    let expected = r#"[{"value": 1}, {"task_id": "task-1"}]"#;
    assert_eq!(text(&replies[0]), (expected, false));
}
