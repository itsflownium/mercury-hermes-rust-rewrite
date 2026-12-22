# ADR-0005 – Managed execution and reporting

[Architecture decisions](INDEX.md)

- **Status** Accepted
- **Recorded** 2026-12-22
- **Owners** The engine, gateway and support crates

## Purpose

Keep the same limits in effect when the model changes route, a child takes over a task or an operator reconnects to review a request.

## Overview

The process reads administrator policy once. User settings can further limit a tool. A failed policy load prevents protected operations. A scoped model attempt reserves its declared maximum in an immediate SQLite transaction before sending. Both limits advance together. An interrupted attempt keeps its reservation because a provider may have received it.

Tool arguments remain immutable across review. A preview carries no execution rights. Revision checks use the complete file digest and the session's observations. A restricted child must acquire every requested control before it can run. Where a platform cannot enforce a control, the launch fails.

The gateway owns authority epochs and request expiry. Reconnects use the current execution generation. Pending approvals retain their deadlines. A receipt or an uncertain result controls recovery after a disconnect. An operator must reconcile an ambiguous external effect. The session database remains the durable record. Its WAL projections can be rebuilt, and the separate reservations database contains no messages.

Tracing and counters use fixed fields. An operator can discard either without affecting approval or recovery. The native wire types have a small tested surface so adding a capability does not require older clients to implement it.

## Related docs

[How a chat runs](../architecture.md) · [Operations guide](../ops/managed-deployments.md) · [Compatibility](../COMPATIBILITY.md)

## Notes

A future multi-host budget service would need its own transaction and failure model. The current counters coordinate callers that use the same local database.
