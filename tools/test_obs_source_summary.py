"""Run as python3 -B -m unittest discover -s tools -p 'test_obs_source_summary.py'."""

import copy
import hashlib
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

SCRIPT = Path(__file__).resolve().with_name("obs_source_summary.py")
SECRET = "SECRET_TEST_MUST_NOT_ECHO"


def run(data, *args):
    return subprocess.run([sys.executable, "-B", str(SCRIPT), *args], input=data,
                          capture_output=True, check=False, timeout=5)


class SourceSummaryTests(unittest.TestCase):
    def test_counts_known_sources_without_echoing_settings(self):
        fixture = {
            "service": {"key": SECRET},
            "sources": [
                {"id": "syphon-input", "name": SECRET},
                {"versioned_id": "window_capture_v2"},
                {"id": "screen_capture", "settings": {"display": SECRET}},
                {"id": "text_ft2_source", "versioned_id": "text_ft2_source_v2",
                 "settings": {"from_file": True, "file": SECRET}},
                {"id": "text_ft2_source", "settings": {"from_file": False, "text": SECRET}},
                {"id": "macos_audio_capture"},
                {"id": SECRET},
                {"versioned_id": [], "id": {}},
            ],
        }
        result = run(json.dumps(fixture).encode())
        self.assertEqual(result.returncode, 0)
        self.assertNotIn(SECRET.encode(), result.stdout + result.stderr)
        self.assertEqual(json.loads(result.stdout), {
            "syphon_input": 1, "window_capture": 1, "screen_capture": 1,
            "freetype_text_from_file": 1, "macos_audio_input_or_output": 1,
        })

    def test_rejects_malformed_or_wrong_shape_without_echo(self):
        for data in (b'{"service":"' + SECRET.encode(), b'{"settings":{}}', b'"value"',
                     b'{"sources": [{"id":"\xff"}]}'):
            with self.subTest(data=data):
                result = run(data)
                self.assertEqual(result.returncode, 2)
                self.assertEqual(result.stdout, b"")
                self.assertNotIn(SECRET.encode(), result.stderr)

    def test_rejects_oversized_input_and_path_argument(self):
        for result in (run(b" " * (2 * 1024 * 1024 + 1)), run(b"", SECRET)):
            self.assertEqual(result.returncode, 2)
            self.assertEqual(result.stdout, b"")
            self.assertNotIn(SECRET.encode(), result.stderr)

    def test_v0530_export_does_not_promote_preview_to_program(self):
        fixture = {"sources": [{"id": "scene", "name": SECRET}],
                   "current_scene": SECRET, "current_program_scene": SECRET,
                   "studio_mode": True, "streaming": True}
        result = run(json.dumps(fixture).encode(), "--diagnostics")
        self.assertEqual(result.returncode, 0)
        diagnostic = json.loads(result.stdout)["diagnostics"]
        self.assertEqual(diagnostic["preview_observation"], "unverified")
        self.assertEqual(diagnostic["program_observation"], "unverified")
        self.assertEqual(diagnostic["streaming_and_recording"], "unverified")
        self.assertNotIn(SECRET.encode(), result.stdout + result.stderr)

    def test_v0531_restore_copied_fixture_reproduces_summary_not_just_counts(self):
        original = {"sources": [
            {"id": "window_capture", "enabled": True, "settings": {"crop_top": 2}},
            {"id": "text_ft2_source", "settings": {"from_file": True}},
        ]}
        baseline = copy.deepcopy(original)
        copied = copy.deepcopy(original)
        def summary(data):
            result = run(json.dumps(data).encode(), "--diagnostics")
            self.assertEqual(result.returncode, 0)
            return result.stdout
        before = summary(baseline)
        copied["sources"][0]["enabled"] = False
        self.assertNotEqual(summary(copied), before)
        copied["sources"][0]["enabled"] = True
        copied["sources"][0]["settings"]["crop_top"] = 7
        self.assertEqual(summary(copied), before)
        self.assertNotEqual(copied, baseline)
        copied["sources"][0]["settings"]["crop_top"] = 2
        self.assertEqual(copied, baseline)
        self.assertEqual(summary(copied), before)
        self.assertEqual(original, baseline)

    def test_v0532_cli_stdin_is_read_only_for_valid_broken_and_ambiguous_inputs(self):
        cases = {
            "valid.json": (b'{"sources":[{"id":"syphon-input","name": "' + SECRET.encode() + b'"}]}', 0),
            "broken.json": (b'{"sources": ["/__vomora_fixture__/test-data/', 2),
            "ambiguous.json": (b'{"sources": [], "sources": []}', 2),
            "non-json.json": (b'{"sources":[{"enabled":NaN}]}', 2),
        }
        with tempfile.TemporaryDirectory() as td:
            cwd = Path(td)
            files = {}
            for label, (data, _) in cases.items():
                files[label] = cwd / label
                files[label].write_bytes(data)
            def checksums():
                return {name: hashlib.sha256(path.read_bytes()).hexdigest()
                        for name, path in files.items()}
            original = checksums()
            for label, (_, exit_status) in cases.items():
                with self.subTest(label=label), files[label].open("rb") as source:
                    result = subprocess.run(
                        [sys.executable, "-B", str(SCRIPT), "--diagnostics"], stdin=source,
                        cwd=cwd, capture_output=True, check=False, timeout=5,
                    )
                    self.assertEqual(result.returncode, exit_status)
                    emitted = result.stdout + result.stderr
                    for canary in (SECRET.encode(), b"/__vomora_fixture__/test-data", b"Traceback"):
                        self.assertNotIn(canary, emitted)
                    self.assertEqual(checksums(), original)
                    self.assertEqual(sorted(path.name for path in cwd.iterdir()), sorted(cases))

    def test_v0533_unknown_version_does_not_fall_back_and_counts_distinct_failures(self):
        fixture = {"sources": [
            {"id": "window_capture", "versioned_id": SECRET},
            {"id": "scene"}, {"id": "text_ft2_source", "settings": {"from_file": False}},
            {"id": [], "versioned_id": {}}, None, {"id": "window_capture", "versioned_id": []},
        ]}
        result = run(json.dumps(fixture).encode(), "--diagnostics")
        self.assertEqual(result.returncode, 0)
        payload = json.loads(result.stdout)
        self.assertEqual(payload["window_capture"], 1)
        details = payload["diagnostics"]
        for key in ("unknown_type", "unresolved_type", "malformed_record",
                    "structural", "recognized_not_from_file"):
            self.assertEqual(details[key], 1)
        self.assertNotIn(SECRET.encode(), result.stdout + result.stderr)

    def test_v0534_same_name_and_colliding_identity_never_merge_enabled_flags(self):
        fixture = {"sources": [
            {"id": "syphon-input", "name": SECRET, "uuid": "synthetic-id", "enabled": True},
            {"id": "syphon-input", "name": SECRET, "uuid": "synthetic-id", "enabled": False},
            {"id": "syphon-input", "name": "other", "enabled": 1},
            {"id": "syphon-input", "name": "separate", "visible": True},
        ]}
        result = run(json.dumps(fixture).encode(), "--diagnostics")
        self.assertEqual(result.returncode, 0)
        payload = json.loads(result.stdout)
        self.assertEqual(payload["syphon_input"], 4)
        details = payload["diagnostics"]
        self.assertEqual(details["source_enabled_field_counts"], {"true": 1, "false": 1, "unknown": 2})
        self.assertEqual(details["duplicate_name_groups"], 1)
        self.assertEqual(details["duplicate_uuid_groups"], 1)
        self.assertEqual(details["program_observation"], "unverified")
        for canary in (SECRET.encode(), b"synthetic-id"):
            self.assertNotIn(canary, result.stdout + result.stderr)

    def test_v0535_anonymous_alias_never_emits_person_path_id_or_secret(self):
        canaries = ("合成 花子", "/__vomora_fixture__/test-data", "raw-synthetic-id", SECRET)
        data = json.dumps({"sources": [{"name": canaries[0], "id": canaries[2],
                           "settings": {"path": canaries[1], "secret": canaries[3]}}]},
                          ensure_ascii=False).encode()
        ok = run(data, "--anonymous")
        self.assertEqual(ok.returncode, 0)
        self.assertEqual(ok.stdout, run(data, "--diagnostics").stdout)
        self.assertEqual(json.loads(ok.stdout)["diagnostics"]["unknown_type"], 1)
        invalid = run(data[:-1], "--anonymous")
        self.assertEqual(invalid.returncode, 2)
        for canary in canaries:
            self.assertNotIn(canary.encode(), ok.stdout + ok.stderr + invalid.stderr)


if __name__ == "__main__":
    unittest.main()
