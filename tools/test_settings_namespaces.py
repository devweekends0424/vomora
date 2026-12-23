"""Run the production settings path and atomic writer in fresh offline processes."""
import os
from pathlib import Path
import subprocess
import tempfile
import unittest


ROOT = Path(__file__).resolve().parents[1]


class SettingsNamespaceTest(unittest.TestCase):
    def test_save_and_fresh_read_keep_public_dev_and_qa_isolated(self):
        # All synthetic settings and compiler outputs live inside this test checkout.
        with tempfile.TemporaryDirectory(prefix=".settings-fixture-", dir=ROOT) as temp:
            scratch = Path(temp)
            home = scratch / "home"
            fixture = scratch / "settings_fixture.rs"
            fixture.write_text(
                '#![allow(dead_code)]\n#[path = "../src/settings_storage.rs"]\n'
                'mod settings_storage;\n'
                'fn main() {\n'
                '    let args: Vec<_> = std::env::args().collect();\n'
                '    let path = settings_storage::config_path().unwrap();\n'
                '    assert!(path.starts_with(&args[1]));\n'
                '    match args[2].as_str() {\n'
                '        "write" => settings_storage::write_settings_atomically(&path, args[3].as_bytes()).unwrap(),\n'
                '        "read" => std::io::Write::write_all(&mut std::io::stdout(), &std::fs::read(&path).unwrap()).unwrap(),\n'
                '        "missing" => assert!(!path.exists()),\n'
                '        _ => panic!("unexpected fixture operation"),\n'
                '    }\n'
                '}\n',
                encoding="utf-8",
            )
            compile_env = dict(os.environ)
            compile_env.pop("AIVTUBER_INSTANCE_NAMESPACE", None)
            runtime_env = dict(
                compile_env,
                HOME=str(home),
                APPDATA=str(home / "AppData"),
                XDG_CONFIG_HOME=str(home / ".config"),
            )
            values = {
                "public": '{"tts_backend":"macos","audio_muted_on_start":true}',
                "dev": '{"tts_backend":"voicevox","tts_output_device_id":"fixture-dev"}',
                "qa": '{"tts_backend":"voicevox","tts_output_device_id":"fixture-qa"}',
            }
            bins = {}
            for scope in values:
                env = dict(compile_env)
                if scope != "public":
                    env["AIVTUBER_INSTANCE_NAMESPACE"] = scope
                dest = scratch / f"{scope}.exe"
                subprocess.run(
                    ["rustc", "--edition=2021", str(fixture), "-o", str(dest)],
                    env=env,
                    check=True,
                )
                bins[scope] = dest

            def run(scope, action, *args):
                return subprocess.check_output(
                    [str(bins[scope]), str(home), action, *args], env=runtime_env,
                )

            for scope, document in values.items():
                run(scope, "missing")
                run(scope, "write", document)
            for scope, document in values.items():
                self.assertEqual(run(scope, "read"), document.encode("utf-8"))
            changed = '{"tts_backend":"voicevox","tts_output_device_id":"fixture-replacement"}'
            run("dev", "write", changed)
            self.assertEqual(run("dev", "read"), changed.encode("utf-8"))
            for scope in ("public", "qa"):
                self.assertEqual(run(scope, "read"), values[scope].encode("utf-8"))


if __name__ == "__main__":
    unittest.main()
