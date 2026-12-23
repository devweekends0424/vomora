//! Offline fixture report. This schema is not emitted by the runtime logger.
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

const MAX_ROWS: usize = 4096;
const MAX_DURATION_MS: u32 = 86_400_000;

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
enum Output {
    Bluetooth,
    BuiltIn,
    Unknown,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
enum Load {
    Idle,
    Loaded,
    Unknown,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
enum Phase {
    Baseline,
    Candidate,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(deny_unknown_fields)]
struct Condition {
    model: u32,
    scenario: u32,
    output: Output,
    load: Load,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Metrics {
    model_ms: Option<u32>,
    output_ms: Option<u32>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Row {
    condition: Condition,
    trial: u32,
    phase: Phase,
    measurements: Metrics,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Input {
    schema_version: u16,
    model_threshold_ms: u32,
    output_threshold_ms: u32,
    rows: Vec<Row>,
}

#[derive(Serialize)]
struct Raw {
    row: usize,
    group: usize,
    phase: Phase,
    measurements: Metrics,
}

#[derive(Serialize)]
struct MetricStats {
    measured_pairs: usize,
    median_change_ms: Option<f64>,
    regression: Option<bool>,
}

#[derive(Serialize)]
struct OutputStats {
    phase: Phase,
    measured_count: usize,
    p95_ms: Option<u32>,
    max_ms: Option<u32>,
    max_row: Option<usize>,
}

#[derive(Serialize)]
struct Group {
    group: usize,
    output: Output,
    load: Load,
    complete_pairs: usize,
    unmatched_or_ambiguous_rows: usize,
    model: MetricStats,
    output_delay: MetricStats,
    output_by_phase: [OutputStats; 2],
}

#[derive(Serialize)]
struct Report {
    schema_version: u16,
    scope: &'static str,
    groups: Vec<Group>,
    raw: Vec<Raw>,
    #[serde(skip_serializing_if = "Option::is_none")]
    quality: Option<Quality>,
}

fn changes(mut values: Vec<i64>, threshold: u32) -> MetricStats {
    values.sort_unstable();
    let n = values.len();
    let median = (n != 0).then(|| (values[(n - 1) / 2] + values[n / 2]) as f64 / 2.0);
    MetricStats {
        measured_pairs: n,
        median_change_ms: median,
        regression: median.map(|value| value >= f64::from(threshold)),
    }
}

fn output_stats(rows: &[(usize, &Row)], phase: Phase) -> OutputStats {
    let mut observed = rows
        .iter()
        .filter_map(|&(i, r)| (r.phase == phase).then_some((r.measurements.output_ms?, i)))
        .collect::<Vec<_>>();
    observed.sort_unstable();
    let n = observed.len();
    let max = observed.last().copied();
    OutputStats {
        phase,
        measured_count: n,
        p95_ms: observed
            .get((n * 95).div_ceil(100).saturating_sub(1))
            .map(|&(ms, _)| ms),
        max_ms: max.map(|(ms, _)| ms),
        max_row: max.map(|(_, row)| row),
    }
}

#[derive(Default, Serialize)]
struct Quality {
    input_rows: usize,
    measured_rows: usize,
    missing_measurement_rows: usize,
    unknown_condition_rows: usize,
    identical_duplicate_rows: usize,
    conflicting_rows_excluded: usize,
}

pub(super) fn render(input: &str) -> Result<String, &'static str> {
    report(parse(input)?, None)
}

pub(super) fn render_merged(first: &str, second: &str) -> Result<String, &'static str> {
    let mut first = parse(first)?;
    let second = parse(second)?;
    if first.model_threshold_ms != second.model_threshold_ms
        || first.output_threshold_ms != second.output_threshold_ms
        || first.rows.len() + second.rows.len() > MAX_ROWS
    {
        return Err("統合する計測のしきい値が一致しないか、行数上限を超えています。");
    }
    first.rows.extend(second.rows);
    let mut quality = Quality {
        input_rows: first.rows.len(),
        ..Quality::default()
    };
    let mut by_key = BTreeMap::<_, Vec<usize>>::new();
    for (i, row) in first.rows.iter().enumerate() {
        by_key
            .entry((row.condition, row.trial, row.phase))
            .or_default()
            .push(i);
    }
    let mut keep = Vec::new();
    for positions in by_key.values() {
        let i = positions[0];
        let row = &first.rows[i];
        if positions.iter().any(|&j| &first.rows[j] != row) {
            quality.conflicting_rows_excluded += positions.len();
            continue;
        }
        keep.push(i);
        quality.identical_duplicate_rows += positions.len() - 1;
        if row.condition.load == Load::Unknown || row.condition.output == Output::Unknown {
            quality.unknown_condition_rows += 1;
        } else if row.measurements.model_ms.is_none() || row.measurements.output_ms.is_none() {
            quality.missing_measurement_rows += 1;
        } else {
            quality.measured_rows += 1;
        }
    }
    keep.sort_unstable();
    first.rows = keep.into_iter().map(|i| first.rows[i].clone()).collect();
    report(first, Some(quality))
}

fn parse(input: &str) -> Result<Input, &'static str> {
    let input: Input = serde_json::from_str(input).map_err(|_| "ペア測定JSONの形式が不正です。")?;
    if input.schema_version != 1
        || !(1..=MAX_DURATION_MS).contains(&input.model_threshold_ms)
        || !(1..=MAX_DURATION_MS).contains(&input.output_threshold_ms)
        || input.rows.len() > MAX_ROWS
        || input.rows.iter().any(|r| {
            [r.measurements.model_ms, r.measurements.output_ms]
                .into_iter()
                .flatten()
                .any(|ms| ms > MAX_DURATION_MS)
        })
    {
        return Err("ペア測定の版、件数、または時間が許容範囲外です。");
    }
    Ok(input)
}

fn report(input: Input, quality: Option<Quality>) -> Result<String, &'static str> {
    let mut conditions = BTreeMap::<Condition, Vec<(usize, &Row)>>::new();
    for (i, r) in input.rows.iter().enumerate() {
        conditions.entry(r.condition).or_default().push((i + 1, r));
    }
    let mut report = Report {
        schema_version: 1,
        scope: "offline_fixture_only",
        groups: Vec::new(),
        raw: Vec::new(),
        quality,
    };
    for (i, (condition, rows)) in conditions.into_iter().enumerate() {
        let group = i + 1;
        let mut trials = BTreeMap::<u32, Vec<&Row>>::new();
        for &(row, info) in &rows {
            report.raw.push(Raw {
                row,
                group,
                phase: info.phase,
                measurements: info.measurements,
            });
            trials.entry(info.trial).or_default().push(info);
        }
        let mut model = Vec::new();
        let mut output = Vec::new();
        let mut complete_pairs = 0;
        if condition.load != Load::Unknown && condition.output != Output::Unknown {
            for trial in trials.values() {
                let (a, b) = match trial.as_slice() {
                    [a, b] if a.phase != b.phase && a.phase == Phase::Baseline => (a, b),
                    [a, b] if a.phase != b.phase => (b, a),
                    _ => continue,
                };
                complete_pairs += 1;
                let delta = |before: Option<u32>, after: Option<u32>| {
                    Some(i64::from(after?) - i64::from(before?))
                };
                model.extend(delta(a.measurements.model_ms, b.measurements.model_ms));
                output.extend(delta(a.measurements.output_ms, b.measurements.output_ms));
            }
        }
        report.groups.push(Group {
            group,
            output: condition.output,
            load: condition.load,
            complete_pairs,
            unmatched_or_ambiguous_rows: rows.len() - 2 * complete_pairs,
            model: changes(model, input.model_threshold_ms),
            output_delay: changes(output, input.output_threshold_ms),
            output_by_phase: [Phase::Baseline, Phase::Candidate]
                .map(|phase| output_stats(&rows, phase)),
        });
    }
    report.raw.sort_unstable_by_key(|r| r.row);
    serde_json::to_string_pretty(&report)
        .map(|mut json| {
            json.push('\n');
            json
        })
        .map_err(|_| "ペア測定レポートを生成できません。")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    fn row(
        id: u32,
        phase: &str,
        model: u32,
        route: &str,
        load: &str,
        model_ms: u32,
        output_ms: u32,
    ) -> Value {
        json!({"condition":{"model":model,"scenario":1,"output":route,"load":load},
               "trial":id,"phase":phase,
               "measurements":{"model_ms":model_ms,"output_ms":output_ms}})
    }

    fn report(rows: Vec<Value>) -> Value {
        let input = json!({"schema_version":1,"model_threshold_ms":50,"output_threshold_ms":50,"rows":rows});
        serde_json::from_str(&render(&input.to_string()).unwrap()).unwrap()
    }

    fn built(id: u32, phase: &str, model_ms: u32, output_ms: u32) -> Value {
        row(id, phase, 1, "built_in", "idle", model_ms, output_ms)
    }

    fn shard(rows: Vec<Value>) -> String {
        json!({"schema_version":1,"model_threshold_ms":50,"output_threshold_ms":50,"rows":rows})
            .to_string()
    }

    #[test]
    fn v0665_two_overlapping_shards_count_five_distinct_records() {
        let a = shard(vec![
            built(1, "baseline", 30, 10),
            built(1, "candidate", 30, 12),
            built(2, "baseline", 30, 20),
        ]);
        let b = shard(vec![
            built(1, "candidate", 30, 12),
            built(2, "baseline", 30, 20),
            built(2, "candidate", 30, 22),
            built(3, "baseline", 30, 23),
        ]);
        let result: Value = serde_json::from_str(&render_merged(&a, &b).unwrap()).unwrap();
        assert_eq!(result["raw"].as_array().unwrap().len(), 5);
        assert_eq!(result["groups"][0]["complete_pairs"], 2);
        assert_eq!(result["quality"]["identical_duplicate_rows"], 2);
        assert_eq!(result["quality"]["input_rows"], 7);
    }

    #[test]
    fn v0666_ten_rows_accounted_for_even_with_conflicts_and_unknowns() {
        let mut missing = built(3, "baseline", 30, 12);
        missing["measurements"]["model_ms"] = Value::Null;
        let a = shard(vec![
            built(1, "baseline", 30, 10),
            built(1, "candidate", 30, 12),
            built(2, "baseline", 30, 20),
            missing,
            row(5, "baseline", 1, "unknown", "idle", 20, 19),
        ]);
        let b = shard(vec![
            built(1, "baseline", 30, 10),
            built(1, "candidate", 30, 12),
            built(2, "baseline", 99, 20),
            built(4, "candidate", 20, 30),
            built(5, "baseline", 30, 40),
        ]);
        let result: Value = serde_json::from_str(&render_merged(&a, &b).unwrap()).unwrap();
        let q = result["quality"].as_object().unwrap();
        assert_eq!(q["input_rows"], 10);
        assert_eq!(q["measured_rows"], 4);
        assert_eq!(q["missing_measurement_rows"], 1);
        assert_eq!(q["unknown_condition_rows"], 1);
        assert_eq!(q["identical_duplicate_rows"], 2);
        assert_eq!(q["conflicting_rows_excluded"], 2);
        assert_eq!(
            q.iter()
                .filter(|(k, _)| *k != "input_rows")
                .map(|(_, v)| v.as_u64().unwrap())
                .sum::<u64>(),
            10
        );
        assert!(
            render_merged(
                &a,
                &b.replace("\"model_threshold_ms\":50", "\"model_threshold_ms\":51")
            )
            .is_err()
        );
    }

    #[test]
    fn v0660_median_of_signed_deltas_not_delta_of_independent_medians() {
        let r = report(vec![
            built(1, "baseline", 200, 100),
            built(1, "candidate", 105, 110),
            built(2, "candidate", 205, 15),
            built(2, "baseline", 100, 10),
            built(3, "baseline", 300, 20),
            built(3, "candidate", 299, 19),
            built(4, "candidate", 3000, 9999),
            built(5, "baseline", 99, 12),
            built(5, "baseline", 11, 10),
            built(5, "candidate", 88, 9),
        ]);
        let g = &r["groups"][0];
        assert_eq!(g["complete_pairs"], 3);
        assert_eq!(g["unmatched_or_ambiguous_rows"], 4);
        assert_eq!(g["model"]["measured_pairs"], 3);
        assert_eq!(g["model"]["median_change_ms"], -1.0); // -95, +105, -1; independent median difference +5.
        assert_eq!(g["output_delay"]["median_change_ms"], 5.0);
    }

    #[test]
    fn v0661_routes_and_v0663_loads_never_pool_p95() {
        let r = report(vec![
            built(1, "candidate", 10, 25),
            row(1, "candidate", 1, "bluetooth", "idle", 10, 60),
            row(1, "candidate", 1, "built_in", "loaded", 10, 80),
            row(1, "candidate", 1, "built_in", "unknown", 10, 99),
            row(1, "candidate", 1, "unknown", "idle", 10, 111),
        ]);
        let values: Vec<_> = r["groups"]
            .as_array()
            .unwrap()
            .iter()
            .map(|g| {
                (
                    g["output"].as_str().unwrap(),
                    g["load"].as_str().unwrap(),
                    g["output_by_phase"][1]["p95_ms"].as_u64().unwrap(),
                )
            })
            .collect();
        assert_eq!(
            values,
            [
                ("bluetooth", "idle", 60),
                ("built_in", "idle", 25),
                ("built_in", "loaded", 80),
                ("built_in", "unknown", 99),
                ("unknown", "idle", 111)
            ]
        );
    }

    #[test]
    fn v0662_outlier_is_unchanged_and_points_to_raw_row() {
        let r = report(
            (0..20)
                .map(|i| built(i, "candidate", 30, if i == 7 { 4000 } else { 40 }))
                .collect(),
        );
        let stats = &r["groups"][0]["output_by_phase"][1];
        assert_eq!(stats["measured_count"], 20);
        assert_eq!(stats["p95_ms"], 40);
        assert_eq!(stats["max_ms"], 4000);
        assert_eq!(stats["max_row"], 8);
        assert_eq!(r["raw"][7]["row"], 8);
        assert_eq!(r["raw"][7]["measurements"]["output_ms"], 4000);
    }

    #[test]
    fn documented_pair_fixture_and_rejected_schema() {
        let fixture = include_str!("../docs/fixtures/latency-pairs-v1.json");
        let sample: Value = serde_json::from_str(&render(fixture).unwrap()).unwrap();
        assert_eq!(sample["scope"], "offline_fixture_only");
        assert_eq!(sample["groups"][0]["output_delay"]["regression"], true);
        assert!(!render(fixture).unwrap().contains("\"condition\""));
        assert!(render(&fixture.replace("built_in", "arbitrary")).is_err());
        assert!(
            render(&fixture.replace("\"schema_version\": 1", "\"schema_version\": 2")).is_err()
        );
    }

    #[test]
    fn v0664_only_output_regresses_and_incomparable_model_does_not_pair() {
        let r = report(vec![
            built(1, "baseline", 30, 15),
            built(1, "candidate", 30, 80),
            built(2, "baseline", 30, 15),
            row(2, "candidate", 2, "built_in", "idle", 1000, 500),
        ]);
        let g = &r["groups"][0];
        assert_eq!(g["complete_pairs"], 1);
        assert_eq!(g["model"]["regression"], false);
        assert_eq!(g["output_delay"]["regression"], true);
        assert_eq!(g["output_delay"]["median_change_ms"], 65.0);
        assert!(r["groups"][1]["output_delay"]["regression"].is_null());
    }
}
