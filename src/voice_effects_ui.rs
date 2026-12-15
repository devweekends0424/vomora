//! A picker for the explicit offline WAV audition path, not a live audio route.
use std::path::{Path, PathBuf};

use bevy::{
    prelude::Resource,
    tasks::{AsyncComputeTaskPool, Task, block_on, poll_once},
};
use bevy_egui::egui;

use crate::voice_effects_wav::{AuditionPreset, convert_preset};

enum Selection {
    Input,
    Output,
}

type DialogTask = Task<Option<rfd::FileHandle>>;
type ConvertTask = Task<Result<String, String>>;

#[derive(Resource, Default)]
pub(super) struct VoiceEffectsPanel {
    preset: AuditionPreset,
    input: Option<PathBuf>,
    output: Option<PathBuf>,
    picker: Option<(Selection, DialogTask)>,
    conversion: Option<ConvertTask>,
    status: String,
}

impl AuditionPreset {
    fn label(self, language: super::UiLanguage) -> &'static str {
        match self {
            Self::Natural => language.text("原音のまま", "Natural"),
            Self::Bright => language.text("明るめ・少し高め", "Bright (higher)"),
            Self::Deep => language.text("太め・少し低め", "Deep (lower)"),
        }
    }
}

fn file_label(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "WAV".to_owned())
}

impl VoiceEffectsPanel {
    pub(super) fn show(&mut self, ui: &mut egui::Ui, language: super::UiLanguage) {
        let tr = |ja, en| language.text(ja, en);
        self.poll();
        ui.collapsing(tr("ボイチェンを試す（WAVからWAV）", "Try voice effects (WAV to WAV)"), |ui| {
            ui.small(tr("録音済みWAVだけを変換します。マイク・再生・外部APIは使いません。", "Convert a prerecorded WAV. No microphone, playback, or external API is used."));
            ui.small(tr("30秒以下、16bit PCM、モノラルまたはステレオ。入力は変更せず、別ファイルに保存します。", "Up to 30 seconds, 16-bit PCM, mono or stereo. The source file is not changed."));
            let ready = self.picker.is_none() && self.conversion.is_none();
            ui.add_enabled_ui(ready, |ui| {
                egui::ComboBox::from_id_salt("offline_voice_effects_preset")
                    .selected_text(self.preset.label(language))
                    .show_ui(ui, |ui| {
                        for preset in [AuditionPreset::Natural, AuditionPreset::Bright, AuditionPreset::Deep] {
                            ui.selectable_value(&mut self.preset, preset, preset.label(language));
                        }
                    });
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
                if ui
                    .add_enabled(self.picker.is_none() && self.input.is_some() && self.output.is_some(), egui::Button::new(tr("変換して保存（再生しない）", "Convert and save (no playback)")))
                    .clicked()
                    && let (Some(input), Some(output)) = (self.input.clone(), self.output.clone())
                {
                    let preset = self.preset;
                    self.conversion = Some(AsyncComputeTaskPool::get().spawn(async move {
                        convert_preset(&input, &output, preset).map(|_| file_label(&output))
                    }));
                    self.status = "変換中…".to_owned();
                }
            });
            if !self.status.is_empty() {
                ui.label(&self.status);
            }
        });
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
                }
                Selection::Output => {
                    self.output = Some(selected.path().to_path_buf());
                }
            }
            self.status.clear();
        }
        if let Some(task) = self.conversion.as_mut()
            && let Some(result) = block_on(poll_once(task))
        {
            self.conversion = None;
            self.status = match result {
                Ok(name) => {
                    self.output = None;
                    format!("保存しました: {name}")
                }
                Err(error) => error,
            };
        }
    }
}
