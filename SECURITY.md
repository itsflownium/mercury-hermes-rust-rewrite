# Security

Please report a vulnerability privately through [GitHub's security advisories](https://github.com/itsflownium/mercury-hermes-rust-rewrite/security/advisories/new), not in a public issue or pull request. Include the version, the platform, and the steps that show the problem. Do not include real keys, tokens or chats.

Only the latest release and `main` receive fixes.

## Checks on pull requests

| Check | Fails when |
| --- | --- |
| Dependencies | a pull request adds a dependency with a known vulnerability of moderate severity or more |
| Supply chain | a dependency comes from an unlisted source or has an unlisted licence ([`deny.toml`](deny.toml)) |
| Secrets | a commit contains a key or token |
| Commit identity | a commit was made under a computer's own account and host name |
| Workflows | a workflow is unpinned, open to injection, or has more access than it needs |
| CodeQL | the analysis of Rust, Python, JavaScript or a workflow cannot run; its findings are under **Security › Code scanning** |
| Lint (`build.yml`) | clippy finds a likely mistake, or `cargo audit` a vulnerability |

The lint job audits the [vendored glib 0.18.5 backport](vendor/glib/MERCURY.md) against crates.io advisories. The [audit script](scripts/audit-glib-backport.py) skips `RUSTSEC-2024-0429` only after verifying the Cargo patch path, locked version and complete source digest. The snapshot comes from commit `036f8720136dac1200992639b648b968623e6583` (tree `999c295118614c63ec6119e073b18a8947ddc816`). Review any replacement against the upstream archive and fix before updating the digest. Linux packages retain the MIT license and copyright notice.

Pull requests from forks run with a read-only token and without secrets.
