#!/usr/bin/env bash
# Print true when BASE and HEAD differ in a file that Windows packaging uses directly.
# A failed diff also prints true. Rename detection is off, so both paths of a move count.
# App code is left to the main build, because packaging needs a full release build.
set -euo pipefail

if git diff --quiet --no-ext-diff --no-renames "$1" "$2" -- \
    ':(top,literal).github/workflows/build.yml' \
    ':(top,literal)scripts/needs-windows-package.sh' \
    ':(top,literal)scripts/package-windows.ps1' \
    ':(top,literal)scripts/prepare-herdr.ps1' \
    ':(top,literal)scripts/python-runtime.ps1' \
    ':(top,literal)scripts/deduplicate-windows-python.py' \
    ':(top,literal)scripts/reliquary-notices.py' \
    ':(top,literal)scripts/smoke-openai-server.py' \
    ':(top,literal)scripts/stage-whatsapp-bridge.py' \
    ':(top)packaging/windows' \
    ':(top)crates/plugins/whatsapp/bridge'; then
  echo false
else
  echo true
fi
