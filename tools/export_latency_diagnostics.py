#!/usr/bin/env python3
"""Write a local redacted summary from explicitly selected latency events."""
import argparse
import csv
import json
from pathlib import Path
import re
import sys
import time

BUILD = re.compile(r"[0-9a-f]{7,40}")
FAILURES = {
    "reply_cancelled": "reply",
    "reply_failed": "reply",
    "empty_reply": "reply",
    "speech_muted": "tts_not_started",
    "speech_suppressed": "tts_not_started",
    "speech_cancelled": "tts",
    "speech_failed": "tts",
    "output_not_observed": "audio_output",
}
ROUTES = {
    "macos_say", "voicevox_local", "mlx_audio_local", "irodori_local",
    "openai_speech_api", "openai_realtime",
}
BUCKET_MS = 15 * 60_000
DEFAULT_MINUTES = 60
MAX_MINUTES = 24 * 60
MAX_TIMESTAMP_MS = 253_402_300_799_999


def share_summary(events, minutes, end_ms, expected):
    """Summarize explicitly selected events; never infer completeness from silence."""
    start = end_ms - minutes * 60_000
    buckets = [dict(observed=0, failures=0) for _ in range((minutes + 14) // 15)]
    unknown = future = 0
    for event in events:
        if not isinstance(event, dict) or (event.get("component"), event.get("event")) != ("latency", "reply_latency"):
            continue
        stamp = event.get("timestamp_unix_ms")
        if type(stamp) is not int or not 0 <= stamp <= MAX_TIMESTAMP_MS:
            unknown += 1
            continue
        if stamp > end_ms:
            future += 1
            continue
        if stamp <= start:
            continue
        details = event.get("details")
        outcome = details.get("outcome") if isinstance(details, dict) else None
        if not isinstance(outcome, str) or (outcome not in FAILURES and outcome != "output_observed"):
            unknown += 1
            continue
        bucket = buckets[(end_ms - stamp) // BUCKET_MS]
        bucket["observed"] += 1
        bucket["failures"] += outcome in FAILURES
    observed = sum(bucket["observed"] for bucket in buckets)
    if expected is not None and observed > expected:
        raise ValueError("observed total exceeds expected total")
    missing = None if expected is None else expected - observed
    coverage = "unknown" if missing is None else "partial" if missing or unknown else "complete"
    rows = [dict(age_min_from=i * 15, age_min_to=min((i + 1) * 15, minutes),
                 observed=bucket["observed"],
                 failures=bucket["failures"] if bucket["observed"] or coverage == "complete" else None)
            for i, bucket in enumerate(buckets)]
    return {"format": "vomora-latency-share-v1", "window_minutes": minutes,
            "coverage": coverage, "missing": missing, "unknown": unknown,
            "future": future, "buckets": rows}


def write_share_csv(stream, build, summary):
    fields = ("format", "build", "window_minutes", "coverage", "missing", "unknown", "future",
              "age_min_from", "age_min_to", "observed", "failures")
    writer = csv.DictWriter(stream, fieldnames=fields)
    writer.writeheader()
    fixed = {key: summary[key] for key in fields if key in summary}
    for row in summary["buckets"]:
        writer.writerow(dict(fixed, build=build, **row))


def safe_record(event, build):
    if not isinstance(event, dict) or (event.get("component"), event.get("event")) != ("latency", "reply_latency"):
        return None
    details = event.get("details")
    if not isinstance(details, dict):
        return None
    failure = details.get("outcome")
    if not isinstance(failure, str) or failure not in FAILURES:
        return None
    route = details.get("tts_route")
    elapsed = details.get("start_to_terminal_ms")
    return {"build": build, "stage": FAILURES[failure], "outcome": failure,
            "route": route if isinstance(route, str) and route in ROUTES else None,
            "elapsed_ms": elapsed if type(elapsed) is int and 0 <= elapsed <= 86_400_000 else None}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("log", type=Path, help="explicitly selected local JSONL diagnostic log")
    parser.add_argument("--build", required=True, help="build's Git commit (7–40 lowercase hex digits)")
    parser.add_argument("--output", required=True, type=Path, help="create one new local output file; never overwrite")
    parser.add_argument("--share", action="store_true", help="write only aggregate counts by 15-minute relative bucket")
    parser.add_argument("--csv", action="store_true", help="output share summary as CSV instead of JSON")
    parser.add_argument("--minutes", type=int, help="share lookback: 1–1440 minutes, default 60")
    parser.add_argument("--end-unix-ms", type=int, help="share window end; defaults to current time")
    parser.add_argument("--expected", type=int, help="independently known count in the selected window; omit if unknown")
    args = parser.parse_args()
    if not BUILD.fullmatch(args.build):
        parser.error("build must be a Git commit identifier")
    if not args.share and (args.csv or any(x is not None for x in (args.minutes, args.end_unix_ms, args.expected))):
        parser.error("window, coverage and CSV options require --share")
    minutes = DEFAULT_MINUTES if args.minutes is None else args.minutes
    now_ms = time.time_ns() // 1_000_000
    end = now_ms if args.end_unix_ms is None else args.end_unix_ms
    if args.share and (not 1 <= minutes <= MAX_MINUTES or not minutes * 60_000 <= end <= now_ms):
        parser.error("share window must be 1–1440 minutes, ending no later than now")
    if args.expected is not None and not 0 <= args.expected <= 16 * 1024 * 1024:
        parser.error("expected count is outside the supported range")
    try:
        with args.log.open("rb") as stream:
            data = stream.read(16 * 1024 * 1024 + 1)
        if len(data) > 16 * 1024 * 1024:
            raise ValueError("selected log is too large")
        events = (json.loads(line) for line in data.splitlines() if line.strip())
        summary = (dict(share_summary(events, minutes, end, args.expected), build=args.build)
                   if args.share else {"failures": [r for e in events if (r := safe_record(e, args.build)) is not None]})
        with args.output.open("x", encoding="utf-8", newline="") as stream:
            if args.csv:
                write_share_csv(stream, args.build, summary)
            else:
                json.dump(summary, stream, indent=2)
                stream.write("\n")
    except (OSError, ValueError) as error:
        # JSON decoding errors can echo parts of the input; avoid logging details.
        print(f"FAIL: {type(error).__name__}", file=sys.stderr)
        return 1
    print("Exported aggregate summary locally. Nothing was sent." if args.share else
          f"Exported {len(summary['failures'])} records locally. Nothing was sent.")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
