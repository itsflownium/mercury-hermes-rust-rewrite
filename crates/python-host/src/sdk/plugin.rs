//! `Plugin`: the declaration that an SDK plugin exports. It keeps what the plugin declares, and `activation.rs`
//! starts it. The unchanged upstream `tools.py` reads each function signature. The checks here are those of the
//! upstream `plugin.py`. A CLI command and a memory factory are only kept for the list of `reader.rs`, without a check.

use super::parts::{self, Body, Field, Run, field, method, refused_members};
use super::{GUARD_DECLARED, attribute, full_name};
use pyo3::exceptions::{PyTypeError, PyValueError};
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyList, PyString, PyTuple};
use std::sync::atomic::Ordering;

/// The declarations that a plugin keeps in the order of their declaration. Its tools are in `_tools`, by name.
const LISTS: [&str; 4] = ["_subscriptions", "_commands", "_memory", "_functions"];

fn argument<'py>(arguments: &Bound<'py, PyDict>, name: &str) -> PyResult<Bound<'py, PyAny>> {
    arguments.as_any().get_item(name)
}

/// The function name and the parameters of a callback, with evaluated annotations.
fn parameters<'py>(callback: &Bound<'py, PyAny>) -> PyResult<(String, Vec<Bound<'py, PyAny>>)> {
    attribute(callback.py(), "tools", "parameters")?
        .call1((callback,))?
        .extract()
}

fn is_positional(parameter: &Bound<'_, PyAny>) -> PyResult<bool> {
    let kind = parameter.getattr("kind")?;
    Ok(kind.eq(parameter.getattr("POSITIONAL_ONLY")?)?
        || kind.eq(parameter.getattr("POSITIONAL_OR_KEYWORD")?)?)
}

fn is_untyped(parameter: &Bound<'_, PyAny>) -> PyResult<bool> {
    Ok(parameter
        .getattr("annotation")?
        .is(&parameter.getattr("empty")?))
}

/// Text with a character that is not a space.
fn is_name(value: &Bound<'_, PyAny>) -> PyResult<bool> {
    Ok(value.is_instance_of::<PyString>() && !value.call_method0("strip")?.is_empty()?)
}

fn start<'py>(arguments: &Bound<'py, PyDict>) -> PyResult<Bound<'py, PyAny>> {
    let (py, plugin) = (arguments.py(), argument(arguments, "self")?);
    plugin.setattr("_tools", PyDict::new(py))?;
    plugin.setattr("_setup", py.None())?;
    for list in LISTS {
        plugin.setattr(list, PyList::empty(py))?;
    }
    Ok(py.None().into_bound(py))
}

/// Add a declared function to a list of the plugin. `_functions` has each one: such a function is a part of the plugin,
/// also when the module gives it the name `register`.
fn keep(arguments: &Bound<'_, PyDict>, list: &str, function: &Bound<'_, PyAny>) -> PyResult<()> {
    let functions = argument(arguments, "self")?.getattr(list)?;
    functions.call_method1("append", (function,)).map(drop)
}

fn tools<'py>(arguments: &Bound<'py, PyDict>) -> PyResult<Bound<'py, PyAny>> {
    let tools = argument(arguments, "self")?
        .getattr("_tools")?
        .cast_into::<PyDict>()?;
    Ok(tools.values().to_tuple().into_any())
}

fn subscriptions<'py>(arguments: &Bound<'py, PyDict>) -> PyResult<Bound<'py, PyAny>> {
    let subscriptions = argument(arguments, "self")?
        .getattr("_subscriptions")?
        .cast_into::<PyList>()?;
    Ok(subscriptions.to_tuple().into_any())
}

fn initializer<'py>(arguments: &Bound<'py, PyDict>) -> PyResult<Bound<'py, PyAny>> {
    argument(arguments, "self")?.getattr("_setup")
}

fn setup<'py>(arguments: &Bound<'py, PyDict>) -> PyResult<Bound<'py, PyAny>> {
    let (plugin, callback) = (argument(arguments, "self")?, argument(arguments, "fn")?);
    if !plugin.getattr("_setup")?.is_none() {
        return Err(PyValueError::new_err(
            "Only one setup function is allowed per plugin",
        ));
    }
    let (name, fields) = parameters(&callback)?;
    let refuse = |problem: &str| Err(PyTypeError::new_err(format!("{name}: setup {problem}")));
    let [context] = fields.as_slice() else {
        return refuse("expects (ctx: SetupContext)");
    };
    let kind = attribute(plugin.py(), "services", "SetupContext")?;
    if !is_untyped(context)? && !context.getattr("annotation")?.eq(kind)? {
        return refuse("expects (ctx: SetupContext)");
    }
    if !is_positional(context)? {
        return refuse("expects one positional context");
    }
    plugin.setattr("_setup", &callback)?;
    keep(arguments, "_functions", &callback)?;
    Ok(callback)
}

/// Copy the declarations of a feature group, as upstream. Only the root plugin owns setup.
fn include<'py>(arguments: &Bound<'py, PyDict>) -> PyResult<Bound<'py, PyAny>> {
    let (plugin, group) = (argument(arguments, "self")?, argument(arguments, "group")?);
    if group.is(&plugin) || !group.getattr("_setup")?.is_none() {
        return Err(PyValueError::new_err(
            "Include a separate feature group without setup",
        ));
    }
    let tools = plugin.getattr("_tools")?.cast_into::<PyDict>()?;
    let added = group.getattr("_tools")?.cast_into::<PyDict>()?;
    let duplicates = PyList::empty(arguments.py());
    for name in added.keys() {
        if tools.contains(&name)? {
            duplicates.append(name)?;
        }
    }
    if !duplicates.is_empty() {
        duplicates.sort()?;
        let message = format!("Duplicate tools: {duplicates}");
        return Err(PyValueError::new_err(message));
    }
    tools.update(added.as_mapping())?;
    for list in LISTS {
        let part = group.getattr(list)?;
        plugin.getattr(list)?.call_method1("extend", (part,))?;
    }
    Ok(arguments.py().None().into_bound(arguments.py()))
}

/// What `Plugin.tool(...)` and `Plugin.on(...)` return: it declares a function and gives it back.
#[pyclass(frozen)]
struct Decorator {
    arguments: Py<PyDict>,
    declare: for<'py> fn(&Bound<'py, PyDict>, &Bound<'py, PyAny>) -> PyResult<()>,
}

#[pymethods]
impl Decorator {
    fn __call__<'py>(&self, callback: Bound<'py, PyAny>) -> PyResult<Bound<'py, PyAny>> {
        (self.declare)(self.arguments.bind(callback.py()), &callback)?;
        Ok(callback)
    }
}

fn check_toolset(toolset: &Bound<'_, PyAny>) -> PyResult<()> {
    if toolset.is_none() || is_name(toolset)? {
        return Ok(());
    }
    Err(PyValueError::new_err("toolset must be a nonempty name"))
}

/// The summary without outer spaces. It is empty, or it has one line.
fn check_summary<'py>(summary: &Bound<'py, PyAny>) -> PyResult<Bound<'py, PyAny>> {
    if summary.is_instance_of::<PyString>() {
        let text = summary.call_method0("strip")?;
        if summary.is_empty()? || text.call_method0("splitlines")?.len()? == 1 {
            return Ok(text);
        }
    }
    Err(PyValueError::new_err(
        "summary must be a single line of text",
    ))
}

fn check_environment(names: &Bound<'_, PyAny>) -> PyResult<()> {
    let refused = || PyTypeError::new_err("requires_env must be a tuple of environment names");
    for name in names.cast::<PyTuple>().map_err(|_| refused())? {
        if !is_name(&name)? {
            return Err(refused());
        }
    }
    Ok(())
}

/// Check the options of a tool, and put `available` and `summary` in the form that `declare_tool` takes.
fn check_options(options: &Bound<'_, PyDict>) -> PyResult<()> {
    let available = argument(options, "available")?;
    if !available.is_none() {
        let check = attribute(options.py(), "tools", "availability_check")?;
        options.set_item("available", check.call1((available,))?)?;
    }
    check_toolset(&argument(options, "toolset")?)?;
    options.set_item("summary", check_summary(&argument(options, "summary")?)?)?;
    if !argument(options, "emoji")?.is_instance_of::<PyString>() {
        return Err(PyTypeError::new_err("emoji must be a string"));
    }
    check_environment(&argument(options, "requires_env")?)
}

fn tool<'py>(arguments: &Bound<'py, PyDict>) -> PyResult<Bound<'py, PyAny>> {
    check_options(arguments)?;
    let decorator = Bound::new(
        arguments.py(),
        Decorator {
            arguments: arguments.clone().unbind(),
            declare: add_tool,
        },
    )?;
    let callback = argument(arguments, "fn")?;
    if callback.is_none() {
        Ok(decorator.into_any())
    } else {
        decorator.call1((callback,))
    }
}

fn add_tool(options: &Bound<'_, PyDict>, callback: &Bound<'_, PyAny>) -> PyResult<()> {
    let positional =
        ["available", "toolset", "emoji", "requires_env"].map(|name| argument(options, name));
    let mut declared = vec![callback.clone()];
    for value in positional {
        declared.push(value?);
    }
    let summary = PyDict::new(options.py());
    summary.set_item("summary", argument(options, "summary")?)?;
    let tool = attribute(options.py(), "tools", "declare_tool")?
        .call(PyTuple::new(options.py(), declared)?, Some(&summary))?;
    let (name, tools) = (
        tool.getattr("name")?,
        argument(options, "self")?.getattr("_tools")?,
    );
    if tools.contains(&name)? {
        return Err(PyValueError::new_err(format!("Duplicate tool: {name}")));
    }
    tools.set_item(name, tool)?;
    // As in the upstream `Plugin.owns`: the check that `availability_check` or a decorator wraps counts too.
    let check = argument(options, "available")?;
    if let Some(wrapped) = check.getattr_opt("__wrapped__")? {
        keep(options, "_functions", &wrapped)?;
    }
    keep(options, "_functions", &check)?;
    keep(options, "_functions", callback)
}

fn cli_command<'py>(arguments: &Bound<'py, PyDict>) -> PyResult<Bound<'py, PyAny>> {
    let decorator = Decorator {
        arguments: arguments.clone().unbind(),
        declare: add_command,
    };
    Ok(Bound::new(arguments.py(), decorator)?.into_any())
}

fn add_command(arguments: &Bound<'_, PyDict>, callback: &Bound<'_, PyAny>) -> PyResult<()> {
    keep(arguments, "_commands", callback)?;
    keep(arguments, "_functions", callback)
}

fn memory<'py>(arguments: &Bound<'py, PyDict>) -> PyResult<Bound<'py, PyAny>> {
    let factory = argument(arguments, "factory")?;
    keep(arguments, "_memory", &factory)?;
    keep(arguments, "_functions", &factory)?;
    Ok(arguments.py().None().into_bound(arguments.py()))
}

fn on<'py>(arguments: &Bound<'py, PyDict>) -> PyResult<Bound<'py, PyAny>> {
    let py = arguments.py();
    if !argument(arguments, "event")?.is_instance(&attribute(py, "hooks", "Hook")?)? {
        return Err(PyTypeError::new_err(
            "Select a hook from a domain, such as model.output",
        ));
    }
    // The one offered hook is a check of tool calls. It counts from here, also when the declaration then fails.
    GUARD_DECLARED.store(true, Ordering::Relaxed);
    // `model.output` is not offered, so no hook can hold the stream.
    if argument(arguments, "hold_stream")?.is_truthy()? {
        return Err(PyValueError::new_err(
            "Only model.output can hold the stream",
        ));
    }
    Ok(Bound::new(
        py,
        Decorator {
            arguments: arguments.clone().unbind(),
            declare: subscribe,
        },
    )?
    .into_any())
}

/// Whether a handler takes `(ctx: HookContext, event: <the hook's event>)`, with or without the types.
fn fits(fields: &[Bound<'_, PyAny>], event: &Bound<'_, PyAny>) -> PyResult<bool> {
    let expected = [&attribute(event.py(), "invocation", "HookContext")?, event];
    if fields.len() != expected.len() {
        return Ok(false);
    }
    for (field, kind) in fields.iter().zip(expected) {
        let typed = is_untyped(field)? || field.getattr("annotation")?.eq(kind)?;
        if !typed || !is_positional(field)? {
            return Ok(false);
        }
    }
    Ok(true)
}

fn subscribe(arguments: &Bound<'_, PyDict>, callback: &Bound<'_, PyAny>) -> PyResult<()> {
    let (name, fields) = parameters(callback)?;
    let hook = argument(arguments, "event")?;
    let event = hook.getattr("event")?;
    if !fits(&fields, &event)? {
        let event = event.getattr("__name__")?;
        return Err(PyTypeError::new_err(format!(
            "{name}: expected (ctx: HookContext, event: {event})"
        )));
    }
    let hold_stream = argument(arguments, "hold_stream")?;
    let subscription = attribute(arguments.py(), "plugin", "Subscription")?.call1((
        hook,
        callback,
        hold_stream,
    ))?;
    let subscriptions = argument(arguments, "self")?.getattr("_subscriptions")?;
    subscriptions.call_method1("append", (subscription,))?;
    keep(arguments, "_functions", callback)
}

/// The result of `Plugin.cli_command`: it takes the handler of the command and gives it back.
fn command_decorator() -> String {
    let value = "str | int | float | bool | tuple[str | int | float | bool, ...] | None";
    let handler = format!("Callable[[CliContext, Mapping[str, {value}]], str | CliResult | None]");
    format!("Callable[[{handler}], {handler}]")
}

/// The class `Plugin`. Its other public members are refused.
pub fn class<'py>(scope: &Bound<'py, PyDict>) -> PyResult<Bound<'py, PyAny>> {
    let own = || field("self", "");
    let available = "Callable[[], bool] | Callable[[Services], bool] | None";
    let methods: [(&str, Vec<Field>, &str, Run); 6] = [
        ("__init__", vec![own()], "None", start),
        (
            "include",
            vec![own(), field("group", "'Plugin'")],
            "None",
            include,
        ),
        ("setup", vec![own(), field("fn", "_Setup")], "_Setup", setup),
        (
            "tool",
            vec![
                own(),
                field("fn", "_F | None").or("None"),
                field("available", available).or("None").keyword(),
                field("toolset", "str | None").or("None").keyword(),
                field("summary", "str").or("''").keyword(),
                field("emoji", "str").or("''").keyword(),
                field("requires_env", "tuple[str, ...]").or("()").keyword(),
            ],
            "Callable[..., object]",
            tool,
        ),
        (
            "on",
            vec![
                own(),
                field("event", "Hook[object, object]"),
                field("hold_stream", "bool").or("False").keyword(),
            ],
            "Callable[..., object]",
            on,
        ),
        (
            "memory",
            vec![own(), field("factory", "Callable[[], 'MemoryProvider']")],
            "None",
            memory,
        ),
    ];
    let properties: [(&str, Run); 3] = [
        ("initializer", initializer),
        ("tools", tools),
        ("subscriptions", subscriptions),
    ];
    let namespace = refused_members(scope.py(), "plugin", "Plugin")?;
    for (name, parameters, result, run) in methods {
        let function = method(scope, name, &parameters, result, Body::Run(run))?;
        namespace.set_item(name, function)?;
    }
    // The types in this signature are names of the module `commands`.
    let commands = scope.py().import(full_name("commands"))?.dict();
    let parameters = [
        own(),
        field("name", "str"),
        field("description", "str").or("''"),
        field("arguments", "tuple[CliArgument, ...]")
            .or("()")
            .keyword(),
    ];
    let result = command_decorator();
    let function = method(
        &commands,
        "cli_command",
        &parameters,
        &result,
        Body::Run(cli_command),
    )?;
    namespace.set_item("cli_command", function)?;
    let property = scope.py().import("builtins")?.getattr("property")?;
    for (name, read) in properties {
        let getter = method(scope, name, &[own()], "object", Body::Run(read))?;
        namespace.set_item(name, property.call1((getter,))?)?;
    }
    parts::class("Plugin", "plugin", namespace)
}
