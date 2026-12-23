//! A picker for the explicit offline WAV audition path, not a live audio route.
use std::path::{Path, PathBuf};

use bevy::{
    prelude::Resource,
    tasks::{AsyncComputeTaskPool, Task, block_on, poll_once},
};
use bevy_egui::egui;

use crate::voice_effects_wav::{AuditionPreset, ConversionReport, MIN_WAV_RATE, MAX_WAV_RATE, NO_OVERWRITE, alternate_wav, compare_presets, convert_preset};

enum Selection {
    Input,
    Output,
}

type DialogTask = Task<Option<rfd::FileHandle>>;
struct SaveFailure(String, Option<PathBuf>);
type ConvertTask = Task<Result<(String, ConversionReport), SaveFailure>>;
type CompareTask = Task<Result<Vec<(AuditionPreset, ConversionReport)>, String>>;

#[derive(Resource, Default)]
pub(super) struct VoiceEffectsPanel {
    preset: AuditionPreset,
    input: Option<PathBuf>,
    output: Option<PathBuf>,
    picker: Option<(Selection, DialogTask)>,
    conversion: Option<ConvertTask>,
    comparison: Option<CompareTask>,
    compared: Vec<(AuditionPreset, ConversionReport)>,
    alternate: Option<PathBuf>,
    status: String,
    metrics: Option<crate::voice_effects_wav::ConversionReport>,
}

impl AuditionPreset {
    fn label(self, language: super::UiLanguage) -> &'static str {
        match self {
            Self::Natural => language.text("原音のまま", "Natural"),
            Self::Bright => language.text("明るめ・音程 +3半音", "Bright · pitch +3 semitones"),
            Self::Deep => language.text("太め・音程 −3半音", "Deep · pitch −3 semitones"),
        }
    }
}

fn file_label(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "WAV".to_owned())
}

fn native_assessment_labels(language: super::UiLanguage) -> [&'static str; 3] {
    [
        language.text("実機の自然さ: 未評価", "Native naturalness: not rated"),
        language.text("マイクから音声出力までの遅延: 未計測", "Microphone-to-output latency: not measured"),
        language.text("このファイル比較では、その2項目を検収しません。", "This file comparison does not verify either item."),
    ]
}

impl VoiceEffectsPanel {
    pub(super) fn show(&mut self, ui: &mut egui::Ui, language: super::UiLanguage) {
        let tr = |ja, en| language.text(ja, en);
        self.poll();
        ui.collapsing(tr("ボイチェンを試す（WAVからWAV）", "Try voice effects (WAV to WAV)"), |ui| {
            ui.small(tr("録音済みWAVだけを変換します。マイク・再生・外部APIは使いません。", "Convert a prerecorded WAV. No microphone, playback, or external API is used."));
            ui.small(tr("30秒以下、16bit PCM、モノラルまたはステレオ。入力は変更せず、別ファイルに保存します。", "Up to 30 seconds, 16-bit PCM, mono or stereo. The source file is not changed."));
            ui.small(format!("{}: {MIN_WAV_RATE}–{MAX_WAV_RATE} Hz", tr("対応サンプルレート", "Supported sample rates")));
            for label in native_assessment_labels(language) { ui.small(label); }
            ui.small(tr("音程と話速は別です。この変換は音程・音色を変え、ファイルの長さを変えません。短い音声の先頭・末尾は原音を優先します。", "Pitch and speech rate are separate. This changes pitch and tone, not file length. The original is preserved at the start and end."));
            let ready = self.picker.is_none() && self.conversion.is_none() && self.comparison.is_none();
            ui.add_enabled_ui(ready, |ui| {
                let mut next_preset = self.preset;
                egui::ComboBox::from_id_salt("offline_voice_effects_preset")
                    .selected_text(self.preset.label(language))
                    .show_ui(ui, |ui| {
                        for preset in [AuditionPreset::Natural, AuditionPreset::Bright, AuditionPreset::Deep] {
                            ui.selectable_value(&mut next_preset, preset, preset.label(language));
                        }
                    });
                self.choose_preset(next_preset);
                if ui.button(tr("加工プリセットだけ初期値に戻す", "Reset effect preset only")).clicked() {
                    self.reset_preset();
                }
                ui.horizontal_wrapped(|ui| {
                    if ui.button(tr("入力WAVを選ぶ", "Choose input WAV")).clicked() {
                        let dialog = rfd::AsyncFileDialog::new()
                            .add_filter("WAV audio", &["wav"])
                            .set_title(tr("変換する録音済みWAVを選択", "Choose a prerecorded WAV"));
                        self.picker = Some((Selection::Input, AsyncComputeTaskPool::get().spawn(dialog.pick_file())));
                    }
                    if let Some(input) = &self.input {
                        ui.label(file_label(input));
                    }
                });
                if ui.add_enabled(self.input.is_some() && self.picker.is_none(), egui::Button::new(tr(
                    "3つを比較（保存・再生なし）", "Compare three presets without saving or playback",
                ))).clicked() && let Some(input) = self.input.clone() {
                    self.compared.clear();
                    self.comparison = Some(AsyncComputeTaskPool::get().spawn(async move { compare_presets(&input) }));
                    self.status = tr("比較中…", "Comparing…").to_owned();
                }
                ui.horizontal_wrapped(|ui| {
                    if ui
                        .add_enabled(self.picker.is_none() && self.input.is_some(), egui::Button::new(tr("別ファイルの保存先を選ぶ", "Choose output file")))
                        .clicked()
                    {
                        let mut dialog = rfd::AsyncFileDialog::new()
                            .add_filter("WAV audio", &["wav"])
                            .set_title(tr("変換後のWAVの保存先を選択", "Save converted WAV as"))
                            .set_file_name("voice-converted.wav");
                        if let Some(parent) = self.input.as_deref().and_then(Path::parent) {
                            dialog = dialog.set_directory(parent);
                        }
                        self.picker = Some((Selection::Output, AsyncComputeTaskPool::get().spawn(dialog.save_file())));
                    }
                    if let Some(output) = &self.output {
                        ui.label(file_label(output));
                    }
                });
                if let Some(path) = self.alternate.as_ref()
                    && ui.button(format!("{}: {}", tr("別名を選ぶ", "Use alternate name"), file_label(path))).clicked()
                {
                    self.output = self.alternate.take();
                    self.status = tr("別名を選びました。保存ボタンを押すまでは書き込みません。", "Alternate name selected. Nothing has been saved.").to_owned();
                }
                if ui
                    .add_enabled(self.picker.is_none() && self.input.is_some() && self.output.is_some(), egui::Button::new(tr("変換して保存（再生しない）", "Convert and save (no playback)")))
                    .clicked()
                    && let (Some(input), Some(output)) = (self.input.clone(), self.output.clone())
                {
                    let preset = self.preset;
                    self.conversion = Some(AsyncComputeTaskPool::get().spawn(async move {
                        convert_preset(&input, &output, preset).map(|report| (file_label(&output), report))
                            .map_err(|error| {
                                let suggestion = (error == NO_OVERWRITE).then(|| alternate_wav(&output)).flatten();
                                SaveFailure(error, suggestion)
                            })
                    }));
                    self.metrics = None;
                    self.alternate = None;
                    self.status = "変換中…".to_owned();
                }
            });
            if !self.status.is_empty() {
                ui.label(&self.status);
            }
            for (mode, report) in &self.compared {
                ui.label(format!("{}: {} {}", mode.label(language), report.frames, tr("フレーム", "frames")));
                show_timing(ui, report, language);
                ui.small(tr("無音区間のRMSは雑音の目安です。音程変換で生じるスペクトル成分とは別の指標です。",
                    "Silent-interval RMS measures residual noise, not spectral components created by pitch shifting."));
                for (channel, stats) in report.channel_stats.iter().enumerate() {
                    let quiet = stats.quiet_rms_ppm.map_or(tr("無音区間なし", "No silent interval").to_owned(), |ppm| format!("{ppm} ppm RMS"));
                    let onset = onset_label(stats, report.rate, language);
                    ui.small(format!("ch {}: {} {onset} · {} {} / {} {} / {} {} · {} {quiet}", channel + 1,
                        tr("冒頭差", "Onset change"), tr("原音の上限到達", "Input rails"), stats.input_rail,
                        tr("変換後", "Output rails"), stats.output_rail, tr("出力のみ", "Output-only"), stats.new_rail,
                        tr("入力ゼロ区間の出力", "Output in silent input")));
                }
            }
            if let Some(report) = self.metrics.as_ref() {
                show_timing(ui, report, language);
                for (channel, stats) in report.channel_stats.iter().enumerate() {
                    let onset = onset_label(stats, report.rate, language);
                    ui.small(format!("ch {}: {} {onset} · {} {} / {} {} / {} {}", channel + 1,
                        tr("冒頭差", "Onset change"), tr("原音の上限到達", "Input rail"), stats.input_rail,
                        tr("変換後", "Output"), stats.output_rail,
                        tr("出力のみのフレーム", "Output-only frames"), stats.new_rail));
                }
            }
        });
    }

    fn choose_preset(&mut self, next: AuditionPreset) {
        if self.preset != next {
            self.preset = next;
            self.metrics = None;
        }
    }

    fn reset_preset(&mut self) {
        self.choose_preset(AuditionPreset::default());
    }

    fn poll(&mut self) {
        if let Some((_, task)) = self.picker.as_mut()
            && let Some(choice) = block_on(poll_once(task))
            && let Some((selection, _)) = self.picker.take()
            && let Some(selected) = choice
        {
            match selection {
                Selection::Input => {
                    self.input = Some(selected.path().to_path_buf());
                    self.output = None;
                    self.compared.clear();
                }
                Selection::Output => {
                    self.output = Some(selected.path().to_path_buf());
                }
            }
            self.status.clear();
            self.metrics = None;
            self.alternate = None;
        }
        if let Some(task) = self.conversion.as_mut()
            && let Some(result) = block_on(poll_once(task))
        {
            self.conversion = None;
            self.status = match result {
                Ok((name, report)) => {
                    self.metrics = Some(report);
                    self.output = None;
                    format!("保存しました: {name}")
                }
                Err(SaveFailure(error, alternative)) => {
                    self.alternate = alternative;
                    error
                }
            };
        }
        if let Some(task) = self.comparison.as_mut() && let Some(result) = block_on(poll_once(task)) {
            self.comparison = None;
            self.status = match result {
                Ok(reports) => { self.compared = reports; "比較しました。保存・再生はしていません。".to_owned() }
                Err(error) => error,
            };
        }
    }
}

fn onset_label(stats: &crate::voice_effects_wav::ChannelReport, rate: usize, language: super::UiLanguage) -> String {
    match (stats.first_input, stats.first_output) {
        (Some(before), Some(after)) if rate > 0 => format!("{:+.2} ms", (after as f64 - before as f64) * 1000.0 / rate as f64),
        _ => language.text("未検出", "Not detected").to_owned(),
    }
}

fn show_timing(ui: &mut egui::Ui, report: &ConversionReport, language: super::UiLanguage) {
    let tr = |ja, en| language.text(ja, en);
    let millis = |duration: std::time::Duration| format!("{:.1} ms", duration.as_secs_f64() * 1000.0);
    let save = report.timing.write.map_or_else(|| tr("なし", "Not saved").to_owned(), millis);
    ui.small(format!("{} {} · {} {} · {} {save}", tr("読み込み", "Read"), millis(report.timing.read),
        tr("変換・解析", "DSP and analysis"), millis(report.timing.dsp), tr("書き込み", "Write")));
    let blocks = &report.block_budget;
    if blocks.blocks > 0 {
        ui.small(format!("{}: {}/{} · {} {}",
            tr("約10 msの処理予算超過（実機遅延とは別）", "Approx. 10 ms block overruns (not device latency)"),
            blocks.over_budget, blocks.blocks, tr("最長", "Worst"), millis(blocks.worst)));
    }
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reconcile_v0165_native_assessments_are_independent_unmeasured_fields() {
        let texts = native_assessment_labels(super::super::UiLanguage::Japanese);
        assert!(texts[0].contains("自然さ") && texts[0].contains("未評価"));
        assert!(texts[1].contains("遅延") && texts[1].contains("未計測"));
        assert!(texts[2].contains("検収しません"));
        let panel = VoiceEffectsPanel::default();
        assert!(panel.input.is_none() && panel.output.is_none() && panel.conversion.is_none());
    }

    #[test]
    fn reconcile_v0166_voice_effects_ui_reset_changes_only_processing_preset() {
        let settings = crate::AppSettings::default();
        let saved = serde_json::to_value(&settings).unwrap();
        let mut state = VoiceEffectsPanel {
            input: Some(PathBuf::from("fixture.wav")), output: Some(PathBuf::from("alternate.wav")),
            preset: AuditionPreset::Deep, ..VoiceEffectsPanel::default()
        };
        state.reset_preset();
        assert_eq!(state.preset, AuditionPreset::Natural);
        assert_eq!(state.input.as_deref(), Some(Path::new("fixture.wav")));
        assert_eq!(state.output.as_deref(), Some(Path::new("alternate.wav")));
        assert_eq!(serde_json::to_value(&settings).unwrap(), saved);
        assert!(state.picker.is_none() && state.conversion.is_none());
    }

    #[test]
    fn reconcile_v0162_voice_effects_ui_preset_selection_does_not_launch_dialog_comparison_or_conversion() {
        let mut state = VoiceEffectsPanel::default();
        for next in [AuditionPreset::Bright, AuditionPreset::Deep, AuditionPreset::Natural] {
            state.choose_preset(next);
            assert_eq!(state.preset, next);
            assert!(state.picker.is_none() && state.comparison.is_none() && state.conversion.is_none());
            assert!(state.input.is_none() && state.output.is_none());
        }
    }
}
