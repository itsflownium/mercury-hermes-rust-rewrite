# Find the code for your change

[Mercury documentation](INDEX.md)

## Purpose

Start with the behavior you want to change. Each row points to the code that owns it and a test or guide to verify it.

## Overview

Read [How a chat runs](architecture.md) for the relationship between the desktop, gateway, engine and catalog. Run the [starter test](../CONTRIBUTING.md#run-your-first-test) to verify your toolchain.

| Change | Start here | Verify |
| --- | --- | --- |
| Managed deployments | [Administrator policy](../crates/support/policy/src/lib.rs), [child process controls](../crates/support/sandbox/src/lib.rs) and [metrics](../crates/support/operations/src/lib.rs) | [Operations guide](ops/managed-deployments.md) |
| Gateway contracts | [Wire types](../crates/support/protocol/src/lib.rs) and [Rust client](../crates/support/client/src/lib.rs) | [Compatibility tests](COMPATIBILITY.md) |
| Agent evaluation | [Scripted provider](../crates/engine/eval/src/fixture.rs) and [scorecard](../crates/engine/eval/src/lib.rs) | `cargo test -p mercury-eval` |
| Chat display or composer input | [Desktop entry point](../crates/desktop/src/main.rs), [chat view](../crates/desktop/src/chat_view.rs), and [desktop gateway client](../crates/desktop/src/remote.rs) | [Desktop interaction tests](../crates/desktop/src/interaction_tests.rs) and [build and run](../README.md#build-from-source) |
| Keyboard focus or model picker layout | [Keyboard focus](../crates/desktop/src/keyboard_focus.rs) and [model picker](../crates/desktop/src/models/picker.rs) | [Focus tests](../crates/desktop/src/keyboard_focus.rs) and [software-rendered screenshots](../crates/desktop/src/screens/visual_tests.rs) |
| Workspace search or review | [Search rules](../crates/engine/src/tools/search.rs) and [diff previews](../crates/desktop/src/git/preview.rs) | [Workspace guide](local-runtime.md#search-the-workspace) and [search tests](../crates/engine/src/tools/tests/search_files.rs) |
| File mentions and tool activity | [Files pane](../crates/desktop/src/files.rs), [reference expansion](../crates/engine/src/references.rs) and [tool summaries](../crates/desktop/src/tool_summary.rs) | [File mentions](local-runtime.md#mention-a-workspace-file), [pane tests](../crates/desktop/src/interaction_tests/files_pane_tests.rs) and [transcript tests](../crates/desktop/src/tool_summary_view_tests.rs) |
| Fenced code in replies | [Code block controls and tests](../crates/desktop/src/ui/code_blocks.rs) | [Copy a code block](local-runtime.md#copy-a-code-block) |
| Model replies, tool calls, or approvals | [Agent engine](../crates/engine/src/lib.rs), [inference](../crates/engine/src/inference.rs), [tools](../crates/engine/src/tools.rs) | [Turn tests](../crates/engine/tests/turn.rs) with a local model fixture |
| Outbound model streams | [Turn plan](../crates/engine/src/turn_plan.rs), [decoder](../crates/engine/src/provider/decoder.rs), [Chat Completions](../crates/engine/src/provider/chat.rs), [Anthropic](../crates/engine/src/provider/anthropic.rs) and [Responses](../crates/engine/src/provider/responses.rs) | [Provider tests](../crates/engine/src/provider/tests.rs) and [turn tests](../crates/engine/tests/turn.rs) |
| Imported messaging settings | [Preview and package checks](../crates/library/src/import/preview/messaging.rs) and [Desktop notices](../crates/desktop/src/platforms.rs) | [Migration guide](../crates/library/README.md#review-messaging-connections) and [profile import tests](../crates/library/src/import/apply/tests.rs) |
| Chat titles, saved history, projects, or profile data | [Session library](../crates/library/src/lib.rs) and [storage guide](../crates/library/README.md#storage-and-concurrency) | [Library tests](../crates/library/src/tests.rs) and the [title walkthrough](../CONTRIBUTING.md#run-your-first-test) |
| Authenticated gateway requests, admission, or reconnect | [Gateway core](../crates/gateway/src/lib.rs), [admission](../crates/gateway/src/authority.rs), and [gateway API](../crates/gateway/README.md#supported-operations) | [Gateway WebSocket tests](../crates/gateway/tests/websocket.rs) and [verification commands](../crates/gateway/README.md#verification) |
| Profile RPCs and permissions | [Registration](../crates/gateway/src/profile_registry.rs), [dispatch](../crates/gateway/src/methods/dispatch.rs) and [parameters and errors](../crates/gateway/src/rpc.rs) | [Profile tests](../crates/gateway/src/methods/tests/profile.rs) and [Teams authorization](../crates/gateway/src/teams/actions.rs) |
| Inbound OpenAI text requests | [Gateway run access](../crates/gateway/src/http_runs/adapter.rs), [stock adapter](../crates/plugins/openai/src/lib.rs) and [profile setup](../crates/gateway/README.md#optional-openai-text-api) | [HTTP and official SDK fixtures](../crates/gateway/tests/http_runs/openai.rs) |
| Local gateway startup or diagnostics | [Profile launcher](../crates/gateway/src/owner/mod.rs), [gateway state](../crates/desktop/src/local_gateway.rs), [settings controls](../crates/desktop/src/ui/gateway_controls.rs) and [desktop recovery](local-runtime.md#diagnose-a-gateway-startup-failure) | [Owner process tests](../crates/gateway/tests/owner.rs) |
| Shared channel rules or one messaging service | [Shared messaging](../crates/gateway/src/messaging), the [adapter contract](../crates/gateway/ADAPTER_CONTRACT.md), [adapter crates](../crates/plugins), and [stock registration](../crates/gateway/src/bundled.rs) | [Core conformance](../crates/gateway/src/messaging/conformance.rs) and [Slack conformance fixtures](../crates/plugins/slack/tests/conformance) |
| Existing headless Telegram transport | [Gateway Telegram host](../crates/gateway/src/telegram_host.rs), [shared Telegram crate](../crates/telegram), and [headless setup](../crates/gateway/README.md#headless-telegram) | Tests beside the [transport worker](../crates/gateway/src/telegram_host/worker/tests.rs) |
| Embedded Python plugin startup, protocol, or registration | [Host protocol](../crates/python-host/README.md), [host executable](../crates/python-host/src/main.rs), and [plugin setup](../README.md#python-plugins) | [Host process tests](../crates/python-host/tests/plugin.rs) with the configured Python runtime |
| Reliquary enrollment or memory retrieval | [Gateway profile memory](../crates/gateway/src/profile_memory.rs), [Reliquary integration](../crates/plugins/reliquary), and [operator guide](../crates/gateway/README.md#profile-memory-provider) | [Reliquary checks](../crates/gateway/README.md#verification) |
| CLIProxyAPI provider or launchers | [Provider plugin](../crates/providers/cliproxyapi/src/lib.rs), [launcher](../crates/providers/cliproxyapi-launcher/src/bin/gateway.rs), and [parity spec](../crates/providers/cliproxyapi/PARITY_SPEC.md) | [Plugin completion gates](../crates/providers/cliproxyapi/PARITY_SPEC.md#plugin-completion-gates) |
| Settings › About versions, a saved machine's version, or the app updater | [App updater](../crates/desktop/src/updates.rs) and [per-machine versions](../crates/desktop/src/machine_versions.rs) | [Version disclosure tests](../crates/desktop/src/machine_versions/tests.rs) |
| Build, install, or release behavior | [Build instructions](../README.md#build-from-source), [packaging scripts](../scripts), and [Build workflow](../.github/workflows/build.yml) | [Development and release](development.md) |

## Related docs

- [Implementation coverage and recovery tests](verification.md)
- [Architecture decisions](decisions/INDEX.md)
- [Documentation update procedure](documentation-procedure.md)

## Notes

For a new stock messaging adapter, keep the service-specific code in its own crate under `crates/plugins/`, fill out the shared conformance cases, and wire the descriptor into the bundler.
