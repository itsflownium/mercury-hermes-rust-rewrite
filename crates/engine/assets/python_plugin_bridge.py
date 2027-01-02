"""Serve one upstream Python plugin's tools over MCP stdio for the native desktop.

Run with the installed upstream interpreter: ``python -I bridge.py <agent root> <plugin dir> [<packages dir>]``.
The plugin is loaded by the upstream PluginManager (so its register(ctx), config and plugin-host
isolation behave as in the Python agent) and the tools it registered are listed and dispatched
through tools.registry. stdout carries the protocol; anything a plugin prints goes to stderr.
"""

import ast
import csv
import json
import os
import re
import sys
import sysconfig
from pathlib import Path


def add_compatible_packages(directory):
    suffix = sysconfig.get_config_var("EXT_SUFFIX")
    if sys.implementation.name != "cpython" or not suffix:
        return
    for name in (".mercury-python-abi", ".hermes-python-abi"):
        try:
            with (Path(directory) / name).open(encoding="ascii") as marker:
                if marker.read(256) == suffix:
                    sys.path.insert(0, directory)
                return
        except FileNotFoundError:
            continue
        except (OSError, UnicodeError):
            return


# The hook and the middleware that can stop a tool call. This bridge calls the tool without them.
GUARDS = ("pre_tool_call", "tool_request", "tool_execution")
# The same guards as the plugin SDK and the agent's constants name them.
NAME = re.compile(rf"\b(?:{'|'.join(GUARDS)}|before_call|TOOL_(?:REQUEST|EXECUTION)_MIDDLEWARE)\b")
# In a package or a JSON file only this name counts: agent libraries use words such as `tool_execution` for other things.
HOOK = re.compile(r"\bpre_tool_call\b")
# The package of the plugin SDK. Only Mercury's own host runs an SDK plugin. The agent would run its setup function
# too, also when the host refused the plugin.
SDK = "hermes_sdk"
TEST_FOLDERS = {"test", "tests", "bench"}
TEST_FILE = re.compile(r"(?:test_.*|.*_test|conftest)\.py")
# A string escape can encode part of a name. JSON can also use UTF-16 or UTF-32.
ENCODED = re.compile(rb"\\[uUxN0-7]|\x00")


def hook_like(texts):
    """The texts that can be hook names, or a list of them: each word has an underscore. A sentence does not pass."""
    return [text for text in texts if all("_" in word for word in re.split(r"[\s,;|]+", text.strip(" ,;|")))]


def json_names(source):
    """The keys and strings that can be hook names. A file that does not parse is one text, as for Python code."""
    try:
        items = [json.loads(source)]
    except (ValueError, RecursionError, MemoryError):
        return [source.decode("utf-8", "replace")]
    texts = []
    for item in items:  # The list grows in the loop.
        if isinstance(item, str):
            texts.append(item)
        elif isinstance(item, dict):
            items += [*item, *item.values()]
        elif isinstance(item, list):
            items += item
    return hook_like(texts)


def code_names(source):
    """The strings, attributes and imports that a plugin can take a hook name from: no comment and no sentence."""
    try:
        nodes = list(ast.walk(ast.parse(source)))
    except (SyntaxError, ValueError, RecursionError, MemoryError):
        return [source.decode("utf-8", "replace")]
    # Standalone strings, including module and function docstrings, cannot supply a guard name.
    standalone = {node.value for node in nodes if isinstance(node, ast.Expr)}
    texts = [node.value for node in nodes if isinstance(node, ast.Constant)
             and isinstance(node.value, str) and node not in standalone]
    names = hook_like(texts)
    names += [node.attr for node in nodes if isinstance(node, ast.Attribute)]
    return names + [node.name for node in nodes if isinstance(node, ast.alias)]


def agent_files(packages):
    """The files of the agent's own package, from the record that pip wrote. They name the hook because they run it."""
    for record in Path(packages).glob("*.dist-info/RECORD"):
        name = record.parent.name.partition("-")[0]
        if re.sub(r"[-_.]+", "-", name).lower() == "hermes-agent":
            with record.open(encoding="utf-8", newline="") as rows:
                yield from (os.path.normpath(os.path.join(packages, row[0])) for row in csv.reader(rows) if row)


def sources(folder, suffix, skipped=frozenset(), tests=False):
    """The files of this kind, and the tests only on request. `os.walk` reads a large packages folder faster than `rglob`."""
    def fail(error):
        if isinstance(error, FileNotFoundError) and Path(error.filename) == Path(folder):
            return  # An optional packages directory need not exist.
        raise error

    for path, folders, files in os.walk(folder, onerror=fail):
        folders[:] = set(folders) - (frozenset() if tests else TEST_FOLDERS)
        for name in files:
            file = os.path.join(path, name)
            if not name.endswith(suffix) or not tests and TEST_FILE.fullmatch(name):
                continue
            if skipped and os.path.normpath(file) in skipped:
                continue
            if os.path.isfile(file):
                yield Path(file).read_bytes()


def has_guard(manifest, directory, packages=()):
    """Whether the plugin names a guard. A file that cannot be read can hold one, so it counts as a guard."""
    try:
        return names_guard(manifest, directory, packages)
    except OSError:
        return True


def names_guard(manifest, directory, packages=()):
    """Whether the plugin names a guard. It can fail to register one and hide that, so its tables are not enough."""
    declared = [getattr(manifest, field, None) for field in ("provides_hooks", "provides_middleware")]
    if NAME.search(json.dumps(declared, default=str)):
        return True
    for source in sources(directory, ".py"):
        if any(map(NAME.search, code_names(source))):
            return True
    others = [(directory, ".json", json_names, frozenset())]
    others += [(folder, ".py", code_names, frozenset(agent_files(folder))) for folder in packages]
    for folder, suffix, names, skipped in others:
        for source in sources(folder, suffix, skipped):
            if (b"pre_tool_call" in source or ENCODED.search(source)) and any(map(HOOK.search, names(source))):
                return True
    return False


def imports_sdk(source):
    """Whether the code imports the SDK, or has its name as a string for a dynamic import. No comment and no sentence."""
    try:
        nodes = list(ast.walk(ast.parse(source)))
    except (SyntaxError, ValueError, RecursionError, MemoryError):
        return SDK.encode() in source
    names = [node.name for node in nodes if isinstance(node, ast.alias)]
    names += [node.module for node in nodes if isinstance(node, ast.ImportFrom) and node.module and not node.level]
    names += [node.value for node in nodes if isinstance(node, ast.Constant) and isinstance(node.value, str)]
    return any(name.partition(".")[0] == SDK for name in names)


def names_register(node):
    """Whether this part of the code binds or uses the name `register`. An attribute or a keyword is another name."""
    if isinstance(node, ast.alias):
        return node.name == "*" or (node.asname or node.name).partition(".")[0] == "register"
    if isinstance(node, (ast.Attribute, ast.keyword, ast.Constant)):
        return False
    return any(value == "register" for _, value in ast.iter_fields(node))


def has_register(source):
    """Whether the module has a plain `def register` of its own. With any other binding or use of that name, the function
    can be a part of an SDK plugin."""
    try:
        module = ast.parse(source)
        named = [node for node in ast.walk(module) if names_register(node)]
    except (SyntaxError, ValueError, RecursionError, MemoryError):
        return False
    plain = [node for node in module.body if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef))
             and node.name == "register" and not node.decorator_list]
    return len(plain) == len(named) == 1


def is_sdk_plugin(directory, packages=()):
    """Whether the agent can load the plugin through the SDK. This reads the files, also the tests, and runs none of them.
    A file that cannot be read can import the SDK."""
    try:
        entry = Path(directory) / "__init__.py"
        if entry.is_file() and has_register(entry.read_bytes()):
            return False
        if any(map(imports_sdk, sources(directory, ".py", tests=True))):
            return True
        for folder in packages:
            # An own copy of the SDK names itself.
            copy = {os.path.normpath(os.path.join(path, name))
                    for path, _, files in os.walk(os.path.join(folder, SDK)) for name in files}
            for source in sources(folder, ".py", copy, tests=True):
                if (SDK.encode() in source or ENCODED.search(source)) and imports_sdk(source):
                    return True
    except OSError:
        return True
    return False


def main() -> int:
    root, plugin_dir = sys.argv[1], os.path.realpath(sys.argv[2])
    wire = os.fdopen(os.dup(1), "w", buffering=1, encoding="utf-8")
    os.dup2(2, 1)
    sys.path.insert(0, root)
    import hermes_bootstrap  # noqa: F401  -- the launcher's own environment setup (site dirs, home pin)

    from hermes_cli.plugins import get_plugin_manager
    from hermes_cli.plugins_discovery import scan_directory
    from hermes_cli.plugins_manifest import manifest_key
    from tools.registry import registry

    if len(sys.argv) > 3:
        add_compatible_packages(sys.argv[3])
    manager = get_plugin_manager()
    manifests = [m for m in scan_directory(Path(plugin_dir).parent, "user")
                 if m.path and os.path.realpath(m.path) == plugin_dir]
    if not manifests:
        print(f"No plugin.yaml in {plugin_dir}", file=sys.stderr)
        return 2
    if has_guard(manifests[0], plugin_dir, sys.argv[3:4]):
        print("The plugin has a guard for tool calls, and this bridge cannot run it", file=sys.stderr)
        return 4
    if is_sdk_plugin(plugin_dir, sys.argv[3:4]):
        print("The plugin uses the plugin SDK, and this bridge does not run it", file=sys.stderr)
        return 5
    manager._load_plugin(manifests[0])
    loaded = manager._plugins.get(manifest_key(manifests[0]))
    if loaded is None or loaded.error:
        print(f"The plugin did not load: {getattr(loaded, 'error', 'unknown error')}", file=sys.stderr)
        return 3

    def guarded():
        """Whether a guard is registered now. A plugin can compute the name, or register it during a call."""
        tables = manager._hooks, getattr(manager, "_middleware", {})
        return any(table.get(kind) for table in tables for kind in GUARDS)

    if guarded():
        print("The plugin registered a guard for tool calls, and this bridge cannot run it", file=sys.stderr)
        return 4
    names = list(loaded.tools_registered)

    def tool(name):
        function = (registry.definition_for(name) or {}).get("function", {})
        return {"name": name, "description": function.get("description", ""),
                "inputSchema": function.get("parameters") or {"type": "object", "properties": {}}}

    def answer(request, result=None, error=None):
        if "id" not in request:
            return
        reply = {"jsonrpc": "2.0", "id": request["id"]}
        reply.update({"error": {"code": -32000, "message": error}} if error else {"result": result})
        wire.write(json.dumps(reply) + "\n")

    for line in sys.stdin:
        if not line.strip():
            continue
        request = json.loads(line)
        method, params = request.get("method"), request.get("params") or {}
        if method == "initialize":
            answer(request, {"protocolVersion": params.get("protocolVersion", "2025-06-18"),
                             "capabilities": {"tools": {}},
                             "serverInfo": {"name": manifests[0].name, "version": "1"}})
        elif method == "tools/list":
            answer(request, {"tools": [tool(n) for n in names]})
        elif method == "tools/call":
            name = params.get("name")
            if name not in names:
                answer(request, error=f"Unknown tool: {name}")
                continue
            if guarded():
                answer(request, error="The plugin registered a guard that cannot run here")
                continue
            result = registry.dispatch(name, params.get("arguments") or {})
            text = result if isinstance(result, str) else json.dumps(result)
            failed = isinstance(result, dict) and "error" in result
            answer(request, {"content": [{"type": "text", "text": text}], "isError": failed})
        elif method == "ping":
            answer(request, {})
        elif "id" in request:
            answer(request, error=f"Unsupported method: {method}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
