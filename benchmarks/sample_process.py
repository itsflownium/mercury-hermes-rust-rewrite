"""Measure main-process resident memory and CPU after a Unix package smoke launch."""

from pathlib import Path
import argparse
import os
import subprocess
import sys
import time


def linux(pid):
    # The executable name may itself contain spaces and closing parentheses.
    row = Path(f"/proc/{pid}/stat").read_text()
    return linux_sample(row, os.sysconf("SC_PAGE_SIZE"), os.sysconf("SC_CLK_TCK"))


def linux_sample(row, page_size, clock_ticks):
    fields = row.rsplit(") ", 1)[1].split()
    ticks = int(fields[11]) + int(fields[12])
    rss = int(fields[21]) * page_size
    return fields[19], rss, ticks * 1_000_000 // clock_ticks


def mac_sample(row):
    rss_kib, cpu, started = row.strip().split(None, 2)
    days, _, clock = cpu.rpartition("-")
    seconds = 0.0
    for part in clock.split(":"):
        seconds = seconds * 60 + float(part)
    elapsed = int(days or "0") * 86_400 + seconds
    return started, int(rss_kib) * 1024, round(elapsed * 1_000_000)


def macos(pid):
    row = subprocess.check_output(
        ["ps", "-p", str(pid), "-o", "rss=,time=,lstart="],
        text=True, env={**os.environ, "LC_ALL": "C"},
    )
    return mac_sample(row)


def sample(read, pid, seconds):
    identity, _, cpu_start = read(pid)
    start = time.monotonic_ns()
    time.sleep(seconds)
    same, resident, cpu_end = read(pid)
    wall = (time.monotonic_ns() - start) // 1000
    if same != identity or resident <= 0 or cpu_end < cpu_start or wall <= 0:
        raise RuntimeError("The launched application stopped during the idle sample")
    return f"mercury-process {resident} {cpu_end - cpu_start} {wall}"


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("pid", type=int)
    parser.add_argument("--seconds", type=float, default=5)
    args = parser.parse_args()
    if args.pid <= 0 or not 0 < args.seconds <= 300:
        parser.error("Use a positive process ID and a sample duration of up to 300 seconds")
    if sys.platform not in {"linux", "darwin"}:
        parser.error("Use the Windows smoke script on Windows")
    print(sample(linux if sys.platform == "linux" else macos, args.pid, args.seconds))
