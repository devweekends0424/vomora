"""Tests use explicitly isolated Git repositories; no app checkout is packaged."""
import hashlib
import os
from pathlib import Path
import subprocess
import sys
import tarfile
import tempfile
import unittest

SCRIPT = Path(__file__).with_name("make_source_candidate.py")
REQUIRED = ("Cargo.toml", "Cargo.lock", "src/main.rs", "README.md",
            "README.en.md", "LICENSE-MIT", "LICENSE-APACHE", "THIRD_PARTY_NOTICES.md")


@unittest.skipUnless(hasattr(os, "getuid"), "POSIX-only private staging")
class CandidateTests(unittest.TestCase):
    def setUp(self):
        scratch = tempfile.TemporaryDirectory()
        self.addCleanup(scratch.cleanup)
        self.scratch = Path(scratch.name)
        self.repo = self.scratch / "repository"
        self.repo.mkdir()
        for name in REQUIRED:
            file = self.repo / name
            file.parent.mkdir(parents=True, exist_ok=True)
            file.write_text('[package]\nlicense = "MIT OR Apache-2.0"\n'
                            if name == "Cargo.toml" else "synthetic public source\n")
        (self.repo / "SHA256SUMS").write_text("old manifest must not be reused\n")
        self.git("init", "-q")
        self.commit = self.save()

    def git(self, *args):
        return subprocess.check_output(
            ["git", "-C", str(self.repo), "-c", "core.hooksPath=/dev/null",
             "-c", "user.name=Fixture", "-c", "user.email=fixture" + "@" + "privacy-fixture.invalid",
             "-c", "commit.gpgSign=false", *args],
            text=True,
            env={**os.environ, "GIT_CONFIG_GLOBAL": os.devnull, "GIT_CONFIG_SYSTEM": os.devnull},
        ).strip()

    def save(self):
        self.git("add", "-A")
        self.git("commit", "-qm", "synthetic candidate")
        return self.git("rev-parse", "HEAD")

    def pack(self, name, commit=None):
        result = subprocess.run(
            [sys.executable, str(SCRIPT), "--repository", str(self.repo),
             "--commit", commit or self.commit, "--output", str(self.scratch / name),
             "--root", "vomora-fixture"],
            capture_output=True, text=True,
        )
        return result

    def test_immutable_whitelist_manifest_and_determinism(self):
        (self.repo / "README.md").write_text("uncommitted local text should not be read")
        for name in ("first.tar.gz", "second.tar.gz"):
            result = self.pack(name)
            self.assertEqual(result.returncode, 0, result.stderr)
        first = self.scratch / "first.tar.gz"
        data = first.read_bytes()
        self.assertEqual(data, (self.scratch / "second.tar.gz").read_bytes())
        self.assertIn(hashlib.sha256(data).hexdigest(), result.stdout)
        with tarfile.open(first, "r:gz") as archive:
            self.assertEqual(set(archive.getnames()), {"vomora-fixture/" + p for p in (*REQUIRED, "SHA256SUMS")})
            self.assertIn(b"synthetic public source", archive.extractfile("vomora-fixture/README.md").read())
            self.assertEqual(len(archive.extractfile("vomora-fixture/SHA256SUMS").read().splitlines()), len(REQUIRED))
        self.assertEqual(self.pack("first.tar.gz").returncode, 1)
        self.assertEqual(data, first.read_bytes())

    def test_no_private_assets_settings_or_links_and_no_partial_output(self):
        for name, linked in [("assets/model.vrm", False), ("src/new.rs", True),
                             ("src/settings.json", False), ("README.md", False)]:
            with self.subTest(name=name, linked=linked):
                self.git("reset", "--hard", self.commit)
                file = self.repo / name
                file.parent.mkdir(parents=True, exist_ok=True)
                if linked:
                    file.symlink_to("main.rs")
                else:
                    file.write_text("private "+ "/" + "Users" + "/somebody/settings")
                trial = self.pack("refused.tar.gz", self.save())
                self.assertEqual(trial.returncode, 1)
                self.assertFalse((self.scratch / "refused.tar.gz").exists())
                self.assertEqual(list(self.scratch.glob(".source-candidate-*")), [])

    def test_requires_a_full_commit_id(self):
        self.assertEqual(self.pack("refused.tar.gz", self.commit[:7]).returncode, 1)
        self.assertFalse((self.scratch / "refused.tar.gz").exists())

    def test_staging_directory_must_be_private_and_not_a_link(self):
        shared = self.scratch / "synthetic-shared"
        shared.mkdir(mode=0o755)
        real = self.scratch / "synthetic-private"
        real.mkdir(mode=0o700)
        linked = self.scratch / "synthetic-link"
        linked.symlink_to(real)
        for directory, expected in [(shared, "must be private"), (linked, "real, existing directory")]:
            destination = directory / "refused.tar.gz"
            result = self.pack(str(destination))
            self.assertEqual(result.returncode, 1)
            self.assertIn(expected, result.stderr)
            self.assertFalse(destination.exists())


if __name__ == "__main__":
    unittest.main()
