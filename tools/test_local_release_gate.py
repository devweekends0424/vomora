"""Exercise the real CLI with only isolated local fixtures."""
import hashlib
import json
from pathlib import Path
import plistlib
import subprocess
import sys
import tempfile
import unittest

import local_release_gate as gate
import privacy_export
import test_verify_app_provenance as provenance_fixture

TOOLS = Path(__file__).resolve().parent


class LocalGateFixture(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.base = Path(tmp.name).resolve()
        self.repo = self.base / "repo"
        self.scratch = self.base / "scratch"
        self.repo.mkdir(mode=0o700)
        self.scratch.mkdir(mode=0o700)
        self.git("init", "-q", "--template=")
        for name in privacy_export.REQUIRED:
            path = self.repo / name
            path.parent.mkdir(exist_ok=True, parents=True)
            path.write_text("synthetic approved text\n")
        (self.repo / "Cargo.toml").write_text('[package]\nlicense = "MIT OR Apache-2.0"\n')
        tests = gate.TESTS + gate.TEST_DEPENDENCIES
        names = set(module.__name__ for module in gate.MODULES) | set(tests) | {"local_release_gate"}
        (self.repo / "tools").mkdir()
        for name in names:
            file = name + ".py"
            if name in ("test_make_source_candidate", "test_privacy_export"):
                # These real suites intentionally contain privacy-negative fixtures.
                # Use benign stand-ins only in the positive synthetic Git tree.
                (self.repo / "tools" / file).write_text(
                    "import unittest\nclass Fixture(unittest.TestCase):\n"
                    "    def test_smoke(self): self.assertTrue(True)\n")
            else:
                (self.repo / "tools" / file).write_bytes((TOOLS / file).read_bytes())
        self.commit = self.save()

    def git(self, *args):
        return gate.git(self.repo, *args).decode().strip()

    def save(self):
        self.git("add", ".")
        self.git("-c", "user.name=Synthetic Fixture", "-c", "user.email=fixture@invalid",
                 "-c", "commit.gpgsign=false", "commit", "-qm", "fixture")
        return self.git("rev-parse", "HEAD")

    def run_gate(self, mode="preflight", *flags, commit=None):
        proc = subprocess.run(
            [sys.executable, "-B", str(TOOLS / "local_release_gate.py"),
             "--mode", mode, "--repository", str(self.repo), "--commit", commit or self.commit,
             "--scratch", str(self.scratch), *map(str, flags)], check=False,
            capture_output=True, text=True, timeout=120,
        )
        self.assertEqual(proc.stderr, "")
        self.assertNotIn(str(self.base), proc.stdout)
        report = json.loads(proc.stdout)
        self.assertIs(report["publication_approved"], False)
        return proc.returncode, report

    def test_preflight_is_not_artifact_or_native_acceptance(self):
        rc, report = self.run_gate()
        self.assertEqual(rc, 0, report)
        self.assertEqual(report["state"], "PREFLIGHT_PASS")
        self.assertEqual(report["same_build_identity"], "NOT_RUN")
        self.assertEqual(report["native_acceptance"], "NOT_EVALUATED")
        self.assertGreaterEqual(report["python_tests_run"], len(gate.TESTS))

    def test_privacy_hold_does_not_leak_and_regressions_still_run(self):
        value = "INERT" + "-FIXTURE-BLOCKED"
        (self.repo / "docs").mkdir()
        (self.repo / "docs/sample.json").write_text(json.dumps({"password": value}))
        self.commit = self.save()
        rc, report = self.run_gate()
        self.assertEqual(rc, 1, report)
        self.assertIn("privacy_findings", report["reason_codes"])
        self.assertEqual(report["python_regressions"], "PASS")
        self.assertNotIn(value, json.dumps(report))

    def test_committed_regression_failure_blocks_preflight(self):
        path = self.repo / "tools/test_archive_privacy.py"
        path.write_text(path.read_text() + "\nclass Broken(unittest.TestCase):\n"
                        "    def test_inert_failure(self): self.assertTrue(False)\n")
        self.commit = self.save()
        rc, report = self.run_gate()
        self.assertEqual(rc, 1, report)
        self.assertIn("python_regression_failed", report["reason_codes"])

    def test_dirty_and_old_commit_are_rejected(self):
        old = self.commit
        (self.repo / "README.md").write_text("revised fixture")
        rc, report = self.run_gate()
        self.assertEqual(rc, 1)
        self.assertIn("worktree_not_clean_at_selected_commit", report["reason_codes"])
        self.commit = self.save()
        rc, report = self.run_gate(commit=old)
        self.assertEqual(rc, 1)
        self.assertIn("worktree_not_clean_at_selected_commit", report["reason_codes"])

    def test_candidate_requires_independent_pins(self):
        rc, report = self.run_gate("candidate")
        self.assertEqual(rc, 1)
        self.assertIn("missing_independent_bundle_evidence", report["reason_codes"])

    def test_candidate_identity_pass_then_tampered_executable_holds(self):
        fixture = provenance_fixture.BundleFixture()
        fixture.setUp()
        self.addCleanup(fixture.doCleanups)
        fixture.commit = self.commit
        fixture.record["git_commit"] = self.commit
        fixture.record["build_id"] = self.commit
        fixture.record["cargo_lock_sha256"] = hashlib.sha256(
            (self.repo / "Cargo.lock").read_bytes()).hexdigest()
        fixture.info_json["build_context"]["build_id"] = self.commit
        meta = plistlib.loads(fixture.metadata.read_bytes())
        meta["CFBundleIdentifier"] = "org.example.synthetic"
        fixture.metadata.write_bytes(plistlib.dumps(meta))
        fixture.sync()
        for old, name in ((fixture.final, "FINAL.json"), (fixture.manifest, "signed-bundle.sha256"),
                          (fixture.info, "signed-build-info.json")):
            old.rename(fixture.base / name)
        pin = provenance_fixture.sha(fixture.base / "FINAL.json")
        flags = ("--app", fixture.app, "--evidence-dir", fixture.base,
                 "--expected-final-receipt-sha256", pin,
                 "--expected-bundle-id", "org.example.synthetic")
        rc, report = self.run_gate("candidate", *flags)
        self.assertEqual(rc, 0, report)
        self.assertEqual(report["same_build_identity"], "PASS")
        self.assertEqual(report["code_signature"], "NOT_EVALUATED")
        fixture.binary.write_bytes(b"other synthetic bytes")
        rc, report = self.run_gate("candidate", *flags)
        self.assertEqual(rc, 1, report)
        self.assertIn("bundle_evidence_invalid_or_stale", report["reason_codes"])


if __name__ == "__main__":
    unittest.main()
