"""Verify repository exclusions with fixed path arguments, no generated files."""
from pathlib import Path
import subprocess
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]


class GitIgnorePolicy(unittest.TestCase):
    def fixture_candidates(self, ignored, tracked):
        # Fresh disposable Git fixture; no actual personal files or source staging.
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            def git(*args):
                run = subprocess.run(
                    ["git", "-c", "core.excludesFile=/dev/null", *args],
                    cwd=root, capture_output=True, text=True, timeout=5,
                )
                self.assertEqual(run.returncode, 0, run.stderr)
                return run.stdout
            git("init", "-q", "--template=")
            (root / ".gitignore").write_bytes((ROOT / ".gitignore").read_bytes())
            for spec in (*ignored, *tracked):
                path = root / spec
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_text("inert synthetic fixture\n")
            candidates = set(git("ls-files", "--others", "--exclude-standard", "-z").split("\0"))
            self.assertEqual(candidates - {"", ".gitignore"}, set(tracked))
            git("add", ".")
            self.assertEqual(set(git("ls-files", "-z").split("\0")) - {"", ".gitignore"}, set(tracked))

    def test_reconcile_v0828_device_exports_and_normal_fixtures(self):
        self.fixture_candidates(
            ["profile/settings.json", "profile/settings.damaged-1-2.json",
             "profile/settings.bak.json", "profile/settings.backup.json",
             "profile/.settings.json.1.2.0.tmp", "profile/cast-set.json",
             "local-exports/card.toml", "docs/local-exports/device.toml"],
            ["docs/fixtures/settings.example.json", "docs/fixtures/persona-example.toml",
             "docs/fixtures/device-example.json"],
        )

    def test_reconcile_v0829_generated_candidates_vs_source(self):
        self.fixture_candidates(
            ["target/debug/output", ".cargo-target-fixture/release/output",
             "tools/__pycache__/example.cpython-312.pyc", "tools/generated.pyo",
             "tools/.pytest_cache/v/cache/nodeids", ".venv/bin/python"],
            ["Cargo.toml", "Cargo.lock", "src/main.rs", "tools/example.py"],
        )

    def check_path(self, path, ignored):
        run = subprocess.run(
            ["git", "-c", "core.excludesFile=/dev/null", "check-ignore", "--no-index",
             "--verbose", "--", path], cwd=ROOT, capture_output=True, text=True, timeout=5,
        )
        self.assertEqual(run.returncode, 0 if ignored else 1, run.stderr)
        if ignored:
            self.assertTrue(run.stdout.startswith(".gitignore:"), run.stdout)

    def test_v0828_machine_exports_not_source_examples(self):
        for path in ("example/settings.json", "example/settings.damaged-123-4.json",
                     "example/cast-set.json", "local-exports/card.toml"):
            with self.subTest(path=path):
                self.check_path(path, True)
        self.check_path("docs/fixtures/persona-example.toml", False)
        self.check_path("docs/fixtures/settings.example.json", False)

    def test_v0829_cargo_and_python_artifacts(self):
        for path in ("target/debug/example", ".cargo-target-fixture/release/example",
                     "tools/__pycache__/example.cpython-312.pyc", "tools/example.pyo",
                     "tools/.pytest_cache/v/cache/nodeids", ".venv/bin/python"):
            with self.subTest(path=path):
                self.check_path(path, True)
        self.check_path("src/settings_storage.rs", False)
        self.check_path("tools/test_git_ignore_policy.py", False)


if __name__ == "__main__":
    unittest.main()
