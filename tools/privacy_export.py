#!/usr/bin/env python3
"""Audit one committed development tree; create a sanitized source-only archive only if clean.

No history, working-tree files, credential values, network, or automatic publication.
Python 3.11+, standard library. Unknown source is held, never silently rewritten.
"""
import argparse
import base64
import binascii
from collections import Counter
import gzip
import hashlib
import io
import ipaddress
import json
import os
from pathlib import Path, PurePosixPath
import plistlib
import re
import stat
import subprocess
import shutil
import sys
import tarfile
import tempfile
import tomllib
import unicodedata
from urllib.parse import unquote
import verify_source_release as gate
import archive_privacy as container_gate

# Dedicated read-only Git entry point; no legacy archive-creation CLI dependency.
OBJECT_ID=re.compile(r"(?:[0-9a-f]{40}|[0-9a-f]{64})")

class GitReadError(Exception):
    pass

def git(repo,*args):
    permitted={("rev-parse","--show-toplevel"),("cat-file","-t"),("cat-file","-s"),
               ("cat-file","blob"),("ls-tree","-r")}
    if tuple(args[:2]) not in permitted: raise GitReadError("unapproved Git command")
    exe=shutil.which("git",path="/usr/bin:/bin:/usr/local/bin:/opt/homebrew/bin")
    if exe is None: raise GitReadError("Git unavailable")
    env={k:v for k,v in os.environ.items() if not k.startswith("GIT_")}
    env.update({"GIT_NO_LAZY_FETCH":"1","GIT_NO_REPLACE_OBJECTS":"1","GIT_ALLOW_PROTOCOL":"",
                "GIT_TERMINAL_PROMPT":"0","GIT_CONFIG_NOSYSTEM":"1","GIT_CONFIG_GLOBAL":os.devnull,"LC_ALL":"C"})
    try:
        return subprocess.run([exe,"-C",str(repo),*args],env=env,check=True,timeout=15,
                              stdin=subprocess.DEVNULL,stdout=subprocess.PIPE,stderr=subprocess.PIPE).stdout
    except (OSError,subprocess.SubprocessError):
        raise GitReadError("local Git read failed") from None

def verify_local_staging(folder):
    info=folder.lstat()
    if not stat.S_ISDIR(info.st_mode) or not hasattr(os,"getuid") or info.st_uid!=os.getuid() or stat.S_IMODE(info.st_mode)&0o077:
        raise ValueError("staging must be a real owner-only directory")
    return folder.resolve(strict=True)


POLICY = "privacy-export-v4"
PRIVATE_PARTS = frozenset({
    ".git", ".ssh", ".codex", ".agents", ".aws", ".gnupg", ".venv", ".pytest_cache",
    "__pycache__", "target", "dist", "logs", "reports", "local-exports", "node_modules",
    "private", "screenshots", "recordings", "secrets", ".github",
})
PRIVATE_FILES = re.compile(r"(?i)^(?:\.env(?:\..*)?|settings(?:\.damaged-[^.]+|\.bak|\.backup)?\.json|\.settings\.json\..*\.tmp|cast-set\.json|config\.json|credentials\.json|secrets\.(?:json|toml|yaml|yml)|id_(?:rsa|ed25519)|\.ds_store|\.envrc|\.netrc|\.npmrc|\.pypirc|\.git-credentials)$")
PRIVATE_SUFFIXES = gate.MODEL_SUFFIXES | {".pem", ".p12", ".pfx", ".key", ".cer", ".p7b", ".jks", ".kdbx", ".sqlite", ".sqlite3", ".db", ".log", ".wav", ".mp3", ".mp4", ".mov", ".dmg", ".pkg", ".zip", ".gz", ".app", ".pyc", ".pyo"}
KEY_NAMES = frozenset({"password","passwd","passphrase","pass","api_key","apikey","access_token","refresh_token","auth_token","token","secret","client_secret","private_key","authorization","credential","credentials","session_cookie","cookie","access_key","secret_access_key","client_token","auth","private_token"})
PATTERNS = {
    "local_absolute_path": re.compile(r"(?i)(?:/(?:Users|home|Volumes|private/tmp|var/folders)/[^\s/'\"<>]+|[A-Z]:[\\\\/](?:Users|Documents and Settings)[\\\\/][^\s'\"<>]+|\\\\\\\\[^\\\\\s]+\\\\[^\\\\\s]+)"),
    "private_key_or_provider_token": gate.FORBIDDEN[2],
    "credential_url": re.compile(r"(?i)https?://[^\s/@:]+:[^\s/@]+@"),
    "credential_query": re.compile(r"""(?i)(?:[?&;])(?:password|passwd|api[_-]?key|access[_-]?token|auth[_-]?token|client[_-]?secret|signature|sig)=[^&#\s'"<>]+"""),
    "private_ipv6_or_local_name": re.compile(r"(?i)(?:\[(?:f[cd][0-9a-f]{2}|fe[89ab][0-9a-f]):[0-9a-f:]+(?:%[^\]]+)?\]|(?<![0-9a-f:])(?:f[cd][0-9a-f]{2}|fe[89ab][0-9a-f]):[0-9a-f:]{3,}|https?://[^/\s]+\.(?:local|lan|internal)(?=[:/\s]|$))"),
    "additional_provider_token": re.compile(r"(?<![A-Za-z0-9])(?:A(?:SIA|KIA)[A-Z0-9]{16}|xox[baprs]-[A-Za-z0-9-]{20,}|AIza[A-Za-z0-9_-]{35}|glpat-[A-Za-z0-9_-]{20,})(?![A-Za-z0-9])"),
    "jwt_like": re.compile(r"(?<![A-Za-z0-9_-])eyJ[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{12,}"),
    "bearer_token": re.compile(r"(?i)\bBearer[ \t]+[A-Za-z0-9_.~+/=-]{20,}"),
    "email_address": re.compile(r"(?i)\b[A-Z0-9._%+-]+@[A-Z0-9.-]+\.[A-Z]{2,63}\b"),
    "device_identifier": re.compile(r"(?i)(?<![0-9a-f])(?:[0-9a-f]{2}:){5}[0-9a-f]{2}(?![0-9a-f])"),
}
ASSIGN = re.compile(r"""(?ix)\b(password|passwd|passphrase|api[_-]?key|access[_-]?token|refresh[_-]?token|auth[_-]?token|client[_-]?secret|private[_-]?key|session[_-]?cookie)\b\s*["']?\s*[:=]\s*["']([^"'\r\n]+)["']""")
SHELL_ASSIGN = re.compile(r"""(?im)^\s*(?:export\s+)?(?:[A-Z0-9_]*_)?(?:PASSWORD|PASSWD|PASSPHRASE|API_KEY|ACCESS_TOKEN|AUTH_TOKEN|CLIENT_SECRET|SECRET_ACCESS_KEY)\s*=\s*([^\s#'";]+)""")
B64 = re.compile(r"(?<![A-Za-z0-9_+/=-])[A-Za-z0-9_+/-]{24,4096}={0,2}(?![A-Za-z0-9_+/=-])")
HEX_TEXT = re.compile(r"(?<![A-Fa-f0-9])(?:[A-Fa-f0-9]{2}){12,1024}(?![A-Fa-f0-9])")
IP = re.compile(r"(?<![\w.])(?:\d{1,3}\.){3}\d{1,3}(?![\w.])")
REQUIRED = {"Cargo.toml", "Cargo.lock", "src/main.rs", "README.md", "README.en.md", "LICENSE-MIT", "LICENSE-APACHE", "THIRD_PARTY_NOTICES.md"}
# Vendor attribution must not be anonymized; credentials/paths are still checked.
ATTRIBUTION = {"LICENSE-MIT","LICENSE-APACHE","THIRD_PARTY_NOTICES.md"}
PLACEHOLDERS = {"", "none", "null", "redacted", "replace_me", "your_api_key", "your_password", "<redacted>", "<api_key>", "<password>"}


def secret_value(v):
    return ((isinstance(v, str) and v.strip().casefold() not in PLACEHOLDERS)
            or type(v) in (int, float))


def key_name(value):
    return str(value).casefold().replace("-", "_")


def credential_payload(value,depth=0):
    if depth>96: raise ValueError("credential nesting exceeds policy")
    if secret_value(value): return True
    if isinstance(value,dict): return any(credential_payload(x,depth+1) for x in value.values())
    if isinstance(value,list): return any(credential_payload(x,depth+1) for x in value)
    return False


def secret_fields(obj, depth=0):
    if depth > 96:
        raise ValueError("document nesting exceeds policy")
    if isinstance(obj, dict):
        for k, v in obj.items():
            if key_name(k) in KEY_NAMES and credential_payload(v):
                return True
            if secret_fields(v, depth + 1):
                return True
    elif isinstance(obj, list):
        return any(secret_fields(x, depth + 1) for x in obj)
    return False


def path_excluded(name):
    parts = unicodedata.normalize("NFKC",name).casefold().split("/")
    return (any(p in PRIVATE_PARTS or PRIVATE_FILES.fullmatch(p) or
                PurePosixPath(p).suffix in PRIVATE_SUFFIXES or p.startswith(".cargo-target")
                for p in parts) or name == "SHA256SUMS" or (name != ".gitignore" and any(p.startswith(".") for p in parts)))


def normalized_variants(body):
    decoded=unicodedata.normalize("NFKC",body.replace("\\/", "/").replace("\\\\", "\\"))
    # Bounded escape expansion, not evaluation of arbitrary source.
    decoded=re.sub(r"\\[uUx]([0-9a-fA-F]{2,8})",lambda m: decode_escape(m[0]),decoded)
    decoded="".join(c for c in decoded if unicodedata.category(c)!="Cf")
    first=unquote(decoded)
    second=unquote(first)
    return tuple(dict.fromkeys((body,decoded,first,second)))


def decode_escape(raw):
    width={"u":4,"U":8,"x":2}.get(raw[1])
    if width is None or len(raw)<2+width: return raw
    number=int(raw[2:2+width],16)
    return (chr(number)+raw[2+width:]) if number<=0x10ffff and not 0xd800<=number<=0xdfff else raw


def scan_text(name, text, markers):
    reasons=set()
    for reason,pattern in PATTERNS.items():
        if reason=="email_address" and (name.startswith("vendor/") or name in ATTRIBUTION):
            continue
        if pattern.search(text): reasons.add(reason)
    if gate.FORBIDDEN[0].search(text): reasons.add("legacy_private_marker")
    if any(m in text.casefold() for m in markers): reasons.add("user_private_marker")
    if any(secret_value(m[2]) for m in ASSIGN.finditer(text)) or any(secret_value(m[1]) for m in SHELL_ASSIGN.finditer(text)):
        reasons.add("credential_literal")
    for match in IP.finditer(text):
        try: address=ipaddress.IPv4Address(match[0])
        except ipaddress.AddressValueError: continue
        if any(address in net for net in PRIVATE_NETS):
            reasons.add("private_network_address");break
    return reasons


def encoded_findings(name,text,markers,depth=0):
    # Avoid reporting decoded data, even for maliciously crafted inputs.
    reasons=set()
    if re.search(r"[A-Za-z0-9_+/-]{4097,}",text):
        reasons.add("encoded_scan_budget")
    for regex,kind in ((B64,"base64"),(HEX_TEXT,"hex")):
        for count,match in enumerate(regex.finditer(text)):
            if count>=8192:
                reasons.add("encoded_scan_budget")
                break
            token=match[0]
            try:
                if kind=="base64":
                    if len(token)%4==1: continue
                    canonical=token.replace("-","+").replace("_","/")
                    raw=base64.b64decode(canonical+"="*((-len(canonical))%4),validate=True)
                else: raw=bytes.fromhex(token)
                decoded=raw.decode("utf-8")
            except (UnicodeError,binascii.Error,ValueError):
                # Large opaque encoded blocks in first-party source cannot be inspected.
                if kind=="base64" and len(token)>=256:
                    reasons.add("opaque_encoded_blob")
                continue
            if not decoded.isprintable() and not all(c.isprintable() or c in "\r\n\t" for c in decoded):
                if kind=="base64" and len(token)>=256:
                    reasons.add("opaque_encoded_blob")
                continue
            for variant in normalized_variants(decoded):
                if scan_text(name,variant,markers):
                    reasons.add("encoded_sensitive_content")
                    break
                if depth<2:
                    nested=encoded_findings(name,variant,markers,depth+1)
                    if nested:
                        reasons.update(nested)
                        if "encoded_sensitive_content" in nested: break
                elif B64.search(variant) or HEX_TEXT.search(variant):
                    reasons.add("encoded_scan_budget")
    return reasons


def unique_pairs(pairs):
    result={}
    for k,v in pairs:
        if k in result: raise ValueError("duplicate structured key")
        result[k]=v
    return result


def structured_strings(obj, depth=0):
    if depth>96: raise ValueError("document nesting exceeds policy")
    if isinstance(obj,str): yield obj
    elif isinstance(obj,dict):
        for k,v in obj.items():
            yield str(k)
            yield from structured_strings(v,depth+1)
    elif isinstance(obj,list):
        for item in obj: yield from structured_strings(item,depth+1)


def find_content(name, data, markers):
    try: body=data.decode("utf-8")
    except UnicodeError: return {"non_utf8"}
    if "\0" in body: return {"binary_or_nul"}
    reasons=set()
    for variant in normalized_variants(body):
        reasons.update(scan_text(name,variant,markers))
        reasons.update(encoded_findings(name,variant,markers))
    suffix=PurePosixPath(name).suffix.casefold()
    if suffix in {".json",".jsonl",".toml",".plist"}:
        try:
            if suffix==".json": objects=[json.loads(body,object_pairs_hook=unique_pairs)]
            elif suffix==".jsonl": objects=[json.loads(line,object_pairs_hook=unique_pairs) for line in body.splitlines() if line.strip()]
            elif suffix==".toml": objects=[tomllib.loads(body)]
            else: objects=[plistlib.loads(data)]
            if any(secret_fields(x) for x in objects): reasons.add("credential_field")
            for obj in objects:
                for string in structured_strings(obj):
                    for variant in normalized_variants(string):
                        reasons.update(scan_text(name,variant,markers))
                        reasons.update(encoded_findings(name,variant,markers))
        except (ValueError, TypeError, OverflowError, RecursionError, plistlib.InvalidFileException):
            reasons.add("uninspectable_structured_data")
    return reasons


def line_locations(name, data, markers, reasons):
    """Locations only, never match values/context; parser-wide findings have no line."""
    try: body=data.decode("utf-8")
    except UnicodeError: return {}
    hits={}
    # Bound work and report size; retain every actual reason even when truncated.
    for number,line in enumerate(body.splitlines(),1):
        for variant in normalized_variants(line):
            for reason in (scan_text(name,variant,markers)|encoded_findings(name,variant,markers))&reasons:
                bucket=hits.setdefault(reason,[])
                if len(bucket)<30 and (not bucket or bucket[-1]!=number): bucket.append(number)
    return hits


def review_hint(name, data, locations):
    # This is triage only, never permission to release or suppress a finding.
    if name.startswith("tools/test_") or "/fixtures/" in name:
        return "test_or_fixture_review_required"
    try: lines=data.decode("utf-8").splitlines()
    except UnicodeError: return "inspect_required"
    numbers=sorted({n for vals in locations.values() for n in vals})
    test_markers=("fixture","synthetic","dummy","mock","assert","example.invalid","test_")
    if numbers and all(any(m in lines[n-1].casefold() for m in test_markers) for n in numbers):
        return "possible_synthetic_review_required"
    return "inspect_required"


PRIVATE_NETS = tuple(ipaddress.ip_network(x) for x in ("10"+".0.0.0/8", "172"+".16.0.0/12", "192"+".168.0.0/16", "169"+".254.0.0/16"))


def safe_label(name, markers):
    if any(any(p.search(v) for p in PATTERNS.values()) or gate.FORBIDDEN[0].search(v)
           or any(m in v.casefold() for m in markers) or encoded_findings("",v,markers) for v in normalized_variants(name)):
        return None
    return name if len(name) < 250 and all(c.isprintable() for c in name) else None


def private_file(file, repo, max_bytes):
    if repo is not None and file.resolve().is_relative_to(repo.resolve()):
        raise ValueError("private file must be outside repository")
    if not hasattr(os,"O_NOFOLLOW"):
        raise ValueError("cannot verify private file without no-follow support")
    fd=os.open(file,os.O_RDONLY|os.O_NOFOLLOW|os.O_NONBLOCK)
    with os.fdopen(fd,"rb") as stream:
        info=os.fstat(stream.fileno())
        if not stat.S_ISREG(info.st_mode) or info.st_uid!=os.getuid() or stat.S_IMODE(info.st_mode)&0o077 or info.st_size>max_bytes:
            raise ValueError("require owner-only regular private file")
        raw=stream.read(max_bytes+1)
        if len(raw)>max_bytes: raise ValueError("private file exceeds size limit")
    return raw


def read_plan(file, repo):
    if file is None: return {}
    raw=json.loads(private_file(file,repo,1024*1024),object_pairs_hook=unique_pairs)
    if not isinstance(raw,dict) or set(raw)!={"schema","files"} or raw["schema"]!=1 or not isinstance(raw["files"],list) or len(raw["files"])>128:
        raise ValueError("invalid redaction plan")
    plan={}
    for row in raw["files"]:
        if not isinstance(row,dict) or set(row)!={"path","source_sha256","replacements"}: raise ValueError("invalid plan row")
        name=row["path"]; digest=row["source_sha256"]; edits=row["replacements"]
        if (not isinstance(name,str) or name in plan or name in ATTRIBUTION or name.startswith("vendor/")
                or name in {"Cargo.toml","Cargo.lock","build.rs"} or path_excluded(name)):
            raise ValueError("plan path invalid or protected")
        gate.source_path(gate.canonical(name))
        if not isinstance(digest,str) or not gate.HEX.fullmatch(digest) or not isinstance(edits,list) or not 1<=len(edits)<=128:
            raise ValueError("invalid exact source binding")
        for edit in edits:
            if not isinstance(edit,dict) or set(edit)!={"find","replace","count"}: raise ValueError("invalid replacement")
            if (not isinstance(edit["find"],str) or not edit["find"] or not isinstance(edit["replace"],str)
                or edit["find"]==edit["replace"] or len(edit["find"])>16384 or len(edit["replace"])>16384
                or type(edit["count"]) is not int or not 1<=edit["count"]<=1024):
                raise ValueError("invalid exact replacement")
        plan[name]=(digest,edits)
    return plan


def apply_plan(body, binding):
    digest,edits=binding
    if hashlib.sha256(body).hexdigest()!=digest: raise ValueError("stale source digest")
    text=body.decode("utf-8")
    for edit in edits:
        # Fail closed if a later edit, changed source, or overlap invalidates its expected count.
        if text.count(edit["find"])!=edit["count"]: raise ValueError("replacement count mismatch")
        text=text.replace(edit["find"],edit["replace"])
        if len(text)>gate.MAX_FILE_BYTES: raise ValueError("replacement payload too big")
    raw=text.encode("utf-8")
    if len(raw)>gate.MAX_FILE_BYTES: raise ValueError("replacement byte size exceeds limit")
    return raw


def scan(repo, commit, markers, plan=None):
    if not OBJECT_ID.fullmatch(commit) or git(repo,"cat-file","-t",commit).strip()!=b"commit":
        raise ValueError("require a full committed Git object ID")
    tree = git(repo,"ls-tree","-r","-z","--full-tree",commit)
    entries = tree.rstrip(b"\0").split(b"\0") if tree else []
    if len(entries)>=gate.MAX_FILES:
        raise ValueError("tree exceeds policy limit")
    rows, findings, excluded, seen = [], [], Counter(), set()
    plan=plan or {}
    applied={}
    total = 0
    def hold(name, reasons, body=None):
        # Never print literal matched text, raw data, absolute paths, or excluded filenames.
        item={"path_id":hashlib.sha256(name.encode()).hexdigest()[:16],"reasons":sorted(reasons)}
        label=safe_label(name,markers)
        if label is not None: item["source_path"]=label
        if body is not None:
            item["source_sha256"]=hashlib.sha256(body).hexdigest()
            item["lines_by_reason"]=line_locations(name,body,markers,reasons)
            item["review_hint"]=review_hint(name,body,item["lines_by_reason"])
        findings.append(item)
    for entry in entries:
        metadata, raw = entry.split(b"\t",1)
        mode,kind,oid = metadata.decode("ascii").split()
        name=raw.decode("utf-8")
        if path_excluded(name):
            excluded["private_or_generated_class"]+=1
            continue
        folded=unicodedata.normalize("NFC",name).casefold()
        if folded in seen:
            hold(name,{"duplicate_normalized_path"});continue
        seen.add(folded)
        if mode not in {"100644","100755"} or kind!="blob" or not OBJECT_ID.fullmatch(oid):
            hold(name,{"link_submodule_or_special"});continue
        try:
            gate.source_path(gate.canonical(name))
        except ValueError:
            hold(name,{"unapproved_source_path"});continue
        if safe_label(name,markers) is None:
            hold(name,{"private_filename"});continue
        size=int(git(repo,"cat-file","-s",oid))
        if size<0 or size>gate.MAX_FILE_BYTES or total+size>gate.MAX_TOTAL_BYTES:
            hold(name,{"size_limit"});continue
        total+=size
        body=git(repo,"cat-file","blob",oid)
        if len(body)!=size:
            raise ValueError("Git object size changed")
        if name in plan:
            original=hashlib.sha256(body).hexdigest()
            try: body=apply_plan(body,plan[name])
            except (ValueError,UnicodeError):
                hold(name,{"redaction_plan_mismatch"},body);continue
            total+=len(body)-size
            if total>gate.MAX_TOTAL_BYTES:
                hold(name,{"size_limit"},body);continue
            applied[name]={"source_sha256":original,"candidate_sha256":hashlib.sha256(body).hexdigest()}
        reasons=find_content(name,body,markers)
        # Reuse the independent release gate as an additional constraint.
        state={"bytes":0,"seen":set(),"hashes":{},"manifest":None}
        try:
            gate.read_member(name,"file",len(body),lambda:io.BytesIO(body),None,state)
        except ValueError:
            reasons.add("release_gate_hold")
        if reasons: hold(name,reasons,body)
        else: rows.append((name,int(mode,8)&0o777,body))
    if set(plan)!=set(applied):
        findings.append({"reasons":["redaction_plan_not_fully_applied"],"count":len(set(plan)-set(applied))})
    missing=REQUIRED - {r[0] for r in rows}
    if missing: findings.append({"reasons":["required_source_not_eligible"],"count":len(missing)})
    report={"schema":1,"policy":POLICY,"release_policy":gate.POLICY_VERSION,"source_commit":commit,
            "committed_entries":len(entries),"eligible":len(rows),"excluded":dict(excluded),
            "hold_count":len(findings),"findings":findings,"redacted_count":len(applied),
            "redacted_digests":applied,"build_review_required":bool(applied),"publication_approved":False,
            "state":"HOLD" if findings else "SOURCE_CANDIDATE_ELIGIBLE"}
    return rows,report


def candidate_roster(rows, commit, markers=()):
    return {"schema":1,"policy":POLICY,"source_commit":commit,"reviewed":False,
            "custom_marker_count":len(markers),
            "files":[{"path":name,"mode":mode,"sha256":hashlib.sha256(body).hexdigest()} for name,mode,body in sorted(rows)]}


def write_review_template(path, repo, roster):
    parent=verify_local_staging(path.parent)
    if parent.is_relative_to(repo.resolve()): raise ValueError("review template must be outside Git")
    fd=os.open(parent/path.name,os.O_WRONLY|os.O_CREAT|os.O_EXCL,0o600)
    with os.fdopen(fd,"w") as stream: json.dump(roster,stream,ensure_ascii=False,indent=2)


def require_review(file, repo, roster):
    if file is None: raise ValueError("complete independently reviewed roster required")
    submitted=json.loads(private_file(file,repo,4*1024*1024),object_pairs_hook=unique_pairs)
    if not isinstance(submitted,dict) or submitted.get("reviewed") is not True:
        raise ValueError("review not confirmed")
    expected={**roster,"reviewed":True}
    if submitted!=expected: raise ValueError("review roster does not match exact candidate")


def packed_scanner(name,data,markers):
    if path_excluded(name): return {"excluded_archive_member"}
    if safe_label(name,markers) is None: return {"private_archive_name"}
    return find_content(name,data,markers)


def verify_archive_privacy(path,rows,root,markers):
    expected={name:(mode,hashlib.sha256(body).hexdigest()) for name,mode,body in rows}
    observed,_=container_gate.scan_snapshot(path,gate.sha256_file(path),root,packed_scanner,markers)
    if observed!=expected: raise ValueError("packed roster differs")


def write_archive(rows, output, root, markers=()):
    if not output.name.endswith(".tar.gz") or len(gate.canonical(root))!=1:
        raise ValueError("require a .tar.gz and simple root name")
    output=verify_local_staging(output.parent)/output.name
    if output.exists() or output.is_symlink(): raise ValueError("output already exists")
    sums="".join(f"{hashlib.sha256(body).hexdigest()}  {name}\n" for name,_,body in sorted(rows))
    temp=None
    try:
        with tempfile.NamedTemporaryFile(prefix=".privacy-",suffix=".tar.gz",dir=output.parent,delete=False) as f:
            temp=Path(f.name)
            with gzip.GzipFile(filename="",mode="wb",fileobj=f,mtime=0) as gz:
                with tarfile.open(fileobj=gz,mode="w",format=tarfile.PAX_FORMAT) as arc:
                    for name,mode,body in sorted(rows+[("SHA256SUMS",0o644,sums.encode())]):
                        item=tarfile.TarInfo(root+"/"+name)
                        item.size,item.mode=len(body),mode
                        item.uid=item.gid=item.mtime=0
                        item.uname=item.gname=""
                        arc.addfile(item,io.BytesIO(body))
            f.flush();os.fsync(f.fileno())
        digest=gate.sha256_file(temp)
        count=gate.verify(temp,digest,root)
        if count!=len(rows): raise ValueError("archive roster changed")
        verify_archive_privacy(temp,rows,root,markers)
        if gate.sha256_file(temp)!=digest: raise ValueError("archive changed during verification")
        os.link(temp,output)   # no overwrite
        if gate.sha256_file(output)!=digest:
            # Only remove the hard link just created if it still names the same file.
            if os.path.samestat(temp.stat(),output.stat()): output.unlink()
            raise ValueError("archive changed while linking")
        return digest
    finally:
        if temp is not None: temp.unlink(missing_ok=True)


def private_markers(file, repo):
    if file is None: return ()
    words=tuple(unicodedata.normalize("NFKC",x.strip()).casefold() for x in private_file(file,repo,65536).decode("utf-8").splitlines() if x.strip())
    if any(len(x)<4 for x in words): raise ValueError("private markers require at least four characters")
    return words


def main():
    p=argparse.ArgumentParser(description=__doc__)
    p.add_argument("--repository",type=Path)
    p.add_argument("--commit")
    p.add_argument("--audit-archive",type=Path,help="read-only strict ZIP or tar.gz inspection")
    p.add_argument("--archive-sha256",help="independently recorded archive hash")
    p.add_argument("--archive-root",default="vomora")
    p.add_argument("--private-markers",type=Path,help="optional owner-only text file outside Git, one literal per line")
    p.add_argument("--redaction-plan",type=Path,help="owner-only JSON with exact digest-bound local copy replacements; no source writes")
    p.add_argument("--review-template",type=Path,help="write exact candidate roster for review, only with no content hold")
    p.add_argument("--review-manifest",type=Path,help="owner-only exact reviewed roster required to export")
    p.add_argument("--output",type=Path,help="optional new archive in existing owner-only staging directory; blocked on any HOLD")
    args=p.parse_args()
    try:
        if args.audit_archive:
            if args.repository or args.commit or args.output or args.redaction_plan or args.review_manifest or args.review_template or not args.archive_sha256:
                raise ValueError("archive audit options cannot be mixed with source export")
            markers=private_markers(args.private_markers,None)
            _,report=container_gate.scan_snapshot(args.audit_archive,args.archive_sha256,args.archive_root,packed_scanner,markers)
            print(json.dumps({"schema":1,"policy":POLICY,"state":"ARCHIVE_STATIC_PASS",**report},ensure_ascii=False,indent=2))
            return 0
        if not args.repository or not args.commit or args.archive_sha256:
            raise ValueError("explicit source repository and commit required")
        if Path(git(args.repository,"rev-parse","--show-toplevel").decode().strip()).resolve()!=args.repository.resolve():
            raise ValueError("repository must be Git root")
        markers=private_markers(args.private_markers,args.repository)
        rows,report=scan(args.repository,args.commit,markers,read_plan(args.redaction_plan,args.repository))
        roster=candidate_roster(rows,args.commit,markers)
        report["candidate_roster_sha256"]=hashlib.sha256(json.dumps(roster,sort_keys=True,ensure_ascii=False).encode()).hexdigest()
        report["review_required"]=True
        if args.review_template and not report["hold_count"]: write_review_template(args.review_template,args.repository,roster)
        if args.output and not report["hold_count"]:
            if args.output.parent.resolve().is_relative_to(args.repository.resolve()):
                raise ValueError("output must be outside repository")
            require_review(args.review_manifest,args.repository,roster)
            report["archive_sha256"]=write_archive(rows,args.output,"vomora",markers)
            report["review_required"]=False
        print(json.dumps(report,ensure_ascii=False,indent=2))
        return int(bool(report["hold_count"]))
    except container_gate.ContainerHold as exc:
        print(json.dumps({"schema":1,"policy":POLICY,"state":"HOLD","reason":exc.code,"publication_approved":False}))
        return 1
    except (OSError,ValueError,GitReadError,UnicodeError,RecursionError) as exc:
        # Error category only: exception text may contain a secret-bearing path or parser value.
        print(json.dumps({"schema":1,"policy":POLICY,"state":"HOLD","reason":type(exc).__name__,"publication_approved":False}))
        return 2
    except KeyboardInterrupt:
        return 130
    except Exception:
        # Unexpected parser/runtime failures also stop output without echoing input.
        print(json.dumps({"schema":1,"policy":POLICY,"state":"HOLD","reason":"internal_error","publication_approved":False}))
        return 2


if __name__=="__main__":
    raise SystemExit(main())
