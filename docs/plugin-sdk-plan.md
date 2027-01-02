# Mercury plugin SDK: master plan

[Mercury documentation](INDEX.md)

Drafted with an AI agent from a code read. Nothing is built or run. This is a proposal to edit.

## Purpose

Give maintainers and contributors one plan for the Hermes plugin SDK work on `feature/plugin-sdk`: the order, the open decisions and the proof for each item. Status: **Prepared**. This is planned work, not current behaviour.

## Overview

You can stop at the end of this section.

**Goal.** Mirror the public Hermes plugin SDK, run the behaviour in Rust, and reach full parity in stages.

**First milestone (M1).** One unchanged SDK plugin with one tool and one working guard. If a guard cannot load, disable that plugin’s tools and warn in chat. Native tools and unrelated plugins stay available.

**Claims now.**

| Item | Content | State |
|---|---|---|
| B2a | `hermes_sdk` prototype (no PR) | In progress: Spiritsong |
| A | Python 3.14 | Open |
| D | Read plugin `pyproject.toml` dependencies | Open |
| S | Reliquary gateway regression (new) | Open |

**Dependency map.**

```text
now:                    A      D      S      B2a (in progress)
B2a results ----------> binding decision --+
pydantic decision ----> B1 ----------------+--> B2b --> C1 --> C2 --> F1 --+--> M1
guard policy agreed --> C4 ------------------------------------------------+
also:                                  decision 5 --> B2b and later
after M1:   E, F2, R, B3       B3 --> C3, I, J, K, L, M
            C3 --> G, H        G --> Q        F2 --> O, P
other:      S and an agreed definition --> T       a tested replacement --> N
```

A does not block M1. S merges before the first SDK code merges.

**Decisions.** Rows 2 and 3 are settled.

| # | Question | Proposal or decision | Needed for |
|---|---|---|---|
| 1 | Who coordinates claims? | Lokee86 | New claims |
| 2 | What happens when an enabled plugin cannot load its tool guard? | Disable that plugin’s tools and warn in chat (Seam 5) | C4, M1 |
| 3 | Does refusal also block actions outside that plugin? | No. Native tools and unrelated plugins remain available | C1, C4 |
| 4 | Can the bundled runtime ship `pydantic`? | Yes. `hermes_sdk` needs it (item B1) | B1 |
| 5 | Does this goal replace the "contained shim" rule for SDK work? | Yes. Please confirm | B2b and later |
| 6 | Which checks are required on `feature/plugin-sdk`? | A maintainer sets them | First code PR |

Detail follows.

---

Source pins: Mercury `feature/plugin-sdk` at `b50c52df` (includes #787). Nous Hermes Agent at `ce0bcaef` (PR 173060). The line numbers are correct at these commits. Check them again after the branch moves.

Short paths: `py/` = `crates/python-host/src/`, `eng/` = `crates/engine/src/`, `gw/` = `crates/gateway/src/`, `nous:` = the Nous tree.

Marks: **PROPOSED** means that we recommend it and no part is undecided. It becomes frozen when a maintainer accepts it. **OPEN** means that one or more parts are undecided.

## 1. Requirements

This plan follows these requirements. Please correct any that is wrong.

- When a guard cannot load, the plugin must never serve its tools without that guard. Warn in chat. This applies to legacy plugins too.
- A recognised part is not a supported part.
- A, D and B2a start first. The full router and the Python binding design stay open until B2a has results.
- An unchanged SDK plugin runs end to end early, and is compared with `TestHost`.
- The scope of the first milestone stays small.
- As much as possible is in Rust and mimics the Python APIs. The Python part of the installation stays small.
- No new FFI and nothing unusual.
- The bundled Python moves to 3.14.
- Mercury's memory extras move to plugin surfaces in the SDK.
- `pydantic` is added if it is necessary. The user experience is important.

**An earlier rule (decision 5).** The discussion in #680 allowed temporary shims that are well contained and easily removed. This SDK is the canonical plugin surface, not a temporary shim. So we propose that parts of it live in Core. Please confirm.

## 2. Feature branch and claim rules

**Branch.** The work happens on `feature/plugin-sdk`, which a maintainer created.

- `Build`, `Standards` and `Security` run on `pull_request` with type `labeled` and no branch filter (`.github/workflows/build.yml:6-7`, `standards.yml:6-7`, `security.yml:7-8`).
- So a PR into the feature branch can run them. A maintainer adds the `run-ci` label (`build.yml:34`, `standards.yml:21`, `security.yml:23`).
- A direct push to the branch does not start them. Their `push` triggers name `main` and, for `Build`, version tags (`build.yml:3-5`, `standards.yml:4-5`, `security.yml:9-10`).
- Branch protection is not in the files. A maintainer sets it.
- Merge `main` into the branch frequently.

**Claim rules (OPEN until decision 1).**

1. One item has one owner. Claim it before you start.
2. The coordinator records each claim in one public list and approves each split.
3. A claim lapses after 2 weeks with no update (a message, a push or a draft PR). Time in review does not count.
4. Release your item when you stop.
5. A person owns each claim. If AI agents help, the person answers for their work.
6. You can design an item early. Merge it only after the items that it needs.

"Red on base" means that the new test fails on the base commit of the PR.

## 3. First milestone: one tool plus one guard

The plugin is the B2a fixture: one tool, and one `tool.before_call` guard that blocks. M1 uses no source change in that plugin.

**Items:** B1, B2b, C1, C2, F1 and C4. S merges before them.

**Router.** From the code, a tool and a guard use `tools/call` and `hermes/hook`. Both exist today. So M1 needs no service router. If the slice calls a service, build only that one.

**Done when (all on a real Mercury run, with a stand-in model):**

1. The unchanged plugin installs, and its tool runs.
2. The guard blocks one call and allows another. It also covers Mercury's own tools.
3. Schemas, validation errors, guard decisions, cancellation and cleanup are compared with the real Hermes loader and with `TestHost`. Each difference is listed.
4. When a guard cannot load, Mercury disables that plugin’s tools and warns in chat. A native tool and a tool from another plugin still work.
5. The upstream bridge serves no tool of a guard plugin, SDK or legacy.
6. The regression of item S passes.

Nothing outside this slice goes into M1.

## 4. Foundation seams

### Seam 1: the load seam (PROPOSED)

**Today.** `PluginHost.activate` calls `load(plugin_dir, name).register` (`py/host.py:340-341`). An SDK plugin has no `register` function.

| Kind | Places |
|---|---|
| Producers | Activation (`py/host.py:340-341`), memory replay (`:579`), worker imports (`:52-60`), upstream bridge (`eng/plugins/runtime.rs:521-529`) |
| Caches | `self._register` (`py/host.py:340`), activation per revision (`eng/plugins/runtime.rs:363-365`), hook names read at `initialize` (`eng/mcp.rs:254`) |
| Early return | A session is open, or no provider exists (`py/host.py:570-573`) |

**Contract.** One function, `entries(module)`, gives an activation entry and a memory entry, each with the shape of `register(ctx)`.

- The module is an SDK plugin if `plugin` is a `hermes_sdk.Plugin`.
- A `register` function that the `Plugin` does not own wins, as in Nous (`nous:hermes_cli/plugin_sdk/runtime.py:25-34`).
- For a legacy plugin, both entries are `module.register`.
- For an SDK plugin, the memory entry calls only the memory factory (`nous:hermes_cli/plugin_sdk/runtime.py:127-145`). Until item G, it refuses.
- The reader holds one table (declaration kind to handler). It never probes a registrar (`py/registration_compat.py:39-47`).

### Seam 2: how Mercury supplies `hermes_sdk` (OPEN, B2a decides)

**Today.** There is no `hermes_sdk` module (`py/compat.py:655-698`). The import fails with a host note (`py/host.py:225-246`).

**Needs of each shape:**

- One finder supplies `hermes_sdk`. `helper()` installs it (`py/main.rs:118-129`), for the serve process and for workers (`:315`, `:364`).
- Mercury's copy wins over a copy that a plugin brings.
- The surface is the pinned surface, less an explicit "not offered" list. A part on that list gives: "SDK part X is not offered by Mercury".
- Mercury adds no new FFI.

**Two shapes. None is chosen.**

- **(a)** Rust makes the Python-facing types.
- **(b)** A thin layer of unchanged upstream Python declaration files, with the behaviour in Rust.

B2a runs the same fixture against both. No line-count target decides. Both shapes use Nous code, so they need the MIT notice. In both, Mercury writes its own host adapter.

### Seam 3: Rust services and the Rust SDK (OPEN, not frozen)

We do not freeze the router, the service types or the error map before B2a has results. M1 needs none of them.

Each later design must obey these facts:

- Only `mercury-python-host` can declare PyO3. A foundation crate cannot reach an integration (`scripts/check_crate_boundaries.py:13-15`, `:51-52`, `:70-73`).
- The engine sets the plugin and the profile of a call. It does not read them from a Python payload.
- A change of who gives profile authority needs an amendment of ADR-0003 (`docs/decisions/0003-python-plugin-host-process.md:19`, `:52`).
- A service must not send a request to the worker that called it. Non-tool requests run one at a time (`py/main.rs:393-409`), and the engine replaces a stuck worker (`eng/plugin_worker.rs:15`, `:106-113`). This is from the code.

**Rust SDK.** Mercury needs its own Rust plugin surface, which Rust plugins can use. We propose a crate in `crates/support/`, so that `crates/plugins/` can depend on it. Its types and their link to the Python view wait for B2a. A compiled-in load, as for stock plugins (`gw/stock_plugins.rs:95-100`), comes first (item R). A dynamic library needs FFI, so it is not an option.

### Seam 4: what crosses the JSON-RPC line (PROPOSED: the current methods stay)

| Methods | Rust side | Python host side |
|---|---|---|
| `initialize`, `tools/list`, `tools/call` | `eng/mcp.rs:249`, `:276`, `:530-537` | `py/host.py:673-678`, `:479-514` |
| `notifications/cancelled` | `eng/plugin_worker.rs:240` | `py/wire.rs:97-103` |
| `hermes/describe` | `eng/plugins/runtime.rs:264`, `:705` | `py/host.py:516-522` |
| `hermes/hook` | `eng/mcp.rs:522`, `gw/python_memory.rs:1105` | `py/host.py:552-567` |
| `hermes/command` | `gw/slash_commands.rs:689` | `py/host.py:539-550` |
| `hermes/prompt.section`, `hermes/context.reference` | `eng/plugins/contributions.rs:54`, `:99` | `py/host.py:524-537` |
| `hermes/memory.open`, `.call`, `.close` | `gw/python_memory.rs:454`, `eng/python_memory.rs:103`, `gw/python_memory.rs:95` | `py/host.py:569-635` |
| `hermes/history`, `hermes/unload` | `gw/python_memory.rs:437`, `eng/plugin_worker.rs:193` | `py/compat.py:492-533`, `py/host.py:637-664` |
| `hermes/service` (from the host) | `eng/plugin_worker.rs:288-317` | `py/wire.rs:173-197` |

New service shapes come with B3.

### Seam 5: recognised, supported, refused, blocked

| Word | Meaning |
|---|---|
| Recognised | Mercury read the declaration and reports it (`unsupported`, `gw/methods/dispatch.rs:1019`). This is not support |
| Supported | A test shows that the part works in Mercury |
| Refused | Mercury does not run the plugin. It serves none of its tools, on any path |
| Blocked | A loaded guard stops an individual call |

**Decisions 2 and 3.** When an enabled plugin cannot load its guard, refuse that plugin and warn in chat that its checks are absent. Native tools and other plugins stay available. A guard that loaded and then rejects a call or raises an error still blocks that call. If the plugin's process stops, that blocks one call. The plugin is then off for the rest of the turn, and the chat gets a warning.

**What happens today (from the code, not observed):**

| Case | Result | Evidence |
|---|---|---|
| The host fails to load a plugin that is not marked `exclusive`, the plugin passes admission and its bridge loads. A mixed plugin can register memory without `kind: exclusive`, so it also takes this path | The upstream bridge serves its tools and declares no hooks. It serves no tool of a plugin with a guard | `eng/plugins/runtime.rs`, `crates/engine/assets/python_plugin_bridge.py` |
| A plugin without a guard runs through the bridge | The bridge calls `registry.dispatch` without running hooks | `nous:tools/registry.py:1020-1043` |
| Host and bridge both fail | A warning in the chat, and one line on stderr. The turn continues with no guard | `eng/lib.rs` |
| Provenance check fails (drift, revoked, unapproved dependencies) | The plugin does not start. A warning in the chat, and one line on stderr | `eng/plugins/runtime.rs` |
| A shared worker fails its admission check | No connection and no message | `eng/plugins/runtime.rs:517-519`, `eng/mcp.rs:225-227` |
| The plugin tools setting is off | No plugin connection, so no hook | `eng/lib.rs:854` |
| A loaded guard raises or returns an error during a call | The call is blocked | `eng/plugin_hooks.rs` |
| The process of an embedded plugin exits, or is killed after it hangs | The call is blocked. For the rest of the turn the plugin's hooks are not asked and its tools do not run. Other tools run without its checks. An attended chat gets a warning. The next message starts the plugin again | `eng/plugin_hooks.rs`, `eng/plugin_worker.rs` |
| A loaded guard asks for an SDK part that Mercury does not have | The plugin is off until it starts again, with a warning in the chat. A call of its own tool is blocked. Native tools and other plugins stay available | `py/host.py`, `eng/plugin_hooks.rs` |

**Detecting a guard.** Check for a `pre_tool_call` hook or `tool_request` or `tool_execution` middleware. A failed load can leave no registered hooks, so the bridge also checks the manifest and Python source. It also looks for `pre_tool_call` in the plugin's JSON files and in the Python code of its installed packages. It does not look there for the middleware names, because agent libraries use those words for other things.

| Source of that knowledge | Gap |
|---|---|
| Manifest (`provides_hooks`, `provides_middleware`) | A legacy plugin can declare nothing |
| Record from the last good load | None for a plugin that never loaded |
| Profile setting | The user must know about it |

A working guard can still check calls to native tools. Refusing the plugin removes its checks, so the chat warning must say which plugin is off and what continues to run.

**Legacy guards in the bridge.** After the upstream load, the bridge can read `hooks_registered` and `middleware_registered` (`nous:hermes_cli/plugins.py:246-247`). If they show a guard, it serves no tool. The installed upstream agent can differ from the pinned tree.

Caution: a legacy guard plugin that runs through the bridge today will stop. This changes `register(ctx)` behaviour. The requirements in section 1 ask for it.

## 5. Parity table

**Host** is the Mercury engine and Python host. **Desktop/dashboard** is what a user can see and control there. Write "works" only after a test on that host. "Recognised" is not "works". `register(ctx)` plugins and Reliquary run today, and this table does not list their parts.

| Part | Item | Host | Desktop/dashboard | State |
|---|---|---|---|---|
| Load an unchanged SDK plugin | B2b, C1 | partly: a plugin that declares only tools, CLI commands or a memory factory loads, and its tools and setup function run. A plugin with a hook, middleware or another part stays off | shows the list | F1 runs guards |
| Tool, `include`, `available`, cancellation | C2, first PR | works for a plugin with no guard | in the plugin's status, the window is not tested | tested on Linux |
| Setup, cleanup, `spawn` | C2, second PR | works for a plugin with no guard. No service works yet, and each one names itself | the plugin's status shows a failure, the window is not tested | tested on Linux |
| Guard (`tool.before_call`) | F1 | not started | not started | open |
| Disable the affected plugin’s tools when its guard cannot load | C4 | bridge refusal and chat warning | not started | legacy host follow-up open |
| State, settings and secrets read | C3 | not started | not started | open |
| Commands, prompt sections, context references | E | not started | not started | open |
| Other hooks and middleware | F2, O, P | not started | not started | open |
| Memory providers and Mercury memory extras | G, Q | not started | not started | open |
| Transcript reader (`sessions.transcript`) | H | not started | not started | open |
| Durable transcript replay | T | not started | not started | open |
| Model calls, writes, skills | H | not started | not started | open |
| CLI commands, RPC, HTTP routes | I | not started | not started | open |
| Providers, platforms, cron, redaction, approvals, locales | J to M | not started | not started | open |
| Rust SDK for Rust plugins | R | not started | not started | open |

Each PR updates its row.

## 6. Shared files, rules and proofs

| File | Why it collides |
|---|---|
| `py/host.py`, `py/main.rs` | A, B2b, C1 and C2 |
| `eng/plugins/runtime.rs`, `eng/lib.rs`, the bridge | C1 and C4. `eng/lib.rs` has 1,927 lines, and the size limit is 2,000 (`scripts/check-rust-size.sh:11`) |
| Pitlord files, `plugin-sdk-contract.json`, `_SDK_CONTRACT` (`py/host.py:144-183`) | Exact counts and copies |
| Both READMEs, `docs/verification.md`, `Cargo.toml`, `Cargo.lock`, `.github/rust-only-allow` | Shared lists. The two READMEs are the documentation owners of `python-host` (`docs-standard.json:87-95`) |

**Rules (PROPOSED).**

1. Put new behaviour in a new file that your item owns.
2. Name in your claim each shared file that you will change. Keep at most one open PR for each of those files.
3. Put new tests in new files.
4. Never raise a complexity ceiling.
5. Use Pitlord for crate boundaries now. It already checks file ownership and the direction from engine and storage (`tools/pitlord/semantic.json:110-147`). The Cargo check holds the PyO3 rule.

**Each PR also proves this:**

- Where `hermes_sdk.testing.TestHost` covers the part, compare the same plugin there and in Mercury. `TestHost` alone is not proof.
- Legacy `register(ctx)` plugins behave the same. The only exception is the guard rule of C4.
- The S regression and `cargo test -p mercury-reliquary-plugin --features native` pass (`crates/gateway/README.md:1133`).
- The builds with and without the `reliquary` feature work.
- `cargo mutants` and the documentation impact check pass (`CONTRIBUTING.md:126-135`).

## 7. Item cards

Each owner is open, unless the card shows a claim.

### A. Python 3.14

- **Claim:** in progress, Spiritsong.
- **Now:** The pin is 3.13.18 (`scripts/python-runtime.sh:11`, `scripts/python-runtime.ps1:6`). The supported targets are macOS arm64, Linux x86_64 and Windows x86_64 (`python-runtime.sh:13-14`, `python-runtime.ps1:7`). The host adds installed packages with no ABI check (`py/host.py:724-725`). `_accepted` does not catch `NameError` (`:63-67`).
- **Result:** The host and the packages use 3.14. Old compiled packages give a clear message and a way to install them again.
- **Touches:** runtime and package scripts, `py/host.py` (`_accepted`, `start`), docs.
- **Needs first:** nothing.
- **Done when (red on base):**
  - On each supported platform, the shipped package reports 3.14, loads a compiled dependency and passes its smoke script.
  - An upgrade test starts from a profile with 3.13 packages. It gets the reinstall message, installs again and loads.
  - A legacy plugin with a type-check-only annotation on a callback loads and runs.
  - The WhatsApp and Reliquary package steps work (`scripts/package-macos.sh:37`, `:61`).
- **Note:** if B1 merged first, this PR pins `pydantic` again for 3.14.

### B1. `pydantic` in the bundled runtime

- **Why:** `hermes_sdk` needs it at import (`nous:hermes_sdk/tools.py:37-38`). As a plugin dependency, the user approves it for each plugin commit (`eng/plugins/provenance.rs:366-382`).
- **Result:** one pinned `pydantic` and `pydantic_core` in each package, with checksums and licences.
- **Needs first:** decision 4. It pins for the Python version on the branch.
- **Done when (red on base):** on each supported platform, the embedded host imports it with no packages folder and no network.
- **Open:** a plugin folder is first on the path (`py/host.py:724-725`). We propose a clear refusal for another `pydantic` version in an SDK plugin.

### B2a. `hermes_sdk` prototype (no PR)

- **Claim:** in progress, Spiritsong. A claim on B2a does not claim B2b.
- **Result:** a report with the fixture and the results. A maintainer then selects shape (a) or (b).
- **Scope:** `Plugin.tool`, `tool.before_call`, `ToolCall`, `ToolParams`, `ToolError`, `ToolBlock`, the `ToolProposed` classes and one base class with the shape of `MemoryProvider`. Python 3.14, no network.
- **Touches:** no shared file on a merged branch.
- **Needs first:** nothing.
- **Criteria** (6 and 7 are measurements. Each other criterion must pass):
  1. An unchanged fixture plugin imports and activates, also in a `spawn` worker.
  2. The unchanged `tools.py` works with a `ToolCall` and `Services` made in Rust. About 20 tool signatures give the same schemas and error texts as Nous.
  3. Dataclass fields, `match` patterns, `isinstance` and abstract base classes behave as in Nous.
  4. No new async crate and no change to the PyO3 rule.
  5. No Nous Python is copied, other than `tools.py`.
  6. Report the Rust lines against the Python lines that they replace.
  7. Report the hand-written Python lines, and Python code in Rust strings.
  8. Clippy passes with warnings as errors. No `unsafe`, no new `allow`, no `unwrap` or `expect` in production code.
  9. One unchanged SDK plugin with one tool and one working guard runs through the real Hermes loader and Mercury's loader, with a stand-in model. Compare tool schemas, validation and error text, the guard decision (blocked and allowed), cancellation and cleanup. `TestHost` is a third column. The Mercury wiring is throwaway code.
- **Note:** criterion 5 applies to shape (a). Shape (b) can copy unchanged declaration files, with the licence and a SHA-256 list.

### B2b. The `hermes_sdk` import layer

- **Result:** the imports that M1 needs work in the host and in workers, in the selected shape. The other parts are on the "not offered" list.
- **Needs first:** B1, the decision after B2a and decision 5.
- **Test source:** a committed snapshot of names, signatures, fields, defaults and base classes from the pin. CI needs no network and no Nous checkout.
- **Done when (red on base):**
  - The offered surface matches the snapshot.
  - A part on the list gives the "not offered" message. This includes lazy exports of `agent.*` modules that Mercury does not have (`nous:hermes_sdk/providers.py:121-180`).
  - A `spawn` worker imports `hermes_sdk`.
  - A `hermes_sdk` folder in the plugin packages does not win.
- **Note:** a copied `.py` file needs its own line with a reason in `.github/rust-only-allow`.

### C1. Load, report and refuse

- **Result:** Mercury reads a `Plugin`. It reports what it recognises, and refuses what it cannot run safely. Nothing is "supported" only because C1 reads it.
- **Refused until supported:** hooks with an answer type (`nous:hermes_sdk/hooks.py:439-451`), middleware, `redaction_patterns`, `session_env`, `approval_transport`.
- **Touches:** `py/host.py:335-344`, `:192-202`, `:244-257`, a new reader, `eng/plugins/runtime.rs:49-78`, the bridge.
- **Needs first:** B2b.
- **Done when (red on base):**
  - A plugin with a CLI command activates, and the list shows `sdk:cli_command` as not supported.
  - A plugin with middleware serves no tool, the error names it, and `setup` does not run.
  - The bridge serves no tool of an SDK plugin and does not run its `setup`.
  - A memory package runs no `setup` and shows `sdk:memory`.
  - A module with its own `register` uses it.
  - A new contribution name does not fail the full read.
- **Bridge:** it reads the plugin's files before `_load_plugin`, which runs `setup` (`nous:hermes_cli/plugin_sdk/runtime.py:157-164`). No module code runs for that check.

### C2. Tools and setup

- **Result:** `Plugin.tool`, `include`, `setup`, cleanup, `spawn`, `ToolCall`, `ToolError` and `available` work. A `Services` member that is not ready gives a clear error.
- **Needs first:** C1.
- **Split:** two pull requests. The first one runs tools: `Plugin.tool`, `include`, `ToolCall`, `ToolError`, `available`, cancellation and the message for a long name. The second one runs `setup`, cleanup and `spawn`, and gives the error of a `Services` member.
- **Facts:** cancel stops only awaitables, and SDK tools are synchronous, so an SDK tool reads `ctx.interrupted`. `requires_env` hides a tool of a `register(ctx)` plugin, but only describes it in the SDK (`nous:hermes_sdk/plugin.py:566-569`).
- **Done when (red on base):**
  - A test installs a local plugin through `install_checkout` (`eng/plugins.rs:438-446`), and the tool runs.
  - Bad arguments give a tool error, and the function does not run.
  - A cancelled call shows `interrupted`.
  - Cleanup runs one time on unload, also after a `setup` failure.
  - A tool name that is too long gives a message with the limit.

### F1. The guard: `tool.before_call`

- **Result:** `ToolBlock` works through `hermes/hook`.
- **Needs first:** C2.
- **Done when (red on base):**
  - The guard blocks one call and allows another, also for a Mercury tool.
  - A guard that raises blocks the call.
  - `RequestApproval` for a tool that the plugin does not own blocks it (`eng/plugin_hooks.rs:75-78`). Report this difference from Hermes.

### C4. Disable the affected plugin’s tools and warn in chat

This item is a new split. It does not need the SDK, because the gap exists for legacy guards today.

- **Now:** the table in Seam 5.
- **Result:** when a guard cannot load, Mercury disables that plugin’s tools and warns once per chat session.
- **Touches:** engine plugin loading, admission checks and the upstream bridge.
- **Done when (red on base):**
  - When a legacy guard fails to load, the bridge serves none of its tools. A native tool and another plugin’s tool still work.
  - The same when the provenance check fails or the worker gives no connection.
  - Intentionally disabling the plugin or turning off plugin tools gives no failure warning.
  - A healthy plugin and a second profile behave as before.

### S. Reliquary gateway regression (first merge)

- **Now:** one test (`crates/gateway/tests/websocket.rs:1417-1419`) covers project capture (`:1478-1508`), session resume and restarts (`:1591`, `:1824`, `:1866`). It creates one named profile (`:1438`), so it does not show isolation between two profiles.
- **Result:** a real gateway regression for project routing, session switches, restarts and profile isolation. The native plugin and a `register(ctx)` plugin are active.
- **Touches:** a new test file.
- **Needs first:** nothing.
- **Done when:** it passes on the base, and fails when routing or isolation is broken on purpose. CI runs it with the `reliquary` feature, which is a default gateway feature (`crates/gateway/Cargo.toml:20`).

### T. Durable transcript replay

- This is not the SDK transcript reader, which reads stored rows (`nous:hermes_sdk/services.py:583-595`).
- **Our reading (OPEN):** a consumer gets each committed turn, also after a failure or a restart. Please confirm before a claim.
- **Related code:** `gw/python_memory.rs:477`, `crates/library/src/memory_plugin.rs:114-130`.
- **Needs first:** S and an agreed definition.

### D. Read `pyproject.toml` dependencies

- **Now:** Mercury reads two lists in `plugin.yaml` (`eng/plugins.rs:1273-1275`). In Nous, `pyproject.toml` wins (`nous:pm/plugin_declarations.py:172-201`). The host runs `pip` (`py/host.py:740-747`), so markers apply to the host Python.
- **Result:** Mercury reads `[project].dependencies` and `requires-python`. It drops `hermes-agent`. The list goes through the current approval.
- **Touches:** `eng/plugins.rs` (`read_package`), `eng/plugins/provenance.rs`, `toml` as an engine dependency, docs.
- **Needs first:** nothing.
- **Done when (red on base):**
  - A package with only `pyproject.toml` installs after approval.
  - A dependency with a false marker is not installed, and one with a true marker is.
  - A `requires-python` that excludes the host Python refuses the install with a message.
  - `hermes-agent` is dropped, also with a marker or an extra.
  - A requirement that starts with `-` does not reach `pip`.
  - A plugin that was installed before stays trusted until its next update.
- **Caution:** provenance compares the list again (`eng/plugins/provenance.rs:452-456`). Without the last test, this item can stop installed plugins, and also their guards.
- **Note:** a fixture file named `pyproject.toml` fails the Rust-only check. Write it from the test code. Do not raise the ceiling of `install_checkout_with_enabled`.

### B3. The service router (after M1)

- **Result:** only the router parts that the next slice needs. The design is not frozen.
- **Facts for the design:** the service channel is on only with a chat route (`eng/plugins/runtime.rs:679-681`). The engine refuses a fifth call at once (`eng/plugin_worker.rs:21`, `:290-292`). Each error becomes `RuntimeError` (`py/main.rs:149-151`). The host reads `kwargs.timeout` (`py/wire.rs:186-188`).
- **Needs first:** M1.

### Later items

A full card comes before each claim.

| Item | Content | Needs first |
|---|---|---|
| C3 | State, settings read, secrets read. Only names that the manifest declares | B3 |
| E | Slash commands, prompt sections, context references | M1, C2 |
| F2 | Other tool hooks. `edit_args` needs a new Rust sink | M1, F1 |
| G | Memory providers. A package with no `kind` differs today (`nous:hermes_cli/plugins_manifest.py:289-301`, `eng/plugins/runtime.rs:357-359`) | C3 |
| H | Model calls, writes, transcript reader, skills. One claim for each | C3 |
| I | CLI commands, RPC, HTTP routes | B3, C2 |
| J | Providers, one claim for each family | B3, C2 |
| K | Platforms and buttons | B3, C2 |
| L | Cron, blueprints, idle tasks, messaging | B3, C2 |
| M | Redaction, approval transport, session environment, locales, auxiliary tasks | B3, C2 |
| N | Tighten the legacy registration rule in Pitlord | A replacement that tests prove |
| O | Other hooks, one claim for each family | F2 |
| P | Middleware | F2 |
| Q | Move Mercury's memory extras to the SDK. Reliquary stays in operation | G, S |
| R | Rust declaration trait, then ports of stock plugins in separate PRs | M1, C2 |

## 8. Risks

1. **Native tools continue without the missing checks.** The chat warning needs to make that clear.
2. **Some legacy guards cannot be identified** before a first good load.
3. **A long branch moves away from `main`.** The porting bot changes `main` frequently.
4. **Review limits the speed.** We propose at most one PR in review for each owner.
5. **The SDK is a beta.** `API_VERSION` is `0.1.0-beta` (`nous:hermes_sdk/__init__.py:72`).
6. **Shape (a) or (b) can fail** the comparison. B2a can also show that it does not decide.
7. **Scope can grow.** M1 takes only its own slice.
8. **Many provider plugins cannot import today** (`py/compat.py:679-697`).

## 9. Other open questions

1. Can Mercury vendor unchanged Nous files with the MIT notice? In #680, the shape of the SDK was not yet known. It is public now.
2. Do we keep `hermes.plugin.sdk` version 1 as the legacy contract, apart from the Nous SDK? We propose yes.
3. flownium: can the porting bot stay off claimed items and their files?
4. Memory extras: a Python API, a Rust contract, or both? We propose a Mercury contract, not additions to `hermes_sdk`.
5. Are new naming exceptions for the `hermes_sdk` literals acceptable?
6. We have a request to "Port all of the stock plugins". Which plugins does it mean, because the stock plugins are Rust crates?
7. Who moves the Nous pin, and when? Is there another Nous SDK interface that can change Seams 3 and 4?

## Related docs

- [Maintainer map](maintainer-map.md)
- [Python plugin host protocol](../crates/python-host/README.md)
- [One host process for each Python plugin](decisions/0003-python-plugin-host-process.md)
- [Contributor guide](../CONTRIBUTING.md)

## Notes

**Evidence level: Prepared.** The plan and the contracts are proposals. We wrote them from a read of the code, with no build, test, Mercury run or plugin run.

- Mercury citations were checked at `b50c52df`, the head of `feature/plugin-sdk` at that time. The cited Nous files match commit `ce0bcaef`.
- The table "What happens today" comes from the code. It is not observed.
- B2a is in progress. This plan uses none of its results.
- The requirements in section 1 come from maintainer discussion that is not all on GitHub.
