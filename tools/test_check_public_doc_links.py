from pathlib import Path
import tempfile
import unittest

from check_public_doc_links import (DEFAULT_DOCS, check, check_first_run_labels, heading_ids,
                                    issue_summary, missing_settings_labels, release_doc_checks, tracked_paths)


class PublicDocs(unittest.TestCase):
    def test_v0672_case_mismatch_is_rejected_without_using_filesystem_case_rules(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "README.md").write_text(
                "[誤り](Help.md#日本語)\n[正しい](HELP.md#%E6%97%A5%E6%9C%AC%E8%AA%9E)\n",
                encoding="utf-8",
            )
            (root / "HELP.md").write_text("## 日本語\n", encoding="utf-8")
            self.assertEqual(check(root, ["README.md"], {"README.md", "HELP.md"}),
                             [("README.md", 1, "path-case-mismatch")])

    def test_v0673_old_fragments_and_v0674_direct_english_recovery(self):
        root = Path(__file__).resolve().parents[1]
        self.assertEqual(check(root, ["README.md", "README.en.md", "HELP.md"], tracked_paths(root)), [])
        ja = (root / "README.md").read_text(encoding="utf-8")
        en = (root / "README.en.md").read_text(encoding="utf-8")
        self.assertTrue({"022の変更", "ローカルで試す", "ローカルllmを選ぶ"} <= heading_ids(ja))
        self.assertIn("](HELP.md#local-model-server-not-running)", en)
        src = (root / "src/main.rs").read_text(encoding="utf-8")
        for label in ("Choose VRM", "Local AI", "List models (no generation)"):
            self.assertIn(f'"{label}"', src)

    def test_v0675_missing_english_label_cannot_pass_on_bare_text(self):
        self.assertEqual(missing_settings_labels(
            ("Choose VRM", "Bogus Label"), 'ui.button(tr("VRMを選ぶ", "Choose VRM"));',
            'println!("Bogus Label");'), ("Bogus Label",))
        self.assertEqual(check_first_run_labels(Path(__file__).resolve().parents[1]), ())

    def test_v0676_both_languages_link_to_same_requirements_row(self):
        root = Path(__file__).resolve().parents[1]
        ja, en = (root / "HELP.md").read_text(encoding="utf-8").split("## English", 1)
        shared = "docs/FEATURE-REQUIREMENTS.md"
        self.assertIn(f"]({shared})", ja)
        self.assertIn(f"]({shared})", en)
        table = (root / shared).read_text(encoding="utf-8")
        marker = "先行Mac版で表示。Linuxビルドの記録あり。現候補のGUIは未検収。 / Earlier Mac display and Linux build evidence; current candidate GUI unverified."
        self.assertEqual(table.count(marker), 1)
        changed = table.replace(marker, "新しい検収 / New evidence")
        self.assertEqual(changed.count("新しい検収 / New evidence"), 1)
        for goal in ("VRM表示のみ / Avatar display only", "ローカル文字会話 / Local text chat",
                     "OBS取り込み・配信 / OBS capture or streaming"):
            self.assertEqual(table.count(goal), 1)

    def test_v0677_v0679_license_and_distribution_paths_are_separate(self):
        root = Path(__file__).resolve().parents[1]
        self.assertEqual(check(root, DEFAULT_DOCS, tracked_paths(root)), [])
        for readme in ("README.md", "README.en.md"):
            doc = (root / readme).read_text(encoding="utf-8")
            self.assertIn("](THIRD_PARTY_NOTICES.md)", doc)
            self.assertIn("](docs/FEATURE-REQUIREMENTS.md)", doc)
            self.assertIn("](docs/VRM.md)", doc)
        notices = (root / "THIRD_PARTY_NOTICES.md").read_text(encoding="utf-8")
        self.assertIn("](crates/bevy_vrm1/LICENSE-APACHE2)", notices)
        self.assertIn("](vendor/candle-transformers/LICENSE-APACHE)", notices)

    def test_v0702_docs_only_release_still_checks_links_and_license_declaration(self):
        root = Path(__file__).resolve().parents[1]
        tracked = tracked_paths(root)
        self.assertEqual(release_doc_checks(root, tracked), [])
        with self.assertRaisesRegex(ValueError, "missing tracked licensing"):
            release_doc_checks(root, tracked - {"LICENSE-APACHE"})

    def test_v0716_full_warning_count_while_output_is_bounded(self):
        issues = [("synthetic.md", i, "not-tracked") for i in range(1, 132)]
        short = issue_summary(issues)
        self.assertEqual(len(short), 13)
        self.assertEqual(short[-1], "ISSUES: total=131, shown=12, omitted=119")
        self.assertEqual(len(issue_summary(issues, None)), 132)

    def test_code_is_not_an_anchor_and_duplicate_suffixes_are_stable(self):
        self.assertEqual(heading_ids("### A / B\n```md\n# Fake\n```\n## A / B\n"), {"a--b", "a--b-1"})


if __name__ == "__main__":
    unittest.main()
