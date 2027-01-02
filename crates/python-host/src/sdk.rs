//! The plugin SDK of the upstream agent, as far as Mercury offers it: the parts that a plugin with one
//! tool and one `tool.before_call` guard imports. A plugin and its worker processes get the package from
//! here, never from a folder. [`parts`] builds the types, and `sdk/tools.py` is the unchanged upstream file.
//!
//! `sdk/surface.json` records every public name of the pinned SDK (`scripts/plugin-sdk-surface.py` makes
//! it). A recorded name that [`parts::OFFERED`] lacks is refused by name. Declarations and messages follow
//! the upstream SDK (MIT, Copyright (c) 2025 Nous Research, see `LICENSE-UPSTREAM-AGENT`).

mod activation;
mod parts;
mod plugin;
mod reader;

use pyo3::exceptions::{
    PyAttributeError, PyException, PyImportError, PyModuleNotFoundError, PyValueError,
};
use pyo3::prelude::*;
use pyo3::sync::PyOnceLock;
use pyo3::types::{PyDict, PyList, PySet, PyTuple};
use pyo3::{PyTypeInfo, create_exception};
use serde_json::Value;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};

/// The package that a plugin imports. All other code here names SDK modules relative to it.
const PACKAGE: &str = "hermes_sdk";
const TOOLS: &str = include_str!("sdk/tools.py");
const SURFACE: &str = include_str!("sdk/surface.json");

const GUARD_NOT_RUN: &str = "This plugin checks tool calls with the plugin SDK, and Mercury does not run such a check yet.";
const NOTHING_DECLARED: &str =
    "This plugin uses the plugin SDK, but it declares nothing that Mercury can run or list.";

/// Sentences about parts that the plugin asked for and did not get. Nothing clears them: the plugin can hide the error
/// and remember it, and only the plugin knows if its check of tool calls is then weaker.
struct Missed {
    last: Option<String>,
    /// The last one that a check of tool calls asked for.
    in_check: Option<String>,
}

static MISSED: Mutex<Missed> = Mutex::new(Missed {
    last: None,
    in_check: None,
});
/// Whether the plugin declared a check of tool calls with the SDK. Mercury does not run it yet.
static GUARD_DECLARED: AtomicBool = AtomicBool::new(false);
/// Whether the plugin asked for the SDK, also when it got nothing.
static ASKED: AtomicBool = AtomicBool::new(false);
/// Whether a check of tool calls runs now. The host runs one at a time, and tool calls beside it.
static CHECK_RUNS: AtomicBool = AtomicBool::new(false);

/// What the running code belongs to: `True` for a check of tool calls, `None` for a background task that `setup`
/// started, `False` for other work of the host. A task inherits it. A thread that the plugin starts does not, so it has
/// no value.
fn in_check(py: Python<'_>) -> PyResult<&Bound<'_, PyAny>> {
    static IN_CHECK: PyOnceLock<Py<PyAny>> = PyOnceLock::new();
    let make = || {
        let kind = py.import("contextvars")?.getattr("ContextVar")?;
        kind.call1(("mercury_in_check",)).map(Bound::unbind)
    };
    Ok(IN_CHECK.get_or_try_init(py, make)?.bind(py))
}

/// Say what the code from here on belongs to.
#[pyfunction]
#[pyo3(signature = (check))]
fn enter_check(py: Python<'_>, check: Option<bool>) -> PyResult<()> {
    in_check(py)?.call_method1("set", (check,)).map(drop)
}

/// The context of one check of tool calls: a part that the plugin misses in it counts against the check.
#[pyclass(frozen)]
struct ToolCheck;

#[pymethods]
impl ToolCheck {
    #[new]
    fn new() -> Self {
        Self
    }

    fn __enter__(&self, py: Python<'_>) -> PyResult<()> {
        CHECK_RUNS.store(true, Ordering::Relaxed);
        enter_check(py, Some(true))
    }

    #[pyo3(signature = (*_error))]
    fn __exit__(&self, py: Python<'_>, _error: &Bound<'_, PyTuple>) -> PyResult<()> {
        CHECK_RUNS.store(false, Ordering::Relaxed);
        enter_check(py, Some(false))
    }
}

/// Whether a check asks, or `None` for a background task. A thread without a value can be one that the running check
/// waits for.
fn a_check_asks(py: Python<'_>) -> PyResult<Option<bool>> {
    let unset = CHECK_RUNS.load(Ordering::Relaxed);
    in_check(py)?.call_method1("get", (unset,))?.extract()
}

/// Keep that the plugin did not get a part, and return the sentence. Only a part of the record has a name here.
fn miss(py: Python<'_>, part: Option<&str>) -> String {
    if let Some(part) = part {
        activation::missed_by_a_check(part);
    }
    let sentence = part.map_or_else(
        || "This plugin asked for a part of the plugin SDK that Mercury does not offer".into(),
        |part| format!("SDK part {part} is not offered by Mercury"),
    );
    // Without an answer, the check is the safe one. In a background task only the task fails, so that the result of
    // the start does not depend on time.
    let Some(check) = a_check_asks(py).unwrap_or(Some(true)) else {
        return sentence;
    };
    let mut missed = missed();
    missed.last = Some(sentence.clone());
    if check {
        missed.in_check = Some(sentence.clone());
    }
    sentence
}

fn missed() -> MutexGuard<'static, Missed> {
    MISSED.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Whether the plugin asked for the SDK. If it then does not load, it can have a check of tool calls that the host
/// never saw. A host without the SDK can load the same plugin with its check.
#[pyfunction]
fn asked_for_sdk() -> bool {
    ASKED.load(Ordering::Relaxed)
}

/// Why Mercury does not use a plugin that has just loaded, or `None`.
#[pyfunction]
fn load_fault() -> Option<String> {
    if GUARD_DECLARED.load(Ordering::Relaxed) {
        return Some(GUARD_NOT_RUN.into());
    }
    missed().last.clone()
}

/// What a check of tool calls did not get since the plugin started, or `None`.
#[pyfunction]
pub fn check_fault() -> Option<String> {
    missed().in_check.clone()
}

/// Whether a hook answers with an action of the SDK, or with a subclass of one.
#[pyfunction]
fn is_action(answer: &Bound<'_, PyAny>) -> PyResult<bool> {
    let actions = full_name("actions");
    for kind in answer.get_type().mro() {
        if kind.getattr("__module__")?.eq(&actions)? {
            return Ok(true);
        }
    }
    Ok(false)
}

// `from x import y` hides an `AttributeError`, so it gets an `ImportError`. Each other use of a refused part gets
// an `AttributeError`, so that a plugin can use `hasattr` and a default.
create_exception!(mercury_plugin_sdk, RefusedName, PyImportError);
create_exception!(mercury_plugin_sdk, RefusedMember, PyAttributeError);
// The module declares an SDK plugin with no part that Mercury can start or list.
create_exception!(mercury_plugin_sdk, NotRun, PyException);

/// The error for a part that Mercury does not offer.
fn refusal<E: PyTypeInfo>(py: Python<'_>, part: &str) -> PyErr {
    PyErr::new::<E, _>(miss(py, Some(part)))
}

/// A part name as its owner and its last name. The owner of a name of the package is empty.
fn split(part: &str) -> (&str, &str) {
    part.rsplit_once('.').unwrap_or(("", part))
}

/// The host's own sentence when an activation stopped at the SDK, or `None`. It relays no text of the plugin.
#[pyfunction]
fn refusal_note(error: &Bound<'_, PyAny>) -> Option<String> {
    let (py, kind) = (error.py(), error.get_type());
    if kind.is(RefusedName::type_object(py)) || kind.is(RefusedMember::type_object(py)) {
        return missed().last.clone();
    }
    kind.is(NotRun::type_object(py))
        .then(|| load_fault().unwrap_or_else(|| NOTHING_DECLARED.into()))
}

/// The public names of the pinned SDK, by module. The package itself has an empty name.
fn surface(py: Python<'_>) -> PyResult<&'static Value> {
    static RECORD: PyOnceLock<Value> = PyOnceLock::new();
    let read =
        || serde_json::from_str(SURFACE).map_err(|error| PyValueError::new_err(error.to_string()));
    Ok(&RECORD.get_or_try_init(py, read)?["modules"])
}

fn full_name(module: &str) -> String {
    if module.is_empty() {
        PACKAGE.into()
    } else {
        format!("{PACKAGE}.{module}")
    }
}

/// The module name relative to the package, or `None` for a module of another package.
fn short_name(full: &str) -> Option<&str> {
    match full.strip_prefix(PACKAGE)? {
        "" => Some(""),
        inner => inner.strip_prefix('.'),
    }
}

/// The name of a part in messages: `commands.CliArgument`, or `CliArgument` for the package itself.
fn part_name(module: &str, name: &str) -> String {
    if module.is_empty() {
        name.into()
    } else {
        format!("{module}.{name}")
    }
}

fn attribute<'py>(py: Python<'py>, module: &str, name: &str) -> PyResult<Bound<'py, PyAny>> {
    py.import(full_name(module))?.getattr(name)
}

/// The SDK module that a recorded name comes from, or `None` when it is the module's own name.
fn origin(entry: &Value) -> Option<(&str, &str)> {
    entry.as_str()?.strip_prefix('=')?.rsplit_once('.')
}

/// Whether Mercury offers a recorded name. A name from another SDK module follows that module.
fn is_offered(modules: &Value, module: &str, name: &str) -> bool {
    match origin(&modules[module][name]) {
        Some((owner, original)) => is_offered(modules, owner, original),
        None => parts::OFFERED
            .iter()
            .any(|(owner, names)| *owner == module && names.contains(&name)),
    }
}

/// Finds the SDK before Python looks in a folder, so a copy in a plugin's packages cannot win.
#[pyclass(frozen)]
struct Finder;

#[pymethods]
impl Finder {
    #[pyo3(signature = (fullname, _path=None, _target=None))]
    fn find_spec<'py>(
        &self,
        py: Python<'py>,
        fullname: &str,
        _path: Option<&Bound<'py, PyAny>>,
        _target: Option<&Bound<'py, PyAny>>,
    ) -> PyResult<Option<Bound<'py, PyAny>>> {
        let Some(module) = short_name(fullname) else {
            return Ok(None);
        };
        ASKED.store(true, Ordering::Relaxed);
        let modules = surface(py)?;
        if modules.get(module).is_some() {
            let options = PyDict::new(py);
            options.set_item("is_package", module.is_empty())?;
            let loader = Loader {
                module: module.into(),
            };
            let kind = py.import("importlib.machinery")?.getattr("ModuleSpec")?;
            return kind.call((fullname, loader), Some(&options)).map(Some);
        }
        // `from module import name` asks for the name here when the module does not have it.
        let (owner, name) = split(module);
        if modules[owner].get(name).is_some() {
            return Err(refusal::<RefusedName>(py, module));
        }
        miss(py, None);
        // An error and not `None`: no other finder and no folder supplies a part of the package.
        let error = PyModuleNotFoundError::new_err(format!("No module named '{fullname}'"));
        error.value(py).setattr("name", fullname)?;
        Err(error)
    }
}

/// Builds one SDK module.
#[pyclass(frozen)]
struct Loader {
    module: String,
}

#[pymethods]
impl Loader {
    /// `None` lets Python make an ordinary module.
    fn create_module(&self, _spec: &Bound<'_, PyAny>) -> Option<Py<PyAny>> {
        None
    }

    fn exec_module(&self, module: &Bound<'_, PyModule>) -> PyResult<()> {
        let (py, scope, name) = (module.py(), module.dict(), self.module.as_str());
        let modules = surface(py)?;
        scope.set_item(
            "__getattr__",
            Missing {
                module: name.into(),
            },
        )?;
        let names = Names {
            module: name.into(),
            scope: scope.clone().unbind(),
        };
        scope.set_item("__dir__", names)?;
        let recorded = modules[name].as_object().into_iter().flatten();
        let (offered, refused): (Vec<_>, Vec<_>) =
            recorded.partition(|(part, _)| is_offered(modules, name, part));
        for (part, entry) in &offered {
            if let Some((owner, original)) = origin(entry) {
                scope.set_item(part, attribute(py, owner, original)?)?;
            }
        }
        // An empty search path: a folder supplies no submodule, and Python asks `Finder` for a missing name.
        scope.set_item("__path__", PyList::empty(py))?;
        parts::define(name, &scope)?;
        // `import *` must ask for the refused names too, or a check could miss one with no record. A module without a
        // refused name has no list, so `import *` gives each of its public names, as the upstream file does.
        if refused.is_empty() {
            return Ok(());
        }
        let names = offered.iter().chain(&refused);
        scope.set_item(
            "__all__",
            names.map(|(part, _)| part.as_str()).collect::<Vec<_>>(),
        )
    }
}

/// Upstream takes this class from its agent when a plugin asks for it. Mercury has its own class in that place, in a
/// host with a profile. Without a profile the name is refused, as each other name of this kind.
const MEMORY_PROVIDER: &str = "late agent.memory_provider.MemoryProvider";

fn memory_provider(py: Python<'_>) -> PyResult<Option<Bound<'_, PyAny>>> {
    let modules = py.import("sys")?.getattr("modules")?;
    let agent = modules.call_method1("get", ("agent.memory_provider",))?;
    if agent.is_none() {
        return Ok(None);
    }
    agent.getattr("MemoryProvider").map(Some)
}

/// The `__getattr__` of an SDK module: a name that the module does not hold.
#[pyclass(frozen)]
struct Missing {
    module: String,
}

#[pymethods]
impl Missing {
    fn __call__<'py>(&self, py: Python<'py>, name: &str) -> PyResult<Bound<'py, PyAny>> {
        let (modules, module) = (surface(py)?, self.module.as_str());
        if module.is_empty() && modules.get(name).is_some() {
            return Ok(py.import(full_name(name))?.into_any());
        }
        if modules[module][name] == MEMORY_PROVIDER
            && let Some(class) = memory_provider(py)?
        {
            return Ok(class);
        }
        if modules[module].get(name).is_some() {
            return Err(refusal::<RefusedMember>(py, &part_name(module, name)));
        }
        if !name.starts_with("__") {
            miss(py, None);
        }
        Err(PyAttributeError::new_err(format!(
            "module '{}' has no attribute '{name}'",
            full_name(module)
        )))
    }
}

/// The `__dir__` of an SDK module: its names and the refused ones, so that a plugin that tests with `dir` then asks.
#[pyclass(frozen)]
struct Names {
    module: String,
    scope: Py<PyDict>,
}

#[pymethods]
impl Names {
    fn __call__<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        let modules = surface(py)?;
        let names = PySet::empty(py)?;
        names.call_method1("update", (&self.scope,))?;
        // The package has the names of its modules too.
        let inner = modules.as_object().filter(|_| self.module.is_empty());
        let recorded = modules[&self.module].as_object().into_iter().chain(inner);
        for name in recorded
            .flat_map(serde_json::Map::keys)
            .filter(|name| !name.is_empty())
        {
            names.add(name)?;
        }
        py.import("builtins")?.call_method1("sorted", (names,))
    }
}

/// Offer the SDK to the code that this process imports. Nothing is built before a plugin asks for it.
pub fn install(py: Python<'_>) -> PyResult<()> {
    let sys = py.import("sys")?;
    let module = PyModule::new(py, "mercury_plugin_sdk")?;
    module.add_function(wrap_pyfunction!(asked_for_sdk, &module)?)?;
    module.add_function(wrap_pyfunction!(load_fault, &module)?)?;
    module.add_function(wrap_pyfunction!(check_fault, &module)?)?;
    module.add_function(wrap_pyfunction!(enter_check, &module)?)?;
    module.add_class::<ToolCheck>()?;
    module.add_function(wrap_pyfunction!(is_action, &module)?)?;
    module.add_function(wrap_pyfunction!(refusal_note, &module)?)?;
    module.add_function(wrap_pyfunction!(reader::read_entry, &module)?)?;
    activation::export(&module)?;
    // A worker process sends these errors to the plugin's process by name.
    module.add("RefusedName", py.get_type::<RefusedName>())?;
    module.add("RefusedMember", py.get_type::<RefusedMember>())?;
    sys.getattr("modules")?
        .set_item("mercury_plugin_sdk", module)?;
    sys.getattr("meta_path")?
        .call_method1("insert", (0, Finder))?;
    Ok(())
}
