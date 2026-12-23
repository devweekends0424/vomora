"""Run production-module Rust tests without launching the app or services."""

import json
from pathlib import Path
import subprocess
from tempfile import TemporaryDirectory


ROOT = Path(__file__).resolve().parents[1]
MODULES = (
    "settings_storage",
    "emergency_stop",
    "obs_captions",
    "rust_mjpeg_avi",
    "local_reply_evidence",
    "syphon_output/health",
)


def main():
    with TemporaryDirectory(prefix="vomora-ci-") as temp:
        scratch = Path(temp)
        module_list = "\n".join(
            f"#[path = {json.dumps((ROOT / 'src' / (name + '.rs')).as_posix(), ensure_ascii=False)}] "
            f"mod {name.rsplit('/', 1)[-1]};"
            for name in MODULES
        )
        source = scratch / "modules.rs"
        source.write_text(module_list + "\n", encoding="utf-8")
        binary = scratch / "vomora-ci-tests.exe"
        subprocess.run(
            ["rustc", "--edition=2024", "--test", str(source), "-o", str(binary)],
            cwd=ROOT, check=True,
        )
        subprocess.run([str(binary)], cwd=scratch, check=True)


if __name__ == "__main__":
    main()
