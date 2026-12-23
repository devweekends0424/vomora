"""Offline integration tests with a synthetic AVI from the exact Rust muxer."""
import hashlib
import json
import os
from pathlib import Path
import struct
import subprocess
import sys
import tempfile
import unittest

TOOLS = Path(__file__).resolve().parent
FIXTURE_DIR = os.environ.get("VOMORA_AVI_FIXTURE_DIR")


def call(tool, *args):
    return subprocess.run(
        [sys.executable, "-B", str(TOOLS / tool), *map(str, args)],
        check=False, capture_output=True, text=True, timeout=30,
    )


@unittest.skipUnless(FIXTURE_DIR, "generate with exact Rust writer fixture first")
class AviFixture(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.fixture = Path(FIXTURE_DIR) / "sample.avi"
        cls.original = cls.fixture.read_bytes()

    def inspect(self, path, status, code):
        result = call("avi_structure_check.py", path)
        self.assertEqual(result.returncode, code, result.stdout + result.stderr)
        self.assertNotIn(str(path), result.stdout + result.stderr)
        data = json.loads(result.stdout)
        self.assertEqual(data["status"], status)
        return data

    def test_completed_source(self):
        result = self.inspect(self.fixture, "valid_structure", 0)
        self.assertEqual((result["width"], result["height"], result["frames"]), (16, 16, 5))
        self.assertEqual((result["fps"], result["duration_seconds"], result["audio_streams"]), ("29", "5/29", 0))
        self.assertEqual(self.fixture.read_bytes(), self.original)

    def test_unfinished_and_truncated_distinct_from_inconsistent_index(self):
        with tempfile.TemporaryDirectory() as d:
            partial = Path(d) / "private-a.partial"
            partial.write_bytes(self.original[:4] + b"\0" * 4 + self.original[8:-27])
            self.inspect(partial, "incomplete", 2)
            partial.write_bytes(self.original[:-1])
            self.inspect(partial, "incomplete", 2)
            mismatch = Path(d) / "private-b.avi"
            wrong = bytearray(self.original)
            struct.pack_into("<I", wrong, len(wrong) - 8, 0)  # Last idx1 offset.
            mismatch.write_bytes(wrong)
            result = self.inspect(mismatch, "mismatch", 3)
            self.assertEqual(result["reason"], "index_does_not_match_frame")
            self.assertEqual(mismatch.read_bytes(), wrong)

    def test_no_directory_or_missing_file_is_read_as_a_movie(self):
        with tempfile.TemporaryDirectory() as d:
            self.inspect(Path(d), "mismatch", 3)
            self.inspect(Path(d) / "not-there.avi", "unavailable", 4)

    @unittest.skipUnless(os.environ.get("VOMORA_MAGICK"), "requires preinstalled CPU decoder")
    def test_editor_sequence_keeps_dimensions_duration_and_original_hash(self):
        src = self.inspect(self.fixture, "valid_structure", 0)
        original_sha = hashlib.sha256(self.original).hexdigest()
        with tempfile.TemporaryDirectory() as d:
            dest = Path(d) / "for-editor"
            args = ("avi_editor_sequence.py", self.fixture, dest, "--magick", os.environ["VOMORA_MAGICK"])
            result = call(*args)
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
            manifest = json.loads((dest / "manifest.json").read_text())
            for key in ("frames", "width", "height", "fps", "duration_seconds"):
                self.assertEqual(manifest[key], src[key])
            files = sorted(dest.glob("frame-*.png"))
            self.assertEqual(len(files), src["frames"])
            for i, png in enumerate(files, 1):
                data = png.read_bytes()
                self.assertEqual(png.name, f"frame-{i:05}.png")
                self.assertEqual(struct.unpack_from(">II", data, 16), (src["width"], src["height"]))
            self.assertEqual(call(*args).returncode, 2)  # No overwrite.
            self.assertEqual(hashlib.sha256(self.fixture.read_bytes()).hexdigest(), original_sha)
            print(f"avi-sequence {src['width']}x{src['height']} frames={src['frames']} fps={src['fps']} duration_s={src['duration_seconds']} original_sha256={original_sha}")


if __name__ == "__main__":
    unittest.main()
