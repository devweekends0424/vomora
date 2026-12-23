import unittest

from build_preflight_hints import assess, documented_defaults, workflow_pin


class BuildHints(unittest.TestCase):
    def test_v0760_debian_audio_packages_depend_on_missing_build_item(self):
        for state, packages in {
            "unknown": [], "ready": [], "pkg_config_missing": ["pkg-config"],
            "alsa_pc_missing": ["libasound2-dev"],
        }.items():
            result = assess("linux", [], "1.100.1", linux_audio=state)
            self.assertEqual(result["debian_ubuntu_build_package_hints"], packages)
            self.assertFalse(result["dependency_probe_performed"])

    def test_v0761_ci_pin_mismatch_is_not_an_msrv_claim(self):
        pin = workflow_pin("env:\n  RUST_VERSION: '1.100.1'\n")
        got = assess("macos", [], pin, "1.99.0")
        self.assertFalse(got["toolchain_matches_ci_pin"])
        self.assertFalse(got["rust_minimum_verified"])
        self.assertTrue(assess("macos", [], pin, "1.100.1")["toolchain_matches_ci_pin"])
        with self.assertRaises(ValueError):
            workflow_pin("env:\n")

    def test_v0762_windows_syphon_does_not_count_as_stream_support(self):
        got = assess("windows", ["syphon", "candle"], "1.100.1")
        self.assertEqual(got["features"]["syphon"], "unavailable_on_target")
        self.assertEqual(got["features"]["candle"], "requested_unverified")
        self.assertFalse(got["native_verified"])
        got = assess("macos", ["syphon"], "1.100.1")
        self.assertEqual(got["features"]["syphon"], "requested_unverified")
        self.assertEqual(got["features"]["macos-camera"], "optional_off")

    def test_v0764_document_marker_must_follow_direct_default_change(self):
        doc = "<!-- cargo-default-features: [] -->"
        documented_defaults(doc, [])
        with self.assertRaisesRegex(ValueError, "do not match"):
            documented_defaults(doc, ["candle"])
        with self.assertRaisesRegex(ValueError, "do not match"):
            documented_defaults(doc + "\n" + doc, [])
