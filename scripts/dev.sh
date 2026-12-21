#!/usr/bin/env bash
# Common local checks. Never change remotes or switch branches here.
set -euo pipefail
cd "$(dirname "$0")/.."
py=${PYO3_PYTHON:-python3}
base=${MERCURY_BASE_REF:-origin/main}
action=${1:-check}
if (( $# )); then shift; fi

scratch() {
  work=$(mktemp -d)
  trap 'rm -rf -- "$work"' EXIT
}

standards() {
  local bundle="$PWD/.warlock/tools"
  if [[ ! -x "$bundle/bin/scribe" || ! -d "$bundle/adapters" ]]; then
    bash scripts/fetch-warlock.sh "$bundle"
  fi
  export PATH="$bundle/bin:$PATH" LEXICON_ADAPTERS="$bundle/adapters"
  scratch
  mkdir "$work/base"
  git archive "$base" | tar -x -C "$work/base"
  bash scripts/check-rust-only.sh "$(git merge-base "$base" HEAD)" HEAD "$(git branch --show-current)"
  bash scripts/check-rust-size.sh "$base" HEAD
  bash scripts/check-new-rust-format.sh "$base" HEAD
  cargo fmt --all -- --check
  "$py" -B scripts/check_crate_boundaries.py
  "$py" -B scripts/test_standards.py
  "$py" -B scripts/check-zh-catalog.py
  "$py" -B -m unittest discover -s benchmarks
  "$py" -B scripts/check_semantic_architecture.py --naming-only
  "$py" -B scripts/check_semantic_architecture.py --adapters "$LEXICON_ADAPTERS" \
    --base-repo "$work/base" --fresh-index --tighten
  git diff --exit-code HEAD -- tools/pitlord/complexity-ratchet.json
  "$py" -B scripts/check_docs.py
  "$py" -B .standards/docs_policy/check.py --repo . --changed-from "$base"
  scribe check --repo . --json > "$work/archivist.json" || { cat "$work/archivist.json"; return 1; }
  jq -e '.ok and all(.diagnostics[]; .code != "DOC_ORPHAN")' "$work/archivist.json" || {
    cat "$work/archivist.json"
    return 1
  }
}

case "$action" in
  check) standards ;;
  fmt) cargo fmt --all -- --check ;;
  build) cargo build --locked --profile local "$@" ;;
  test) cargo test --locked "$@" ;;
  bench)
    cargo test --locked -p mercury-engine --lib revision_probe_timings "$@" -- --ignored --nocapture
    cargo test --locked -p mercury-desktop --lib ui_performance:: "$@" -- --include-ignored --nocapture --test-threads=1
    ;;
  mutants)
    scratch
    git diff --no-ext-diff "$(git merge-base "$base" HEAD)" -- crates > "$work/changes.diff"
    if [[ ! -s "$work/changes.diff" ]]; then echo "No changes under crates since $base"; exit 0; fi
    cargo mutants --workspace --in-diff "$work/changes.diff" --profile mutants "$@"
    ;;
  *) echo "Usage: scripts/dev.sh {check|fmt|build|test|bench|mutants} [cargo arguments]" >&2; exit 2 ;;
esac
