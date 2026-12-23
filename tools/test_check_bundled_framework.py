import pathlib
import shutil
import subprocess
import sys
import tempfile
import unittest

from check_bundled_framework import compare, compare_phases, inventory, summarize


class FrameworkTests(unittest.TestCase):
    def make(self, parent):
        vetted = parent / "input"
        bundle = vetted / "Versions" / "A"
        bundle.mkdir(parents=True)
        (bundle / "mock").write_text("synthetic version")
        (bundle / "mock").chmod(0o700)
        (vetted / "Versions" / "Current").symlink_to("A")
        (vetted / "mock").symlink_to("Versions/Current/mock")
        staged = parent / "staging"
        shutil.copytree(vetted, staged, symlinks=True)
        return vetted, staged

    def test_exact_tree_with_internal_symlinks(self):
        with tempfile.TemporaryDirectory() as tmp:
            vetted, staged = self.make(pathlib.Path(tmp))
            receipt = compare(vetted, staged, None)
            self.assertEqual(compare(vetted, staged, receipt["framework_tree_sha256"]), receipt)
            with self.assertRaisesRegex(ValueError, "independent receipt"):
                compare(vetted, staged, "0"*64)
            with self.assertRaisesRegex(ValueError, "distinct"):
                compare(vetted, vetted, None)

    def test_changed_binary_mode_and_external_link_fail(self):
        with tempfile.TemporaryDirectory() as tmp:
            parent = pathlib.Path(tmp)
            vetted, staged = self.make(parent)
            (staged / "Versions" / "A" / "mock").chmod(0o600)
            with self.assertRaisesRegex(ValueError, "differs"):
                compare(vetted, staged, None)
            (parent / "outside").write_text("unused fixture")
            (staged / "mock").unlink()
            (staged / "mock").symlink_to("../outside")
            with self.assertRaisesRegex(ValueError, "escapes"):
                compare(vetted, staged, None)


    def test_verify_existing_tree_requires_an_independent_digest(self):
        verifier = pathlib.Path(__file__).with_name("check_bundled_framework.py")
        with tempfile.TemporaryDirectory() as tmp:
            vetted, staged = self.make(pathlib.Path(tmp))
            digest = compare(vetted, staged, None)["framework_tree_sha256"]
            cmd = [sys.executable, str(verifier), str(staged)]
            missing = subprocess.run(cmd, capture_output=True, text=True)
            self.assertNotEqual(missing.returncode, 0)
            self.assertIn("requires an independently recorded", missing.stderr)
            good = subprocess.run(cmd + ["--expected-sha256", digest], capture_output=True, text=True)
            self.assertEqual(good.returncode, 0, good.stderr)
            self.assertIn(digest, good.stdout)
            bad_shape = subprocess.run(cmd + ["--expected-sha256", "NOT-A-DIGEST"],
                                       capture_output=True, text=True)
            self.assertEqual(bad_shape.returncode, 1)
            self.assertIn("full lowercase digest", bad_shape.stderr)
            (staged / "Versions" / "A" / "mock").write_text("different post-sign bytes")
            changed = subprocess.run(cmd + ["--expected-sha256", digest], capture_output=True, text=True)
            self.assertEqual(changed.returncode, 1)
            self.assertIn("differs from the independent receipt", changed.stderr)

    def test_v0729_local_match_has_no_provenance_of_distribution_origin(self):
        with tempfile.TemporaryDirectory() as tmp:
            vetted, staged = self.make(pathlib.Path(tmp))
            receipt = compare(vetted, staged, None)
            match = compare(vetted, staged, receipt["framework_tree_sha256"])
            self.assertEqual(match["scope"], "local_tree_bytes_only")
            self.assertEqual(match["distribution_origin"], "not_verified")

    def test_v0730_two_phases_do_not_require_same_synthetic_bytes(self):
        with tempfile.TemporaryDirectory() as tmp:
            before, after = self.make(pathlib.Path(tmp))
            (after / "Versions/A/fixture-signature-note").write_text("inert phase label only")
            digests = [summarize(inventory(path), None)["framework_tree_sha256"]
                       for path in (before, after)]
            result = compare_phases(before, after, *digests, "arm64", ["arm64"])
            self.assertNotEqual(result["pre_sign_framework_tree_sha256"],
                                result["post_sign_framework_tree_sha256"])
            self.assertEqual(result["code_signature"], "not_verified")
            with self.assertRaisesRegex(ValueError, "independent receipt"):
                compare_phases(before, after, digests[0], digests[0], "arm64", ["arm64"])

    def test_v0731_architecture_evidence_must_cover_requested_app(self):
        with tempfile.TemporaryDirectory() as tmp:
            before, after = self.make(pathlib.Path(tmp))
            digest = summarize(inventory(before), None)["framework_tree_sha256"]
            with self.assertRaisesRegex(ValueError, "does not cover"):
                compare_phases(before, after, digest, digest, "arm64", ["x86_64"])
            result = compare_phases(before, after, digest, digest, "arm64", ["x86_64","arm64"])
            self.assertEqual(result["framework_architectures_declared"], ["arm64","x86_64"])
            self.assertEqual(result["distribution_origin"], "not_verified")
