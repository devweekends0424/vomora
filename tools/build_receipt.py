#!/usr/bin/env python3
"""Capture the exact inputs and outcome of an offline Cargo check or build."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import platform
import subprocess
import sys
import time

from release_build_scratch import (RETIRED, create, inspect_identity, require_capacity,
                                   scratch_claim)
from package_input_manifest import SDK_VERSION, TARGET, toolchain_host

ROOT = Path(__file__).resolve().parents[1]
FEATURES = ("candle", "macos-camera", "syphon")


def output(*args):
    return subprocess.check_output(args, cwd=ROOT, text=True, timeout=15).strip()


def hash_file(path):
    with path.open("rb") as stream:
        digest = hashlib.sha256()
        while chunk := stream.read(1024 * 1024):
            digest.update(chunk)
        return digest.hexdigest()


def elapsed_ms(start):
    return max(0, time.monotonic_ns() - start) // 1_000_000


def main():
    preparation_start = time.monotonic_ns()
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--features", nargs="*", choices=FEATURES, default=[])
    parser.add_argument("--mode", choices=("check", "build"), default="check")
    parser.add_argument("--release", action="store_true", help="build the release profile")
    parser.add_argument("--embed-commit", action="store_true", help="set the compiled build ID to HEAD")
    parser.add_argument("--probe", action="store_true", help="record inputs only; do not execute Cargo")
    parser.add_argument("--target", help="explicit Cargo target triple; omitted means effective target is unrecorded")
    parser.add_argument("--opt-level", type=int, choices=range(4), help="explicit package release optimization level")
    parser.add_argument("--probe-macos-sdk", action="store_true", help="record xcrun-selected SDK version, not a linker trace")
    parser.add_argument("--dependency-cache", choices=("unknown", "cold", "warm"), default="unknown",
                        help="operator-declared cache label, not independently measured")
    parser.add_argument("--min-free-bytes", type=int, default=2 * 1024**3,
                        help="stop before Cargo if the scratch filesystem is below this threshold")
    parser.add_argument("--scratch-target", type=Path, help="reuse an explicitly pinned tool-owned scratch")
    parser.add_argument("--expect-target-id", help="independently recorded local device:inode")
    args = parser.parse_args()
    if (args.scratch_target is None) != (args.expect_target_id is None) or (
            args.probe and args.scratch_target is not None):
        parser.error("scratch-target and expect-target-id must be supplied together for a real run")
    if args.min_free_bytes < 1:
        parser.error("--min-free-bytes must be positive")
    if args.embed_commit and (args.probe or args.mode != "build"):
        parser.error("--embed-commit requires an actual build")
    if args.release and args.mode != "build":
        parser.error("--release requires --mode build")
    if args.target is not None and not TARGET.fullmatch(args.target):
        parser.error("--target requires a target triple, not a target specification path")
    if args.opt_level is not None and not args.release:
        parser.error("--opt-level requires --release")
    if args.probe_macos_sdk and platform.system() != "Darwin":
        parser.error("the macOS SDK probe is only available on Darwin")
    change = output("git", "status", "--porcelain", "--untracked-files=all")
    if change:
        parser.error("use a clean checkout of the recorded source commit")
    commit = output("git", "rev-parse", "HEAD")
    cargo = output("cargo", "-V")
    rust = output("rustc", "-Vv")
    command = ["cargo", args.mode, "--locked", "--offline"]
    if args.release:
        command.append("--release")
    if args.target is not None:
        command += ["--target", args.target]
    if args.opt_level is not None:
        command += ["--config", f"profile.release.package.aivtuber.opt-level={args.opt_level}"]
    if args.mode == "check":
        command.append("--all-targets")
    selected = sorted(set(args.features))
    if selected:
        command += ["--features", ",".join(selected)]
    receipt = {"schema": 1, "git_commit": commit, "cargo_version": cargo,
               "rustc_detail": rust, "os": platform.system(), "os_release": platform.release(),
               "cpu": platform.machine(), "features": selected, "command": command,
               "cargo_lock_sha256": hash_file(ROOT / "Cargo.lock"),
               "execution": "not_run" if args.probe else "started"}
    if host := toolchain_host(rust):
        receipt["compiler_host_triple"] = host
    if args.target is not None:
        receipt["target_triple"] = args.target
    if args.opt_level is not None:
        receipt["explicit_opt_level"] = args.opt_level
    if args.probe_macos_sdk:
        try:
            sdk_version = output("xcrun", "--sdk", "macosx", "--show-sdk-version")
        except (OSError, subprocess.SubprocessError):
            parser.error("could not identify the xcrun-selected macOS SDK")
        if not SDK_VERSION.fullmatch(sdk_version):
            parser.error("could not safely record the macOS SDK version")
        receipt["native_sdk"] = {"kind": "macosx", "scope": "xcrun_selected", "version": sdk_version}
    receipt["dependency_cache"] = {"declared": args.dependency_cache, "observed": False}
    timings = {"preparation_ms": None, "cargo_ms": None, "verification_ms": None}
    receipt["timings_ms"] = timings
    status = 0
    if not args.probe:
        try:
            if args.scratch_target is None:
                target = create()
            else:
                target, _ = inspect_identity(args.scratch_target, args.expect_target_id)
                if (target.parent / RETIRED).exists() or (target.parent / RETIRED).is_symlink():
                    raise ValueError("retired scratch")
        except (OSError, ValueError):
            receipt.update(execution="scratch_identity_hold", exit_code=1)
            print(json.dumps(receipt, indent=2))
            return 1
        with scratch_claim(target):
            if args.scratch_target is not None:
                try:
                    inspect_identity(target, args.expect_target_id)
                    if (target.parent / RETIRED).exists() or (target.parent / RETIRED).is_symlink():
                        raise ValueError("retired scratch")
                except (OSError, ValueError):
                    receipt.update(execution="scratch_identity_hold", exit_code=1)
                    print(json.dumps(receipt, indent=2))
                    return 1
            try:
                require_capacity(target, args.min_free_bytes)
            except (OSError, ValueError):
                receipt.update(execution="scratch_capacity_hold", exit_code=1)
                timings["preparation_ms"] = elapsed_ms(preparation_start)
                print(f"Scratch retained for inspection: {target}", file=sys.stderr)
                print(json.dumps(receipt, indent=2))
                return 1
            env = os.environ.copy()
            env["CARGO_TARGET_DIR"] = str(target)
            env.pop("AIVTUBER_BUILD_ID", None)
            env.pop("AIVTUBER_BUILD_NAMESPACE", None)
            if args.embed_commit:
                env["AIVTUBER_BUILD_ID"] = commit
                receipt["build_id"] = commit
            timings["preparation_ms"] = elapsed_ms(preparation_start)
            cargo_start = time.monotonic_ns()
            try:
                proc = subprocess.run(command, cwd=ROOT, env=env, stdout=sys.stderr, stderr=None)
            except KeyboardInterrupt:
                status = 130
                receipt.update(execution="interrupted", exit_code=status)
            except (OSError, subprocess.SubprocessError):
                status = 1
                receipt.update(execution="cargo_launch_failed", exit_code=status)
            else:
                status = proc.returncode
                receipt.update(execution="completed" if status == 0 else "cargo_failed", exit_code=status)
                if status < 0:
                    receipt["execution"] = "interrupted"
                    status = 128 - status
            timings["cargo_ms"] = elapsed_ms(cargo_start)
            if status == 0:
                verify_start = time.monotonic_ns()
                profile = "release" if args.release else "debug"
                target_subdir = target / args.target if args.target is not None else target
                builds_windows = "-windows-" in args.target if args.target is not None else os.name == "nt"
                binary = target_subdir / profile / ("aivtuber.exe" if builds_windows else "aivtuber")
                try:
                    source_unchanged = (not output("git", "status", "--porcelain", "--untracked-files=all")
                                        and output("git", "rev-parse", "HEAD") == commit)
                    if not source_unchanged:
                        receipt.update(execution="source_changed", source_tree="dirty_or_changed")
                        status = 1
                    else:
                        receipt["source_tree"] = "clean"
                    if args.mode == "build" and status == 0:
                        if not binary.is_file() or binary.is_symlink():
                            receipt["execution"] = "artifact_missing"
                            status = 1
                            print("Expected native executable is missing from this scratch build.", file=sys.stderr)
                        else:
                            receipt["binary_sha256"] = hash_file(binary)
                            receipt["binary_basename"] = binary.name
                except (OSError, subprocess.SubprocessError):
                    receipt["execution"] = "verification_failed"
                    status = 1
                finally:
                    timings["verification_ms"] = elapsed_ms(verify_start)
        print(f"Scratch retained for inspection: {target}", file=sys.stderr)
    else:
        timings["preparation_ms"] = elapsed_ms(preparation_start)
    print(json.dumps(receipt, indent=2))
    return 0 if args.probe else status


if __name__ == "__main__":
    raise SystemExit(main())
