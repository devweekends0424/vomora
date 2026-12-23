import json
import unittest

from offline_dependency_receipt import classify
from review_lock_change import compare, CRATES_IO


def lock(entries, format_version=4):
    lines = [f"version = {format_version}"]
    for name, version, source, checksum in entries:
        lines += ["[[package]]", f'name = "{name}"', f'version = "{version}"',
                  f'source = "{source}"', f'checksum = "{checksum}"']
    return "\n".join(lines).encode()


class LockComparison(unittest.TestCase):
    def test_v0765_source_version_and_checksum_only_are_distinct(self):
        before = lock([("alpha", "1.0.0", "git+https://synthetic-private-a.invalid", "a"),
                       ("beta", "1.0.0", CRATES_IO, "b"), ("gamma", "1.0.0", CRATES_IO, "a")])
        after = lock([("alpha", "1.0.0", "git+https://synthetic-private-b.invalid", "a"),
                      ("beta", "2.0.0", CRATES_IO, "c"), ("gamma", "1.0.0", CRATES_IO, "b")])
        got = compare(before, after)
        self.assertEqual([entry["kind"] for entry in got["classified_changes"]],
                         ["source_changed", "version_changed", "checksum_only"])
        self.assertNotIn("synthetic-private", json.dumps(got))

    def test_v0766_lock_format_changes_without_package_changes(self):
        rows = [("alpha", "1.0.0", CRATES_IO, "a")]
        got = compare(lock(rows, 3), lock(rows))
        self.assertEqual(got["lock_format"], {"before": 3, "after": 4, "changed": True})
        self.assertEqual(got["changed_package_names"], 0)

    def test_v0767_public_and_private_entries_have_independent_added_removed_caps(self):
        before = lock([(f"old-{i}", "1.0.0", CRATES_IO, "a") for i in range(4)])
        after = lock([(f"new-{i}", "2.0.0", CRATES_IO, "b") for i in range(3)]
                     + [("synthetic-private", "1.0.0", "registry+https://private.invalid", "x")])
        links = compare(before, after, 1, 2)["license_research_only"]
        self.assertEqual(links["added"], {"total": 3, "omitted": 2,
                                          "links": ["https://crates.io/crates/new-0/2.0.0"]})
        self.assertEqual(links["removed"]["omitted"], 2)
        self.assertEqual(len(links["removed"]["links"]), 2)


class OfflineReceipts(unittest.TestCase):
    def test_v0768_only_explicit_offline_cache_misses_are_reported(self):
        sample = """error: failed to download `synthetic-crate v1.2.0`
        Caused by:
          attempting to make an HTTP request, but --offline was specified
        error: failed to download `different-error v4.2.0`
        Caused by:
          permissions denied under /__vomora_fixture__/test-data
        """
        got = classify(sample, 101)
        self.assertEqual(got, {"status": "cache_miss_observed", "inventory_complete": False,
                               "missing": [{"name": "synthetic-crate", "version": "1.2.0"}]})
        self.assertEqual(classify(sample, 0)["missing"], [])
        self.assertEqual(classify("error: linker failed", 101)["status"], "failure_unclassified")
        self.assertNotIn("__vomora_fixture__", json.dumps(got))
