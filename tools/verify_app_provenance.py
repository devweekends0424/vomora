#!/usr/bin/env python3
"""Compare a local .app and pinned post-signing records without running its code."""
import argparse
import hashlib
import json
from pathlib import Path, PurePosixPath
import plistlib
import re
import stat
import sys

from package_input_manifest import completed_build, verify_binary

FULL_COMMIT = re.compile(r"(?:[0-9a-f]{40}|[0-9a-f]{64})")
SHA256 = re.compile(r"[0-9a-f]{64}")
MEMBER_NAME = re.compile(r"[A-Za-z0-9_. -]+(?:/[A-Za-z0-9_. -]+)*")
MAX_RECORD_BYTES = 65_536
MAX_MEMBERS = 256


def require(test, message):
    if not test:
        raise ValueError(message)


def unique_object(pairs):
    body = {}
    for key, value in pairs:
        require(key not in body, "JSON contains duplicate fields")
        body[key] = value
    return body


def object_from(raw):
    data = json.loads(raw, object_pairs_hook=unique_object)
    require(isinstance(data, dict), "expected a JSON object")
    return data


def read_regular(path):
    meta = path.lstat()
    require(stat.S_ISREG(meta.st_mode) and meta.st_size <= MAX_RECORD_BYTES,
            "record is not a small regular file")
    with path.open("rb") as stream:
        raw = stream.read(MAX_RECORD_BYTES + 1)
    require(len(raw) <= MAX_RECORD_BYTES, "record exceeds size limit")
    return raw


def pinned(raw, expected, name):
    require(isinstance(expected, str) and SHA256.fullmatch(expected), f"invalid {name} pin")
    require(hashlib.sha256(raw).hexdigest() == expected, f"{name} digest mismatch")
    return raw


def bundle_manifest(raw):
    lines = raw.decode("utf-8").splitlines()
    require(1 <= len(lines) <= MAX_MEMBERS, "invalid signed manifest member count")
    entries = {}
    for line in lines:
        digest, sep, name = line.partition("  ")
        components = name.split("/")
        require(sep and SHA256.fullmatch(digest) and MEMBER_NAME.fullmatch(name)
                and all(part not in ("", ".", "..") for part in components)
                and not PurePosixPath(name).is_absolute(), "unsafe signed manifest entry")
        # Reject case collisions for case-insensitive macOS volumes.
        key = name.casefold()
        require(key not in entries, "duplicate signed manifest member")
        entries[key] = (name, digest)
    return dict(entries.values())


def fixed_child(root, name, *, aliases=False):
    path = root / name
    resolved = path.resolve(strict=True)
    require(resolved.is_relative_to(root), "bundle member escapes Contents")
    require(aliases or resolved == path, "unexpected alias in required bundle member")
    return resolved


def verify(app, expected_commit, final_receipt, final_pin, manifest, build_receipt, build_info,
           expected_bundle_id=None):
    require(FULL_COMMIT.fullmatch(expected_commit), "expected a full lowercase commit")
    require(app.suffix == ".app" and not app.is_symlink() and app.is_dir(), "expected a local .app directory")
    contents = app.resolve(strict=True) / "Contents"
    require(contents.is_dir() and not contents.is_symlink(), "missing real Contents directory")
    final = object_from(pinned(read_regular(final_receipt), final_pin, "final receipt"))
    require(type(final.get("schema")) is int and final["schema"] == 1
            and final.get("phase") == "post_signing", "missing post-signing receipt schema")
    require(final.get("source_commit") == expected_commit, "final receipt names the wrong source commit")
    build = object_from(pinned(read_regular(build_receipt), final.get("build_receipt_sha256"), "build receipt"))
    build_info = object_from(pinned(read_regular(build_info), final.get("build_info_sha256"), "build info"))
    manifest = bundle_manifest(pinned(read_regular(manifest), final.get("bundle_manifest_sha256"),
                                    "signed bundle manifest"))
    require(build.get("source_tree") == "clean", "source cleanliness is dirty or unrecorded")
    inputs, pre_sign_sha = completed_build(build)
    require(inputs["commit"] == expected_commit and inputs.get("build_id") == expected_commit,
            "pre-sign build did not record the expected source and embedded commit")
    raw = read_regular(fixed_child(contents, "Info.plist"))
    plist = plistlib.loads(raw)
    if expected_bundle_id is not None:
        require(bool(re.fullmatch(r"[A-Za-z0-9-]+(?:\.[A-Za-z0-9-]+)+", expected_bundle_id)),
                "invalid independently expected bundle identifier")
        require(isinstance(plist, dict) and plist.get("CFBundleIdentifier") == expected_bundle_id,
                "bundle identifier differs from independently selected variant")
    exe = plist.get("CFBundleExecutable") if isinstance(plist, dict) else None
    require(isinstance(exe, str) and re.fullmatch(r"[A-Za-z0-9_.-]+", exe) and exe not in (".", ".."),
            "Info.plist has no safe executable basename")
    recorded_name = inputs.get("binary_basename") or inputs.get("binary_target")
    require(recorded_name is None or exe == recorded_name,
            "bundle executable name differs from the recorded build target")
    executable_name = f"MacOS/{exe}"
    inputs_name = "Resources/build-inputs.json"
    require({"Info.plist", executable_name, inputs_name} <= set(manifest),
            "signed manifest lacks mandatory bundle members")
    for name, sha in manifest.items():
        file = fixed_child(contents, name, aliases=name.startswith("Frameworks/"))
        if name == "Info.plist":
            pinned(raw, sha, "bundle Info.plist")
        else:
            verify_binary(file, sha)
    embedded_raw = read_regular(fixed_child(contents, inputs_name))
    embedded = object_from(pinned(embedded_raw, manifest[inputs_name], "embedded build inputs"))
    require(type(embedded.get("schema")) is int and embedded["schema"] == 1
            and embedded.get("inputs") == inputs
            and embedded.get("pre_sign_binary_sha256") == pre_sign_sha,
            "embedded build inputs differ from pre-sign receipt")
    context = build_info.get("build_context")
    require(isinstance(context, dict) and context.get("build_id") == expected_commit
            and context.get("target_os") == "macos", "recorded executable build-info is stale or invalid")
    require(isinstance(context.get("application_version"), str)
            and context["application_version"] == plist.get("CFBundleShortVersionString"),
            "build-info version does not match bundle metadata")
    require(final.get("signed_executable_sha256") == manifest[executable_name],
            "final receipt does not bind the signed executable")
    return {"status": "matched", "scope": "local static package identity only",
            "source_commit": expected_commit, "pre_sign_binary_sha256": pre_sign_sha,
            "signed_executable_sha256": manifest[executable_name],
            "bundle_manifest_sha256": final["bundle_manifest_sha256"],
            "acceptance": "not_evaluated", "code_signature": "not_evaluated",
            "build_target_name": "matched" if recorded_name else "not_recorded",
            "bundle_variant": "matched" if expected_bundle_id else "not_evaluated"}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("app", type=Path)
    parser.add_argument("--expected-commit", required=True)
    parser.add_argument("--final-receipt", required=True, type=Path)
    parser.add_argument("--expected-final-receipt-sha256", required=True)
    parser.add_argument("--signed-manifest", required=True, type=Path)
    parser.add_argument("--build-receipt", required=True, type=Path)
    parser.add_argument("--build-info", required=True, type=Path)
    parser.add_argument("--expected-bundle-id", help="exact ID from an independent variant record")
    args = parser.parse_args()
    try:
        print(json.dumps(verify(args.app, args.expected_commit, args.final_receipt,
                                args.expected_final_receipt_sha256, args.signed_manifest,
                                args.build_receipt, args.build_info), sort_keys=True))
    except (ValueError, OSError, TypeError, RuntimeError, plistlib.InvalidFileException) as error:
        print(f"HOLD: {error if type(error) is ValueError else type(error).__name__}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
