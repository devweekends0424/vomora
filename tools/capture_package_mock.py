#!/usr/bin/env python3
"""Capture isolated CLI replay evidence from the exact staged pre-sign binary."""
import argparse
import hashlib
import json
from pathlib import Path
import subprocess
import stat
import sys

from package_input_manifest import completed_build, json_from, validate_evidence, verify_binary

RUNS = ("motion-replay", "conversation-replay", "irodori-probe-replay")


class CaptureFailure(ValueError):
    def __init__(self, code, message):
        super().__init__(message)
        self.code = code


def invoke(binary, flag):
    try:
        proc = subprocess.run([str(binary.resolve(strict=True)), flag], stdin=subprocess.DEVNULL,
                              capture_output=True, timeout=20, check=False)
    except subprocess.TimeoutExpired:
        raise CaptureFailure("cli_timeout", "synthetic CLI timed out") from None
    except OSError:
        raise CaptureFailure("cli_launch_failed", "synthetic CLI could not start") from None
    if proc.returncode != 0:
        raise CaptureFailure("cli_exit_nonzero", "synthetic CLI exited with a nonzero status")
    if proc.stderr or len(proc.stdout) > 32_768:
        raise CaptureFailure("cli_output_invalid", "synthetic CLI output is not a bounded clean result")
    try:
        result = json.loads(proc.stdout)
    except (UnicodeError, ValueError, RecursionError):
        raise CaptureFailure("cli_output_invalid", "synthetic CLI output is not valid JSON") from None
    if not isinstance(result, dict):
        raise CaptureFailure("cli_output_invalid", "synthetic CLI result is not an object")
    return result


def identity(path):
    meta = path.lstat()
    if not stat.S_ISREG(meta.st_mode):
        raise CaptureFailure("artifact_changed", "expected a regular staged artifact")
    return (meta.st_dev, meta.st_ino, meta.st_size, meta.st_mtime_ns, meta.st_ctime_ns)


def capture(build, binary):
    inputs, digest = completed_build(build)
    if "binary_basename" in inputs and binary.name != inputs["binary_basename"]:
        raise CaptureFailure("artifact_changed", "artifact basename differs from the build receipt")
    initial = identity(binary)
    verify_binary(binary, digest)

    def stable():
        try:
            good = identity(binary) == initial
        except OSError:
            good = False
        if not good:
            raise CaptureFailure("artifact_changed", "staged artifact identity changed during capture")

    def invoke_checked(flag):
        stable()
        response = invoke(binary, flag)
        stable()
        return response

    version = invoke_checked("--build-info-json")
    ctx = version.get("build_context") if isinstance(version, dict) else None
    if not isinstance(ctx, dict) or ctx.get("build_id") != inputs["commit"]:
        raise CaptureFailure("build_id_mismatch", "compiled build ID does not match the build receipt")
    fields = {"motion-replay": ("passed",),
              "conversation-replay": ("passed", "plays_audio", "uses_real_provider", "measures_wall_clock_latency"),
              "irodori-probe-replay": ("passed", "creates_processes", "uses_network")}
    # Record only typed evidence needed by validate_evidence, not arbitrary
    # provider/runtime objects or environment labels printed by a candidate.
    runs = {}
    for name in RUNS:
        result = invoke_checked("--harness-" + name)
        runs[name] = {key: result.get(key) for key in fields[name]}
    output = {"schema": 1, "mode": "packaged_cli_synthetic",
              "commit": inputs["commit"], "binary_sha256": digest, "build_context": {"build_id": inputs["commit"]},
              "runs": runs}
    verify_binary(binary, digest)
    stable()
    validate_evidence(output, inputs["commit"], digest)
    raw = (json.dumps(output, sort_keys=True, ensure_ascii=True, indent=2) + "\n").encode()
    if len(raw) > 65_536:
        raise ValueError("synthetic evidence exceeds size limit")
    receipt = {"schema": 1, "kind": "mock", "status": "pass", "test_id": "packaged-cli-replays-v1",
               "commit": inputs["commit"], "binary_sha256": digest,
               "evidence_sha256": hashlib.sha256(raw).hexdigest()}
    return raw, receipt


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("build_receipt", type=Path)
    parser.add_argument("staged_binary", type=Path)
    parser.add_argument("--evidence-out", type=Path, required=True)
    parser.add_argument("--json-errors", action="store_true", help="return a fixed failure code only")
    args = parser.parse_args()
    try:
        raw, receipt = capture(json_from(args.build_receipt), args.staged_binary)
        with args.evidence_out.open("xb") as stream:
            stream.write(raw)
    except (OSError, ValueError, TypeError, subprocess.TimeoutExpired) as error:
        code = error.code if isinstance(error, CaptureFailure) else "capture_refused"
        if args.json_errors:
            print(json.dumps({"status": "hold", "reason_code": code}), file=sys.stderr)
        else:
            reason = str(error) if isinstance(error, CaptureFailure) or type(error) is ValueError else type(error).__name__
            print(f"HOLD [{code}]: {reason}", file=sys.stderr)
        return 1
    print(json.dumps(receipt, sort_keys=True, indent=2))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
