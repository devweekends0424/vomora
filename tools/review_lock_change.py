#!/usr/bin/env python3
"""Inventory Cargo.lock changes offline without printing private source locators (Python 3.11+)."""
import argparse
import hashlib
import json
from pathlib import Path
import re
import tomllib

CRATES_IO = "registry+https://github.com/rust-lang/crates.io-index"
NAME = re.compile(r"[A-Za-z0-9_-]{1,64}")
VERSION = re.compile(r"[0-9]+\.[0-9]+\.[0-9]+(?:[-+][A-Za-z0-9.+-]+)?")


def inventory(content):
    doc = tomllib.loads(content.decode("utf-8"))
    lock_version = doc.get("version")
    if lock_version is not None and (type(lock_version) is not int or lock_version < 1):
        raise ValueError("invalid lock format")
    packages = doc.get("package", [])
    selected = {}
    for p in packages:
        name, version, source = p.get("name"), p.get("version"), p.get("source")
        if not isinstance(name, str) or not NAME.fullmatch(name) or not isinstance(
                version, str) or not VERSION.fullmatch(version):
            raise ValueError("invalid package identity")
        if source is not None and not isinstance(source, str):
            raise ValueError("invalid package source")
        key = (name, version, source or "")
        if key in selected:
            raise ValueError("duplicate package identity")
        selected[key] = p
    return hashlib.sha256(content).hexdigest(), lock_version, selected


def source_class(source):
    if not source:
        return "workspace"
    if source == CRATES_IO:
        return "crates_io"
    if source.startswith("git+"):
        return "git"
    if source.startswith(("registry+", "sparse+")):
        return "other_registry"
    return "other"


def safe_key(key):
    return {"name": key[0], "version": key[1], "source_kind": source_class(key[2])}


def grouped(keys, indexes):
    result = {}
    for key in keys:
        id_ = tuple(key[i] for i in indexes)
        result.setdefault(id_, []).append(key)
    return result


def research_links(keys, cap):
    public = sorted((key for key in keys if key[2] == CRATES_IO))
    return {"total": len(public), "omitted": max(0, len(public) - cap),
            "links": [f"https://crates.io/crates/{name}/{version}" for name, version, _ in public[:cap]]}


def compare(before, after, added_cap=8, removed_cap=8):
    base, base_format, old = inventory(before)
    new_hash, new_format, new = inventory(after)
    removed = old.keys() - new.keys()
    added = new.keys() - old.keys()
    modified = sorted(key for key in old.keys() & new.keys() if old[key] != new[key])
    changes = []
    # Pair only unambiguous deltas: exact name/version for source changes,
    # exact name/source for version changes. Never guess among multiple versions.
    left, right = set(removed), set(added)
    for indexes, kind in [((0, 1), "source_changed"), ((0, 2), "version_changed")]:
        old_groups = grouped(left, indexes)
        new_groups = grouped(right, indexes)
        for group in sorted(old_groups.keys() & new_groups.keys()):
            if len(old_groups[group]) != 1 or len(new_groups[group]) != 1:
                continue
            a, b = old_groups[group][0], new_groups[group][0]
            changes.append({"kind": kind, "before": safe_key(a), "after": safe_key(b)})
            left.remove(a)
            right.remove(b)
    for key in modified:
        fields = {field for field in old[key].keys() | new[key].keys()
                  if old[key].get(field) != new[key].get(field)}
        kind = "checksum_only" if fields == {"checksum"} else "package_metadata_changed"
        changes.append({"kind": kind, **safe_key(key)})
    names = {key[0] for key in removed | added | set(modified)}
    return {
        "base_sha256": base, "candidate_sha256": new_hash,
        "lock_format": {"before": base_format, "after": new_format, "changed": base_format != new_format},
        "removed": [safe_key(key) for key in sorted(removed)],
        "added": [safe_key(key) for key in sorted(added)],
        "modified": [safe_key(key) for key in modified],
        "classified_changes": changes, "changed_package_names": len(names),
        "license_research_only": {
            "added": research_links(added, added_cap),
            "removed": research_links(removed, removed_cap),
        },
        "requires_manual_license_and_regression_review": bool(names),
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("before", type=Path)
    parser.add_argument("after", type=Path)
    parser.add_argument("--max-package-names", default=12, type=int)
    parser.add_argument("--max-added-links", default=8, type=int)
    parser.add_argument("--max-removed-links", default=8, type=int)
    args = parser.parse_args()
    if min(args.max_package_names, args.max_added_links, args.max_removed_links) < 0:
        parser.error("bounds must be nonnegative")
    try:
        result = compare(args.before.read_bytes(), args.after.read_bytes(),
                         args.max_added_links, args.max_removed_links)
    except (OSError, KeyError, TypeError, ValueError):
        parser.error("invalid or unreadable lockfile")
    result["bound"] = args.max_package_names
    print(json.dumps(result, indent=2))
    return int(result["changed_package_names"] > args.max_package_names)


if __name__ == "__main__":
    raise SystemExit(main())
