import plistlib
from pathlib import Path
import unittest

from verify_source_release import source_path
from check_platform_defaults import ROOT


class BundleSourcePolicy(unittest.TestCase):
    def test_v0788_display_name_is_separate_from_stable_identity(self):
        info = plistlib.loads((ROOT / "assets/macos/Info.plist").read_bytes())
        for name in ("CFBundleName", "CFBundleDisplayName"):
            self.assertEqual(info[name], "vomora")
        self.assertEqual(info["CFBundleIdentifier"], "org.example.aivtuberpreview")
        self.assertEqual(info["CFBundleExecutable"], "aivtuber")

    def test_v0789_english_japanese_cover_same_permission_scope(self):
        root = ROOT / "assets/macos"
        meta = plistlib.loads((root / "Info.plist").read_bytes())
        keys = {"NSMicrophoneUsageDescription", "NSCameraUsageDescription"}
        localized = {}
        for locale in ["en", "ja"]:
            parts = ["assets", "macos", f"{locale}.lproj", "InfoPlist.strings"]
            source_path(parts)
            localized[locale] = plistlib.loads((root / parts[2] / parts[3]).read_bytes())
            self.assertEqual(set(localized[locale]), keys)
        self.assertEqual(localized["ja"], {key: meta[key] for key in keys})
        for key, clauses in [
            ("NSMicrophoneUsageDescription", ("start local speech recognition", "record your speech", "transcribe")),
            ("NSCameraUsageDescription", ("start camera tracking", "head direction", "blinks",
                                         "mouth", "optionally", "not stored or transmitted")),
        ]:
            for clause in clauses:
                self.assertIn(clause, localized["en"][key])
        with self.assertRaises(ValueError):
            source_path(["assets", "macos", "en.lproj", "personal.strings"])
