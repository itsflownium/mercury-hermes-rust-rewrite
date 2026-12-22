# Security

Please report a vulnerability privately through [GitHub's security advisories](https://github.com/itsflownium/mercury-hermes-rust-rewrite/security/advisories/new), not in a public issue or pull request. Include the version, the platform, and the steps that show the problem. Do not include real keys, tokens or chats.

Only the latest release and `main` receive fixes.

## Checks on pull requests

| Check | Fails when |
| --- | --- |
| Dependencies | a pull request adds a dependency with a known vulnerability of moderate severity or more |
| Supply chain | a dependency fails the vulnerability, ban, source or licence checks ([`deny.toml`](deny.toml)) |
| Secrets | a commit contains a key or token |
| Commit identity | a commit was made under a computer's own account and host name |
| Workflows | a workflow is unpinned, open to injection, or has more access than it needs |
| CodeQL | the analysis of Rust, Python, JavaScript or a workflow cannot run; its findings are under **Security › Code scanning** |
| Lint (`build.yml`) | clippy finds a likely mistake, or `cargo audit` a vulnerability |

The supply-chain check reports unmaintained crates as warnings so maintainers can plan replacements. Vulnerability findings still fail the check.

The lint job audits Git-sourced `glib` against its crates.io advisories. The [audit script](scripts/audit-glib-backport.py) skips `RUSTSEC-2024-0429` only for the reviewed `glib` 0.18.5 backport after checking its Git URL and revision in both the Cargo patch and lockfile. Linux packages retain the MIT license and copyright notice.

After review, a maintainer applies `run-ci` to request checks on the current PR revision. Fork builds use the `pull_request` event with a read-only token and no repository secrets. The separate [triage workflow](.github/workflows/pr-triage.yml) can comment and remove the request label. It uses only the default branch's script and GitHub metadata. Never run PR code in that workflow.

## Verify a tagged release

Download the package, `SHA256SUMS` and `provenance.jsonl` from the same release. Verify the package against the repository before installing it. Replace the filename when checking another platform.

```sh
sha256sum --ignore-missing --check SHA256SUMS
gh attestation verify Mercury-linux-x86_64.tar.gz --repo itsflownium/mercury-hermes-rust-rewrite --bundle provenance.jsonl
```

Tagged releases include CycloneDX inventories for the Rust launcher and Python host by platform. Review bundled runtime and OS dependencies separately. The scheduled prerelease job copies dependency inventories and computes checksums for the files it publishes. See [managed deployment boundaries](docs/ops/managed-deployments.md) for signature verification, process isolation and telemetry.
