#!/usr/bin/env python3
"""Compare selected local distribution evidence; never inspect or publish a package."""
import argparse
from datetime import date
import json
from pathlib import Path
import re
import sys

MAX_BYTES = 512 * 1024
MAX_ROWS = 2048
IDENTIFIER = re.compile(r"[A-Za-z0-9][A-Za-z0-9_.+-]{0,95}")
SHA256 = re.compile(r"[a-f0-9]{64}")


def unique_object(pairs):
    obj = {}
    for key, value in pairs:
        if key in obj:
            raise ValueError("duplicate JSON key")
        obj[key] = value
    return obj


def exact_keys(obj, *fields):
    if not isinstance(obj, dict) or set(obj) != set(fields):
        raise ValueError("incorrect fields")


def sequence(value):
    if not isinstance(value, list) or len(value) > MAX_ROWS:
        raise ValueError("invalid list or list over limit")
    return value


def token(value, pattern=IDENTIFIER):
    if not isinstance(value, str) or not pattern.fullmatch(value):
        raise ValueError("invalid token")
    return value


def license_expression(value):
    # Entire expressions are matched exactly, not interpreted or authorized here.
    if not isinstance(value, str) or not value or len(value) > 200 or not value.isascii():
        raise ValueError("invalid expression")
    if not re.fullmatch(r"[A-Za-z0-9 .()+-]+", value) or value != value.strip():
        raise ValueError("invalid expression")
    return value


def dependencies(value):
    result = {}
    for row in sequence(value):
        exact_keys(row, "package", "version", "license")
        key = token(row["package"]), token(row["version"])
        if key in result:
            raise ValueError("ambiguous dependency identity")
        result[key] = license_expression(row["license"])
    return result


def assets(value):
    result = {}
    for row in sequence(value):
        exact_keys(row, "asset", "sha256")
        name = token(row["asset"])
        if name in result:
            raise ValueError("ambiguous asset identity")
        result[name] = token(row["sha256"], SHA256)
    return result


def review_identity_ok(row):
    try:
        token(row.get("reviewer"))
        checked_on = row.get("checked_on")
        if not isinstance(checked_on, str) or not re.fullmatch(r"[0-9]{4}-[0-9]{2}-[0-9]{2}", checked_on):
            return False
        return date.fromisoformat(checked_on).isoformat() == checked_on
    except ValueError:
        return False


def reviews(value, kind):
    result = {}
    for row in sequence(value):
        if not isinstance(row, dict):
            raise ValueError("invalid receipt")
        extra = {"font": (), "vrm": ("permission",), "framework": ("version",)}
        exact_keys({k: v for k, v in row.items() if k not in {"reviewer", "checked_on"}},
                   "asset", "sha256", "notice", *extra[kind])
        if kind == "vrm" and row["permission"] not in ("confirmed", "unknown", "denied"):
            raise ValueError("invalid VRM permission")
        if kind == "framework":
            token(row["version"])
        name = token(row["asset"])
        if name in result:
            raise ValueError("ambiguous receipt")
        token(row["sha256"], SHA256)
        if row["notice"] is not None:
            token(row["notice"])
        result[name] = row
    return result


def frameworks(value):
    result = {}
    for row in sequence(value):
        exact_keys(row, "asset", "version", "sha256")
        name = token(row["asset"])
        if name in result:
            raise ValueError("ambiguous framework identity")
        result[name] = token(row["sha256"], SHA256), token(row["version"])
    return result


def assess(record):
    fields = ("schema", "allowed_expressions", "baseline_direct", "candidate_direct",
              "font_assets", "font_receipts", "vrm_assets", "vrm_redistribution_receipts")
    framework_fields = ("framework_assets", "framework_receipts")
    if isinstance(record, dict) and any(field in record for field in framework_fields):
        exact_keys(record, *fields, *framework_fields)
    else:
        exact_keys(record, *fields)
    if type(record["schema"]) is not int or record["schema"] != 1:
        raise ValueError("unrecognized schema")
    allowed = {license_expression(v) for v in sequence(record["allowed_expressions"])}
    baseline = dependencies(record["baseline_direct"])
    candidate = dependencies(record["candidate_direct"])
    differences = []
    for key in sorted(set(baseline) | set(candidate)):
        old, new = baseline.get(key), candidate.get(key)
        if old == new:
            continue
        state = "REMOVED" if new is None else "LISTED_FOR_REVIEW" if new in allowed else "HOLD"
        differences.append({"package": key[0], "version": key[1], "state": state})

    def assess_assets(kind, candidates, declared):
        found = []
        for name, identity in sorted(candidates.items()):
            sha, version = identity if kind == "framework" else (identity, None)
            receipt = declared.get(name)
            reason = None
            if not receipt or receipt["sha256"] != sha:
                reason = "missing_or_mismatched_receipt"
            elif kind == "framework" and receipt["version"] != version:
                reason = "framework_version_mismatch"
            elif kind == "vrm" and receipt["permission"] != "confirmed":
                reason = "permission_unverified_or_denied"
            elif receipt["notice"] is None:
                reason = "missing_notice"
            elif not review_identity_ok(receipt):
                reason = "missing_or_invalid_review_identity"
            found.append({"asset": name, "state": ("EXCLUDED" if kind == "vrm" else "HOLD")
                          if reason else "RECEIPT_MATCH_ONLY", "reason": reason})
        return found

    fonts = assess_assets("font", assets(record["font_assets"]), reviews(record["font_receipts"], "font"))
    vrms = assess_assets("vrm", assets(record["vrm_assets"]),
                        reviews(record["vrm_redistribution_receipts"], "vrm"))
    fw = assess_assets("framework", frameworks(record.get("framework_assets", [])),
                       reviews(record.get("framework_receipts", []), "framework"))
    hold = any(row["state"] in ("HOLD", "EXCLUDED") for row in differences + fonts + vrms + fw)
    return {"schema": 1, "scope": "declared_inputs_only", "publication_approved": False,
            "state": "HOLD" if hold else "REVIEW_REQUIRED",
            "direct_dependency_changes": differences, "font_notices": fonts,
            "vrm_redistribution": vrms, "framework_notices": fw}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("manifest", type=Path, help="explicitly selected local JSON evidence")
    args = parser.parse_args()
    try:
        if not args.manifest.is_file():
            raise ValueError("expected a regular evidence file")
        with args.manifest.open("rb") as stream:
            raw = stream.read(MAX_BYTES + 1)
        if len(raw) > MAX_BYTES:
            raise ValueError("manifest too large")
        report = assess(json.loads(raw, object_pairs_hook=unique_object))
    except (OSError, ValueError, RecursionError):
        print('{"schema":1,"state":"INVALID","publication_approved":false}')
        return 2
    print(json.dumps(report, indent=2))
    return int(report["state"] == "HOLD")


if __name__ == "__main__":
    sys.exit(main())
