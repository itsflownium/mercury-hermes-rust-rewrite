//! How the host starts an SDK plugin: it runs the `setup` function, and then it registers each tool with its own
//! `register_tool`, with a handler and an availability check that do what those of the upstream agent do. Behaviour,
//! order and texts follow the upstream `plugin_sdk/activation.py` (MIT, Copyright (c) 2025 Nous Research, see
//! `LICENSE-UPSTREAM-AGENT`).

use super::{attribute, load_fault, reader};
use pyo3::prelude::*;
use pyo3::types::{PyBool, PyDict, PyString};
use std::cell::RefCell;

thread_local! {
    /// The parts that the availability check which runs on this thread asked for and did not get.
    static CHECK_MISSED: RefCell<Option<Vec<String>>> = const { RefCell::new(None) };
}

/// Keep a part for the availability check of this thread, when one runs.
pub fn missed_by_a_check(part: &str) {
    CHECK_MISSED.with_borrow_mut(|missed| {
        if let Some(missed) = missed {
            missed.push(format!("sdk:{part}"));
        }
    });
}

/// JSON as the agent writes it: no `NaN`, and letters outside ASCII stay.
fn to_json<'py>(value: &Bound<'py, PyAny>) -> PyResult<Bound<'py, PyAny>> {
    let options = PyDict::new(value.py());
    options.set_item("allow_nan", false)?;
    options.set_item("ensure_ascii", false)?;
    value
        .py()
        .import("json")?
        .call_method("dumps", (value,), Some(&options))
}

/// The handler of one tool. The host gives it the arguments of the model and the data of the call.
#[pyclass(frozen)]
pub struct ToolHandler {
    tool: Py<PyAny>,
    services: Py<PyAny>,
}

#[pymethods]
impl ToolHandler {
    fn __call__<'py>(
        &self,
        arguments: &Bound<'py, PyAny>,
        session_id: &Bound<'py, PyAny>,
        task_id: &Bound<'py, PyAny>,
        interrupted: &Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let py = arguments.py();
        let tool = self.tool.bind(py);
        let values = match tool.call_method1("parse", (arguments,)) {
            Err(error) if error.matches(py, attribute(py, "tools", "ArgumentError")?)? => {
                let refused = PyDict::new(py);
                let reason = format!("{} The tool was NOT invoked.", error.value(py).str()?);
                refused.set_item("error", reason)?;
                refused.set_item("error_type", "invalid_arguments")?;
                return to_json(&refused);
            }
            values => values?,
        };
        let options = PyDict::new(py);
        options.set_item("task_id", task_id)?;
        options.set_item("_interrupted", interrupted)?;
        options.set_item("_services", &self.services)?;
        let call = attribute(py, "invocation", "ToolCall")?.call((session_id,), Some(&options))?;
        let result = tool.call_method1("run", (call, values))?;
        if result.is_instance_of::<PyString>() {
            return Ok(result);
        }
        if result.is_instance(&attribute(py, "tools", "ToolError")?)? {
            // `ToolError` itself refuses an `error` among its details.
            let failed = PyDict::new(py);
            failed.set_item("error", result.getattr("message")?)?;
            failed.call_method1("update", (result.getattr("details")?,))?;
            return to_json(&failed);
        }
        to_json(&result)
    }
}

/// The availability check of one tool. Only `True` shows the tool. A part that the check asks for and does not get
/// goes to the report, also when the check hides the error.
#[pyclass(frozen)]
struct Availability {
    check: Py<PyAny>,
    services: Py<PyAny>,
    unsupported: Py<PyAny>,
}

#[pymethods]
impl Availability {
    fn __call__(&self, py: Python<'_>) -> PyResult<bool> {
        let outer = CHECK_MISSED.replace(Some(Vec::new()));
        let answer = self.check.bind(py).call1((&self.services,));
        for part in CHECK_MISSED.replace(outer).into_iter().flatten() {
            self.unsupported.bind(py).call_method1("add", (part,))?;
        }
        let answer = answer?;
        Ok(answer.is_instance_of::<PyBool>() && answer.is_truthy()?)
    }
}

/// Give the host's Python code what it needs to start an SDK plugin.
pub fn export(module: &Bound<'_, PyModule>) -> PyResult<()> {
    module.add_function(wrap_pyfunction!(start_plugin, module)?)?;
    module.add_class::<ToolHandler>()
}

/// Run the `setup` function. The unload runs the functions from last to first: the one that `setup` returns, then
/// those of `on_cleanup`, then the end of the tasks.
fn run_setup(
    host: &Bound<'_, PyAny>,
    setup: &Bound<'_, PyAny>,
    tasks: &Bound<'_, PyAny>,
    services: &Bound<'_, PyAny>,
) -> PyResult<()> {
    let on_unload = host.getattr("on_unload")?;
    on_unload.call1((tasks.getattr("close")?,))?;
    let (plugin_id, spawn) = (host.getattr("plugin_id")?, tasks.getattr("spawn")?);
    let context = attribute(host.py(), "services", "SetupContext")?.call1((
        plugin_id, services, &on_unload, spawn,
    ))?;
    let cleanup = setup.call1((context,))?;
    if !cleanup.is_none() {
        on_unload.call1((cleanup,))?;
    }
    Ok(())
}

/// Run `setup`, then register each tool. The caller makes sure first that the plugin is not refused, because both
/// run code of the plugin: the schema of a tool can do that too.
#[pyfunction]
fn start_plugin(
    host: &Bound<'_, PyAny>,
    plugin: &Bound<'_, PyAny>,
    tasks: &Bound<'_, PyAny>,
) -> PyResult<()> {
    let py = host.py();
    let services = attribute(py, "services", "Services")?.call_method0("_stand_ins")?;
    let setup = plugin.getattr("_setup")?;
    if !setup.is_none() {
        run_setup(host, &setup, tasks, &services)?;
        // `setup` can declare a guard or miss a part. Then the host refuses the plugin, and no more of its code starts.
        if load_fault().is_some() {
            return Ok(());
        }
        let parts = reader::listed_parts(plugin)?;
        host.getattr("_unsupported")?
            .call_method1("update", (parts,))?;
    }
    for tool in plugin.getattr("tools")?.try_iter()? {
        let tool = tool?;
        let check = tool.getattr("available")?;
        let check = if check.is_none() {
            None
        } else {
            let available = Availability {
                check: check.unbind(),
                services: services.clone().unbind(),
                unsupported: host.getattr("_unsupported")?.unbind(),
            };
            Some(Bound::new(py, available)?)
        };
        // No `requires_env`: in an SDK plugin it only describes the tool, and it does not hide it.
        let options = PyDict::new(py);
        options.set_item("check_fn", check)?;
        let handler = ToolHandler {
            tool: tool.clone().unbind(),
            services: services.clone().unbind(),
        };
        host.call_method(
            "register_tool",
            (
                tool.getattr("name")?,
                tool.getattr("toolset")?,
                tool.getattr("schema")?,
                handler,
            ),
            Some(&options),
        )?;
    }
    Ok(())
}
