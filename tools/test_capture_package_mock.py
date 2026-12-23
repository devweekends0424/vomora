"""Packaging receipt tests that never launch a provider, desktop or device."""
import hashlib
import json
import subprocess
from types import SimpleNamespace
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch

from capture_package_mock import CaptureFailure, capture, invoke
from package_input_manifest import inputs, prepare
from test_package_input_manifest import build


class CaptureTests(unittest.TestCase):
    def staged_fixture(self, folder):
        binary = Path(folder) / "staged.bin"
        binary.write_bytes(b"offline staging fixture")
        receipt = build()
        receipt["binary_sha256"] = hashlib.sha256(binary.read_bytes()).hexdigest()
        return binary, receipt

    def sample_outputs(self, receipt):
        return {
            "--build-info-json": {"build_context": {"build_id": receipt["git_commit"], "target_os": "macos"}},
            "--harness-motion-replay": {"passed": True},
            "--harness-conversation-replay": {"passed": True, "plays_audio": False,
                                              "uses_real_provider": False, "measures_wall_clock_latency": False},
            "--harness-irodori-probe-replay": {"passed": True, "creates_processes": False, "uses_network": False},
        }

    def test_release_flags_are_exact_and_path_free(self):
        receipt = build()
        receipt["features"] = ["macos-camera", "candle", "syphon"]
        receipt["command"] += ["--release", "--all-features", "--config",
                               "profile.release.package.aivtuber.opt-level=1",
                               "--bin", "aivtuber", "--jobs", "7"]
        result = inputs(receipt)
        self.assertEqual((result["profile"], result["feature_selection"], result["aivtuber_release_opt_level"],
                          result["binary_target"], result["cargo_jobs"]), ("release", "all", 1, "aivtuber", 7))
        direct = dict(receipt, command=["cargo", "+stable", "--config",
                      "profile.release.package.aivtuber.opt-level=1", "build",
                      "--locked", "--offline", "--release", "--all-features",
                      "--bin", "aivtuber", "--jobs", "7"],
                      build_id=receipt["git_commit"], build_namespace="dev", cargo_incremental=0)
        config = inputs(direct)
        self.assertEqual(config["rustup_toolchain"], "stable")
        self.assertFalse(config["cargo_incremental"])
        self.assertEqual(config["build_id"], receipt["git_commit"])
        self.assertEqual(config["build_namespace"], "dev")
        with self.assertRaises(ValueError):
            inputs(dict(direct, build_id="e" * 40))
        with self.assertRaises(ValueError):
            inputs(dict(receipt, features=["syphon"]))
        with self.assertRaises(ValueError):
            inputs(dict(receipt, command=receipt["command"] + ["--config", "/tmp/private-config"]))

    def test_same_binary_mock_evidence_is_required_and_verified(self):
        with TemporaryDirectory() as folder:
            binary, receipt = self.staged_fixture(folder)
            answers = self.sample_outputs(receipt)
            with patch("capture_package_mock.invoke", side_effect=lambda _, flag: answers[flag]):
                raw, mock = capture(receipt, binary)
            evidence = Path(folder) / "replays.json"
            evidence.write_bytes(raw)
            with self.assertRaisesRegex(ValueError, "requires its raw evidence"):
                prepare(receipt, mock)
            result = prepare(receipt, mock, evidence)
            self.assertEqual(result["synthetic_evidence"]["status"], "checked_packaged_cli_mock_pass")
            self.assertEqual(result["pre_sign_binary_sha256"], receipt["binary_sha256"])
            evidence.write_bytes(raw + b"\n")
            with self.assertRaisesRegex(ValueError, "hash does not match"):
                prepare(receipt, mock, evidence)
            changed = json.loads(raw)
            changed["runs"]["conversation-replay"]["plays_audio"] = True
            mutated = json.dumps(changed).encode()
            evidence.write_bytes(mutated)
            with self.assertRaisesRegex(ValueError, "not isolated"):
                prepare(receipt, dict(mock, evidence_sha256=hashlib.sha256(mutated).hexdigest()), evidence)

    def test_stale_build_id_and_changed_binary_reject(self):
        with TemporaryDirectory() as folder:
            binary, receipt = self.staged_fixture(folder)
            answers = self.sample_outputs(receipt)
            answers["--build-info-json"]["build_context"]["build_id"] = "e" * 40
            with patch("capture_package_mock.invoke", side_effect=lambda _, flag: answers[flag]) as call:
                with self.assertRaisesRegex(ValueError, "compiled build ID"):
                    capture(receipt, binary)
                self.assertEqual(call.call_count, 1)
            binary.write_bytes(b"replacement")
            with patch("capture_package_mock.invoke") as call:
                with self.assertRaisesRegex(ValueError, "digest"):
                    capture(receipt, binary)
                call.assert_not_called()

    def test_v0727_replaced_staged_file_mid_capture_cannot_produce_a_receipt(self):
        with TemporaryDirectory() as folder:
            binary, receipt = self.staged_fixture(folder)
            answers = self.sample_outputs(receipt)
            identical = binary.read_bytes()

            def replay(_, flag):
                other = binary.with_suffix(".alternate")
                other.write_bytes(identical)
                other.replace(binary)  # Same bytes are not the same staged file.
                return answers[flag]

            with patch("capture_package_mock.invoke", side_effect=replay) as call:
                with self.assertRaises(CaptureFailure) as raised:
                    capture(receipt, binary)
                self.assertEqual(raised.exception.code, "artifact_changed")
                self.assertEqual(call.call_count, 1)

    def test_v0728_distinct_failure_codes_with_no_raw_output(self):
        with TemporaryDirectory() as folder:
            binary, _ = self.staged_fixture(folder)
            fake = b"synthetic private output"
            cases = [
                (subprocess.TimeoutExpired("fixture", 20, output=fake), "cli_timeout"),
                (OSError("synthetic private path"), "cli_launch_failed"),
                (SimpleNamespace(returncode=3, stdout=fake, stderr=fake), "cli_exit_nonzero"),
                (SimpleNamespace(returncode=0, stdout=fake, stderr=b""), "cli_output_invalid"),
            ]
            for outcome, code in cases:
                with patch("capture_package_mock.subprocess.run",
                           side_effect=outcome if isinstance(outcome, Exception) else None,
                           return_value=outcome):
                    with self.assertRaises(CaptureFailure) as raised:
                        invoke(binary, "--fixture")
                    self.assertEqual(raised.exception.code, code)
                    self.assertNotIn("private", str(raised.exception))

    def test_v0726_synthetic_capture_does_not_copy_environment_fields(self):
        with TemporaryDirectory() as folder:
            binary, receipt = self.staged_fixture(folder)
            answers = self.sample_outputs(receipt)
            answers["--build-info-json"]["build_context"]["target_os"] = "hidden-host.fixture"
            answers["--harness-motion-replay"]["host"] = "hidden-auth-value.fixture"
            with patch("capture_package_mock.invoke", side_effect=lambda _, flag: answers[flag]):
                raw, _ = capture(receipt, binary)
            self.assertNotIn(b"hidden-", raw)
