//! The offered types of the plugin SDK, as rows that follow the pinned declarations, and their construction.
//! The `sdk` test compares each built type with the recorded surface.

use super::{
    RefusedMember, TOOLS, attribute, full_name, is_offered, origin, part_name, plugin, refusal,
    short_name, surface,
};
use pyo3::exceptions::{PyAttributeError, PyNameError, PyRuntimeError};
use pyo3::prelude::*;
use pyo3::sync::PyOnceLock;
use pyo3::types::{PyDict, PyTuple};
use std::ffi::CString;

/// What the first SDK plugin needs: its imports, their base classes, and the types of the event's fields.
pub const OFFERED: &[(&str, &[&str])] = &[
    ("", &["API_VERSION"]),
    ("actions", &["RequestApproval", "ToolBlock"]),
    ("commands", &["CliArgument", "CliContext"]),
    ("hooks", &["Hook", "tool"]),
    (
        "ids",
        &[
            "ApiRequestId",
            "ConversationId",
            "SessionId",
            "TaskId",
            "ToolCallId",
            "TurnId",
        ],
    ),
    ("invocation", &["HookContext", "ToolCall"]),
    ("plugin", &["Plugin", "Subscription"]),
    ("projection", &["Arguments", "Event", "Json"]),
    ("services", &["Services", "SetupContext"]),
    ("snapshots", &["Call", "ToolProposed", "TracedCall"]),
    (
        "tools",
        &[
            "ArgumentError",
            "Tool",
            "ToolError",
            "ToolParams",
            "availability_check",
            "declaration",
            "declare_tool",
            "parameters",
        ],
    ),
];

/// Values that are one expression: module, name, expression.
const VALUES: &[(&str, &str, &str)] = &[
    ("", "API_VERSION", "'0.1.0-beta'"),
    ("hooks", "_E_co", "TypeVar('_E_co', covariant=True)"),
    ("hooks", "_R_co", "TypeVar('_R_co', covariant=True)"),
    ("ids", "ApiRequestId", "NewType('ApiRequestId', str)"),
    ("ids", "ConversationId", "NewType('ConversationId', str)"),
    ("ids", "SessionId", "NewType('SessionId', str)"),
    ("ids", "TaskId", "NewType('TaskId', str)"),
    ("ids", "ToolCallId", "NewType('ToolCallId', str)"),
    ("ids", "TurnId", "NewType('TurnId', str)"),
    ("plugin", "_F", "TypeVar('_F', bound=Callable[..., object])"),
    ("plugin", "_Setup", "TypeVar('_Setup')"),
    (
        "projection",
        "Json",
        "bool | int | float | str | None | list['Json'] | dict[str, 'Json']",
    ),
    ("projection", "Arguments", "dict[str, Json]"),
];

enum Initial {
    Required,
    Value(&'static str),
    /// A default value that is a function. It refuses the part, because nothing works behind it yet.
    Function(&'static str, &'static str),
    /// A default function that refuses: the name of the upstream function, and the part that it makes.
    Refused(&'static str, &'static str),
}

/// A field of a record, or a parameter of a method. The annotation and the default are expressions.
pub struct Field {
    name: &'static str,
    annotation: &'static str,
    initial: Initial,
    keyword: bool,
    hidden: bool,
}

pub const fn field(name: &'static str, annotation: &'static str) -> Field {
    Field {
        name,
        annotation,
        initial: Initial::Required,
        keyword: false,
        hidden: false,
    }
}

/// A field that `repr` leaves out.
const fn hidden(name: &'static str, annotation: &'static str) -> Field {
    Field {
        hidden: true,
        ..field(name, annotation)
    }
}

impl Field {
    pub const fn or(self, default: &'static str) -> Self {
        Self {
            initial: Initial::Value(default),
            ..self
        }
    }

    pub const fn keyword(self) -> Self {
        Self {
            keyword: true,
            ..self
        }
    }

    /// The `(name, type, field)` of `make_dataclass`.
    fn declare<'py>(
        &self,
        module: &str,
        scope: &Bound<'py, PyDict>,
    ) -> PyResult<Bound<'py, PyTuple>> {
        let py = scope.py();
        let options = PyDict::new(py);
        match self.initial {
            Initial::Required => {}
            Initial::Value(text) => options.set_item("default", evaluate(text, scope)?)?,
            Initial::Function(name, part) => {
                let body = Body::Refused(part_name(module, part));
                options.set_item("default", method(scope, name, &[], "object", body)?)?;
            }
            Initial::Refused(name, part) => {
                let body = Body::Refused(part_name(module, part));
                options.set_item("default_factory", method(scope, name, &[], "object", body)?)?;
            }
        }
        if self.keyword {
            options.set_item("kw_only", true)?;
        }
        if self.hidden {
            options.set_item("repr", false)?;
        }
        let specification = py
            .import("dataclasses")?
            .call_method("field", (), Some(&options))?;
        (self.name, evaluate(self.annotation, scope)?, specification).into_pyobject(py)
    }

    /// The `inspect.Parameter` of a method. `self` has no annotation.
    fn parameter<'py>(&self, scope: &Bound<'py, PyDict>) -> PyResult<Bound<'py, PyAny>> {
        let kind = scope.py().import("inspect")?.getattr("Parameter")?;
        let options = PyDict::new(scope.py());
        if !self.annotation.is_empty() {
            options.set_item("annotation", evaluate(self.annotation, scope)?)?;
        }
        if let Initial::Value(text) = self.initial {
            options.set_item("default", evaluate(text, scope)?)?;
        }
        let position = if self.keyword {
            "KEYWORD_ONLY"
        } else {
            "POSITIONAL_OR_KEYWORD"
        };
        kind.call((self.name, kind.getattr(position)?), Some(&options))
    }
}

/// A frozen dataclass with slots.
struct Record {
    module: &'static str,
    name: &'static str,
    base: Option<&'static str>,
    keyword: bool,
    fields: &'static [Field],
}

const fn record(module: &'static str, name: &'static str, fields: &'static [Field]) -> Record {
    Record {
        module,
        name,
        base: None,
        keyword: false,
        fields,
    }
}

impl Record {
    const fn extends(self, base: &'static str) -> Self {
        Self {
            base: Some(base),
            ..self
        }
    }

    const fn keyword(self) -> Self {
        Self {
            keyword: true,
            ..self
        }
    }

    fn build<'py>(&self, scope: &Bound<'py, PyDict>) -> PyResult<Bound<'py, PyAny>> {
        let py = scope.py();
        let fields = self
            .fields
            .iter()
            .map(|field| field.declare(self.module, scope))
            .collect::<PyResult<Vec<_>>>()?;
        let namespace = refused_members(py, self.module, self.name)?;
        if self.name == "Event" {
            // Upstream checks and copies each value here. That comes with the guard's delivery, so until
            // then nothing can make an event that skips the check.
            let body = Body::Refused(part_name(self.module, self.name));
            namespace.set_item(
                "__post_init__",
                method(scope, "__post_init__", &[field("self", "")], "None", body)?,
            )?;
        }
        let options = PyDict::new(py);
        options.set_item("module", full_name(self.module))?;
        options.set_item("namespace", namespace)?;
        options.set_item("frozen", true)?;
        options.set_item("slots", true)?;
        options.set_item("kw_only", self.keyword)?;
        if let Some(base) = self.base {
            options.set_item("bases", (evaluate(base, scope)?,))?;
        }
        py.import("dataclasses")?
            .call_method("make_dataclass", (self.name, fields), Some(&options))
    }
}

const RECORDS: &[Record] = &[
    record("actions", "ToolBlock", &[field("message", "str")]),
    record(
        "actions",
        "RequestApproval",
        &[
            field("message", "str | None").or("None"),
            field("rule_key", "str | None").or("None"),
        ],
    ),
    // Upstream checks the values of an argument. That comes with the item that runs a command.
    record(
        "commands",
        "CliArgument",
        &[
            field("name", "str"),
            field("help", "str").or("''"),
            field("flag", "bool").or("False"),
            field("kind", "type[str] | type[int] | type[float]").or("str"),
            field("choices", "tuple[str | int | float | bool, ...]").or("()"),
            field(
                "default",
                "str | int | float | bool | tuple[str | int | float | bool, ...] | None",
            )
            .or("None"),
            field("optional", "bool").or("False"),
            field("repeat", "bool").or("False"),
            field("negatable", "bool").or("False"),
        ],
    ),
    record(
        "commands",
        "CliContext",
        &[
            field("plugin_id", "str"),
            field("services", "Services"),
            field("ui", "CliUI | None").or("None").keyword(),
            Field {
                initial: Initial::Function("_print_line", "CliContext.echo"),
                ..hidden("_echo", "Callable[[str], object]")
            },
            Field {
                initial: Initial::Function("_never_interrupted", "CliContext.wait"),
                ..hidden("_wait", "Callable[[float | None], object]")
            },
        ],
    ),
    record(
        "hooks",
        "Hook",
        &[
            field("name", "str"),
            field("event", "type[_E_co]"),
            field("actions", "tuple[type, ...]").or("()"),
            field("phase", "Literal['observe', 'transform', 'edit', 'decide']").or("'observe'"),
        ],
    )
    .extends("Generic[_E_co, _R_co]"),
    record(
        "invocation",
        "_Invocation",
        &[
            hidden("_services", "Services | None").or("None"),
            hidden("_session", "SessionService | None").or("None"),
        ],
    )
    .keyword(),
    record(
        "invocation",
        "ToolCall",
        &[
            field("session_id", "str"),
            field("task_id", "str | None").or("None"),
            hidden("_interrupted", "Callable[[], bool]")
                .or("bool")
                .keyword(),
        ],
    )
    .extends("_Invocation"),
    record("invocation", "HookContext", &[field("plugin_id", "str")]).extends("_Invocation"),
    record(
        "plugin",
        "Subscription",
        &[
            field("hook", "Hook[object, object]"),
            field("callback", "Callable[..., object]"),
            field("hold_stream", "bool"),
        ],
    ),
    record(
        "projection",
        "Event",
        &[
            field("present", "frozenset[str]").or("frozenset()"),
            field("empty_ids", "frozenset[str]").or("frozenset()"),
        ],
    )
    .keyword(),
    record(
        "services",
        "Services",
        &[
            field("settings", "SettingsService"),
            field("secrets", "SecretsService"),
            field("llm", "LlmService"),
            field("redaction", "RedactionService"),
            field("policy", "PolicyService"),
            field("oauth", "OAuthService"),
            field("sessions", "SessionReader"),
            field("backends", "Backends"),
            field("http", "HttpService"),
            field("models", "ModelFacts"),
            hidden("_media_service", "Callable[[], MediaService]"),
            hidden("_directory", "Callable[[], Path]"),
            hidden("_home", "Callable[[], Path]"),
            hidden(
                "_media",
                "Callable[[Literal['audio', 'images', 'videos']], Path]",
            ),
            hidden("_has_provider", "Callable[[str, str], bool]"),
            hidden("_inventory", "Callable[[], 'PluginInventory']"),
            field("tools", "ToolsService"),
            field("cron", "CronService"),
            hidden("_profiles", "Callable[[], Profiles]"),
            hidden(
                "_process_role",
                "Callable[[], Literal['gateway', 'tui', 'cli', 'worker']]",
            ),
            field("mcp", "McpService"),
            field("host_settings", "HostSettings"),
            hidden("_skills", "Callable[[], tuple[SkillInfo, ...]]"),
            Field {
                initial: Initial::Refused("_unavailable_state", "StateService"),
                ..field("state", "StateService").keyword()
            },
        ],
    ),
    record(
        "services",
        "SetupContext",
        &[
            field("plugin_id", "str"),
            field("services", "Services"),
            hidden("_on_unload", "Callable[[Callable[[], None]], object]"),
            hidden(
                "_spawn",
                "Callable[[Coroutine[object, object, object], str | None], None]",
            ),
        ],
    ),
    record(
        "snapshots",
        "Call",
        &[
            field("tool_name", "str"),
            field("args", "Arguments"),
            field("task_id", "TaskId | None").or("None"),
            field("session_id", "SessionId | None").or("None"),
            field("tool_call_id", "ToolCallId | None").or("None"),
            field("turn_id", "TurnId | None").or("None"),
            field("api_request_id", "ApiRequestId | None").or("None"),
            field("conversation_id", "ConversationId | None").or("None"),
        ],
    )
    .extends("Event")
    .keyword(),
    record(
        "snapshots",
        "TracedCall",
        &[field("middleware_trace", "list[Arguments] | None").or("None")],
    )
    .extends("Call")
    .keyword(),
    record("snapshots", "ToolProposed", &[])
        .extends("TracedCall")
        .keyword(),
];

/// The names that the declarations take from the standard library.
fn library(py: Python<'_>) -> PyResult<&Bound<'_, PyDict>> {
    static NAMES: PyOnceLock<Py<PyDict>> = PyOnceLock::new();
    let names = NAMES.get_or_try_init(py, || {
        let names = PyDict::new(py);
        for (module, name) in [
            ("collections.abc", "Callable"),
            ("collections.abc", "Coroutine"),
            ("collections.abc", "Mapping"),
            ("pathlib", "Path"),
            ("typing", "Generic"),
            ("typing", "Literal"),
            ("typing", "NewType"),
            ("typing", "TypeVar"),
        ] {
            names.set_item(name, py.import(module)?.getattr(name)?)?;
        }
        Ok::<_, PyErr>(names.unbind())
    })?;
    Ok(names.bind(py))
}

/// An empty class in place of a recorded type that Mercury does not offer, so that annotations with it resolve.
/// `None` when the module has no such name, or when Mercury offers it.
fn stand_in<'py>(scope: &Bound<'py, PyDict>, name: &str) -> PyResult<Option<Bound<'py, PyAny>>> {
    static CLASSES: PyOnceLock<Py<PyDict>> = PyOnceLock::new();
    let (py, modules) = (scope.py(), surface(scope.py())?);
    let full: String = scope.as_any().get_item("__name__")?.extract()?;
    let module = short_name(&full).unwrap_or_default();
    let Some(entry) = modules[module].get(name) else {
        return Ok(None);
    };
    let (module, name) = origin(entry).unwrap_or((module, name));
    if is_offered(modules, module, name) {
        return Ok(None);
    }
    let classes = CLASSES
        .get_or_init(py, || PyDict::new(py).unbind())
        .bind(py);
    let part = part_name(module, name);
    if let Some(known) = classes.get_item(&part)? {
        return Ok(Some(known));
    }
    let built = class(name, module, PyDict::new(py))?;
    classes.set_item(part, &built)?;
    Ok(Some(built))
}

/// Evaluate a declaration as Python does for one in a module.
pub fn evaluate<'py>(text: &str, scope: &Bound<'py, PyDict>) -> PyResult<Bound<'py, PyAny>> {
    let (py, code) = (scope.py(), CString::new(text)?);
    let names = library(py)?.copy()?;
    loop {
        let error = match py.eval(&code, Some(scope), Some(&names)) {
            Err(error) if error.is_instance_of::<PyNameError>(py) => error,
            value => return value,
        };
        let name: String = error.value(py).getattr("name")?.extract()?;
        let Some(class) = stand_in(scope, &name)? else {
            return Err(error);
        };
        names.set_item(name, class)?;
    }
}

pub type Run = for<'py> fn(&Bound<'py, PyDict>) -> PyResult<Bound<'py, PyAny>>;

pub enum Body {
    /// Rust code that takes the bound arguments by name.
    Run(Run),
    /// The name of a part that is not offered.
    Refused(String),
}

/// A method in Rust that Python sees as a function: it binds to an instance and shows its signature.
#[pyclass(frozen, dict)]
pub struct Method {
    body: Body,
}

#[pymethods]
impl Method {
    fn __get__<'py>(
        slf: &Bound<'py, Self>,
        instance: &Bound<'py, PyAny>,
        _owner: &Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        if instance.is_none() {
            return Ok(slf.clone().into_any());
        }
        slf.py()
            .import("types")?
            .getattr("MethodType")?
            .call1((slf, instance))
    }

    #[pyo3(signature = (*args, **options))]
    fn __call__<'py>(
        slf: &Bound<'py, Self>,
        args: &Bound<'py, PyTuple>,
        options: Option<&Bound<'py, PyDict>>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let bound = slf
            .getattr("__signature__")?
            .call_method("bind", args, options)?;
        bound.call_method0("apply_defaults")?;
        match &slf.get().body {
            Body::Run(run) => run(&bound.getattr("arguments")?.cast_into::<PyDict>()?),
            Body::Refused(part) => Err(refusal::<RefusedMember>(slf.py(), part)),
        }
    }
}

pub fn method<'py>(
    scope: &Bound<'py, PyDict>,
    name: &str,
    parameters: &[Field],
    result: &str,
    body: Body,
) -> PyResult<Bound<'py, PyAny>> {
    let py = scope.py();
    let parameters = parameters
        .iter()
        .map(|field| field.parameter(scope))
        .collect::<PyResult<Vec<_>>>()?;
    let options = PyDict::new(py);
    options.set_item("return_annotation", evaluate(result, scope)?)?;
    let signature = py
        .import("inspect")?
        .getattr("Signature")?
        .call((parameters,), Some(&options))?;
    let function = Bound::new(py, Method { body })?.into_any();
    function.setattr("__name__", name)?;
    function.setattr("__qualname__", name)?;
    function.setattr("__signature__", signature)?;
    Ok(function)
}

/// A member of an offered class that Mercury does not offer: each use raises, also on the class.
#[pyclass(frozen)]
struct NotOffered {
    part: String,
}

#[pymethods]
impl NotOffered {
    fn __get__(&self, instance: &Bound<'_, PyAny>, _owner: &Bound<'_, PyAny>) -> PyResult<()> {
        Err(refusal::<RefusedMember>(instance.py(), &self.part))
    }
}

/// A service that is not ready. A plugin can keep it for later: its first use raises.
#[pyclass(frozen)]
struct NotReady {
    part: String,
}

#[pymethods]
impl NotReady {
    /// Python asks here for a name that the object lacks. A look for a protocol name is no use of the service.
    fn __getattr__(&self, py: Python<'_>, name: &str) -> PyResult<()> {
        if name.starts_with("__") {
            return Err(PyAttributeError::new_err(name.to_owned()));
        }
        Err(refusal::<RefusedMember>(py, &self.part))
    }

    #[pyo3(signature = (*_args, **_options))]
    fn __call__(
        &self,
        py: Python<'_>,
        _args: &Bound<'_, PyTuple>,
        _options: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<()> {
        Err(refusal::<RefusedMember>(py, &self.part))
    }
}

/// `Services._stand_ins()`, which only Mercury has: the services of a plugin, with a stand-in in each field.
fn stand_ins<'py>(arguments: &Bound<'py, PyDict>) -> PyResult<Bound<'py, PyAny>> {
    let py = arguments.py();
    let fields = PyDict::new(py);
    for record in RECORDS.iter().filter(|record| record.name == "Services") {
        for field in record.fields {
            let member = format!("{}.{}", record.name, field.name);
            let part = part_name(record.module, &member);
            fields.set_item(field.name, NotReady { part })?;
        }
    }
    attribute(py, "services", "Services")?.call((), Some(&fields))
}

/// `SetupContext.spawn` hands the task to the function that the host put in the context.
fn spawn<'py>(arguments: &Bound<'py, PyDict>) -> PyResult<Bound<'py, PyAny>> {
    let arguments_of_host = (
        arguments.as_any().get_item("coro")?,
        arguments.as_any().get_item("name")?,
    );
    let context = arguments.as_any().get_item("self")?;
    context.call_method1("_spawn", arguments_of_host)?;
    Ok(arguments.py().None().into_bound(arguments.py()))
}

/// `SetupContext.on_cleanup` does the same with a cleanup function.
fn on_cleanup<'py>(arguments: &Bound<'py, PyDict>) -> PyResult<Bound<'py, PyAny>> {
    let callback = arguments.as_any().get_item("callback")?;
    let context = arguments.as_any().get_item("self")?;
    context.call_method1("_on_unload", (callback,))?;
    Ok(arguments.py().None().into_bound(arguments.py()))
}

/// The methods of the setup types.
fn add_service_methods(scope: &Bound<'_, PyDict>) -> PyResult<()> {
    let context = evaluate("SetupContext", scope)?;
    let methods: [(&str, &[Field], Run); 2] = [
        (
            "spawn",
            &[
                field("self", ""),
                field("coro", "Coroutine[object, object, object]"),
                field("name", "str | None").or("None"),
            ],
            spawn,
        ),
        (
            "on_cleanup",
            &[field("self", ""), field("callback", "Callable[[], None]")],
            on_cleanup,
        ),
    ];
    for (name, parameters, run) in methods {
        let function = method(scope, name, parameters, "None", Body::Run(run))?;
        context.setattr(name, function)?;
    }
    let body = Body::Run(stand_ins);
    let function = method(scope, "_stand_ins", &[], "Services", body)?;
    evaluate("Services", scope)?.setattr("_stand_ins", function)
}

/// A class body that refuses every recorded member of a class. The caller adds the offered members.
pub fn refused_members<'py>(
    py: Python<'py>,
    module: &str,
    class: &str,
) -> PyResult<Bound<'py, PyDict>> {
    let namespace = PyDict::new(py);
    let members = surface(py)?[module]
        .get(class)
        .and_then(|entry| entry["members"].as_object());
    for name in members.into_iter().flat_map(serde_json::Map::keys) {
        let part = part_name(module, &format!("{class}.{name}"));
        namespace.set_item(name, NotOffered { part })?;
    }
    Ok(namespace)
}

/// A plain class of an SDK module.
pub fn class<'py>(
    name: &str,
    module: &str,
    namespace: Bound<'py, PyDict>,
) -> PyResult<Bound<'py, PyAny>> {
    let py = namespace.py();
    namespace.set_item("__module__", full_name(module))?;
    py.import("builtins")?
        .getattr("type")?
        .call1((name, PyTuple::empty(py), namespace))
}

/// The hook domain `tool`, with the one event that the first plugin guards.
fn tool_events<'py>(scope: &Bound<'py, PyDict>) -> PyResult<Bound<'py, PyAny>> {
    let py = scope.py();
    let before_call = (
        "pre_tool_call",
        attribute(py, "snapshots", "ToolProposed")?,
        evaluate("(ToolBlock, RequestApproval)", scope)?,
        "decide",
    );
    let namespace = refused_members(py, "hooks", "tool")?;
    namespace.set_item("before_call", evaluate("Hook", scope)?.call1(before_call)?)?;
    class("tool", "hooks", namespace)
}

/// `ToolCall.services`: what the host puts in the call. A call that the plugin makes itself has none.
fn services_of_call<'py>(arguments: &Bound<'py, PyDict>) -> PyResult<Bound<'py, PyAny>> {
    let services = arguments.as_any().get_item("self")?.getattr("_services")?;
    if services.is_none() {
        return Err(PyRuntimeError::new_err(
            "No profile services bound to this invocation",
        ));
    }
    Ok(services)
}

/// `ToolCall.services`, and `ToolCall.interrupted`, which asks the function that the host puts in the call.
fn add_call_members(scope: &Bound<'_, PyDict>) -> PyResult<()> {
    let (py, tool_call) = (scope.py(), evaluate("ToolCall", scope)?);
    let property = py.import("builtins")?.getattr("property")?;
    let body = Body::Run(services_of_call);
    let services = method(scope, "services", &[field("self", "")], "Services", body)?;
    tool_call.setattr("services", property.call1((services,))?)?;
    let read = py
        .import("operator")?
        .call_method1("methodcaller", ("_interrupted",))?;
    tool_call.setattr("interrupted", property.call1((read,))?)
}

/// Run the unchanged upstream file as the module `tools`.
fn run_tools(scope: &Bound<'_, PyDict>) -> PyResult<()> {
    let builtins = scope.py().import("builtins")?;
    let source = (TOOLS, format!("{}.py", full_name("tools")), "exec");
    let code = builtins.call_method1("compile", source)?;
    builtins.call_method1("exec", (code, scope)).map(drop)
}

/// Define the names that a module of the SDK does not take from another module.
pub fn define(module: &str, scope: &Bound<'_, PyDict>) -> PyResult<()> {
    for (_, name, text) in VALUES.iter().filter(|(owner, ..)| *owner == module) {
        scope.set_item(name, evaluate(text, scope)?)?;
    }
    for record in RECORDS.iter().filter(|record| record.module == module) {
        scope.set_item(record.name, record.build(scope)?)?;
    }
    match module {
        "hooks" => scope.set_item("tool", tool_events(scope)?),
        "invocation" => add_call_members(scope),
        "plugin" => scope.set_item("Plugin", plugin::class(scope)?),
        "services" => add_service_methods(scope),
        "tools" => run_tools(scope),
        _ => Ok(()),
    }
}
