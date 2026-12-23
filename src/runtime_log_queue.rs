//! Bounded handoff to the local event-log writer.
use crate::AppEvent;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, mpsc};
use std::thread;

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum Category {
    #[default]
    All,
    Audio,
    Conversation,
    Avatar,
    System,
    Other,
}

impl Category {
    pub(super) const ALL: [Self; 6] = [
        Self::All,
        Self::Audio,
        Self::Conversation,
        Self::Avatar,
        Self::System,
        Self::Other,
    ];

    pub(super) fn label(self) -> &'static str {
        match self {
            Self::All => "すべて",
            Self::Audio => "音声",
            Self::Conversation => "会話",
            Self::Avatar => "アバター",
            Self::System => "アプリ・設定",
            Self::Other => "その他",
        }
    }

    pub(super) fn matches(self, component: &str) -> bool {
        self == Self::All
            || self
                == match component {
                    "audio" | "audio_output" | "stt" | "tts" => Self::Audio,
                    "llm" | "dialogue" | "roleplay" | "latency" => Self::Conversation,
                    "vrm" | "vrma" | "motion" | "camera" => Self::Avatar,
                    "app" | "application" | "settings" | "profile" | "background"
                    | "show_preset" => Self::System,
                    _ => Self::Other,
                }
    }
}

#[derive(Clone, Default)]
pub(super) struct DiskReceipt {
    pub(super) path: Option<PathBuf>,
    pub(super) disk_bytes: Option<u64>,
    pub(super) error: Option<String>,
    pub(super) failed: u64,
}

pub(super) struct Queue {
    send: mpsc::SyncSender<AppEvent>,
    receipt: Arc<Mutex<DiskReceipt>>,
}

impl Queue {
    pub(super) fn start(
        cap: usize,
        mut write: impl FnMut(AppEvent) -> (Result<PathBuf, String>, Option<u64>) + Send + 'static,
    ) -> std::io::Result<Self> {
        let (send, recv) = mpsc::sync_channel(cap);
        let receipt = Arc::new(Mutex::new(DiskReceipt::default()));
        let latest = Arc::clone(&receipt);
        thread::Builder::new()
            .name("vomora-runtime-log".into())
            .spawn(move || {
                for event in recv {
                    let (result, bytes) = write(event);
                    // Never hold the receipt lock while doing filesystem work.
                    let Ok(mut state) = latest.lock() else {
                        break;
                    };
                    state.disk_bytes = bytes;
                    match result {
                        Ok(path) => {
                            state.path = Some(path);
                            state.error = None;
                        }
                        Err(_) => {
                            state.error = Some(
                                "イベントログを書き込めません。保存先の状態を確認してください。"
                                    .into(),
                            );
                            state.failed = state.failed.saturating_add(1);
                        }
                    }
                }
            })?;
        Ok(Self { send, receipt })
    }

    pub(super) fn enqueue(&self, event: AppEvent) -> bool {
        self.send.try_send(event).is_ok()
    }

    pub(super) fn try_receipt(&self) -> Option<DiskReceipt> {
        self.receipt.try_lock().ok().map(|receipt| receipt.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        RUNTIME_RECENT_EVENTS, RuntimeLog, persist_runtime_events, remember_runtime_event,
    };
    use bevy::prelude::*;

    #[cfg(unix)]
    #[test]
    fn v0668_fixed_cpu_replay_reports_cost_without_claiming_render_fps() {
        use std::hint::black_box;
        use std::time::Instant;

        fn cpu_us() -> Option<i64> {
            // SAFETY: getrusage initializes the struct on successful return.
            let mut usage = std::mem::MaybeUninit::<libc::rusage>::uninit();
            if unsafe { libc::getrusage(libc::RUSAGE_SELF, usage.as_mut_ptr()) } != 0 {
                return None;
            }
            let usage = unsafe { usage.assume_init() };
            let micros = |time: libc::timeval| time.tv_sec as i64 * 1_000_000 + time.tv_usec as i64;
            Some(micros(usage.ru_utime) + micros(usage.ru_stime))
        }

        const TICKS: usize = 600; // Simulated 60 ticks/s for ten seconds.
        const REPLAYS: usize = 100;
        let mut summary = [Vec::new(), Vec::new()];
        for flag in [false, true, true, false, false, true] {
            let mut log = RuntimeLog::default();
            let before = cpu_us();
            let clock = Instant::now();
            let mut checksum = 0_u64;
            for frame in 0..TICKS * REPLAYS {
                let tick = black_box((frame % TICKS) as u64);
                checksum = checksum.wrapping_add(tick * tick);
                if flag && tick % 4 == 0 {
                    let mut event = AppEvent::new("info", "latency", "replay_fixture",
                        serde_json::json!({"tick": tick}), "synthetic");
                    event.timestamp_unix_ms = u128::from(tick) * 1000 / 60;
                    black_box(remember_runtime_event(&mut log, &event));
                    let _ = black_box(serde_json::to_vec(&event).unwrap());
                }
            }
            let wall = clock.elapsed().as_secs_f64();
            let cpu = before.zip(cpu_us()).map(|(a,b)| (b - a).max(0));
            let ticks_per_second = (TICKS * REPLAYS) as f64 / wall;
            println!("{}", serde_json::json!({"fixture":"v0668_replay","logging":flag,
                "ticks":TICKS * REPLAYS,"simulated_ticks_per_replay":TICKS,
                "cpu_us":cpu,"wall_us":wall*1_000_000.0,
                "synthetic_ticks_per_second":ticks_per_second,"render_fps":null,"checksum":checksum}));
            assert!(ticks_per_second.is_finite() && ticks_per_second > 0.0);
            summary[usize::from(flag)].push(checksum);
        }
        assert_eq!(summary[0],summary[1]);
    }

    #[test]
    fn v0627_filter_mixed_twenty_preserves_backing_fixture_and_view_order() {
        let mut log = RuntimeLog::default();
        let dir = std::env::temp_dir().join(format!(
            "vomora-category-fixture-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir(&dir).unwrap();
        let fixture = dir.join("events.jsonl");
        let mut rows = Vec::new();
        for i in 0..20 {
            let cat = ["tts", "llm", "vrm", "settings", "uncategorized"][i % 5];
            let event = AppEvent::new(
                "info",
                cat,
                "fixture",
                serde_json::json!({"record":i}),
                "fixed marker",
            );
            rows.extend(serde_json::to_vec(&event).unwrap());
            rows.push(b'\n');
            remember_runtime_event(&mut log, &event);
        }
        std::fs::write(&fixture, &rows).unwrap();
        let view = |category: Category| {
            log.recent
                .iter()
                .rev()
                .filter(|e| category.matches(e.component))
                .map(|e| e.details["record"].as_u64().unwrap())
                .collect::<Vec<_>>()
        };
        assert_eq!(view(Category::Audio), [15, 10, 5, 0]);
        assert_eq!(view(Category::Other), [19, 14, 9, 4]);
        assert_eq!(view(Category::All).len(), 20);
        assert_eq!(std::fs::read(&fixture).unwrap(), rows);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn v0628_one_hundred_equal_failures_keep_first_and_aggregate_not_distinct() {
        let mut log = RuntimeLog::default();
        let mut first = AppEvent::new(
            "error",
            "tts",
            "fixture_failure",
            serde_json::json!({"number":0}),
            "fixed failure",
        );
        first.timestamp_unix_ms = 1_000;
        assert!(remember_runtime_event(&mut log, &first));
        for i in 1..100 {
            let mut repeat = first.clone();
            repeat.timestamp_unix_ms += i;
            assert!(!remember_runtime_event(&mut log, &repeat));
        }
        assert_eq!(log.repeated_failures, 99);
        assert_eq!(log.recent.len(), 1);
        assert_eq!(log.recent.front().unwrap().timestamp_unix_ms, 1_000);
        let mut distinct = first.clone();
        distinct.details["number"] = 1.into();
        assert!(remember_runtime_event(&mut log, &distinct));
        for i in 0..RUNTIME_RECENT_EVENTS {
            let mut different = first.clone();
            different.details["number"] = (i + 2).into();
            assert!(remember_runtime_event(&mut log, &different));
        }
        assert_eq!(log.recent.len(), RUNTIME_RECENT_EVENTS);
        assert_eq!(log.recent_evicted, 2);
        assert_eq!(log.repeated_failures, 99);
    }

    #[test]
    fn v0629_blocked_sink_never_blocks_update_and_reports_queue_drops() {
        let (release, gate) = mpsc::channel::<()>();
        let (enter, started) = mpsc::channel();
        let mut first = true;
        let queue = Queue::start(2, move |_| {
            if first {
                first = false;
                enter.send(()).unwrap();
                let _ = gate.recv_timeout(std::time::Duration::from_secs(2));
            }
            (Ok(PathBuf::from("fixture.jsonl")), Some(14))
        })
        .unwrap();
        let mut app = App::new();
        app.add_message::<AppEvent>();
        app.insert_resource(RuntimeLog {
            writer: Some(queue),
            ..RuntimeLog::default()
        });
        app.add_systems(Update, persist_runtime_events);
        let event = || {
            AppEvent::new(
                "info",
                "fixture",
                "queue",
                serde_json::Value::Null,
                "fixture",
            )
        };
        app.world_mut().write_message(event());
        app.update();
        started
            .recv_timeout(std::time::Duration::from_secs(1))
            .unwrap();
        for _ in 0..9 {
            app.world_mut().write_message(event());
        }
        app.update();
        let state = app.world().resource::<RuntimeLog>();
        assert_eq!(state.dropped_by_writer, 7);
        assert_eq!(state.recent.len(), 10);
        assert_eq!(state.failed_disk_writes, 0);
        assert!(state.current_path.is_none()); // Worker still blocked; UI-side update returned.
        release.send(()).unwrap();
    }
}

/// A build namespace is a fixed filename-safe identifier. Installation is
/// already separated by the settings directory. No path or user label is
/// copied into the identifier, and untracked builds are explicitly untracked.
pub(super) struct LogNamespace(String);

impl LogNamespace {
    fn for_build(build_id: Option<&str>, feature_bits: u8) -> Self {
        match build_id.filter(|id| id.len() == 40 && id.bytes().all(|b| b.is_ascii_hexdigit())) {
            Some(id) => Self(format!(
                "build-{}-f{feature_bits:02x}",
                id.to_ascii_lowercase()
            )),
            None => Self(format!("untracked-f{feature_bits:02x}")),
        }
    }

    pub(super) fn label(&self) -> &str {
        &self.0
    }
}

pub(super) fn build_log_namespace() -> LogNamespace {
    let features = u8::from(cfg!(feature = "candle"))
        | (u8::from(cfg!(feature = "macos-camera")) << 1)
        | (u8::from(cfg!(feature = "syphon")) << 2);
    LogNamespace::for_build(option_env!("AIVTUBER_BUILD_ID"), features)
}

#[derive(Default)]
pub(super) struct LogPins(std::collections::BTreeSet<u64>);

impl LogPins {
    pub(super) fn contains(&self, id: u64) -> bool {
        self.0.contains(&id)
    }
    pub(super) fn count(&self) -> usize {
        self.0.len()
    }
    pub(super) fn clear(&mut self) {
        self.0.clear();
    }
    pub(super) fn set(&mut self, id: u64, pinned: bool) {
        if pinned && id > 0 && self.0.len() < 32 {
            self.0.insert(id);
        }
        if !pinned {
            self.0.remove(&id);
        }
    }

    /// Local session-scoped ordinal numbers only. No lookup of event values.
    pub(super) fn export_json(&self) -> String {
        serde_json::to_string(&self.0).expect("u64 ordinal serialization")
    }
}

#[cfg(test)]
mod identity_tests {
    use super::*;
    use crate::{
        RUNTIME_LOG_LIMITS, RuntimeLog, append_runtime_event_in_namespace, remember_runtime_event,
    };

    #[test]
    fn v0630_same_version_different_builds_use_separate_logs_and_leave_legacy() {
        let root = std::env::temp_dir().join(format!(
            "vomora-log-namespace-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir(&root).unwrap();
        let legacy = root.join("aivtuber-events-1970-01-01.jsonl");
        std::fs::write(&legacy, b"legacy newline\n").unwrap();
        let mut evt = AppEvent::new("info", "app", "fixture", serde_json::Value::Null, "fixture");
        evt.timestamp_unix_ms = 5;
        let a = LogNamespace::for_build(Some(&"a".repeat(40)), 7);
        let b = LogNamespace::for_build(Some(&"b".repeat(40)), 7);
        let p = append_runtime_event_in_namespace(
            &evt,
            &mut RuntimeLog::default(),
            &root,
            RUNTIME_LOG_LIMITS,
            &a,
        )
        .unwrap();
        let q = append_runtime_event_in_namespace(
            &evt,
            &mut RuntimeLog::default(),
            &root,
            RUNTIME_LOG_LIMITS,
            &b,
        )
        .unwrap();
        assert_ne!(p, q);
        for (path, ns) in [(&p, a), (&q, b)] {
            assert!(
                path.file_name()
                    .unwrap()
                    .to_str()
                    .unwrap()
                    .contains(ns.label())
            );
            let content = std::fs::read_to_string(path).unwrap();
            assert_eq!(content.lines().count(), 1);
        }
        assert_eq!(std::fs::read(legacy).unwrap(), b"legacy newline\n");
        assert!(
            LogNamespace::for_build(Some("/private/input"), 7)
                .label()
                .starts_with("untracked")
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn v0631_pin_export_is_only_chosen_numbers_independent_of_filter_or_payload() {
        let mut log = RuntimeLog::default();
        for i in 0..4 {
            let event = AppEvent::new(
                "info",
                ["tts", "app"][i % 2],
                "fixture",
                serde_json::json!({"private":"parameter-body-marker"}),
                "hypothetical private body",
            );
            remember_runtime_event(&mut log, &event);
        }
        let mut pins = LogPins::default();
        pins.set(log.recent_ordinals[3], true);
        pins.set(log.recent_ordinals[0], true);
        assert_eq!(pins.export_json(), "[1,4]");
        pins.set(1, false);
        assert_eq!(pins.export_json(), "[4]");
        assert!(!pins.export_json().contains("private"));
        assert_eq!(log.recent.len(), 4);
        for id in 1..100 {
            pins.set(id, true);
        }
        assert_eq!(pins.count(), 32);
    }
}
