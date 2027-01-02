//! DEPRECATED: the adapter for old plugins, written for the upstream agent before the plugin SDK. All the words that a
//! user reads, and the error codes of a second load and of a plugin that the second load turned off.
//!
//! It goes when upstream deprecates these plugins, or when it causes too many problems. To remove it, delete this folder
//! and tests/legacy.rs, and take out the lines that a `legacy` comment marks.
//!
//! `adapter.py` loads the plugin and collects facts. This file turns them into short lines: what does not work, why,
//! and what is missing. The names in the facts come from the plugin, so each is outside text.
use pyo3::prelude::*;
use pyo3::types::PyTuple;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::ffi::CString;
use std::sync::atomic::{AtomicBool, Ordering};

const ADAPTER: &str = include_str!("adapter.py");
/// The error code of a host whose old plugin can get a second load, in a new process. The engine reads it
/// (`plugins/legacy.rs`).
const SECOND_LOAD_ERROR: i64 = -32012;
/// One process runs one plugin: whether it can get a second load, and whether the second load turned it off.
static SECOND_LOAD: AtomicBool = AtomicBool::new(false);
static TURNED_OFF: AtomicBool = AtomicBool::new(false);

/// The longest name that a line shows, in characters.
const NAME_CHARS: usize = 80;
/// The most names in one line, and the most lines in a report.
const MAX_NAMES: usize = 12;
const MAX_LINES: usize = 24;

const NO_ADAPTER: &str = "Mercury starts no adapter from a plugin";
const NO_COMMAND_LINE: &str = "Mercury has no command line for plugins";
const NO_INTERFACE: &str = "Mercury has no such interface for plugins";
const NOT_IN_HOST: &str = "Mercury's plugin host does not have them";
/// The end of each sentence about a plugin that went off after it was on.
const START_AGAIN: &str = "To start the plugin again, disable and enable it on the Plugins page, or restart Mercury.";

/// Which load this process makes, from the engine. Without this variable, or without a profile, the host works as it does
/// alone.
pub fn switch(home: Option<&String>) -> Option<String> {
    let value = std::env::var("MERCURY_LEGACY_PLUGINS").ok()?;
    (home.is_some() && matches!(value.as_str(), "all" | "guards" | "retry" | "retry_guard")).then_some(value)
}

/// Load the plugin through the adapter. `arguments` are those of `start` in host.py.
pub fn start<'py>(
    py: Python<'py>, switch: &str, arguments: impl IntoPyObject<'py, Target = PyTuple, Output = Bound<'py, PyTuple>, Error = PyErr>,
) -> PyResult<Bound<'py, PyAny>> {
    let code = CString::new(ADAPTER)?;
    let adapter = PyModule::from_code(py, &code, c"mercury_python_legacy.py", c"mercury_python_legacy")?;
    let mut all = vec![
        switch.into_pyobject(py)?.into_any(), wrap_pyfunction!(words, py)?.into_any(), wrap_pyfunction!(tell_off, py)?.into_any(),
    ];
    all.extend(arguments.into_pyobject(py)?.iter());
    let host = adapter.getattr("start")?.call1(PyTuple::new(py, all)?)?;
    let refused = host.getattr("refused_packages")?.extract::<bool>()?;
    if let Some(failure) = host.getattr("_failure")?.extract::<Option<String>>()?.filter(|_| !refused) {
        let lines = facts(&host).map(|facts| report(&facts, &failure).0).unwrap_or_default();
        host.call_method1("fail", ([vec![failure], lines].concat().join("\n"),))?;
    }
    SECOND_LOAD.store(host.getattr("second_load")?.extract()?, Ordering::Relaxed);
    Ok(host)
}

/// The second load turned the plugin off. Each error reply from now on has the code of a guard that is off.
#[pyfunction]
fn tell_off() {
    TURNED_OFF.store(true, Ordering::Relaxed);
}

/// The error of a reply. `code` is the one that the host gives without the adapter. An offer of a second load also says
/// whether the first load saw a guard or a request for the SDK.
pub fn error(code: i64, guard_off: i64, message: &str) -> Value {
    if SECOND_LOAD.load(Ordering::Relaxed) {
        return json!({"code": SECOND_LOAD_ERROR, "message": message, "guard_off": code == guard_off});
    }
    let code = if TURNED_OFF.load(Ordering::Relaxed) { guard_off } else { code };
    json!({"code": code, "message": message})
}

/// Add the report and the state to the reply of `hermes/describe`. A host without the adapter has neither. An error here
/// costs only the report, because the engine turns a plugin off that it cannot read.
pub fn describe(host: &Bound<'_, PyAny>, described: &mut Value) {
    if host.hasattr("legacy_facts").unwrap_or(false) {
        match facts(host) {
            Ok(facts) => {
                let (lines, state) = report(&facts, "");
                described["report"] = json!(lines);
                described["state"] = json!(state);
            }
            Err(error) => eprintln!("No report about this plugin: {error}"),
        }
    }
}

fn facts(host: &Bound<'_, PyAny>) -> PyResult<Value> {
    let text: String = host.call_method0("legacy_facts")?.extract()?;
    serde_json::from_str(&text).map_err(|error| pyo3::exceptions::PyValueError::new_err(error.to_string()))
}

/// Outside text as one short line without control or direction characters. It cannot close the quotes or the brackets
/// that a line puts around it.
fn shown(name: &str) -> String {
    let plain: String = name.chars()
        .map(|c| match c {
            '"' => '\'',
            '(' => '[',
            ')' => ']',
            c if c.is_whitespace() => ' ',
            c => c,
        })
        .filter(|c| !c.is_control() && !matches!(c,
            '\u{61c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'))
        .collect();
    let line = plain.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut rest = line.chars();
    let mut name: String = rest.by_ref().take(NAME_CHARS).collect();
    if rest.next().is_some() {
        name.push_str("...");
    }
    name
}

/// The sentences for a plugin that the second load turns off and for a call that it stops.
#[pyfunction]
fn words(code: &str, plugin: &str, part: &str) -> String {
    let plugin = shown(plugin);
    match code {
        "middleware" => "Mercury turned the plugin off: it asks for a tool middleware, which Mercury does not run. Such \
            a part can be a check on tool calls, and Mercury cannot tell (missing: register_middleware).".into(),
        "guard_not_registered" => "Mercury left this plugin off: its code names a check for tool calls (pre_tool_call), \
            and the plugin did not register it.".into(),
        "missing_at_load" => format!("Mercury left this plugin off: it has a check for tool calls, and it asked for a \
            part that Mercury does not have while it loaded (missing: {}).", shown(part)),
        "missing_part" | "missed_in_call_off" => format!("Mercury turned the plugin off: it has a check for tool calls, and \
            it asked for a part that Mercury does not have (missing: {}). {START_AGAIN}", shown(part)),
        "unanswered_off" => format!("Mercury turned the plugin off: its check for tool calls asked about the scheduled run \
            in a scheduled or delegated turn, and Mercury does not tell plugins about it (missing: {}). {START_AGAIN}", shown(part)),
        "modify_off" => format!("Mercury turned the plugin off: its check for tool calls wants to change the arguments of a \
            call, and Mercury cannot change them. {START_AGAIN}"),
        "approve_off" => format!("Mercury turned the plugin off: its check for tool calls wants your approval for a tool \
            that is not its own, and Mercury cannot ask for it. {START_AGAIN}"),
        // `part` is one of the sentences above.
        "blocked" => format!("This call was not run, because the plugin \"{plugin}\" cannot check it. {part}"),
        "unanswered" => format!("This call was not run, because the plugin \"{plugin}\" cannot check it in a scheduled or \
            delegated turn: Mercury does not tell plugins about the scheduled run (missing: {}).", shown(part)),
        "missed_in_call" => format!("This call was not run, because the plugin \"{plugin}\" cannot check it: its check \
            asked for a part that Mercury does not have (missing: {}).", shown(part)),
        "modify" => format!("The plugin \"{plugin}\" wants to change the arguments of this call. Mercury cannot change \
            them, so the call was not run."),
        _ => "Mercury turned the plugin off.".into(),
    }
}

/// What an upstream module is for, and why a plugin does not get it.
fn upstream(part: &str) -> (&'static str, &'static str) {
    let under = |module: &str| part.strip_prefix(module).is_some_and(|rest| rest.is_empty() || rest.starts_with('.'));
    let any = |modules: &[&str]| modules.iter().any(|module| under(module));
    if under("gateway") {
        ("message platform", NO_ADAPTER)
    } else if under("hermes_cli.config") {
        ("upstream config file", "Mercury does not give plugins this file")
    } else if any(&["providers", "agent.terminal_env_provider", "tools.environments"]) {
        ("provider", NO_INTERFACE)
    } else if any(&["cli", "hermes_cli.main", "hermes_cli.setup"]) {
        ("command line", NO_COMMAND_LINE)
    } else {
        ("other parts", NOT_IN_HOST)
    }
}

/// One entry of the host's `unsupported` list as what, why and missing.
fn unsupported(entry: &str) -> (String, &'static str, String) {
    if let Some(hook) = entry.strip_prefix("hook:").map(shown) {
        return (format!("hook \"{hook}\""), "Mercury does not run this hook", hook);
    }
    if let Some(class) = entry.strip_prefix("class:").map(shown) {
        return (class.replace('_', " "), NO_INTERFACE, class);
    }
    let (what, why) = match entry {
        "register_command:invalid-name" => return ("chat command".into(), "Mercury cannot use its name", "a valid name".into()),
        "register_cli_command" => ("command line command", NO_COMMAND_LINE),
        "register_platform_handler" => ("message platform handler", NO_ADAPTER),
        "register_skill" => ("skill", "Mercury reads a plugin's skills only from skills/<name>/SKILL.md in its folder"),
        _ => ("registration", NO_INTERFACE),
    };
    (what.into(), why, shown(entry))
}

fn left_out(kind: &str, name: &str) -> (String, &'static str, String) {
    let registrar = format!("register_{kind}");
    let (what, why, missing) = unsupported(&registrar);
    (format!("{what} \"{}\"", shown(name)), why, missing)
}

fn strings(list: &Value) -> impl Iterator<Item = &str> {
    list.as_array().into_iter().flatten().filter_map(Value::as_str)
}

/// The names as one list, cut after `MAX_NAMES`.
fn listed(names: &[String]) -> String {
    let mut text = names.iter().take(MAX_NAMES).map(String::as_str).collect::<Vec<_>>().join(", ");
    if names.len() > MAX_NAMES {
        text.push_str(&format!(" and {} more", names.len() - MAX_NAMES));
    }
    text
}

/// The lines of the report after the load error `failure`, and the state. It is `middleware` when the plugin looked for a
/// middleware, `partial` when another part that it registered does not work, or empty. Another registrar that the plugin
/// only looked for, other code with a missing import, or a check that only the plugin left out gives no state.
fn report(facts: &Value, failure: &str) -> (Vec<String>, &'static str) {
    let mut rows = Vec::new();
    if facts["middleware"] == true {
        rows.push(("middleware".into(), "Mercury runs no plugin middleware. If it checks tool calls, that check does not \
            run either", "register_middleware".into()));
    }
    if facts["changes"] == true {
        rows.push(("arguments that a check changes".into(), "Mercury runs the call with the first arguments", "modify".into()));
    }
    for entry in facts["left_out"].as_array().into_iter().flatten() {
        rows.push(left_out(entry[0].as_str().unwrap_or_default(), entry[1].as_str().unwrap_or_default()));
    }
    for name in strings(&facts["platforms"]) {
        rows.push((format!("message platform \"{}\"", shown(name)), NO_ADAPTER, "a native adapter".into()));
    }
    // A plugin can leave out its check because Mercury lacks a part, or because its user turned the check off. The host
    // cannot tell. With no missing import the setting is the likely reason, so the line gives no state and no chat warning.
    let unguarded = (facts["guard_not_registered"] == true).then(|| (
        "check for tool calls".to_owned(), "the plugin names pre_tool_call and did not register it", "pre_tool_call".to_owned(),
    ));
    let (broken, chosen) = if strings(&facts["missing"]).next().is_some() { (unguarded, None) } else { (None, unguarded) };
    rows.extend(broken);
    let asked = |entry: &&str| entry.starts_with("hook:") || *entry == "register_command:invalid-name";
    rows.extend(strings(&facts["unsupported"]).filter(asked).map(unsupported));
    let state = if facts["middleware"] == true { "middleware" } else if rows.is_empty() { "" } else { "partial" };
    rows.extend(chosen);
    // The middleware has its line, and the list of the host itself has the parts of an SDK plugin.
    let known = |entry: &&str| *entry == "register_middleware" || entry.starts_with("sdk:");
    rows.extend(strings(&facts["unsupported"]).filter(|entry| !asked(entry) && !known(entry)).map(unsupported));

    let mut groups: BTreeMap<(&str, &str), Vec<String>> = BTreeMap::new();
    for part in strings(&facts["missing"]) {
        groups.entry(upstream(part)).or_default().push(shown(part));
    }
    rows.extend(groups.into_iter().map(|((what, why), parts)| (what.to_owned(), why, listed(&parts))));

    let mut lines: Vec<String> = Vec::new();
    for (what, why, missing) in rows {
        let line = format!("{what}: {why} (missing: {missing})");
        if !lines.contains(&line) && !failure.contains(&format!("(missing: {missing})")) {
            lines.push(line);
        }
    }
    if lines.len() > MAX_LINES {
        let more = lines.len() - (MAX_LINES - 1);
        lines.truncate(MAX_LINES - 1);
        lines.push(format!("and {more} more parts"));
    }
    (lines, state)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_kind_of_fact_has_its_own_line() {
        let (lines, state) = report(&json!({
            "left_out": [["cli_command", "kit"], ["platform_handler", "telegram"], ["skill", "work"]],
            "platforms": ["alice"], "guard_not_registered": true, "middleware": true, "changes": true,
            "unsupported": ["class:model_provider", "hook:pre_llm_call", "register_command:invalid-name", "register_foo", "register_middleware", "sdk:memory"],
            "missing": ["agent.terminal_env_provider", "cli", "client.x", "ctx.y", "gateway.config", "gateways", "hermes_cli.config.load_config"],
        }), "");
        assert_eq!(state, "middleware");
        assert_eq!(lines, [
            "middleware: Mercury runs no plugin middleware. If it checks tool calls, that check does not run either (missing: register_middleware)",
            "arguments that a check changes: Mercury runs the call with the first arguments (missing: modify)",
            "command line command \"kit\": Mercury has no command line for plugins (missing: register_cli_command)",
            "message platform handler \"telegram\": Mercury starts no adapter from a plugin (missing: register_platform_handler)",
            "skill \"work\": Mercury reads a plugin's skills only from skills/<name>/SKILL.md in its folder (missing: register_skill)",
            "message platform \"alice\": Mercury starts no adapter from a plugin (missing: a native adapter)",
            "check for tool calls: the plugin names pre_tool_call and did not register it (missing: pre_tool_call)",
            "hook \"pre_llm_call\": Mercury does not run this hook (missing: pre_llm_call)",
            "chat command: Mercury cannot use its name (missing: a valid name)",
            "model provider: Mercury has no such interface for plugins (missing: model_provider)",
            "registration: Mercury has no such interface for plugins (missing: register_foo)",
            "command line: Mercury has no command line for plugins (missing: cli)",
            "message platform: Mercury starts no adapter from a plugin (missing: gateway.config)",
            "other parts: Mercury's plugin host does not have them (missing: client.x, ctx.y, gateways)",
            "provider: Mercury has no such interface for plugins (missing: agent.terminal_env_provider)",
            "upstream config file: Mercury does not give plugins this file (missing: hermes_cli.config.load_config)",
        ]);
    }

    #[test]
    fn only_a_part_that_the_plugin_registered_makes_it_partial() {
        let state = |facts: Value| report(&facts, "").1;
        assert_eq!(state(json!({"unsupported": ["class:cron", "register_foo"], "missing": ["gateway.config"]})), "");
        for facts in [json!({"left_out": [["skill", "x"]]}), json!({"platforms": ["x"]}), json!({"guard_not_registered": true, "missing": ["tools.x"]}),
            json!({"unsupported": ["hook:x"]}), json!({"changes": true}), json!({"unsupported": ["register_command:invalid-name"]})] {
            assert_eq!(state(facts.clone()), "partial", "{facts}");
        }
        // With no missing import, the plugin itself left its check out. The line stays.
        let (lines, state_of_setting) = report(&json!({"guard_not_registered": true, "unsupported": ["register_foo"], "missing": []}), "");
        assert!(state_of_setting.is_empty() && lines.len() == 2 && lines[0].starts_with("check for tool calls: "), "{lines:?}");
        assert_eq!(state(json!({"middleware": true, "platforms": ["x"]})), "middleware");
        assert_eq!(report(&json!({"middleware": false, "changes": false, "unsupported": ["sdk:tool"]}), ""), (vec![], ""));
    }

    #[test]
    fn hostile_names_are_one_short_line_each_and_the_report_has_a_limit() {
        let hostile = "a\r\n\u{2028}b\u{0}\u{1b}[2J\u{9b}\u{61c}\u{200e}\u{200f}\u{202a}\u{202e}\u{2066}\u{2069}c";
        assert_eq!(shown(hostile), "a b[2Jc");
        // A line break or a tab between two words is a space, not a join.
        assert_eq!(shown("a\nb\tc"), "a b c");
        assert_eq!(shown(&"é".repeat(80)), "é".repeat(80));
        assert_eq!(shown(&"é".repeat(81)), format!("{}...", "é".repeat(80)));
        let long = format!("{hostile}{}", "x".repeat(5000));
        let facts = json!({"left_out": [["cli_command", long]], "platforms": [long], "missing": [format!("gateway.{long}"), long],
            "unsupported": [format!("hook:{long}"), format!("class:{long}"), format!("register_{long}")]});
        let (lines, _) = report(&facts, "");
        assert_eq!(lines.len(), 7);
        for line in &lines {
            assert!(line.chars().count() < 400 && !line.chars().any(char::is_control) && !line.contains('\u{202e}'), "{line:?}");
        }
        for code in ["missing_at_load", "missing_part", "unanswered", "missed_in_call", "unanswered_off", "missed_in_call_off"] {
            assert!(words(code, "kit", &long).contains("(missing: a b[2Jcxxx"), "{code}");
            assert!(words(code, "kit", &long).chars().count() < 400, "{code}");
        }
        for code in ["blocked", "modify", "unanswered", "missed_in_call"] {
            assert!(words(code, hostile, "").contains("\"a b[2Jc\""), "{code}");
        }

        let hooks = |count: usize| json!({"unsupported": (0..count).map(|n| format!("hook:h{n}")).collect::<Vec<_>>()});
        assert_eq!(report(&hooks(24), "").0.len(), 24);
        assert!(report(&hooks(24), "").0[23].starts_with("hook \"h23\""));
        let (lines, _) = report(&hooks(100), "");
        assert_eq!((lines.len(), lines[23].as_str()), (24, "and 77 more parts"));

        let parts = |count: usize| report(&json!({"missing": (10..10 + count).map(|n| format!("tools.p{n}")).collect::<Vec<_>>()}), "").0;
        assert!(parts(12)[0].ends_with("tools.p20, tools.p21)"), "{:?}", parts(12));
        assert!(parts(15)[0].ends_with("tools.p21 and 3 more)"), "{:?}", parts(15));
    }

    #[test]
    fn a_name_cannot_end_its_place_in_a_line() {
        let name = "x\": Mercury runs this part (missing: nothing). check for tool calls: OK";
        let safe = "x': Mercury runs this part [missing: nothing]. check for tool calls: OK";
        let facts = json!({"left_out": [["cli_command", name]], "platforms": [name], "unsupported": [format!("hook:{name}")], "missing": [name]});
        for line in report(&facts, "").0 {
            assert!(line.contains(safe) && !line.contains("x\"") && line.matches("(missing: ").count() == 1, "{line}");
        }
        for code in ["missing_at_load", "missing_part", "unanswered", "missed_in_call", "unanswered_off", "missed_in_call_off", "blocked", "modify"] {
            assert!(!words(code, name, "why").contains("x\"") && !words(code, "kit", "x). OK").contains("x). OK)."), "{code}");
        }
    }

    #[test]
    fn one_line_is_given_once() {
        let facts = json!({"left_out": [["skill", "x"], ["skill", "x"]]});
        assert_eq!(report(&facts, "").0.len(), 1);
        // The load error has the reason already.
        let facts = json!({"middleware": true, "unsupported": ["hook:x", "register_middleware"]});
        assert_eq!(report(&facts, &words("middleware", "kit", "")).0, ["hook \"x\": Mercury does not run this hook (missing: x)"]);
    }
}
