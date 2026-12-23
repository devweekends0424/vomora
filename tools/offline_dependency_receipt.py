#!/usr/bin/env python3
"""Extract explicit offline Cargo cache misses from a supplied local receipt, not a cache scan."""
import argparse
import json
from pathlib import Path
import re

from review_lock_change import NAME, VERSION

MAX_BYTES = 1024 * 1024
DOWNLOAD_FAILURE = re.compile(r'^(?:error: )?failed to download `([^ `]+) v([^`]+)`$')
OFFLINE_CAUSE = 'attempting to make an HTTP request, but --offline was specified'


def classify(text, exit_code):
    if exit_code == 0:
        return {"status": "command_passed", "missing": [], "inventory_complete": False}
    lines = [line.strip() for line in text.splitlines() if line.strip()]
    missing = set()
    for i, line in enumerate(lines):
        match = DOWNLOAD_FAILURE.fullmatch(line)
        if not match or lines[i + 1 : i + 3] != ["Caused by:", OFFLINE_CAUSE]:
            continue
        name, version = match.groups()
        if NAME.fullmatch(name) and VERSION.fullmatch(version):
            missing.add((name, version))
    return {"status": "cache_miss_observed" if missing else "failure_unclassified",
            "missing": [{"name": name, "version": version} for name, version in sorted(missing)],
            "inventory_complete": False}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("receipt", type=Path, help="local selected compiler receipt only")
    parser.add_argument("--exit-code", required=True, type=int)
    args = parser.parse_args()
    try:
        with args.receipt.open("rb") as stream:
            raw = stream.read(MAX_BYTES + 1)
        if len(raw) > MAX_BYTES:
            raise ValueError("too large")
        result = classify(raw.decode("utf-8"), args.exit_code)
    except (OSError, ValueError):
        parser.error("invalid or unreadable offline receipt")
    print(json.dumps(result))
    return int(args.exit_code != 0)


if __name__ == "__main__":
    raise SystemExit(main())
