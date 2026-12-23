#!/usr/bin/env python3
"""Explain declared build conditions without probing or installing dependencies."""
import argparse
import json
from pathlib import Path
import re

ROOT = Path(__file__).resolve().parents[1]
TARGETS = ("linux", "macos", "windows")
FEATURES = ("candle", "macos-camera", "syphon")
MAC_ONLY = ("macos-camera", "syphon")
VERSION = re.compile(r"[0-9]+\.[0-9]+\.[0-9]+")


def workflow_pin(text):
    matches = re.findall(r"^  RUST_VERSION: '([0-9]+\.[0-9]+\.[0-9]+)'$", text, re.M)
    if len(matches) != 1:
        raise ValueError("exactly one CI pin required")
    return matches[0]


def documented_defaults(text, features):
    rows = re.findall(r"^<!-- cargo-default-features: (\[.*\]) -->$", text, re.M)
    if len(rows) != 1 or json.loads(rows[0]) != sorted(features):
        raise ValueError("documented defaults do not match the direct Cargo default feature list")


def assess(target, features, expected_ci_pin, rust_version=None, linux_audio="unknown"):
    if target not in TARGETS or any(f not in FEATURES for f in features):
        raise ValueError("unknown target or feature")
    if rust_version is not None and not VERSION.fullmatch(rust_version):
        raise ValueError("expected a numeric major.minor.patch toolchain version")
    if linux_audio not in ("unknown", "ready", "pkg_config_missing", "alsa_pc_missing"):
        raise ValueError("unknown audio dependency state")
    if target != "linux" and linux_audio != "unknown":
        raise ValueError("Linux audio dependency state applies only to Linux")
    state = {
        "pkg_config_missing": ["pkg-config"],
        "alsa_pc_missing": ["libasound2-dev"],
    }.get(linux_audio, [])
    return {
        "target": target,
        "ci_pinned_rust": expected_ci_pin,
        "rust_minimum_verified": False,
        "toolchain_matches_ci_pin": None if rust_version is None else rust_version == expected_ci_pin,
        "features": {f: ("unavailable_on_target" if f in MAC_ONLY and target != "macos" else
                          "requested_unverified" if f in features else "optional_off") for f in FEATURES},
        "debian_ubuntu_build_package_hints": state,
        "dependency_probe_performed": False,
        "native_verified": False,
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--target", required=True, choices=TARGETS)
    parser.add_argument("--feature", choices=FEATURES, action="append", default=[])
    parser.add_argument("--rust-version", help="declared version; must be major.minor.patch")
    parser.add_argument("--linux-audio", choices=("unknown", "ready", "pkg_config_missing", "alsa_pc_missing"),
                        default="unknown", help="operator-declared dependency state; not probed")
    args = parser.parse_args()
    try:
        pin = workflow_pin((ROOT / ".github/workflows/development-ci.yml").read_text(encoding="utf-8"))
        summary = assess(args.target, args.feature, pin, args.rust_version, args.linux_audio)
    except (OSError, ValueError) as exc:
        parser.error(str(exc))
    print(json.dumps(summary, sort_keys=True))


if __name__ == "__main__":
    main()
