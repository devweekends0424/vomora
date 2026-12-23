import unittest

from reply_latency_benchmark import summarize


def suite():
    return [
        {
            "trial": str(i + 1),
            "outcome": "valid" if i < 18 else ("silence" if i == 18 else "filler_only"),
            "first_perceived_ms": str(1000 + i * 50) if i < 18 else "",
            "natural": "yes" if i < 18 else "unknown",
            "memory_pressure": "warning" if i == 18 else "normal",
        }
        for i in range(20)
    ]


class SummaryTests(unittest.TestCase):
    def test_p50_p90_conditional_and_failures_stay_in_denominator(self):
        s = summarize(suite(), "audible", "warm")
        self.assertEqual(s["trial_count"], 20)
        self.assertEqual(s["valid_latency_count"], 18)
        self.assertEqual(s["p50_valid_ms"], 1400)
        self.assertEqual(s["p90_valid_ms"], 1800)
        self.assertEqual(s["valid_within_2s"], 18)
        self.assertEqual(s["outcomes"]["filler_only"], 1)
        self.assertEqual(s["memory_pressure"]["warning"], 1)
        self.assertTrue(s["audible_target_met"])

    def test_proxy_and_synthetic_cannot_pass_audible_goal(self):
        for mode in ("app_proxy", "synthetic"):
            self.assertIsNone(summarize(suite(), mode, "cold")["audible_target_met"])

    def test_slow_answer_and_twenty_invalid(self):
        rows = suite()
        rows[17]["first_perceived_ms"] = "2001"
        self.assertFalse(summarize(rows, "audible", "warm")["audible_target_met"])
        for row in rows:
            row["outcome"], row["first_perceived_ms"] = "failed", ""
        s = summarize(rows, "audible", "warm")
        self.assertEqual(s["valid_within_2s"], 0)
        self.assertIsNone(s["p50_valid_ms"])
        self.assertIsNone(s["p90_valid_ms"])

    def test_missing_duplicate_and_private_extra_field_are_rejected(self):
        with self.assertRaises(ValueError):
            summarize(suite()[:-1], "audible", "warm")
        rows = suite()
        rows[-1]["trial"] = rows[0]["trial"]
        with self.assertRaises(ValueError):
            summarize(rows, "audible", "warm")
        rows = suite()
        rows[0]["private"] = "user-private"
        with self.assertRaises(ValueError):
            summarize(rows, "audible", "warm")


if __name__ == "__main__":
    unittest.main()
