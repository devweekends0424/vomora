import json
import pathlib
import subprocess
import sys
import tempfile
import unittest

SCRIPT = pathlib.Path(__file__).with_name("release_build_scratch.py")


def cli(*args):
    return subprocess.run([sys.executable, str(SCRIPT), *args], capture_output=True, text=True)


class ScratchTests(unittest.TestCase):
    def test_only_selected_scratch_is_deleted(self):
        with tempfile.TemporaryDirectory() as protected:
            keeper = pathlib.Path(protected) / "keep.txt"
            keeper.write_text("do not touch")
            created = cli("create")
            self.assertEqual(created.returncode, 0, created.stderr)
            target = pathlib.Path(created.stdout.strip())
            (target / "file").write_bytes(b"hello")
            (target / "outside").symlink_to(keeper)
            sibling = target.parent / "keep"
            sibling.write_text("keep")
            self.addCleanup(lambda: (sibling.unlink(), sibling.parent.rmdir()))
            placed_asset = target / "avatar.vrm"
            placed_asset.write_bytes(b"do not touch")
            blocked = cli("cleanup", str(target), "--apply")
            self.assertEqual(blocked.returncode, 1)
            self.assertTrue(placed_asset.exists())
            placed_asset.unlink()
            dry = cli("cleanup", str(target))
            self.assertEqual(dry.returncode, 0, dry.stderr)
            self.assertEqual(json.loads(dry.stdout)["logical_bytes"], 5)
            self.assertTrue(target.exists())
            result = cli("cleanup", str(target), "--apply", "--expect-target-id",
                         json.loads(dry.stdout)["target_id"], "--outputs-preserved")
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertFalse(target.exists())
            self.assertTrue(keeper.exists())
            self.assertTrue(sibling.exists())

    def test_arbitrary_directory_is_rejected(self):
        with tempfile.TemporaryDirectory() as protected:
            target = pathlib.Path(protected) / "target"
            target.mkdir()
            result = cli("cleanup", str(target), "--apply")
            self.assertEqual(result.returncode, 1)
            self.assertTrue(target.exists())


if __name__ == "__main__":
    unittest.main()
