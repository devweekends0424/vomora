import csv
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest


class ExportTests(unittest.TestCase):
    def share_cli(self, records, *args):
        with tempfile.TemporaryDirectory() as tmp:
            source, output = Path(tmp) / "synthetic.jsonl", Path(tmp) / "export"
            source.write_text("\n".join(json.dumps(event) for event in records))
            script = Path(__file__).with_name("export_latency_diagnostics.py")
            run = subprocess.run([sys.executable, str(script), str(source), "--build", "abc1234",
                                  "--output", str(output), "--share", "--end-unix-ms", "100000000",
                                  *args], capture_output=True, text=True, timeout=10)
            return run, output.read_text() if output.exists() else None

    @staticmethod
    def event(timestamp, outcome="speech_failed"):
        return dict(component="latency", event="reply_latency", timestamp_unix_ms=timestamp,
                    summary="fixture-name", details=dict(outcome=outcome, tts_route="=1+1"))

    def test_v0820_aggregate_and_v0821_default_range(self):
        run, out = self.share_cli([self.event(100000000), self.event(99100000),
                                   self.event(96400000), self.event(None), self.event(100000001)])
        self.assertEqual(run.returncode, 0, run.stderr)
        self.assertNotIn("fixture-name", out)
        self.assertNotIn("100000000", out)
        data = json.loads(out)
        self.assertEqual(data["window_minutes"], 60)
        self.assertEqual([r["observed"] for r in data["buckets"]], [1, 1, 0, 0])
        self.assertEqual((data["unknown"], data["future"]), (1, 1))

    def test_v0821_explicit_range_and_limit(self):
        run, out = self.share_cli([self.event(99100000)], "--minutes", "15")
        self.assertEqual(run.returncode, 0, run.stderr)
        self.assertEqual([r["observed"] for r in json.loads(out)["buckets"]], [0])
        run, out = self.share_cli([], "--minutes", "1441")
        self.assertEqual(run.returncode, 2)
        self.assertIsNone(out)

    def test_v0822_distinguishes_zero_failures_and_missing(self):
        for expected, coverage, missing, empty in [
            (None, "unknown", None, None), (1, "complete", 0, 0), (3, "partial", 2, None),
        ]:
            with self.subTest(expected=expected):
                flags = [] if expected is None else ["--expected", str(expected)]
                run, out = self.share_cli([self.event(100000000, "output_observed")], *flags)
                self.assertEqual(run.returncode, 0, run.stderr)
                data = json.loads(out)
                self.assertEqual((data["coverage"], data["missing"]), (coverage, missing))
                self.assertEqual([r["failures"] for r in data["buckets"]], [0, empty, empty, empty])

    def test_v0823_csv_only_fixed_categories_and_counts(self):
        run, out = self.share_cli([self.event(100000000), self.event(99999000, "=1+1")], "--csv")
        self.assertEqual(run.returncode, 0, run.stderr)
        rows = list(csv.DictReader(out.splitlines()))
        self.assertNotIn("=1+1", out)
        self.assertEqual((rows[0]["observed"], rows[0]["failures"], rows[0]["unknown"]), ("1", "1", "1"))
        self.assertEqual((rows[1]["observed"], rows[1]["failures"]), ("0", ""))

    def test_v0831_no_viewer_comment_body_even_when_headings_match(self):
        repeated = [dict(component="chat", event="viewer_comment", timestamp_unix_ms=100000000,
                         summary="viewer-heading-fixture", details={"text": value, "outcome": "speech_failed"})
                    for value in ("fixture-first-body", "fixture-second-body")]
        sample = self.event(100000000)
        sample["details"]["viewer_comment"] = "fixture-attached-body"
        for flags in ([], ["--csv"]):
            run, received = self.share_cli([sample, *repeated], *flags)
            baseline, expected = self.share_cli([self.event(100000000)], *flags)
            self.assertEqual((run.returncode, baseline.returncode), (0, 0))
            self.assertEqual(received, expected)
            self.assertNotIn("fixture-", received)

    def test_v0654_shared_fixture_agrees_on_overlap(self):
        fixture = Path(__file__).resolve().parents[1] / "docs/fixtures/latency-export-compat.jsonl"
        script = Path(__file__).with_name("export_latency_diagnostics.py")
        with tempfile.TemporaryDirectory() as tmp:
            output = Path(tmp) / "export.json"
            run = subprocess.run(
                [sys.executable, str(script), str(fixture), "--build", "abc1234",
                 "--output", str(output)],
                capture_output=True, text=True, timeout=10,
            )
            self.assertEqual(run.returncode, 0, run.stderr)
            self.assertEqual(json.loads(output.read_text())["failures"], [
                {"build": "abc1234", "stage": "tts", "outcome": "speech_failed",
                 "route": None, "elapsed_ms": 0},
                {"build": "abc1234", "stage": "reply", "outcome": "reply_failed",
                 "route": "macos_say", "elapsed_ms": 40},
                {"build": "abc1234", "stage": "tts", "outcome": "speech_failed",
                 "route": None, "elapsed_ms": None},
            ])

    def test_cli_allowlist_blocks_private_text_and_prevents_overwrite(self):
        with tempfile.TemporaryDirectory() as tmp:
            log, out = Path(tmp) / "events.jsonl", Path(tmp) / "summary.json"
            full = {
                "component": "latency", "event": "reply_latency", "timestamp_unix_ms": 456,
                "process_id": 789, "summary": "private conversation",
                "details": {"outcome": "speech_failed", "tts_route": "/"+ "Users" + "/alice/voice",
                            "text": "private conversation", "start_to_terminal_ms": 200, "turn_id": 2},
            }
            log.write_text(json.dumps(full) + "\n" + json.dumps({"event": "startup", "private": "ignore me"}))
            script = Path(__file__).with_name("export_latency_diagnostics.py")
            cmd = [sys.executable, str(script), str(log), "--build", "abc1234", "--output", str(out)]
            proc = subprocess.run(cmd, capture_output=True, text=True)
            self.assertEqual(proc.returncode, 0, proc.stderr)
            expected = {"failures": [{"build": "abc1234", "stage": "tts", "outcome": "speech_failed",
                                     "route": None, "elapsed_ms": 200}]}
            self.assertEqual(json.loads(out.read_text()), expected)
            self.assertEqual(subprocess.run(cmd, capture_output=True).returncode, 1)
            self.assertEqual(json.loads(out.read_text()), expected)


if __name__ == "__main__":
    unittest.main()
