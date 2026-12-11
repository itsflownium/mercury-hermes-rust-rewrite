#!/usr/bin/env python3
"""Verify the vendored glib backport and audit its upstream RustSec advisories."""

import hashlib
import json
import subprocess
import tempfile
import tomllib
from pathlib import Path


BACKPORT = Path("vendor/glib")
BACKPORT_SHA256 = "8c51874d9cb0b5110342a46a4d87f780b85b9f0fbd6ed7dccddb7e4f4492f626"


def source_digest(root):
    digest = hashlib.sha256()
    if root.is_symlink() or root.parent.is_symlink():
        raise SystemExit(f"Unexpected symlink to {root}")
    for path in sorted(root.rglob("*"), key=lambda p: p.relative_to(root).as_posix()):
        if path.is_symlink():
            raise SystemExit(f"Unexpected symlink in glib: {path}")
        if not path.is_dir():
            data = path.read_bytes().replace(b"\r\n", b"\n")
            digest.update(path.relative_to(root).as_posix().encode() + b"\0" + hashlib.sha256(data).digest())
    return digest.hexdigest()


def main():
    manifest = tomllib.loads(Path("Cargo.toml").read_text(encoding="utf-8"))
    lockfile = tomllib.loads(Path("Cargo.lock").read_text(encoding="utf-8"))
    if (manifest["patch"]["crates-io"].get("glib") != {"path": BACKPORT.as_posix()}
            or source_digest(BACKPORT) != BACKPORT_SHA256):
        raise SystemExit("Unexpected glib patch source. Review the backport before changing the audit pin.")
    audited = False
    for package in lockfile["package"]:
        source = package.get("source", "")
        if package["name"] != "glib" or source.startswith("registry+"):
            continue

        version = package["version"]
        with tempfile.TemporaryDirectory() as directory:
            audit_lock = Path(directory) / "Cargo.lock"
            # RustSec matches on source as well as name and version.
            audit_lock.write_text(
                'version = 3\n\n[[package]]\nname = "glib"\n'
                f"version = {json.dumps(version)}\n"
                'source = "registry+https://github.com/rust-lang/crates.io-index"\n',
                encoding="utf-8",
            )
            # The preceding workspace audit has already fetched the advisory database.
            command = ["cargo", "audit", "--no-fetch", "--file", str(audit_lock)]
            if version == "0.18.5" and "source" not in package:
                audited = True
                command += ["--ignore", "RUSTSEC-2024-0429"]
            result = subprocess.run(command, check=False)
            if result.returncode:
                raise SystemExit(result.returncode)
    if not audited:
        raise SystemExit("Expected the vendored glib 0.18.5 in Cargo.lock")


if __name__ == "__main__":
    main()
