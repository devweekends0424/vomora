# Offline latency exports

Rust `--summary by-model-outcome` rejects malformed JSONL. The opt-in
`--summary by-model-outcome-tail-aware` accepts only an EOF parse error on
the final unterminated line. It adds an `incomplete_tail` row (missing=1,
n=0, blank percentiles), not a failed or zero-duration reply. It does not
identify the affected turn, diagnose a process exit, or detect missing
events that never left any bytes. Other malformed lines still fail.

Summary times are integer milliseconds. For each model outcome, p50/p95 use
nearest rank on measured values only; `n` is that denominator. Measured zero
counts. Missing timing, unknown clock, and interrupted/discontinuous clock
are accounted for separately. Model outcomes are not speaker playback.

`fixtures/latency-export-compat.jsonl` is synthetic and shared by both tests.
The Rust CSV `outcome,tts_route,start_to_terminal_ms` maps to Python's
`outcome,route,elapsed_ms`; for the fixture the milliseconds are 0, 40, and
missing in both. Rust legacy/general values use `unknown` (new timing columns
use blank); Python uses JSON null. Python keeps only allowlisted failures, adds
build/stage and caps elapsed time at 86,400,000 ms. It has no model-candidate
columns or percentile summary and remains strict on all malformed records.
Rust separately exports candidate attempt (ordinal, not milliseconds) and
attempt-to-candidate time (milliseconds). These are distinct exports, not
drop-in substitutes.

## CSV compatibility and sample size

The default `--schema v1` preserves existing headers and cells. An explicit
`--schema v2` prefixes the header with `schema_version` and each data row
with `2`; the header distinguishes v2 even if no rows qualify. V2
model-outcome summaries append `p95_sample_status`: `not_measured` (n=0),
`small_sample` (1–19, nearest-rank P95 is the maximum), or `ok` (n≥20).
This is a sample-count annotation, not a statistical confidence claim.
Inspect `n` rather than `total` for the percentile denominator.

Latency source durations truncate fractional milliseconds toward zero before
serialization (e.g. 999 µs → 0 ms, 1,999 µs → 1 ms). CSV re-reading cannot
restore discarded fractions; blank/unknown cells are not zero. Candidate
attempt is an ordinal. For a fixed-label-only anonymous export explicitly
select `--columns timings,outcome,method,warmth,model`: omit the comparison
group, which can include pseudonymous cohort and benchmark revision labels.

## Paired offline fixtures

`--report-latency-pairs INPUT.json OUTPUT.json` consumes a selected synthetic
JSON file, not runtime JSONL. The input contract is illustrated by
`fixtures/latency-pairs-v1.json`. No hardware or model is opened. Output must
be a new file. Thresholds are explicit positive milliseconds per metric,
and are not universal defaults.

A pair requires exactly one baseline and one candidate for the same trial,
model ordinal, scenario ordinal, output class, and load class. Unknown
output/load groups never enter paired deltas. Treat the ordinals as claims of
the fixture author, not measured machine identity. Duplicate phases and
missing halves are excluded from pair counts; missing per-metric values do
not count as zero. Regression is flagged at median(candidate minus baseline)
at or above the corresponding threshold. No pairs means no verdict. Route
and load groups retain separate nearest-rank P95 and sample counts by phase.
Those descriptive P95s include measured unpaired observations, unlike the
paired changes. Maxima refer to the original 1-based input row in the
sanitized raw list; tied maxima point to the last qualifying input row.
Original trial/model/scenario IDs and arbitrary labels are not in the
report. Data is not evidence of acoustic output or real model performance.

For two overlapping fixture shards from **the same ordinal namespace**, use
`--report-latency-pairs FIRST.json SECOND.json OUTPUT.json`. Thresholds
must match. Identical copies count once. Conflicting copies of a key are all
excluded; the report cannot infer which copy was authoritative. The quality
categories partition the input: conflict rows, identical discarded copies,
retained unknown-condition rows, retained partially/fully unmeasured rows,
and retained fully measured rows. The raw row number in a merged report is
the 1-based retained order, not an original shard line. Passing two shards
does not merge arbitrary runtime logs.

## Repeatable ten-second synthetic replay

1. Record exact source commit, enabled features, and the fixture used. Use a
   single recorded environment; do not run two variants simultaneously.
2. Inject 600 ticks on a virtual 60 Hz clock, numbered 0–599 with monotonic
   time `floor(tick * 1000 / 60)` ms. End at the 10,000 ms boundary. Reset
   between runs. The synthetic workload computes the same tick checksum.
3. Variant off: do the same CPU work without recording. Variant on: every
   fourth tick also records an in-memory latency event and encodes it to JSON.
   Do not write actual logs. Repeat an equal number of complete runs.
4. Compare process CPU time across the same number of ticks, plus wall-time
   synthetic throughput, leaving display FPS blank. Keep samples and specify
   measurement scope. An unchanged checksum verifies input workload, not
   equal performance. This procedure does not start a renderer or measure
   GPU/OBS FPS, speakers, or external services.

| Observation | Start | End | Evidence |
|---|---|---|---|
| Replay window | tick 0 | 10,000 ms virtual boundary | 600 ordered ticks |
| Process CPU / throughput | just before batch | immediately after batch | process CPU, wall time and ticks |
| Actual displayed or captured FPS | not sampled | not sampled | HOLD |
