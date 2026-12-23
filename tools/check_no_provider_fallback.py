#!/usr/bin/env python3
"""Compile and execute the exact first-request dispatch with instrumented, network-free providers."""
import argparse
import os
from pathlib import Path
import subprocess
import tempfile

ROOT = Path(__file__).resolve().parents[1]
FIXTURE = ROOT / "tools" / "vm096_mock_transport.rs"
START = "    let request = |history: &[(String, String)]| {"
FIRST_GUARD_END = """    let first_reply = request(history).map_err(|message| GuardFailure {
        message,
        status: None,
    })?;"""


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--source", type=Path, default=ROOT / "src" / "main.rs",
                        help="point to main.rs from the exact candidate under test")
    args = parser.parse_args()
    original = args.source.read_text(encoding="utf-8")
    function = original.split("\nfn request_reply_with_language_guard(", 1)[1]
    if function.count(START) != 1 or function.count(FIRST_GUARD_END) != 1:
        raise ValueError("dispatch structure changed; adapt test to current production code")
    match = function.index(START)
    end = function.index(FIRST_GUARD_END, match) + len(FIRST_GUARD_END)
    dispatch = function[match:end]
    config = ["--cfg", "has_stream_marks"] if "stream_marks" in dispatch else []
    exact_tempo = ""
    if "reply_tempo" in dispatch:
        tempo_start = original.index("const TOTAL_LLM_TIMEOUT: Duration")
        tempo_end = original.index("#[cfg(test)]\nfn claim_llm_attempt", tempo_start)
        exact_tempo = original[tempo_start:tempo_end]
        if "enum ReplyTempo" not in exact_tempo or "impl ReplyTempo" not in exact_tempo:
            raise ValueError("tempo policy changed; adapt extraction to current source")
        config += ["--cfg", "has_reply_tempo"]
    fixture = FIXTURE.read_text(encoding="utf-8")
    assert fixture.count("/* PRODUCTION_DISPATCH */") == 1
    with tempfile.TemporaryDirectory() as tmp:
        tmp = Path(tmp)
        rust_source = tmp / "vm096.rs"
        test_source = fixture.replace("/* PRODUCTION_TEMPO_POLICY */", exact_tempo)
        rust_source.write_text(
            test_source.replace("/* PRODUCTION_DISPATCH */", dispatch), encoding="utf-8"
        )
        test_binary = tmp / ("check.exe" if os.name == "nt" else "check")
        subprocess.run(
            ["rustc", "--edition=2024", "--test", *config, str(rust_source), "-o", str(test_binary)], check=True
        )
        return subprocess.run([str(test_binary)], check=False).returncode


if __name__ == "__main__":
    raise SystemExit(main())
