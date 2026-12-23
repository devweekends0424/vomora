import os
from pathlib import Path
import tempfile
import time
import unittest
from unittest.mock import patch

from release_build_scratch import (
    RETIRED, capacity_report, create, inspect, inspect_identity, retirement_candidate,
    scratch_claim, target_identity,
)
from test_release_build_scratch import cli


class ScratchGuardTests(unittest.TestCase):
    def test_v0792_active_owner_refuses_apply_before_any_removal(self):
        with tempfile.TemporaryDirectory() as folder:
            with patch("tempfile.tempdir", folder), patch.dict(os.environ, {"TMPDIR": folder}):
                target = create()
                witness = target / "fixture.txt"
                witness.write_bytes(b"retain")
                with scratch_claim(target):
                    result = cli("cleanup", str(target), "--apply")
                    self.assertEqual(result.returncode, 1)
                    self.assertIn("scratch is busy", result.stderr)
                    self.assertEqual(witness.read_bytes(), b"retain")

    def test_v0794_requires_explicit_owned_retirement_not_directory_age(self):
        with tempfile.TemporaryDirectory() as folder:
            with patch("tempfile.tempdir", folder), patch.dict(os.environ, {"TMPDIR": folder}):
                target = create()
                now = time.time()
                os.utime(target, (now - 900_000, now - 900_000))
                self.assertEqual(retirement_candidate(target, now, 3600), "not_retired")
                self.assertEqual(cli("retire", str(target)).returncode, 0)
                self.assertEqual(retirement_candidate(target, now, 3600), "retired_recently")
                retired = target.parent / RETIRED
                os.utime(retired, (now - 5000, now - 5000))
                self.assertEqual(retirement_candidate(target, now, 3600), "review_candidate_only")
                self.assertTrue(target.exists())
                unrelated = Path(folder) / "other-project" / "target"
                unrelated.mkdir(parents=True)
                with self.assertRaises(ValueError):
                    retirement_candidate(unrelated, now, 3600)


    def test_v0795_logical_size_never_becomes_claimed_reclaim(self):
        self.assertEqual(capacity_report(8000)["free_bytes_delta_observed"], None)
        report = capacity_report(8000, (4, 200), (4, 220))
        self.assertEqual(report["free_bytes_delta_observed"], 20)
        self.assertIsNone(report["reclaimed_bytes_attributable"])
        self.assertIsNone(capacity_report(8000, (4, 200), (5, 220))["free_bytes_delta_observed"])

    def test_v0796_wrong_pinned_device_rejects_same_named_target(self):
        with tempfile.TemporaryDirectory() as folder:
            with patch("tempfile.tempdir", folder), patch.dict(os.environ, {"TMPDIR": folder}):
                target = create()
                st = target.stat()
                wrong = f"{st.st_dev + 1}:{st.st_ino}"
                with self.assertRaisesRegex(ValueError, "pinned target"):
                    inspect_identity(target, wrong)
                report = cli("cleanup", str(target), "--apply", "--expect-target-id", wrong,
                             "--outputs-preserved")
                self.assertEqual(report.returncode, 1)
                self.assertTrue(target.exists())

    def test_v0797_category_bytes_reconcile(self):
        with tempfile.TemporaryDirectory() as folder:
            with patch("tempfile.tempdir", folder):
                target = create()
                for name, data in [("debug/deps/a", b"abc"), ("debug/incremental/b", b"12345"),
                                   ("release/build/c", b"12"), ("debug/.fingerprint/d", b"x"),
                                   ("release/application", b"12")]:
                    child = target / name
                    child.parent.mkdir(parents=True, exist_ok=True)
                    child.write_bytes(data)
                _, _, count, categories = inspect(target)
                self.assertEqual(count, 5)
                self.assertEqual(sum(categories.values()), 13)
                self.assertEqual(categories, {"dependencies": 3, "incremental": 5, "build_scripts": 2,
                                              "fingerprints": 1, "other": 2})

    def test_v0798_apply_refuses_unconfirmed_outputs(self):
        with tempfile.TemporaryDirectory() as folder:
            with patch("tempfile.tempdir", folder), patch.dict(os.environ, {"TMPDIR": folder}):
                target = create()
                self.assertEqual(cli("cleanup", str(target)).returncode, 0)
                result = cli("cleanup", str(target), "--apply", "--expect-target-id",
                             target_identity(target.stat()))
                self.assertIn("preserve and verify outputs", result.stderr)
                self.assertEqual(result.returncode, 1)
                self.assertTrue(target.exists())

    def test_v0799_archive_and_avatar_in_scratch_still_require_protection(self):
        with tempfile.TemporaryDirectory() as folder:
            with patch("tempfile.tempdir", folder):
                target = create()
                sibling = Path(folder) / "synthetic-sibling"
                sibling.mkdir()
                for name in ("ユキ.VRM", "checkpoint.gguf", "out.tar.gz", "clip.mp4"):
                    external = sibling / name
                    local = target / name
                    external.write_bytes(b"separate copy")
                    local.write_bytes(b"keep unknown")
                    with self.assertRaisesRegex(ValueError, "preserve it separately"):
                        inspect(target)
                    self.assertEqual(local.read_bytes(), b"keep unknown")
                    self.assertEqual(external.read_bytes(), b"separate copy")
                    local.unlink()  # only our disposable fixture, not through cleanup tool
