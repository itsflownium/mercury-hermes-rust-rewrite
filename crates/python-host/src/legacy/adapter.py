"""DEPRECATED: the adapter for old plugins, written for the upstream agent before the plugin SDK. The part that must
read Python objects.

It goes when upstream deprecates these plugins, or when it causes too many problems. To remove it, delete this folder
and tests/legacy.rs, and take out the lines that a `legacy` comment marks.

It runs only when MERCURY_LEGACY_PLUGINS is set. The first load only watches. A plugin that loads without the adapter
loads and answers the same with it, and the report says what Mercury does not run. A plugin that did not load gets a
second load, in a new process, with a few more registrars and helpers. The adapter never gives a plugin a made-up value:
a part that cannot work is left out and reported. A guard is a `pre_tool_call` hook. In the second load, a plugin whose
guard cannot be trusted is off, with the reason. mod.rs has all the words.
"""

import ast
import copy
import importlib.util
import json
import os
import re
import sys
import time
import warnings
from contextlib import suppress
from contextvars import ContextVar
from enum import Enum
from pathlib import Path

import mercury_python_host as base

# The same reader of names as the bridge to an installed agent (engine/assets/python_plugin_bridge.py).
_MIDDLEWARE = {"tool_request", "tool_execution", "TOOL_REQUEST_MIDDLEWARE", "TOOL_EXECUTION_MIDDLEWARE"}
_HOOKS = {"pre_tool_call", "before_call"}
_NAME = re.compile(rf"\b(?:{'|'.join(sorted(_MIDDLEWARE | _HOOKS))})\b")
_DECLARED = re.compile(r"^provides_(?:hooks|middleware)[ \t]*:.*(?:\n(?:[ \t-].*)?$)*", re.MULTILINE)
_TEST_FOLDERS = {"test", "tests", "bench"}
_TEST_FILE = re.compile(r"(?:test_.*|.*_test|conftest)\.py")
_SAMPLE_FOLDERS = {"demo", "demos", "example", "examples", "docs"}
# Without `hermes_sdk`: the host itself offers the SDK and refuses its other parts.
_UPSTREAM = set("""agent tools hermes_cli gateway hermes_state hermes_constants plugins utils toolsets model_tools
    persistence providers cron run_agent hermes_yaml hermes_logging hermes_time tui_gateway cli
    hermes_bootstrap""".split())
# What the upstream agent installs for every plugin (a short list from its pyproject dependencies, by hand). A plugin
# can import one of these without naming it, and a check that runs without it can decide from less than it needs.
_UPSTREAM_SHIPS = set("""aiohttp anyio certifi croniter cryptography defusedxml dotenv fastapi fire httpx jinja2 jwt
    markdown openai packaging PIL prompt_toolkit psutil requests rich ruamel tomli_w truststore urllib3 uvicorn
    websockets""".split())

# A cheap search before a file is parsed: a name of a guard, or a line that imports an upstream module. A backslash can
# continue that line. Each finds at least what the parse finds, except a name written in pieces or with escapes.
_NAME_BYTES = re.compile(_NAME.pattern.encode() + rb"|register_middleware")  # A name can be in two string pieces.
# An absolute import that starts a statement and names an upstream part. `from .utils import x` is the plugin's own.
_IMPORT_BYTES = re.compile(
    rb"(?:^(?:\xef\xbb\xbf)?|[:;])[ \t]*(?:from[ \t]+(?:%s)\b|import[ \t]+(?:[\w.]+(?:[ \t]+as[ \t]+\w+)?[ \t]*,[ \t]*)*(?:%s)\b)"
    % (("|".join(sorted(_UPSTREAM)).encode(),) * 2), re.MULTILINE)
_CONTINUED = re.compile(rb"\\\r?\n")

_HOST_MODULES = {__name__, base.__name__, "mercury_python_compat", "mercury_registration_compat"}

# One process runs one plugin. `_missing` has the first parts that the plugin asked for in vain, in their order. It
# only grows, and one part is enough to doubt a guard.
_words = None
_tell_off = None
_folder = Path()
_compat = None
_files = []
_names = set()
_imports = set()
_read_all = False
_unread = False
_declares_middleware = False
_expects_guard = False
_missing = {}
_MOST_MISSING = 200
# The most seconds that the first load reads files, and the most bytes of one file that it parses. Its plugin can load
# without the adapter, so it must not wait. The second load reads all.
_FIRST_READ = 2, 1_000_000
_FULL_READ = float("inf"), float("inf")
# In a guarded call: the questions of the guard that this turn has no answer to. That call does not run.
_unanswered = ContextVar("unanswered", default=None)


def _code_names(nodes):
    """The strings, attributes and imports that a plugin can take a hook name from: no comment and no sentence. A string
    that stands alone, such as a docstring, cannot give a name."""
    alone = {id(node.value) for node in nodes if isinstance(node, ast.Expr)}
    texts = [node.value for node in nodes
             if isinstance(node, ast.Constant) and isinstance(node.value, str) and id(node) not in alone]
    names = [text for text in texts if all("_" in word for word in re.split(r"[\s,;|]+", text.strip(" ,;|")))]
    names += [node.attr for node in nodes if isinstance(node, ast.Attribute)]
    return names + [node.name for node in nodes if isinstance(node, ast.alias)]


def _code_imports(nodes):
    """Each upstream import as (module, name). An import that only a type checker reads does not count."""
    typing = {id(child) for node in nodes if isinstance(node, ast.If)
              and getattr(node.test, "id", getattr(node.test, "attr", None)) == "TYPE_CHECKING"
              for statement in node.body for child in ast.walk(statement)}
    for node in nodes:
        if id(node) in typing:
            continue
        if isinstance(node, ast.Import):
            yield from ((alias.name, None) for alias in node.names)
        elif isinstance(node, ast.ImportFrom) and not node.level:
            yield from ((node.module, alias.name) for alias in node.names)


def _read_plugin(seconds, most):
    """Read the plugin's files before its code runs. Nothing is executed, and no error leaves this function. What nobody
    could read counts as a guard. Only the second load acts on that."""
    global _read_all, _unread
    try:
        with warnings.catch_warnings():
            warnings.simplefilter("ignore")
            _read_all = _read_files(time.monotonic() + seconds, most)
    except Exception:
        _unread = True
    if _unread:
        _names.update(_HOOKS | _MIDDLEWARE)


def _read_files(end, most):
    """Whether all files were read before the time `end`. A file that does not parse is read as text."""
    global _declares_middleware
    for manifest in ("plugin.yaml", "plugin.yml"):
        if (_folder / manifest).is_file():
            text = re.sub(r"(?:^|\s)#.*", "", (_folder / manifest).read_text("utf-8", "replace"), flags=re.MULTILINE)
            _names.update(*map(_NAME.findall, _DECLARED.findall(text)))
    _declares_middleware = bool(_names & _MIDDLEWARE)
    for file in _folder.rglob("*.py"):
        _files.append(f"/{file.relative_to(_folder).as_posix()}")
        if time.monotonic() > end:
            return False
    complete = True
    for name in _files:
        if time.monotonic() > end:
            return False
        file = _folder / name[1:]
        folders = set(name.split("/")[1:-1])
        if folders & _TEST_FOLDERS or _TEST_FILE.fullmatch(file.name) or not file.is_file():
            continue
        source = file.read_bytes()
        if not _NAME_BYTES.search(source) and not _IMPORT_BYTES.search(_CONTINUED.sub(b" ", source)):
            continue
        if len(source) > most:
            complete = False
            continue
        try:
            nodes = list(ast.walk(ast.parse(source)))
        except (SyntaxError, ValueError, RecursionError, MemoryError):
            _names.update(_NAME.findall(source.decode("utf-8", "replace")))
            continue
        _names.update(*map(_NAME.findall, _code_names(nodes)))
        if not folders & _SAMPLE_FOLDERS:
            _imports.update(wanted for wanted in _code_imports(nodes) if wanted[0].partition(".")[0] in _UPSTREAM)
    return complete


def _own(module):
    """Whether the plugin has a module of this name itself, at any place in its folder."""
    path = module.replace(".", "/")
    return any(file.endswith(f"/{path}.py") or f"/{path}/" in file for file in _files)


def _not_provided(module, name):
    """The part of this import that Mercury does not have, or None."""
    provided = _compat.provided()
    root = module.partition(".")[0]
    if _own(module) or root not in provided and (root in sys.modules or importlib.util.find_spec(root)):
        return None  # The plugin or one of its packages has it.
    if module not in provided:
        return module
    if name in (None, "*") or name in vars(sys.modules[module]) or f"{module}.{name}" in provided:
        return None
    return f"{module}.{name}"


def _asked_in_vain(part, frame):
    """Keep the name of a part that the plugin asked for and did not get, also through the standard library. An upstream
    part counts for each caller, also for a package of the plugin. Any other part counts only for the plugin's own code:
    many packages try optional ones, and those are absent with the upstream agent too."""
    if part in _missing or len(_missing) >= _MOST_MISSING:
        return
    while frame is not None and (frame.f_code.co_filename.startswith("<")
                                 or str(frame.f_globals.get("__name__")).partition(".")[0] in sys.stdlib_module_names):
        frame = frame.f_back
    if frame is not None and frame.f_globals.get("__name__") in _HOST_MODULES:
        return  # This host asked, not the plugin.
    root = part.partition(".")[0]
    if root not in _UPSTREAM and root != "ctx":
        file = frame.f_code.co_filename if frame is not None else ""
        own_code = os.path.isabs(file) and Path(os.path.realpath(file)).is_relative_to(_folder)
        if root in sys.stdlib_module_names or root == "hermes_plugins" or _own(part):
            return
        if not own_code:
            # A package's module. It does not count for the plugin: many packages try optional ones. One that the
            # upstream agent installs would be there upstream, so a check that ran without it does not decide.
            unanswered = _unanswered.get()
            if unanswered is not None and root in _UPSTREAM_SHIPS:
                unanswered.append(part)
            return
    _missing[part] = True


class _Recorder:
    """Last in sys.meta_path, so it hears only of a module that nothing else has. It never has one either."""

    @staticmethod
    def find_spec(name, path=None, target=None):
        _asked_in_vain(name, sys._getframe(1))


def _record_names(module):
    def missing(name):
        caller = sys._getframe(1)
        importing = str(caller.f_globals.get("__name__")).partition(".")[0] in ("importlib", "_frozen_importlib")
        if name == "__path__" and importing:
            _asked_in_vain(module, caller)  # An import of a module below this one.
        elif not name.startswith("__") and not importing:
            _asked_in_vain(f"{module}.{name}", caller)
        raise AttributeError(f"module {module!r} has no attribute {name!r}")
    return missing


def _add_helpers():
    """Small parts of the upstream agent that have a true answer here."""
    def get_env_value(key):
        value = os.environ.get(key)
        return _compat.get_secret(key) if value is None else value

    def get_scoped_secret(name, default=None, *, external_fallback=False):
        value = get_env_value(name)  # No scope is set here, and then upstream reads the process first too.
        return default if value is None else value

    class UnscopedSecretError(RuntimeError):
        """Never raised: a plugin host has one profile, so each secret has its scope."""

    _compat._module("hermes_cli.plugins", VALID_HOOKS=base._TOOL_HOOKS | base._LIFECYCLE_HOOKS)
    _compat._module("hermes_cli.config", get_env_value=get_env_value)
    _compat._module("gateway.platforms", __path__=[])
    _compat._module("gateway.platforms._shared", get_scoped_secret=get_scoped_secret)
    vars(sys.modules["agent.secret_scope"]).update(
        current_secret_scope=lambda: None, UnscopedSecretError=UnscopedSecretError)


class LegacyHost(base.PluginHost):
    """The first load. It only watches: each answer to the client is the one of `PluginHost`. A rule that stops or
    refuses something belongs in `RetryHost`."""

    _left_out = ()
    _middleware = False
    _wants_changes = False

    def __getattr__(self, name):
        if name == "register_middleware":
            self._middleware = True
        return super().__getattr__(name)

    def _has_guard(self):
        return any(name == "pre_tool_call" for name, _ in self._hooks)

    def _run_hook(self, params):
        if params["name"] != "pre_tool_call" or self._wants_changes or not self._has_guard():
            return super()._run_hook(params)
        args = params.get("kwargs", {}).get("args")
        given = copy.deepcopy(args)  # A guard can change the arguments in place.
        answer = super()._run_hook(params)
        self._wants_changes = not _blocks(answer["results"]) and _changes(given, answer["results"], args)
        return answer

    def legacy_facts(self):
        """What mod.rs makes the report from. The names in it are the plugin's: outside text."""
        absent = set()
        # The host itself says what it does not run of an SDK plugin.
        sdk = base.asked_for_sdk()
        for wanted in () if sdk else _imports:
            with suppress(Exception):  # A finder of the plugin can raise.
                absent.add(_not_provided(*wanted))
        names_guard = "pre_tool_call" in _names and not _unread and not sdk
        facts = {
            "middleware": self._middleware or _declares_middleware, "changes": self._wants_changes,
            "left_out": list(self._left_out), "unsupported": sorted(self._unsupported),
            "platforms": sorted(self._platforms), "missing": sorted(absent.union(_missing) - {None}),
            "guard_not_registered": names_guard and self._failure is None and not self._has_guard()}
        # Half of a surrogate pair is no text for a JSON reader.
        return json.dumps(facts, ensure_ascii=False).encode("utf-8", "replace").decode("utf-8")


def _block(message):
    return {"results": [{"action": "block", "message": message}]}


def _blocks(results):
    return any(isinstance(result, dict) and "block" in (result.get("action"), result.get("decision")) for result in results)


def _changes(given, results, edited):
    """Whether the guard wants other arguments. `edited` is `given` after the guard ran."""
    given = given if isinstance(given, dict) else {}
    wanted = dict(edited) if isinstance(edited, dict) else {}
    try:
        for result in results:
            if isinstance(result, dict) and result.get("action") == "modify" and isinstance(result.get("args"), dict):
                wanted.update(result["args"])
        # As text, because True == 1 in Python.
        return json.dumps(wanted, sort_keys=True, default=str) != json.dumps(given, sort_keys=True, default=str)
    except Exception:
        return True  # `given` came as JSON, so the guard put something else in.


def _not_usable(results, unanswered, given, edited, own_tool):
    """Why Mercury cannot use what the guard said about this call: the code of a sentence in mod.rs and the missing part.
    The code is None for an answer that Mercury can use."""
    if unanswered:
        return "unanswered" if unanswered[0] == "ctx.current_cron_execution" else "missed_in_call", unanswered[0]
    if _changes(given, results, edited):
        return "modify", ""
    # The engine asks for an approval only for a tool of the plugin itself, and it blocks each other call.
    asks = any(isinstance(result, dict) and result.get("action") == "approve" for result in results)
    return ("approve" if asks and not own_tool else None), ""


class _LeftOut(str, Enum):
    CLI_COMMAND = "cli_command"
    SKILL = "skill"


class RetryHost(LegacyHost):
    """The second load of a plugin that did not load: with registrars for parts that only add something, and with the
    rules that stop a guard from being off in silence."""

    _loaded = False
    _late_middleware = False
    _off = None

    def __init__(self, *arguments):
        super().__init__(*arguments)
        self._left_out = []

    def activate(self, plugin_dir):
        _add_helpers()
        for name in _compat.provided():
            vars(sys.modules[name])["__getattr__"] = _record_names(name)
        sys.meta_path.append(_Recorder)
        super().activate(plugin_dir)
        if self._middleware and _names & _MIDDLEWARE:
            raise RuntimeError(_words("middleware", self.plugin_id, ""))
        if not self._has_guard() and (_expects_guard or _names & _HOOKS):
            raise RuntimeError(_words("guard_not_registered", self.plugin_id, ""))
        if self._has_guard() and _missing:
            raise RuntimeError(_words("missing_at_load", self.plugin_id, next(iter(_missing))))
        self._loaded = True

    def __getattr__(self, name):
        if name == "register_middleware" and self._loaded and _names & _MIDDLEWARE:
            self._late_middleware = True
            if not self._has_guard():
                self._turn_off(self._doubt())
        if not name.startswith(("_", "register_")):
            _asked_in_vain(f"ctx.{name}", sys._getframe(1))
        return super().__getattr__(name)

    def _doubt(self):
        """Why the answers of the guard do not count any more, or None."""
        if self._late_middleware:
            return _words("middleware", self.plugin_id, "")
        return _words("missing_part", self.plugin_id, next(iter(_missing))) if _missing else None

    def _turn_off(self, reason):
        """From now on each request fails with this reason, as after a guard that missed a part of the SDK."""
        self._off = reason
        _tell_off()

    def _refuse_when_off(self):
        super()._refuse_when_off()
        if self._off is not None:
            raise RuntimeError(self._off)

    def _run_hook(self, params):
        if params["name"] != "pre_tool_call" or not self._has_guard():
            return base.PluginHost._run_hook(self, params)
        kwargs = params.get("kwargs", {})
        args = kwargs.get("args")
        given = copy.deepcopy(args)
        unanswered = []
        token = _unanswered.set(unanswered)
        try:
            answer = base.PluginHost._run_hook(self, params)
        except Exception:
            if self._doubt() is None and not unanswered:
                raise
            answer = {"results": []}
        finally:
            _unanswered.reset(token)
        doubt = self._doubt()
        if doubt is None and not _blocks(answer["results"]):
            own_tool = "task_id" in kwargs  # The engine sends it only for a tool of this plugin.
            code, part = _not_usable(answer["results"], unanswered, given, args, own_tool)
            if code is not None and own_tool:
                return _block(_words(code, self.plugin_id, part))
            # A tool of Mercury or of another plugin: this guard would stop such calls in message after message.
            doubt = None if code is None else _words(f"{code}_off", self.plugin_id, part)
        if doubt is not None:
            self._turn_off(doubt)
            if not _blocks(answer["results"]):
                answer = _block(_words("blocked", self.plugin_id, doubt))
            answer["guard_off"] = doubt
        return answer

    def _describe(self):
        described = super()._describe()
        kinds = {kind.value for kind in _LeftOut}
        described["contributions"] = [row for row in described["contributions"] if row["kind"] not in kinds]
        return described

    def current_cron_execution(self):
        """In a chat turn no scheduled run is executing. In any other turn this host cannot tell, and a made-up `None`
        would tell a guard that a person can approve. A scheduled or delegated turn is normal, so the part is not missing
        there, and only a guarded call that asks has no answer. With no turn, the part is missing."""
        platform = _compat.get_session_env("HERMES_SESSION_PLATFORM")
        if platform in ("local", "channel"):
            return None
        unanswered = _unanswered.get()
        if not platform:
            _asked_in_vain("ctx.current_cron_execution", sys._getframe(1))
        elif unanswered is not None:
            unanswered.append("ctx.current_cron_execution")
        raise AttributeError("PluginHost.current_cron_execution is unavailable in this turn")

    def register_cli_command(self, name, help, setup_fn, handler_fn=None, description=""):
        self._left_out.append(["cli_command", str(name)])
        return self._track(_LeftOut.CLI_COMMAND, str(name), lambda: None)

    def register_platform_handler(self, platform, factory):
        if not callable(factory) or not (platform or "").strip():
            raise ValueError("A platform handler needs a platform name and a callable factory")
        self._left_out.append(["platform_handler", str(platform)])

    def register_skill(self, name, path, description="", frontmatter=None):
        if not re.fullmatch(r"[a-zA-Z0-9_-]+", name):
            raise ValueError("A skill name has only letters, digits, _ and -")
        if not Path(path).exists():
            raise FileNotFoundError(f"SKILL.md not found at {path}")
        if not _served(name, path):
            self._left_out.append(["skill", name])
        return self._track(_LeftOut.SKILL, name, lambda: None)


def _served(name, path):
    """Whether Mercury took this skill from the package at the install (package_skills in engine/src/plugins.rs)."""
    file = _folder / "skills" / name / "SKILL.md"
    if os.path.realpath(path) != str(file) or not file.is_file():
        return False
    text = file.read_bytes()
    try:
        text.decode("utf-8")
    except UnicodeDecodeError:
        return False
    return len(text) <= 512 * 1024


def start(switch, words, tell_off, plugin_dir, name, packages, home, compat, service, version):
    """Load the plugin one time. `switch` is `all`, `guards` when an installed agent can serve a plugin that names no
    guard, `retry` for the second load, or `retry_guard` when the first load had a guard. The second load has its own
    process, so that nothing of the first one stays."""
    global _words, _tell_off, _folder, _compat, _expects_guard
    _words, _tell_off, _folder, _compat = words, tell_off, Path(plugin_dir), compat
    _expects_guard = switch == "retry_guard"
    retry = switch in ("retry", "retry_guard")
    _read_plugin(*(_FULL_READ if retry else _FIRST_READ))
    host = base.start(plugin_dir, name, packages, home, compat, service, version, RetryHost if retry else LegacyHost)
    failed = host._failure is not None and not host.refused_packages
    # The agent serves each plugin that it serves without the adapter. An SDK plugin is not an old plugin.
    host.second_load = failed and not retry and not base.asked_for_sdk() and (switch == "all" or _read_all and bool(_names))
    return host
