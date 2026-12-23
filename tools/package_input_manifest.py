#!/usr/bin/env python3
"""Prepare path-free pre-signing inputs or compare explicit build receipts locally."""
import argparse
import hashlib
import json
from pathlib import Path
import re
import sys

COMMIT = re.compile(r"(?:[0-9a-f]{40}|[0-9a-f]{64})")
SHA256 = re.compile(r"[0-9a-f]{64}")
LABEL = re.compile(r"[A-Za-z0-9_.-]{1,96}")
VERSION = re.compile(r"(?:cargo|rustc) [0-9][A-Za-z0-9.-]*(?: \([0-9a-f]+ [0-9-]+\))?")
TARGET = re.compile(r"[A-Za-z0-9_]+(?:-[A-Za-z0-9_]+){1,5}")
SDK_VERSION = re.compile(r"[0-9]{1,3}(?:\.[0-9]{1,3}){1,3}")
OPT_LEVEL = re.compile(r"profile\.release\.package\.aivtuber\.opt-level=([0-3])")
FEATURES = {"macos-camera", "syphon", "candle"}


def json_from(path):
    with path.open("rb") as stream:
        raw = stream.read(65_537)
    if len(raw) > 65_536:
        raise ValueError("receipt exceeds size limit")
    return json.loads(raw)


def validated(pattern, value, field):
    if not isinstance(value, str) or not pattern.fullmatch(value):
        raise ValueError(f"invalid {field}")
    return value


def toolchain_host(rustc):
    hosts = [line.split(": ", 1)[1] for line in rustc.splitlines() if line.startswith("host: ")]
    if len(hosts) > 1:
        raise ValueError("ambiguous compiler host")
    return validated(TARGET, hosts[0], "compiler host triple") if hosts else None


def input_changes(before, after):
    return {key: {"before": before.get(key), "after": after.get(key)}
            for key in sorted(before.keys() | after.keys()) if before.get(key) != after.get(key)}


def inputs(receipt):
    if not isinstance(receipt, dict) or receipt.get("schema") != 1:
        raise ValueError("unknown build receipt schema")
    rustc = receipt.get("rustc_detail")
    if not isinstance(rustc, str) or not rustc:
        raise ValueError("missing Rust toolchain")
    host = toolchain_host(rustc)
    if "compiler_host_triple" in receipt and (host is None or receipt["compiler_host_triple"] != host):
        raise ValueError("compiler host receipt does not match rustc")
    sdk = None
    if "native_sdk" in receipt:
        item = receipt["native_sdk"]
        if not isinstance(item, dict) or set(item) != {"kind", "version", "scope"}                 or item["kind"] != "macosx" or item["scope"] != "xcrun_selected":
            raise ValueError("invalid native SDK observation")
        sdk = {"kind": "macosx", "scope": "xcrun_selected",
               "version": validated(SDK_VERSION, item["version"], "SDK version")}
    features = receipt.get("features")
    if not isinstance(features, list) or any(not isinstance(x, str) or x not in FEATURES for x in features):
        raise ValueError("unexpected Cargo feature")
    command = receipt.get("command")
    if (not isinstance(command, list) or not command or command[0] != "cargo"
            or not all(isinstance(x, str) for x in command)):
        raise ValueError("unsupported Cargo entry point")
    arguments = command[1:]
    toolchain = None
    if arguments and arguments[0].startswith("+"):
        toolchain = validated(re.compile(r"stable|[0-9]+\.[0-9]+\.[0-9]+"),
                              arguments[0][1:], "rustup toolchain selector")
        arguments = arguments[1:]
    global_flags = []
    if arguments[:1] == ["--config"]:
        global_flags, arguments = arguments[:2], arguments[2:]
    if not arguments or arguments[0] not in ("build", "check"):
        raise ValueError("unsupported Cargo entry point")
    command = ["cargo", arguments[0], *global_flags, *arguments[1:]]
    commit = validated(COMMIT, receipt.get("git_commit"), "source commit")
    if "build_id" in receipt and receipt["build_id"] != commit:
        raise ValueError("recorded build ID differs from source commit")
    incremental = receipt.get("cargo_incremental")
    if "cargo_incremental" in receipt and (type(incremental) not in (bool, int) or incremental not in (0, 1)):
        raise ValueError("invalid Cargo incremental setting")
    # Keep strictly approved flags only. Never export arbitrary command or paths.
    profile = "release" if "--release" in command else "dev"
    expected_flags = ["--locked", "--offline"]
    paired_flags = {}
    all_features = "--all-features" in command
    for flag in ("--release", "--all-targets", "--all-features"):
        if flag in command:
            expected_flags.append(flag)
    if all_features:
        if set(features) != FEATURES or len(features) != len(FEATURES):
            raise ValueError("all-features receipt must record every known Cargo feature exactly once")
    elif features:
        index = command.index("--features") if "--features" in command else -1
        if index < 0 or index + 1 == len(command) or sorted(command[index + 1].split(",")) != sorted(features):
            raise ValueError("feature receipt does not match the recorded Cargo invocation")
        expected_flags += ["--features", command[index + 1]]
    for flag, valid in (
        ("--config", lambda value: OPT_LEVEL.fullmatch(value)),
        ("--target", lambda value: TARGET.fullmatch(value)),
        ("--bin", lambda value: value == "aivtuber"),
        ("--jobs", lambda value: re.fullmatch(r"(?:[1-9]|[1-5][0-9]|6[0-4])", value)),
    ):
        if flag in command:
            index = command.index(flag)
            if index + 1 == len(command) or not valid(command[index + 1]):
                raise ValueError("unrecorded Cargo arguments would make packaging inputs incomplete")
            paired_flags[flag] = command[index + 1]
            expected_flags += [flag, paired_flags[flag]]
    if "--config" in paired_flags and profile != "release":
        raise ValueError("release profile override outside a release command")
    explicit_target = paired_flags.get("--target")
    if "target_triple" in receipt and (explicit_target is None or receipt["target_triple"] != explicit_target):
        raise ValueError("selected target receipt does not match Cargo arguments")
    opt_level = OPT_LEVEL.fullmatch(paired_flags["--config"])[1] if "--config" in paired_flags else None
    if "explicit_opt_level" in receipt and (type(receipt["explicit_opt_level"]) is not int
            or opt_level is None or receipt["explicit_opt_level"] != int(opt_level)):
        raise ValueError("optimization receipt does not match Cargo arguments")
    if sorted(command[2:]) != sorted(expected_flags):
        raise ValueError("unrecorded Cargo arguments would make packaging inputs incomplete")
    basename = None
    if "binary_basename" in receipt:
        basename = validated(re.compile(r"aivtuber(?:\.exe)?"), receipt["binary_basename"], "built artifact basename")
        if "binary_target" in receipt and receipt["binary_target"] != "aivtuber":
            raise ValueError("recorded binary target disagrees with the artifact")
    return {
        "commit": commit,
        "lock_sha256": validated(SHA256, receipt.get("cargo_lock_sha256"), "Cargo.lock hash"),
        "cargo": validated(VERSION, receipt.get("cargo_version"), "Cargo version"),
        "rustc": validated(VERSION, rustc.splitlines()[0], "Rust version"),
        "os": validated(LABEL, receipt.get("os"), "OS"),
        "os_release": validated(LABEL, receipt.get("os_release"), "OS release"),
        "cpu": validated(LABEL, receipt.get("cpu"), "CPU"),
        "features": sorted(features), "profile": profile,
        "cargo_mode": command[1], "all_targets": "--all-targets" in expected_flags,
        "offline_locked": True,
        **({"feature_selection": "all"} if all_features else {}),
        **({"aivtuber_release_opt_level": int(opt_level)} if opt_level is not None else {}),
        **({"compiler_host_triple": host} if host is not None else {}),
        **({"target_triple": explicit_target} if explicit_target is not None else {}),
        **({"native_sdk": sdk} if sdk is not None else {}),
        **({"binary_target": paired_flags["--bin"]} if "--bin" in paired_flags else {}),
        **({"binary_basename": basename} if basename is not None else {}),
        **({"cargo_jobs": int(paired_flags["--jobs"])} if "--jobs" in paired_flags else {}),
        **({"build_namespace": validated(LABEL, receipt["build_namespace"], "build namespace")}
           if "build_namespace" in receipt else {}),
        **({"cargo_incremental": bool(incremental)} if incremental is not None else {}),
        **({"rustup_toolchain": toolchain} if toolchain is not None else {}),
        **({"build_id": commit} if "build_id" in receipt else {}),
    }


def completed_build(receipt):
    data = inputs(receipt)
    if (receipt.get("execution") != "completed" or type(receipt.get("exit_code")) is not int
            or receipt["exit_code"] != 0 or data["cargo_mode"] != "build"):
        raise ValueError("packing requires a successful exact build, not a probe or type check")
    binary = validated(SHA256, receipt.get("binary_sha256"), "tested pre-sign binary hash")
    return data, binary


def verify_binary(path, recorded):
    # Artifacts are explicit local files, not a path taken from a receipt.
    if path.is_symlink() or not path.is_file():
        raise ValueError("expected a regular local build artifact (no links)")
    with path.open("rb") as artifact:
        digest = hashlib.sha256()
        size = 0
        for chunk in iter(lambda: artifact.read(1024 * 1024), b""):
            digest.update(chunk)
            size += len(chunk)
    if digest.hexdigest() != recorded:
        raise ValueError("artifact does not match its recorded build digest")
    return size


def compare_binaries(before, before_binary, after, after_binary):
    before_inputs, before_sha = completed_build(before)
    after_inputs, after_sha = completed_build(after)
    differences = input_changes(before_inputs, after_inputs)
    if differences:
        raise ValueError("recorded build inputs differ: " + ", ".join(differences))
    for data, artifact in ((before_inputs, before_binary), (after_inputs, after_binary)):
        if "binary_basename" in data and artifact.name != data["binary_basename"]:
            raise ValueError("artifact basename differs from the build receipt")
    if before_binary.samefile(after_binary):
        raise ValueError("give two distinct artifact files")
    verify_binary(before_binary, before_sha)
    verify_binary(after_binary, after_sha)
    if before_sha != after_sha:
        raise ValueError("build artifact bytes differ")
    return {"comparison": "identical_bytes", "binary_sha256": before_sha, "inputs": before_inputs,
            "scope": "matches supplied artifacts and recorded inputs only; independent runs not attested"}


def compare_feature_size(before, before_binary, after, after_binary):
    first, first_sha = completed_build(before)
    second, second_sha = completed_build(after)
    differences = input_changes(first, second)
    allowed = {"features", "feature_selection"}
    if not differences or not set(differences) <= allowed:
        raise ValueError("need two exact build receipts differing only in feature selection")
    if first.get("target_triple") is None or first.get("compiler_host_triple") is None:
        raise ValueError("feature comparison needs the recorded compiler host and target")
    if before_binary.samefile(after_binary):
        raise ValueError("give two distinct artifact files")
    sizes = []
    for data, artifact, digest in ((first, before_binary, first_sha),
                                   (second, after_binary, second_sha)):
        if data.get("binary_basename") != artifact.name:
            raise ValueError("artifact basename does not match a recorded basename")
        sizes.append(verify_binary(artifact, digest))
    return {"before_bytes": sizes[0], "after_bytes": sizes[1],
            "delta_bytes": sizes[1] - sizes[0], "feature_changes": differences,
            "standard_ci_delta": None, "scope": "local_pre_sign_build_artifact_size_only"}


def validate_evidence(payload, commit, binary):
    if (not isinstance(payload, dict) or payload.get("schema") != 1
            or payload.get("mode") != "packaged_cli_synthetic"
            or payload.get("commit") != commit or payload.get("binary_sha256") != binary):
        raise ValueError("synthetic evidence is for a different commit or binary")
    if not isinstance(payload.get("build_context"), dict) or payload["build_context"].get("build_id") != commit:
        raise ValueError("synthetic evidence reports a different compiled build")
    runs = payload.get("runs")
    expected = ("motion-replay", "conversation-replay", "irodori-probe-replay")
    if not isinstance(runs, dict) or set(runs) != set(expected):
        raise ValueError("synthetic evidence is missing required packaged harnesses")
    for name in expected:
        run = runs[name]
        if not isinstance(run, dict) or run.get("passed") is not True:
            raise ValueError("synthetic evidence contains a failed run")
    for name, keys in {
        "conversation-replay": ("plays_audio", "uses_real_provider", "measures_wall_clock_latency"),
        "irodori-probe-replay": ("creates_processes", "uses_network"),
    }.items():
        if any(runs[name].get(key) is not False for key in keys):
            raise ValueError("evidence is not isolated synthetic validation")


def prepare(receipt, mock, evidence=None):
    data, binary = completed_build(receipt)
    if not isinstance(mock, dict) or mock.get("schema") != 1:
        raise ValueError("unknown synthetic validation receipt schema")
    if mock.get("commit") != data["commit"] or mock.get("binary_sha256") != binary:
        raise ValueError("synthetic validation is for a different commit or binary")
    if mock.get("kind") != "mock" or mock.get("status") != "pass":
        raise ValueError("no passed same-binary synthetic validation receipt")
    recorded_hash = validated(SHA256, mock.get("evidence_sha256"), "synthetic evidence hash")
    if mock.get("test_id") == "packaged-cli-replays-v1" and evidence is None:
        raise ValueError("packaged CLI receipt requires its raw evidence")
    if evidence is not None:
        if evidence.is_symlink() or not evidence.is_file():
            raise ValueError("expected a regular local synthetic evidence file")
        with evidence.open("rb") as stream:
            raw = stream.read(65_537)
        if len(raw) > 65_536 or hashlib.sha256(raw).hexdigest() != recorded_hash:
            raise ValueError("synthetic evidence hash does not match the receipt")
        validate_evidence(json.loads(raw), data["commit"], binary)
    return {
        "schema": 1, "inputs": data, "pre_sign_binary_sha256": binary,
        "synthetic_evidence": {
            "check": validated(LABEL, mock.get("test_id"), "synthetic test identifier"),
            "receipt_sha256": recorded_hash,
            "status": "checked_packaged_cli_mock_pass" if evidence is not None else "recorded_mock_pass",
        },
    }


def cache_key(receipt):
    data = inputs(receipt)
    if "compiler_host_triple" not in data or "target_triple" not in data:
        raise ValueError("cache reuse needs explicit host and target evidence")
    # This key partitions known recorded build conditions; it is not a
    # certificate that undocumented linker or environment inputs were equal.
    encoded = json.dumps(data, ensure_ascii=True, sort_keys=True, separators=(",", ":")).encode()
    return {"schema": 1, "scope": "metadata_only",
            "cache_key": "vomora-offline-v1-" + hashlib.sha256(encoded).hexdigest()}


def public_summary(receipt):
    """Coarse shareable summary; never export the raw environment or paths."""
    data = inputs(receipt)
    os_kind = {"Darwin": "macos", "Linux": "linux", "Windows": "windows"}.get(data["os"], "other")
    cpu_kind = {"arm64": "arm64", "aarch64": "arm64", "x86_64": "x86_64",
                "AMD64": "x86_64"}.get(data["cpu"], "other")
    sdk = data.get("native_sdk")
    return {"schema": 1, "scope": "redacted_build_inputs_only",
            "source_commit": data["commit"], "os_class": os_kind, "cpu_class": cpu_kind,
            "sdk_observed": sdk is not None, "profile": data["profile"],
            "known_feature_flags": data["features"], "publication_approved": False}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest="mode", required=True)
    comparison = sub.add_parser("compare")
    comparison.add_argument("before", type=Path)
    comparison.add_argument("after", type=Path)
    binary = sub.add_parser("compare-binaries")
    binary.add_argument("before", type=Path)
    binary.add_argument("before_binary", type=Path)
    binary.add_argument("after", type=Path)
    binary.add_argument("after_binary", type=Path)
    feature_size = sub.add_parser("compare-feature-size")
    for name in ("before", "before_binary", "after", "after_binary"):
        feature_size.add_argument(name, type=Path)
    caching = sub.add_parser("cache-key")
    caching.add_argument("build_receipt", type=Path)
    share = sub.add_parser("public-summary")
    share.add_argument("build_receipt", type=Path)
    prerelease = sub.add_parser("prepare")
    prerelease.add_argument("build_receipt", type=Path)
    prerelease.add_argument("mock_receipt", type=Path)
    prerelease.add_argument("--evidence", type=Path)
    args = parser.parse_args()
    try:
        if args.mode == "compare":
            before, after = inputs(json_from(args.before)), inputs(json_from(args.after))
            output = input_changes(before, after)
        elif args.mode == "compare-binaries":
            output = compare_binaries(json_from(args.before), args.before_binary,
                                      json_from(args.after), args.after_binary)
        elif args.mode == "compare-feature-size":
            output = compare_feature_size(json_from(args.before), args.before_binary,
                                          json_from(args.after), args.after_binary)
        elif args.mode == "cache-key":
            output = cache_key(json_from(args.build_receipt))
        elif args.mode == "public-summary":
            output = public_summary(json_from(args.build_receipt))
        else:
            output = prepare(json_from(args.build_receipt), json_from(args.mock_receipt), args.evidence)
    except (OSError, ValueError, TypeError) as error:
        reason = str(error) if type(error) is ValueError else type(error).__name__
        print(f"HOLD: {reason}", file=sys.stderr)
        return 1
    print(json.dumps(output, indent=2))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
