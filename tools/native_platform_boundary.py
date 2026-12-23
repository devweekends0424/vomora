#!/usr/bin/env python3
"""Validate platform identity labels, not actual hardware or acceptance."""
import argparse
import json
from pathlib import Path
import re
import sys

from check_native_release_evidence import read_unique_object

DIGEST = re.compile(r"[0-9a-f]{64}")
SCOPES = {
    "linux_x11_display": ("linux", "native", "x11", "visual_display"),
    "linux_wayland_display": ("linux", "native", "wayland", "visual_display"),
    "linux_arm64_default_link": ("linux", "native", "none", "linked_default"),
    "windows_first_display": ("windows", "native", "windows_desktop", "visual_display"),
    "mac_intel_native": ("macos", "native", "macos_desktop", "visual_display"),
    "mac_intel_rosetta": ("macos", "translated", "macos_desktop", "visual_display"),
}


def assess(record, expected_scope, expected_digest):
    def hold(reason):
        return {"status": "hold", "reason_code": reason, "native_verified": False}

    if not isinstance(expected_digest, str) or not DIGEST.fullmatch(expected_digest):
        return hold("invalid_candidate")
    if expected_scope not in SCOPES:
        return hold("unknown_scope")
    required = {"os", "host_arch", "binary_arch", "execution", "session",
                "observation", "candidate_sha256", "origin", "result"}
    if not isinstance(record, dict) or set(record) != required:
        return hold("invalid_record")
    if record["candidate_sha256"] != expected_digest:
        return hold("different_candidate")
    if tuple(record[k] for k in ("os", "execution", "session", "observation")) != SCOPES[expected_scope]:
        return hold("different_platform_scope")
    if expected_scope == "mac_intel_rosetta":
        arches = [("arm64", "x86_64")]
    elif expected_scope == "mac_intel_native":
        arches = [("x86_64", "x86_64")]
    elif expected_scope == "linux_arm64_default_link":
        arches = [("arm64", "arm64")]
    else:
        arches = [("arm64", "arm64"), ("x86_64", "x86_64")]
    if (record["host_arch"], record["binary_arch"]) not in arches:
        return hold("different_architecture")
    if record["result"] != "pass":
        return hold("observation_not_passed")
    if record["origin"] != "operator_declared":
        return hold("no_native_observation")
    return {"status": "labels_match", "scope": expected_scope, "native_verified": False}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--scope", required=True, choices=tuple(SCOPES))
    parser.add_argument("--candidate-sha256", required=True)
    parser.add_argument("record", type=Path)
    args = parser.parse_args()
    try:
        with args.record.open("rb") as stream:
            raw = stream.read(8193)
        if len(raw) > 8192:
            raise ValueError("record too large")
        record = json.loads(raw, object_pairs_hook=read_unique_object)
    except (OSError, ValueError, RecursionError):
        record = None
    result = assess(record, args.scope, args.candidate_sha256)
    print(json.dumps(result))
    return int(result["status"] == "hold")


if __name__ == "__main__":
    sys.exit(main())
