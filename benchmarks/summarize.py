"""Summarize packaged launch traces or the historical macOS benchmark."""

import argparse
import collections
import json
import math
import pathlib
import re
import statistics


def startup(paths):
    """Each trace is a separate launch. Keep missing stages visible in the denominator."""
    samples = collections.defaultdict(list)
    for path in paths:
        stages = {}
        for line in path.read_text(encoding="utf-8-sig").splitlines():
            marker = re.fullmatch(r"mercury-startup ([a-z_]+) ([0-9]+)", line)
            if marker:
                stages.setdefault(marker[1], int(marker[2]) / 1000)
        if "first_redraw" not in stages:
            raise SystemExit(f"{path} has no first redraw marker")
        for name, elapsed in stages.items():
            samples[name].append(elapsed)
    for name, values in sorted(samples.items()):
        p95 = sorted(values)[math.ceil(0.95 * len(values)) - 1]
        print(f"{name} runs={len(values)}/{len(paths)} "
              f"median_ms={statistics.median(values):.2f} p95_ms={p95:.2f}")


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
    parser.add_argument("--startup", nargs="+", type=pathlib.Path, help="one trace file per launch")
    args = parser.parse_args()
    if args.startup:
        startup(args.startup)
    else:
        historical()
