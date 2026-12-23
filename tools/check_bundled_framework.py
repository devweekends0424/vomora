#!/usr/bin/env python3
"""Compare Framework trees or verify a signed local tree against a saved digest."""
import argparse
import hashlib
import json
import re
from pathlib import Path, PurePosixPath
import stat
import sys

MAX_ITEMS = 4096
MAX_BYTES = 128 * 1024 * 1024


def inventory(root):
    if root.is_symlink() or not root.is_dir():
        raise ValueError("framework root must be a real directory")
    root = root.resolve(strict=True)
    dirs = [root]
    manifest = {}
    total = 0
    while dirs:
        for path in sorted(dirs.pop().iterdir()):
            if len(manifest) >= MAX_ITEMS:
                raise ValueError("framework has too many members")
            name = path.relative_to(root).as_posix()
            if any(ord(char) < 32 or ord(char) == 127 for char in name):
                raise ValueError("invalid framework member name")
            st = path.lstat()
            if stat.S_ISLNK(st.st_mode):
                link = path.readlink().as_posix()
                if PurePosixPath(link).is_absolute() or not path.resolve(strict=True).is_relative_to(root):
                    raise ValueError("framework link escapes its own tree")
                manifest[name] = {"link": link}
            elif stat.S_ISDIR(st.st_mode):
                manifest[name] = {"dir": True}
                dirs.append(path)
            elif stat.S_ISREG(st.st_mode):
                total += st.st_size
                if total > MAX_BYTES:
                    raise ValueError("framework exceeds byte limit")
                with path.open("rb") as source:
                    digest = hashlib.file_digest(source, "sha256").hexdigest()
                manifest[name] = {"sha256": digest, "executable": bool(st.st_mode & 0o111)}
            else:
                raise ValueError("framework has a special file")
    if not any("sha256" in row for row in manifest.values()):
        raise ValueError("empty framework is not a valid match")
    return manifest


def summarize(members, expected):
    fingerprint = hashlib.sha256(
        json.dumps(members, sort_keys=True, separators=(",", ":")).encode()
    ).hexdigest()
    if expected is not None:
        if not re.fullmatch(r"[0-9a-f]{64}", expected):
            raise ValueError("expected SHA-256 must be a full lowercase digest")
        if fingerprint != expected:
            raise ValueError("framework digest differs from the independent receipt")
    return {"framework_tree_sha256": fingerprint, "members": len(members),
            "scope": "local_tree_bytes_only", "distribution_origin": "not_verified"}


def compare(vetted, staged, expected):
    if vetted.samefile(staged):
        raise ValueError("compare two distinct framework roots")
    baseline = inventory(vetted)
    if baseline != inventory(staged):
        raise ValueError("staged framework content or layout differs")
    return summarize(baseline, expected)


ARCHES = frozenset(("arm64", "x86_64"))


def compare_phases(pre, post, pre_pin, post_pin, app_arch, declared_post_arches):
    if pre.samefile(post):
        raise ValueError("supply separate pre- and post-signing tree observations")
    if not declared_post_arches or len(set(declared_post_arches)) != len(declared_post_arches)             or any(arch not in ARCHES for arch in declared_post_arches) or app_arch not in ARCHES:
        raise ValueError("unknown or duplicate architecture in selected evidence")
    if app_arch not in declared_post_arches:
        raise ValueError("post-signing framework evidence does not cover the application architecture")
    if pre_pin is None or post_pin is None:
        raise ValueError("both framework phases require independent tree digest receipts")
    before = summarize(inventory(pre), pre_pin)
    after = summarize(inventory(post), post_pin)
    return {
        "pre_sign_framework_tree_sha256": before["framework_tree_sha256"],
        "post_sign_framework_tree_sha256": after["framework_tree_sha256"],
        "application_arch": app_arch,
        "framework_architectures_declared": sorted(declared_post_arches),
        "scope": "separate_tree_hashes_and_declared_architectures",
        "code_signature": "not_verified", "distribution_origin": "not_verified",
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("vetted_framework", type=Path)
    parser.add_argument("staged_framework", type=Path, nargs="?")
    parser.add_argument("--expected-sha256")
    parser.add_argument("--expected-pre-sign-sha256")
    parser.add_argument("--expected-post-sign-sha256")
    parser.add_argument("--app-arch", choices=sorted(ARCHES))
    parser.add_argument("--declared-post-arch", choices=sorted(ARCHES), action="append")
    args = parser.parse_args()
    phases = any([args.expected_pre_sign_sha256, args.expected_post_sign_sha256,
                  args.app_arch, args.declared_post_arch])
    if phases and (args.expected_sha256 or args.staged_framework is None
                   or not all([args.expected_pre_sign_sha256, args.expected_post_sign_sha256,
                               args.app_arch, args.declared_post_arch])):
        parser.error("two-phase verification requires both trees, both phase digests, and declared architectures")
    if args.staged_framework is None and args.expected_sha256 is None:
        parser.error("one-tree verification requires an independently recorded --expected-sha256")
    try:
        if phases:
            summary = compare_phases(args.vetted_framework, args.staged_framework,
                                     args.expected_pre_sign_sha256, args.expected_post_sign_sha256,
                                     args.app_arch, args.declared_post_arch)
        elif args.staged_framework is None:
            summary = summarize(inventory(args.vetted_framework), args.expected_sha256)
        else:
            summary = compare(args.vetted_framework, args.staged_framework, args.expected_sha256)
    except (OSError, ValueError, RuntimeError) as error:
        reason = str(error) if type(error) is ValueError else type(error).__name__
        print(f"HOLD: {reason}", file=sys.stderr)
        return 1
    print(json.dumps(summary))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
