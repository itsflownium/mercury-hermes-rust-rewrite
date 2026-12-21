"""Summarize packaged launch traces or the historical macOS benchmark."""

import argparse
import collections
import json
import math
import pathlib
import re
import statistics


def sample(path, *, allow_handle=False):
    stages = {}
    process = {}
    for line in path.read_text(encoding="utf-8-sig").splitlines():
        marker = re.fullmatch(r"mercury-startup ([a-z_]+) ([0-9]+)", line)
        if marker:
            stages.setdefault(marker[1], int(marker[2]) / 1000)
        idle = re.fullmatch(r"mercury-process ([0-9]+) ([0-9]+) ([0-9]+)", line)
        if idle:
            resident, cpu, wall = map(int, idle.groups())
            if process or not resident or not wall:
                raise SystemExit(f"{path} contains an invalid process sample")
            process = {"rss_mib": resident / 1024**2, "idle_cpu_percent": cpu * 100 / wall}
    if "first_redraw" not in stages and not (allow_handle and "main_window_handle" in stages):
        raise SystemExit(f"{path} has no first redraw marker")
    return stages, process


def startup(paths):
    """Each trace is a separate launch. Keep missing stages visible in the denominator."""
    samples = collections.defaultdict(list)
    for path in paths:
        stages, process = sample(path)
        for name, elapsed in stages.items():
            samples[(name, "_ms")].append(elapsed)
        for name, value in process.items():
            samples[(name, "")].append(value)
    for (name, suffix), values in sorted(samples.items()):
        p95 = sorted(values)[math.ceil(0.95 * len(values)) - 1]
        print(f"{name} runs={len(values)}/{len(paths)} "
              f"median{suffix}={statistics.median(values):.2f} p95{suffix}={p95:.2f}")


def smoke(path):
    """Give a single packaged launch its own summary, without population statistics."""
    stages, process = sample(path, allow_handle=True)
    if not process:
        raise SystemExit(f"{path} has no process sample")
    if "first_redraw" not in stages:
        print("**Only the Windows handle was observed.** First redraw timing is missing.")
    print("### Packaged launch (one run)")
    print()
    print("| Main process | Measurement |")
    print("| --- | ---: |")
    for name, value in sorted(stages.items()):
        print(f"| {name} | {value:.2f} ms |")
    print(f"| Resident memory | {process['rss_mib']:.1f} MiB |")
    print(f"| Idle CPU | {process['idle_cpu_percent']:.2f}% of one core |")


def historical():
    # Original macOS data treats the first run as a warm-up.
    results = pathlib.Path(__file__).parent / "results"
    for path in sorted(results.glob("*.jsonl")):
        runs = [json.loads(line) for line in path.read_text().splitlines() if line.strip()][1:]
        windows = [r["first_window_s"] for r in runs if r["first_window_s"] > 0]
        print(f"{path.stem}: runs={len(runs)}"
              f" first_window_s={statistics.median(windows):.2f} (shown {len(windows)}/{len(runs)})"
              f" footprint_mib={statistics.median(r['footprint_mib'] for r in runs):.0f}"
              f" idle_cpu_percent={statistics.median(r['idle_cpu_percent'] for r in runs):.1f}"
              f" processes={statistics.median(r['processes'] for r in runs):.0f}")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--smoke", type=pathlib.Path, help="one package smoke trace")
    mode.add_argument("--startup", nargs="+", type=pathlib.Path, help="one trace file per launch")
    args = parser.parse_args()
    if args.smoke:
        smoke(args.smoke)
    elif args.startup:
        startup(args.startup)
    else:
        historical()
