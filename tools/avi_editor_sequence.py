#!/usr/bin/env python3
"""Optional editor handoff: export a checked silent AVI as PNGs plus exact timing."""
from __future__ import annotations

import argparse
import json
import os
from pathlib import Path
import struct
import subprocess
import tempfile

from avi_structure_check import Incomplete, Mismatch, exact, inspect, open_input

MAX_DECODED_BYTES = 512 * 1024 * 1024
PNG_HEADER = b"\x89PNG\r\n\x1a\n"


def export(avi: Path, destination: Path, magick: Path) -> dict:
    # Decoder is chosen explicitly, not through shell, PATH probing, or a URL.
    if not magick.is_absolute() or not magick.is_file():
        raise Mismatch("magick_executable_required")
    with open_input(avi) as src:
        before = os.fstat(src.fileno())
        video = inspect(src, before.st_size)
        if video.width * video.height * 4 * len(video.frames) > MAX_DECODED_BYTES:
            raise Mismatch("decoded_sequence_over_budget")
        # Refuse existing directories. Manifest written last signals completion.
        destination.mkdir()
        for i, frame in enumerate(video.frames):
            with tempfile.TemporaryFile() as rendered:
                process = subprocess.run(
                    [str(magick), "-limit", "memory", "128MiB", "-limit", "disk", "0",
                     "-limit", "width", str(video.width), "-limit", "height", str(video.height),
                     "jpeg:-", "-strip", "png24:-"],
                    input=exact(src, frame.data, frame.size), stdout=rendered,
                    stderr=subprocess.DEVNULL, timeout=15, check=True,
                )
                if process.returncode != 0:  # check=True guards this as well.
                    raise Mismatch("jpeg_to_png_failed")
                count = rendered.tell()
                if not (24 <= count <= video.width * video.height * 6 + 65536):
                    raise Mismatch("png_output_over_budget")
                png = exact(rendered, 0, count)
            if png[:8] != PNG_HEADER or png[12:16] != b"IHDR" or struct.unpack_from(">II", png, 16) != (video.width, video.height):
                raise Mismatch("decoded_dimensions_disagree")
            with (destination / f"frame-{i + 1:05d}.png").open("xb") as out:
                out.write(png)
        after = os.fstat(src.fileno())
        if (before.st_mtime_ns, before.st_size) != (after.st_mtime_ns, after.st_size):
            raise Incomplete("recording_changed_during_export")
        result = {"status": "complete", "first_frame": 1, "pattern": "frame-%05d.png", **video.metadata()}
        with (destination / "manifest.json").open("x", encoding="utf-8") as out:
            json.dump(result, out, sort_keys=True)
        return result


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("avi", type=Path)
    parser.add_argument("destination", type=Path, help="a new directory; existing files are not overwritten")
    parser.add_argument("--magick", type=Path, required=True, help="absolute path to an existing ImageMagick executable")
    args = parser.parse_args()
    try:
        result = export(args.avi, args.destination, args.magick)
    except (Mismatch, Incomplete) as exc:
        print(json.dumps({"status": "not_complete", "reason": str(exc)}))
        return 2
    except (OSError, subprocess.SubprocessError):
        print(json.dumps({"status": "not_complete", "reason": "destination_unavailable_or_local_conversion_failed"}))
        return 2
    print(json.dumps(result, sort_keys=True))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
