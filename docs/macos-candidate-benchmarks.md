# macOS candidate benchmarks, 31 December 2026

[Mercury documentation](INDEX.md)

## Purpose

Record local performance and correctness evidence for the terminal, gateway and engine changes under [performance tracking issue #1033](https://github.com/itsflownium/mercury-hermes-rust-rewrite/issues/1033).

## Overview

These results cover twelve independent, unmerged pull requests at the time of measurement. Each comparison uses its own baseline and candidate. The runs used Apple Silicon arm64, macOS 27.0.1 and Rust 1.100.1. The scrollbar and stream harnesses used baseline `bb42d5c1`. The later PR worktrees used `3ca4e465`. The PR links identify the changes and focused test commands.

Timing results are medians unless marked otherwise. Allocation figures count requested Rust heap allocations in the stated code path. Peak additional allocation starts after the fixture inputs are prepared. The measurements cover individual operations, so their savings cannot be added together.

## Terminal rendering and input

| Workload | Baseline | Candidate | Allocation and reallocation calls | Pull request |
| --- | ---: | ---: | ---: | --- |
| Scrollbar, 80 × 24 terminal, overflowing history | 21.091 µs/frame | 11.289 µs/frame | 144 → 72 | [#1184](https://github.com/itsflownium/mercury-hermes-rust-rewrite/pull/1184) |
| Scrollbar, 160 × 48, scrolled | 47.147 µs/frame | 26.277 µs/frame | 321 → 145 | [#1184](https://github.com/itsflownium/mercury-hermes-rust-rewrite/pull/1184) |
| Scrollbar, 80 × 4, one visible transcript row | 1.320 µs/frame | 1.154 µs/frame | 9 → 7 | [#1184](https://github.com/itsflownium/mercury-hermes-rust-rewrite/pull/1184) |
| Scrollbar control, 80 × 24, history fits | 0.627 µs/frame | 0.655 µs/frame | 10 → 10 | [#1184](https://github.com/itsflownium/mercury-hermes-rust-rewrite/pull/1184) |
| Interactive reply filtering, ASCII | 1,698.0 ns/chunk | 846.2 ns/chunk | 10 → 5 | [#1185](https://github.com/itsflownium/mercury-hermes-rust-rewrite/pull/1185) |
| Interactive reply filtering, Unicode | 2,139.1 ns/chunk | 1,077.8 ns/chunk | 12 → 6 | [#1185](https://github.com/itsflownium/mercury-hermes-rust-rewrite/pull/1185) |
| Interactive reply filtering, mixed controls | 1,445.2 ns/chunk | 761.3 ns/chunk | 10 → 5 | [#1185](https://github.com/itsflownium/mercury-hermes-rust-rewrite/pull/1185) |
| Inline draft, 128 KiB plain text, cursor at end | 59.294 µs/layout | 27.208 µs/layout | 9 → 5 | [#1191](https://github.com/itsflownium/mercury-hermes-rust-rewrite/pull/1191) |
| Inline draft, 128 KiB plain text, cursor in middle | 46.386 µs/layout | 25.481 µs/layout | 9 → 5 | [#1191](https://github.com/itsflownium/mercury-hermes-rust-rewrite/pull/1191) |
| Inline draft, long mixed text, cursor in middle | 151.023 µs/layout | 125.422 µs/layout | 13 → 7 | [#1191](https://github.com/itsflownium/mercury-hermes-rust-rewrite/pull/1191) |
| Inline draft, short plain text | 1.050 µs/layout | 0.875 µs/layout | 7 → 3 | [#1191](https://github.com/itsflownium/mercury-hermes-rust-rewrite/pull/1191) |

The scrollbar measured eight alternating pairs of 10,000 warm frames per viewport with color enabled. The no-overflow control was slightly slower at the median and the sample ranges overlapped. Rendered bytes matched with and without color. The reply filter measured eight alternating pairs of 50,000 chunks per input and produced identical bytes. Timing excludes terminal I/O in both harnesses.

The inline layout measured eight alternating pairs at a 77-cell viewport, with 1,000 calls per long workload and 50,000 per short workload in each invocation. Visible bytes and cursor cells matched across 2,744 input combinations using widths from 0 through 12. The harness measures layout without the full-screen composer or terminal I/O.

## Gateway and resume

| Workload | Baseline | Candidate | Pull request |
| --- | ---: | ---: | --- |
| HTTP run stream wakeup, median | 134,944 µs | 6 µs | [#1187](https://github.com/itsflownium/mercury-hermes-rust-rewrite/pull/1187) |
| HTTP run stream wakeup, p95 | 192,074 µs | 10 µs | [#1187](https://github.com/itsflownium/mercury-hermes-rust-rewrite/pull/1187) |
| Messaging readiness, JSON projection with 200 inbound and 200 delivery records | 672.29 µs, 7,426 allocations | 2.42 µs, 15 allocations | [#1188](https://github.com/itsflownium/mercury-hermes-rust-rewrite/pull/1188) |
| Session listing, one row for a live 500-turn conversation | 522.229 µs | 32.023 µs | [#1189](https://github.com/itsflownium/mercury-hermes-rust-rewrite/pull/1189) |
| Successful terminal resume, automatic catalog lookups | 2 | 1 | [#1190](https://github.com/itsflownium/mercury-hermes-rust-rewrite/pull/1190) |

- The stream harness used Tokio 1.55.0 and measured 42 producer updates per mode across six timer phases. It measured the delay from publication to the waiting consumer’s return. Gateway projection, authentication, transport and provider time were outside the sample. Paced streams can project more often, and gateway CPU under load remains unmeasured.
- The readiness harness alternated 51 samples per mode and compared equivalent connection JSON. Both product paths still perform the same database reads, row decoding and adapter verification. The result measures building and dropping JSON only.
- The listing fixture measured the actual `list_row` call in a debug test build, with 16 KiB of context per additional turn and 1,000 displayed messages. Nine batches of 30 calls per version checked the message count and last reply. Release latency, contention and complete listing time remain unmeasured.
- The catalog counts come from tracing the command path, with regression coverage for fresh startup, immediate and delayed resume, and a later session switch. A fresh start still makes one lookup, and a failed attachment makes none. A failed first lookup during resume loses its incidental retry from the duplicate request. The refresh notice and explicit retry remain available.

## Engine allocation and decoding

| Workload | Metric | Baseline | Candidate | Pull request |
| --- | --- | ---: | ---: | --- |
| SQLite history-search parameter, 5,000 session IDs | Allocation calls | 10,013 | 1 | [#1192](https://github.com/itsflownium/mercury-hermes-rust-rewrite/pull/1192) |
| SQLite history-search parameter, 5,000 session IDs | Peak additional bytes | 708,848 | 210,633 | [#1192](https://github.com/itsflownium/mercury-hermes-rust-rewrite/pull/1192) |
| Direct media caption, 4 MiB input | Peak additional bytes | 4,194,345 | 24 | [#1193](https://github.com/itsflownium/mercury-hermes-rust-rewrite/pull/1193) |
| Resource media caption, 4 MiB input | Peak additional bytes | 4,194,346 | 24 | [#1193](https://github.com/itsflownium/mercury-hermes-rust-rewrite/pull/1193) |
| Embedding response, 128 × 1,536 components | Total requested bytes | 7,080,960 | 789,504 | [#1194](https://github.com/itsflownium/mercury-hermes-rust-rewrite/pull/1194) |
| Embedding response, 128 × 1,536 components | Peak additional bytes | 838,656 | 789,504 | [#1194](https://github.com/itsflownium/mercury-hermes-rust-rewrite/pull/1194) |
| Embedding response, one 3,072-component vector | Peak additional bytes | 110,616 | 12,312 | [#1194](https://github.com/itsflownium/mercury-hermes-rust-rewrite/pull/1194) |
| Native tool read, default arguments | Median decode time | 152.2 ns | 50.6 ns | [#1195](https://github.com/itsflownium/mercury-hermes-rust-rewrite/pull/1195) |
| Native tool search, full arguments | Median decode time | 555.1 ns | 220.2 ns | [#1195](https://github.com/itsflownium/mercury-hermes-rust-rewrite/pull/1195) |
| Native tool patch, 32 hunks | Median decode time | 24.036 µs | 12.807 µs | [#1195](https://github.com/itsflownium/mercury-hermes-rust-rewrite/pull/1195) |
| Native tool write, 64 KiB text | Median decode time | 2.485 µs | 2.491 µs | [#1195](https://github.com/itsflownium/mercury-hermes-rust-rewrite/pull/1195) |

The search fixture ran ten encodings per filter size and verified ordered JSON values. It excludes executing the SQLite query. The caption fixture ran five times per case and tested a 512-byte budget, two lines and four characters per line. The serialized fallback stayed at 26 bytes of additional allocation. Caption figures exclude media decoding and storage. The embedding fixture ran five samples per batch and verified decoded components and row order after parsing the input JSON.

The native argument harness used eleven paired batches and matched decoded values or full errors in 292 cases. The 64 KiB write median increased by 0.006 µs. Both versions still copy the owned write string. The harness reused prebuilt JSON and excludes tool execution.

## Correctness coverage

The [terminal reply fixture in #1186](https://github.com/itsflownium/mercury-hermes-rust-rewrite/pull/1186) checks the assistant row independently of the prompt echo. Its pseudo-terminal run rejects a completion with missing text, then verifies a successful reply and its saved text after stopping the owner and resuming in a new process. This change adds correctness coverage without a timing result.

| Target | Recorded focused results |
| --- | --- |
| Terminal, `cargo test --locked -p mercury-cli --bin mercury-cli` | 172 passed on each of #1184, #1185, #1190 and #1191. The #1186 run also selected `--test terminal` and passed 172 unit and 22 integration tests. |
| Gateway, `cargo test --locked -p mercury-gateway-core --lib` with a test filter | 7 HTTP run tests passed for #1187, 5 readiness tests for #1188, and 3 scoped projection tests for #1189. |
| Engine, `cargo test --locked -p mercury-engine --lib` | 1,515 passed with 16 ignored for #1192, #1193 and #1195. The #1194 run passed 1,514 with 16 ignored. |

The same tests also ran in a disposable copy of `3ca4e465` with all twelve changes applied together. The engine library passed 1,517 tests with 16 ignored. The gateway core library ran without a filter and passed 878 tests with three ignored. The terminal passed 176 unit and 22 process tests. These runs checked compatibility. The timing tables above still compare individual changes.

## Related docs

- [Interactive chat latency procedure](development.md#measure-interactive-chat-latency)
- [Verification map](verification.md)

## Notes

The local checks did not include the full workspace suite or another platform. The combined build has no performance measurements. Packaged startup, first text, end-to-end turn latency, idle CPU and process RSS remain unmeasured in this series. The download and application figures in the [README](../README.md#benchmarks) come from a separate comparison.
