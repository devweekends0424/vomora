"""Synthetic package provenance tests, never a native build or acceptance."""
import copy
from contextlib import redirect_stdout
import io
import hashlib
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

import build_receipt

from package_input_manifest import cache_key, compare_binaries, input_changes, inputs, prepare, public_summary


def build():
    return dict(schema=1, cargo_version="cargo 1.100.1 (abcd1234 2026-12-16)",
                rustc_detail="rustc 1.100.1 (abcd1234 2026-12-16)\nfixture path not exported",
                os="Darwin", os_release="27.3.0", cpu="arm64", cargo_lock_sha256="a"*64,
                git_commit="b"*40, features=[], command=["cargo", "build", "--locked", "--offline"],
                execution="completed", exit_code=0, binary_sha256="c"*64,
                private_path="/"+ "Users"+ "/fixture")


def mock():
    return dict(schema=1, kind="mock", status="pass", commit="b"*40, binary_sha256="c"*64,
                test_id="fixture-both-workers", evidence_sha256="d"*64)


class MetadataTests(unittest.TestCase):
    def test_v0717_probe_records_compiler_host_and_explicit_cross_target_separately(self):
        fake = {("git", "status", "--porcelain", "--untracked-files=all"): "",
                ("git", "rev-parse", "HEAD"): "b" * 40,
                ("cargo", "-V"): "cargo 1.100.1",
                ("rustc", "-Vv"): "rustc 1.100.1\nhost: aarch64-apple-darwin"}
        argv = ["fixture", "--probe", "--target", "x86_64-unknown-linux-gnu"]
        out = io.StringIO()
        with patch.object(sys, "argv", argv), patch.object(build_receipt, "output", side_effect=lambda *a: fake[a]),                 patch.object(build_receipt, "hash_file", return_value="a" * 64), redirect_stdout(out):
            self.assertEqual(build_receipt.main(), 0)
        data = json.loads(out.getvalue())
        self.assertEqual(data["execution"], "not_run")
        normalized = inputs(data)
        self.assertEqual(normalized["compiler_host_triple"], "aarch64-apple-darwin")
        self.assertEqual(normalized["target_triple"], "x86_64-unknown-linux-gnu")
        self.assertNotIn("target_triple", inputs(build()))

    def test_v0718_sdk_is_a_distinct_version_not_a_private_path(self):
        sdk = dict(kind="macosx", scope="xcrun_selected", version="15.2")
        before = inputs(dict(build(), native_sdk=sdk))
        after = inputs(dict(build(), native_sdk=dict(sdk, version="15.4")))
        self.assertEqual(set(input_changes(before, after)), {"native_sdk"})
        with self.assertRaisesRegex(ValueError, "SDK version"):
            inputs(dict(build(), native_sdk=dict(sdk, version="/private/foo")))

    def test_v0719_explicit_same_commit_optimization_diff_and_legacy_unknown(self):
        command = ["cargo", "build", "--offline", "--locked", "--release"]
        def normalized(level):
            return inputs(dict(build(), explicit_opt_level=level, command=command+[
                "--config", f"profile.release.package.aivtuber.opt-level={level}"]))
        one, three = normalized(1), normalized(3)
        self.assertEqual(input_changes(one, three), {"aivtuber_release_opt_level": {"before":1,"after":3}})
        unknown = inputs(dict(build(), command=command))
        self.assertIsNone(input_changes(unknown, one)["aivtuber_release_opt_level"]["before"])
        self.assertIsNone(input_changes(one, unknown)["aivtuber_release_opt_level"]["after"])

    def test_v0724_only_approved_flag_order_is_irrelevant(self):
        standard = ["cargo","build","--locked","--offline","--release","--bin","aivtuber",
                    "--features","candle,syphon","--jobs","2"]
        reordered = ["cargo","build","--jobs","2","--features","syphon,candle","--bin","aivtuber",
                     "--offline","--release","--locked"]
        def normalized(flags):
            return inputs(dict(build(), command=flags, features=["candle","syphon"]))
        self.assertEqual(normalized(standard), normalized(reordered))
        self.assertEqual(set(input_changes(normalized(standard),
                                           normalized(reordered[:3] + ["3"] + reordered[4:]))), {"cargo_jobs"})
        with self.assertRaisesRegex(ValueError, "unrecorded Cargo arguments"):
            normalized(reordered + ["--locked"])

    def test_v0726_public_summary_does_not_echo_private_like_allowed_environment_values(self):
        fake = dict(build(), os="private-host.example.invalid", os_release="opaque-field-124",
                    cpu="system-labelled-user", build_namespace="synthetic-auth-token-847")
        private = inputs(fake)
        self.assertIn("synthetic-auth-token-847", json.dumps(private))
        out = public_summary(fake)
        self.assertEqual((out["os_class"], out["cpu_class"]), ("other", "other"))
        for key in ("os", "os_release", "cpu", "build_namespace"):
            self.assertNotIn(fake[key], json.dumps(out))
        self.assertFalse(out["publication_approved"])

    def test_v0743_same_mac_default_and_all_features_do_not_share_build_cache_key(self):
        before = build()
        before["rustc_detail"] = "rustc 1.100.1\nhost: aarch64-apple-darwin"
        before["command"] += ["--target", "aarch64-apple-darwin"]
        after = dict(before, features=["candle", "macos-camera", "syphon"],
                     command=before["command"] + ["--all-features"])
        self.assertNotEqual(cache_key(before)["cache_key"], cache_key(after)["cache_key"])
        self.assertNotEqual(cache_key(before)["cache_key"], cache_key(
            dict(before, cargo_lock_sha256="e" * 64))["cache_key"])
        with self.assertRaisesRegex(ValueError, "explicit host and target"):
            cache_key(build())

    def test_compare_reports_build_only_changes(self):
        before = build()
        after = copy.deepcopy(before)
        after["features"] = ["syphon"]
        after["command"] += ["--features", "syphon", "--release"]
        with tempfile.TemporaryDirectory() as temp:
            paths = [Path(temp) / f"{side}.json" for side in ("before", "after")]
            for path, data in zip(paths, (before, after), strict=True):
                path.write_text(json.dumps(data))
            proc = subprocess.run([sys.executable, str(Path(__file__).with_name("package_input_manifest.py")),
                                   "compare", *(str(p) for p in paths)], capture_output=True, text=True)
            self.assertEqual(proc.returncode, 0, proc.stderr)
            self.assertEqual(set(json.loads(proc.stdout)), {"features", "profile"})

    def test_prepare_excludes_private_metadata(self):
        result = prepare(build(), mock())
        content = json.dumps(result)
        self.assertNotIn("fixture path not exported", content)
        self.assertNotIn("private_path", content)
        self.assertEqual(result["pre_sign_binary_sha256"], "c"*64)
        self.assertEqual(result["synthetic_evidence"]["status"], "recorded_mock_pass")

    def test_declines_old_fixture_probe_and_unrecorded_flags(self):
        for key, value in [("commit", "e"*40), ("binary_sha256", "e"*64), ("kind", "native")]:
            stale = mock()
            stale[key] = value
            with self.assertRaises(ValueError):
                prepare(build(), stale)
        with self.assertRaisesRegex(ValueError, "successful exact build"):
            prepare(dict(build(), execution="not_run"), mock())
        with self.assertRaisesRegex(ValueError, "unrecorded Cargo arguments"):
            inputs(dict(build(), command=build()["command"]+["--target-dir", "private"]))

    def test_compare_binaries_hashes_actual_distinct_files(self):
        first = b"first artifact"
        second = b"second artifact"
        before = dict(build(), binary_sha256=hashlib.sha256(first).hexdigest())
        with tempfile.TemporaryDirectory() as temp:
            a, b = (Path(temp) / name for name in ("a", "b"))
            a.write_bytes(first)
            b.write_bytes(first)
            result = compare_binaries(before, a, before, b)
            self.assertEqual(result["comparison"], "identical_bytes")
            self.assertIn("independent runs not attested", result["scope"])
            with self.assertRaisesRegex(ValueError, "distinct"):
                compare_binaries(before, a, before, a)
            with self.assertRaisesRegex(ValueError, "successful exact build"):
                compare_binaries(before, a, dict(before, execution="not_run"), b)
            with self.assertRaisesRegex(ValueError, "recorded build inputs differ: cpu"):
                compare_binaries(before, a, dict(before, cpu="x86_64"), b)
            b.write_bytes(second)
            with self.assertRaisesRegex(ValueError, "does not match"):
                compare_binaries(before, a, before, b)
            with self.assertRaisesRegex(ValueError, "artifact bytes differ"):
                compare_binaries(before, a, dict(before, binary_sha256=hashlib.sha256(second).hexdigest()), b)


class CompilerUpgradeFixture(unittest.TestCase):
    def test_v0748_same_target_compiler_inputs_change_and_probe_is_not_compile(self):
        before = dict(build(), execution="not_run",
                      rustc_detail="rustc 1.100.1\nhost: aarch64-apple-darwin")
        before["command"] += ["--target", "aarch64-apple-darwin"]
        after = dict(before, cargo_version="cargo 1.101.0",
                     rustc_detail="rustc 1.101.0\nhost: aarch64-apple-darwin")
        changes = input_changes(inputs(before), inputs(after))
        self.assertEqual(set(changes), {"cargo", "rustc"})
        self.assertEqual(changes["rustc"], {"before": "rustc 1.100.1", "after": "rustc 1.101.0"})
        self.assertEqual(before["execution"], "not_run")
        self.assertEqual(after["execution"], "not_run")


class FeatureSizeFixture(unittest.TestCase):
    def test_v0763_records_size_delta_only_without_inventing_ci_result(self):
        from package_input_manifest import compare_feature_size

        with tempfile.TemporaryDirectory() as scratch:
            root = Path(scratch)
            before_file, after_file = root / "old/aivtuber", root / "new/aivtuber"
            for file, data in [(before_file, b"A" * 10), (after_file, b"B" * 7)]:
                file.parent.mkdir()
                file.write_bytes(data)
            before = dict(build(), rustc_detail="rustc 1.100.1\nhost: aarch64-apple-darwin",
                          binary_basename="aivtuber",
                          binary_sha256=hashlib.sha256(before_file.read_bytes()).hexdigest())
            before["command"] += ["--target", "aarch64-apple-darwin", "--features", "candle"]
            before["features"] = ["candle"]
            after = dict(before, features=[], command=before["command"][:-2],
                         binary_sha256=hashlib.sha256(after_file.read_bytes()).hexdigest())
            result = compare_feature_size(before, before_file, after, after_file)
            self.assertEqual((result["before_bytes"], result["after_bytes"], result["delta_bytes"]), (10, 7, -3))
            self.assertIsNone(result["standard_ci_delta"])
            with self.assertRaisesRegex(ValueError, "differing only"):
                compare_feature_size(before, before_file, dict(after, cargo_lock_sha256="f"*64), after_file)
