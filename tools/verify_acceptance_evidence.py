#!/usr/bin/env python3
"""Join local acceptance receipts only when their clean source/artifact and tier agree."""

import argparse
from enum import Enum
import json
from pathlib import Path
import re
import sys
from zlib import error as ZlibError

from verify_snapshot_build import QuietParser, bounded_output, read_snapshot

COMMIT = re.compile(r"[a-f0-9]{40}\Z")
SHA256 = re.compile(r"[a-f0-9]{64}\Z")
MAX_RECEIPT_BYTES = 256 * 1024
MAX_RECEIPTS = 32


class Tier(str, Enum):
    SOURCE_CHECK = "source_check"
    SYNTHETIC_AUDIO = "synthetic_audio"
    SYNTHETIC_AVI = "synthetic_avi"
    APP_WITHOUT_OUTPUT = "app_without_output"
    PHYSICAL_OUTPUT_OBSERVED = "physical_output_observed"


def candidate_identity(candidate):
    if not isinstance(candidate, dict):
        return None
    commit = candidate.get("commit")
    binary = candidate.get("executable_sha256")
    build_id = candidate.get("build_id")
    if (candidate.get("source_tree") != "clean" or type(commit) is not str
            or not COMMIT.fullmatch(commit) or build_id != commit or type(binary) is not str
            or not SHA256.fullmatch(binary)):
        return None
    return commit, binary


def evaluate(candidate, receipt):
    expected = candidate_identity(candidate)
    if expected is None:
        return "candidate_identity_unverified"
    if not isinstance(receipt, dict):
        return "receipt_malformed"
    actual = candidate_identity(receipt.get("candidate"))
    if actual is None:
        return "receipt_identity_unverified"
    if actual != expected:
        return "different_build_or_executable"
    try:
        tier = Tier(receipt.get("tier"))
    except (ValueError, TypeError):
        return "evidence_tier_unverified"
    if receipt.get("result") != "pass":
        return "test_not_passed"
    if tier == Tier.SOURCE_CHECK:
        return "source_only"
    if tier == Tier.SYNTHETIC_AUDIO:
        return "synthetic_audio_only"
    if tier == Tier.SYNTHETIC_AVI:
        return "synthetic_avi_frames_only"
    if tier == Tier.APP_WITHOUT_OUTPUT:
        return "app_no_output"
    if receipt.get("output_observed") is not True:
        return "physical_observation_unrecorded"
    if receipt.get("settings_unchanged") is not True:
        return "settings_restore_unverified"
    # The caller must independently establish that this is an authentic
    # physical receipt. Metadata consistency alone is not playback evidence.
    return "physical_receipt_consistent"


def sandbox_settings_check(original, scratch_directory, check):
    """Stage an explicitly supplied *disposable fixture* without writing original."""
    if original.parent == scratch_directory or original.is_symlink():
        raise ValueError("independent disposable fixture required")
    meta = original.stat()
    if not original.is_file() or meta.st_size > MAX_RECEIPT_BYTES:
        raise ValueError("invalid settings test fixture")
    with original.open("rb") as src:
        initial = src.read(MAX_RECEIPT_BYTES + 1)
    if len(initial) > MAX_RECEIPT_BYTES:
        raise ValueError("invalid settings test fixture")
    # Exclusive and caller-provisioned scratch. Never replace existing state.
    destination = scratch_directory / "acceptance-settings.json"
    with destination.open("xb") as out:
        out.write(initial)
    outcome = check(destination)
    # The comparison runs even on a rejected fixture result. Paths/values
    # remain local; only properties of the before/after state leave the helper.
    after = original.stat()
    with original.open("rb") as src:
        final = src.read(MAX_RECEIPT_BYTES + 1)
    with destination.open("rb") as src:
        copy = src.read(MAX_RECEIPT_BYTES + 1)
    return {
        "result": outcome,
        "original_bytes_unchanged": initial == final,
        "original_file_not_replaced": (meta.st_dev, meta.st_ino) == (after.st_dev, after.st_ino),
        "fixture_bytes_unchanged": initial == copy,
    }


def main():
    parser = QuietParser(description=__doc__)
    parser.add_argument("--candidate", required=True, type=Path,
                        help="trusted separately captured architecture/build receipt JSON")
    parser.add_argument("receipts", type=Path, nargs="+", help="explicit local evidence receipts")
    args = parser.parse_args()
    if len(args.receipts) > MAX_RECEIPTS:
        print('{"status":"invalid_request","exit_code":2,"result_version":1}')
        return 2

    def read(path):
        return read_snapshot(path, raw_limit=MAX_RECEIPT_BYTES,
                             compressed_limit=MAX_RECEIPT_BYTES, decoded_limit=MAX_RECEIPT_BYTES)

    try:
        candidate = read(args.candidate)
    except (ValueError, OSError, EOFError, RecursionError, ZlibError):
        candidate = None
    items = []
    for i, path in enumerate(args.receipts, 1):
        try:
            decision = evaluate(candidate, read(path))
        except (ValueError, OSError, EOFError, RecursionError, ZlibError):
            decision = "receipt_unreadable"
        items.append({"index": i, "decision": decision,
                      "status": "eligible_for_review" if decision == "physical_receipt_consistent" else "hold"})
    eligible = all(item["status"] == "eligible_for_review" for item in items)
    exit_code = 0 if eligible else 1
    answer, fits = bounded_output({
        "result_version": 1, "exit_code": exit_code, "items": items,
        "scope": "receipt_consistency_do_not_infer_physical_test_or_authenticity",
    })
    if answer is not None:
        print(answer)
    return exit_code if fits else 1


if __name__ == "__main__":
    sys.exit(main())
