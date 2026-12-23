# 共有用の遅延診断 / Shareable latency diagnostics

Use `tools/export_latency_diagnostics.py` with an explicitly selected JSONL
file and a new output path. Use `--share` for sharing; the older output
without that flag is a local per-failure diagnostic, not the share format.

- `--share` defaults to the last 60 minutes, in relative 15-minute buckets.
  Use `--minutes` for 1–1440 minutes and `--end-unix-ms` to replay a range.
  The left endpoint is excluded and the right endpoint is included.
- `--expected` is an independently known number of samples in that range;
  omit it if unknown. Zero observed failures and unmeasured buckets are
  distinct. JSON uses null for an unknown value and `--csv` uses an empty cell.
- The share file keeps the build ID, counts, and relative time ranges.
  It does not include device names, prompts, event text or exact event times.
  Unknown inputs and out-of-window future records are counted separately.
  Nothing is uploaded; check the resulting counts before sharing.
