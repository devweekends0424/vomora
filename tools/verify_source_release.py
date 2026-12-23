#!/usr/bin/env python3
"""Read-only source archive verification; Python 3.11+ standard library only."""
import argparse
import gzip
import json
import hashlib
import hmac
import re
import stat
import sys
import tarfile
import tomllib
import unicodedata
import zipfile
import zlib
from pathlib import Path, PurePosixPath

MAX_FILES = 8192
MAX_FILE_BYTES = 8 * 1024 * 1024
MAX_TOTAL_BYTES = 128 * 1024 * 1024
MAX_CONTAINER_BYTES = 144 * 1024 * 1024
POLICY_VERSION = "source-only-v4"
MODEL_SUFFIXES = {
    ".vrm", ".glb", ".gltf", ".fbx", ".vrma", ".gguf", ".safetensors",
    ".onnx", ".pt", ".pth", ".ckpt", ".tflite", ".mlmodel", ".mlpackage",
}


class ArchiveInvalid(ValueError):
    def __init__(self, code, message):
        super().__init__(message)
        self.code = code


class BoundedTarInput:
    """Streaming wrapper with its own budget for tar headers and padding."""

    def __init__(self, stream):
        self.stream = stream
        self.remaining = MAX_CONTAINER_BYTES

    def read(self, size):
        data = self.stream.read(min(size, self.remaining + 1))
        self.remaining -= len(data)
        if self.remaining < 0:
            raise ArchiveInvalid("expanded_container_limit", "expanded archive container exceeds limit")
        return data
DENIED_NAMES = {
    ".git", ".env", ".codex", ".ssh", "target", "dist", "logs",
    "settings.json", "cast-set.json", "config.json", "credentials.json", "local-exports",
    "id_ed25519", "id_rsa", ".ds_store", "__macosx", "node_modules",
}
LOCAL_SETTINGS_COPY = re.compile(r"settings\.(?:damaged-[^.]+|backup|bak)\.json")
PRIVATE_CONFIG_FIELDS = frozenset({"api_key", "openai_api_key", "openai_compatible_api_key",
                                  "mlx_lm_api_key", "mlx_audio_api_key"})
ROOT_NAMES = {
    ".gitignore", "LICENSE-MIT", "LICENSE-APACHE", "SHA256SUMS",
    "Cargo.toml", "Cargo.lock", "README.md", "README.en.md", "HELP.md",
    "PUBLIC_RELEASE_CHECKLIST.md", "THIRD_PARTY_NOTICES.md", "build.rs",
}
ROOT_DIRS = {"assets", "crates", "docs", "src", "tools", "vendor"}
SOURCE_SUFFIXES = {".json", ".lock", ".md", ".plist", ".py", ".rs", ".swift", ".toml", ".wgsl"}
FORBIDDEN = (
    re.compile(r"chat" r"gpt|" r"aka" r"sha", re.I),
    re.compile(r"(?<![\w/])/(?:Users|home|Volumes|private/tmp)/[^\s/'\"<>]+|[A-Za-z]:[/\\](?:Users|Documents and Settings)[/\\][^\s/'\"<>]+", re.I),
    re.compile(r"""-----BEGIN (?:[\w]+ )*PRIVATE KEY-----|\b(?:gh[pousr]_[A-Za-z0-9]{30,}|github_pat_[A-Za-z0-9_]{25,}|sk-(?:proj-)?[A-Za-z0-9_-]{24,}|AKIA[A-Z0-9]{16})\b"""),
)
HEX = re.compile(r"[0-9a-f]{64}")
SUM_LINE = re.compile(r"([0-9a-f]{64})  (.+)")


def sha256_file(path):
    digest = hashlib.sha256()
    with path.open("rb") as stream:
        while chunk := stream.read(1024 * 1024):
            digest.update(chunk)
    return digest.hexdigest()


def canonical(name):
    if len(name) > 512 or "\\" in name or any(ord(c) < 32 or ord(c) == 127 for c in name):
        raise ValueError("invalid member name")
    parts = name.split("/")
    if any(p in {"", ".", ".."} or ":" in p for p in parts):
        raise ValueError("invalid member path")
    if any(p in DENIED_NAMES or p.endswith(".app") or LOCAL_SETTINGS_COPY.fullmatch(p)
           for p in map(str.casefold, parts)):
        raise ValueError("blocked member path")
    if any(pattern.search(name) for pattern in FORBIDDEN):
        raise ValueError("blocked member name content")
    return parts


def source_path(parts):
    if any(PurePosixPath(part.casefold()).suffix in MODEL_SUFFIXES for part in parts):
        raise ArchiveInvalid("model_not_source", "model assets are not part of the source archive")
    if len(parts) == 1 and parts[0] in ROOT_NAMES:
        return
    if "/".join(parts) in {"assets/macos/en.lproj/InfoPlist.strings",
                           "assets/macos/ja.lproj/InfoPlist.strings"}:
        return
    # Explicit source-only exceptions for checked-in synthetic fixtures and the
    # vendored CPAL crate. Never omit its upstream license or required JS source.
    if len(parts) == 3 and parts[:2] == ["docs", "fixtures"] and PurePosixPath(parts[-1]).suffix in {".tsv", ".jsonl", ".txt"}:
        return
    if "/".join(parts) in {"vendor/cpal/Cargo.toml.orig", "vendor/cpal/LICENSE",
                           "vendor/cpal/src/host/audioworklet/worklet.js"}:
        return
    if len(parts) < 2 or parts[0] not in ROOT_DIRS or (PurePosixPath(parts[-1]).suffix not in SOURCE_SUFFIXES and parts[-1] not in {"LICENSE-MIT", "LICENSE-APACHE", "LICENSE-APACHE2"}):
        raise ValueError("member is outside approved source classes")
    if parts[0] == "assets" and "/".join(parts) not in {"assets/macos/Info.plist", "assets/macos/camera_tracker.swift"}:
        raise ValueError("asset is not an approved build source")


def validate_application_license(body):
    try:
        package = tomllib.loads(body).get("package", {})
    except tomllib.TOMLDecodeError as error:
        raise ValueError("invalid application Cargo.toml") from error
    if not isinstance(package, dict) or package.get("license") != "MIT OR Apache-2.0":
        raise ValueError("expected application license choice MIT OR Apache-2.0")


def check_private_config_values(rel, body):
    if PurePosixPath(rel).suffix.casefold() != ".json":
        return
    try:
        document = json.loads(body)
    except (json.JSONDecodeError, RecursionError):
        raise ArchiveInvalid("invalid_json", "JSON member cannot be inspected") from None
    if isinstance(document, dict) and any(
        key.casefold() in PRIVATE_CONFIG_FIELDS and isinstance(value, str) and value.strip()
        for key, value in document.items()
    ):
        raise ArchiveInvalid("private_config_values", "nonempty credential fields are not public source")


def read_member(name, kind, size, open_member, prefix, state):
    if kind not in {"file", "dir"}:
        raise ValueError("links and special members are not allowed")
    parts = canonical(name)
    if prefix:
        if parts[0] != prefix:
            raise ValueError("member is outside requested archive root")
        parts = parts[1:]
    rel = "/".join(parts)
    folded = unicodedata.normalize("NFC", rel).casefold()
    if folded in state["seen"]:
        raise ValueError("duplicate or case-fold equivalent path")
    state["seen"].add(folded)
    if kind == "dir":
        if size != 0:
            raise ValueError("directory has a payload")
        return
    source_path(parts)
    if size < 0 or size > MAX_FILE_BYTES:
        raise ArchiveInvalid("member_size_limit", "archive member exceeds inspection size")
    if state["bytes"] + size > MAX_TOTAL_BYTES:
        raise ArchiveInvalid("expanded_payload_limit", "total expanded payload exceeds inspection size")
    state["bytes"] += size
    with open_member() as stream:
        data = stream.read(size + 1)
    if len(data) != size:
        raise ValueError("member length mismatch")
    try:
        body = data.decode("utf-8")
    except UnicodeError as error:
        raise ValueError("non-UTF-8 payload") from error
    if "\0" in body or any(pattern.search(body) for pattern in FORBIDDEN):
        raise ValueError("blocked member payload")
    check_private_config_values(rel, body)
    if rel == "SHA256SUMS":
        state["manifest"] = body
    else:
        if rel == "Cargo.toml":
            validate_application_license(body)
        if rel in {"LICENSE-MIT", "LICENSE-APACHE", "THIRD_PARTY_NOTICES.md"} and not body.strip():
            raise ValueError("required licensing document is empty")
        state["hashes"][rel] = hashlib.sha256(data).hexdigest()


def verify(path, expected, prefix=None):
    return len(verify_report(path, expected, prefix)["members"])


def verify_report(path, expected, prefix=None):
    info = path.stat()
    if not stat.S_ISREG(info.st_mode) or info.st_size > MAX_CONTAINER_BYTES:
        raise ArchiveInvalid("input_size_or_type", "expected a bounded regular archive file")
    if not HEX.fullmatch(expected) or not hmac.compare_digest(sha256_file(path), expected):
        raise ArchiveInvalid("archive_sha256_mismatch", "archive SHA-256 mismatch")
    if prefix and len(canonical(prefix)) != 1:
        raise ValueError("archive root must be a single component")
    state = {"bytes": 0, "seen": set(), "hashes": {}, "manifest": None}
    if path.name.endswith(".tar.gz"):
        with gzip.open(path, "rb") as compressed:
            bounded = BoundedTarInput(compressed)
            with tarfile.open(fileobj=bounded, mode="r|") as archive:
                for index, member in enumerate(archive):
                    if index >= MAX_FILES:
                        raise ValueError("too many archive members")
                    kind = "dir" if member.isdir() else "file" if member.isfile() and not member.issparse() else "other"
                    read_member(member.name, kind, member.size,
                                lambda: archive.extractfile(member), prefix, state)
            # Tar can stop before the gzip trailer; drain with the same bound
            # so truncation and checksum errors are not mistaken for success.
            while bounded.read(64 * 1024):
                pass
    elif path.suffix == ".zip":
        with zipfile.ZipFile(path) as archive:
            for index, member in enumerate(archive.infolist()):
                if index >= MAX_FILES:
                    raise ValueError("too many archive members")
                if member.orig_filename != member.filename:
                    raise ValueError("ZIP decoder truncated member name")
                mode = stat.S_IFMT(member.external_attr >> 16) if member.create_system == 3 else 0
                kind = ("dir" if member.is_dir() else "file") if mode in {0, stat.S_IFREG, stat.S_IFDIR} else "other"
                read_member(member.filename.removesuffix("/"), kind, member.file_size, lambda: archive.open(member), prefix, state)
    else:
        raise ValueError("supported formats: .tar.gz or .zip")
    if not state["manifest"]:
        raise ValueError("missing internal SHA256SUMS")
    declared = {}
    for line in state["manifest"].splitlines():
        match = SUM_LINE.fullmatch(line)
        if not match:
            raise ValueError("invalid internal SHA256SUMS format")
        digest, name = match.groups()
        canonical(name)
        if name in declared:
            raise ValueError("duplicate internal SHA256SUMS path")
        declared[name] = digest
    if declared != state["hashes"]:
        raise ValueError("internal SHA256SUMS does not exactly cover and match payload")
    required = {"Cargo.lock", "Cargo.toml", "src/main.rs", "README.md", "README.en.md", "LICENSE-MIT", "LICENSE-APACHE", "THIRD_PARTY_NOTICES.md"}
    if not required <= declared.keys():
        raise ValueError("required source or licensing files are absent")
    return {"status": "source_verified", "policy_version": POLICY_VERSION,
            "archive_sha256_matched": True, "members": sorted(declared),
            "runtime_verified": False, "publication_approved": False}


def rejection(error):
    if isinstance(error, ArchiveInvalid):
        return error.code, str(error)
    if isinstance(error, EOFError):
        return "gzip_truncated", "compressed stream ended before its trailer"
    if isinstance(error, (gzip.BadGzipFile, zlib.error)):
        return "gzip_invalid", "invalid gzip stream or checksum"
    if isinstance(error, zipfile.BadZipFile):
        return "zip_invalid", "invalid ZIP structure or checksum"
    if isinstance(error, tarfile.TarError):
        return "tar_invalid", "invalid tar structure"
    if type(error) is ValueError:
        return "policy_rejected", str(error)
    return "archive_unreadable", "archive cannot be read"


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("archive", type=Path)
    parser.add_argument("--sha256", required=True, help="expected lowercase SHA-256 from an independent build receipt")
    parser.add_argument("--root", help="exact archive wrapper directory, if present")
    parser.add_argument("--json", action="store_true", help="report policy version and validated archive-relative roster")
    args = parser.parse_args()
    try:
        report = verify_report(args.archive, args.sha256, args.root)
    except (OSError, ValueError, RuntimeError, EOFError, tarfile.TarError, zipfile.BadZipFile, zlib.error) as error:
        code, reason = rejection(error)
        if args.json:
            print(json.dumps({"status": "rejected", "policy_version": POLICY_VERSION,
                              "reason_code": code, "publication_approved": False}))
        else:
            print(f"FAIL: {reason}", file=sys.stderr)
        return 1
    if args.json:
        print(json.dumps(report))
    else:
        count = len(report["members"])
        print(f"OK: outer SHA-256 and {count} payload hashes verified; source policy passed")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
