#!/usr/bin/env python3
"""List Cargo overrides and optionally compare published, non-yanked releases."""

import argparse
import json
import re
import sys
import tomllib
import urllib.request
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]


def inventory(root):
    manifest = tomllib.loads((root / "Cargo.toml").read_text(encoding="utf-8"))
    locked = tomllib.loads((root / "Cargo.lock").read_text(encoding="utf-8"))["package"]
    for source, overrides in manifest["patch"].items():
        for name, override in sorted(overrides.items()):
            package = override.get("package", name)
            if not re.fullmatch(r"[a-zA-Z0-9_-]+", package):
                raise ValueError("Invalid patch name")
            if "path" in override:
                path = root / override["path"] / "Cargo.toml"
                local = tomllib.loads(path.read_text(encoding="utf-8"))["package"]
                if local["name"] != package:
                    raise ValueError(f"Patch name mismatch for {package}")
                matches = [p for p in locked if p["name"] == package and "source" not in p
                           and p["version"] == local["version"]]
            else:
                repo = "git+" + override["git"]
                revision = override["rev"]
                matches = [p for p in locked if p["name"] == package
                           and p.get("source", "").split("?", 1)[0] == repo
                           and p["source"].endswith("#" + revision)]
            if len(matches) != 1:
                raise ValueError(f"Check the override and locked source for {package}")
            yield package, matches[0]["version"], source == "crates-io"


def index_path(name):
    name = name.lower()
    if len(name) < 3:
        return f"{len(name)}/{name}"
    if len(name) == 3:
        return f"3/{name[0]}/{name}"
    return f"{name[:2]}/{name[2:4]}/{name}"


def stable(version):
    if not re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+(?:\+[a-zA-Z0-9.-]+)?", version):
        return None
    return tuple(map(int, version.partition("+")[0].split(".")))


def releases(rows, pinned):
    current = stable(pinned)
    if current is None:
        raise ValueError("Expected a stable override")
    width = 1 if current[0] else 2 if current[1] else 3
    published = [version for row in rows if not row["yanked"] and (version := stable(row["vers"]))]
    line = [version for version in published if version[:width] == current[:width]]

    def newest(versions):
        return ".".join(map(str, max(versions))) if versions else "none"

    return newest(line), newest(published)


def compare(name, version):
    request = urllib.request.Request(
        "https://index.crates.io/" + index_path(name),
        headers={"User-Agent": "Mercury dependency review"},
    )
    with urllib.request.urlopen(request, timeout=10) as response:
        return releases((json.loads(line) for line in response), version)


def report(upstream):
    print("### Patched dependencies\n")
    print("| Package | Locked | Latest on this line | Latest stable |")
    print("| --- | --- | --- | --- |")
    for name, version, registry in inventory(ROOT):
        line = latest = "Git source" if not registry else "offline"
        if upstream and registry:
            try:
                line, latest = compare(name, version)
            except (OSError, ValueError, KeyError) as error:
                print(f"Could not check {name} ({type(error).__name__})", file=sys.stderr)
                line = latest = "registry unavailable"
        print(f"| {name} | {version} | {line} | {latest} |")
    print("\nCompare upstream fixes and run the affected tests before retiring a patch.")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--upstream", action="store_true", help="also read the public crates.io index")
    report(parser.parse_args().upstream)
