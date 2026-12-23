#!/usr/bin/env python3
"""Independent, read-only inspector for Vomora's single-video-stream MJPEG AVI."""
from __future__ import annotations

import argparse
from dataclasses import dataclass
from fractions import Fraction
import json
import os
from pathlib import Path
import stat
import struct
from typing import BinaryIO, Iterator

MAX_BYTES = 512 * 1024 * 1024
MAX_JPEG = 8 * 1024 * 1024
MAX_FRAMES = 18_000


class Incomplete(ValueError):
    """Writer has not finalized, or bytes at the declared end are absent."""


class Mismatch(ValueError):
    """Container metadata cannot describe these bytes in the Vomora profile."""


@dataclass(frozen=True)
class Chunk:
    tag: bytes
    start: int
    data: int
    size: int

    @property
    def end(self) -> int:
        return self.data + self.size


@dataclass(frozen=True)
class Video:
    width: int
    height: int
    fps: Fraction
    frames: tuple[Chunk, ...]

    def metadata(self) -> dict:
        return {
            "width": self.width, "height": self.height, "frames": len(self.frames),
            "fps": str(self.fps), "duration_seconds": str(len(self.frames) / self.fps),
            "video_streams": 1, "audio_streams": 0,
        }


def open_input(path: Path) -> BinaryIO:
    # Prevent blocking on FIFO; do not follow final-component symlinks where supported.
    fd = os.open(path, os.O_RDONLY | getattr(os, "O_NONBLOCK", 0) | getattr(os, "O_NOFOLLOW", 0))
    try:
        if not stat.S_ISREG(os.fstat(fd).st_mode):
            raise Mismatch("regular_file_required")
        return os.fdopen(fd, "rb")
    except BaseException:
        os.close(fd)
        raise


def exact(src: BinaryIO, pos: int, count: int) -> bytes:
    src.seek(pos)
    data = src.read(count)
    if len(data) != count:
        raise Incomplete("short_read")
    return data


def uint(data: bytes, offset: int = 0) -> int:
    return struct.unpack_from("<I", data, offset)[0]


def chunks(src: BinaryIO, start: int, end: int, limit: int) -> Iterator[Chunk]:
    pos = start
    for _ in range(limit):
        if pos == end:
            return
        if end - pos < 8:
            raise Mismatch("incomplete_chunk_inside_finalized_container")
        tag, size = struct.unpack("<4sI", exact(src, pos, 8))
        chunk = Chunk(tag, pos, pos + 8, size)
        next_pos = chunk.end + size % 2
        if next_pos > end:
            raise Mismatch("chunk_out_of_parent")
        if size % 2 and exact(src, chunk.end, 1) != b"\0":
            raise Mismatch("unexpected_pad_byte")
        yield chunk
        pos = next_pos
    if pos != end:
        raise Mismatch("too_many_chunks")


def list_kind(src: BinaryIO, chunk: Chunk, kind: bytes) -> bool:
    return chunk.tag == b"LIST" and chunk.size >= 4 and exact(src, chunk.data, 4) == kind


def inspect(src: BinaryIO, byte_count: int) -> Video:
    if byte_count > MAX_BYTES:
        raise Mismatch("file_over_profile_limit")
    header = exact(src, 0, 12)
    if header[:4] != b"RIFF" or header[8:] != b"AVI ":
        raise Mismatch("not_riff_avi")
    riff_size = uint(header, 4)
    if not riff_size or riff_size + 8 > byte_count:
        raise Incomplete("riff_not_finalized_or_truncated")
    if riff_size + 8 != byte_count:
        raise Mismatch("riff_length_disagrees_with_file")
    top = list(chunks(src, 12, byte_count, 3))
    if len(top) != 3 or not list_kind(src, top[0], b"hdrl") or not list_kind(src, top[1], b"movi") or top[2].tag != b"idx1":
        raise Mismatch("unexpected_top_level_chunks")
    hdrl, movi, idx1 = top
    desc = list(chunks(src, hdrl.data + 4, hdrl.end, 2))
    if len(desc) != 2 or desc[0].tag != b"avih" or desc[0].size != 56 or not list_kind(src, desc[1], b"strl"):
        raise Mismatch("expected_one_video_stream")
    avih, strl = desc
    streams = list(chunks(src, strl.data + 4, strl.end, 2))
    if [(c.tag, c.size) for c in streams] != [(b"strh", 56), (b"strf", 40)]:
        raise Mismatch("unsupported_stream_metadata")
    main, stream, bitmap = (
        exact(src, c.data, c.size) for c in (avih, *streams)
    )
    if uint(main, 24) != 1 or stream[:8] != b"vidsMJPG" or bitmap[16:20] != b"MJPG" or uint(bitmap) != 40:
        raise Mismatch("expected_one_mjpeg_video_stream")
    width, height = struct.unpack_from("<II", bitmap, 4)
    if not (1 <= width <= 4096 and 1 <= height <= 2160) or (width, height) != struct.unpack_from("<II", main, 32):
        raise Mismatch("avi_dimensions_disagree")
    scale, rate, start, count = struct.unpack_from("<IIII", stream, 20)
    if scale != 1 or start != 0 or not 1 <= rate <= 60 or not 1 <= count <= min(MAX_FRAMES, rate * 300):
        raise Mismatch("invalid_frame_rate_or_count")
    # Allow older floor and current nearest-microsecond writers.
    if abs(uint(main) * rate - 1_000_000) >= rate:
        raise Mismatch("main_and_stream_times_disagree")
    if uint(main, 16) != count or idx1.size != count * 16:
        raise Mismatch("frame_count_disagrees")
    frames = tuple(chunks(src, movi.data + 4, movi.end, count))
    if len(frames) != count:
        raise Mismatch("unexpected_frame_count")
    for i, frame in enumerate(frames):
        tag, flags, offset, size = struct.unpack("<4sIII", exact(src, idx1.data + i * 16, 16))
        if tag != b"00dc" or frame.tag != b"00dc" or not flags & 0x10 or offset != frame.start - movi.data or size != frame.size:
            raise Mismatch("index_does_not_match_frame")
        if not 4 <= size <= MAX_JPEG or exact(src, frame.data, 2) != b"\xff\xd8" or exact(src, frame.end - 2, 2) != b"\xff\xd9":
            raise Mismatch("missing_jpeg_envelope")
    return Video(width, height, Fraction(rate, scale), frames)


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("avi", type=Path, help="inspect one local file without changing it")
    args = parser.parse_args()
    try:
        with open_input(args.avi) as src:
            before = os.fstat(src.fileno())
            video = inspect(src, before.st_size)
            after = os.fstat(src.fileno())
            if (after.st_size, after.st_mtime_ns) != (before.st_size, before.st_mtime_ns):
                raise Incomplete("recording_changed_during_inspection")
    except Incomplete as exc:
        payload, status = {"status": "incomplete", "reason": str(exc)}, 2
    except Mismatch as exc:
        payload, status = {"status": "mismatch", "reason": str(exc)}, 3
    except OSError:
        payload, status = {"status": "unavailable", "reason": "could_not_read_file"}, 4
    else:
        payload, status = {"status": "valid_structure", **video.metadata()}, 0
    print(json.dumps(payload, sort_keys=True))
    return status


if __name__ == "__main__":
    raise SystemExit(main())
