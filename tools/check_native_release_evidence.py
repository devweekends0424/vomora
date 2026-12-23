#!/usr/bin/env python3
"""Fail-closed local readiness check; does not test the app or authorize a release."""
import argparse
import hashlib
import hmac
import json
from pathlib import Path
import re
import stat
import sys

CHECKS = frozenset({
    "fresh_launch", "mic_round_1", "mic_round_2", "obs_video", "obs_audio",
    "emergency_stop_to_silence", "no_stale_replay",
})
COMMIT = re.compile(r"(?:[0-9a-f]{40}|[0-9a-f]{64})")
DIGEST = re.compile(r"[0-9a-f]{64}")
LABEL = re.compile(r"[A-Za-z0-9][A-Za-z0-9_.-]{0,63}")
EVIDENCE_MAX = 16 * 1024 * 1024
PROFILES = ('default', 'all_features')


CONFIG_KEYS = ("os_build", "audio_route", "output_id", "scene_id", "configuration_revision")
OBSERVATION = {
    "fresh_launch": "visual_display",
    "mic_round_1": "microphone_roundtrip",
    "mic_round_2": "microphone_roundtrip",
    "obs_video": "obs_video_received",
    "obs_audio": "obs_audio_received",
    "emergency_stop_to_silence": "acoustic_silence",
    "no_stale_replay": "acoustic_no_replay",
}


class EvidenceHold(ValueError):
    def __init__(self, code, message, check_id=None):
        super().__init__(message)
        self.code = code
        self.check_id = check_id


def read_unique_object(pairs):
    data = {}
    for name, value in pairs:
        if name in data:
            raise ValueError("duplicate JSON field")
        data[name] = value
    return data


def good(pattern, value):
    return isinstance(value, str) and pattern.fullmatch(value) is not None


def evidence_hash(root, name):
    if not good(LABEL, name):
        raise ValueError("invalid local evidence identifier")
    path = root / name
    try:
        file_info = path.lstat()
    except FileNotFoundError:
        raise EvidenceHold("missing_evidence", "local evidence file is missing") from None
    if not stat.S_ISREG(file_info.st_mode) or not 0 < file_info.st_size <= EVIDENCE_MAX:
        raise ValueError("expected nonempty local regular evidence file (no links)")
    with path.open("rb") as stream:
        data = stream.read(EVIDENCE_MAX + 1)
    if len(data) != file_info.st_size:
        raise ValueError("evidence changed or exceeds the size limit")
    return hashlib.sha256(data).hexdigest()


def check(manifest, evidence, expected_commit, expected_candidate, expected_profile=None, expected_configuration=None):
    if not good(COMMIT, expected_commit) or not good(DIGEST, expected_candidate):
        raise EvidenceHold("invalid_selection", "expected commit and candidate SHA-256 must be full lowercase digests")
    with manifest.open("rb") as stream:
        raw = stream.read(65_537)
    if len(raw) > 65_536:
        raise EvidenceHold("invalid_evidence", "evidence manifest too large")
    data = json.loads(raw, object_pairs_hook=read_unique_object)
    if not isinstance(data, dict) or type(data.get("schema")) is not int or data["schema"] not in (1, 2, 3):
        raise EvidenceHold("invalid_evidence", "unknown evidence schema")
    if data["schema"] >= 2 and (expected_profile not in PROFILES or data.get("profile") != expected_profile):
        raise EvidenceHold("wrong_profile", "evidence profile is not the independently selected build configuration")
    if data["schema"] == 1 and expected_profile is not None:
        raise EvidenceHold("wrong_profile", "legacy evidence does not identify a build profile")
    if data.get("commit") != expected_commit or data.get("candidate_sha256") != expected_candidate:
        raise EvidenceHold("wrong_candidate", "manifest is not for the independently selected candidate")
    for key in ("os_build", "audio_route", "output_id", "scene_id"):
        if not good(LABEL, data.get(key)):
            raise EvidenceHold("invalid_evidence", "missing or invalid local configuration label")
    if data["schema"] == 3:
        if (not isinstance(expected_configuration, dict)
                or set(expected_configuration) != set(CONFIG_KEYS)
                or any(not good(LABEL, expected_configuration[key]) for key in CONFIG_KEYS)):
            raise EvidenceHold("missing_configuration", "schema 3 requires an independent current configuration")
        if any(data.get(key) != expected_configuration[key] for key in CONFIG_KEYS):
            raise EvidenceHold("stale_configuration", "evidence is stale for the selected configuration")
    elif expected_configuration is not None:
        raise EvidenceHold("wrong_scope", "legacy evidence lacks independent configuration scope")
    rows = data.get("checks")
    if not isinstance(rows, dict) or rows.keys() != CHECKS:
        raise EvidenceHold("missing_check", "one or more required native checks are absent or unknown")
    hashes = set()
    identity = []
    for check_id in sorted(CHECKS):
        row = rows[check_id]
        if not isinstance(row, dict):
            raise EvidenceHold("missing_check", f"{check_id}: required native checks are absent", check_id)
        if row.get("candidate_sha256") != expected_candidate:
            raise EvidenceHold("wrong_candidate", f"{check_id}: not a passed native check for this candidate", check_id)
        if data["schema"] >= 2 and row.get("profile") != expected_profile:
            raise EvidenceHold("wrong_profile", f"{check_id}: not a passed native check for this candidate", check_id)
        if row.get("status") != "pass":
            raise EvidenceHold("not_passed", f"{check_id}: not a passed native check for this candidate", check_id)
        if row.get("method") != "native":
            raise EvidenceHold("wrong_scope", f"{check_id}: not a passed native check for this candidate", check_id)
        if data["schema"] == 3:
            if row.get("configuration_revision") != expected_configuration["configuration_revision"]:
                raise EvidenceHold("stale_configuration", f"{check_id}: evidence is stale for the selected configuration", check_id)
            if row.get("observation") != OBSERVATION[check_id]:
                raise EvidenceHold("wrong_scope", f"{check_id}: native observation scope does not cover this check", check_id)
        claim = row.get("evidence_sha256")
        if not good(DIGEST, claim) or claim in hashes:
            raise EvidenceHold("missing_or_reused_digest", f"{check_id}: missing or reused evidence digest", check_id)
        try:
            observed = evidence_hash(evidence, row.get("evidence_file"))
        except EvidenceHold as error:
            raise EvidenceHold(error.code, f"{check_id}: {error}", check_id) from None
        if not hmac.compare_digest(claim, observed):
            raise EvidenceHold("evidence_hash_mismatch", f"{check_id}: local evidence hash mismatch", check_id)
        hashes.add(claim)
        identity.append({"check_id": check_id, "evidence_sha256": claim})
    return {
        "evidence_state": "native_references_matched",
        "observation_independently_verified": False,
        "build_profile": expected_profile,
        "candidate_identity": {"commit": expected_commit, "candidate_sha256": expected_candidate,
                               "matched_rows": identity},
        "configuration_scope": "matched_current_selection" if data["schema"] == 3 else "unverified",
        "publication_approved": False,
        "publication_state": "SEPARATE_EXPLICIT_APPROVAL_REQUIRED",
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("manifest", type=Path)
    parser.add_argument("--evidence-dir", type=Path, required=True)
    parser.add_argument("--commit", required=True)
    parser.add_argument("--candidate-sha256", required=True)
    parser.add_argument("--profile", choices=PROFILES, help="required for v2/v3 receipts")
    parser.add_argument("--expected-configuration", type=Path, help="independent current scope JSON (schema 3)")
    parser.add_argument("--json", action="store_true", help="show structured local check result, not an approval")
    args = parser.parse_args()
    try:
        scope = None
        if args.expected_configuration is not None:
            with args.expected_configuration.open("rb") as stream:
                raw = stream.read(4097)
            if len(raw) > 4096:
                raise ValueError("configuration scope exceeds size limit")
            scope = json.loads(raw, object_pairs_hook=read_unique_object)
        report = check(args.manifest, args.evidence_dir, args.commit, args.candidate_sha256,
                       args.profile, scope)
    except (OSError, ValueError, RecursionError) as error:
        if args.json:
            code = error.code if isinstance(error, EvidenceHold) else (
                "missing_evidence" if isinstance(error, FileNotFoundError) else "invalid_evidence"
            )
            print(json.dumps({"evidence_state": "hold", "reason_code": code,
                              "check_id": error.check_id if isinstance(error, EvidenceHold) else None,
                              "publication_approved": False}))
        else:
            reason = str(error) if isinstance(error, EvidenceHold) or type(error) is ValueError else type(error).__name__
            print(f"HOLD: {reason}", file=sys.stderr)
        return 1
    if args.json:
        print(json.dumps(report))
    else:
        print("Required same-candidate evidence references validated.")
        print("This does not verify the observations themselves or authorize publication.")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
