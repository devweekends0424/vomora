"""Container-only adversarial fixtures: no real accounts or archive extraction."""
import gzip
import hashlib
import io
import json
from pathlib import Path
import stat
import struct
import subprocess
import sys
import tarfile
import tempfile
import unittest
import zipfile
import archive_privacy as audit
import privacy_export as policy

SCRIPT=Path(__file__).with_name("privacy_export.py")


def payload(extra=None):
    rows={name:b"public fixture\n" for name in policy.REQUIRED}
    rows["Cargo.toml"]=b'[package]\nlicense = "MIT OR Apache-2.0"\n'
    rows.update(extra or {})
    rows["SHA256SUMS"]="".join(f"{hashlib.sha256(data).hexdigest()}  {name}\n" for name,data in sorted(rows.items())).encode()
    return rows


def raw_tar(rows, edit=None):
    f=io.BytesIO()
    with tarfile.open(fileobj=f,mode="w",format=tarfile.PAX_FORMAT) as a:
        for name,data in sorted(rows.items()):
            t=tarfile.TarInfo("vomora/"+name)
            t.uid=t.gid=t.mtime=0;t.uname=t.gname="";t.mode=0o644;t.size=len(data)
            if edit: edit(t)
            a.addfile(t,io.BytesIO(data))
    return f.getvalue()


def gzip_body(raw,filename=""):
    f=io.BytesIO()
    with gzip.GzipFile(filename=filename,fileobj=f,mode="wb",mtime=0) as stream:stream.write(raw)
    return f.getvalue()


def raw_zip(rows, edit=None, comment=b""):
    f=io.BytesIO()
    with zipfile.ZipFile(f,mode="w",compression=zipfile.ZIP_DEFLATED) as a:
        for name,data in sorted(rows.items()):
            t=zipfile.ZipInfo("vomora/"+name,date_time=(1980,1,1,0,0,0))
            t.compress_type=zipfile.ZIP_DEFLATED;t.create_system=3
            t.external_attr=(stat.S_IFREG|0o644)<<16
            if edit:edit(t)
            a.writestr(t,data)
        a.comment=comment
    return f.getvalue()


class ArchivePrivacyTests(unittest.TestCase):
    def run_audit(self,blob,suffix,expected=None):
        with tempfile.TemporaryDirectory() as tmp:
            file=Path(tmp)/("source"+suffix);file.write_bytes(blob)
            digest=expected or hashlib.sha256(blob).hexdigest()
            proc=subprocess.run([sys.executable,"-B",str(SCRIPT),"--audit-archive",str(file),"--archive-sha256",digest],
                                capture_output=True,text=True,timeout=15)
            return proc,json.loads(proc.stdout)

    def assert_hold(self,blob,suffix):
        p,r=self.run_audit(blob,suffix)
        self.assertNotEqual(p.returncode,0,p.stdout)
        self.assertEqual(r["state"],"HOLD")
        self.assertFalse(r["publication_approved"])
        self.assertNotIn("INERT-HIDDEN",p.stdout+p.stderr)
        self.assertEqual(p.stderr,"")

    def test_clean_canonical_archive_with_both_formats(self):
        for blob,suffix in [(gzip_body(raw_tar(payload())), ".tar.gz"),(raw_zip(payload()),".zip")]:
            with self.subTest(suffix=suffix):
                p,r=self.run_audit(blob,suffix)
                self.assertEqual(p.returncode,0,p.stdout+p.stderr)
                self.assertEqual(r["state"],"ARCHIVE_STATIC_PASS")
                self.assertEqual(r["files"],len(policy.REQUIRED))
                self.assertFalse(r["publication_approved"])

    def test_gzip_metadata_and_multiple_members(self):
        raw=raw_tar(payload())
        clean=gzip_body(raw)
        for blob in [gzip_body(raw,"INERT"+"-HIDDEN"),clean+b"INERT-HIDDEN",
                     clean+gzip_body(b"INERT-HIDDEN"),gzip_body(raw+b"INERT-HIDDEN")]:
            self.assert_hold(blob,".tar.gz")

    def test_tar_owner_pax_metadata_and_padding(self):
        self.assert_hold(gzip_body(raw_tar(payload(),lambda t:setattr(t,"uname","INERT-HIDDEN"))),".tar.gz")
        self.assert_hold(gzip_body(raw_tar(payload(),lambda t:setattr(t,"pax_headers",{"comment":"INERT-HIDDEN"}))),".tar.gz")
        self.assert_hold(gzip_body(raw_tar(payload(),lambda t:setattr(t,"mtime",1))),".tar.gz")

    def test_zip_comments_extra_fields_prefix_trailer(self):
        clean=raw_zip(payload())
        extra=struct.pack("<HH",0xCAFE,len(b"INERT-HIDDEN"))+b"INERT-HIDDEN"
        for blob in [raw_zip(payload(),comment=b"INERT-HIDDEN"),
                     raw_zip(payload(),lambda t:setattr(t,"comment",b"INERT-HIDDEN")),
                     raw_zip(payload(),lambda t:setattr(t,"extra",extra)),
                     clean+b"INERT-HIDDEN",b"INERT-HIDDEN"+clean]:
            self.assert_hold(blob,".zip")

    def test_zip_hidden_interval_and_local_central_disagreement(self):
        clean=raw_zip(payload())
        footer=list(audit.EOCD.unpack_from(clean,len(clean)-audit.EOCD.size))
        off=footer[6];gap=b"INERT-HIDDEN";footer[6]+=len(gap)
        injected=clean[:off]+gap+clean[off:-audit.EOCD.size]+audit.EOCD.pack(*footer)
        self.assert_hold(injected,".zip")
        changed=bytearray(clean);changed[audit.LOCAL.size]=ord("X")
        self.assert_hold(bytes(changed),".zip")

    def test_valid_hashes_do_not_waive_payload_privacy_or_hidden_file(self):
        # Inert synthetic credential, never a real token.
        secret=b"INERT"+b"-HIDDEN"
        rows=payload({"docs/fixture.json":json.dumps({"password":secret.decode()}).encode()})
        hidden=payload({"docs/.hidden.md":b"private fixture"})
        for tree in (rows,hidden):
            self.assert_hold(gzip_body(raw_tar(tree)),".tar.gz")
            self.assert_hold(raw_zip(tree),".zip")
        clean=raw_zip(payload());p,r=self.run_audit(clean,".zip","0"*64)
        self.assertEqual(p.returncode,1);self.assertEqual(r["reason"],"archive_sha256_mismatch")

    def test_external_audit_has_no_source_export_permission(self):
        clean=gzip_body(raw_tar(payload()))
        with tempfile.TemporaryDirectory() as tmp:
            p=Path(tmp)/"source.tar.gz";p.write_bytes(clean)
            out=Path(tmp)/"other.tar.gz"
            proc=subprocess.run([sys.executable,"-B",str(SCRIPT),"--audit-archive",str(p),
                                  "--archive-sha256",hashlib.sha256(clean).hexdigest(),"--output",str(out)],
                                  capture_output=True,text=True,timeout=10)
            self.assertNotEqual(proc.returncode,0);self.assertFalse(out.exists())


if __name__=="__main__":unittest.main()
