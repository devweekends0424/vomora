#!/usr/bin/env python3
"""Report anonymous OBS source counts from a read-only scene export on stdin."""

from collections import Counter
import json
import sys

MAX_BYTES = 2 * 1024 * 1024
WINDOW_SOURCE_IDS = frozenset({"window_capture", "window_capture_v2"})
SCREEN_SOURCE_IDS = frozenset({"screen_capture"})
TEXT_SOURCE_IDS = frozenset({"text_ft2_source", "text_ft2_source_v2"})
AUDIO_SOURCE_IDS = frozenset({"macos_audio_capture", "coreaudio_input_capture",
                              "coreaudio_output_capture"})
STRUCTURAL_IDS = frozenset({"scene", "group"})


def source_id(source):
    versioned = source.get("versioned_id")
    if isinstance(versioned, str) and versioned.strip():
        return versioned
    legacy = source.get("id")
    return legacy if isinstance(legacy, str) and legacy.strip() else None


def summarize(document, diagnostics=False):
    if not isinstance(document, dict) or not isinstance(document.get("sources"), list):
        raise ValueError
    counts = dict.fromkeys(("syphon_input", "window_capture", "screen_capture",
                            "freetype_text_from_file", "macos_audio_input_or_output"), 0)
    kinds = dict.fromkeys(("unknown_type", "unresolved_type", "malformed_record",
                           "structural", "recognized_not_from_file"), 0)
    enabled = dict.fromkeys(("true", "false", "unknown"), 0)
    names = Counter()
    uuids = Counter()
    for source in document["sources"]:
        if not isinstance(source, dict):
            kinds["malformed_record"] += 1
            continue
        kind = source_id(source)
        if kind == "syphon-input":
            counts["syphon_input"] += 1
        elif kind in WINDOW_SOURCE_IDS:
            counts["window_capture"] += 1
        elif kind in SCREEN_SOURCE_IDS:
            counts["screen_capture"] += 1
        elif kind in TEXT_SOURCE_IDS:
            settings = source.get("settings")
            if isinstance(settings, dict) and settings.get("from_file") is True:
                counts["freetype_text_from_file"] += 1
            else:
                kinds["recognized_not_from_file"] += 1
        elif kind in AUDIO_SOURCE_IDS:
            counts["macos_audio_input_or_output"] += 1
        elif kind in STRUCTURAL_IDS:
            kinds["structural"] += 1
        elif kind is None:
            kinds["unresolved_type"] += 1
        else:
            kinds["unknown_type"] += 1

        if diagnostics:
            state = source.get("enabled")
            key = "true" if state is True else "false" if state is False else "unknown"
            enabled[key] += 1
            name, uid = source.get("name"), source.get("uuid")
            if isinstance(name, str) and name:
                names[name] += 1
            if isinstance(uid, str) and uid:
                uuids[uid] += 1

    if diagnostics:
        counts["diagnostics"] = {
            **kinds,
            "source_enabled_field_counts": enabled,
            "duplicate_name_groups": sum(value > 1 for value in names.values()),
            "duplicate_uuid_groups": sum(value > 1 for value in uuids.values()),
            "preview_observation": "unverified",
            "program_observation": "unverified",
            "streaming_and_recording": "unverified",
        }
    return counts


def unique_object(pairs):
    result = {}
    for key, value in pairs:
        if key in result:
            raise ValueError
        result[key] = value
    return result


def reject_non_json_constant(_):
    raise ValueError


def main():
    args = sys.argv[1:]
    usage = "Usage: obs_source_summary.py [--diagnostics | --anonymous] < scene-export.json"
    if args == ["--help"]:
        print(usage)
        return 0
    if args not in ([], ["--diagnostics"], ["--anonymous"]) or sys.stdin.isatty():
        print(usage, file=sys.stderr)
        return 2
    try:
        raw = sys.stdin.buffer.read(MAX_BYTES + 1)
        if len(raw) > MAX_BYTES:
            raise ValueError
        document = json.loads(raw, object_pairs_hook=unique_object,
                              parse_constant=reject_non_json_constant)
        summary = summarize(document, diagnostics=bool(args))
    except (OSError, ValueError, RecursionError):
        # Parser snippets, paths, input text, and settings must never be echoed.
        print("Invalid, unreadable or oversized OBS scene export.", file=sys.stderr)
        return 2
    print(json.dumps(summary, indent=2, sort_keys=True))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
