//! What the host does with a loaded plugin module: it calls the module's own `register`, or it takes the SDK `Plugin`,
//! which `activation.rs` starts. It lists the other parts that such a plugin declares and runs none of them.

use super::{NotRun, full_name};
use pyo3::prelude::*;

/// Where a `Plugin` keeps the parts that Mercury only lists, and their names in the list.
const LISTED: [(&str, &str); 2] = [("_commands", "sdk:cli_command"), ("_memory", "sdk:memory")];

/// The `Plugin` that the module exports. A `register` of the module goes first, as upstream, unless the plugin declared
/// that same function as one of its parts.
fn declaration<'py>(module: &Bound<'py, PyModule>) -> PyResult<Option<Bound<'py, PyAny>>> {
    let names = module.dict();
    let Some(plugin) = names.get_item("plugin")? else {
        return Ok(None);
    };
    // Before a plugin imports the SDK there is no `Plugin`. A look must not load the SDK for it.
    let modules = module.py().import("sys")?.getattr("modules")?;
    let sdk = modules.call_method1("get", (full_name("plugin"),))?;
    if sdk.is_none() || !plugin.is_instance(&sdk.getattr("Plugin")?)? {
        return Ok(None);
    }
    let Some(register) = names.get_item("register")? else {
        return Ok(Some(plugin));
    };
    for function in plugin.getattr("_functions")?.try_iter()? {
        if function?.is(&register) {
            return Ok(Some(plugin));
        }
    }
    Ok((!register.is_callable()).then_some(plugin))
}

/// The parts of the plugin that Mercury only lists.
pub fn listed_parts(plugin: &Bound<'_, PyAny>) -> PyResult<Vec<&'static str>> {
    let mut parts = Vec::new();
    for (list, part) in LISTED {
        if plugin.getattr(list)?.is_truthy()? {
            parts.push(part);
        }
    }
    Ok(parts)
}

/// The function that the host calls, the SDK plugin that it starts, and the names of the parts that it only lists.
type Entry<'py> = (
    Option<Bound<'py, PyAny>>,
    Option<Bound<'py, PyAny>>,
    Vec<&'static str>,
);

#[pyfunction]
pub fn read_entry<'py>(module: &Bound<'py, PyModule>) -> PyResult<Entry<'py>> {
    let Some(plugin) = declaration(module)? else {
        return Ok((Some(module.getattr("register")?), None, Vec::new()));
    };
    let parts = listed_parts(&plugin)?;
    // A memory package without a tool runs no `setup`, because Mercury does not run its memory yet.
    let starts = plugin.getattr("_tools")?.is_truthy()?
        || !plugin.getattr("_setup")?.is_none() && !plugin.getattr("_memory")?.is_truthy()?;
    // With nothing to start and nothing to list, the user would see a plugin that is ready and does nothing.
    if !starts && parts.is_empty() {
        return Err(NotRun::new_err(()));
    }
    Ok((None, starts.then_some(plugin), parts))
}
