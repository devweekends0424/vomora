"""Determinism, tree identity, races, and CLI recovery without a Git repo."""
from concurrent.futures import ThreadPoolExecutor
from contextlib import redirect_stderr, redirect_stdout
import io
import os
from pathlib import Path
import subprocess
import sys
import tarfile
import tempfile
from threading import Barrier
import unittest
from unittest.mock import patch

import make_source_candidate as packer
from verify_source_release import sha256_file, verify

COMMIT = "a" * 40
ARCHIVE_ROOT = "fixture"
NAMES = ("Cargo.toml", "Cargo.lock", "src/main.rs", "README.md", "README.en.md",
         "LICENSE-MIT", "LICENSE-APACHE", "THIRD_PARTY_NOTICES.md")


def fixture_rows(mark=b"immutable fixture source\n"):
    return [(name, 0o644, b'[package]\nlicense = "MIT OR Apache-2.0"\n'
             if name == "Cargo.toml" else mark) for name in NAMES]


def fake_git_from_tree(rows, extra=b""):
    bodies = {f"{i+1:040x}": data for i, (_, _, data) in enumerate(rows)}
    tree = b"".join(f"{mode | 0o100000:o} blob {oid}\t{name}\0".encode()
                    for oid, (name, mode, _) in zip(bodies, rows)) + extra

    def fake_git(_, *args):
        if args == ("cat-file", "-t", COMMIT):
            return b"commit\n"
        if args == ("ls-tree", "-r", "-z", "--full-tree", COMMIT):
            return tree
        if args[:2] == ("cat-file", "-s"):
            return str(len(bodies[args[2]])).encode()
        if args[:2] == ("cat-file", "blob"):
            return bodies[args[2]]
        raise AssertionError(f"unexpected synthetic Git operation: {args[0]}")

    return fake_git


class CandidateReplay(unittest.TestCase):
    def test_v0705_distinct_invocations_vary_locale_timezone_and_operator_only(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            for folder, locale, tz, operator in [
                ("作業A","ja_JP.UTF-8","Asia/Tokyo","operator-alpha"),
                ("workB","C","UTC","operator-beta"),
            ]:
                private = root / folder
                private.mkdir(mode=0o700)
                with patch.dict(os.environ, {"TZ":tz, "LC_ALL":locale, "USER":operator,
                                             "SOURCE_DATE_EPOCH":"17" if tz == "UTC" else "999"}), \
                        patch.object(packer, "git", fake_git_from_tree(fixture_rows())):
                    digest, count = packer.make(private, COMMIT, private/"candidate.tar.gz", ARCHIVE_ROOT)
                self.assertEqual(count, len(NAMES))
                path = private/"candidate.tar.gz"
                self.assertEqual(digest, sha256_file(path))
                with tarfile.open(path) as archive:
                    for member in archive.getmembers():
                        self.assertEqual((member.uid, member.gid, member.mtime, member.uname, member.gname),
                                         (0, 0, 0, "", ""))
                        raw = archive.extractfile(member).read()
                        self.assertNotIn(operator.encode(), raw)
                        self.assertNotIn(str(private).encode(), raw)
            self.assertEqual((root/"作業A/candidate.tar.gz").read_bytes(),
                             (root/"workB/candidate.tar.gz").read_bytes())

    def test_v0706_untracked_workfile_is_not_in_archive_or_manifest(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root/"src").mkdir()
            untracked = root/"src"/"innocent_untracked.rs"
            untracked.write_text("fn innocent() {}\n")
            with patch.object(packer, "git", fake_git_from_tree(fixture_rows())):
                target = root/"out.tar.gz"
                packer.make(root, COMMIT, target, ARCHIVE_ROOT)
            with tarfile.open(target) as archive:
                self.assertNotIn(f"{ARCHIVE_ROOT}/src/{untracked.name}", archive.getnames())
                self.assertNotIn(untracked.name.encode(), archive.extractfile(f"{ARCHIVE_ROOT}/SHA256SUMS").read())
            self.assertTrue(untracked.is_file())

    def test_v0707_detect_gitlink_and_leave_no_candidate(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            with patch.object(packer, "git", fake_git_from_tree(
                    fixture_rows(), f"160000 commit {COMMIT}\tsrc/dependency\0".encode())):
                with self.assertRaisesRegex(ValueError, "submodules"):
                    packer.make(root, COMMIT, root/"out.tar.gz", ARCHIVE_ROOT)
            self.assertEqual(list(root.iterdir()), [])

    def test_v0708_real_local_link_race_yields_one_matching_success(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            target = root/"shared.tar.gz"
            rendezvous = Barrier(2, timeout=5)
            real_link = os.link

            def link_with_barrier(src, dst):
                rendezvous.wait()
                return real_link(src, dst)

            def rows(_, commit):
                return fixture_rows(f"fixture for {commit[0]}\n".encode())

            def worker(commit):
                try:
                    return ("OK", *packer.make(root, commit, target, ARCHIVE_ROOT))
                except ValueError as error:
                    return ("HOLD", str(error))

            with patch.object(packer, "read_tree", rows), patch.object(packer.os, "link", link_with_barrier):
                with ThreadPoolExecutor(max_workers=2) as pool:
                    results = list(pool.map(worker, [COMMIT, "b" * 40]))
            winner, = [r for r in results if r[0] == "OK"]
            self.assertIn(("HOLD", "output already exists"), results)
            self.assertEqual(winner[1], sha256_file(target))
            self.assertEqual(verify(target, winner[1], ARCHIVE_ROOT), len(NAMES))
            self.assertEqual(list(root.iterdir()), [target])

    def test_v0709_git_failure_and_timeout_hide_japanese_local_path(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            label = "/fixture/日本語の非公開作業"
            argv = ["fixture", "--repository", label, "--root", ARCHIVE_ROOT,
                    "--commit", COMMIT, "--output", str(root/"out.tar.gz")]
            failure = subprocess.CalledProcessError(128, ["git", label], stderr=label.encode())
            timeout = subprocess.TimeoutExpired(["git", label], 15, stderr=label.encode())
            for cause, phrase in [(failure, "失敗しました"), (timeout, "時間切れ"), (FileNotFoundError(label), "実行できません")]:
                with self.subTest(cause=type(cause).__name__):
                    out, err = io.StringIO(), io.StringIO()
                    with patch.object(sys, "argv", argv), patch.object(packer.subprocess, "run", side_effect=cause), \
                            redirect_stdout(out), redirect_stderr(err):
                        self.assertEqual(packer.main(), 1)
                    self.assertEqual(out.getvalue(), "")
                    self.assertIn(phrase, err.getvalue())
                    self.assertNotIn(label, err.getvalue())
                    self.assertEqual(list(root.iterdir()), [])
