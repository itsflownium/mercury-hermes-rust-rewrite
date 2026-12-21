# How a chat runs

[Mercury documentation](INDEX.md)

## Purpose

Follow a native desktop chat from Send to a saved reply so you can find the owner of a change.

## Overview

The desktop runs the Iced interface. Each local profile has a gateway process that manages chats for that profile and can outlive a desktop window. The engine runs a turn, which is one prompt and the resulting model and tool work. The session library supplies the profile's catalog of chats and projects.

```mermaid
flowchart LR
    Desktop["Desktop chat window"] -->|Send and reconnect| Gateway["Profile gateway"]
    Adapter["Messaging adapter"] -->|Normalized intake| Gateway
    Gateway -->|Run an admitted turn| Engine["Agent engine"]
    Engine -->|Persist turn and authority| Database["Profile mercury.db"]
    Gateway -->|Read and update catalog| Library["Session library"]
    Library --> Database
    Gateway -->|Events and snapshots| Desktop
```

## Send, run, and save

1. **Connect to a profile.** The [desktop's local connection](../crates/desktop/src/local_gateway.rs) finds or starts the profile owner. The [desktop client](../crates/desktop/src/remote.rs) sends `prompt.submit` with the chat and a stable submission ID. The [gateway client and API reference](../crates/gateway/README.md#connect) describe authentication and compatibility for other clients.
2. **Admit the prompt.** The [gateway's authority code](../crates/gateway/src/authority.rs) checks the profile, chat and request identity, captures the model settings, and commits the admission before starting work. Reusing an admitted submission ID with the same input returns its existing receipt. A conflicting input returns `admission_conflict`. A busy chat can accept queued work. The gateway requires both submission and interruption permissions for an interrupting send. A message that names the running turn with `interrupt_admission_id` is admitted beside it and stops it once stored, so it takes the next execution slot ahead of the work already waiting, alone, and a retry of it replays the same admission instead of stopping a turn twice.
3. **Run the turn.** The [gateway](../crates/gateway/src/lib.rs) drives [the engine session](../crates/engine/src/lib.rs), which builds model requests, handles tools and streams progress. The gateway tracks the live turn and routes approval and cancellation to that execution. A channel adapter supplies normalized input to the same owner through [the messaging contract](../crates/gateway/ADAPTER_CONTRACT.md).
4. **Persist the result.** The [engine writer](../crates/engine/src/history.rs) uses the [SQLite store](../crates/engine/src/db.rs) for the transcript and gateway authority. The [library](../crates/library/src/lib.rs) owns catalog entries such as titles and project membership. Settings, drafts, and attachments have their own files. The [storage guide](../crates/library/README.md#storage-and-concurrency) covers layout, locks and migration.

The [transcript search index](../crates/engine/src/history_search.rs) updates in the same transaction as the turn. Appending a tool result leaves earlier messages and their full-text postings in place. Edits, truncation and hidden entries update or remove their positions. A writable connection upgrades the triggers in older profiles under the SQLite writer lock. This preserves existing transcripts and receipts, the profile format and full synchronization on commit.

Each conversation keeps its request history in `usage.jsonl`. The [usage reader](../crates/engine/src/usage/ledger.rs) keeps up to 128 summaries in memory for token totals and adaptive prompt caching. It verifies the open file's identity, size and timestamps under the ledger lock. On Windows it streams the locked file through SHA-256 before trusting cached totals, so a same-length edit anywhere in the ledger is detected even if the write time is restored. A restart, replacement or changed stamp causes a fresh read one complete record at a time. A crash can leave an unfinished final line. Readers ignore it and the next append removes only that tail.

For compaction, the [context estimator](../crates/engine/src/context/text_cost.rs) weights punctuation and common East Asian scripts separately from Latin prose. It samples long inputs to bound repeated estimates and checks every character when splitting a summary request. The [context manager](../crates/engine/src/context.rs) caches window limits for up to 512 recently used routes. Provider usage records remain the source for billing.

The engine saves the system instructions and ordered tool definitions before a conversation's first model request for each acting profile and access scope. Later turns and gateway restarts reuse that snapshot. Recall, attachments and channel context follow the current turn. Owner-authored channel policy and explicitly selected skills can supply instructions for that request. A selected skill is read to its last line from the same unchanged document within the channel size limit, or the turn refuses before inference. Each tool call still needs a current implementation and permission to run. The private profile client can request a fresh snapshot at an idle boundary. Automatic transcript compaction preserves the snapshot while updating the conversation summary.

Plugin prompt text joins this snapshot before the first model request. A fresh snapshot collects the current prompt sections and context reference registrations. A saved reference resolver can run only while its registered plugin generation is still active.

The [turn plan](../crates/engine/src/turn_plan.rs) determines the input mode, snapshot scope and available tools. On a cache miss it reads profile instructions and walks the workspace on a blocking worker. Restricted turns skip both sources. The saved catalog describes what the model can request. The engine checks current grants, tool ownership and definitions again before execution.

The [engine route resolver](../crates/engine/src/inference.rs) keeps endpoint, model, group, and transport together for native and nested inference. The [gateway](../crates/gateway/src/provider_catalog.rs) supplies the saved profile or session choice and fences queued work against changed endpoint authority. Each provider request shares classified recovery for a rejected managed credential or a short transient failure. The conversation driver checks a fallback's context window before sending and retains partial output in the terminal receipt when a turn stops.

A [stream decoder](../crates/engine/src/provider/decoder.rs) follows one protocol for the request. It records partial output before propagating a parser error. This prevents fallback from repeating work after a text delta, a tool call or another committed output. [Media conversion](../crates/engine/src/provider/media.rs) receives captured content and never opens files or invokes tools.

The [profile method registry](../crates/gateway/src/profile_registry.rs) supplies discovery names, typed method identifiers and the baseline transport rules. Duplicate wire names and missing handler arms are compile errors. [Dispatch](../crates/gateway/src/methods/dispatch.rs) also checks the requested operation. For example, reading the terminal size and setting its width have different permissions. Team policy, session grants and provider administration remain separate checks.

## Reconnect and recover

- An approval or clarification follows one engine deadline across clients and delegated turns. The [gateway](../crates/gateway/src/turn_control.rs) checks the live admission, route, generation, actor and workspace before settling it. Withdrawing tool access while a prompt is open prevents execution.
- [Recovery](../crates/gateway/src/authority/recovery.rs) preserves the submitting actor when work is delegated. A private workspace can travel with its chat. A queued turn for a different external workspace stays parked until the original path is available.

- At startup, the [desktop](../crates/desktop/src/session_catalog.rs) uses one [catalog snapshot](../crates/library/src/catalog_snapshot.rs) for onboarding, project selection, local tabs, the active chat and the sidebar. An explicit window request takes priority over the saved tab and last active chat. Each refresh reads fresh metadata. Remote connections restore their own chat lists.
- Each [desktop watcher](../crates/desktop/src/changes.rs) registers before its first scan. After a catalog commit the library replaces an empty `.mercury-catalog-changed` file. A background reader checks the database revision and current notification preferences. The primary window also watches for completed `.uri` handoffs. A check every minute covers missed events. If a watch fails, Mercury retries every second for handoffs and every two seconds for profile updates.
- The [sidebar](../crates/desktop/src/chat_view/listing.rs) searches the local catalog immediately. For remote chats it waits 150 ms after the last edit, then requests one listing. Clearing the search or changing the archive filter refreshes immediately. A reply can update chats, projects, profiles or errors only while the connection, chat and listing request are still current.
- For a hosted gateway with cursor paging, the [desktop client](../crates/desktop/src/remote.rs) keeps the first occurrence of each chat ID and passes the next cursor back when it reaches the requested limit. A repeated cursor or a page with no new chats ends that listing.
- When replaying a saved Responses turn, the engine preserves the phase of each assistant message, including a progress update before a tool call. Older turns that lack phase information can still be replayed.
- A client disconnect releases its connection. The gateway can continue a turn and serve a reconnecting client. Fetch a current session snapshot if the event cursor falls out of the replay window or belongs to a previous gateway instance.
- Reconnecting does not transfer approval authority. The gateway checks the actor, profile, session, route, workspace and execution generation before accepting an answer. If a queued turn belongs to another workspace, restore that workspace before resuming it. A session's own workspace moves with its profile; an external project directory does not.
- Reopening a chat loads saved native admissions and turn history. A retry of a completed submission can return the original admission ID and terminal receipt. If the gateway can no longer prove the outcome of an in-flight admission, it marks it `unknown` and holds queued work. The attached native client can settle it using the admission and execution generation after checking any external effects. [Recovery procedure](local-runtime.md#recover-a-chat-without-resending)
- Catalog and conversation writers have distinct locks. A busy conversation can return `session_busy` if another process still holds its exclusive conversation lock. [The restart test](../crates/gateway/tests/websocket.rs) exercises these client-facing contracts. Look for `native_turn_survives_reconnect_approval_and_restart_with_rust_history`.

The engine reads `skills.index_desc_limit` from the active profile’s `config.yaml` when listing skills or checking a new description. The default is 60 characters and the maximum is 1024. Full skill reads preserve the original description. Existing descriptions remain usable after the setting changes.

The gateway and desktop launchers consume deployment reporting credentials before registering plugins or starting workers. Only the standalone default-profile gateway starts the sender. It reports the owner’s cached readiness to the configured receiver. [Deployment status reports](../crates/gateway/README.md#deployment-status-reports)

## Dependency direction

The [language resolver](../crates/engine/src/language.rs) supplies locale defaults for desktop and terminal help. Desktop owns the [translation catalog](../crates/desktop/src/i18n/catalog.rs) and applies it at presentation boundaries. Keep identifiers, credentials, model names and user text out of translation lookups. System instructions ask the model to follow the script of a Chinese request unless the user specifies otherwise. This avoids imposing a desktop preference on other clients of the same gateway.

[History search](../crates/engine/src/history_search.rs) uses literal substring matching for queries containing Han characters. This can scan more rows than the normal full-text index. The same authorized conversation list, role filters, page limits and snippet boundaries apply. The two scripts are searched as written without conversion.

- The desktop and the gateway bundler assemble features. The bundler registers the stock adapters in [bundled.rs](../crates/gateway/src/bundled.rs). The core target starts at [lib.rs](../crates/gateway/src/lib.rs), although its manifest lives in [gateway/core](../crates/gateway/core/Cargo.toml).
- Engine and storage are foundations. They can use focused lower-level crates and shared support. They stay independent of the desktop, gateway, Python host, Telegram transport, and concrete plugins, including through a helper crate.
- Stock messaging adapters can use shared support and the gateway messaging API. The gateway core and stock adapters stay independent of concrete stock adapter crates. The existing shared Telegram transport and optional Reliquary memory integration are distinct from stock message delivery. The bundler is the place to connect multiple stock adapters. A crate nested inside one adapter can serve that adapter. Shared lower-level code can live under `crates/support/`.
- The [OpenAI text adapter](../crates/plugins/openai/src/lib.rs) is an optional inbound stock plugin. [Gateway middleware](../crates/gateway/src/http_runs/adapter.rs) authenticates each request, checks the mounted profile and supplies a scoped run client. The plugin translates text and streams. Its handlers propagate `RunError` through Axum to preserve the status, headers and body of a rejected request. Native receipts, idempotency, tools and approvals stay with the owner.
- The optional [ACP adapter](../crates/plugins/acp/src/lib.rs) translates editor messages and runs editor-provided MCP children. The gateway binds their tool requests to the submitting connection. The engine checks that grant on each call and keeps the editor's frozen tool list separate from ordinary native chat.
- The [CLIProxyAPI provider](../crates/providers/cliproxyapi/Cargo.toml) registers through the engine provider catalog and runs independently of the desktop and gateway hosts. A concrete provider builds on the foundations only: [the crate boundary check](../scripts/check_crate_boundaries.py) fails one that reaches the desktop, the gateway, an adapter or another integration. Its [launcher crate](../crates/providers/cliproxyapi-launcher/Cargo.toml) composes each host with the provider.
- The [profile importer](../crates/library/src/import/preview/messaging.rs) records messaging sources for review. It checks package availability and provenance against the destination profile through the engine. A [platform registration](../crates/python-host/README.md#contribution-lifecycle) describes a plugin contribution. Only a gateway transport can accept or deliver a message. See [package migration and Labs](../crates/gateway/ADAPTER_CONTRACT.md#package-migration-and-labs).
- The Python host owns the direct PyO3 dependencies. It runs separately for embedded CPython plugins. The desktop and gateway use the existing process boundary.
- Source ownership follows responsibility. The desktop and bundled gateway entry points assemble the runtime. Profile ownership and shared messaging live in gateway core, and platform implementations stay in their adapter crates. A focused split can live beside its owner or under the existing adapter or shared support area.

Split a responsibility inside its owning crate first. The gateway resolves a session and captures its transcript. [Session export](../crates/gateway/src/session_export.rs) receives that data and renders or redacts it without calling back into the runtime. Both save and export use the same document builder. A new crate makes sense when a component needs independent consumers or a separate build boundary.

The [layer checks](../tools/pitlord/README.md#layer-regressions) protect selected modules inside gateway, engine and desktop. Keep server transport and dispatch above gateway services, execution above engine protocols and persistence, and desktop views above state and gateway communication. Update the module paths and tests when moving a boundary. During review, check whether an optional feature belongs in a plugin and whether disabling it leaves native chat usable. The graph cannot decide this from file size or imports.

The optional Warlock feature links the repository operations through engine support. The engine provides the selected checkout and profile approval. Opt-in MCP runs through a gateway-owned stdio process that receives that same checkout and uses the same approval dialog. The gateway exposes the command and capability inventory. [Use Warlock](warlock.md)

## Local resource lifetimes

The desktop loads optional JPEGs on first use from the installed package. The package scripts stage them under `Contents/Resources/mercury-art` on macOS, `share/mercury/mercury-art` on Linux and `mercury-art` beside the Windows executable. Debug builds and tests can use the source assets. A standalone release executable uses the theme background if the images are missing. Headless commands do not load these files.

The desktop reuses shaped text runs within a window frame. It clears the renderer's word cache when constructing the next window view. Markdown paragraphs share their styled spans until a bold span needs the bundled semibold face. Unindexed streaming batches append text without measuring the existing reply. The first indexed delta in a batch measures the current reply in UTF-16 code units, including any preceding unindexed text.

On Unix, clones of a library share a pool of up to two idle read-only SQLite connections. Catalog snapshots and revision checks can run concurrently. Each snapshot reads the catalog and its records in a single transaction. Each check validates the regular file, device, inode, resolved path, ownership, permissions and current schema. The reader holds no transaction between checks. A changed database goes through the ordinary open path. Windows releases the file after each lookup to permit profile moves. Before staging chat folders, a catalog write verifies that the file and the new connection allow writes. Writes retain the existing locks, secure deletion and full synchronization.

## Related docs

- [Find the code and test for a change](maintainer-map.md)
- [Profile configuration and operational recovery](local-runtime.md)
- [Architecture decisions](decisions/INDEX.md)
- [Implementation and test coverage](verification.md)
- [Architecture checks](../tools/pitlord/README.md)

## Notes

Cargo supplies declared production and build dependency edges, including aliases and optional or target-specific declarations. Source-level rules use specific Rust relationship evidence. Tests cover authority and state transitions such as reopen and retry.
