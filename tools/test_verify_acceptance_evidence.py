import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

from verify_acceptance_evidence import evaluate, sandbox_settings_check


def candidate(commit="a" * 40, digest="1" * 64):
    return {"commit": commit, "build_id": commit, "executable_sha256": digest, "source_tree": "clean"}


def receipt(identity, tier="physical_output_observed"):
    return {"candidate": identity, "tier": tier, "result": "pass",
            "output_observed": True, "settings_unchanged": True}


class AcceptanceEvidence(unittest.TestCase):
    def test_v0632_wrong_build_bad_digest_and_dirty_evidence_are_held(self):
        expected = candidate()
        self.assertEqual(evaluate(expected, receipt(candidate("b" * 40))), "different_build_or_executable")
        self.assertEqual(evaluate(expected, receipt(candidate(digest="2" * 64))), "different_build_or_executable")
        dirty = {**expected, "source_tree": "dirty"}
        self.assertEqual(evaluate(expected, receipt(dirty)), "receipt_identity_unverified")
        self.assertEqual(evaluate(dirty, receipt(expected)), "candidate_identity_unverified")
        self.assertEqual(evaluate(expected, receipt(expected)), "physical_receipt_consistent")

    def test_v0633_mock_tiers_hold_even_with_claimed_output(self):
        expected = candidate()
        for tier, hold in [("source_check", "source_only"), ("synthetic_audio", "synthetic_audio_only"),
                           ("app_without_output", "app_no_output")]:
            self.assertEqual(evaluate(expected, receipt(expected, tier)), hold)
        no_output = {**receipt(expected), "output_observed": False}
        self.assertEqual(evaluate(expected, no_output), "physical_observation_unrecorded")
        with tempfile.TemporaryDirectory() as d:
            candidate_file, mock_file = [Path(d) / f"private-{i}.json" for i in range(2)]
            candidate_file.write_text(json.dumps(expected))
            mock_file.write_text(json.dumps(receipt(expected, "synthetic_audio")))
            run = subprocess.run(
                [sys.executable, "-B", str(Path(__file__).with_name("verify_acceptance_evidence.py")),
                 "--candidate", str(candidate_file), str(mock_file)],
                capture_output=True, text=True, timeout=10,
            )
            self.assertEqual(run.returncode, 1)
            self.assertNotIn("private-", run.stdout + run.stderr)
            self.assertEqual(json.loads(run.stdout)["items"][0]["status"], "hold")

    def test_v0755_synthetic_avi_does_not_imply_camera_or_receiver(self):
        expected = candidate()
        synthetic = dict(receipt(expected, "synthetic_avi"), camera_observed=True,
                         receiver_video_observed=True)
        self.assertEqual(evaluate(expected, synthetic), "synthetic_avi_frames_only")

    def test_v0634_only_disposable_copy_can_be_changed_and_restored(self):
        with tempfile.TemporaryDirectory() as d:
            root = Path(d)
            source, scratch = root / "synthetic-settings.json", root / "scratch"
            scratch.mkdir()
            source.write_bytes(b'{"mode":"default","pitch":2}')
            file_before = source.stat()
            original = source.read_bytes()

            def scenario(copy):
                before = copy.read_bytes()
                copy.write_bytes(b'{"mode":"fixture","pitch":-1}')
                before_restore = json.loads(copy.read_bytes())
                self.assertEqual(before_restore["mode"], "fixture")
                copy.write_bytes(before)
                return "synthetic"

            result = sandbox_settings_check(source, scratch, scenario)
            self.assertEqual(result, {"result": "synthetic", "original_bytes_unchanged": True,
                                     "original_file_not_replaced": True, "fixture_bytes_unchanged": True})
            self.assertEqual(source.read_bytes(), original)
            self.assertEqual((source.stat().st_ino, source.stat().st_mtime_ns),
                             (file_before.st_ino, file_before.st_mtime_ns))
            self.assertEqual(evaluate(candidate(), {**receipt(candidate()), "settings_unchanged": False}),
                             "settings_restore_unverified")


if __name__ == "__main__":
    unittest.main()
