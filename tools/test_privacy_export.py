"""Offline fixtures only. No real account, network or existing Git tree."""
import hashlib
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
import privacy_export as policy

SCRIPT=Path(__file__).with_name("privacy_export.py")

class PrivacyTests(unittest.TestCase):
    def create(self, directory, extras=None):
        repo=directory/"repo";repo.mkdir()
        def g(*args):
            return subprocess.check_output(["git","-C",str(repo),*args],text=True,stderr=subprocess.DEVNULL).strip()
        g("init","-q","--template=")
        baseline={name:"public source\n" for name in policy.REQUIRED}
        baseline["Cargo.toml"]='[package]\nlicense = "MIT OR Apache-2.0"\n'
        baseline.update(extras or {})
        for name,body in baseline.items():
            file=repo/name;file.parent.mkdir(parents=True,exist_ok=True);file.write_text(body)
        g("add",".");g("-c","user.name=Fixture","-c","user.email=fixture@invalid","-c","commit.gpgsign=false","commit","-qm","fixture")
        return repo,g("rev-parse","HEAD")

    def run_cli(self,repo,commit,*extra):
        result=subprocess.run([sys.executable,"-B",str(SCRIPT),"--repository",str(repo),"--commit",commit,*map(str,extra)],capture_output=True,text=True,timeout=20)
        return result,json.loads(result.stdout)

    def approve_fixture_roster(self, repo, commit, folder, *extra):
        template=folder/"review.json"
        proc,report=self.run_cli(repo,commit,*extra,"--review-template",template)
        self.assertEqual(proc.returncode,0,proc.stdout+proc.stderr)
        data=json.loads(template.read_text())
        self.assertFalse(data["reviewed"])
        # Only synthetic fixture bytes are present in this temporary repository.
        data["reviewed"]=True
        template.write_text(json.dumps(data))
        template.chmod(0o600)
        return template

    def test_exclude_private_files_without_reading_or_exporting(self):
        with tempfile.TemporaryDirectory() as tmp:
            d=Path(tmp);secret="INERT"+"-PRIVATE-12345"
            repo,commit=self.create(d,{"profile/settings.json":secret,".env":secret,"target/output":secret,"docs/fixtures/example.json":"{}"})
            (repo/"untracked.txt").write_text(secret)
            stage=d/"stage";stage.mkdir(mode=0o700)
            dst=stage/"public.tar.gz"
            review=self.approve_fixture_roster(repo,commit,stage)
            proc,report=self.run_cli(repo,commit,"--review-manifest",review,"--output",dst)
            self.assertEqual(proc.returncode,0,proc.stdout+proc.stderr)
            self.assertNotIn(secret,proc.stdout+proc.stderr)
            self.assertEqual(report["excluded"]["private_or_generated_class"],3)
            self.assertFalse(report["publication_approved"])
            import tarfile
            with tarfile.open(dst) as archive:
                names=archive.getnames()
                self.assertIn("vomora/docs/fixtures/example.json",names)
                self.assertNotIn("vomora/.env",names)
                self.assertNotIn("vomora/untracked.txt",names)
                self.assertNotIn("vomora/profile/settings.json",names)
            self.assertEqual((repo/"profile/settings.json").read_text(),secret)
            old=hashlib.sha256(dst.read_bytes()).hexdigest()
            repeat,_=self.run_cli(repo,commit,"--review-manifest",review,"--output",dst)
            self.assertNotEqual(repeat.returncode,0)
            self.assertEqual(hashlib.sha256(dst.read_bytes()).hexdigest(),old)

    def test_nested_credentials_and_absolute_paths_hold_with_no_values_or_output(self):
        with tempfile.TemporaryDirectory() as tmp:
            d=Path(tmp);secret="SYNTHETIC"+"-ABC1234"
            local="/"+"Users"+"/fixture-person/hidden"
            repo,commit=self.create(d,{"docs/fixture.json":json.dumps({"outer":[{"password":secret}]}),
                                       "src/fixture.rs":f'const LOCAL: &str = "{local}";'})
            stage=d/"stage";stage.mkdir(mode=0o700)
            dst=stage/"blocked.tar.gz"
            proc,report=self.run_cli(repo,commit,"--output",dst)
            self.assertEqual(proc.returncode,1)
            self.assertEqual(report["state"],"HOLD")
            self.assertFalse(dst.exists())
            combined=proc.stdout+proc.stderr
            self.assertNotIn(secret,combined);self.assertNotIn(local,combined)
            reasons={r for f in report["findings"] for r in f["reasons"]}
            self.assertTrue({"credential_field","local_absolute_path"}<=reasons)

    def test_markers_credential_url_and_private_ip(self):
        marker="fixture"+"-owner-identifier"
        from ipaddress import IPv4Address
        from urllib.parse import urlunsplit
        userinfo = ":".join(("fixture-user", "fixture-pass"))
        target = urlunsplit(("https", userinfo + "@" + "privacy-fixture.invalid", "/v1", "", ""))
        body = "\n".join((target, str(IPv4Address(bytes((10, 211, 31, 17)))), marker)).encode()
        self.assertTrue({"credential_url","private_network_address","user_private_marker"}<=policy.find_content("src/a.rs",body,(marker,)))
        self.assertEqual(policy.find_content("src/a.rs",b"http://127.0.0.1:1234",()),set())

    def test_structured_toml_plist_and_jsonl_credentials(self):
        import plistlib
        dummy="INERT"+"-ABC"
        for name,body in [("docs/config.toml",('[nested]\nclient_secret = "'+dummy+'"').encode()),
                          ("docs/data.plist",plistlib.dumps({"nested":{"refresh_token":dummy}})),
                          ("docs/data.jsonl",json.dumps({"k":[{"api_key":dummy}]}).encode())]:
            self.assertIn("credential_field",policy.find_content(name,body,()),name)

    def test_unknown_source_and_link_fail_closed(self):
        with tempfile.TemporaryDirectory() as tmp:
            d=Path(tmp);repo,commit=self.create(d,{"unapproved.bin":"ordinary fixture"})
            proc,report=self.run_cli(repo,commit)
            self.assertEqual(proc.returncode,1)
            self.assertIn("unapproved_source_path",{r for f in report["findings"] for r in f["reasons"]})
            # Explicit private marker file is required to be outside Git and owner-only.
            marker=d/"markers.txt";marker.write_text("fixture-owner\n");marker.chmod(0o644)
            proc,_=self.run_cli(repo,commit,"--private-markers",marker)
            self.assertEqual(proc.returncode,2)

    def test_symlink_and_inside_repository_output_hold(self):
        with tempfile.TemporaryDirectory() as tmp:
            d=Path(tmp);repo,commit=self.create(d)
            stage=repo/"stage";stage.mkdir(mode=0o700)
            proc,_=self.run_cli(repo,commit,"--output",stage/"no.tar.gz")
            self.assertEqual(proc.returncode,2)
            self.assertFalse((stage/"no.tar.gz").exists())
            (repo/"docs").mkdir()
            (repo/"docs"/"link.md").symlink_to("../README.md")
            def g(*args):
                return subprocess.check_output(["git","-C",str(repo),*args],text=True,stderr=subprocess.DEVNULL).strip()
            g("add","docs/link.md")
            g("-c","user.name=Fixture","-c","user.email=fixture@invalid","-c","commit.gpgsign=false","commit","-qm","link fixture")
            proc,report=self.run_cli(repo,g("rev-parse","HEAD"))
            self.assertEqual(proc.returncode,1)
            self.assertIn("link_submodule_or_special",{r for f in report["findings"] for r in f["reasons"]})

    def test_encoded_paths_and_duplicate_credential_keys_hold(self):
        data=('%2f'+'Users'+'%2ffixture%2fhidden').encode()
        self.assertIn("local_absolute_path",policy.find_content("docs/readme.md",data,()))
        key="pass"+"word"
        duplicate=('{ "'+key+'": "fixture-value", "'+key+'": "" }').encode()
        self.assertIn("uninspectable_structured_data",policy.find_content("docs/example.json",duplicate,()))
        escaped=(r'{"nested":"\u002f'+"Users"+r'\u002ffixture\u002fhidden"}').encode()
        self.assertIn("local_absolute_path",policy.find_content("docs/example.json",escaped,()))

    def test_location_only_and_synthetic_triage_never_waives_hold(self):
        body=("ordinary\nfixture = "+"/"+"Users"+"/fixture-person/private\n").encode()
        reasons=policy.find_content("tools/test_case.py",body,())
        locations=policy.line_locations("tools/test_case.py",body,(),reasons)
        self.assertEqual(locations["local_absolute_path"],[2])
        self.assertEqual(policy.review_hint("tools/test_case.py",body,locations),"test_or_fixture_review_required")
        self.assertIn("local_absolute_path",reasons)

    def test_redaction_plan_exact_copy_and_stale_or_incomplete_plan_hold(self):
        with tempfile.TemporaryDirectory() as tmp:
            root=Path(tmp); secret="fixture"+"-secret-867"
            body='{"password":"'+secret+'"}'
            repo,commit=self.create(root,{"docs/fixture.json":body})
            stage=root/"stage";stage.mkdir(mode=0o700)
            plan=root/"plan.json"
            row={"path":"docs/fixture.json","source_sha256":hashlib.sha256(body.encode()).hexdigest(),
                 "replacements":[{"find":secret,"replace":"<redacted>","count":1}]}
            def write():
                plan.write_text(json.dumps({"schema":1,"files":[row]}))
                plan.chmod(0o600)
            write()
            dst=stage/"clean.tar.gz"
            review=self.approve_fixture_roster(repo,commit,stage,"--redaction-plan",plan)
            proc,report=self.run_cli(repo,commit,"--redaction-plan",plan,"--review-manifest",review,"--output",dst)
            self.assertEqual(proc.returncode,0,proc.stdout+proc.stderr)
            self.assertEqual(report["redacted_count"],1)
            self.assertTrue(report["build_review_required"])
            self.assertNotIn(secret,proc.stdout+proc.stderr)
            self.assertEqual((repo/"docs/fixture.json").read_text(),body)
            import tarfile
            with tarfile.open(dst) as a:
                self.assertNotIn(secret,a.extractfile("vomora/docs/fixture.json").read().decode())
            row["source_sha256"]="0"*64;write()
            blocked=stage/"blocked.tar.gz"
            proc,report=self.run_cli(repo,commit,"--redaction-plan",plan,"--output",blocked)
            self.assertEqual(proc.returncode,1)
            self.assertFalse(blocked.exists())
            self.assertIn("redaction_plan_mismatch",{r for f in report["findings"] for r in f["reasons"]})
            row["source_sha256"]=hashlib.sha256(body.encode()).hexdigest()
            row["replacements"][0]["replace"]="still-inert-but-not-empty";write()
            proc,report=self.run_cli(repo,commit,"--redaction-plan",plan,"--output",blocked)
            self.assertEqual(proc.returncode,1)
            self.assertFalse(blocked.exists())

    def test_plan_cannot_change_vendor_licenses_or_manifest(self):
        with tempfile.TemporaryDirectory() as tmp:
            root=Path(tmp);repo,commit=self.create(root)
            file=root/"plan.json"
            for path in ("LICENSE-MIT","vendor/cpal/LICENSE","Cargo.toml"):
                file.write_text(json.dumps({"schema":1,"files":[{"path":path,"source_sha256":"0"*64,"replacements":[{"find":"a","replace":"b","count":1}]}]}))
                file.chmod(0o600)
                proc,_=self.run_cli(repo,commit,"--redaction-plan",file)
                self.assertEqual(proc.returncode,2)

    def test_strict_review_missing_stale_tampered_roster_no_archive(self):
        with tempfile.TemporaryDirectory() as tmp:
            root=Path(tmp);repo,commit=self.create(root)
            stage=root/"stage";stage.mkdir(mode=0o700)
            dst=stage/"candidate.tar.gz"
            proc,_=self.run_cli(repo,commit,"--output",dst)
            self.assertEqual(proc.returncode,2)
            self.assertFalse(dst.exists())
            review=self.approve_fixture_roster(repo,commit,stage)
            obj=json.loads(review.read_text())
            obj["files"][0]["sha256"]="0"*64
            review.write_text(json.dumps(obj))
            proc,_=self.run_cli(repo,commit,"--review-manifest",review,"--output",dst)
            self.assertEqual(proc.returncode,2)
            self.assertFalse(dst.exists())

    def test_encoded_secret_ipv6_and_hidden_inputs(self):
        import base64
        raw=("/"+"Users"+"/synthetic-user/folder").encode()
        for data in (base64.b64encode(raw),raw.hex().encode()):
            self.assertIn("encoded_sensitive_content",policy.find_content("docs/example.md",data,()))
        data=("https://example.invalid/path?api_"+"key=fixture-secret").encode()
        self.assertIn("credential_query",policy.find_content("docs/example.md",data,()))
        addr=("http://["+"fd00"+":1234::5]:8080").encode()
        self.assertIn("private_ipv6_or_local_name",policy.find_content("src/main.rs",addr,()))
        body=("export API_"+"KEY=fixture-secret").encode()
        self.assertIn("credential_literal",policy.find_content("docs/example.md",body,()))
        self.assertTrue(policy.path_excluded("docs/.hidden.md"))

    def test_double_encoding_and_no_private_exception_text(self):
        import base64
        payload=("/"+"Users"+"/fixture/private").encode()
        twice=base64.b64encode(base64.b64encode(payload))
        self.assertIn("encoded_sensitive_content",policy.find_content("src/a.rs",twice,()))
        with tempfile.TemporaryDirectory() as tmp:
            root=Path(tmp);repo,commit=self.create(root)
            plan=root/"plan.json"
            plan.write_text('{"schema":1,"files":[{"path":{},"source_sha256":null,"replacements":[]}]}')
            plan.chmod(0o600)
            proc,report=self.run_cli(repo,commit,"--redaction-plan",plan)
            self.assertNotEqual(proc.returncode,0)
            self.assertEqual(report["state"],"HOLD")
            self.assertEqual(proc.stderr,"")

    def test_packed_rescan_rejects_payload_even_if_roster_digest_matches(self):
        import tarfile,io
        with tempfile.TemporaryDirectory() as tmp:
            file=Path(tmp)/"test.tar.gz"
            raw=("/"+"Users"+"/fixture/inert").encode()
            with tarfile.open(file,"w:gz") as a:
                item=tarfile.TarInfo("vomora/docs/a.md");item.size=len(raw);a.addfile(item,io.BytesIO(raw))
            with self.assertRaises(ValueError):
                policy.verify_archive_privacy(file,[("docs/a.md",0o644,raw)],"vomora",())

    def test_nested_credential_container_and_git_env_override(self):
        self.assertIn("credential_field",policy.find_content("docs/example.json",json.dumps({"credentials":["fixture-only-value"]}).encode(),()))
        with tempfile.TemporaryDirectory() as tmp:
            root=Path(tmp);repo,commit=self.create(root)
            # Injected Git environment must not redirect the tool's chosen repository.
            import os
            from unittest.mock import patch
            with patch.dict(os.environ,{"GIT_DIR":str(root/"wrong"),"GIT_WORK_TREE":str(root/"wrong")}):
                rows,report=policy.scan(repo,commit,())
            self.assertEqual(report["state"],"SOURCE_CANDIDATE_ELIGIBLE")
            self.assertTrue(rows)
        with self.assertRaises(policy.GitReadError):
            policy.git(Path("."),"push","origin","main")

    def test_safe_vendor_license_and_source_not_silently_removed(self):
        for name in ("vendor/cpal/LICENSE","vendor/cpal/Cargo.toml.orig","vendor/cpal/src/host/audioworklet/worklet.js"):
            self.assertFalse(policy.path_excluded(name))
            policy.gate.source_path(policy.gate.canonical(name))
        with self.assertRaises(ValueError): policy.gate.source_path(policy.gate.canonical("docs/unapproved.txt"))

if __name__=="__main__":unittest.main()
