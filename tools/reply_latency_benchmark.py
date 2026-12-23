#!/usr/bin/env python3
"""Summarize anonymous, manually scored reply latency trials; never play audio."""

import argparse
import csv
import json
from collections import Counter
from pathlib import Path

TRIALS = frozenset(range(1, 21))
OUTCOMES = frozenset({"valid", "wrong", "silence", "filler_only", "failed", "cancelled"})
NATURALNESS = frozenset({"yes", "no", "unknown"})
MEMORY = frozenset({"normal", "warning", "critical", "unknown"})
FIELDS = ("trial", "outcome", "first_perceived_ms", "natural", "memory_pressure")
ALLOWED_MODES = ("audible", "app_proxy", "synthetic")
ALLOWED_RUNS = ("cold", "warm", "unknown")


def percentile(sorted_ms, percent):
    # Nearest rank. Unknown/failed trials are excluded only from conditional
    # percentiles, not from the 20-trial pass count.
    rank = (len(sorted_ms) * percent + 99) // 100
    return sorted_ms[rank - 1] if rank else None


def summarize(rows, measurement, warmth):
    if measurement not in ALLOWED_MODES or warmth not in ALLOWED_RUNS:
        raise ValueError("invalid measurement or warmth")
    seen = set()
    latencies = []
    outcomes = Counter()
    natural = Counter()
    pressure = Counter()
    for row in rows:
        if set(row) != set(FIELDS) or any(value is None for value in row.values()):
            raise ValueError("row differs from the anonymous column schema")
        trial = int(row["trial"])
        if trial not in TRIALS or trial in seen:
            raise ValueError("expected distinct trial IDs 1 through 20")
        seen.add(trial)
        outcome = row["outcome"]
        if outcome not in OUTCOMES or row["natural"] not in NATURALNESS or row["memory_pressure"] not in MEMORY:
            raise ValueError("invalid outcome, naturalness or memory pressure")
        outcomes[outcome] += 1
        natural[row["natural"]] += 1
        pressure[row["memory_pressure"]] += 1
        if outcome == "valid":
            ms = int(row["first_perceived_ms"])
            if not 0 <= ms <= 600_000:
                raise ValueError("out of bounds latency")
            latencies.append(ms)
        elif row["first_perceived_ms"] != "":
            raise ValueError("invalid trial must have an empty latency")
    if seen != TRIALS:
        raise ValueError("record all 20 trials, including invalid ones")
    latencies.sort()
    within = sum(ms <= 2_000 for ms in latencies)
    return {
        "measurement": measurement,
        "warmth": warmth,
        "trial_count": len(seen),
        "valid_latency_count": len(latencies),
        "p50_valid_ms": percentile(latencies, 50),
        "p90_valid_ms": percentile(latencies, 90),
        "valid_within_2s": within,
        "audible_target_met": within >= 18 if measurement == "audible" else None,
        "outcomes": dict(sorted(outcomes.items())),
        "naturalness": dict(sorted(natural.items())),
        "memory_pressure": dict(sorted(pressure.items())),
    }


def run():
    parser = argparse.ArgumentParser(__doc__)
    parser.add_argument("input", type=Path)
    parser.add_argument("--measurement", choices=ALLOWED_MODES, required=True)
    parser.add_argument("--warmth", choices=ALLOWED_RUNS, required=True)
    args = parser.parse_args()
    try:
        if not args.input.is_file() or args.input.stat().st_size > 65_536:
            raise ValueError("expected an anonymous CSV file no larger than 64 KiB")
        with args.input.open(encoding="utf-8", newline="") as reader:
            csv_reader = csv.DictReader(reader)
            if tuple(csv_reader.fieldnames or ()) != FIELDS:
                raise ValueError("unexpected anonymous column schema")
            result = summarize(csv_reader, args.measurement, args.warmth)
    except (OSError, ValueError, csv.Error, UnicodeError):
        parser.exit(1, "Invalid benchmark CSV. Check the required schema and all 20 trials.\n")
    print(json.dumps(result, ensure_ascii=False, sort_keys=True))


if __name__ == "__main__":
    run()
