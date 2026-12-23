#!/usr/bin/env python3
"""Check one or more diagnostic snapshots; never run the app or print input paths."""

import argparse
import gzip
import io
import json
import math
import os
from pathlib import Path
import re
import stat
import sys
from zlib import error as ZlibError

MAX_COMPRESSED = 8 * 1024 * 1024
MAX_RAW_JSON = 64 * 1024 * 1024
MAX_DECOMPRESSED = 64 * 1024 * 1024
MAX_RESULTS_BYTES = 16 * 1024
MAX_BATCH = 64
CURRENT_SCHEMA = 23
LEGACY_SCHEMAS = {21, 22}
SAFE_BUILD_ID = re.compile(r"[A-Za-z0-9_.-]{1,64}\Z")


class SnapshotError(ValueError):
    def __init__(self, status: str, message: str, mismatched_keys=()):
        self.status = status
        self.mismatched_keys = tuple(mismatched_keys)
        super().__init__(message)


def unique_object(pairs):
    value = {}
    for key, item in pairs:
        if key in value:
            raise SnapshotError("duplicate_key", "diagnostic snapshot has a duplicate JSON key")
        value[key] = item
    return value


def reject_constant(_value):
    raise SnapshotError("malformed_json", "diagnostic snapshot has a non-JSON number")


def read_snapshot(path: Path, *, raw_limit=MAX_RAW_JSON,
                  compressed_limit=MAX_COMPRESSED, decoded_limit=MAX_DECOMPRESSED):
    """Read at most the selected input cap +1 and bound inflated bytes separately."""
    compressed = path.suffix == ".gz"
    if not compressed and path.suffix != ".json":
        raise SnapshotError("unsupported_input", "use diagnostic JSON or JSON.GZ")
    cap = compressed_limit if compressed else min(raw_limit, decoded_limit)
    # lstat handles platforms without O_NOFOLLOW. fstat binds the size and type
    # to the same handle subsequently read, never an unrelated reopened path.
    before = path.lstat()
    if not stat.S_ISREG(before.st_mode):
        raise SnapshotError("unsupported_input", "snapshot must be a regular non-symlink file")
    fd = os.open(path, os.O_RDONLY | getattr(os, "O_NOFOLLOW", 0) | getattr(os, "O_NONBLOCK", 0))
    with os.fdopen(fd, "rb") as stream:
        metadata = os.fstat(stream.fileno())
        if not stat.S_ISREG(metadata.st_mode) or (metadata.st_dev, metadata.st_ino) != (before.st_dev, before.st_ino):
            raise SnapshotError("unsupported_input", "snapshot must be a stable regular non-symlink file")
        if metadata.st_size > cap:
            raise SnapshotError("input_too_large", "snapshot exceeds the input size limit")
        content = stream.read(cap + 1)
        if len(content) > cap:
            raise SnapshotError("input_too_large", "snapshot exceeds the input size limit")
    if compressed:
        with gzip.GzipFile(fileobj=io.BytesIO(content)) as stream:
            content = stream.read(decoded_limit + 1)
        if len(content) > decoded_limit:
            raise SnapshotError("decoded_too_large", "uncompressed snapshot exceeds the size limit")
    return json.loads(content, object_pairs_hook=unique_object, parse_constant=reject_constant)


def verify_snapshot(report, *, build_id, version, target_os, target_arch, snapshot_version,
                    captured_at_unix_ms=None, comparison_scenario=None):
    if not SAFE_BUILD_ID.fullmatch(build_id):
        raise SnapshotError("invalid_expectation", "a separately recorded non-empty safe build ID is required")
    if not isinstance(report, dict):
        raise SnapshotError("invalid_snapshot", "snapshot must be a JSON object")
    actual_schema = report.get("snapshot_version")
    if type(actual_schema) is not int:
        raise SnapshotError("invalid_schema", "diagnostic snapshot schema is missing or malformed")
    if actual_schema != CURRENT_SCHEMA and actual_schema not in LEGACY_SCHEMAS:
        raise SnapshotError("unsupported_schema", "diagnostic snapshot schema is not supported")
    if actual_schema != snapshot_version and not (snapshot_version == CURRENT_SCHEMA and actual_schema in LEGACY_SCHEMAS):
        raise SnapshotError("schema_mismatch", "diagnostic snapshot schema does not match")
    build = report.get("build_context")
    if not isinstance(build, dict):
        raise SnapshotError("invalid_snapshot", "diagnostic snapshot has no build context")
    expected_build = {
        "build_id": build_id, "application_version": version,
        "target_os": target_os, "target_arch": target_arch,
    }
    build_errors = tuple(key for key, expected in expected_build.items() if build.get(key) != expected)
    capture_errors = tuple(key for key, expected in (
        ("captured_at_unix_ms", captured_at_unix_ms), ("comparison_scenario", comparison_scenario),
    ) if expected is not None and (type(report.get(key)) is not type(expected) or report.get(key) != expected))
    mismatches = build_errors + capture_errors
    if mismatches:
        status = "build_mismatch" if build_errors else "capture_mismatch"
        raise SnapshotError(status, "diagnostic snapshot context mismatch: " + ", ".join(mismatches), mismatches)
    if type(report.get("generated_at_unix_ms")) is not int or report["generated_at_unix_ms"] <= 0:
        raise SnapshotError("invalid_snapshot", "diagnostic generation timestamp is missing or invalid")
    if not isinstance(report.get("current_runtime_observation"), dict):
        raise SnapshotError("invalid_snapshot", "diagnostic runtime observation is missing")
    return "current_metadata_match" if actual_schema == CURRENT_SCHEMA else "legacy_analysis_only"


MEASUREMENT_FIELDS = {
    "current_resource_observation": (
        "host_cpu_percent", "process_cpu_percent_since_previous_sample",
        "process_current_rss_bytes", "system_available_memory_bytes",
        "internal_available_bytes", "archive_available_bytes",
    ),
    "current_runtime_observation": (
        "fps", "frame_time_ms", "llm_latency_ms", "stt_latency_ms", "tts_latency_ms",
    ),
}


def measurement_status(report):
    def measured(value):
        return ((type(value) is int and value >= 0) or
                (type(value) is float and math.isfinite(value) and value >= 0))

    for section, keys in MEASUREMENT_FIELDS.items():
        values = report.get(section)
        if isinstance(values, dict) and any(measured(values.get(key)) for key in keys):
            return "measurements_present"
    dirs = report.get("directory_inventory")
    if isinstance(dirs, dict) and any(
        isinstance(dirs.get(key), dict) and measured(dirs[key].get("bytes"))
        for key in ("project", "cargo_target", "app_support", "runtime_logs")
    ):
        return "measurements_present"
    return "no_measurements_warning"


def evaluate(index, path, **expected):
    item = {"index": index, "accepted_current_metadata": False}
    try:
        report = read_snapshot(path)
        status = verify_snapshot(report, **expected)
    except SnapshotError as exc:
        return {**item, "status": exc.status, "reason": str(exc),
                **({"mismatched_keys": list(exc.mismatched_keys)} if exc.mismatched_keys else {})}
    except (json.JSONDecodeError, UnicodeDecodeError, ValueError, RecursionError):
        return {**item, "status": "malformed_json"}
    except (OSError, EOFError, ZlibError):
        return {**item, "status": "unreadable"}
    return {**item, "status": status, "snapshot_version": report["snapshot_version"],
            "measurement_status": measurement_status(report),
            "accepted_current_metadata": status == "current_metadata_match",
            "capture_context": ("declared_labels_match" if expected.get("captured_at_unix_ms") is not None
                                and expected.get("comparison_scenario") is not None else "not_pinned"),
            "live_observation_verified": False}


def bounded_output(report, *, max_bytes=MAX_RESULTS_BYTES):
    text = json.dumps(report, ensure_ascii=True, sort_keys=True, separators=(",", ":"))
    if len(text) + 1 <= max_bytes:
        return text, True
    fallback = '{"exit_code":1,"result_version":1,"status":"output_too_large"}'
    return (fallback if len(fallback) + 1 <= max_bytes else None), False


class QuietParser(argparse.ArgumentParser):
    def error(self, _message):
        print('{"exit_code":2,"result_version":1,"status":"invalid_request"}')
        self.exit(2)


def main():
    parser = QuietParser(description=__doc__)
    parser.add_argument("snapshots", nargs="+", type=Path, help="one or more explicitly listed local JSON[.GZ] files")
    parser.add_argument("--build-id", required=True)
    parser.add_argument("--version", required=True)
    parser.add_argument("--target-os", required=True)
    parser.add_argument("--target-arch", required=True)
    parser.add_argument("--snapshot-version", type=int, default=CURRENT_SCHEMA,
                        help=f"current accepted schema is {CURRENT_SCHEMA}; legacy is analysis-only")
    parser.add_argument("--captured-at-unix-ms", type=int,
                        help="independent exact capture time, not the export time or filename")
    parser.add_argument("--comparison-scenario", choices=("idle", "recording", "vmc_sending",
                                                          "recording_and_vmc_sending"))
    args = parser.parse_args()
    if (args.captured_at_unix_ms is None) != (args.comparison_scenario is None) or (
            args.captured_at_unix_ms is not None and args.captured_at_unix_ms <= 0):
        parser.error("capture time and scenario must be independently specified together")
    if len(args.snapshots) > MAX_BATCH or not SAFE_BUILD_ID.fullmatch(args.build_id):
        print('{"exit_code":2,"result_version":1,"status":"invalid_request"}')
        return 2
    expected = {key: getattr(args, key) for key in ("build_id", "version", "target_os", "target_arch", "snapshot_version",
                "captured_at_unix_ms", "comparison_scenario")}
    items = [evaluate(i, path, **expected) for i, path in enumerate(args.snapshots, start=1)]
    accepted = all(item["accepted_current_metadata"] for item in items)
    report = {"result_version": 1, "exit_code": 0 if accepted else 1,
              "status": "all_current_metadata_match" if accepted else "not_all_current_metadata_match",
              "scope": "report_metadata_only_not_app_launch_signing_or_live_evidence",
              "items": items}
    result, fits = bounded_output(report)
    if result is not None:
        print(result)
    return 0 if accepted and fits else 1


if __name__ == "__main__":
    sys.exit(main())
