import unittest

from native_platform_boundary import assess


CANDIDATE = "a" * 64


def record(**overrides):
    return dict({
        "os": "linux", "host_arch": "arm64", "binary_arch": "arm64",
        "execution": "native", "session": "x11", "observation": "visual_display",
        "candidate_sha256": CANDIDATE, "origin": "operator_declared", "result": "pass",
    }, **overrides)


class PlatformBoundaryTests(unittest.TestCase):
    def test_v0750_x11_and_wayland_are_separate(self):
        self.assertEqual(assess(record(), "linux_x11_display", CANDIDATE)["status"], "labels_match")
        self.assertEqual(assess(record(), "linux_wayland_display", CANDIDATE)["reason_code"],
                         "different_platform_scope")
        self.assertEqual(assess(record(session="wayland"), "linux_wayland_display", CANDIDATE)["status"],
                         "labels_match")

    def test_v0752_windows_display_requires_candidate_match_and_does_not_certify(self):
        sample = record(os="windows", session="windows_desktop")
        self.assertFalse(assess(sample, "windows_first_display", CANDIDATE)["native_verified"])
        self.assertEqual(assess(sample, "windows_first_display", "b" * 64)["reason_code"],
                         "different_candidate")
        sample["driver_path"] = "/__vomora_fixture__/test-data"
        self.assertEqual(assess(sample, "windows_first_display", CANDIDATE)["reason_code"],
                         "invalid_record")

    def test_v0753_x86_and_check_only_cannot_replace_arm64_default_link(self):
        scope = "linux_arm64_default_link"
        sample = record(session="none", observation="linked_default")
        self.assertEqual(assess(sample, scope, CANDIDATE)["status"], "labels_match")
        self.assertEqual(assess(dict(sample, host_arch="x86_64", binary_arch="x86_64"), scope,
                                CANDIDATE)["reason_code"], "different_architecture")
        self.assertEqual(assess(dict(sample, observation="check_only"), scope,
                                CANDIDATE)["reason_code"], "different_platform_scope")
        self.assertEqual(assess(dict(sample, origin="synthetic"), scope,
                                CANDIDATE)["reason_code"], "no_native_observation")

    def test_v0754_rosetta_cannot_replace_intel_native(self):
        sample = record(os="macos", binary_arch="x86_64", execution="translated",
                        session="macos_desktop")
        self.assertEqual(assess(sample, "mac_intel_rosetta", CANDIDATE)["status"], "labels_match")
        self.assertEqual(assess(sample, "mac_intel_native", CANDIDATE)["reason_code"],
                         "different_platform_scope")
        self.assertEqual(assess(dict(sample, host_arch="x86_64", execution="native"),
                                "mac_intel_native", CANDIDATE)["status"], "labels_match")
