#!/usr/bin/env python3
"""Offline source-only export of one explicitly selected Git commit."""
import argparse
import gzip
import hashlib
import io
import os
from pathlib import Path
import re
import stat
import subprocess
import sys
import tarfile
import tempfile

from verify_source_release import (
    MAX_FILES, MAX_FILE_BYTES, MAX_TOTAL_BYTES, canonical, sha256_file, source_path, verify,
)

OBJECT_ID = re.compile(r"(?:[0-9a-f]{40}|[0-9a-f]{64})")


class GitReadError(Exception):
    """Fixed operator-facing error; raw subprocess output stays local."""


def git(repo, *args):
    try:
        return subprocess.run(
            ["git", "-C", str(repo), *args],
            check=True, timeout=15,
            stdin=subprocess.DEVNULL,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            env={**os.environ, "GIT_NO_LAZY_FETCH": "1", "GIT_TERMINAL_PROMPT": "0",
                 "GIT_NO_REPLACE_OBJECTS": "1", "GIT_ALLOW_PROTOCOL": "", "LC_ALL": "C"},
        ).stdout
    except subprocess.TimeoutExpired:
        raise GitReadError("Gitの読み取りが時間切れです。ローカルの履歴を確認してください。") from None
    except subprocess.CalledProcessError:
        raise GitReadError("Gitの読み取りに失敗しました。ローカルのコミットを確認してください。") from None
    except OSError:
        raise GitReadError("Gitを実行できません。インストールと利用権限を確認してください。") from None


def read_tree(repo, commit):
    if not OBJECT_ID.fullmatch(commit):
        raise ValueError("pass an explicit full lowercase commit object ID")
    if git(repo, "cat-file", "-t", commit).strip() != b"commit":
        raise ValueError("the selected Git object is not a commit")
    data = git(repo, "ls-tree", "-r", "-z", "--full-tree", commit)
    entries = data.rstrip(b"\0").split(b"\0") if data else []
    if len(entries) >= MAX_FILES:
        raise ValueError("too many source files")
    rows = []
    total = 0
    for entry in entries:
        metadata, name = entry.split(b"\t", 1)
        mode, kind, object_id = metadata.decode("ascii").split()
        name = name.decode("utf-8")
        if kind == "commit" or mode == "160000":
            raise ValueError("Git submodules are not allowed in the source candidate")
        if (kind != "blob" or mode not in {"100644", "100755"}
                or not OBJECT_ID.fullmatch(object_id)):
            raise ValueError("links, submodules, or unexpected Git object types are not allowed")
        parts = canonical(name)
        source_path(parts)
        if name == "SHA256SUMS":
            continue  # build a new complete manifest instead of trusting an old one
        size = int(git(repo, "cat-file", "-s", object_id))
        if size < 0 or size > MAX_FILE_BYTES or total + size > MAX_TOTAL_BYTES:
            raise ValueError("selected tree exceeds source inspection size limits")
        total += size
        body = git(repo, "cat-file", "blob", object_id)
        if len(body) != size:
            raise ValueError("source object size changed unexpectedly")
        rows.append((name, int(mode, 8) & 0o777, body))
    return sorted(rows)


def verify_local_staging(folder):
    info = folder.lstat()
    if not stat.S_ISDIR(info.st_mode):
        raise ValueError("staging folder must be a real, existing directory")
    if not hasattr(os, "getuid"):
        raise ValueError("cannot verify private POSIX staging on this platform")
    if info.st_uid != os.getuid() or stat.S_IMODE(info.st_mode) & 0o077:
        raise ValueError("staging folder must be private to the current user (use mktemp -d)")
    # Resolve the approved private folder once, including platform aliases such
    # as /tmp, so subsequent output does not traverse those aliases again.
    return folder.resolve(strict=True)


def make(repo, commit, output, root):
    if not output.name.endswith(".tar.gz"):
        raise ValueError("output must end with .tar.gz")
    output = verify_local_staging(output.parent) / output.name
    if output.exists() or output.is_symlink():
        raise ValueError("output already exists")
    if len(canonical(root)) != 1:
        raise ValueError("archive root must be a single component")
    rows = read_tree(repo, commit)
    manifest = "".join(f"{hashlib.sha256(body).hexdigest()}  {name}\n" for name, _, body in rows)
    rows.append(("SHA256SUMS", 0o644, manifest.encode("utf-8")))
    tmp = None
    try:
        with tempfile.NamedTemporaryFile(prefix=".source-candidate-", suffix=".tar.gz",
                                         dir=output.parent, delete=False) as stream:
            tmp = Path(stream.name)
            with gzip.GzipFile(filename="", mode="wb", fileobj=stream, mtime=0) as compressed:
                with tarfile.open(fileobj=compressed, mode="w", format=tarfile.PAX_FORMAT) as archive:
                    for name, mode, body in sorted(rows):
                        member = tarfile.TarInfo(f"{root}/{name}")
                        member.mode, member.size = mode, len(body)
                        member.uid = member.gid = member.mtime = 0
                        member.uname = member.gname = ""
                        archive.addfile(member, io.BytesIO(body))
            stream.flush()
            os.fsync(stream.fileno())
        digest = sha256_file(tmp)
        files = verify(tmp, digest, root)
        try:
            os.link(tmp, output)  # finalize locally without overwrite
        except FileExistsError:
            raise ValueError("output already exists") from None
        return digest, files
    finally:
        if tmp is not None:
            tmp.unlink(missing_ok=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--repository", type=Path, required=True)
    parser.add_argument("--commit", required=True)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--root", required=True)
    args = parser.parse_args()
    try:
        digest, files = make(args.repository, args.commit, args.output, args.root)
    except KeyboardInterrupt:
        print("CANCELLED: no success receipt", file=sys.stderr)
        return 130
    except (OSError, ValueError, GitReadError, tarfile.TarError, subprocess.SubprocessError) as error:
        reason = str(error) if type(error) in (ValueError, GitReadError) else type(error).__name__
        print(f"FAIL: {reason}", file=sys.stderr)
        return 1
    print(f"commit={args.commit}")
    print("staging=private-posix-owner-verified")
    print(f"archive_sha256={digest}")
    print(f"payload_files={files}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
