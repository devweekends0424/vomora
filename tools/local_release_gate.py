#!/usr/bin/env python3
"""Fail-closed privacy, Python regression and same-commit app identity checks."""
import argparse
import hashlib
import json
import os
import plistlib
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile

import archive_privacy
import package_input_manifest
import privacy_export
import verify_app_provenance
import verify_source_release

MODULES = (
    privacy_export, archive_privacy, verify_source_release, verify_app_provenance,
    package_input_manifest,
)
TESTS = (
    "test_archive_privacy", "test_privacy_export", "test_make_source_candidate",
    "test_source_candidate_interrupt", "test_source_candidate_replay",
    "test_verify_source_release", "test_verify_app_provenance",
    "test_package_input_manifest",
)
TEST_DEPENDENCIES = (
    "make_source_candidate", "build_receipt", "release_build_scratch",
)
RUNNER = """
import io, json, sys, unittest
sys.path.insert(0, sys.argv[1])
suite = unittest.defaultTestLoader.loadTestsFromNames(sys.argv[2:])
result = unittest.TextTestRunner(stream=io.StringIO()).run(suite)
print(json.dumps({"passed": result.wasSuccessful() and not result.skipped,
                  "tests_run": result.testsRun}))
"""


def safe_env(home=None):
    # No inherited Git selectors, tokens, provider settings or user Python modules.
    env = {"PATH": "/usr/bin:/bin:/usr/local/bin:/opt/homebrew/bin",
           "GIT_NO_LAZY_FETCH": "1", "GIT_NO_REPLACE_OBJECTS": "1",
           "GIT_ALLOW_PROTOCOL": "", "GIT_TERMINAL_PROMPT": "0",
           "GIT_OPTIONAL_LOCKS": "0", "GIT_CONFIG_NOSYSTEM": "1",
           "GIT_CONFIG_GLOBAL": os.devnull, "LC_ALL": "C"}
    if home is not None:
        env.update(HOME=str(home), TMPDIR=str(home), TMP=str(home), TEMP=str(home),
                   PYTHONPYCACHEPREFIX=str(home / "empty-pycache"))
    return env


def git(repo, *args):
    executable = shutil.which("git", path=safe_env()["PATH"])
    if not executable:
        raise ValueError("Git required")
    return subprocess.run(
        [executable, "-c", "core.fsmonitor=false", "-c", "core.untrackedCache=false",
         "-C", str(repo), *args], env=safe_env(), check=True, timeout=20,
        stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
    ).stdout


def clean_at(repo, commit):
    return (
        Path(os.fsdecode(git(repo, "rev-parse", "--show-toplevel")).strip()).resolve() == repo
        and git(repo, "rev-parse", "HEAD").strip() == commit.encode("ascii")
        and not git(repo, "status", "--porcelain=v1", "-z", "--untracked-files=all")
        and all(row.startswith(b"H ") for row in git(repo, "ls-files", "-v", "-z").split(b"\0") if row)
    )


def tool_blob(repo, commit, name):
    spec = commit + ":tools/" + name
    size = int(git(repo, "cat-file", "-s", spec))
    if not 0 < size <= 1024 * 1024:
        raise ValueError("unexpected tool size")
    raw = git(repo, "cat-file", "blob", spec)
    if len(raw) != size:
        raise ValueError("tool blob changed")
    return raw


def same_tools(repo, commit):
    paths = [Path(__file__)] + [Path(module.__file__) for module in MODULES]
    return all(path.read_bytes() == tool_blob(repo, commit, path.name) for path in paths)


def test_committed_tools(repo, commit, scratch):
    parent = privacy_export.verify_local_staging(scratch)
    if parent.is_relative_to(repo):
        raise ValueError("scratch must be outside Git")
    names = [module.__name__ for module in MODULES] + list(TEST_DEPENDENCIES + TESTS)
    with tempfile.TemporaryDirectory(prefix="release-gate-", dir=parent) as folder:
        root = Path(folder)
        for name in names:
            (root / (name + ".py")).write_bytes(tool_blob(repo, commit, name + ".py"))
        proc = subprocess.run(
            [sys.executable, "-I", "-B", "-c", RUNNER, folder, *TESTS],
            cwd=root, env=safe_env(root), check=True, timeout=180,
            stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
        )
        data = json.loads(proc.stdout)
        if (not isinstance(data, dict) or type(data.get("tests_run")) is not int
                or data["tests_run"] < len(TESTS)):
            raise ValueError("missing test observations")
        return data.get("passed") is True, data["tests_run"]


def initial_report(mode, commit=None):
    return {"schema": 1, "mode": mode, "source_commit": commit,
            "state": "HOLD", "reason_codes": [], "privacy": "NOT_RUN",
            "privacy_hold_count": None, "python_regressions": "NOT_RUN",
            "python_tests_run": None, "same_build_identity": "NOT_RUN",
            "code_signature": "NOT_EVALUATED", "native_acceptance": "NOT_EVALUATED",
            "publication_approved": False}


def check(args):
    report = initial_report(args.mode)
    reasons = report["reason_codes"]
    if not privacy_export.OBJECT_ID.fullmatch(args.commit):
        reasons.append("invalid_commit")
        return report
    report["source_commit"] = args.commit
    repo = args.repository.resolve(strict=True)
    if not clean_at(repo, args.commit):
        reasons.append("worktree_not_clean_at_selected_commit")
        return report
    if not same_tools(repo, args.commit):
        reasons.append("gate_tool_revision_mismatch")
        return report

    try:
        markers = privacy_export.private_markers(args.private_markers, repo)
        _, scan = privacy_export.scan(repo, args.commit, markers)
        report["privacy_hold_count"] = scan["hold_count"]
        if scan["state"] == "SOURCE_CANDIDATE_ELIGIBLE" and scan["hold_count"] == 0:
            report["privacy"] = "PASS"
        else:
            report["privacy"] = "HOLD"
            reasons.append("privacy_findings")
    except (ValueError, OSError, privacy_export.GitReadError, RecursionError):
        report["privacy"] = "HOLD"
        reasons.append("privacy_scan_unavailable")

    try:
        passed, count = test_committed_tools(repo, args.commit, args.scratch)
        report["python_tests_run"] = count
        report["python_regressions"] = "PASS" if passed else "HOLD"
        if not passed:
            reasons.append("python_regression_failed")
    except (ValueError, OSError, subprocess.SubprocessError, RecursionError):
        report["python_regressions"] = "HOLD"
        reasons.append("python_regression_unavailable")

    build_args = (args.app, args.evidence_dir, args.expected_final_receipt_sha256,
                  args.expected_bundle_id)
    if args.mode == "preflight":
        if any(value is not None for value in build_args):
            reasons.append("identity_inputs_require_candidate_mode")
    elif not all(value is not None for value in build_args):
        report["same_build_identity"] = "HOLD"
        reasons.append("missing_independent_bundle_evidence")
    else:
        evidence = args.evidence_dir
        try:
            final = verify_app_provenance.object_from(verify_app_provenance.pinned(
                verify_app_provenance.read_regular(evidence / "FINAL.json"),
                args.expected_final_receipt_sha256, "final receipt",
            ))
            build = verify_app_provenance.object_from(verify_app_provenance.pinned(
                verify_app_provenance.read_regular(evidence / "BUILD.json"),
                final.get("build_receipt_sha256"), "build receipt",
            ))
            lock = git(repo, "cat-file", "blob", args.commit + ":Cargo.lock")
            if hashlib.sha256(lock).hexdigest() != build.get("cargo_lock_sha256"):
                raise ValueError("Cargo.lock differs from the source commit")
            result = verify_app_provenance.verify(
                args.app, args.commit, evidence / "FINAL.json",
                args.expected_final_receipt_sha256, evidence / "signed-bundle.sha256",
                evidence / "BUILD.json", evidence / "signed-build-info.json",
                expected_bundle_id=args.expected_bundle_id,
            )
            if (result["status"] != "matched" or result["source_commit"] != args.commit
                    or result["bundle_variant"] != "matched"):
                raise ValueError("bundle identity mismatch")
            report["same_build_identity"] = "PASS"
            report["signed_executable_sha256"] = result["signed_executable_sha256"]
        except (OSError, ValueError, TypeError, RuntimeError, KeyError, plistlib.InvalidFileException):
            report["same_build_identity"] = "HOLD"
            reasons.append("bundle_evidence_invalid_or_stale")

    if not clean_at(repo, args.commit) or not same_tools(repo, args.commit):
        reasons.append("worktree_changed_during_checks")
    if not reasons:
        report["state"] = ("PREFLIGHT_PASS" if args.mode == "preflight"
                           else "CANDIDATE_CHECKS_PASS")
    return report


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--mode", choices=("preflight", "candidate"), default="candidate")
    parser.add_argument("--repository", type=Path, required=True)
    parser.add_argument("--commit", required=True)
    parser.add_argument("--scratch", type=Path, required=True, help="existing owner-only scratch outside Git")
    parser.add_argument("--private-markers", type=Path)
    parser.add_argument("--app", type=Path)
    parser.add_argument("--evidence-dir", type=Path)
    parser.add_argument("--expected-final-receipt-sha256")
    parser.add_argument("--expected-bundle-id")
    args = parser.parse_args()
    try:
        report = check(args)
    except (OSError, ValueError, subprocess.SubprocessError, RecursionError):
        report = initial_report(args.mode)
        report["reason_codes"].append("gate_input_or_git_unavailable")
    print(json.dumps(report, sort_keys=True, ensure_ascii=True))
    return int(report["state"] == "HOLD")


if __name__ == "__main__":
    raise SystemExit(main())
