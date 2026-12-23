#!/usr/bin/env python3
"""Create, measure, or explicitly remove one tool-owned Cargo scratch target."""
import argparse
from contextlib import contextmanager, nullcontext
import json
import os
from pathlib import Path
import re
import shutil
import stat
import sys
import tempfile
import time

PATTERN = re.compile(r"vomora-release-[a-z0-9_]{8}")
MARKER = ".vomora-release-target"
ACTIVE = ".vomora-release-in-use"
RETIRED = ".vomora-release-retired"
CLEANUP_JOURNAL = ".vomora-cleanup-unfinished"
TARGET_ID = re.compile(r"[0-9]+:[0-9]+")
PROTECTED_SUFFIXES = (
    ".app", ".vrm", ".vrma", ".safetensors", ".gguf", ".onnx", ".pth", ".pt",
    ".dmg", ".pkg", ".zip", ".tar", ".gz", ".tgz", ".xz", ".bz2", ".7z", ".zst",
    ".wav", ".mp4", ".webm", ".avi",
)
CATEGORIES = ("incremental", "dependencies", "build_scripts", "fingerprints", "other")


@contextmanager
def scratch_claim(target):
    claim = target.parent / ACTIVE
    try:
        claim.mkdir(mode=0o700)
    except FileExistsError:
        raise ValueError("scratch is busy or its marker needs manual review") from None
    try:
        yield
    finally:
        claim.rmdir()


def free_bytes(path):
    return shutil.disk_usage(path).free


def require_capacity(path, minimum, measure=free_bytes):
    free = measure(path)
    if type(free) is not int or free < minimum:
        raise ValueError("insufficient or unknown scratch free bytes")
    return free


def create():
    scratch = Path(tempfile.mkdtemp(prefix="vomora-release-")).resolve()
    target = scratch / "target"
    target.mkdir(mode=0o700)
    st = target.stat()
    (scratch / MARKER).write_text(f"{st.st_dev}:{st.st_ino}\n", encoding="ascii")
    return target


def target_identity(st):
    return f"{st.st_dev}:{st.st_ino}"


def inspect_identity(path, expected=None):
    target = path.absolute()
    parent = target.parent
    temp = Path(tempfile.gettempdir()).resolve()
    if (target.name != "target" or not PATTERN.fullmatch(parent.name)
            or parent.parent.resolve() != temp or parent.is_symlink()):
        raise ValueError("not a tool-managed temporary target")
    parent_stat = parent.stat()
    if parent_stat.st_uid != os.getuid() or stat.S_IMODE(parent_stat.st_mode) != 0o700:
        raise ValueError("scratch directory is not private to this user")
    marker = parent / MARKER
    if marker.is_symlink() or not marker.is_file() or marker.stat().st_size > 64:
        raise ValueError("scratch identity marker missing")
    st = target.lstat()
    if not stat.S_ISDIR(st.st_mode) or marker.read_text(encoding="ascii") != target_identity(st) + "\n":
        raise ValueError("scratch target identity changed")
    if expected is not None and (not TARGET_ID.fullmatch(expected) or target_identity(st) != expected):
        raise ValueError("selected scratch differs from the independently pinned target identity")
    return target, st


def is_protected(name):
    lower = name.casefold()
    return lower in {".git", "cargo.toml"} or lower.endswith(PROTECTED_SUFFIXES)


def category(relative):
    folders = relative.parts[:-1]
    for directory, label in {
        "incremental": "incremental", "deps": "dependencies",
        "build": "build_scripts", ".fingerprint": "fingerprints",
    }.items():
        if directory in folders:
            return label
    return "other"


def inspect(path, expected=None):
    target, st = inspect_identity(path, expected)
    files = 0
    bytes_by_category = dict.fromkeys(CATEGORIES, 0)
    for subdir, dirs, names in os.walk(target, followlinks=False, onerror=lambda e: fail(e)):
        for name in [*dirs, *names]:
            if is_protected(name):
                raise ValueError("source, app, or asset found inside scratch; preserve it separately")
            child_path = Path(subdir) / name
            child = child_path.lstat()
            if child.st_dev != st.st_dev:
                raise ValueError("target contains a separate mounted device")
            if stat.S_ISREG(child.st_mode):
                files += 1
                bytes_by_category[category(child_path.relative_to(target))] += child.st_size
    return target, st, files, bytes_by_category


def capacity_report(logical, before=None, after=None):
    same_device = before is not None and after is not None and before[0] == after[0]
    return {"logical_bytes": logical,
            "free_bytes_delta_observed": after[1] - before[1] if same_device else None,
            "reclaimed_bytes_attributable": None}


def cleanup_ready(expected, outputs_preserved):
    if not expected:
        raise ValueError("cleanup apply needs an independently recorded target identity")
    if not outputs_preserved:
        raise ValueError("preserve and verify outputs before marking cleanup ready")


def remove_selected(target, st, remove=shutil.rmtree):
    """Leave an exclusive per-target journal on a failed/aborted removal."""
    journal = target.parent / CLEANUP_JOURNAL
    try:
        with journal.open("x", encoding="ascii") as stream:
            stream.write(target_identity(st) + "\n")
            stream.flush()
            os.fsync(stream.fileno())
    except FileExistsError:
        raise ValueError("previous cleanup incomplete; review the same target manually") from None
    try:
        remove(target)
    except KeyboardInterrupt:
        raise ValueError("cleanup interrupted; no automatic retry or target discovery") from None
    (target.parent / MARKER).unlink()
    (target.parent / RETIRED).unlink(missing_ok=True)
    journal.unlink()


def sample_free(path):
    try:
        a = path.stat().st_dev
        free = free_bytes(path)
        b = path.stat().st_dev
        return (a, free) if a == b else None
    except OSError:
        return None


def fail(error):
    raise error


def retirement_candidate(target, now, age_seconds):
    target, _ = inspect_identity(target)
    retired = target.parent / RETIRED
    active = target.parent / ACTIVE
    if active.exists() or active.is_symlink():
        return "busy"
    if retired.is_symlink() or not retired.is_file() or retired.stat().st_size > 64:
        return "not_retired"
    if retired.read_text(encoding="ascii") != (target.parent / MARKER).read_text(encoding="ascii"):
        return "retirement_identity_mismatch"
    if now - retired.stat().st_mtime < age_seconds:
        return "retired_recently"
    inspect(target)  # Do not present a retired directory containing protected assets.
    return "review_candidate_only"


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest="action", required=True)
    sub.add_parser("create")
    cleanup = sub.add_parser("cleanup")
    cleanup.add_argument("target", type=Path)
    cleanup.add_argument("--expect-target-id", help="previously recorded local device:inode value")
    cleanup.add_argument("--outputs-preserved", action="store_true",
                         help="operator confirms outputs were already backed up and verified")
    cleanup.add_argument("--apply", action="store_true", help="delete one selected target; stop unrelated Cargo manually")
    retire = sub.add_parser("retire", help="record explicit retirement without deleting files")
    retire.add_argument("target", type=Path)
    candidate = sub.add_parser("candidate", help="show eligibility for review only")
    candidate.add_argument("target", type=Path)
    candidate.add_argument("--age-hours", type=int, default=168)
    args = parser.parse_args()
    try:
        if args.action == "create":
            print(create())
            return 0
        if args.action == "candidate":
            if args.age_hours < 1:
                parser.error("age-hours must be positive")
            print(json.dumps({"status": retirement_candidate(args.target, time.time(), args.age_hours * 3600),
                              "deletion_performed": False}))
            return 0
        expected = getattr(args, "expect_target_id", None)
        target, _ = inspect_identity(args.target, expected)
        apply_or_retire = args.action == "retire" or args.apply
        with scratch_claim(target) if apply_or_retire else nullcontext():
            if not apply_or_retire and ((target.parent / ACTIVE).exists() or (target.parent / ACTIVE).is_symlink()):
                raise ValueError("scratch is busy or its marker needs manual review")
            target, st, files, details = inspect(target, expected)
            size = sum(details.values())
            if args.action == "retire":
                with (target.parent / RETIRED).open("x", encoding="ascii") as marker:
                    marker.write((target.parent / MARKER).read_text(encoding="ascii"))
                print(json.dumps({"status": "retired_for_review", "deletion_performed": False}))
                return 0
            report = {"target": str(target), "target_id": target_identity(st), "files": files,
                      "logical_bytes_by_category": details,
                      "logical_gb": round(size / 1_000_000_000, 4),
                      "mode": "apply" if args.apply else "dry-run",
                      "outputs_preserved": args.outputs_preserved,
                      "deletion_performed": False}
            if args.apply:
                cleanup_ready(expected, args.outputs_preserved)
                if not shutil.rmtree.avoids_symlink_attacks:
                    raise ValueError("platform has no symlink-safe directory removal")
                if not os.path.samestat(st, target.lstat()):
                    raise ValueError("scratch target was replaced before cleanup")
                before = sample_free(target.parent)
                remove_selected(target, st)
                after = sample_free(target.parent)
                report.update(capacity_report(size, before, after), deletion_performed=True)
            else:
                report.update(capacity_report(size))
            print(json.dumps(report), flush=True)
        if args.apply:
            try:
                target.parent.rmdir()
            except OSError:
                pass  # Do not remove sibling content.
        return 0
    except (OSError, ValueError) as error:
        print(f"FAIL: {error}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    raise SystemExit(main())
