#!/usr/bin/env python3
"""Measure the LE2120 RTC offset against the build host, in seconds."""

import argparse
import os
from pathlib import Path
import statistics
import subprocess
import time


def estimate(samples):
    # Each counter read is quantized to seconds. Discard slow USB transfers.
    offsets = [(start + end) // 2_000_000_000 - counter
               for start, counter, end in samples
               if 0 <= end - start < 1_000_000_000 and counter >= 0]
    if len(offsets) < 3 or max(offsets) - min(offsets) > 2:
        raise ValueError("No consistent RTC reading over USB")
    offset = statistics.median_low(offsets)
    if not 0 <= offset < 2**32:
        raise ValueError("Check the host clock and the phone's RTC")
    return offset


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("serial")
    parser.add_argument("output", type=Path)
    args = parser.parse_args()

    def read(*command):
        return subprocess.check_output(
            ["adb", "-s", args.serial, "exec-out", *command], timeout=10
        ).strip()

    if read("getprop", "ro.product.model") != b"LE2120":
        raise SystemExit("Expected a OnePlus 9 Pro LE2120")
    clock = "/sys/class/rtc/rtc0"
    if not read("su", "-c", f"cat {clock}/name").startswith(b"rtc-pm8xxx "):
        raise SystemExit("Expected the PMK8350 RTC")
    samples = []
    for _ in range(7):
        start = time.time_ns()
        value = int(read("su", "-c", f"cat {clock}/since_epoch"))
        samples.append((start, value, time.time_ns()))
    offset = estimate(samples)
    os.umask(0o077)
    with args.output.open("x", encoding="ascii") as file:
        print(offset, file=file)
    print(f"Saved RTC offset in {args.output}")


if __name__ == "__main__":
    main()
