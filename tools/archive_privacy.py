"""Strict source-only container audit without extracting files or executing anything.

Conventional archives with unreviewed metadata are intentionally held.
"""
import gzip
import hashlib
import io
import os
from pathlib import Path
import stat
import struct
import tarfile
import zipfile
import zlib
import unicodedata
import verify_source_release as gate


class ContainerHold(ValueError):
    def __init__(self,code):
        super().__init__(code)
        self.code=code


def ensure(condition,code):
    if not condition: raise ContainerHold(code)


def bounded_file(path):
    fd=os.open(path,os.O_RDONLY|os.O_NOFOLLOW|os.O_NONBLOCK)
    with os.fdopen(fd,"rb") as stream:
        info=os.fstat(stream.fileno())
        ensure(stat.S_ISREG(info.st_mode) and 0<info.st_size<=gate.MAX_CONTAINER_BYTES,"container_size_or_type")
        body=stream.read(gate.MAX_CONTAINER_BYTES+1)
        ensure(len(body)==info.st_size,"container_changed_or_too_large")
    return body


def strict_inflate(data,window_bits,max_bytes):
    try:
        z=zlib.decompressobj(window_bits)
        body=z.decompress(data,max_bytes+1)
        ensure(len(body)<=max_bytes and z.eof and not z.unconsumed_tail and not z.unused_data,"expanded_size_or_trailing_data")
        return body
    except zlib.error:
        raise ContainerHold("invalid_compressed_stream") from None


def gzip_tar_rows(raw):
    ensure(len(raw)>=18 and raw[:3]==b"\x1f\x8b\x08","gzip_header")
    # No original filename, comment, extra field, header checksum, or time.
    ensure(raw[3]==0 and raw[4:8]==b"\0"*4,"gzip_private_metadata")
    expanded=strict_inflate(raw,31,gate.MAX_CONTAINER_BYTES)
    rows=[]
    total=0
    try:
        with tarfile.open(fileobj=io.BytesIO(expanded),mode="r:") as arc:
            for item in arc:
                ensure(len(rows)<gate.MAX_FILES and item.isfile() and not item.issparse(),"tar_member_type_or_count")
                ensure(item.uid==item.gid==item.mtime==0 and item.uname==item.gname=="" and not item.linkname,"tar_private_metadata")
                ensure(item.mode in {0o644,0o755},"tar_mode")
                ensure(set(item.pax_headers)<= {"path"},"tar_extra_metadata")
                ensure(0<=item.size<=gate.MAX_FILE_BYTES and total+item.size<=gate.MAX_TOTAL_BYTES,"tar_size")
                with arc.extractfile(item) as stream: data=stream.read(item.size+1)
                ensure(len(data)==item.size,"tar_member_length")
                rows.append((item.name,item.mode,data))
                total+=item.size
    except (tarfile.TarError,EOFError):
        raise ContainerHold("invalid_tar") from None
    # A canonical reconstruction catches hidden PAX fields, GNU long-name records,
    # non-zero padding, additional tar members after end-of-archive, and extra trailers.
    rebuilt=io.BytesIO()
    with tarfile.open(fileobj=rebuilt,mode="w",format=tarfile.PAX_FORMAT) as arc:
        for name,mode,data in rows:
            item=tarfile.TarInfo(name)
            item.mode,item.size=mode,len(data)
            item.uid=item.gid=item.mtime=0
            item.uname=item.gname=""
            arc.addfile(item,io.BytesIO(data))
    ensure(rebuilt.getvalue()==expanded,"noncanonical_tar_or_hidden_data")
    # Canonical recompression also rejects data encoded solely in alternate
    # DEFLATE representations, padding bits, or GZIP metadata fields.
    canonical=io.BytesIO()
    with gzip.GzipFile(filename="",fileobj=canonical,mode="wb",mtime=0) as stream:
        stream.write(expanded)
    ensure(canonical.getvalue()==raw,"noncanonical_gzip_encoding")
    return rows


EOCD=struct.Struct("<4s4H2IH")
CENTRAL=struct.Struct("<4s6H3I5H2I")
LOCAL=struct.Struct("<4s5H3I2H")


def zip_rows(raw):
    ensure(len(raw)>=EOCD.size,"zip_header")
    end=EOCD.unpack_from(raw,len(raw)-EOCD.size)
    signature,disk,cd_disk,disk_n,total_n,cd_size,cd_offset,comment=end
    ensure(signature==b"PK\x05\x06" and disk==cd_disk==comment==0 and disk_n==total_n,"zip_comment_multidisk_or_trailing")
    ensure(0<total_n<gate.MAX_FILES and cd_offset+cd_size==len(raw)-EOCD.size,"zip_central_layout")
    position=cd_offset
    entries=[]
    for _ in range(total_n):
        ensure(position+CENTRAL.size<=len(raw)-EOCD.size,"zip_central_bounds")
        fields=CENTRAL.unpack_from(raw,position)
        sig,made,needed,flags,method,t,d,crc,cs,us,nl,xl,cl,part,internal,external,offset=fields
        ensure(sig==b"PK\x01\x02" and flags in (0,0x800) and method in (0,8)
               and needed<=20 and xl==cl==part==0 and internal==0,"zip_extra_comment_or_unsupported")
        ensure(t==0 and d==33,"zip_noncanonical_timestamp")
        ensure(0<nl<=512 and position+CENTRAL.size+nl<=cd_offset+cd_size,"zip_name_bounds")
        name_bytes=raw[position+CENTRAL.size:position+CENTRAL.size+nl]
        ensure(b"\0" not in name_bytes,"zip_bad_filename")
        try: name=name_bytes.decode("utf-8" if flags&0x800 else "ascii")
        except UnicodeError: raise ContainerHold("zip_unsupported_name_encoding") from None
        mode=(external>>16)&0xffff
        ensure(made>>8==3 and (external&0xffff)==0 and stat.S_IFMT(mode)==stat.S_IFREG
               and stat.S_IMODE(mode) in (0o644,0o755),"zip_noncanonical_permissions")
        ensure(0<=us<=gate.MAX_FILE_BYTES and cs<=gate.MAX_CONTAINER_BYTES,"zip_member_size")
        entries.append((offset,name,name_bytes,stat.S_IMODE(mode),(needed,flags,method,t,d,crc,cs,us,nl,0)))
        position+=CENTRAL.size+nl
    ensure(position==cd_offset+cd_size,"zip_hidden_central_data")
    rows=[]
    current=0
    total=0
    for offset,name,name_bytes,mode,expected in sorted(entries,key=lambda x:x[0]):
        ensure(offset==current and offset+LOCAL.size<=cd_offset,"zip_prefix_gap_or_overlap")
        header=LOCAL.unpack_from(raw,offset)
        ensure(header[0]==b"PK\x03\x04" and header[1:]==expected,"zip_local_central_mismatch")
        start=offset+LOCAL.size
        end=start+len(name_bytes)
        ensure(raw[start:end]==name_bytes,"zip_local_name_mismatch")
        _,_,method,_,_,crc,cs,us,_,_=expected
        finish=end+cs
        ensure(finish<=cd_offset and total+us<=gate.MAX_TOTAL_BYTES,"zip_payload_bounds")
        packed=raw[end:finish]
        data=packed if method==0 else strict_inflate(packed,-15,us)
        ensure(len(data)==us and (zlib.crc32(data)&0xffffffff)==crc,"zip_crc_or_size")
        if method==8:
            codec=zlib.compressobj(zlib.Z_DEFAULT_COMPRESSION,zlib.DEFLATED,-15)
            ensure(codec.compress(data)+codec.flush()==packed,"noncanonical_zip_deflate")
        rows.append((name,mode,data));total+=len(data);current=finish
    ensure(current==cd_offset,"zip_hidden_data")
    return rows


def scan_snapshot(path, expected, root, scanner, markers=()):
    ensure(gate.HEX.fullmatch(expected) is not None,"expected_sha_required")
    raw=bounded_file(path)
    digest=hashlib.sha256(raw).hexdigest()
    ensure(digest==expected,"archive_sha256_mismatch")
    ensure(len(gate.canonical(root))==1,"archive_root")
    if path.name.endswith(".tar.gz"):
        rows=gzip_tar_rows(raw);fmt="tar.gz"
    elif path.suffix==".zip":
        rows=zip_rows(raw);fmt="zip"
    else: raise ContainerHold("unknown_container")
    observed={}
    seen=set()
    manifest=None
    for whole,mode,data in rows:
        parts=gate.canonical(whole)
        ensure(parts[0]==root and len(parts)>1,"archive_root_mismatch")
        name="/".join(parts[1:])
        folded=unicodedata.normalize("NFC",name).casefold()
        ensure(folded not in seen,"duplicate_archive_member")
        seen.add(folded)
        if name=="SHA256SUMS":
            manifest=data
            continue
        gate.source_path(parts[1:])
        ensure(not scanner(name,data,markers),"archive_privacy_hold")
        observed[name]=(mode,hashlib.sha256(data).hexdigest())
    ensure(manifest is not None,"missing_archive_manifest")
    # Independent release-policy pass, includes required source, licensing,
    # exact SHA256SUMS payload coverage and traditional content rules.
    result=gate.verify_report(path,digest,root)
    ensure(set(result["members"])==set(observed),"archive_roster_disagreement")
    ensure(hashlib.sha256(bounded_file(path)).hexdigest()==digest,"archive_changed_during_audit")
    return observed,{"archive_sha256":digest,"format":fmt,"files":len(observed),
                     "container_metadata":"strict_verified","privacy_scan":"pass","publication_approved":False}
