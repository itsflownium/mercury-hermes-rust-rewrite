# Microsoft Teams meeting summaries implementation spec

This optional integration turns authorized Microsoft Graph meeting change notifications into durable meeting jobs and summary deliveries. It is built separately from [Teams governance](README.md#teams-member-profiles) and the [Teams messaging adapter](TEAMS_ADAPTER_SPEC.md); neither starts meeting capture. [Issue #324](https://github.com/itsflownium/mercury-hermes-rust-rewrite/issues/324) defines the acceptance scope.

## Build and package gate

The default gateway build is unchanged: without `teams-meetings` it does not compile the meeting module, capture worker or meeting storage, and it does not mount `/msgraph/webhook`. Building with `--features teams-meetings` registers the [Teams meetings plugin](../plugins/teams-meetings/src/lib.rs) as the optional Graph protocol worker. The gateway core owns admission, sealed settings, durable jobs, subscriptions, deliveries and recovery.

The integration stays inactive unless the profile's catalog package `teams-pipeline` is installed, enabled and trusted at the catalog pin. The tested package version is `0.2.2`. `meetings.status` reports package evidence (`active`, `installed`, `enabled`, `version`, `tested_version`, `reason`), configuration state, subscriptions and job/delivery counts. Missing, disabled, unverified or duplicate package entries keep the webhook and owner configuration methods unavailable.

## Owner methods and settings

These methods require the private local profile owner:

| Method | Purpose |
| --- | --- |
| `meetings.status` | Report package gate, configured state, authorized subscription list and counts. Credentials and settings values are never returned. |
| `meetings.configure` | Validate and store Graph credentials, accepted notification resources and delivery settings. Settings are sealed in the profile database. |
| `meetings.register_subscription` | Authorize an existing Graph subscription ID and resource for this tenant. |
| `meetings.revoke_subscription` | Mark a subscription revoked; later notifications are refused and pending deliveries are blocked. |
| `meetings.jobs` | List jobs with their separate delivery state, or read one job by `job_id`. |

Settings include `tenant_id`, `client_id`, `client_secret`, `webhook_client_state`, optional `graph_origin` and `authority_origin` (loopback HTTP fixtures only; production defaults to Microsoft HTTPS origins), `accepted_resources` (default `communications/onlineMeetings`), `transcript_min_chars` (default 80), `transcription_fallback` (default true) and `delivery`.

Delivery modes are `graph_chat` (`chat_id`), `graph_channel` (`team_id`, `channel_id`) or `incoming_webhook` (`incoming_webhook_url`). Delivery `tenant_id`, when supplied, must match the Graph tenant. An incoming webhook target is pinned by a SHA-256 identifier over the full normalized URL, so changing path, query or host on the same host blocks pending delivery instead of sending to the replacement destination.

## Webhook, jobs and recovery

Microsoft Graph posts change notifications to `POST /msgraph/webhook`. Validation requests echo a bounded `validationToken` as plain text. Notifications must match the configured tenant, client state, accepted resource and an active subscription. The plugin strips `clientState` before persistence and before computing the fallback notification ID for notifications without an `id`, so rotating the client state cannot duplicate a redelivered job. The gateway admits one durable job per tenant, subscription and notification ID; redelivery returns accepted without creating a second job, including after an owner restart.

The worker resolves the meeting through Graph, prefers an available transcript, and otherwise uses an authorized recording with Mercury's local speech transcription service when fallback is enabled. Artifact and JSON responses are read through bounded streams and rejected as soon as they exceed their size limit, before buffering the full response. A missing or unusable transcript and recording fails the job with an explicit `artifacts_unavailable` error.

Summary generation is deterministic and extractive. It includes the meeting title, artifact source, meeting metadata when present, a bounded transcript excerpt, decisions, action items, risks and confidence. It does not call an auxiliary model.

Jobs and deliveries are tracked separately. A committed summary creates a pending delivery bound to the configured tenant and target. Delivery states are `pending`, `sending`, `confirmed`, `unknown`, `failed` and `blocked`. A confirmed provider message ID settles the job as delivered. Graph message POSTs are attempted once after token acquisition; a transport error, unreadable response, 5xx/429 or successful response without a usable receipt records `unknown` without retrying or sending a duplicate. An interrupted `sending` delivery is reconciled to `unknown` on restart, a processing job returns to `received`, and a revoked subscription or changed target blocks pending delivery.

## Verification and limits

The focused fixture suite is in [tests.rs](../plugins/teams-meetings/src/tests.rs). It uses a loopback Graph and identity server plus a fixture catalog package and covers:

- authorized admission, wrong tenant and client state refusal, revoked subscription refusal, redelivery after restart and one durable job;
- transcript selection, recording fallback through local transcription, explicit missing-artifact failure and no transcript fetch after a recording path;
- a delivery held between summary commit and send, one confirmed send after restart, an interrupted send reconciled as unknown with no duplicate send, and a revoked pending delivery blocked;
- a fixture that records a message POST then drops the connection, returns HTTP 500, or returns a successful response without a usable receipt, all reconciled as unknown with no retry after restart;
- two incoming webhook paths on the same host, proving the destination identifier changes and a pending delivery is blocked;
- client-state rotation with a notification lacking an `id`, proving the stored notification has no client-state credential and the redelivery dedupes to one job;
- the default gateway build has no `/msgraph/webhook` route, meeting methods or `meeting_*` tables.

Run `cargo test --locked -p mercury-teams-meetings-plugin --lib -- --test-threads=1`, `cargo test --locked -p mercury-gateway --test owner default_gateway_has_no_meeting_route_storage_or_worker` and `cargo test --locked -p mercury-gateway --features teams-meetings --test owner`.

These checks are local fixtures only. A live claim still requires a controlled Microsoft 365 tenant with verified Graph application permissions, subscription lifecycle, transcript and recording access, Teams delivery and restart evidence.
