from contextlib import redirect_stdout
import io
import json
import os
from pathlib import Path
import re
import tempfile
import unittest
from unittest.mock import patch

from ci_release_boundary import assess, main
from check_platform_defaults import check_direct_features


def _development_workflow(test, root):
    """Read a private CI workflow; an intact source-only export omits all CI files."""
    config = root / ".github"
    parent = config / "workflows"
    path = parent / "development-ci.yml"
    for entry in (config, parent, path):
        test.assertFalse(entry.is_symlink(), "development workflow paths must not be symlinks")
    if not config.exists():
        if os.environ.get("VOMORA_EXPECT_PRIVATE_WORKFLOW") == "1":
            test.fail("required private development workflow is missing")
        test.skipTest("source-only export omits .github; private development CI wiring not verified")
    test.assertTrue(path.is_file(), "private development workflow is missing or is not a file")
    return path.read_text(encoding="utf-8")


class CIBoundary(unittest.TestCase):
    def fixture(self):
        return {"schema": 1, "runner": "ubuntu-24.04", "dependency_preparation": "pass",
                "offline_checks": {"default": "pass", "all_features": "not_run"}}

    def test_v0737_device_fields_or_wrong_file_schema_hold(self):
        for extra in ("settings", "host_name", "system_info"):
            with self.subTest(extra=extra):
                with self.assertRaisesRegex(ValueError, "fixed CI summary"):
                    assess(dict(self.fixture(), **{extra:"synthetic private marker"}))
        self.assertFalse(assess(self.fixture())["publication_approved"])

    def test_v0738_manual_linux_branch_and_automatic_matrix_are_distinct_in_workflow(self):
        workflow = _development_workflow(self, Path(__file__).resolve().parents[1])
        condition = "github.event_name == 'workflow_dispatch' && inputs.runner != 'all'"
        self.assertIn(condition, workflow)
        line = next(row for row in workflow.splitlines() if "os: ${{ fromJSON(" in row)
        match = re.fullmatch(
            r'\s+os: \$\{\{ fromJSON\(' + re.escape(condition)
            + r''' && format\('([^']+)', inputs.runner\) \|\| '([^']+)'\) \}\}''', line)
        self.assertIsNotNone(match)
        single, default = match.groups()
        self.assertEqual(json.loads(single.format("ubuntu-24.04")), ["ubuntu-24.04"])
        self.assertEqual(json.loads(default), ["ubuntu-24.04","macos-15","windows-2025"])
        self.assertIn("vars.VOMORA_HOSTED_CI == 'true'", workflow)

    def test_v0739_prepared_dependencies_do_not_hide_failed_offline_check(self):
        record = self.fixture()
        record["offline_checks"]["default"] = "failed"
        self.assertEqual(assess(record)["status"], "hold")
        record["offline_checks"]["default"] = "not_run"
        self.assertEqual(assess(record)["status"], "hold")
        record["offline_checks"]["default"] = "pass"
        self.assertEqual(assess(record)["status"], "offline_checks_passed")
        self.assertFalse(assess(record)["native_verified"])

    def test_v0739_private_workflow_prepares_dependencies_before_offline_check(self):
        workflow = _development_workflow(self, Path(__file__).resolve().parents[1])
        commands = [line for line in workflow.splitlines() if "run: cargo " in line]
        self.assertIn("fetch --locked", commands[0])
        self.assertEqual(len(commands), 2)
        self.assertTrue(all("check --locked --offline" in cmd for cmd in commands[1:]))

    def test_v0740_dependency_timeout_and_offline_failure_are_distinct(self):
        timeout = dict(self.fixture(), dependency_preparation="timeout")
        self.assertEqual(assess(timeout)["reason_code"], "dependency_timeout")
        failed = self.fixture()
        failed["offline_checks"]["default"] = "failed"
        self.assertEqual(assess(failed)["reason_code"], "offline_checks_failed")

    def test_v0741_standard_linux_windows_exclude_syphon_declaration(self):
        package = {"features": {"default": [], "macos-camera": [], "syphon": ["dep:block2"]},
                   "dependencies": [{"name": "block2", "rename": None,
                                     "target": 'cfg(target_os = "macos")', "optional": True}]}
        result = check_direct_features(package)
        self.assertFalse(result["linux_default_syphon"])
        self.assertFalse(result["windows_default_syphon"])
        package["features"]["default"].append("syphon")
        with self.assertRaisesRegex(ValueError, "default must stay"):
            check_direct_features(package)

    def test_v0742_windows_portable_checks_remain_listed(self):
        workflow = _development_workflow(self, Path(__file__).resolve().parents[1])
        self.assertIn("if: runner.os == 'Windows'\n        run: python -m unittest discover", workflow)
        self.assertIn("- name: Release-tooling tests\n        if: runner.os == 'Linux' || runner.os == 'macOS'", workflow)

    def test_v0744_single_feature_failure_cannot_be_hidden_by_all_passing(self):
        record = dict(self.fixture(), schema=2, runner="macos-15",
                      feature_checks={"candle": "pass", "macos-camera": "pass", "syphon":"failed"},
                      offline_checks={"default": "pass", "all_features": "pass"})
        result = assess(record)
        self.assertEqual(result["reason_code"], "individual_feature_failed")
        self.assertEqual(result["feature_checks"]["syphon"], "failed")
        record["feature_checks"]["syphon"] = "pass"
        self.assertEqual(assess(record)["status"], "offline_checks_passed")

    def test_v0744_private_workflow_propagates_individual_and_all_feature_failures(self):
        workflow = _development_workflow(self, Path(__file__).resolve().parents[1])
        self.assertIn("for feature in candle macos-camera syphon", workflow)
        self.assertIn('--features "$feature" || status=1', workflow)
        self.assertIn('--all-features || status=1', workflow)


    def test_source_only_workflow_unavailable_explicitly_skips(self):
        with tempfile.TemporaryDirectory() as scratch, patch.dict(os.environ, {"VOMORA_EXPECT_PRIVATE_WORKFLOW": "0"}):
            with self.assertRaisesRegex(unittest.SkipTest, "private development CI wiring not verified"):
                _development_workflow(self, Path(scratch))

    def test_required_or_incomplete_private_workflow_fails_instead_of_skipping(self):
        with tempfile.TemporaryDirectory() as scratch:
            root = Path(scratch)
            with patch.dict(os.environ, {"VOMORA_EXPECT_PRIVATE_WORKFLOW": "1"}):
                with self.assertRaisesRegex(AssertionError, "required private development workflow"):
                    _development_workflow(self, root)
            (root / ".github").mkdir()
            with patch.dict(os.environ, {"VOMORA_EXPECT_PRIVATE_WORKFLOW": "0"}):
                with self.assertRaisesRegex(AssertionError, "missing or is not a file"):
                    _development_workflow(self, root)

    def test_v0745_green_ci_keeps_native_keyboard_unverified(self):
        record = dict(self.fixture(), schema=2, runner="macos-15",
                      feature_checks=dict.fromkeys(("candle", "macos-camera", "syphon"), "pass"),
                      offline_checks=dict.fromkeys(("default", "all_features"), "pass"))
        result = assess(record)
        self.assertEqual(result["status"], "offline_checks_passed")
        self.assertEqual(result["native_mac_shortcut"], "not_verified")
        with self.assertRaises(ValueError):
            assess(dict(record, native_mac_shortcut="pass"))

    def test_v0746_share_mode_does_not_repeat_untrusted_input_or_path(self):
        with tempfile.TemporaryDirectory() as scratch:
            path = Path(scratch) / "synthetic-private-home.json"
            record = dict(self.fixture(), dependency_preparation="timeout")
            for data, status, reason in [
                (record, 1, "dependency_timeout"),
                (dict(record, stderr="/__vomora_fixture__/test-data SYNTHETIC_TOKEN_123"), 2,
                 "invalid_artifact_summary"),
            ]:
                with self.subTest(status=status):
                    path.write_text(json.dumps(data), encoding="utf-8")
                    out = io.StringIO()
                    with patch("sys.argv", ["fixture", "--debug-summary", str(path)]), redirect_stdout(out):
                        self.assertEqual(main(), status)
                    result = json.loads(out.getvalue())
                    self.assertEqual(result["reason_code"], reason)
                    self.assertNotIn("__vomora_fixture__", out.getvalue().lower())
                    self.assertFalse(result["publication_approved"])
