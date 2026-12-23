import gzip
import json
from pathlib import Path
import tempfile
import subprocess
import sys
import unittest

from verify_snapshot_build import bounded_output, measurement_status, read_snapshot, verify_snapshot

EXPECTED = dict(build_id="candidate-xyz", version="0.2.2", target_os="macos",
                target_arch="aarch64", snapshot_version=21)


def fixture():
    return dict(snapshot_version=21, generated_at_unix_ms=1,
                build_context=dict(build_id=EXPECTED["build_id"],
                                   application_version=EXPECTED["version"],
                                   target_os="macos", target_arch="aarch64"),
                current_runtime_observation={})


class SnapshotBuildTests(unittest.TestCase):
    def test_exact_context_and_gzip(self):
        with tempfile.TemporaryDirectory() as temporary:
            path = Path(temporary) / "candidate.json.gz"
            path.write_bytes(gzip.compress(json.dumps(fixture()).encode()))
            verify_snapshot(read_snapshot(path), **EXPECTED)

    def test_same_version_but_other_or_missing_build_id_is_rejected(self):
        for value in ("older-candidate", None):
            report = fixture()
            report["build_context"]["build_id"] = value
            with self.assertRaisesRegex(ValueError, "mismatch: build_id"):
                verify_snapshot(report, **EXPECTED)

    def test_schema_runtime_observation_and_symlink_are_required(self):
        report = fixture()
        report["snapshot_version"] = True
        with self.assertRaisesRegex(ValueError, "schema"):
            verify_snapshot(report, **EXPECTED)
        report = fixture()
        del report["current_runtime_observation"]
        with self.assertRaisesRegex(ValueError, "runtime"):
            verify_snapshot(report, **EXPECTED)
        with tempfile.TemporaryDirectory() as temporary:
            target = Path(temporary) / "target.json"
            target.write_text(json.dumps(fixture()))
            link = Path(temporary) / "link.json"
            link.symlink_to(target)
            with self.assertRaisesRegex(ValueError, "non-symlink"):
                read_snapshot(link)


    def test_v0621_limits_for_pretty_input_gzip_inflation_and_output(self):
        with tempfile.TemporaryDirectory() as temporary:
            path = Path(temporary) / "pretty.json"
            payload = json.dumps(fixture(), indent=2).encode() + b"\n"
            path.write_bytes(payload)
            self.assertEqual(read_snapshot(path, raw_limit=len(payload)), fixture())
            with self.assertRaisesRegex(ValueError, "input size limit"):
                read_snapshot(path, raw_limit=len(payload) - 1)
            zipped = path.with_suffix(".gz")
            pack = gzip.compress(payload)
            zipped.write_bytes(pack)
            self.assertEqual(read_snapshot(zipped, compressed_limit=len(pack), decoded_limit=len(payload)), fixture())
            with self.assertRaisesRegex(ValueError, "input size limit"):
                read_snapshot(zipped, compressed_limit=len(pack) - 1)
            with self.assertRaisesRegex(ValueError, "uncompressed snapshot"):
                read_snapshot(zipped, decoded_limit=len(payload) - 1)
        out, valid = bounded_output({"value": "a" * 99})
        self.assertTrue(valid)
        self.assertEqual(bounded_output({"value": "a" * 99}, max_bytes=len(out) + 1), (out, True))
        self.assertEqual(bounded_output({"value": "a" * 99}, max_bytes=len(out))[1], False)
        self.assertEqual(bounded_output({"value": "a" * 99}, max_bytes=3), (None, False))

    def test_v0622_mixed_batch_keeps_order_and_no_filenames(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            current = fixture()
            current["snapshot_version"] = 23
            first, second, third = (root / f"private-name-{i}.json" for i in range(3))
            first.write_text(json.dumps(current))
            second.write_text(json.dumps(fixture()))
            third.write_text(json.dumps({**current, "build_context": {**current["build_context"], "build_id": "not-this-build"}}))
            script = Path(__file__).with_name("verify_snapshot_build.py")
            args = [sys.executable, "-B", str(script), "--build-id", EXPECTED["build_id"],
                    "--version", EXPECTED["version"], "--target-os", "macos", "--target-arch", "aarch64"]
            partial = subprocess.run([*args, str(first), str(second), str(third)], text=True, capture_output=True, timeout=10)
            self.assertEqual(partial.returncode, 1)
            self.assertNotIn("private-name", partial.stdout + partial.stderr)
            self.assertNotIn(str(root), partial.stdout + partial.stderr)
            summary = json.loads(partial.stdout)
            self.assertEqual([item["index"] for item in summary["items"]], [1, 2, 3])
            self.assertEqual([item["status"] for item in summary["items"]],
                             ["current_metadata_match", "legacy_analysis_only", "build_mismatch"])
            self.assertEqual([item["accepted_current_metadata"] for item in summary["items"]], [True, False, False])
            valid = subprocess.run([*args, str(first)], text=True, capture_output=True, timeout=10)
            self.assertEqual(valid.returncode, 0)

    def test_v0623_duplicate_metadata_keys_are_not_compared(self):
        payload = json.dumps(fixture()).replace('"build_id": "candidate-xyz"',
                                                '"build_id": "different", "build_id": "candidate-xyz"')
        with tempfile.TemporaryDirectory() as temporary:
            path = Path(temporary) / "not-ambiguous.json.gz"
            path.write_bytes(gzip.compress(payload.encode()))
            with self.assertRaisesRegex(ValueError, "duplicate JSON key"):
                read_snapshot(path)

    def test_v0624_legacy_and_invalid_versions_are_distinct_from_current(self):
        args = {**EXPECTED, "snapshot_version": 23}
        report = fixture()
        self.assertEqual(verify_snapshot(report, **args), "legacy_analysis_only")
        self.assertEqual(verify_snapshot(report, **EXPECTED), "legacy_analysis_only")
        report["snapshot_version"] = 23
        self.assertEqual(verify_snapshot(report, **args), "current_metadata_match")
        for bad, message in [(True, "malformed"), (24, "not supported")]:
            report["snapshot_version"] = bad
            with self.assertRaisesRegex(ValueError, message):
                verify_snapshot(report, **args)


    def test_v0625_stdout_contract_matches_shell_exit_codes(self):
        script = Path(__file__).with_name("verify_snapshot_build.py")
        template = [sys.executable, "-B", str(script)]
        flags = ["--build-id", EXPECTED["build_id"], "--version", EXPECTED["version"],
                 "--target-os", "macos", "--target-arch", "aarch64"]
        with tempfile.TemporaryDirectory() as temporary:
            src = Path(temporary) / "withheld.json"
            document = fixture()
            document["snapshot_version"] = 23
            src.write_text(json.dumps(document))
            for args, code, status in [
                (flags, 0, "all_current_metadata_match"),
                (flags[:-1] + ["other"], 1, "not_all_current_metadata_match"),
                ([], 2, "invalid_request"),
            ]:
                run = subprocess.run([*template, str(src), *args], capture_output=True, text=True, timeout=10)
                self.assertEqual(run.returncode, code)
                body = json.loads(run.stdout)
                self.assertEqual((body["result_version"], body["exit_code"], body["status"]), (1, code, status))
                self.assertNotIn("withheld.json", run.stdout + run.stderr)

    def test_v0626_build_match_does_not_cure_missing_measurements_and_zero_is_real(self):
        args = {**EXPECTED, "snapshot_version": 23}
        report = fixture()
        report["snapshot_version"] = 23
        report["current_runtime_observation"] = {"fps": None, "frame_time_ms": -1.0}
        report["current_resource_observation"] = {"host_cpu_percent": None, "archive_available_bytes": False}
        self.assertEqual(verify_snapshot(report, **args), "current_metadata_match")
        self.assertEqual(measurement_status(report), "no_measurements_warning")
        report["current_resource_observation"]["host_cpu_percent"] = 0
        self.assertEqual(measurement_status(report), "measurements_present")
        report["current_resource_observation"]["host_cpu_percent"] = None
        report["directory_inventory"] = {"project": {"bytes": 0}}
        self.assertEqual(measurement_status(report), "measurements_present")


if __name__ == "__main__":
    unittest.main()


class PrivateContextComparison(unittest.TestCase):
    def test_v0818_returns_all_mismatch_keys_without_expected_or_actual_values(self):
        from verify_snapshot_build import evaluate

        with tempfile.TemporaryDirectory() as scratch:
            path = Path(scratch) / "synthetic-private-path.json"
            raw = fixture()
            raw["snapshot_version"] = 23
            raw["build_context"].update(build_id="old-private-build", target_os="fake-private-os")
            raw["captured_at_unix_ms"] = 12
            raw["comparison_scenario"] = "fake-private-context"
            path.write_text(json.dumps(raw))
            result = evaluate(1, path, **dict(EXPECTED, snapshot_version=23,
                          captured_at_unix_ms=100, comparison_scenario="idle"))
            self.assertEqual(result["mismatched_keys"],
                             ["build_id", "target_os", "captured_at_unix_ms", "comparison_scenario"])
            self.assertNotIn("private", json.dumps(result))

    def test_v0819_copy_of_old_same_build_does_not_match_new_capture(self):
        from verify_snapshot_build import evaluate

        with tempfile.TemporaryDirectory() as scratch:
            root = Path(scratch)
            original, copied = root / "original.json", root / "new-looking-name.json"
            content = dict(fixture(), snapshot_version=23, captured_at_unix_ms=10,
                           generated_at_unix_ms=11, comparison_scenario="idle")
            original.write_text(json.dumps(content))
            copied.write_bytes(original.read_bytes())
            expected = dict(EXPECTED, snapshot_version=23, captured_at_unix_ms=20,
                            comparison_scenario="idle")
            result = evaluate(1, copied, **expected)
            self.assertEqual(result["status"], "capture_mismatch")
            self.assertFalse(result["accepted_current_metadata"])
            verified = evaluate(1, original, **dict(expected, captured_at_unix_ms=10))
            self.assertEqual(verified["capture_context"], "declared_labels_match")
            self.assertFalse(verified["live_observation_verified"])
