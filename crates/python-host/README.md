# Embedded Python plugin host

[Mercury documentation](../../docs/INDEX.md)

## Purpose

Run one Python Hermes plugin in a dedicated process and expose its registered tools, hooks, commands, and memory provider to Mercury.

## Overview

The engine starts the packaged `mercury-python-host` executable. The host owns Python initialization, registration, and callback execution. The gateway controls the profile and authorizes the profile services offered to the plugin. See [the contributor-facing plugin setup](../../README.md#python-plugins) for registration and installation instructions.

## Run the host

| Command | Behavior |
| --- | --- |
| `mercury-python-host serve <plugin dir> [<packages dir>]` | Load the selected directory's `__init__.py` and call `register(ctx)`. The optional packages directory adds the plugin's installed dependencies. |
| `mercury-python-host install <packages dir> <requirement>...` | Install binary Python wheels into the plugin's packages directory with the embedded interpreter. |
| `mercury-python-host run <script>` | Run a script with the embedded interpreter. |
| `mercury-python-host --version` | Print the Python version and interpreter prefix for packaging diagnostics. |

The package supplies the matching CPython runtime, with `pydantic` and the packages that it needs in its `site-packages` ([pins](../../scripts/python-runtime-packages.lock); each `.dist-info` folder holds the licence). A plugin's packages folder comes before them on the import path. In a debug build the host can use the interpreter selected at build time. Readiness requires a valid `initialize` reply after plugin loading.

## Process protocol

- Stdin and stdout carry newline-delimited JSON-RPC 2.0. The host echoes request IDs on replies and sends plugin prints to stderr. A frame may use up to 2 MiB including its newline. The host ignores invalid JSON and unsupported envelopes. A response above the bound produces an RPC error.
- Send MCP `2025-06-18` in `initialize`. The host reports `2025-06-18` when the request omits `protocolVersion` and echoes the field when the request supplies it. Check the advertised capabilities before calling tools.
- `ping`, `tools/list`, and `tools/call` use the MCP envelope. The plugin protocol retains the `hermes/` namespace for metadata, plugin commands and hooks, memory operations, history, and unload. `initialize` advertises the registered hooks under `capabilities.experimental.hermes`.
- Notification `notifications/cancelled` uses `params.requestId` to cancel a queued or running tool call. The host can execute tool calls concurrently, while hooks, commands, and memory operations are dispatched in request order. The host's reader queue holds up to 64 pending requests and returns a busy error when full.
- When the gateway enables plugin services, the host calls back through `hermes/service`, preserving the parent request ID. The gateway decides which operations the plugin may run for the profile. The host permits up to 16 in-flight service requests. A service defaults to a 30-second deadline, with requested values bounded to 1–300 seconds and one additional second allowed for the reply.

### Initialize example

```json
{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18"}}
```

Read the matching reply's `result.protocolVersion` and `capabilities` before calling tools. The engine allows 30 seconds for initialization. A transport or callback failure is scoped to the host or request. The host runs cleanup on stdin closure or after `hermes/unload`. The gateway and the engine own recovery of any session or profile operations the plugin was allowed to invoke.

## Verify changes

Use the Python runtime setup from [Build from source](../../README.md#build-from-source), then run:

```sh
cargo test --locked -p mercury-python-host --test plugin
```

The [process tests](tests/plugin.rs) launch the real executable with fixtures for initialization, stdout framing, registration, cancellation, and shutdown. The [Rust wire](src/wire.rs) owns framing and transport diagnostics. [The Python dispatcher](src/host.py) handles initialization and callback dispatch.

## Legacy plugin imports

The [compatibility module](src/compat.py) provides a small set of helpers for plugins loaded with a profile. These imports use the existing registration contract.

- `tools.registry.tool_result` encodes a JSON result. `tool_error` keeps up to 2,048 characters of the message and marks longer messages as truncated. An installed `tools` package takes precedence.
- `agent.memory_provider.is_trivial_prompt` recognizes empty input, slash commands, greetings and short acknowledgments. The plugin decides whether to skip recall.
- `agent.context_references` exports `ContextReferenceProvider` and `ContextCompletionItem`. Register the provider with `ctx.register_context_reference`. The host calls `expand` for references. Completion items are available to the plugin locally.

## Plugin SDK imports

The host supplies `hermes_sdk`, the package that a plugin of the upstream SDK imports, in the plugin process and in its worker processes. The host runs the setup function, the background tasks and the tools of an SDK plugin that has no guard. It lists or refuses the other parts. [The plan](../../docs/plugin-sdk-plan.md) lists the next steps.

- [The SDK module](src/sdk.rs) answers the import before Python looks in a folder. A copy that the plugin brings is not used, and no folder or other finder supplies a part of the package. Nothing is built, and `pydantic` is not loaded, before a plugin imports the package.
- **A plugin that asks for a part that Mercury does not offer while it loads does not load.** This is also true when it hides the error, or only tests with `hasattr` or a `getattr` default. Mercury cannot know if the plugin's `pre_tool_call` check is complete without that part. A test of `API_VERSION` is safe, because Mercury offers it. `import *` asks for each public name of its module, so today it works only for `hermes_sdk.tools`, which Mercury offers in full.
- **After the load, only a request of the `pre_tool_call` check itself counts.** A tool, another hook or a command can test for a part, and nothing changes. If the check asks, also through a helper or a thread that it waits for, the check cannot run. The check can remember the answer, so the plugin is then off until it starts again. The host refuses each request but `hermes/unload`, with code `-32011`, so the plugin's tools, hooks, commands and memory stop. The engine blocks the plugin's own tools and warns an attended chat, and the Plugins page shows the reason. Mercury's own tools and other plugins go on, without that check. For the call that the check looked at, only an answer "block" still counts. The host includes the reason in `guard_off` alongside that block so the chat receives the warning even on its last tool call. A check that fails for any other reason blocks its call, and the plugin stays on. A thread that the plugin started itself counts for the check only while a check runs.
- [The reader](src/sdk/reader.rs) looks at each loaded module. A `register` of the module is called as for any plugin, unless the `Plugin` declared that same function, also as the `available` check of a tool. A plugin that declares only tools, CLI commands or a memory factory is on. The host serves the tools. CLI commands and memory factories do not run yet, and `unsupported` lists them as `sdk:cli_command` and `sdk:memory`. The Plugins page shows that list, and the chat gives no warning. A plugin with only a setup function is on too. A plugin with a memory factory and no tool does not run its setup function. A plugin with nothing to run and nothing to list does not load, and the client gets a message that says so.
- [The activation](src/sdk/activation.rs) runs the setup function and then registers each tool with the host's own `register_tool`, so a tool of an SDK plugin has the same approval, hooks and name limit as any plugin tool. When the import shows that the plugin is refused, no more of its code runs.
  - The host checks the arguments before the function runs. Arguments that do not match give a tool error with `error_type` `invalid_arguments`, and the function does not run. Validators of the plugin are a part of that check.
  - A text result goes to the model unchanged. Other values go as strict JSON. `ToolError` gives `{"error": ...}` with its details. A function that raises, or that returns a value that is no JSON, gives a tool error.
  - `ToolCall` has `session_id`, `task_id` and `interrupted`. `interrupted` becomes true less than a second after the caller stops the call. The function must read it: Python cannot stop a function that blocks. `session` is refused by name. `services` gives an object whose fields can be read and kept. No service works yet: the first use of one raises, and the error names it, for example `SDK part services.Services.settings is not offered by Mercury`.
  - `available` hides the tool unless it returns `True`. It is asked for each list and before each call, so it must be fast. A check that uses a service hides its tool. When a check asks for a service or a part that Mercury does not offer, `unsupported` lists it too.
  - `requires_env` only describes the tool. In a `register(ctx)` plugin it hides the tool. `toolset`, `summary` and `emoji` have no effect.
  - `include` copies the parts of a group. A group with a setup function, and a tool name that the plugin already has, are errors. A guard in a group counts as a guard of the plugin.
- **The setup function runs one time for each start of the plugin's process, before the host reads the tools.** All chats share that process. A start needs no approval of the user: a chat turn, the Plugins page, the command list and the memory settings can start the plugin. After a failed start, the next of these that comes five seconds or more later starts it again.
  - It does not run when the import already showed a guard or missed a part. When the setup function itself declares a guard or misses a part, the host runs the cleanup and refuses the plugin. A service that it uses counts as a missed part. A service that it only keeps does not. A guard that a task or a thread declares after the start has no effect, and the plugin stays on.
  - The cleanup runs one time, at the unload or after a failed start: first the function that `setup` returned, then those of `on_cleanup` from last to first, then the background tasks end. An error in one does not stop the next. The engine waits for three seconds for all of this, and then it stops the host. A start that takes more than 30 seconds is stopped without a cleanup.
  - `spawn` starts a coroutine on the one event loop of the plugin. It runs until it ends or the plugin unloads, also between turns. A task that fails, or that uses a service, ends alone, and the plugin stays on. A plain thread that the plugin starts counts as the plugin until the start ends.
  - The reason of a failed setup function names only the type of its error, not its text.
- A plugin that declares a check with the SDK does not load, also when it has its own `register`. A `pre_tool_call` hook that answers with an SDK action blocks the call.
- When a load fails after the host saw such a check, or after the plugin asked for `hermes_sdk` in any way, every error reply has code `-32011`. The engine then does not ask an installed agent, which would run the tools without a check. A plugin that fails at the SDK can have a check that it did not register yet. An attended chat gets a warning, and the Plugins page shows the reason. The engine remembers this for the id and commit of the plugin until Mercury stops, also when the user disables and enables the plugin. An update clears it.
- The host offers what a plugin with one tool and one `tool.before_call` guard needs, what it needs to list a CLI command or a memory factory, and the type `SetupContext`. `OFFERED` in [parts.rs](src/sdk/parts.rs) is the list, without `MemoryProvider`, and Rust builds these types. [tools.py](src/sdk/tools.py) is the unchanged upstream file (MIT, see [the notice](../../LICENSE-UPSTREAM-AGENT)). It reads tool signatures and checks arguments.
- Every other public name of the pinned SDK gives `SDK part commands.CliResult is not offered by Mercury`, also in the reply to the client. `from hermes_sdk.commands import CliResult` raises an `ImportError`. Any other use, such as `hermes_sdk.BackendInfo` or `Plugin.command`, raises an `AttributeError`, so `hasattr` is false and `getattr` gives its default. `dir` lists the refused names too. `vars` does not, and Mercury does not see a test with `vars`.
- `MemoryProvider` of `hermes_sdk.providers` and `hermes_sdk.memory` is the class that Mercury has for `agent.memory_provider`. It is there when the host has a profile.
- `CliArgument` and `CliContext` have their fields only. Mercury does not check the values of an argument, and `echo` and `wait` of a context are refused, because no CLI command runs yet.
- `Services` has its fields and no working service. Its properties, such as `data_dir`, are refused by name. An event such as `ToolProposed` cannot be made yet. In an annotation, an empty class takes the place of a type that is not offered.
- The plugin's own packages come first for `pydantic` too. A folder that holds only a part of that set can stop the import of the SDK.

[surface.json](src/sdk/surface.json) records the public names, signatures, fields, defaults and base classes of the upstream SDK at one commit. The [SDK tests](tests/sdk.rs) compare the offered types with it and need no upstream checkout. To move to a newer commit, replace `tools.py`, run [the script](../../scripts/plugin-sdk-surface.py) as its first lines show, change the commit in the test, and run `cargo test --locked -p mercury-python-host --test sdk`. The test names each type that differs.

## The adapter for old plugins (deprecated)

The [adapter](src/legacy/mod.rs) helps plugins that were written before the plugin SDK. It is temporary: it goes when Hermes deprecates these plugins, or when it causes too many problems. It says for each plugin what does not work, why, and what is missing.

**A plugin that loads without the adapter works the same with it.** Its first load only watches. The plugin keeps each tool, hook and check, and every answer to the client is the same. `hermes/describe` gets two more fields.

**Mercury runs no plugin middleware, with or without the adapter.** A plugin that loads and looks for `register_middleware` stays on, and its tools run without that middleware. If the middleware checks tool calls, that check does not run either. The report and one chat warning say so. The host does not tell the chat which kind of middleware it is.

The variable `MERCURY_LEGACY_PLUGINS` turns the adapter on, for a host with a profile. The engine sets it. Without the variable the host works as the rest of this page says.

| Value | Meaning |
| --- | --- |
| `all` | First load. Each plugin that did not load can get a second load. |
| `guards` | First load. Only a plugin that names a guard for tool calls can get a second load. The engine sends this value when an installed agent can serve the other plugins. |
| `retry` | This process is the second load. |
| `retry_guard` | The same, and the first load had a guard. |

**The second load.** It has its own process, so nothing of the first load stays in memory. A host whose plugin can get one answers each request with the error code `-32012`. Only this code offers a second load, never the text. The field `guard_off` of that error says whether the code without the adapter is `-32011`. The engine stops the process and starts one more. When the second load fails too, the client gets its error and its report, and there is no third load. If the first load had a guard, the engine still asks no installed agent. The first process has 30 seconds to answer `initialize`, as each plugin. Both loads together have 40 seconds, because an install waits 45 seconds for a start to end. A plugin that asks for `hermes_sdk` gets no second load: see [Plugin SDK imports](#plugin-sdk-imports).

These parts exist in the second load:

- `ctx.register_cli_command` and `ctx.register_platform_handler` do nothing, and the report names them. `ctx.register_skill` accepts the skill at `skills/<name>/SKILL.md`, which Mercury already took from the package. The report names any other skill.
- `hermes_cli.plugins.VALID_HOOKS` has the hooks that this host runs. `hermes_cli.config.get_env_value` and `gateway.platforms._shared.get_scoped_secret` read the process environment, then the plugin's setting of that name, then the profile's `.env`. `agent.secret_scope.current_secret_scope` returns `None`, and `UnscopedSecretError` exists.
- `ctx.current_cron_execution()` returns `None` in a chat turn. In a scheduled or delegated turn the host cannot tell. It raises an error, and a guarded call that asks does not run, also when the guard hides the error. What happens to the plugin is below, under "When a guard cannot be trusted".

No other part is added. A part that does nothing is named in the report.

**The report.** `hermes/describe` also returns `report`, a list of lines, and `state`. A load error has the same lines after its first line. The host reads the plugin's code for imports of the upstream agent that it does not have, and it runs nothing for that. Tests, samples and imports for type checks do not count. In the first load this read stops after about two seconds and leaves out files above 1 MB, so the report can have fewer lines. The host looks at the time only between files, so one large file can take longer: a generated file of 980 KB added 3 seconds on a busy laptop.

| `state` | Meaning |
| --- | --- |
| empty | Nothing that the plugin registered was left out. The report can have lines, for example about a `pre_tool_call` check that the plugin names and did not register. Its user can have turned that check off. |
| `partial` | The plugin is on. A hook, a command name, a platform or another part that it registered does not work, or its check wants to change the arguments of a call. Or it did not register a `pre_tool_call` check that it names, and it imports an upstream part that Mercury does not have. |
| `middleware` | The plugin is on, and it looked for a middleware or its manifest declares a tool middleware. Other parts can be missing too. |

**When a guard cannot be trusted.** These rules apply only to the second load, so only to a plugin that is off without the adapter:

- A plugin that names a tool middleware and looks up `register_middleware` stays off. Mercury never gets the function, so it cannot tell whether that middleware is a check.
- A plugin that names a `pre_tool_call` check, or had one in the first load, and does not register it stays off.
- The host records each upstream part, and each attribute of `ctx`, that the plugin or one of its packages asks for and does not get, also when the code hides the error. It records any other missing module only when the plugin's own code asks for it. A plugin with a guard stays off when this happens while it loads. Later, the current or the next guarded call does not run, and the plugin is off.
- Mercury cannot use some answers of a guard, and then the guarded call does not run. **If it is a call of the plugin's own tool, the plugin stays on. If it is a call of any other tool, the plugin is off after that one call**, so that it cannot stop the tools of Mercury and of other plugins in message after message. A guard that blocks the call itself keeps its answer, and the plugin stays on. These are the answers:
  - `{"action":"modify","args":{...}}`, or an edit of `args` in place, that changes the arguments. Mercury cannot change them.
  - Any answer after a package of the plugin asked, in that call, for a missing module from a short list of packages that the upstream agent installs (for example `httpx` or `requests`).
  - Any answer after the guard asked for `ctx.current_cron_execution()` in a scheduled or delegated turn.
  - `{"action":"approve"}` for a tool that is not the plugin's own. The engine asks for an approval only for the plugin's own tool.

A plugin that goes off after its second load takes the path of a check that missed a part of the SDK: code `-32011`, and `guard_off` beside the block of that one call. The engine takes the plugin out of the turn and warns an attended chat. Mercury's own tools and other plugins go on without its checks and its result filter.

**Limits.**

- In a first load, a check that wants other arguments has no effect on them: the call runs with the first arguments, as without the adapter. The report says so after the first such call.
- A guard that raises for its own reason blocks that call, and the plugin stays on, in each load. So a guard that raises for each call blocks each call. One example is a guard that needs data from `on_session_start`, a hook that Mercury does not run.
- All chats, scheduled turns and delegated turns of a profile share one process of the plugin. A guard that gives no usable answer in a scheduled turn turns the plugin off for the chats too. It stays off until the user disables and enables it, or until the process starts again.
- The host cannot tell why a plugin did not register a check that it names. The chat hears of it only when the plugin also imports an upstream part that Mercury does not have. Otherwise only the report says it.
- The host sees the name of a guard only when it is written in one piece in the plugin's own code or manifest.
- The host does not record what a session replay asks of `ctx`. An optional package that a package of the plugin tries while the plugin loads does not count.
- The short list of packages is written by hand. A guard can still decide without a missing module that is not on the list, that a package tried while it loaded, or that a worker thread asks for.
- At the start of a turn the engine reads the tool list and the state of each plugin, with one limit of 5 seconds for both. A plugin that is busy can delay the turn by that time, as without the adapter.

**Remove it.**

1. Delete `src/legacy/`, `tests/legacy.rs`, and `legacy.rs` and `legacy_tests.rs` in `crates/engine/src/plugins/`.
2. Undo each change that a `legacy` comment marks in `crates/`. Most are one line to delete. The others say what was there before.
3. Delete this section, the words about `-32012` and the second load below, and the lines about older plugins in `docs/configuration-reference.md` and `docs/verification.md`.
4. In `tools/pitlord/naming-exceptions.json`, delete the entries with the reason "Names that old plugins import or use, for the deprecated adapter".

## Capability contract

The host publishes one versioned contract, `hermes.plugin.sdk` version 1, so an extension author can check what this build takes before writing a registration. The canonical table is one asset, [plugin-sdk-contract.json](../engine/assets/plugin-sdk-contract.json), which the engine parses for the `plugins.list` `contract` field; the host publishes the same rows from its `initialize` reply. `register` reads them as `ctx.contract`, including the collector `memory.open` hands to `register`; each registration gets its own snapshot, so a plugin editing its copy changes neither the published rows nor another registration's view. [The host test](tests/plugin.rs) compares the two payloads. A row changes only with a version bump.

| Class | Status | Dispatch | Meaning |
| --- | --- | --- | --- |
| `tool` | supported | now | `register_tool`: callable as soon as the activation is current; a chat that already saved its tool list offers it after its next prompt snapshot. |
| `command` | supported | now | `register_command`: a slash command resolved against the current activation. |
| `hook` | supported | now | `register_hook`: `pre_tool_call`, `transform_tool_result`, `post_tool_call`, `on_session_end`, `on_session_delete`. |
| `system_prompt_section` | supported | next chat | `register_system_prompt_section`: pinned into a chat's prompt at its next prompt snapshot, not the next turn. |
| `context_reference` | supported | next chat | `register_context_reference`: an `@prefix:value` expansion admitted at the chat's next prompt snapshot. |
| `memory_provider` | supported | now | `register_memory_provider`: one fresh provider per session for the selected plugin. |
| `skill` | supported | reload | A `skills/` directory in the package joins the skill store. |
| `mcp_server` | supported | reload | `mcp.json` in an Agent Plugins v1 package is connected while the plugin is enabled. |
| `messaging_platform` | accepted | reload | `register_platform`: stored and reported; this gateway starts no native adapter for it. |
| `model_provider` | unsupported | - | No `register_model_provider`: a plugin cannot add or replace a model endpoint. |
| `terminal_provider` | unsupported | - | No terminal-provider interface: terminal tools belong to the profile's runtime. |
| `browser_provider` | unsupported | - | No browser, web or media provider interface: those tools come from the host's bundles. |
| `secret_store` | unsupported | - | No secret-store provider: `agent.secret_scope` only reads the profile's existing secrets. |
| `cron` | unsupported | - | No scheduler interface: routines belong to the profile, not to a plugin. |
| `delegation` | unsupported | - | No delegation interface: subagent work is driven by the client. |
| `desktop` | unsupported | - | No docked panes, themes, palette or composer contributions; a plugin page runs in the sandboxed web view. |

"Unsupported" is declared, not assumed: a class this table does not list is outside the contract.

### What a package gets when it asks for an unsupported interface

- A written import of a private upstream module the host does not provide fails the activation and reports: the module name, the contract and its version, the stock modules the host does provide, and the advice to target the contract or run through the installed Hermes agent. A dynamic import failure reports the contract and keeps runtime values private.
- Compiled packages built for another Python are refused before the plugin's code runs. Every error reply of that host has code `-32010` (other errors use `-32000`, `-32011` for [a check that cannot run](#plugin-sdk-imports), or `-32012` for [an old plugin](#the-adapter-for-old-plugins-deprecated) that can get a second load). The engine reads the code, not the text: it does not fall back to an installed agent for that plugin, and it warns an attended chat.
- A plugin that does not load here can still be served by an installed agent, through a bridge that runs none of its hooks. The bridge serves no tool of a plugin with a guard for tool calls. A guard is a `pre_tool_call` hook, or `tool_request` or `tool_execution` middleware. The bridge refuses the plugin when its manifest or its Python code names a guard, and when the load registers one. It refuses a tool call when a guard was registered after the load. Tests, comments and docstrings do not count as a guard. Before any code of the plugin runs, the bridge also refuses a plugin when one of its Python files imports the plugin SDK. Here its tests and its installed packages count too, but not a copy of the SDK in those packages. The exception is a plugin with its own `register`: `__init__.py` has a plain `def register` without a decorator, and that file names `register` nowhere else. This check reads files and runs none of them, so it cannot find every case. These forms get past it, and the installed agent can then run the plugin's setup function and its tools with no warning: another file takes the plain `register` back and declares it (`from . import register`, then `plugin.setup(register)`); the code reaches `register` through `globals()`; the SDK name is built at run time; the SDK code is not in a plain `.py` file (for example a `.pyc`, a zip archive or a text file that is loaded as source); or the module is behind a folder link. A Python plugin that the install check stops reaches neither the host nor the bridge, and the engine warns an attended chat. When neither the host nor the bridge loads a plugin, the engine warns an attended chat.
- Other startup failures report a host-owned message and a recognized error type. A duplicate registration names the contribution class. The client receives these diagnostics through the plugin inventory.
- An unsupported registration entry point (for example `register_browser_provider`) is absent: `hasattr` is false and direct access raises `AttributeError`. A package can test for a registrar before selecting a supported fallback. During activation, any lookup of a missing registrar, including a guarded `hasattr` or `getattr`, is reported as `class:browser_provider` (or the method name for an unlisted class) in the `hermes/describe` `unsupported` list. An uncaught call during `register()` withdraws the activation like any other startup failure, and the failure message names the registrar of that call, for example `Plugin activation failed: AttributeError (unsupported registrar register_skill)`. If the plugin looks up another missing registrar after the refusal and then re-raises, the message may have no name. The host keeps this diagnostic only while that activation's `register()` runs and releases it on every exit, so the host holds no exception, frame or provider from a handled lookup, a session replay or a later lookup. With [the adapter](#the-adapter-for-old-plugins-deprecated) on, the engine can then load the plugin a second time. After activation, an unguarded call raises `AttributeError` in the plugin's own code and the activation stays. A hook name or command name the host does not accept keeps its earlier behavior: it registers nothing, is reported and activation continues.
- A supported registration is owned by its activation and disposed once when it is revoked, replaced or rolled back, whichever comes first.

### Session memory replay

Memory opening calls `register` again to obtain a fresh provider. Other registrations use the same real registrars in a private, unpublished context. Their handles have the usual owner, kind, key, active state and idempotent disposal, but can only release that session's replay entries. They neither replace the activation's tools nor duplicate its hooks, commands, prompt sections, references or accepted platforms. Missing registrars remain absent during replay.

A successful session retains its replay handles until close. Replay handles are inert for the client: nothing registered during replay is served, and lookups made during replay are not reported. The served entries come from the activation's own `register()` call. `active` means owned and not yet disposed. A registration call on a kept replay context after close is refused (a hook or command name the host does not accept still returns nothing, as before), and an uncaught missing registrar during replay makes the session open fail. Failed or unavailable replay releases the handles immediately; shutdown failure also releases them. Replay unload callbacks are not executed: plugin unload belongs to the activation and runs once. This does not provide an implementation for unsupported provider classes.

The temporary [registration compatibility unit](src/registration_compat.py) owns absence policy and replay disposal. Its bootstrap is embedded beside the host dispatcher. Remove the unit, bootstrap, dispatcher integration, focused tests and these notes together when replacing it with the native SDK; no Core or allow-list change is involved.

## Contribution lifecycle

The engine lists unrecognized contribution kinds as unsupported in plugin status. Recognized contributions stay active.

`register_platform` records the contribution for discovery and reload. It never starts a native adapter. The [messaging contract](../gateway/ADAPTER_CONTRACT.md#package-migration-and-labs) separates catalog migration for Feishu/Lark, Weixin and QQ Bot from unsupported Labs integrations and live transport qualification.

When a Python plugin starts, Mercury publishes its contribution inventory after registration and the host handshake succeed. An activation failure runs the plugin's cleanup and withdraws every contribution registered during startup. The engine can also refuse a start that the host completed, for example for a tool name that is too long. It then asks the host for the cleanup, waits for three seconds at most, and stops the host. Each registration has an owner and an idempotent disposal handle. The memory provider, platform registration, context reference, system prompt section, tool, command, and hook registrations all participate in this lifecycle.

**Capabilities → Plugins** and the gateway's `plugins.list` show the timing of changes. Commands and hooks use the current activation. Provider and platform registrations are created during activation and retired on reload. Tool definitions, prompt sections, and context reference bindings follow the chat's saved prompt snapshot. After a plugin is disabled, revoked, or replaced, a chat can retain frozen text and tool descriptions while live callback dispatch checks the current activation.

Use `register_system_prompt_section(id, content)` to add text at the next native chat's prompt boundary. A callable receives the session ID, source, and workspace in a read-only mapping. Use `register_context_reference(provider)` with a custom `prefix` and `expand(target)` to resolve a user-written `@prefix:value` in a chat that admitted the registration. Mercury saves the expanded text on that turn.

Local plugin commands, tools, and tool hooks share the owning chat's session key, ID, and workspace. `gateway.session_context.get_session_env` reads that callback's identity without inheriting another chat's process environment. Use `ctx.state.get(key, default)` and `ctx.state.set(key, value)` for JSON state stored under the profile's `plugin-data/<id>/state.json`. Use the session key to keep settings such as Plan Mode scoped to one chat across host restarts.

A pre-tool hook sees the registered name of its own tool and can return `{"action":"approve","message":"..."}` to require a one-time Mercury confirmation for that invocation, including under the Off approval mode. Mercury supplies the same `task_id` to the hook and the approved handler. A denial or timeout skips the handler. Post-tool hooks receive `status` as `ok` or `error` for tool results.

## Related docs

- [Python plugin process decision](../../docs/decisions/0003-python-plugin-host-process.md)
- [Gateway runtime](../gateway/README.md)

## Notes

Plugin code runs with the invoking user's account. Use the profile's normal plugin trust decisions when enabling a package.
