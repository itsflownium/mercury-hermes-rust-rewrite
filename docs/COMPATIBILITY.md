# Mercury compatibility

[Mercury documentation](INDEX.md)

## Purpose

Choose the smallest contract that covers your client. The Rust crates are workspace packages. Only the routes listed in the generated specifications have a typed version-one contract.

## Overview

| Surface | Supported behavior | Evidence and limits |
| --- | --- | --- |
| HTTP health | `GET /health` reports readiness, including HTTP 503 when degraded | [OpenAPI](../crates/support/protocol/openapi-v1.json) and [private readiness tests](../crates/gateway/tests/drain_readiness.rs). The standalone client accepts an origin and requires HTTPS off loopback. |
| Native JSON-RPC | `gateway.capabilities` on an authenticated transport | [OpenRPC](../crates/support/protocol/openrpc-v1.json) and [Rust client](../crates/support/client/src/lib.rs). Older replies can omit `sandbox`. Unknown fields are accepted. |
| Native errors | Existing numeric code and `data.reason` with additive `data.retryable` | [Protocol](../crates/support/protocol/src/lib.rs). Treat missing guidance and unknown outcomes conservatively. Honor `retry_after_ms` when supplied. Keep the original submission ID when querying a receipt. |
| Metrics | Private owner token on the local listener | [Access tests](../crates/gateway/tests/drain_readiness.rs). Errors use `application/problem+json` with a stable code and retry guidance. |
| Hermes and native sessions | Reconnect, replay, deadline and restart behavior | [WebSocket fixtures](../crates/gateway/tests/websocket.rs). Tool output previews can be skipped. Reconnect before answering a pending request and check its generation. |
| Provider streams | Partial text is visible once. Incomplete calls have no execution rights. | [Turn tests](../crates/engine/tests/turn.rs) and [decoder tests](../crates/engine/src/provider/decoder.rs). The OpenAI-compatible HTTP adapter keeps its established error format. |
| Messaging adapters | Completed receipts deduplicate claims across restart | [Isolated channel tests](../crates/gateway/src/messaging/conformance_stock.rs). Live accounts require separate authorization. |

## Updating the contract

Run `cargo test --locked -p mercury-protocol`. If a contract change is deliberate, regenerate with `MERCURY_REGENERATE_SPECS=1 cargo test --locked -p mercury-protocol` and review both JSON diffs. Add a version for a breaking change. Keep old client fixtures in the test suite.

## Related docs

[Verification](verification.md) · [Deployment settings](ops/managed-deployments.md) · [Architecture decisions](decisions/INDEX.md)

## Notes

The gateway and client can have different build versions. Discover capabilities before relying on optional fields.
