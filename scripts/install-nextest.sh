#!/usr/bin/env bash
# Use a pinned standalone binary in a job-private directory.
set -euo pipefail
version=0.9.154
dest=${1:?Pass a directory for the nextest binary}
case "$(uname -s):$(uname -m)" in
  Linux:x86_64)
    archive=x86_64-unknown-linux-gnu.tar.gz
    digest=4168dffaa1d41dd9490c7027e4f59fe654d0a139cebcc96bf418d42c7c4b0e31 ;;
  Darwin:arm64|Darwin:x86_64)
    archive=universal-apple-darwin.tar.gz
    digest=0418664e66de28e13d9e2cf8c3e0db947b2f59c6d5133c593538aef4e23f4ca8 ;;
  MINGW*:x86_64|MSYS*:x86_64)
    archive=x86_64-pc-windows-msvc.zip
    digest=5e12f72b603894c6e0a2b2b8c4421e1a3009633ff6ef49be8c85be61f43a9e83 ;;
  *) echo 'No verified nextest binary for this platform' >&2; exit 1 ;;
esac
mkdir -p "$dest"
cd "$dest"
name="cargo-nextest-$version-$archive"
curl --fail --silent --show-error --location --retry 3 -o "$name" \
  "https://github.com/nextest-rs/nextest/releases/download/cargo-nextest-$version/$name"
if command -v sha256sum >/dev/null; then
  echo "$digest  $name" | sha256sum -c -
else
  echo "$digest  $name" | shasum -a 256 -c -
fi
case "$name" in
  *.zip) unzip -qo "$name" cargo-nextest.exe ;;
  *) tar -xzf "$name" cargo-nextest ;;
esac
./cargo-nextest nextest --version
