#!/usr/bin/env python3
"""Read-only bounded byte diagnostics for explicitly selected tool-owned scratch."""
import argparse
from contextlib import ExitStack
import json
import os
from pathlib import Path
import time

from release_build_scratch import inspect_identity, scratch_claim


def minimize_roots(paths, canonicalize=lambda p: p.resolve(strict=True)):
    selected = sorted({canonicalize(path) for path in paths}, key=lambda p: (len(p.parts), str(p)))
    result = []
    for path in selected:
        if not any(path.is_relative_to(parent) for parent in result):
            result.append(path)
    return result


def file_bytes(info):
    blocks = getattr(info, "st_blocks", None)
    return info.st_size, blocks * 512 if type(blocks) is int and blocks >= 0 else None


def inventory(paths, max_entries=10000, seconds=2.0, skip_hidden=False, *,
              clock=time.monotonic, scan=os.scandir):
    start = clock()
    reasons = set()
    scanned = files = logical = allocated = hidden_dirs = 0
    allocated_available = True
    seen_files = set()
    link_skips = duplicate_files = 0
    roots = minimize_roots(paths)
    queue = [(root, root.stat().st_dev) for root in roots]
    while queue:
        if clock() - start >= seconds:
            reasons.add("deadline")
            break
        directory, device = queue.pop()
        try:
            with scan(directory) as entries:
                for entry in entries:
                    if clock() - start >= seconds:
                        reasons.add("deadline")
                        break
                    if scanned >= max_entries:
                        reasons.add("entry_limit")
                        break
                    scanned += 1
                    try:
                        if entry.is_symlink():
                            link_skips += 1
                            continue
                        info = entry.stat(follow_symlinks=False)
                        if info.st_dev != device:
                            reasons.add("device_boundary")
                            continue
                        if entry.is_dir(follow_symlinks=False):
                            if skip_hidden and entry.name.startswith("."):
                                hidden_dirs += 1
                            else:
                                queue.append((Path(entry.path), device))
                        elif entry.is_file(follow_symlinks=False):
                            identity = (info.st_dev, info.st_ino)
                            if identity in seen_files:
                                duplicate_files += 1
                                continue
                            seen_files.add(identity)
                            size, disk = file_bytes(info)
                            files += 1
                            logical += size
                            if disk is None:
                                allocated_available = False
                            else:
                                allocated += disk
                    except PermissionError:
                        reasons.add("permission")
                    except OSError:
                        reasons.add("entry_unreadable")
                if "deadline" in reasons or "entry_limit" in reasons:
                    break
        except PermissionError:
            reasons.add("permission")
        except OSError:
            reasons.add("directory_unreadable")
    return {
        "status": "partial" if reasons else "complete_for_selected_scope",
        "reason_codes": sorted(reasons),
        "root_count": len(roots), "observed_files": files,
        "excluded_symbolic_links": link_skips, "duplicate_file_entries": duplicate_files,
        "space_limit_evaluated": False,
        "logical_bytes": None if reasons else logical,
        "observed_logical_bytes": logical if files or not reasons else None,
        "allocated_bytes": allocated if allocated_available and not reasons else None,
        "observed_allocated_bytes": allocated if allocated_available and (files or not reasons) else None,
        "allocation_basis": "st_blocks_times_512_bytes_not_reclaim",
        "hidden_directories": {"policy": "exclude" if skip_hidden else "include",
                               "excluded_count": hidden_dirs},
    }


def selected_inventory(paths, survey=inventory, **options):
    chosen = minimize_roots(inspect_identity(path)[0] for path in paths)
    with ExitStack() as stack:
        for target in sorted(chosen):
            stack.enter_context(scratch_claim(target))
            inspect_identity(target)
        return survey(chosen, **options)


REASONS = frozenset({"deadline", "entry_limit", "device_boundary", "permission",
                     "entry_unreadable", "directory_unreadable", "unverified_target", "busy"})
STATES = frozenset({"hold", "partial", "complete_for_selected_scope"})
COUNTERS = ("root_count", "observed_files", "excluded_symbolic_links", "duplicate_file_entries",
            "logical_bytes", "observed_logical_bytes", "allocated_bytes", "observed_allocated_bytes")


def storage_triage(path, purpose, verify=inspect_identity):
    """Read-only ownership gate, never a cleanup decision or reclaim estimate."""
    decision = "preserve"
    if purpose == "build_scratch":
        try:
            verify(path)
        except (OSError, ValueError):
            decision = "unverified_preserve"
        else:
            decision = "review_tool_owned_scratch"
    return {"decision": decision, "cleanup_authorized": False, "reclaim_bytes": None}


def share_summary(report):
    """Closed, versioned fields; never serialize logs, user values or free-form strings."""
    def count(value):
        return value if type(value) is int and 0 <= value <= 2**63 - 1 else None

    status = report.get("status")
    raw_codes = report.get("reason_codes")
    codes = sorted({code for code in raw_codes if isinstance(code, str) and code in REASONS}
                   ) if isinstance(raw_codes, list) else []
    hidden = report.get("hidden_directories")
    hidden = hidden if isinstance(hidden, dict) else {}
    policy = hidden.get("policy")
    return {
        "schema": "vomora-scratch-support-v1",
        "status": status if isinstance(status, str) and status in STATES else "hold",
        "reason_codes": codes,
        **{key: count(report.get(key)) for key in COUNTERS},
        "hidden_directories": {
            "policy": policy if policy in ("include", "exclude") else None,
            "excluded_count": count(hidden.get("excluded_count")),
        },
        "space_limit_evaluated": False,
        "allocation_basis": "st_blocks_times_512_bytes_not_reclaim",
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("target", nargs="+", type=Path)
    parser.add_argument("--max-entries", type=int, default=10000)
    parser.add_argument("--seconds", type=float, default=2.0)
    parser.add_argument("--skip-hidden", action="store_true")
    parser.add_argument("--share", action="store_true", help="fixed path-free JSON, not sent anywhere")
    parser.add_argument("--triage", choices=("build_scratch", "research", "creative", "unknown"),
                        help="classify one selected path; do not scan or calculate reclaimable space")
    args = parser.parse_args()
    if args.triage is not None:
        if len(args.target) != 1:
            parser.error("triage accepts exactly one selected path")
        print(json.dumps(storage_triage(args.target[0], args.triage)))
        return 0
    if not 1 <= args.max_entries <= 1_000_000 or not 0 < args.seconds <= 30:
        parser.error("invalid inventory bounds")
    try:
        result = selected_inventory(args.target, max_entries=args.max_entries,
                                    seconds=args.seconds, skip_hidden=args.skip_hidden)
    except (OSError, ValueError) as exc:
        code = "busy" if str(exc) == "scratch is busy or its marker needs manual review" else "unverified_target"
        result = {"status": "hold", "reason_codes": [code], "logical_bytes": None}
    print(json.dumps(share_summary(result) if args.share else result))
    return int(result["status"] != "complete_for_selected_scope")


if __name__ == "__main__":
    raise SystemExit(main())
