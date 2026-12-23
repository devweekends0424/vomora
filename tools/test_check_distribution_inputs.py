import copy
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

from check_distribution_inputs import assess


def manifest():
    return {"schema": 1, "allowed_expressions": ["MIT", "MIT OR Apache-2.0"],
            "baseline_direct": [], "candidate_direct": [], "font_assets": [], "font_receipts": [],
            "vrm_assets": [], "vrm_redistribution_receipts": []}


class DistributionInputs(unittest.TestCase):
    def test_v0692_changed_compound_expression_requires_exact_allowlist_match(self):
        record = manifest()
        baseline = {"package": "dummy-dependency", "version": "1.0", "license": "MIT"}
        record["baseline_direct"] = [baseline]
        record["candidate_direct"] = [dict(baseline, license="MIT AND Apache-2.0")]
        report = assess(record)
        self.assertFalse(report["publication_approved"])
        self.assertEqual(report["state"], "HOLD")
        self.assertEqual(report["direct_dependency_changes"][0]["state"], "HOLD")
        record["candidate_direct"] = [dict(baseline, license="MIT OR Apache-2.0")]
        self.assertEqual(assess(record)["state"], "REVIEW_REQUIRED")

    def test_v0693_font_notice_must_match_exact_asset_digest(self):
        record = manifest()
        font = {"asset": "fixture-font", "sha256": "a" * 64}
        record["font_assets"] = [font]
        self.assertEqual(assess(record)["state"], "HOLD")
        record["font_receipts"] = [dict(font, notice=None)]
        self.assertEqual(assess(record)["font_notices"][0]["reason"], "missing_notice")
        record["font_receipts"] = [dict(font, notice="font-NOTICE", reviewer="fixture-reviewer", checked_on="2026-12-22")]
        self.assertEqual(assess(record)["font_notices"][0]["state"], "RECEIPT_MATCH_ONLY")
        record["font_assets"] = [dict(font, sha256="b" * 64)]
        self.assertEqual(assess(record)["state"], "HOLD")

    def test_v0694_unknown_vrm_is_out_of_candidate_even_when_code_unchanged(self):
        record = manifest()
        asset = {"asset": "fixture-avatar", "sha256": "c" * 64}
        record["vrm_assets"] = [asset]
        record["vrm_redistribution_receipts"] = [dict(asset, permission="unknown", notice="vrm-NOTICE", reviewer="fixture-reviewer", checked_on="2026-12-22")]
        report = assess(record)
        self.assertEqual(report["state"], "HOLD")
        self.assertEqual(report["vrm_redistribution"][0]["state"], "EXCLUDED")
        self.assertEqual(report["direct_dependency_changes"], [])
        revised = copy.deepcopy(record)
        revised["vrm_redistribution_receipts"][0]["permission"] = "confirmed"
        self.assertFalse(assess(revised)["publication_approved"])
        self.assertEqual(assess(revised)["state"], "REVIEW_REQUIRED")

    def test_v0695_framework_notice_does_not_follow_a_new_version_or_digest(self):
        record = manifest()
        fw = {"asset": "syphon-fixture", "sha256": "d" * 64, "version": "1.0"}
        record["framework_assets"] = [fw]
        record["framework_receipts"] = [dict(fw, notice="syphon-fixture-NOTICE",
                                               reviewer="fixture-reviewer", checked_on="2026-12-22")]
        self.assertEqual(assess(record)["framework_notices"][0]["state"], "RECEIPT_MATCH_ONLY")
        for update in ({"version": "1.1"}, {"sha256": "e" * 64}):
            record["framework_assets"] = [dict(fw, **update)]
            self.assertEqual(assess(record)["state"], "HOLD")

    def test_v0697_blank_reviewer_invalid_date_and_mismatched_digest_hold(self):
        record = manifest()
        font = {"asset": "fixture-font", "sha256": "a" * 64}
        record["font_assets"] = [font]
        receipt = dict(font, notice="font-NOTICE", reviewer="fixture-reviewer", checked_on="2026-12-22")
        for update in ({"reviewer": ""}, {"checked_on": "2026-02-30"}, {"sha256": "b" * 64}):
            record["font_receipts"] = [dict(receipt, **update)]
            self.assertEqual(assess(record)["state"], "HOLD")
        record["font_receipts"] = [receipt]
        self.assertFalse(assess(record)["publication_approved"])
        self.assertEqual(assess(record)["state"], "REVIEW_REQUIRED")

    def test_cli_refuses_duplicate_json_key_without_writing_files(self):
        with tempfile.TemporaryDirectory() as tmp:
            evidence = Path(tmp) / "fixture.json"
            evidence.write_text('{"schema":1,"schema":2}', encoding="utf-8")
            code = subprocess.run([sys.executable, str(Path(__file__).with_name(
                "check_distribution_inputs.py")), str(evidence)],
                capture_output=True, text=True, timeout=10)
            self.assertEqual(code.returncode, 2, code.stderr)
            self.assertEqual(json.loads(code.stdout)["state"], "INVALID")
            self.assertEqual(list(Path(tmp).iterdir()), [evidence])


if __name__ == "__main__":
    unittest.main()
