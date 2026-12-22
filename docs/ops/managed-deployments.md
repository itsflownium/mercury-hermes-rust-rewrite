# Managed Mercury deployments

[Mercury documentation](../INDEX.md)

## Purpose

Set an administrator policy, inspect the controls requested for child processes and observe the gateway locally. A default installation needs no administrator file, exporter or metrics collector.

## Overview

Mercury loads policy once per process. Restart the gateway and desktop after changing it. Use a protected, administrator-owned location with an absolute path. A system file takes precedence over `MERCURY_POLICY_PATH`. A malformed, unreadable or incorrectly signed file blocks protected actions until corrected and restarted.

| System | Default policy file |
| --- | --- |
| Linux | `/etc/mercury/mercury-policy.toml` |
| macOS | `/Library/Application Support/Mercury/mercury-policy.toml` |
| Windows | `C:\ProgramData\Mercury\mercury-policy.toml` |

An administrator building Mercury may set `MERCURY_SYSTEM_POLICY_PATH` to a different absolute location at build time. Set `MERCURY_POLICY_PUBLIC_KEY_HEX` at build time to pin a 32-byte hexadecimal Ed25519 verification key and require signed policy. Place the detached 64-byte signature over the exact file bytes in `mercury-policy.toml.sig` beside the policy. Protect the binary, configuration directories and budget database from modification. An optional environment path alone cannot impose a mandatory installation policy.

## Handle credentials

The engine redacts request keys during debug formatting. It clears its request and rotation buffers on drop and wipes pending MCP authorization secrets on completion, cancellation or expiry. Configuration, upstream libraries and protocol buffers can hold other copies. Protect the process, its memory and the credential store accordingly.

## Restrict model and tool use

The example uses a placeholder provider. Omit a list to leave it unrestricted. An empty allowlist denies every member. Explicit denials take precedence. A user can still disable additional tools.

```toml
allowed_providers = ["https://models.example.org/v1"]
allowed_tools = ["get_current_time", "read_file", "patch", "terminal"]
denied_tools = ["write_file"]
require_approval = ["terminal", "patch"]
forbidden_commands = ['(?i)\bshutdown\b']
```

Provider base URLs include scheme, host, port and path. The same validation applies to new default and fallback providers. Tool lists accept exact names or `*`. Command patterns inspect submitted text. They cannot infer everything a program will do. Use OS limits for untrusted processes.

## Reserve a daily budget

Set conservative upper bounds for every permitted provider and model. Use the maximum charge and token count the upstream can accept for one attempt. Enforce those maxima at the provider too. A reservation limits configured exposure. It cannot verify an invoice or enforce an upstream pricing promise. Prices use integer millionths of one US dollar.

```toml
[budget]
database = "/var/lib/mercury/reservations.sqlite"

[budget.profile]
tokens = 100000
micro_usd = 5000000

[budget.workspace]
tokens = 50000

[[budget.routes]]
provider = "https://models.example.org/v1"
model = "example-model"
max_tokens = 10000
max_micro_usd = 500000
```

Create the database parent first. Use a local directory accessible to the service and outside tool workspaces. Each model attempt reserves both counters together by UTC day, including retries. Missing scope, missing route, required price or unavailable storage prevents the send. Utility calls without a profile and workspace cannot run with caps enabled. Reservations remain charged after cancellation or uncertain delivery. The ledger stores a date, a hash of the canonical profile or workspace path and integer counters. Any principal with write access to the database can change these records.

## Require a child process sandbox

```toml
[sandbox]
filesystem = true
writable_workspace = true
network = false
cpu_seconds = 30
```

Inspect `mercury-gateway gateway status` or the `sandbox` member of `gateway.capabilities`. The desktop status bar marks required or blocked controls. The state `required` describes what must be applied on each launch. Kernel or permission failures at launch still stop the command. Unsupported interactive terminals and plugin installers are refused when the requested controls cannot be applied. The session workspace defines the terminal sandbox. A requested working directory must resolve inside that workspace. Sandboxed shells get a minimal environment and do not carry working-directory or environment changes to later commands.

| Backend | Controls and limits |
| --- | --- |
| Linux | Landlock requires filesystem ABI 3. The working directory can be writable. Standard program and library trees and absolute `read_only` directories are readable. Disabling network requires a new network namespace and may fail for an unprivileged service. |
| macOS | The Seatbelt profile uses `/usr/bin/sandbox-exec` and the system loader rules. The profile limits filesystem and network operations. An OS update can make the launcher unavailable. |
| Unix | `cpu_seconds` and `memory_bytes` set per-process CPU and address-space limits. `processes` uses the operating system's user-level process limit. Plugin working directories are read-only under filesystem confinement. |
| Windows | Job limits apply to memory, CPU time, process count and optional `restrict_ui`. Use `filesystem = false` and `network = true` only when the deployment accepts resource limits without file or network isolation. Windows refuses stricter requests and restricted plugin hosts. |

These controls apply to supported tool processes. They do not isolate the Mercury application or supply a separate virtual machine. Keep credentials and private files outside readable roots. Choose a narrow working directory and avoid running a managed deployment as an administrator.

## Observe a gateway

Request `GET /metrics` on the local gateway with its local owner bearer token. Browser origins, deployment credentials and cookies cannot grant access. Store collector credentials outside the workspace. The response contains process-wide counters, active turns, admission depth, streaming first-text latency, token totals, SQLite busy retries and a fixed set of tool labels. Memory usage appears when the OS reports it. Unix exposes open file descriptors and Windows exposes open handles. Import the [Grafana dashboard](mercury.json) and select the Prometheus data source.

Build with `--features mercury-gateway/otel` and explicitly set `OTEL_EXPORTER_OTLP_ENDPOINT` to an HTTPS collector base URL or a loopback HTTP endpoint to send OTLP/HTTP JSON traces. The exporter adds `/v1/traces`, limits concurrent sends and drops work on saturation. It records phase names, opaque trace and span IDs, timings and outcomes. It has no prompt, path, tool argument or credential fields. Leave the variable unset for local handling. HTTP responses carry a version-zero `traceparent`. A detached task can start a new trace. Do not use trace IDs as evidence of identity.

## Related docs

[Compatibility](../COMPATIBILITY.md) · [Verification](../verification.md) · [Security](../../SECURITY.md)

## Notes

Test changes in an isolated profile before rolling them out. A service restart also reloads environment settings.
