"""Offline fixture suite for the developer release gate."""
import gzip
import hashlib
import json
import io
from pathlib import Path
import subprocess
import sys
import tarfile
import tempfile
import unittest
import zipfile
from unittest.mock import patch

import verify_source_release as gate

SCRIPT = Path(__file__).with_name("verify_source_release.py")
REQUIRED = ["Cargo.toml", "Cargo.lock", "src/main.rs", "README.md",
            "README.en.md", "LICENSE-MIT", "LICENSE-APACHE", "THIRD_PARTY_NOTICES.md"]


def digest(data):
    return hashlib.sha256(data).hexdigest()


class GateTests(unittest.TestCase):
    def check(self, extra=(), omit_manifest_entry=False, wrong_sha=False,
              manifest_wrong=False, zipped=False, link=False, omit=(), license_value="MIT OR Apache-2.0", structured=False):
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / ("fixture.zip" if zipped else "fixture.tar.gz")
            cargo = f'[package]\nlicense = "{license_value}"\n'.encode()
            rows = [(name, cargo if name == "Cargo.toml" else b"public source\n")
                    for name in REQUIRED if name not in omit] + list(extra)
            mr = rows[:1] if omit_manifest_entry else rows
            entries = [(name, "0" * 64 if manifest_wrong else digest(data)) for name, data in mr]
            manifest = "".join(f"{value}  {name}\n" for name, value in entries).encode()
            payload = rows + [("SHA256SUMS", manifest)]
            if zipped:
                with zipfile.ZipFile(path, "w") as archive:
                    for name, data in payload:
                        archive.writestr("source/" + name, data)
            else:
                with tarfile.open(path, mode="w:gz") as archive:
                    for name, data in payload:
                        member = tarfile.TarInfo("source/" + name)
                        member.size = len(data)
                        archive.addfile(member, io.BytesIO(data))
                    if link:
                        member = tarfile.TarInfo("source/src/mystery.rs")
                        member.type = tarfile.SYMTYPE
                        member.linkname = "main.rs"
                        archive.addfile(member)
            sha = "0" * 64 if wrong_sha else digest(path.read_bytes())
            args = [sys.executable, str(SCRIPT), str(path), "--sha256", sha, "--root", "source"]
            if structured:
                args.append("--json")
            return subprocess.run(args, capture_output=True, text=True, timeout=10)

    def test_two_formats(self):
        for zipped in (False, True):
            with self.subTest(zipped=zipped):
                self.assertEqual(self.check(zipped=zipped).returncode, 0)

    def test_hashes_and_manifest_coverage(self):
        for kw in ("omit_manifest_entry", "wrong_sha", "manifest_wrong"):
            with self.subTest(kw=kw):
                self.assertEqual(self.check(**{kw: True}).returncode, 1)

    def test_v0830_blocks_machine_copy_and_renamed_auth_configuration(self):
        for name in ("docs/settings.damaged-1-2.json", "docs/settings.BAK.json", "docs/local-exports/card.toml"):
            result = self.check(extra=[(name, b"{}")], structured=True)
            self.assertEqual(result.returncode, 1)
            self.assertNotIn(name, result.stdout + result.stderr)
        plain = b'{"model":"example","openai_compatible_api_key":""}'
        self.assertEqual(self.check(extra=[("docs/settings.example.json", plain)]).returncode, 0)
        marker = b'{"model":"example","openai_compatible_api_key":"INERT-FIXTURE-VALUE"}'
        for zipped in (False, True):
            result = self.check(extra=[("docs/settings.example.json", marker)], zipped=zipped, structured=True)
            self.assertEqual(result.returncode, 1)
            self.assertEqual(json.loads(result.stdout)["reason_code"], "private_config_values")
            self.assertNotIn("INERT-FIXTURE-VALUE", result.stdout + result.stderr)

    def test_block_paths_and_payloads(self):
        for name, body in [
            ("src/../helper.rs", b"text"),
            ("src/SETTINGS.JSON", b"{}"),
            ("assets/sim.vrm", b"pretend"),
            ("tools/Bundle.app/fixture.py", b"pass"),
            ("src/MAIN.rs", b"duplicate"),
            ("docs/sample.md", b"/" + b"Users" + b"/alice/project"),
            ("docs/sample.md", b"chat" + b"gpt"),
            ("docs/sample.md", b"-----BEGIN " + b"OPENSSH PRIVATE KEY-----"),
            ("src/mystery.rs", b"\x00unsigned binary"),
        ]:
            with self.subTest(name=name):
                proc = self.check(extra=[(name, body)])
                self.assertEqual(proc.returncode, 1)
                self.assertNotIn(name, proc.stderr)

    def test_v0698_both_license_texts_and_notices_required_in_either_format(self):
        for zipped in (False, True):
            for missing in ("LICENSE-MIT", "LICENSE-APACHE", "THIRD_PARTY_NOTICES.md"):
                with self.subTest(zipped=zipped, missing=missing):
                    result = self.check(zipped=zipped, omit=(missing,))
                    self.assertEqual(result.returncode, 1)
                    self.assertIn("licensing files are absent", result.stderr)

    def test_v0699_only_application_or_choice_is_accepted(self):
        for expression in ("MIT", "MIT AND Apache-2.0"):
            with self.subTest(expression=expression):
                result = self.check(license_value=expression)
                self.assertEqual(result.returncode, 1)
                self.assertIn("expected application license choice", result.stderr)
        self.assertEqual(self.check(license_value="MIT OR Apache-2.0").returncode, 0)

    def test_v0710_tiny_aggregate_budget_refuses_ordinary_small_members(self):
        # Exercise accounting before file streaming with ordinary 8-byte text.
        state = {"bytes": 0, "seen": set(), "hashes": {}, "manifest": None}
        with patch.object(gate, "MAX_FILE_BYTES", 8), patch.object(gate, "MAX_TOTAL_BYTES", 24):
            for i in range(3):
                gate.read_member(f"docs/{i}.md", "file", 8, lambda: io.BytesIO(b"sample!\n"), None, state)
            with self.assertRaises(gate.ArchiveInvalid) as raised:
                gate.read_member("docs/3.md", "file", 8, lambda: io.BytesIO(b"sample!\n"), None, state)
            self.assertEqual(raised.exception.code, "expanded_payload_limit")
            self.assertEqual(state["bytes"], 24)

    def test_v0711_v0713_roster_and_policy_are_same_for_zip_and_tar(self):
        reports = [json.loads(self.check(zipped=fmt, structured=True).stdout) for fmt in (False, True)]
        self.assertEqual(reports[0], reports[1])
        self.assertEqual(reports[0]["members"], sorted(REQUIRED))
        self.assertTrue(reports[0]["archive_sha256_matched"])
        self.assertEqual(reports[0]["policy_version"], gate.POLICY_VERSION)
        self.assertFalse(reports[0]["publication_approved"])
        wrong = self.check(wrong_sha=True, structured=True)
        result = json.loads(wrong.stdout)
        self.assertEqual(result["reason_code"], "archive_sha256_mismatch")
        self.assertNotIn("members", result)

    def test_reconcile_v0711_zip_tar_same_roster_and_rejection(self):
        extras = [("docs/fixture.md", b"synthetic documentation"),
                  ("tools/fixture.py", b"pass\n")]
        reports = []
        for zipped in (False, True):
            proc = self.check(extra=extras, zipped=zipped, structured=True)
            self.assertEqual(proc.returncode, 0, proc.stderr)
            reports.append(json.loads(proc.stdout))
            blocked = self.check(extra=extras + [("docs/settings.json", b"{}")],
                                 zipped=zipped, structured=True)
            self.assertEqual(blocked.returncode, 1)
            self.assertNotIn("members", json.loads(blocked.stdout))
        self.assertEqual(reports[0]["members"], sorted(REQUIRED + [x[0] for x in extras]))
        self.assertEqual(reports[0], reports[1])

    def test_reconcile_v0713_policy_version_independent_of_archive_hash(self):
        for zipped in (False, True):
            ok = self.check(zipped=zipped, structured=True)
            bad = self.check(zipped=zipped, structured=True, wrong_sha=True)
            self.assertEqual((ok.returncode, bad.returncode), (0, 1))
            passed, rejected = json.loads(ok.stdout), json.loads(bad.stdout)
            self.assertEqual(passed["policy_version"], gate.POLICY_VERSION)
            self.assertEqual(rejected["policy_version"], gate.POLICY_VERSION)
            self.assertTrue(passed["archive_sha256_matched"])
            self.assertEqual(rejected["reason_code"], "archive_sha256_mismatch")
            self.assertNotIn("members", rejected)
            self.assertFalse(passed["runtime_verified"])
            self.assertFalse(rejected["publication_approved"])

    def test_v0712_model_forms_are_not_source_even_with_ordinary_text_body(self):
        for suffix in gate.MODEL_SUFFIXES:
            for parts in [("docs", "fixture"+suffix.upper()), ("docs", "folder"+suffix, "sample.md")]:
                with self.subTest(parts=parts):
                    with self.assertRaises(gate.ArchiveInvalid) as raised:
                        gate.source_path(parts)
                    self.assertEqual(raised.exception.code, "model_not_source")
        for suffix in (".safetensors", ".vrm", ".gguf"):
            proc = self.check(extra=[("assets/sample"+suffix, b"not a model")], structured=True)
            self.assertEqual(json.loads(proc.stdout)["reason_code"], "model_not_source")

    def test_v0714_distinct_benign_bad_archive_categories(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            packed = io.BytesIO()
            with tarfile.open(fileobj=packed, mode="w:gz") as archive:
                payload = b"ordinary tiny fixture\n"
                row = tarfile.TarInfo("source/docs/fixture.md")
                row.size = len(payload)
                archive.addfile(row, io.BytesIO(payload))
            cases = [
                ("truncated.tar.gz", packed.getvalue()[:-4], "gzip_truncated"),
                ("not-a-tar.tar.gz", gzip.compress(b"ordinary text, not tar"), "tar_invalid"),
                ("not-a-zip.zip", b"ordinary text, not zip", "zip_invalid"),
            ]
            for name, blob, reason in cases:
                with self.subTest(name=name):
                    path = root / name
                    path.write_bytes(blob)
                    run = subprocess.run([sys.executable,str(SCRIPT),str(path),
                                          "--sha256",digest(blob),"--root","source","--json"],
                                         capture_output=True,text=True,timeout=10)
                    self.assertEqual(run.returncode, 1)
                    self.assertEqual(json.loads(run.stdout)["reason_code"],reason)
                    self.assertEqual(run.stderr, "")
                    self.assertNotIn(name, run.stdout)

    def test_v0715_canonically_equivalent_unicode_filename_pair_holds(self):
        import unicodedata
        nfc = unicodedata.normalize("NFC", "docs/カフェé.md")
        nfd = unicodedata.normalize("NFD", nfc)
        self.assertNotEqual(nfc, nfd)
        for zipped in (False, True):
            with self.subTest(zipped=zipped):
                proc = self.check(extra=[(nfc, b"one"), (nfd, b"two")],
                                  zipped=zipped, structured=True)
                result = json.loads(proc.stdout)
                self.assertEqual(proc.returncode, 1)
                self.assertEqual(result["status"], "rejected")
                self.assertNotIn("members", result)

    def test_no_links(self):
        self.assertEqual(self.check(link=True).returncode, 1)


if __name__ == "__main__":
    unittest.main()
