import hashlib
import json
from pathlib import Path
import plistlib
import subprocess
import sys
import tempfile
import unittest

from package_input_manifest import completed_build
from test_package_input_manifest import build
from verify_app_provenance import verify


def sha(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


class BundleFixture(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.base = Path(self.temp.name).resolve()
        self.app = self.base / "Fixture.app"
        self.contents = self.app / "Contents"
        for child in ("MacOS", "Resources"):
            (self.contents / child).mkdir(parents=True)
        self.metadata = self.contents / "Info.plist"
        self.metadata.write_bytes(plistlib.dumps({"CFBundleExecutable": "fixture",
                                                "CFBundleShortVersionString": "0.2.2"}))
        self.binary = self.contents / "MacOS/fixture"
        # The checker must not execute this unrelated payload or require its permission.
        self.binary.write_bytes(b"post-sign fixture bytes, not executable")
        self.info = self.base / "build-info.json"
        self.build = self.base / "BUILD.json"
        self.embedded = self.contents / "Resources/build-inputs.json"
        self.manifest = self.base / "signed.sum"
        self.final = self.base / "FINAL.json"
        self.commit = "b" * 40
        self.record = dict(build(), build_id=self.commit, source_tree="clean")
        self.info_json = {"build_context": {"target_os": "macos", "build_id": self.commit,
                                            "application_version": "0.2.2", "target_arch": "aarch64"}}
        self.sync()

    def sync(self, *, manifest_extra=""):
        self.info.write_text(json.dumps(self.info_json))
        self.build.write_text(json.dumps(self.record))
        inputs, digest = completed_build(self.record)
        embedded = {"schema": 1, "inputs": inputs, "pre_sign_binary_sha256": digest}
        self.embedded.write_text(json.dumps(embedded))
        self.manifest.write_text("".join(f"{sha(f)}  {f.relative_to(self.contents)}\n"
                                         for f in (self.metadata, self.binary, self.embedded)) + manifest_extra)
        self.final.write_text(json.dumps({"schema": 1, "phase": "post_signing", "source_commit": self.commit,
            "signed_executable_sha256": sha(self.binary), "bundle_manifest_sha256": sha(self.manifest),
            "build_receipt_sha256": sha(self.build), "build_info_sha256": sha(self.info)}))

    def check(self, commit=None, pin=None):
        return verify(self.app, commit or self.commit, self.final, pin or sha(self.final),
                      self.manifest, self.build, self.info)

    def test_v0790_development_id_cannot_match_independent_standard_id(self):
        plist = plistlib.loads(self.metadata.read_bytes())
        plist["CFBundleIdentifier"] = "org.example.synthetic-dev"
        self.metadata.write_bytes(plistlib.dumps(plist))
        self.sync()
        args = (self.app, self.commit, self.final, sha(self.final), self.manifest,
                self.build, self.info)
        self.assertEqual(verify(*args)["bundle_variant"], "not_evaluated")
        with self.assertRaisesRegex(ValueError, "independently selected variant"):
            verify(*args, expected_bundle_id="org.example.synthetic-standard")
        self.assertEqual(verify(*args, expected_bundle_id="org.example.synthetic-dev")["bundle_variant"], "matched")

    def test_signed_and_pre_sign_hashes_are_not_conflated(self):
        out = self.check()
        self.assertNotEqual(out["pre_sign_binary_sha256"], out["signed_executable_sha256"])
        self.assertEqual(out["acceptance"], "not_evaluated")
        self.assertEqual(out["code_signature"], "not_evaluated")
        proc = subprocess.run([sys.executable, str(Path(__file__).with_name("verify_app_provenance.py")),
            str(self.app), "--expected-commit", self.commit, "--final-receipt", str(self.final),
            "--expected-final-receipt-sha256", sha(self.final), "--signed-manifest", str(self.manifest),
            "--build-receipt", str(self.build), "--build-info", str(self.info)], capture_output=True, check=True)
        self.assertEqual(json.loads(proc.stdout), out)

    def test_v0722_explicit_recorded_target_detects_candidate_executable_name_drift(self):
        self.record["binary_basename"] = "aivtuber"
        self.sync()
        with self.assertRaisesRegex(ValueError, "executable name differs"):
            self.check()
        new = self.binary.with_name("aivtuber")
        self.binary.rename(new)
        self.binary = new
        self.metadata.write_bytes(plistlib.dumps(
            {"CFBundleExecutable": "aivtuber", "CFBundleShortVersionString": "0.2.2"}))
        self.sync()
        self.assertEqual(self.check()["build_target_name"], "matched")

    def test_v0723_pre_sign_digest_cannot_replace_independent_post_sign_record(self):
        presign = b"synthetic pre-sign bytes only"
        self.record["binary_sha256"] = hashlib.sha256(presign).hexdigest()
        self.sync()
        expected_final = sha(self.final)
        self.binary.write_bytes(presign)
        self.assertEqual(sha(self.binary), self.record["binary_sha256"])
        with self.assertRaisesRegex(ValueError, "artifact does not match"):
            self.check(pin=expected_final)
        data = json.loads(self.final.read_text())
        data["phase"] = "pre_signing"
        self.final.write_text(json.dumps(data))
        with self.assertRaisesRegex(ValueError, "missing post-signing"):
            self.check()

    def test_v0725_same_basename_manifest_from_other_candidate_stays_on_hold(self):
        pin = sha(self.final)
        expected_manifest = sha(self.manifest)
        path_name = self.manifest.name
        self.assertEqual(self.check(pin=pin)["bundle_manifest_sha256"], expected_manifest)
        self.manifest.write_text(self.manifest.read_text().replace(
            sha(self.binary), hashlib.sha256(b"unrelated synthetic file").hexdigest()))
        self.assertEqual(self.manifest.name, path_name)
        with self.assertRaisesRegex(ValueError, "signed bundle manifest digest mismatch"):
            self.check(pin=pin)

    def test_wrong_old_request_and_hash_mismatch(self):
        with self.assertRaisesRegex(ValueError, "wrong source commit"):
            self.check("a" * 40)
        with self.assertRaisesRegex(ValueError, "final receipt digest mismatch"):
            self.check(pin="f" * 64)

    def test_dirty_and_historical_receipts_are_not_silently_clean(self):
        self.record["source_tree"] = "dirty_or_changed"
        self.sync()
        with self.assertRaisesRegex(ValueError, "dirty or unrecorded"):
            self.check()
        del self.record["source_tree"]
        self.sync()
        with self.assertRaisesRegex(ValueError, "dirty or unrecorded"):
            self.check()

    def test_mixed_build_info_and_unsigned_file_substitution(self):
        self.info_json["build_context"]["build_id"] = "a" * 40
        self.sync()
        with self.assertRaisesRegex(ValueError, "build-info is stale"):
            self.check()
        self.info_json["build_context"]["build_id"] = self.commit
        self.sync()
        self.binary.write_bytes(b"replacement signed candidate")
        with self.assertRaisesRegex(ValueError, "artifact does not match"):
            self.check()

    def test_manifest_and_embedded_guards(self):
        self.sync(manifest_extra=f"{'c' * 64}  ../outside\n")
        with self.assertRaisesRegex(ValueError, "unsafe signed manifest"):
            self.check()
        self.sync(manifest_extra=f"{sha(self.binary)}  macos/Fixture\n")
        with self.assertRaisesRegex(ValueError, "duplicate"):
            self.check()
        self.sync()
        self.embedded.write_bytes(b"{}")
        with self.assertRaisesRegex(ValueError, "artifact does not match"):
            self.check()

    def test_required_bundle_file_must_not_point_at_a_donor(self):
        donor = self.base / "donor"
        donor.write_bytes(self.binary.read_bytes())
        self.binary.unlink()
        self.binary.symlink_to(donor)
        with self.assertRaisesRegex(ValueError, "escapes"):
            self.check()
