#!/usr/bin/env python3
"""Fail unless this interpreter ships exactly the pinned Python packages, unchanged, and pydantic works.

The package scripts and a test of mercury-python-host run it in the embedded interpreter:
mercury-python-host run scripts/check-runtime-packages.py
"""

import base64
import csv
import hashlib
import re
import sys
import sysconfig
from importlib.metadata import distributions
from pathlib import Path

TARGETS = {"darwin": "aarch64-apple-darwin", "linux": "x86_64-unknown-linux-gnu", "win32": "x86_64-pc-windows-msvc"}
# The runtime script does nothing while its stamp equals the pin file, so a repair starts from no runtime.
REPAIR = "Delete target/python-runtime and run scripts/python-runtime.sh (or .ps1) again."


def canonical(name):
    return re.sub(r"[-_.]+", "-", name).lower()


def pinned():
    """Each package name and version that the pin file holds for this platform, from the wheel file names."""
    lines = Path(__file__).with_name("python-runtime-packages.lock").read_text(encoding="utf-8")
    rows = (line.split() for line in lines.splitlines() if line.strip() and line[0] != "#")
    wheels = (url.rsplit("/", 1)[1].split("-") for target, _, url in rows if target in ("any", TARGETS[sys.platform]))
    return {canonical(wheel[0]): wheel[1] for wheel in wheels}


def fault(package):
    """What is wrong with the files of an installed package, or None. RECORD is the list that pip wrote."""
    licensed = False
    for path, digest, _ in csv.reader((package.read_text("RECORD") or "").splitlines()):
        if not digest:
            continue
        file = Path(package.locate_file(path))
        if not file.is_file():
            return f"{path} is missing"
        # The macOS package signs each library after the install, so its bytes change there.
        if not (sys.platform == "darwin" and file.suffix in (".so", ".dylib")):
            algorithm, expected = digest.split("=", 1)
            actual = base64.urlsafe_b64encode(hashlib.new(algorithm, file.read_bytes()).digest()).rstrip(b"=")
            if actual.decode() != expected:
                return f"{path} is not the installed file"
        licensed = licensed or (".dist-info/" in path and "LICEN" in path.upper())
    return None if licensed else "no licence file is recorded"


def main():
    pins = pinned()
    installed = {}
    for package in distributions(path=[sysconfig.get_path("purelib")]):
        name = canonical(package.metadata["Name"])
        if installed.setdefault(name, package) is not package:
            raise SystemExit(f"{sys.prefix}: {name} is installed twice. {REPAIR}")
    installed.pop("pip", None)  # part of the CPython archive, not of the pins
    for name in sorted(pins.keys() | installed.keys()):
        found = installed[name].version if name in installed else None
        if found != pins.get(name):
            raise SystemExit(f"{sys.prefix}: {name} is {found}, and the pin is {pins.get(name)}. {REPAIR}")
        wrong = fault(installed[name])
        if wrong:
            raise SystemExit(f"{sys.prefix}: {name}: {wrong}. {REPAIR}")

    import pydantic

    if not Path(pydantic.__file__).resolve().is_relative_to(Path(sys.prefix).resolve()):
        raise SystemExit(f"pydantic comes from {pydantic.__file__}, not from the runtime")

    class Sample(pydantic.BaseModel):
        count: int

    if Sample(count="7").count != 7:
        raise SystemExit("pydantic did not convert a number")
    try:
        Sample(count="seven")
    except pydantic.ValidationError:
        print(f"Verified pydantic {pydantic.VERSION} and {len(pins)} pinned packages in {sys.prefix}")
    else:
        raise SystemExit("pydantic accepted a value that is not a number")


if __name__ == "__main__":
    main()
