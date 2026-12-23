#!/usr/bin/env python3
"""Validate a declared CI text-artifact summary without uploading files."""
import argparse
import json
from pathlib import Path
import sys

SYSTEMS = {"ubuntu-24.04", "macos-15", "windows-2025"}
CHECKS = {"pass", "failed", "not_run"}
PHASES = {"pass", "failed", "not_run", "timeout"}
MAX_BYTES = 8192
MAC_SINGLE_FEATURES = {'candle', 'macos-camera', 'syphon'}


def unique(pairs):
    result = {}
    for name, value in pairs:
        if name in result:
            raise ValueError("duplicate fields")
        result[name] = value
    return result


def assess(data):
    if not isinstance(data, dict) or type(data.get("schema")) is not int or data["schema"] not in (1, 2):
        raise ValueError("unknown CI summary schema")
    fields = {"schema", "runner", "dependency_preparation", "offline_checks"}
    if data["schema"] == 2:
        fields.add("feature_checks")
    if set(data) != fields:
        raise ValueError("only fixed CI summary fields can be shared")
    runner = data["runner"]
    prep = data["dependency_preparation"]
    checks = data["offline_checks"]
    if not isinstance(runner, str) or runner not in SYSTEMS:
        raise ValueError("unknown runner class")
    if not isinstance(prep, str) or prep not in PHASES:
        raise ValueError("unknown dependency state")
    if (not isinstance(checks, dict) or set(checks) != {"default", "all_features"}
            or any(not isinstance(state, str) or state not in CHECKS for state in checks.values())):
        raise ValueError("invalid offline status")
    if checks["all_features"] != "not_run" and runner != "macos-15":
        raise ValueError("only the Mac matrix entry checks all features")
    required = ("default", "all_features") if runner == "macos-15" else ("default",)
    singles = data.get("feature_checks", {})
    if data["schema"] == 2:
        expected_features = MAC_SINGLE_FEATURES if runner == "macos-15" else set()
        if (not isinstance(singles, dict) or set(singles) != expected_features
                or any(not isinstance(state, str) or state not in CHECKS for state in singles.values())):
            raise ValueError("invalid individual feature checks")
    if prep != "pass":
        reason = {"timeout":"dependency_timeout", "failed":"dependency_failed",
                  "not_run":"dependency_not_run"}[prep]
    elif any(checks[k] == "failed" for k in required):
        reason = "offline_checks_failed"
    elif any(checks[k] != "pass" for k in required):
        reason = "offline_checks_incomplete"
    elif "failed" in singles.values():
        reason = "individual_feature_failed"
    elif "not_run" in singles.values():
        reason = "individual_feature_incomplete"
    elif data["schema"] == 1 and runner == "macos-15":
        reason = "individual_feature_not_recorded"
    else:
        reason = None
    return {"schema": data["schema"], "status": "hold" if reason else "offline_checks_passed",
            "reason_code": reason, "runner": runner, "dependency_preparation": prep,
            "offline_checks": checks, "feature_checks": singles,
            "native_verified": False, "native_mac_shortcut": "not_verified",
            "publication_approved": False}


def debug_summary(assessment):
    """Use only values from a validated CI assessment, not raw exception/log text."""
    return {key: assessment[key] for key in (
        "runner", "status", "reason_code", "native_mac_shortcut",
        "publication_approved")}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("summary", type=Path)
    parser.add_argument("--debug-summary", action="store_true",
                        help="print only fixed diagnostic fields; do not paste raw workflow logs")
    args = parser.parse_args()
    try:
        if not args.summary.is_file():
            raise ValueError("expected local regular file")
        with args.summary.open("rb") as stream:
            data = stream.read(MAX_BYTES + 1)
        if len(data) > MAX_BYTES:
            raise ValueError("CI summary too large")
        result = assess(json.loads(data, object_pairs_hook=unique))
    except (OSError, ValueError, RecursionError):
        print(json.dumps({"status": "hold", "reason_code": "invalid_artifact_summary",
                          "native_mac_shortcut": "not_verified", "publication_approved": False}))
        return 2
    print(json.dumps(debug_summary(result) if args.debug_summary else result))
    return int(result["status"] == "hold")


if __name__ == "__main__":
    sys.exit(main())
