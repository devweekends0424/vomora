"""Build receipt tests use a fake Cargo command, not a compiled app."""
import contextlib
from contextlib import nullcontext
import io
import json
from pathlib import Path
import sys
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import patch

import build_receipt
from release_build_scratch import require_capacity


class BuildReceiptTests(unittest.TestCase):
    def run_receipt(self, *args, provide_binary=True, dirty_after=False, injected=None, ticks=None, free_bytes=9 * 1024**3):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            (root / "Cargo.lock").write_text("fixture")
            target = root / "target"
            calls = []
            stdout, stderr = io.StringIO(), io.StringIO()

            def command(*argv):
                if dirty_after and calls and argv[:2] == ("git", "status"):
                    return " M Cargo.lock"
                return {
                    ("git", "status", "--porcelain", "--untracked-files=all"): "",
                    ("git", "rev-parse", "HEAD"): "a" * 40,
                    ("cargo", "-V"): "cargo 1.100.1",
                    ("rustc", "-Vv"): "rustc 1.100.1",
                }[argv]

            def execute(cmd, **kwargs):
                calls.append(cmd)
                if injected is not None:
                    raise injected
                if "--embed-commit" in args:
                    self.assertEqual(kwargs["env"]["AIVTUBER_BUILD_ID"], "a" * 40)
                self.assertIs(kwargs["stdout"], stderr)
                if provide_binary:
                    binary = target / "release" / (
                        "aivtuber.exe" if build_receipt.os.name == "nt" else "aivtuber"
                    )
                    binary.parent.mkdir(parents=True)
                    binary.write_bytes(b"synthetic")
                return SimpleNamespace(returncode=0)

            with (patch.object(sys, "argv", ["build_receipt.py", *args]),
                  patch.object(build_receipt, "ROOT", root),
                  patch.object(build_receipt, "output", command),
                  patch.object(build_receipt, "create", return_value=target),
                  patch.object(build_receipt, "require_capacity",
                               side_effect=lambda path, limit: self.synthetic_capacity(path, limit, free_bytes)),
                  patch.object(build_receipt, "scratch_claim", return_value=nullcontext()),
                  patch.object(build_receipt.subprocess, "run", side_effect=execute),
                  patch.object(build_receipt.time, "monotonic_ns",
                               side_effect=ticks or range(0, 100_000_000, 1_000_000)),
                  contextlib.redirect_stdout(stdout), contextlib.redirect_stderr(stderr)):
                code = build_receipt.main()
            return code, json.loads(stdout.getvalue()), calls

    @staticmethod
    def synthetic_capacity(path, limit, measured):
        return require_capacity(path, limit, measure=lambda _: measured)

    def test_v0796_custom_target_identity_hold_precedes_cargo(self):
        with patch.object(build_receipt, "inspect_identity", side_effect=ValueError("different volume")):
            code, receipt, calls = self.run_receipt(
                "--mode", "build", "--release", "--scratch-target", "fixture", "--expect-target-id", "1:2")
        self.assertEqual(code, 1)
        self.assertEqual(calls, [])
        self.assertEqual(receipt["execution"], "scratch_identity_hold")

    def test_v0793_low_capacity_holds_before_fake_cargo_call(self):
        code, receipt, calls = self.run_receipt("--mode", "build", "--release", free_bytes=1024)
        self.assertEqual(code, 1)
        self.assertEqual(calls, [])
        self.assertEqual(receipt["execution"], "scratch_capacity_hold")
        self.assertIsNone(receipt["timings_ms"]["cargo_ms"])

    def test_release_records_artifact_digest(self):
        code, receipt, calls = self.run_receipt("--mode", "build", "--release")
        self.assertEqual(code, 0)
        self.assertEqual(calls, [["cargo", "build", "--locked", "--offline", "--release"]])
        self.assertEqual(receipt["execution"], "completed")
        self.assertEqual(len(receipt["binary_sha256"]), 64)

    def test_build_with_no_native_artifact_does_not_pass(self):
        code, receipt, _ = self.run_receipt("--mode", "build", "--release", provide_binary=False)
        self.assertEqual(code, 1)
        self.assertEqual(receipt["execution"], "artifact_missing")
        self.assertNotIn("binary_sha256", receipt)

    def test_probe_does_not_build(self):
        code, receipt, calls = self.run_receipt("--mode", "build", "--release", "--probe")
        self.assertEqual(code, 0)
        self.assertEqual(receipt["execution"], "not_run")
        self.assertEqual(calls, [])

    def test_clean_build_identity_is_explicit_and_source_change_fails(self):
        code, receipt, _ = self.run_receipt("--mode", "build", "--release", "--embed-commit")
        self.assertEqual(code, 0)
        self.assertEqual(receipt["source_tree"], "clean")
        self.assertEqual(receipt["build_id"], "a" * 40)
        code, receipt, _ = self.run_receipt("--mode", "build", "--release", "--embed-commit", dirty_after=True)
        self.assertEqual(code, 1)
        self.assertEqual(receipt["execution"], "source_changed")
        self.assertEqual(receipt["source_tree"], "dirty_or_changed")
        self.assertNotIn("binary_sha256", receipt)

    def test_v0720_declared_cache_is_separate_from_preparation_cargo_and_verification(self):
        cold = self.run_receipt("--mode", "build", "--release", "--dependency-cache", "cold",
                                ticks=[0, 3_000_000, 3_000_000, 103_000_000, 103_000_000, 107_000_000])[1]
        warm = self.run_receipt("--mode", "build", "--release", "--dependency-cache", "warm",
                                ticks=[0, 3_000_000, 3_000_000, 23_000_000, 23_000_000, 27_000_000])[1]
        self.assertEqual(cold["timings_ms"], {"preparation_ms": 3, "cargo_ms": 100, "verification_ms": 4})
        self.assertEqual(warm["timings_ms"], {"preparation_ms": 3, "cargo_ms": 20, "verification_ms": 4})
        self.assertEqual(cold["dependency_cache"], {"declared": "cold", "observed": False})
        self.assertEqual(warm["dependency_cache"], {"declared": "warm", "observed": False})

    def test_v0721_interrupted_or_launch_failure_keeps_non_success_receipt(self):
        for error, code, state in [(KeyboardInterrupt(), 130, "interrupted"),
                                   (OSError("synthetic"), 1, "cargo_launch_failed")]:
            rc, receipt, _ = self.run_receipt("--mode", "build", "--release", injected=error)
            self.assertEqual(rc, code)
            self.assertEqual(receipt["execution"], state)
            self.assertNotIn("binary_sha256", receipt)
            self.assertIsNone(receipt["timings_ms"]["verification_ms"])
