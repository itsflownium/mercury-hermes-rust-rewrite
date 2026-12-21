#!/usr/bin/env bash
# Read blobs from the requested commit so a dirty checkout cannot change the
# result. Keep existing modules out of the check until they are migrated.
set -euo pipefail
base=${1:?base commit}
head=${2:-HEAD}
git diff --name-only --diff-filter=A -z "$base" "$head" -- 'crates/*.rs' |
while IFS= read -r -d '' path; do
  if ! git show "$head:$path" |
    rustfmt --edition 2024 --emit stdout |
    diff -u <(git show "$head:$path") -; then
    printf 'Preview the required formatting with rustfmt --edition 2024 --emit stdout < %q\n' "$path" >&2
    exit 1
  fi
done
echo 'New Rust files are formatted.'
