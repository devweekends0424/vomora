"""Fault-injection using synthetic source rows, without a Git repository."""
from contextlib import redirect_stderr, redirect_stdout
import io
from pathlib import Path
import sys
import tempfile
import unittest
from unittest.mock import patch

import make_source_candidate as packer
from verify_source_release import sha256_file, verify

ROOT = "fixture"
COMMIT = "a" * 40


class StagingInterruptTests(unittest.TestCase):
    def test_v0704_no_output_or_success_receipt_on_interrupt_or_failed_link(self):
        names = ("Cargo.toml", "Cargo.lock", "src/main.rs", "README.md", "README.en.md",
                 "LICENSE-MIT", "LICENSE-APACHE", "THIRD_PARTY_NOTICES.md")

        def source_rows(*_):
            return [(name, 0o644, b'[package]\nlicense = "MIT OR Apache-2.0"\n'
                     if name == "Cargo.toml" else b"synthetic public source\n")
                    for name in names]

        with tempfile.TemporaryDirectory() as temp_dir:
            root = Path(temp_dir)
            for hook, error, rc in [("tarfile.TarFile.addfile", KeyboardInterrupt(), 130),
                                    ("os.link", OSError("injected staging link failure"), 1)]:
                with self.subTest(hook=hook):
                    output = root / f"candidate-{rc}.tar.gz"
                    argv = ["fixture", "--repository", str(root), "--root", ROOT,
                            "--commit", COMMIT, "--output", str(output)]
                    with patch.object(sys, "argv", argv), patch.object(packer, "read_tree", source_rows):
                        stdout, stderr = io.StringIO(), io.StringIO()
                        with patch(f"make_source_candidate.{hook}", side_effect=error), \
                                redirect_stdout(stdout), redirect_stderr(stderr):
                            self.assertEqual(packer.main(), rc)
                        self.assertEqual(stdout.getvalue(), "")
                        self.assertFalse(output.exists())
                        self.assertEqual(list(root.glob(".source-candidate-*")), [])
                        with redirect_stdout(stdout), redirect_stderr(stderr):
                            self.assertEqual(packer.main(), 0)
                        expected = sha256_file(output)
                        self.assertIn(f"archive_sha256={expected}", stdout.getvalue())
                        self.assertEqual(verify(output, expected, ROOT), len(names))
