import json
from pathlib import Path
import tempfile
import unittest

from release_build_scratch import CLEANUP_JOURNAL, remove_selected
from scratch_inventory import inventory, minimize_roots


class ScratchDiagnostics(unittest.TestCase):
    def test_v0833_triage_never_probes_preserved_inputs_or_authorizes_cleanup(self):
        from scratch_inventory import storage_triage

        example = Path("synthetic/target")
        calls = []

        def verify(path):
            calls.append(path)
            if len(calls) > 1:
                raise ValueError("synthetic path detail")

        for kind in ("research", "creative", "unknown"):
            self.assertEqual(storage_triage(example, kind, verify),
                             {"decision": "preserve", "cleanup_authorized": False, "reclaim_bytes": None})
        self.assertEqual(calls, [])
        self.assertEqual(storage_triage(example, "build_scratch", verify)["decision"], "review_tool_owned_scratch")
        result = storage_triage(example, "build_scratch", verify)
        self.assertEqual(result, {"decision": "unverified_preserve", "cleanup_authorized": False, "reclaim_bytes": None})
        self.assertEqual(calls, [example, example])

    def test_v0800_interruption_requires_review_of_original_selection(self):
        with tempfile.TemporaryDirectory() as scratch:
            parent = Path(scratch)
            original = parent / "target"
            original.mkdir()
            other = parent / "unrelated"
            other.mkdir()
            attempts = []

            def interrupted(path):
                attempts.append(path)
                raise KeyboardInterrupt

            with self.assertRaisesRegex(ValueError, "interrupted"):
                remove_selected(original, original.stat(), remove=interrupted)
            with self.assertRaisesRegex(ValueError, "previous cleanup incomplete"):
                remove_selected(original, original.stat(), remove=interrupted)
            self.assertEqual(attempts, [original])
            self.assertTrue(other.exists())
            self.assertTrue((parent / CLEANUP_JOURNAL).is_file())

    def test_v0801_sparse_logical_and_allocated_are_labeled_separately(self):
        with tempfile.TemporaryDirectory() as scratch:
            root = Path(scratch)
            sample = root / "sparse"
            with sample.open("wb") as f:
                f.seek(1024 * 1024)
                f.write(b"x")
            data = inventory([root])
            self.assertEqual(data["logical_bytes"], 1024 * 1024 + 1)
            blocks = getattr(sample.stat(), "st_blocks", None)
            self.assertEqual(data["allocated_bytes"], None if blocks is None else blocks * 512)
            self.assertIn("not_reclaim", data["allocation_basis"])

    def test_v0802_duplicate_alias_resolver_and_descendant_count_once(self):
        with tempfile.TemporaryDirectory() as scratch:
            root = Path(scratch).resolve()
            child = root / "deps"
            child.mkdir()
            (child / "fixture").write_bytes(b"123")
            self.assertEqual(minimize_roots([root, child, root]), [root])
            alias = Path("/synthetic-alias")
            self.assertEqual(minimize_roots([root, alias], lambda p: root if p == alias else p), [root])
            result = inventory([child, root, root])
            self.assertEqual((result["root_count"], result["logical_bytes"]), (1, 3))

    def test_v0803_early_limits_and_unreadable_stays_unknown(self):
        with tempfile.TemporaryDirectory() as scratch:
            root = Path(scratch)
            (root / "entry").write_text("fixture")
            capped = inventory([root], max_entries=0)
            self.assertEqual(capped["reason_codes"], ["entry_limit"])
            deadline = inventory([root], seconds=1, clock=iter([0, 2]).__next__)
            self.assertEqual(deadline["reason_codes"], ["deadline"])
            def denied(_):
                raise PermissionError("synthetic path must not appear")
            unreadable = inventory([root], scan=denied)
            self.assertEqual(unreadable["reason_codes"], ["permission"])
            for report in (capped, deadline, unreadable):
                self.assertIsNone(report["logical_bytes"])
                self.assertIsNone(report["observed_logical_bytes"])
                self.assertNotIn("synthetic path", json.dumps(report))

    def test_v0804_hidden_scope_reports_exclusion_without_name(self):
        with tempfile.TemporaryDirectory() as scratch:
            root = Path(scratch)
            private = root / ".sensitive-looking-fixture"
            private.mkdir()
            (private / "hidden").write_bytes(b"secret")
            (root / "visible").write_bytes(b"x")
            sample = inventory([root], skip_hidden=True)
            self.assertEqual(sample["logical_bytes"], 1)
            self.assertEqual(sample["hidden_directories"], {"policy": "exclude", "excluded_count": 1})
            self.assertEqual(sample["reason_codes"], [])
            self.assertNotIn("sensitive-looking", json.dumps(sample))

    def test_v0805_skips_link_without_probing_target(self):
        from contextlib import nullcontext

        class LinkEntry:
            def is_symlink(self):
                return True

            def stat(self, **_):
                raise AssertionError("link target must not be inspected")

        with tempfile.TemporaryDirectory() as folder:
            result = inventory([Path(folder)], scan=lambda _: nullcontext([LinkEntry()]))
            self.assertEqual(result["excluded_symbolic_links"], 1)
            self.assertEqual(result["logical_bytes"], 0)

    def test_v0806_second_inventory_for_same_target_does_not_read(self):
        from unittest.mock import patch
        from release_build_scratch import create
        from scratch_inventory import selected_inventory

        with tempfile.TemporaryDirectory() as folder:
            with patch("tempfile.tempdir", folder):
                target = create()
                attempts = []

                def survey(paths, **_):
                    attempts.append(paths)
                    with self.assertRaisesRegex(ValueError, "scratch is busy"):
                        selected_inventory([target], survey=survey)
                    return {"status": "fixture"}

                self.assertEqual(selected_inventory([target], survey=survey), {"status": "fixture"})
                self.assertEqual(attempts, [[target]])

    def test_v0807_small_slow_scan_returns_deadline_not_size(self):
        with tempfile.TemporaryDirectory() as folder:
            root = Path(folder)
            (root / "tiny").write_bytes(b"a")
            sample = inventory([root], seconds=1, clock=iter([0, 0, 3]).__next__)
            self.assertEqual(sample["reason_codes"], ["deadline"])
            self.assertFalse(sample["space_limit_evaluated"])
            self.assertIsNone(sample["logical_bytes"])

    def test_v0808_shared_inode_counted_once_across_roots(self):
        import os

        with tempfile.TemporaryDirectory() as folder:
            root = Path(folder)
            old, new = root / "a", root / "b"
            old.mkdir()
            new.mkdir()
            target = old / "file"
            target.write_bytes(b"12345")
            os.link(target, new / "same-inode")
            result = inventory([old, new])
            self.assertEqual(result["root_count"], 2)
            self.assertEqual((result["logical_bytes"], result["duplicate_file_entries"]), (5, 1))

    def test_v0809_share_schema_discards_untrusted_extra_and_bad_types(self):
        from scratch_inventory import share_summary

        secret = "synthetic-token-user-/__vomora_fixture__/test-data"
        raw = dict(status="partial", reason_codes=["deadline", secret], hidden_directories={
            "policy": secret, "excluded_count": 2, "input_path": secret},
            root_count=1, observed_files=True, logical_bytes=secret, audio=secret,
            name=secret, api_key=secret, home=secret, transcript=secret)
        report = share_summary(raw)
        self.assertEqual(report["schema"], "vomora-scratch-support-v1")
        self.assertEqual(report["reason_codes"], ["deadline"])
        self.assertEqual(report["hidden_directories"], {"policy": None, "excluded_count": 2})
        self.assertIsNone(report["logical_bytes"])
        self.assertIsNone(report["observed_files"])
        self.assertNotIn(secret, json.dumps(report))
