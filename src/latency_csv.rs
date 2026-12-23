//! Explicit, offline export. Never copy values outside the fixed low-cardinality
//! schema: an arbitrary path or spreadsheet formula may be present in a log.
use serde_json::Value;
use std::{
    ffi::OsString,
    fs::{self, OpenOptions},
    io::{Read, Write},
    path::Path,
};

const MAX_LOG_BYTES: u64 = 16 * 1024 * 1024;
// At fewer than 20 samples, nearest-rank P95 is the maximum, not an
// informative measure of the upper tail. This is not a confidence bound.
const P95_MIN_FOR_NONMAX_RANK: usize = 20;

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Schema {
    #[default]
    Legacy,
    V2,
}

// All callers supply already-sanitized CSV with fixed columns and no quoted
// newlines. Prefix the schema only when requested; old CSV readers see v1.
fn label_schema(csv: &str, schema: Schema) -> String {
    if schema == Schema::Legacy {
        return csv.to_owned();
    }
    let mut out = String::with_capacity(csv.len());
    let mut lines = csv.split_inclusive('\n');
    if let Some(header) = lines.next() {
        out.push_str("schema_version,");
        out.push_str(header);
        for line in lines {
            out.push_str("2,");
            out.push_str(line);
        }
    }
    out
}
const NETWORK_SEGMENTS: &[&str] = &[
    "confirmed_input_to_submit_ms",
    "submit_to_llm_worker_start_ms",
    "llm_worker_start_to_http_dispatch_ms",
    "http_dispatch_to_response_headers_ms",
    "http_response_headers_to_body_parsed_ms",
    "worker_result_ready_to_ui_poll_ms",
    "llm_start_to_first_meaningful_candidate_ms",
    "llm_start_to_last_meaningful_progress_ms",
    "first_candidate_received_to_validation_finished_ms",
    "repair_wait_ms",
    "validation_excluding_repair_ms",
    "accepted_model_attempt",
    "accepted_model_attempt_to_candidate_ms",
    "submit_to_model_terminal_ms",
];
const TIMINGS: &[&str] = &[
    "stt_start_to_completion_observed_ms",
    "stt_completion_observed_to_submit_ms",
    "submit_to_llm_start_ms",
    "llm_start_to_reply_ready_ms",
    "llm_start_to_first_model_text_ms",
    "llm_start_to_first_plain_sentence_candidate_ms",
    "reply_ready_to_tts_start_ms",
    "tts_start_to_output_observed_ms",
    "start_to_output_observed_ms",
    "start_to_terminal_ms",
    "confirmed_input_to_submit_ms",
    "submit_to_llm_worker_start_ms",
    "llm_worker_start_to_http_dispatch_ms",
    "http_dispatch_to_response_headers_ms",
    "http_response_headers_to_body_parsed_ms",
    "worker_result_ready_to_ui_poll_ms",
    "llm_start_to_first_meaningful_candidate_ms",
    "llm_start_to_last_meaningful_progress_ms",
    "first_candidate_received_to_validation_finished_ms",
    "repair_wait_ms",
    "validation_excluding_repair_ms",
    "accepted_model_attempt",
    "accepted_model_attempt_to_candidate_ms",
    "submit_to_model_terminal_ms",
];
const OUTCOMES: &[&str] = &[
    "reply_cancelled",
    "reply_failed",
    "empty_reply",
    "speech_muted",
    "speech_suppressed",
    "output_observed",
    "output_not_observed",
    "speech_cancelled",
    "speech_failed",
];
const ROUTES: &[&str] = &[
    "macos_say",
    "voicevox_local",
    "mlx_audio_local",
    "irodori_local",
    "openai_speech_api",
    "openai_realtime",
];
const SOURCES: &[&str] = &["chat_submit", "dialogue_queue"];
const WARMTH: &[&str] = &["cold", "warm", "unknown"];
const UNKNOWN: &str = "unknown";
const MODEL_OUTCOMES: &[&str] = &[
    "accepted",
    "local_fallback",
    "cancelled",
    "cancelled_during_repair",
    "timed_out",
    "safety_stopped",
    "validation_failed",
    "request_failed",
    "worker_disconnected",
    "empty",
    "not_applicable",
];
const CLOCK_SCOPES: &[&str] = &["no_interruption_observed", "interrupted", "discontinuous"];

fn select_columns(selection: &str) -> Result<Vec<&'static str>, &'static str> {
    let mut columns = vec![];
    for group in selection.split(',') {
        let fields: &[&'static str] = match group {
            "timings" => TIMINGS,
            "outcome" => &["outcome"],
            "model" => &["model_outcome", "clock_scope"],
            "comparison" => &[
                "comparison_cohort",
                "reply_length_class",
                "reply_characters",
                "reply_sentences",
                "benchmark_revision",
                "ollama_reported_load_ns",
                "ndjson_empty_body_frames",
                "ndjson_blank_lines",
                "ndjson_sentence_decision",
                "stream_lexical_chars_per_second",
            ],
            "provider_load_status" => &["ollama_reported_load_status"],
            "method" => &["source", "tts_route"],
            "warmth" => &["warmth"],
            _ => {
                return Err(
                    "列は timings,outcome,method,warmth,model,comparison,provider_load_status から選択してください。",
                );
            }
        };
        for &field in fields {
            if columns.contains(&field) {
                return Err("同じ列グループは一度だけ指定してください。");
            }
            columns.push(field);
        }
    }
    Ok(columns)
}

fn allowed_value<'a>(value: &'a Value, allow: &[&str]) -> &'a str {
    value
        .as_str()
        .filter(|text| allow.contains(text))
        .unwrap_or(UNKNOWN)
}

fn export(log: &str, columns: &[&str], warmth: &str) -> Result<String, &'static str> {
    if !WARMTH.contains(&warmth) {
        return Err("区分は cold / warm / unknown から選択してください。");
    }
    let mut csv = columns.join(",");
    csv.push('\n');
    for line in log.lines().filter(|line| !line.trim().is_empty()) {
        let event: Value = serde_json::from_str(line)
            .map_err(|_| "JSONLに読めない行があります。書き出しは行いませんでした。")?;
        if event["component"] != "latency" || event["event"] != "reply_latency" {
            continue;
        }
        let details = &event["details"];
        for (i, &field) in columns.iter().enumerate() {
            if i > 0 {
                csv.push(',');
            }
            match field {
                "outcome" => csv.push_str(allowed_value(&details[field], OUTCOMES)),
                "model_outcome" => csv.push_str(allowed_value(&details[field], MODEL_OUTCOMES)),
                "clock_scope" => csv.push_str(allowed_value(&details[field], CLOCK_SCOPES)),
                "ndjson_sentence_decision" => {
                    if let Some(code) = details[field].as_u64().filter(|n| (1..=7).contains(n)) {
                        csv.push_str(&code.to_string());
                    }
                }
                "stream_lexical_chars_per_second" => {
                    if details["clock_scope"] == "no_interruption_observed"
                        && let Some(rate) = details[field].as_u64().filter(|&n| n <= 1_000_000)
                    { csv.push_str(&rate.to_string()); }
                }
                "reply_characters" | "reply_sentences" => {
                    if let Some(count) = details[field].as_u64().filter(|&n| n <= super::MAX_CHAT_MESSAGE_CHARS as u64) {
                        csv.push_str(&count.to_string());
                    }
                }
                "comparison_cohort" => {
                    if let Some(label) = details[field]
                        .as_str()
                        .filter(|label| super::reply_comparison::valid_label(label))
                    {
                        csv.push_str(label);
                    }
                }
                "reply_length_class" => {
                    csv.push_str(allowed_value(&details[field], &["short", "long"]))
                }
                "benchmark_revision" => {
                    if let Some(revision) = details[field].as_str().filter(|revision| {
                        super::japanese_quality_fixtures::valid_revision(revision)
                    }) {
                        csv.push_str(revision);
                    }
                }
                "ollama_reported_load_status" => {
                    csv.push_str(allowed_value(&details[field], &["absent", "valid", "invalid"]));
                }
                "ollama_reported_load_ns" | "ndjson_empty_body_frames" | "ndjson_blank_lines" => {
                    if let Some(value) = details[field].as_u64() {
                        csv.push_str(&value.to_string());
                    }
                }

                "source" => csv.push_str(allowed_value(&details[field], SOURCES)),
                "tts_route" => csv.push_str(allowed_value(&details[field], ROUTES)),
                "warmth" => csv.push_str(warmth),
                latency if TIMINGS.contains(&latency) => {
                    if let Some(value) = details[latency].as_u64() {
                        csv.push_str(&value.to_string());
                    } else if !NETWORK_SEGMENTS.contains(&latency) {
                        csv.push_str(UNKNOWN);
                    }
                }
                _ => return Err("書き出しに未対応の列です。"),
            }
        }
        csv.push('\n');
    }
    Ok(csv)
}

fn pre_speech_rows(log: &str) -> Result<String, &'static str> {
    use std::fmt::Write as _;
    // This export does not require a speech route, synthesis or sink observation.
    let mut out = "submit_to_accepted_reply_ms\n".to_owned();
    for line in log.lines().filter(|line| !line.trim().is_empty()) {
        let event: Value = serde_json::from_str(line).map_err(|_| "JSONLに読めない行があります。")?;
        let d = &event["details"];
        if event["component"] == "latency" && event["event"] == "reply_latency"
            && d["source"] == "chat_submit" && d["model_outcome"] == "accepted"
            && d["clock_scope"] == "no_interruption_observed"
            && let Some(ms) = d["submit_to_model_terminal_ms"].as_u64()
        {
            let _ = writeln!(out, "{ms}");
        }
    }
    Ok(out)
}

#[cfg(test)]
fn summarize(log: &str) -> Result<String, &'static str> {
    summarize_outcomes(log, false, Schema::Legacy)
}

fn summarize_outcomes(
    log: &str,
    allow_incomplete_tail: bool,
    schema: Schema,
) -> Result<String, &'static str> {
    #[derive(Default)]
    struct Bucket {
        total: usize,
        excluded: usize,
        clock_unknown: usize,
        missing: usize,
        measured: Vec<u64>,
    }
    let mut buckets = std::collections::BTreeMap::<String, Bucket>::new();
    let mut lines = log.split_inclusive('\n').peekable();
    while let Some(line) = lines.next() {
        if line.trim().is_empty() {
            continue;
        }
        let event: Value = match serde_json::from_str(line) {
            Ok(event) => event,
            Err(error)
                if allow_incomplete_tail
                    && error.is_eof()
                    && !line.ends_with('\n')
                    && lines.peek().is_none() =>
            {
                // Can't attribute a partial row to a turn, outcome, or even a component.
                let group = buckets.entry("incomplete_tail".to_owned()).or_default();
                group.total += 1;
                group.missing += 1;
                break;
            }
            Err(_) => return Err("JSONLに読めない行があります。"),
        };
        if event["component"] != "latency" || event["event"] != "reply_latency" {
            continue;
        }
        let detail = &event["details"];
        let kind = allowed_value(&detail["model_outcome"], MODEL_OUTCOMES);
        if kind == "not_applicable" {
            continue;
        }
        let group = buckets.entry(kind.to_owned()).or_default();
        group.total += 1;
        match allowed_value(&detail["clock_scope"], CLOCK_SCOPES) {
            "interrupted" | "discontinuous" => {
                group.excluded += 1;
                continue;
            }
            "no_interruption_observed" => {}
            _ => {
                group.clock_unknown += 1;
                continue;
            }
        }
        if let Some(ms) = detail["submit_to_model_terminal_ms"].as_u64() {
            group.measured.push(ms);
        } else {
            group.missing += 1;
        }
    }
    use std::fmt::Write as _;
    let mut out = "model_outcome,total,interrupted_excluded,clock_unknown_excluded,missing_ms,n,p50_ms,p95_ms".to_owned();
    if schema == Schema::V2 {
        out.push_str(",p95_sample_status");
    }
    out.push('\n');
    for (kind, mut group) in buckets {
        group.measured.sort_unstable();
        let n = group.measured.len();
        let quantile = |p: usize| {
            group
                .measured
                .get((n * p).div_ceil(100).saturating_sub(1))
                .map(u64::to_string)
                .unwrap_or_default()
        };
        let _ = write!(
            out,
            "{kind},{},{},{},{},{n},{},{}",
            group.total,
            group.excluded,
            group.clock_unknown,
            group.missing,
            quantile(50),
            quantile(95)
        );
        if schema == Schema::V2 {
            out.push_str(match n {
                0 => ",not_measured",
                1..P95_MIN_FOR_NONMAX_RANK => ",small_sample",
                _ => ",ok",
            });
        }
        out.push('\n');
    }
    Ok(out)
}

fn summarize_comparisons(log: &str) -> Result<String, &'static str> {
    #[derive(Default)]
    struct Group {
        total: usize,
        excluded: usize,
        missing: usize,
        measured: Vec<u64>,
    }
    let mut groups = std::collections::BTreeMap::<(String, String, String), Group>::new();
    let mut unassigned = 0usize;
    for line in log.lines().filter(|line| !line.trim().is_empty()) {
        let event: Value =
            serde_json::from_str(line).map_err(|_| "JSONLに読めない行があります。")?;
        if event["component"] != "latency" || event["event"] != "reply_latency" {
            continue;
        }
        let detail = &event["details"];
        if detail["model_outcome"] != "accepted" {
            continue;
        }
        let Some(cohort) = detail["comparison_cohort"]
            .as_str()
            .filter(|label| super::reply_comparison::valid_label(label))
        else {
            unassigned += 1;
            continue;
        };
        let revision = match detail.get("benchmark_revision") {
            None | Some(Value::Null) => "not_a_benchmark",
            Some(Value::String(value))
                if super::japanese_quality_fixtures::valid_revision(value) =>
            {
                value
            }
            _ => {
                unassigned += 1;
                continue;
            }
        };
        let length = allowed_value(&detail["reply_length_class"], &["short", "long"]);
        let group = groups
            .entry((cohort.to_owned(), revision.to_owned(), length.to_owned()))
            .or_default();
        group.total += 1;
        if detail["clock_scope"] != "no_interruption_observed" {
            group.excluded += 1;
            continue;
        }
        if let Some(ms) = detail["submit_to_model_terminal_ms"].as_u64() {
            group.measured.push(ms);
        } else {
            group.missing += 1;
        }
    }
    use std::fmt::Write as _;
    let mut out = "comparison_cohort,benchmark_revision,reply_length_class,total,excluded_clock,missing_ms,n,median_ms\n".to_owned();
    for ((tag, revision, length), mut group) in groups {
        group.measured.sort_unstable();
        let n = group.measured.len();
        let median = if n == 0 {
            String::new()
        } else if n % 2 == 1 {
            group.measured[n / 2].to_string()
        } else {
            let sum = group.measured[n / 2 - 1] as u128 + group.measured[n / 2] as u128;
            if sum % 2 == 1 {
                format!("{}.5", sum / 2)
            } else {
                (sum / 2).to_string()
            }
        };
        let _ = writeln!(
            out,
            "{tag},{revision},{length},{},{},{},{n},{median}",
            group.total, group.excluded, group.missing
        );
    }
    if unassigned != 0 {
        let _ = writeln!(out, "unassigned,unknown,unknown,{unassigned},0,0,0,");
    }
    Ok(out)
}

fn comparison_outcome_rows(log: &str) -> Result<String, &'static str> {
    #[derive(Default)]
    struct Group { total: usize, accepted_measured: usize, generic_ack: usize, not_accepted: usize, unknown: usize }
    let mut groups = std::collections::BTreeMap::<(String, String), Group>::new();
    for line in log.lines().filter(|line| !line.trim().is_empty()) {
        let event: Value = serde_json::from_str(line).map_err(|_| "JSONLに読めない行があります。")?;
        let d = &event["details"];
        if event["component"] != "latency" || event["event"] != "reply_latency"
            || d["model_outcome"] == "not_applicable"
        { continue; }
        let label = d["comparison_cohort"].as_str().filter(|s| super::reply_comparison::valid_label(s)).unwrap_or("unassigned");
        let revision = d["benchmark_revision"].as_str().filter(|s| super::japanese_quality_fixtures::valid_revision(s))
            .unwrap_or(if d["benchmark_revision"].is_null() { "not_a_benchmark" } else { "unknown" });
        let group = groups.entry((label.to_owned(), revision.to_owned())).or_default();
        group.total += 1;
        match (allowed_value(&d["model_outcome"], MODEL_OUTCOMES), d["generic_acknowledgement"].as_bool()) {
            ("accepted", Some(true)) => group.generic_ack += 1,
            ("accepted", Some(false))
                if d["clock_scope"] == "no_interruption_observed" && d["submit_to_model_terminal_ms"].as_u64().is_some()
                    => group.accepted_measured += 1,
            ("accepted" | "unknown", _) => group.unknown += 1,
            _ => group.not_accepted += 1,
        }
    }
    use std::fmt::Write as _;
    let mut out = "cohort,benchmark_revision,attempts,accepted_non_ack_measured,ack_only,not_accepted,unknown_quality_or_time\n".to_owned();
    for ((label, revision), g) in groups {
        let _ = writeln!(out, "{label},{revision},{},{},{},{},{}", g.total, g.accepted_measured, g.generic_ack, g.not_accepted, g.unknown);
    }
    Ok(out)
}

pub(super) fn run(args: &[OsString]) -> Result<(), &'static str> {
    let [input, output, opts @ ..] = args else {
        return Err(
            "使い方: --export-reply-latency-csv INPUT.jsonl OUTPUT.csv [--columns timings,outcome,method,warmth,model,comparison] [--warmth cold|warm|unknown] [--schema v1|v2] または [--summary by-model-outcome|by-model-outcome-tail-aware|by-comparison|by-comparison-outcomes|pre-speech]",
        );
    };
    let mut columns = None;
    let mut warmth = None;
    let mut summary: Option<&str> = None;
    let mut schema = None;
    for pair in opts.chunks(2) {
        match pair {
            [key, value] if key == "--columns" && columns.is_none() => {
                columns = Some(select_columns(value.to_str().ok_or("列指定が不正です。")?)?);
            }
            [key, value] if key == "--summary" && summary.is_none() => {
                summary = Some(match value.to_str() {
                    Some("by-model-outcome") => "by-model-outcome",
                    Some("by-model-outcome-tail-aware") => "by-model-outcome-tail-aware",
                    Some("by-comparison") => "by-comparison",
                    Some("by-comparison-outcomes") => "by-comparison-outcomes",
                    Some("pre-speech") => "pre-speech",
                    _ => return Err("未対応の集計方式です。"),
                });
            }
            [key, value] if key == "--schema" && schema.is_none() => {
                schema = Some(match value.to_str() {
                    Some("v1") => Schema::Legacy,
                    Some("v2") => Schema::V2,
                    _ => return Err("CSVの版は v1 または v2 を指定してください。"),
                });
            }
            [key, value] if key == "--warmth" && warmth.is_none() => {
                warmth = Some(value.to_str().ok_or("区分指定が不正です。")?);
            }
            _ => return Err("繰り返しまたは未対応のオプションです。"),
        }
    }
    if summary.is_some() && (columns.is_some() || warmth.is_some()) {
        return Err("--summary と --columns / --warmth は併用できません。");
    }
    let columns = columns.unwrap_or(select_columns(
        "timings,outcome,method,warmth,model,comparison",
    )?);
    let log = read_local(Path::new(input))?;
    let schema = schema.unwrap_or_default();
    let csv = match summary {
        Some("by-model-outcome") => summarize_outcomes(&log, false, schema)?,
        Some("by-model-outcome-tail-aware") => summarize_outcomes(&log, true, schema)?,
        Some("by-comparison") => summarize_comparisons(&log)?,
        Some("by-comparison-outcomes") => comparison_outcome_rows(&log)?,
        Some("pre-speech") => pre_speech_rows(&log)?,
        _ => export(&log, &columns, warmth.unwrap_or(UNKNOWN))?,
    };
    let csv = label_schema(&csv, schema);
    write_new(Path::new(output), &csv)
}

pub(super) fn run_pairs(args: &[OsString]) -> Result<(), &'static str> {
    let report = match args {
        [input, _] => super::latency_pair_report::render(&read_local(Path::new(input))?)?,
        [first, second, _] => super::latency_pair_report::render_merged(
            &read_local(Path::new(first))?,
            &read_local(Path::new(second))?,
        )?,
        _ => return Err("使い方: --report-latency-pairs INPUT.json [PART2.json] OUTPUT.json"),
    };
    write_new(Path::new(&args[args.len() - 1]), &report)
}

fn read_local(input: &Path) -> Result<String, &'static str> {
    if !fs::metadata(input).is_ok_and(|metadata| metadata.is_file()) {
        return Err("入力には通常ファイルを指定してください。");
    }
    let mut log = String::new();
    fs::File::open(input)
        .map_err(|_| "入力ログを開けません。")?
        .take(MAX_LOG_BYTES + 1)
        .read_to_string(&mut log)
        .map_err(|_| "入力ログをUTF-8として読めません。")?;
    if log.len() as u64 > MAX_LOG_BYTES {
        return Err("入力ログの上限は16 MiBです。");
    }
    Ok(log)
}

fn write_new(output: &Path, data: &str) -> Result<(), &'static str> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options
        .open(output)
        .map_err(|_| "出力先は新規ファイルだけ指定できます。")?
        .write_all(data.as_bytes())
        .map_err(|_| "書き出しに失敗しました。")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reply_progress_fixture_generic_acknowledgements_remain_in_twenty_attempts() {
        use super::super::reply_latency::{Outcome, Source, Trace, ModelOutcome};
        let cohort = "c1234567890abcdef-0000000000000001";
        let mut lines = Vec::new();
        let start = std::time::Instant::now();
        for i in 0..20 {
            let mut trace = Trace::new(Source::ChatSubmit, start).with_comparison_cohort(cohort.into());
            if i < 18 {
                trace.model_outcome(ModelOutcome::Accepted);
                trace.reply_length(["はい。", "了解です！", "Okay.", "なるほど…"][i%4]);
            } else {
                trace.model_outcome(ModelOutcome::TimedOut);
            }
            let value = trace.finish(Outcome::SpeechMuted, std::time::Instant::now());
            lines.push(serde_json::json!({"component":"latency","event":"reply_latency","details":value}).to_string());
        }
        let out = comparison_outcome_rows(&lines.join("\n")).unwrap();
        assert!(out.contains(&format!("{cohort},not_a_benchmark,20,0,18,2,0")));
        assert!(!out.contains("了解"));
    }

    #[test]
    fn reply_progress_fixture_mixed_legacy_and_current_csv_export_fail_closed() {
        let dir = super::super::stt_job::Workspace::create(&std::env::temp_dir()).unwrap();
        let input = dir.audio();
        let output = dir.output_base().with_extension("txt");
        let log = concat!(
            r#"{"component":"latency","event":"reply_latency","details":{"model_outcome":"accepted","source":"chat_submit","reply_length_class":"short","prompt":"PRIVATE","tts_route":"=FORMULA"}}"#,
            "\n",
            r#"{"component":"latency","event":"reply_latency","details":{"model_outcome":"accepted","source":"chat_submit","clock_scope":"no_interruption_observed","reply_length_class":"short","reply_characters":8,"reply_sentences":1,"ndjson_sentence_decision":1,"stream_lexical_chars_per_second":12,"path":"PRIVATE"}}"#,
            "\n",
            r#"{"component":"latency","event":"reply_latency","details":{"source":"chat_submit","clock_scope":"discontinuous","stream_lexical_chars_per_second":99,"ndjson_sentence_decision":"=FORMULA","tts_route":"=FORMULA"}}"#,
        );
        std::fs::write(&input, log).unwrap();
        run(&[input.into_os_string(), output.clone().into_os_string(), "--columns".into(), "comparison,method,model".into()]).unwrap();
        let csv = std::fs::read_to_string(output).unwrap();
        assert!(!csv.contains("FORMULA") && !csv.contains("PRIVATE"));
        let mut rows = csv.lines();
        let header = rows.next().unwrap().split(',').collect::<Vec<_>>();
        let idx = |name| header.iter().position(|col| *col == name).unwrap();
        let vals = rows.map(|row| row.split(',').collect::<Vec<_>>()).collect::<Vec<_>>();
        assert_eq!(vals.len(), 3);
        assert_eq!(vals[0][idx("stream_lexical_chars_per_second")], "");
        assert_eq!(vals[1][idx("stream_lexical_chars_per_second")], "12");
        assert_eq!(vals[1][idx("ndjson_sentence_decision")], "1");
        assert_eq!(vals[2][idx("stream_lexical_chars_per_second")], "");
        assert_eq!(vals[2][idx("ndjson_sentence_decision")], "");
    }

    #[test]
    fn chat_diagnostics_fixture_pre_speech_export_accepts_missing_audio_and_rejects_bad_time() {
        let line = |state, clock, ms: Value| serde_json::json!({
            "component":"latency","event":"reply_latency","details":{"source":"chat_submit","clock_scope":clock,
                "model_outcome":state,"submit_to_model_terminal_ms":ms,"unrelated":"NEVER COPY"}
        }).to_string();
        let log = [
            line("accepted", "no_interruption_observed", Value::from(151)),
            line("accepted", "no_interruption_observed", Value::from(0)),
            line("accepted", "no_interruption_observed", Value::from(-1)),
            line("accepted", "no_interruption_observed", Value::Null),
            line("accepted", "discontinuous", Value::from(2)),
            line("accepted", "interrupted", Value::from(9)),
            line("accepted", "unknown", Value::from(42)),
            line("cancelled", "no_interruption_observed", Value::from(2)),
        ].join("\n");
        assert_eq!(pre_speech_rows(&log).unwrap(), "submit_to_accepted_reply_ms\n151\n0\n");
    }

    #[test]
    fn privacy_is_allowlisted_and_legacy_fields_are_unknown() {
        let cols = select_columns("method,outcome,warmth").unwrap();
        let log = r#"{"timestamp_unix_ms":1700000000000,"component":"latency","event":"reply_latency","details":{"source":"chat_submit","tts_route":"=FORMULA()","outcome":"output_observed","text":"sentinel-body","path":"sentinel-path","turn_id":9191,"warmth":"warm"}}
{"component":"latency","event":"reply_latency","details":{}}
{"component":"tts","event":"unrelated","details":{"source":"dialogue_queue"}}"#;
        let result = export(log, &cols, "cold").unwrap();
        assert_eq!(
            result,
            "source,tts_route,outcome,warmth\nchat_submit,unknown,output_observed,cold\nunknown,unknown,unknown,cold\n"
        );
    }

    #[test]
    fn reconcile_v0224_headers_and_body_have_distinct_csv_intervals() {
        use crate::reply_latency::{Outcome, RequestMarks, Source, Trace};
        use std::{sync::Arc, time::{Duration, Instant}};
        let t = Instant::now();
        let at = |ms| t + Duration::from_millis(ms);
        let marks = Arc::new(RequestMarks::default());
        marks.worker_started(at(4));
        marks.dispatched(at(10));
        marks.headers_received(at(17));
        marks.body_parsed(at(33));
        let sample = Trace::new(Source::ChatSubmit, t).with_request_marks(None, marks)
            .finish(Outcome::SpeechMuted, at(40));
        let event = serde_json::json!({"component":"latency","event":"reply_latency","details":sample});
        let fields = ["llm_worker_start_to_http_dispatch_ms", "http_dispatch_to_response_headers_ms",
            "http_response_headers_to_body_parsed_ms"];
        assert_eq!(export(&event.to_string(), &fields, UNKNOWN).unwrap(),
            format!("{}\n6,7,16\n", fields.join(",")));
    }

    #[test]
    fn reconcile_v0228_interrupted_turn_is_not_in_summary_distribution() {
        let event = |clock, ms| serde_json::json!({"component":"latency","event":"reply_latency",
            "details":{"source":"chat_submit","clock_scope":clock,"model_outcome":"accepted","submit_to_model_terminal_ms":ms}}).to_string();
        let log = [event("no_interruption_observed", 35), event("interrupted", 60000),
            event("discontinuous", 90000)].join("\n");
        assert!(summarize(&log).unwrap().contains("accepted,3,2,0,0,1,35,35"));
        assert_eq!(pre_speech_rows(&log).unwrap(), "submit_to_accepted_reply_ms\n35\n");
    }

    #[test]
    fn chat_recovery_latency_csv_orders_real_boundaries_and_leaves_absent_blank() {
        use crate::reply_latency::{DraftMarks, Outcome, RequestMarks, Source, Trace};
        use std::{
            sync::Arc,
            time::{Duration, Instant},
        };
        let t = Instant::now();
        let at = |ms| t + Duration::from_millis(ms);
        let mut draft = DraftMarks::default();
        draft.confirmed_edit(at(2));
        let marks = Arc::new(RequestMarks::default());
        let trace = Trace::new(Source::ChatSubmit, at(7))
            .with_request_marks(draft.take_confirmed_input(), marks.clone());
        marks.worker_started(at(9));
        marks.dispatched(at(15));
        marks.headers_received(at(28));
        marks.headers_received(at(58)); // must not overwrite first headers
        let sample = trace.finish(Outcome::SpeechMuted, at(36));
        let full =
            serde_json::json!({"component":"latency","event":"reply_latency","details":sample});
        let missing =
            serde_json::json!({"component":"latency","event":"reply_latency","details":{}});
        let out = export(&format!("{full}\n{missing}"), NETWORK_SEGMENTS, UNKNOWN).unwrap();
        assert_eq!(
            out,
            format!(
                "{}\n5,2,6,13{}\n{}\n",
                NETWORK_SEGMENTS.join(","),
                ",".repeat(NETWORK_SEGMENTS.len() - 4),
                ",".repeat(NETWORK_SEGMENTS.len() - 1)
            )
        );
        assert!(draft.take_confirmed_input().is_none());
    }

    #[test]
    fn reply_comparison_groups_lengths_and_versions_without_mixing_aborted_or_private_rows() {
        use super::super::reply_comparison::output_length_class;
        assert_eq!(output_length_class(80), Some("short"));
        assert_eq!(output_length_class(81), Some("long"));
        let label = "c0123456789abcdef-0000000000000001";
        let other = "c0123456789abcdef-0000000000000002";
        let mut log = String::new();
        for (cohort, revision, length, duration, result) in [
            (label, "jp-quality-v1", "short", 20, "accepted"),
            (label, "jp-quality-v1", "short", 21, "accepted"),
            (label, "jp-quality-v1", "long", 90, "accepted"),
            (label, "jp-quality-v2", "short", 600, "accepted"),
            (other, "jp-quality-v1", "short", 10, "accepted"),
            (label, "jp-quality-v1", "long", 400, "timed_out"),
            ("=danger", "/private/revision", "long", 500, "accepted"),
        ] {
            log.push_str(&serde_json::json!({"component":"latency","event":"reply_latency","details":{
                "comparison_cohort":cohort, "benchmark_revision":revision, "reply_length_class":length,
                "clock_scope":"no_interruption_observed", "submit_to_model_terminal_ms":duration, "model_outcome":result
            }}).to_string());
            log.push('\n');
        }
        let report = summarize_comparisons(&log).unwrap();
        assert!(report.contains(&format!("{label},jp-quality-v1,short,2,0,0,2,20.5")));
        assert!(report.contains(&format!("{label},jp-quality-v1,long,1,0,0,1,90")));
        assert!(report.contains(&format!("{label},jp-quality-v2,short,1,0,0,1,600")));
        assert!(report.contains(&format!("{other},jp-quality-v1,short,1,0,0,1,10")));
        assert!(report.contains("unassigned,unknown,unknown,1,0,0,0,"));
        assert!(
            !report.contains("=danger")
                && !report.contains("/private/revision")
                && !report.contains(",400")
        );
    }

    #[test]
    fn reconcile_v0229_half_success_denominator_and_quantiles_are_distinct() {
        let events = (0..10).map(|i| serde_json::json!({
            "component":"latency","event":"reply_latency","details":{
                "model_outcome":if i < 5 {"accepted"} else if i < 8 {"timed_out"} else {"request_failed"},
                "clock_scope":"no_interruption_observed","submit_to_model_terminal_ms":if i < 5 {20 + 10*i} else {1000+i}
            }}).to_string()).collect::<Vec<_>>().join("\n");
        let summary = summarize(&events).unwrap();
        assert!(summary.contains("accepted,5,0,0,0,5,40,60"));
        assert!(summary.contains("timed_out,3,0,0,0,3,1006,1007"));
        assert!(summary.contains("request_failed,2,0,0,0,2,1008,1009"));
        let total: usize = summary.lines().skip(1).map(|r| r.split(',').nth(1).unwrap().parse::<usize>().unwrap()).sum();
        assert_eq!(total, 10);
    }

    #[test]
    fn reconcile_v0231_length_bands_have_separate_counts_and_medians() {
        let tag = "c0123456789abcdef-0000000000000001";
        let log = [(40, 10), (80, 30), (81, 100), (200, 200)].into_iter()
            .map(|(n, ms)| serde_json::json!({"component":"latency","event":"reply_latency","details":{
                "comparison_cohort":tag,"reply_length_class":super::super::reply_comparison::output_length_class(n),
                "clock_scope":"no_interruption_observed","submit_to_model_terminal_ms":ms,"model_outcome":"accepted"
            }}).to_string()).collect::<Vec<_>>().join("\n");
        let report = summarize_comparisons(&log).unwrap();
        assert!(report.contains(&format!("{tag},not_a_benchmark,short,2,0,0,2,20")));
        assert!(report.contains(&format!("{tag},not_a_benchmark,long,2,0,0,2,150")));
    }

    #[test]
    fn reconcile_v0232_load_status_csv_preserves_zero_and_unknown() {
        use super::super::{reply_comparison::ReportedLoad, reply_latency::{Trace, Source, Outcome, RequestMarks}};
        use std::{sync::Arc, time::Instant};
        let lines = [Some(ReportedLoad::Valid(0)), Some(ReportedLoad::Absent), Some(ReportedLoad::Invalid), None]
            .into_iter().map(|report| {
                let start = Instant::now();
                let marks = Arc::new(RequestMarks::default());
                if let Some(report) = report { marks.ollama_reported_load(report); }
                let sample = Trace::new(Source::ChatSubmit, start).with_request_marks(None, marks)
                    .finish(Outcome::SpeechMuted, start);
                serde_json::json!({"component":"latency","event":"reply_latency","details":sample}).to_string()
            }).collect::<Vec<_>>().join("\n");
        let fields = ["ollama_reported_load_ns","ollama_reported_load_status"];
        assert_eq!(export(&lines, &fields, UNKNOWN).unwrap(), format!("{}\n0,valid\n,absent\n,invalid\n,unknown\n", fields.join(",")));
        assert!(select_columns("comparison,provider_load_status").unwrap().contains(&"ollama_reported_load_status"));
    }

    #[test]
    fn reconcile_v0233_benchmark_revisions_are_not_silently_merged() {
        let tag = "c0123456789abcdef-0000000000000001";
        let report = |revision, ms| serde_json::json!({"component":"latency","event":"reply_latency","details":{
            "comparison_cohort":tag,"benchmark_revision":revision,"reply_length_class":"short",
            "clock_scope":"no_interruption_observed","submit_to_model_terminal_ms":ms,"model_outcome":"accepted"
        }}).to_string();
        let log = [report("jp-quality-v1", 20), report("jp-quality-v2", 1000)].join("\n");
        let result = summarize_comparisons(&log).unwrap();
        assert!(result.contains(&format!("{tag},jp-quality-v1,short,1,0,0,1,20")));
        assert!(result.contains(&format!("{tag},jp-quality-v2,short,1,0,0,1,1000")));
    }

    #[test]
    fn outcome_summary_counts_success_failures_and_exclusions_independently_of_speech() {
        let mut log = String::new();
        for (kind, clock, ms, speech) in [
            (
                "accepted",
                "no_interruption_observed",
                Some(20),
                "speech_muted",
            ),
            (
                "accepted",
                "no_interruption_observed",
                Some(40),
                "speech_failed",
            ),
            ("accepted", "interrupted", Some(999), "output_observed"),
            (
                "accepted",
                "no_interruption_observed",
                None,
                "output_observed",
            ),
            (
                "timed_out",
                "no_interruption_observed",
                Some(200),
                "reply_cancelled",
            ),
            (
                "request_failed",
                "no_interruption_observed",
                Some(60),
                "reply_failed",
            ),
            ("request_failed", "unknown", Some(600), "reply_failed"),
            (
                "validation_failed",
                "discontinuous",
                Some(999),
                "reply_failed",
            ),
        ] {
            log.push_str(
                &serde_json::json!({"component":"latency","event":"reply_latency","details":{
                    "model_outcome":kind, "clock_scope":clock, "submit_to_model_terminal_ms":ms,
                    "outcome":speech, "text":"DO NOT COPY", "secret":"DO NOT COPY"
                }})
                .to_string(),
            );
            log.push('\n');
        }
        let summary = summarize(&log).unwrap();
        assert!(summary.contains("accepted,4,1,0,1,2,20,40"));
        assert!(summary.contains("request_failed,2,0,1,0,1,60,60"));
        assert!(summary.contains("timed_out,1,0,0,0,1,200,200"));
        assert!(summary.contains("validation_failed,1,1,0,0,0,,"));
        assert!(!summary.contains("DO NOT COPY") && !summary.contains("speech_failed"));
    }

    #[test]
    fn v0651_only_explicit_tail_aware_mode_counts_potentially_truncated_last_line() {
        let valid = include_str!("../docs/fixtures/latency-export-compat.jsonl");
        assert_eq!(summarize(valid), summarize_outcomes(valid, true, Schema::Legacy));
        let truncated = format!("{valid}{{\"component\":\"latency\"");
        assert!(summarize(&truncated).is_err());
        let recovered = summarize_outcomes(&truncated, true, Schema::Legacy).unwrap();
        assert!(recovered.contains("incomplete_tail,1,0,0,1,0,,\n"));
        assert_eq!(
            recovered.replace("incomplete_tail,1,0,0,1,0,,\n", ""),
            summarize(valid).unwrap()
        );
        assert!(summarize_outcomes(&format!("{truncated}\n"), true, Schema::Legacy).is_err());
        assert!(summarize_outcomes(&format!("{{\n{valid}"), true, Schema::Legacy).is_err());
        assert!(summarize_outcomes(&format!("{valid}{{bad"), true, Schema::Legacy).is_err());
    }

    #[test]
    fn v0652_v0653_per_outcome_p95_retains_denominators_and_excludes_suspend() {
        let row = |outcome: &str, clock: &str, ms: Option<u64>| {
            serde_json::json!({"component":"latency","event":"reply_latency","details":{
                "model_outcome":outcome,"clock_scope":clock,"submit_to_model_terminal_ms":ms
            }})
            .to_string()
        };
        let mut rows = vec![
            row("accepted", "no_interruption_observed", Some(20)),
            row("accepted", "no_interruption_observed", Some(40)),
            row("cancelled", "no_interruption_observed", Some(0)),
            row("accepted", "no_interruption_observed", None),
        ];
        let summary = summarize(&rows.join("\n")).unwrap();
        assert!(summary.contains("accepted,3,0,0,1,2,20,40\n"));
        assert!(summary.contains("cancelled,1,0,0,0,1,0,0\n"));
        rows.push(row("accepted", "interrupted", Some(5_000)));
        let suspended = summarize(&rows.join("\n")).unwrap();
        assert_eq!(suspended, summary.replace("accepted,3,0,", "accepted,4,1,"));
    }

    #[test]
    fn v0654_shared_export_fixture_has_stable_overlap_and_distinct_missing_values() {
        let csv = export(
            include_str!("../docs/fixtures/latency-export-compat.jsonl"),
            &["outcome", "tts_route", "start_to_terminal_ms", "submit_to_model_terminal_ms",
                "accepted_model_attempt", "accepted_model_attempt_to_candidate_ms"],
            UNKNOWN,
        ).unwrap();
        assert_eq!(csv, concat!(
            "outcome,tts_route,start_to_terminal_ms,submit_to_model_terminal_ms,accepted_model_attempt,accepted_model_attempt_to_candidate_ms\n",
            "speech_failed,unknown,0,15,2,10\n",
            "reply_failed,macos_say,40,,,\n",
            "speech_failed,unknown,unknown,,,\n",
        ));
    }

    fn latency_row(ms: Option<u128>, kind: &str) -> String {
        serde_json::json!({"component":"latency","event":"reply_latency","details":{
            "model_outcome":kind, "clock_scope":"no_interruption_observed",
            "submit_to_model_terminal_ms":ms
        }}).to_string()
    }

    #[test]
    fn v0655_time_precision_round_trips_microsecond_boundaries_and_missing() {
        use std::time::{Duration, Instant};
        let t = Instant::now();
        let rows: Vec<_> = [None, Some(0), Some(999), Some(1_000), Some(1_999), Some(2_000)]
            .into_iter()
            .map(|us| {
                let end = us.map(|us| t + Duration::from_micros(us));
                latency_row(super::super::reply_latency::elapsed_ms(Some(t), end), "accepted")
            })
            .collect();
        let csv = export(&rows.join("\n"), &["submit_to_model_terminal_ms"], UNKNOWN).unwrap();
        let decoded: Vec<_> = csv.lines().skip(1).map(|field| {
            if field.is_empty() { None } else { Some(field.parse::<u64>().unwrap()) }
        }).collect();
        assert_eq!(decoded, [None, Some(0), Some(0), Some(1), Some(1), Some(2)]);
    }

    #[test]
    fn v0656_anonymous_columns_export_only_bounded_labels_numbers_and_missing() {
        let columns = select_columns("timings,outcome,method,warmth,model").unwrap();
        for marker in ["/fixture/private", format!("{}@{}", "caption-probe", "privacy-fixture.invalid").as_str(), "日本語の本文", "=FORMULA()", ",\"\n"] {
            let details: serde_json::Map<String, Value> = columns.iter().map(|&field| {
                (field.to_owned(), serde_json::json!(marker))
            }).chain([("prompt".to_owned(), serde_json::json!(marker))]).collect();
            let row = serde_json::json!({"component":"latency","event":"reply_latency","details":details});
            let csv = export(&row.to_string(), &columns, "cold").unwrap();
            let cells: Vec<_> = csv.lines().nth(1).unwrap().split(',').collect();
            assert_eq!(cells.len(), columns.len());
            assert!(cells.iter().all(|cell| matches!(*cell, "" | "unknown" | "cold")));
            assert_eq!(csv.lines().count(), 2);
        }
    }

    #[test]
    fn v0657_strict_and_partial_export_are_distinct_at_file_boundary() {
        // Only synthetic files in a process-specific isolated temp directory.
        let dir = std::env::temp_dir().join(format!("vomora-v0657-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        struct Cleanup(std::path::PathBuf);
        impl Drop for Cleanup {
            fn drop(&mut self) { let _ = fs::remove_dir_all(&self.0); }
        }
        let _cleanup = Cleanup(dir.clone());
        let input = dir.join("synthetic.jsonl");
        let output = dir.join("synthetic.csv");
        let invoke = |mode: &str, schema: &str| run(&[
            input.clone().into_os_string(), output.clone().into_os_string(),
            "--summary".into(), mode.into(), "--schema".into(), schema.into(),
        ]);
        let two_valid = [latency_row(Some(5), "accepted"), latency_row(Some(10), "accepted")].join("\n");
        fs::write(&input, format!("{two_valid}\n{{")).unwrap();
        assert!(invoke("by-model-outcome", "v1").is_err());
        assert!(!output.exists());
        invoke("by-model-outcome-tail-aware", "v2").unwrap();
        let csv = fs::read_to_string(&output).unwrap();
        assert!(csv.contains("2,accepted,2,0,0,0,2,5,10,small_sample\n"));
        assert!(csv.contains("2,incomplete_tail,1,0,0,1,0,,,not_measured\n"));
        fs::remove_file(&output).unwrap();
        fs::write(&input, format!("{two_valid}\n{{oops")).unwrap();
        assert!(invoke("by-model-outcome-tail-aware", "v2").is_err());
        assert!(!output.exists());
    }

    #[test]
    fn v0658_v1_unmodified_and_v2_distinguishable_even_when_no_data() {
        let csv = "outcome,start_to_terminal_ms\noutput_observed,10\n";
        assert_eq!(label_schema(csv, Schema::Legacy), csv);
        assert_eq!(label_schema(csv, Schema::V2),
            "schema_version,outcome,start_to_terminal_ms\n2,output_observed,10\n");
        assert_eq!(label_schema("outcome\n", Schema::V2), "schema_version,outcome\n");
    }

    #[test]
    fn v0659_p95_warnings_use_measured_counts_not_total() {
        let rows: Vec<_> = (1..=100).map(|i| latency_row(Some(i), "accepted"))
            .chain([latency_row(Some(1), "cancelled"), latency_row(Some(2), "cancelled")])
            .chain((0..100).map(|_| latency_row(None, "cancelled")))
            .chain([latency_row(None, "request_failed")]).collect();
        let summary = summarize_outcomes(&rows.join("\n"), false, Schema::V2).unwrap();
        assert!(summary.contains("accepted,100,0,0,0,100,50,95,ok\n"));
        assert!(summary.contains("cancelled,102,0,0,100,2,1,2,small_sample\n"));
        assert!(summary.contains("request_failed,1,0,0,1,0,,,not_measured\n"));
    }

    #[test]
    fn timings_do_not_replace_missing_with_zero_or_copy_arbitrary_values() {
        let log = r#"{"component":"latency","event":"reply_latency","details":{"submit_to_llm_start_ms":0,"tts_start_to_output_observed_ms":250,"start_to_output_observed_ms":"=PATH()","start_to_terminal_ms":-2}}"#;
        let result = export(log, &select_columns("timings").unwrap(), UNKNOWN).unwrap();
        assert!(result.ends_with(&format!(
            "unknown,unknown,0,unknown,unknown,unknown,unknown,250,unknown,unknown{}\n",
            ",".repeat(NETWORK_SEGMENTS.len())
        )));
        assert!(export("{", &select_columns("method").unwrap(), UNKNOWN).is_err());
        assert!(select_columns("method,method").is_err());
        assert!(select_columns("method,prompt").is_err());
    }
}
