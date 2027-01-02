#!/usr/bin/env bash
# Check which changes ask for Windows packaging, using a throwaway repository.
set -euo pipefail
check=$(cd "$(dirname "$0")" && pwd)/needs-windows-package.sh
repo=$(mktemp -d)
trap 'rm -rf "$repo"' EXIT
cd "$repo"
git init -q
save() { git add -A; git -c user.name=t -c user.email=t@example.invalid -c commit.gpgsign=false commit -q --allow-empty -m "$1"; }
mkdir -p scripts packaging/windows crates/plugins/whatsapp/bridge docs
echo 1 > scripts/package-windows.ps1
echo 1 > packaging/windows/mercury.iss
save base
expect() {
  local wanted=$1 name=$2 got
  got=$(bash "$check" HEAD^ HEAD)
  [[ "$got" == "$wanted" ]] || { echo "$name: expected $wanted, got $got"; exit 1; }
}
echo 1 > docs/guide.md; save docs; expect false "documentation"
echo 2 > scripts/package-windows.ps1; save script; expect true "the packaging script"
echo 1 > crates/plugins/whatsapp/bridge/package-lock.json; save bridge; expect true "a bundled file"
git mv packaging/windows/mercury.iss docs/mercury.iss; save move; expect true "a file moved away"
[[ "$(bash "$check" missing HEAD 2>/dev/null)" == true ]] || { echo "a failed diff must ask for packaging"; exit 1; }
echo "Windows packaging selection: ok"
