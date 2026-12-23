use super::{
    AppEvent, AppSettings, ChatState, TtsBackend, TtsRoute, UiLanguage, can_start_voice_diagnostic,
    cast_stage, config_path, egui, request_speech_cancel, speak, studio_controls, voicevox::SpeakerStyle,
    write_settings_atomically,
};
use super::pronunciation::{MAX_EDIT_CHARS, Pronunciation};
use bevy::prelude::{Entity, MessageWriter};
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    sync::Mutex,
    time::Instant,
};

pub(super) const MAX_TURNS: usize = 16;
const MAX_LINE_CHARS: usize = 160;
const MAX_SCRIPT_BYTES: usize = 8192;
// Spoken numbers identify each role without watching the screen.
const THREE_VOICE_SAMPLE: &str = "1: 一番です。朝の空。\n2: 二番です。青い海。\n3: 三番です。赤い花。";
const SAMPLE: &str = "A: 今日はどんな話をしましょうか？\nB: 近くの本屋で見つけた絵本の話はどうですか？\nA: いいですね。どんな絵が描いてあったんですか？\nB: 暗い川の向こうで、小さなランタンが光っていました。";

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Engine {
    Mac,
    Voicevox,
    Irodori,
}

impl Engine {
    const ALL: [Self; 3] = [Self::Mac, Self::Voicevox, Self::Irodori];

    fn supports_pitch_offset(self) -> bool {
        matches!(self, Self::Mac | Self::Voicevox)
    }

    fn label(self) -> &'static str {
        match self {
            Self::Mac => "macOS say",
            Self::Voicevox => "VOICEVOX",
            Self::Irodori => "Irodori",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Voice {
    engine: Engine,
    pitch: i8,
    #[serde(default = "super::voice_gain::neutral_percent", skip_serializing_if = "super::voice_gain::is_neutral")]
    gain_percent: u8,
}

impl Voice {
    pub(super) fn cast_engine_label(&self) -> &'static str { self.engine.label() }

    pub(super) fn normalize_saved(&mut self) {
        self.pitch = self.pitch.clamp(-6, 6);
        self.gain_percent = super::voice_gain::clamp_percent(self.gain_percent);
    }
}

const fn voice(engine: Engine, pitch: i8) -> Voice {
    Voice { engine, pitch, gain_percent: super::voice_gain::MAX_PERCENT }
}

pub(super) const DEFAULT_VOICES: [Voice; 2] = [voice(Engine::Mac, -3), voice(Engine::Mac, 3)];
const VOICEVOX_VOICES: [Voice; 2] = [voice(Engine::Voicevox, -3), voice(Engine::Voicevox, 3)];
const MIXED_VOICES: [Voice; 2] = [voice(Engine::Voicevox, 0), voice(Engine::Irodori, 0)];

#[derive(Default)]
pub(super) struct Panel {
    script: String,
    check_only: bool,
    row_draft: Option<RowDraft>,
    run: Option<Run>,
}

struct RowDraft {
    original: String,
    rows: Vec<(usize, Turn)>,
}

impl RowDraft {
    fn capture(script: &str) -> Result<Self, ScriptError> {
        Ok(Self { original: script.to_owned(), rows: parse_with_lines(script)?.into_iter().collect() })
    }

    fn apply(&self, current: &str) -> Option<String> {
        if current != self.original { return None; }
        let mut result = String::with_capacity(current.len());
        let mut edits = self.rows.iter().peekable();
        for (index, raw) in current.split_inclusive('\n').enumerate() {
            let Some((_, turn)) = edits.next_if(|(line, _)| *line == index + 1) else {
                result.push_str(raw);
                continue;
            };
            let (_, payload) = raw.split_once([':', '：'])?;
            let old = payload.trim();
            if turn.text == old {
                result.push_str(raw);
                continue;
            }
            if turn.text.trim().is_empty() || turn.text.chars().any(char::is_control) {
                return None;
            }
            let start = raw.len() - payload.trim_start().len();
            result.push_str(&raw[..start]);
            result.push_str(&turn.text);
            result.push_str(&raw[start + old.len()..]);
        }
        let validated = parse(&result).ok()?;
        validated.iter().map(|turn| turn.slot).eq(self.rows.iter().map(|(_, turn)| turn.slot))
            .then_some(result)
    }
}

struct Run {
    queue: VecDeque<Turn>,
    voices: VoiceCues,
    completed: usize,
    total: usize,
    active_actor: Option<Entity>,
    queued_at: Instant,
    handoff: super::speech_stage_timing::Handoff,
}

pub(super) struct Turn {
    pub(super) slot: usize,
    pub(super) text: String,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct ActorVoice {
    config: Voice,
    mac_name: String,
    voicevox_style: Option<u32>,
    irodori_voice: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pronunciation: String,
}

/// Read-only evidence from the last explicitly fetched list for the current endpoint.
#[derive(Clone, Copy)]
pub(super) struct CastVoicevoxStyles<'a> {
    pub current_endpoint: u64,
    pub listed_endpoint: Option<u64>,
    pub shared_style: u32,
    pub styles: &'a [SpeakerStyle],
}

impl<'a> CastVoicevoxStyles<'a> {
    fn matched_list(self) -> Option<&'a [SpeakerStyle]> {
        (self.listed_endpoint == Some(self.current_endpoint)).then_some(self.styles)
    }

    fn effective_style(self, own_style: Option<u32>) -> u32 {
        own_style.unwrap_or(self.shared_style)
    }
}

impl ActorVoice {
    pub(super) fn cast_engine_label(&self) -> &'static str { self.config.cast_engine_label() }

    pub(super) fn new(slot: usize) -> Self {
        let pitches = [-6, -3, 3, 6, 0, -2, 2];
        Self {
            config: voice(
                if cfg!(target_os = "macos") {
                    Engine::Mac
                } else {
                    Engine::Voicevox
                },
                pitches[(slot - 2) % pitches.len()],
            ),
            mac_name: String::new(),
            voicevox_style: None,
            irodori_voice: String::new(),
            pronunciation: String::new(),
        }
    }

    pub(super) fn normalize_saved(&mut self) {
        self.config.normalize_saved();
        self.mac_name = self.mac_name.chars().take(64).collect();
        self.irodori_voice = self.irodori_voice.chars().take(128).collect();
        // Retain a bounded editable prefix of oversized input; the extra
        // character keeps the full set invalid until the operator edits it.
        if let Some((limit, _)) = self.pronunciation.char_indices().nth(MAX_EDIT_CHARS + 1) {
            self.pronunciation.truncate(limit);
        }
    }

    pub(super) fn show(
        &mut self,
        ui: &mut egui::Ui,
        language: UiLanguage,
        voicevox: CastVoicevoxStyles<'_>,
    ) {
        let tr = |ja, en| language.text(ja, en);
        egui::ComboBox::from_id_salt("cast-tts-engine")
            .selected_text(self.config.engine.label())
            .show_ui(ui, |ui| {
                for engine in Engine::ALL {
                    ui.selectable_value(&mut self.config.engine, engine, engine.label());
                }
            });
        show_pitch_offset(ui, &mut self.config, language);
        show_gain(ui, &mut self.config, language);
        match self.config.engine {
            Engine::Mac => {
                ui.add(
                    egui::TextEdit::singleline(&mut self.mac_name)
                        .desired_width(145.0)
                        .char_limit(64)
                        .hint_text(tr("音声名（空欄は共通）", "Voice (blank: shared)")),
                );
                #[cfg(target_os = "macos")]
                if let Some(catalogue) = loaded_mac_voice_catalogue()
                    && missing_mac_voice(&self.mac_name, &catalogue)
                {
                    ui.colored_label(egui::Color32::YELLOW, tr(
                        "前回の一覧に指定した声がありません。自動で代替しません。",
                        "This voice was not in the last inventory. No substitute is selected automatically.",
                    ));
                    egui::ComboBox::from_id_salt("cast-missing-mac-voice")
                        .selected_text(tr("導入済みの別の声を選ぶ", "Choose an installed replacement"))
                        .show_ui(ui, |ui| {
                            for name in available_japanese_alternatives(&catalogue) {
                                ui.selectable_value(&mut self.mac_name, name.clone(), name);
                            }
                            ui.selectable_value(
                                &mut self.mac_name,
                                String::new(),
                                tr("共通の声を使う", "Use the shared voice"),
                            );
                        });
                }
            }
            Engine::Voicevox => {
                let mut custom = self.voicevox_style.is_some();
                if ui
                    .checkbox(&mut custom, tr("専用スタイルID", "Own style ID"))
                    .changed()
                {
                    // Switching to an override starts on the voice already in use.
                    self.voicevox_style = custom.then_some(voicevox.shared_style);
                }
                if let Some(style) = &mut self.voicevox_style {
                    ui.add(egui::DragValue::new(style).prefix("ID: "));
                }
                let effective_style = voicevox.effective_style(self.voicevox_style);
                if let Some(styles) = voicevox.matched_list() {
                    if styles.iter().any(|style| style.id == effective_style) {
                        ui.small(tr(
                            "この役のスタイルは現在の接続先の前回一覧にあります。発声は未確認です。",
                            "This role's style was in the last list for this endpoint. Playback is unverified.",
                        ));
                    } else {
                        ui.colored_label(egui::Color32::YELLOW, format!(
                            "{} (ID: {effective_style})",
                            tr(
                                "この役のスタイルは前回一覧にありません。自動で代替しません。",
                                "This role's style was absent from the last list. No automatic replacement.",
                            ),
                        ));
                        egui::ComboBox::from_id_salt("cast-missing-voicevox-style")
                            .selected_text(tr("この役だけ別のスタイルを選ぶ", "Choose another style for this role"))
                            .show_ui(ui, |ui| {
                                let mut seen = HashSet::new();
                                for style in styles.iter().filter(|style| seen.insert(style.id)).take(64) {
                                    // Bound third-party labels, but always show the exact selectable ID.
                                    let speaker = style.speaker_name.chars().filter(|c| !c.is_control()).take(40).collect::<String>();
                                    let name = style.style_name.chars().filter(|c| !c.is_control()).take(40).collect::<String>();
                                    ui.selectable_value(
                                        &mut self.voicevox_style,
                                        Some(style.id),
                                        format!("{speaker} · {name} (ID: {})", style.id),
                                    );
                                }
                            });
                        if styles.len() > 64 {
                            ui.small(tr(
                                "候補は最大64件。音声設定の一覧で確認したIDは直接入力できます。",
                                "Up to 64 choices shown. IDs from the Audio list can also be entered directly.",
                            ));
                        }
                    }
                } else {
                    ui.small(tr(
                        "この役のスタイルは未確認です。音声設定の「話者スタイル一覧を取得」で確認できます。",
                        "This role's style is unverified. Use ‘List speaker styles’ in Audio to check.",
                    ));
                }
            }
            Engine::Irodori => {
                ui.add(
                    egui::TextEdit::singleline(&mut self.irodori_voice)
                        .desired_width(145.0)
                        .char_limit(128)
                        .hint_text(tr("音声ID（空欄は共通）", "Voice ID (blank: shared)")),
                );
                ui.small(tr(
                    "この役の音声IDは未確認です。利用できるIDをIrodori側で確認してください。",
                    "This role's voice ID is unverified. Check available IDs in Irodori.",
                ));
            }
        }
        show_readings(ui, &mut self.pronunciation, language, true);
    }

    fn route(&self, base: &AppSettings) -> Result<AppSettings, &'static str> {
        let mut settings = routed_settings(base, self.config)?;
        match self.config.engine {
            Engine::Mac if !self.mac_name.trim().is_empty() => {
                settings.voice = self.mac_name.trim().to_owned();
            }
            Engine::Voicevox => {
                if let Some(id) = self.voicevox_style {
                    settings.voicevox_speaker = id;
                }
            }
            Engine::Irodori if !self.irodori_voice.trim().is_empty() => {
                settings.irodori_tts_voice = self.irodori_voice.trim().to_owned();
            }
            _ => {}
        }
        Ok(settings)
    }
}

#[cfg(target_os = "macos")]
fn loaded_mac_voice_catalogue() -> Option<Vec<(String, String)>> {
    // A display hint only; the worker rechecks freshly before every attempt.
    super::MACOS_VOICE_CATALOGUE_SNAPSHOT.try_lock().ok()?.clone()
}

#[cfg(any(target_os = "macos", test))]
fn missing_mac_voice(requested: &str, catalogue: &[(String, String)]) -> bool {
    let requested = requested.trim();
    !requested.is_empty() && !catalogue.iter().any(|(_, name)| name == requested)
}

#[cfg(any(target_os = "macos", test))]
fn available_japanese_alternatives(catalogue: &[(String, String)]) -> Vec<&String> {
    let mut names = Vec::new();
    for (locale, name) in catalogue {
        if locale == "ja_JP" && !names.contains(&name) {
            names.push(name);
        }
        if names.len() >= 12 {
            break;
        }
    }
    names
}

fn show_pitch_offset(ui: &mut egui::Ui, voice: &mut Voice, language: UiLanguage) {
    let mut unavailable = 0;
    let available = voice.engine.supports_pitch_offset();
    let value = if available { &mut voice.pitch } else { &mut unavailable };
    let response = ui.add_enabled(
        available,
        egui::Slider::new(value, -6..=6)
            .text(language.text("ピッチ差", "Pitch offset"))
            .show_value(available),
    );
    if !available {
        response.on_disabled_hover_text(language.text(
            "この方式ではピッチ差を適用しません。他方式の設定値は保持します。",
            "This engine does not use the pitch offset. The saved value for other engines is kept.",
        ));
        ui.small(language.text("この方式では変更不可", "Not adjustable for this engine"));
    }
}

fn show_gain(ui: &mut egui::Ui, voice: &mut Voice, language: UiLanguage) {
    ui.add(
        egui::Slider::new(
            &mut voice.gain_percent,
            super::voice_gain::MIN_PERCENT..=super::voice_gain::MAX_PERCENT,
        )
        .text(language.text("役の音量", "Role volume"))
        .suffix("%"),
    ).on_hover_text(language.text(
        "大きい声の役を下げて揃えます。ピッチ・速度・機器の音量は変えません。",
        "Lower a louder actor to balance the cast. Does not change pitch, speed, or device volume.",
    ));
}

pub(super) fn readings_empty(readings: &[String; 2]) -> bool {
    readings.iter().all(String::is_empty)
}

fn reading_error(line: usize, language: UiLanguage) -> String {
    if line == 0 {
        return language.text("読み方の設定が長すぎます。", "The pronunciation list is too long.").to_owned();
    }
    format!(
        "{line}: {}",
        language.text(
            "読めない設定です。表記=かな を1行ずつ（最大12件、重複なし）。",
            "Invalid rule. Use term=kana, one per line, up to 12 without duplicates.",
        ),
    )
}

fn show_readings(ui: &mut egui::Ui, source: &mut String, language: UiLanguage, preset: bool) {
    let tr = |ja, en| language.text(ja, en);
    egui::CollapsingHeader::new(tr("読み方（任意）", "Pronunciation (optional)"))
        .show(ui, |ui| {
            ui.add(egui::TextEdit::multiline(source)
                .desired_rows(3)
                .char_limit(MAX_EDIT_CHARS)
                .hint_text("VRM=ブイアールエム"));
            ui.small(if preset {
                tr("表記=かな、最大12件。読み上げだけに使用し、共演セットで保存します。",
                   "Use term=kana, up to 12 rules. Speech only; saved with the cast preset.")
            } else {
                tr("表記=かな、最大12件。字幕・台本は変えません。",
                   "Use term=kana, up to 12 rules. Keeps captions and scripts unchanged.")
            });
            if let Err(line) = Pronunciation::parse(source) {
                ui.colored_label(egui::Color32::YELLOW, reading_error(line, language));
            }
        });
}

pub(super) struct Cue {
    settings: AppSettings,
    actor: Option<Entity>,
    caption_label: String,
    pronunciation: Pronunciation,
}
#[derive(Default)]
pub(super) struct VoiceCues {
    audible: HashMap<usize, Cue>,
    muted: HashSet<usize>,
    language: UiLanguage,
}

fn omit_muted(queue: &mut VecDeque<Turn>, muted: &HashSet<usize>) {
    queue.retain(|turn| !muted.contains(&turn.slot));
}


pub(super) fn speaker_label(slot: usize) -> String {
    match slot {
        0 => "1".into(),
        1 => "B".into(),
        _ => slot.to_string(),
    }
}

pub(super) fn speaker_slot(speaker: &str) -> Option<usize> {
    let speaker = speaker.trim();
    if speaker.eq_ignore_ascii_case("a") {
        return Some(0);
    }
    if speaker.eq_ignore_ascii_case("b") {
        return Some(1);
    }
    if !speaker.is_empty() && speaker.bytes().all(|b| b.is_ascii_digit()) {
        return match speaker.parse::<usize>().ok()? {
            0 => None,
            1 => Some(0),
            n => Some(n),
        };
    }
    let id = speaker.strip_prefix(['c', 'C'])?;
    if id.is_empty() || !id.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let id = id.parse::<usize>().ok()?;
    if id == 0 { None } else { id.checked_add(1) }
}

#[derive(Debug)]
struct ScriptError {
    line: usize,
    ja: &'static str,
    en: &'static str,
}

impl ScriptError {
    fn localized(&self, language: UiLanguage) -> String {
        let message = language.text(self.ja, self.en);
        match (self.line, language) {
            (0, _) => message.to_owned(),
            (line, UiLanguage::Japanese) => format!("{line}行目: {message}"),
            (line, UiLanguage::English) => format!("Line {line}: {message}"),
        }
    }
}

fn parse(script: &str) -> Result<VecDeque<Turn>, ScriptError> {
    parse_with_lines(script).map(|lines| lines.into_iter().map(|(_, turn)| turn).collect())
}

fn open_outer_japanese_quote(text: &str) -> bool {
    if !text.starts_with(['「', '『']) {
        return false;
    }
    let mut closes = Vec::new();
    for ch in text.chars() {
        match ch {
            '「' => closes.push('」'),
            '『' => closes.push('』'),
            _ if closes.last() == Some(&ch) => {
                closes.pop();
                if closes.is_empty() {
                    return false;
                }
            }
            _ => {}
        }
    }
    !closes.is_empty()
}

fn parse_with_lines(script: &str) -> Result<VecDeque<(usize, Turn)>, ScriptError> {
    let error = |line, ja, en| ScriptError { line, ja, en };
    if script.len() > MAX_SCRIPT_BYTES {
        return Err(error(0, "台本が長すぎます。", "The script is too long."));
    }
    let mut turns = VecDeque::new();
    for (index, line) in script.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let n = index + 1;
        let (speaker, text) = line.split_once([':', '：']).ok_or_else(|| {
            error(
                n,
                "行頭に 1: / 2: / 3: などを書いてください。",
                "Start the line with a speaker such as 1:, 2:, or 3:.",
            )
        })?;
        let slot = speaker_slot(speaker).ok_or_else(|| {
            error(
                n,
                "話者に出演者の番号を指定してください。",
                "Use a cast number.",
            )
        })?;
        let text = text.trim();
        if text.is_empty() || text.chars().count() > MAX_LINE_CHARS {
            return Err(error(
                n,
                "各発話は1〜160字にしてください。",
                "Use 1 to 160 characters per line.",
            ));
        }
        if open_outer_japanese_quote(text) {
            return Err(error(n, "台詞の引用は同じ行で閉じてください。",
                "Close a quoted line on the same physical line."));
        }
        if turns.len() == MAX_TURNS {
            return Err(error(
                n,
                "一度に16発話までです。",
                "A script can contain at most 16 turns.",
            ));
        }
        turns.push_back((n, Turn {
            slot,
            text: text.to_owned(),
        }));
    }
    if turns.is_empty() {
        return Err(error(0, "台本を入力してください。", "Enter a script."));
    }
    Ok(turns)
}

pub(super) fn loopback_host(host: &str) -> bool {
    host == "localhost"
        || host
            .trim_matches(['[', ']'])
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback())
}

pub(super) fn local_url(input: &str) -> Result<String, &'static str> {
    let mut url = reqwest::Url::parse(input.trim()).map_err(|_| "ローカルTTSのURLが不正です。")?;
    if !matches!(url.scheme(), "http" | "https")
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err("台本再生は認証情報を含まないローカルURLだけに対応します。");
    }
    if !url.host_str().is_some_and(loopback_host) {
        return Err("台本再生はこのMac内のTTSだけに送信します。");
    }
    if url.host_str() == Some("localhost") {
        url.set_host(Some("127.0.0.1"))
            .map_err(|_| "localhostの設定を確認してください。")?;
    }
    Ok(url.to_string())
}

fn routed_settings(base: &AppSettings, voice: Voice) -> Result<AppSettings, &'static str> {
    let mut settings = base.clone();
    let pitch = voice.pitch.clamp(-6, 6);
    settings.dialogue_gain = super::voice_gain::VoiceGain::from_percent(voice.gain_percent);
    settings.tts_backend = match voice.engine {
        Engine::Mac => {
            // say's pitch-base steps are relative to this voice's configured baseline.
            settings.macos_voice_pitch =
                (base.macos_voice_pitch as i32 + i32::from(pitch)).clamp(30, 70) as u32;
            TtsBackend::MacOs
        }
        Engine::Voicevox => {
            settings.voicevox_url = local_url(&base.voicevox_url)?;
            settings.voicevox_pitch_scale =
                (base.voicevox_pitch_scale + f32::from(pitch) / 24.0).clamp(-0.15, 0.15);
            TtsBackend::Voicevox
        }
        Engine::Irodori => {
            settings.irodori_tts_url = local_url(&base.irodori_tts_url)?;
            TtsBackend::Irodori
        }
    };
    Ok(settings)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum RoleplaySchemaError {
    Bounds,
    Wrapper,
    JsonSyntax,
    JsonShape,
    Speaker,
    Line,
    StageDirection,
    TooFew,
    TooMany,
    Order,
}

impl RoleplaySchemaError {
    pub(super) fn label(self, language: UiLanguage) -> &'static str {
        let (ja, en) = match self {
            Self::Bounds => ("応答がロールプレイの上限を超えました。", "The roleplay response exceeds a limit."),
            Self::Wrapper => ("応答のコード囲みが閉じていません。", "The response fence is incomplete."),
            Self::JsonSyntax => ("ロールプレイのJSONの構文が不正です。", "The roleplay JSON syntax is invalid."),
            Self::JsonShape => ("ロールプレイJSONの項目または型が不正です。", "The roleplay JSON fields or types are invalid."),
            Self::Speaker => ("ロールプレイに未指定の話者IDがあります。", "The roleplay has an unspecified speaker ID."),
            Self::Line => ("台詞は改行なしの1〜160字で指定してください。", "Use 1 to 160 characters per utterance, with no embedded line breaks."),
            Self::StageDirection => ("ト書き・語りだけの行は台詞として採用しません。", "Stage directions or narration alone are not speaking lines."),
            Self::TooFew => ("生成された台詞が指定より少ないです。", "The response has too few turns."),
            Self::TooMany => ("生成された台詞が指定より多いです。", "The response has too many turns."),
            Self::Order => ("生成された話者の順序が指定と異なります。", "The generated speakers are out of order."),
        };
        language.text(ja, en)
    }
}

pub(super) fn stage_direction_only(text: &str) -> bool {
    let text = text.trim();
    if text.starts_with(['「', '『', '“', '"', '`']) {
        return false; // A character may talk about or quote an instruction.
    }
    let standalone = |open: char, close: char| text.strip_prefix(open)
        .and_then(|rest| rest.split_once(close))
        .is_some_and(|(body, after)| !body.trim().is_empty() && after.trim().is_empty());
    let prefix = text.split_once([':', '：']).map_or("", |(prefix, _)| prefix.trim());
    standalone('（', '）') || standalone('(', ')') || standalone('【', '】')
       || ["ト書き", "舞台指示", "語り", "ナレーション", "narrator", "stage direction"]
           .iter().any(|label| prefix.eq_ignore_ascii_case(label))
}

const MAX_REJECTED_PREVIEW: usize = 4;

pub(super) struct RejectedRoleplay {
    pub(super) reason: RoleplaySchemaError,
    // Intentionally no conversion to a playback queue.
    pub(super) preview: Vec<(usize, String)>,
}

fn reject_roleplay(reason: RoleplaySchemaError, prefix: VecDeque<Turn>) -> RejectedRoleplay {
    let preview = prefix.into_iter().take(MAX_REJECTED_PREVIEW)
        .map(|row| (row.slot, row.text)).collect();
    RejectedRoleplay { reason, preview }
}

pub(super) fn inspect_roleplay_turns(raw: &str, expected: &[usize]) -> Result<VecDeque<Turn>, RejectedRoleplay> {
    use RoleplaySchemaError as Failure;
    let no_preview = |reason| reject_roleplay(reason, VecDeque::new());
    if expected.is_empty() || expected.len() > MAX_TURNS || raw.len() > MAX_SCRIPT_BYTES {
        return Err(no_preview(Failure::Bounds));
    }
    let body = raw.trim();
    let (body, marked_json) = if let Some(fenced) = body.strip_prefix("```") {
        let (tag, payload) = fenced.split_once('\n').ok_or_else(|| no_preview(Failure::Wrapper))?;
        (payload.trim_end().strip_suffix("```").ok_or_else(|| no_preview(Failure::Wrapper))?.trim(),
            tag.trim().eq_ignore_ascii_case("json"))
    } else {
        (body, false)
    };
    let mut prefix = VecDeque::new();
    let mut push = |speaker: &str, text: &str| {
        let Some(&wanted) = expected.get(prefix.len()) else { return Err(Failure::TooMany); };
        if ["ト書き", "舞台指示", "語り", "ナレーション", "narrator", "stage direction"]
            .iter().any(|label| speaker.trim().eq_ignore_ascii_case(label)) {
            return Err(Failure::StageDirection);
        }
        let slot = speaker_slot(speaker).filter(|id| expected.contains(id)).ok_or(Failure::Speaker)?;
        if slot != wanted { return Err(Failure::Order); }
        let text = text.trim();
        if stage_direction_only(text) { return Err(Failure::StageDirection); }
        if text.is_empty() || text.chars().count() > MAX_LINE_CHARS
            || text.chars().any(char::is_control) || open_outer_japanese_quote(text) {
            return Err(Failure::Line);
        }
        prefix.push_back(Turn { slot, text: text.to_owned() });
        Ok(())
    };
    let result = if marked_json || body.starts_with(['[', '{']) {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Line { speaker: String, text: String }
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Object { turns: Vec<Line> }
        let decode = |error: serde_json::Error| no_preview(if error.is_data() {
            Failure::JsonShape
        } else {
            Failure::JsonSyntax
        });
        let rows: Vec<Line> = if body.starts_with('[') {
            serde_json::from_str(body).map_err(decode)?
        } else {
            serde_json::from_str::<Object>(body).map_err(decode)?.turns
        };
        rows.iter().try_for_each(|line| push(&line.speaker, &line.text))
    } else {
        body.lines().map(str::trim).filter(|line| !line.is_empty()).try_for_each(|line| {
            if let Some((speaker, text)) = line.split_once([':', '：']) {
                push(speaker, text)
            } else {
                Err(Failure::Line)
            }
        })
    };
    if let Err(reason) = result {
        return Err(reject_roleplay(reason, prefix));
    }
    if prefix.len() < expected.len() {
        return Err(reject_roleplay(Failure::TooFew, prefix));
    }
    Ok(prefix)
}

#[cfg(test)]
pub(super) fn classified_roleplay_turns(raw: &str, expected: &[usize]) -> Result<VecDeque<Turn>, RoleplaySchemaError> {
    inspect_roleplay_turns(raw, expected).map_err(|rejected| rejected.reason)
}

#[cfg(test)]
fn validated_roleplay_turns(raw: &str, expected: &[usize]) -> Option<VecDeque<Turn>> {
    classified_roleplay_turns(raw, expected).ok()
}

pub(super) fn prepare_voices(
    settings: &AppSettings,
    cast: &cast_stage::Stage,
    slots: impl IntoIterator<Item = usize>,
) -> Result<VoiceCues, String> {
    let mut cues = VoiceCues { language: settings.ui_language, ..Default::default() };
    for slot in slots {
        if cast.speaker_muted(slot) {
            cues.muted.insert(slot);
            continue;
        }
        if let std::collections::hash_map::Entry::Vacant(entry) = cues.audible.entry(slot) {
            let (actor, route, readings) = if let Some((entity, voice)) = cast.actor_voice(slot) {
                (Some(entity), voice.route(settings), voice.pronunciation.as_str())
            } else if let Some(voice) = settings.dialogue_voices.get(slot) {
                (None, routed_settings(settings, *voice), settings.dialogue_readings[slot].as_str())
            } else {
                return Err(format!(
                    "{} のアバターがステージにいません。",
                    speaker_label(slot)
                ));
            };
            let settings = route.map_err(|e| format!("{}: {e}", speaker_label(slot)))?;
            let pronunciation = Pronunciation::parse(readings).map_err(|line| {
                format!("{}: {}", speaker_label(slot), reading_error(line, settings.ui_language))
            })?;
            let (caption_slot, caption_name) = cast.caption_identity(slot);
            let caption_label = super::obs_captions::dialogue_speaker_label(caption_slot, caption_name);
            entry.insert(Cue { settings, actor, caption_label, pronunciation });
        }
    }
    Ok(cues)
}

pub(super) fn is_running(state: &ChatState) -> bool {
    state.dialogue_panel.run.is_some()
}

pub(super) fn begin_run(
    state: &mut ChatState,
    mut queue: VecDeque<Turn>,
    voices: VoiceCues,
    events: &mut MessageWriter<AppEvent>,
) {
    omit_muted(&mut queue, &voices.muted);
    let total = queue.len();
    if total == 0 {
        let note = voices.language.text(
            "全員が一時ミュート中です。台詞は表示のみです。",
            "All participating actors are muted. Lines are shown as text only.",
        );
        state.status = note.to_owned();
        if state.roleplay.speaking {
            state.roleplay.mark_muted_text_only(note);
        }
        return;
    }
    state.dialogue_panel.run = Some(Run {
        queue,
        voices,
        completed: 0,
        total,
        active_actor: None,
        queued_at: Instant::now(),
        handoff: Default::default(),
    });
    launch_next(state, events);
}

pub(super) fn stop(state: &mut ChatState) -> bool {
    let stopped = state.dialogue_panel.run.take().is_some();
    if stopped {
        state.roleplay.speaking = false;
    }
    stopped
}

pub(super) fn active_actor(state: &ChatState) -> Option<Entity> {
    if state.speech_pending.is_none()
        || state
            .speech_cancel
            .as_ref()
            .is_some_and(|flag| flag.load(std::sync::atomic::Ordering::Acquire))
    {
        return None;
    }
    state.dialogue_panel.run.as_ref()?.active_actor
}

fn take_turn_for_output(queue: &mut VecDeque<Turn>, previous_worker_pending: bool) -> Option<Turn> {
    if previous_worker_pending {
        return None;
    }
    queue.pop_front()
}

fn launch_next(state: &mut ChatState, events: &mut MessageWriter<AppEvent>) {
    let previous_worker_pending = state.speech_pending.is_some();
    let Some(run) = state.dialogue_panel.run.as_mut() else {
        return;
    };
    let Some(turn) = take_turn_for_output(&mut run.queue, previous_worker_pending) else {
        return;
    };
    let Some(cue) = run.voices.audible.get(&turn.slot) else {
        stop(state);
        state.status = "話者の設定が見つからないため再生を中止しました。".to_owned();
        return;
    };
    run.active_actor = cue.actor;
    let part = run.completed + 1;
    let total = run.total;
    let queued_at = run.queued_at;
    let settings = cue.settings.clone();
    let speaker = speaker_label(turn.slot);
    let route = TtsRoute::from_settings(&settings);
    let characters = turn.text.chars().count();
    let speech_text = match cue.pronunciation.render(&turn.text) {
        Ok(text) => text.into_owned(),
        Err(()) => {
            stop(state);
            state.status = settings.ui_language.text(
                "読み方の置換後の台詞が長すぎます。台詞または読み方を短くしてください。",
                "The spoken line is too long after applying pronunciation rules. Shorten either the line or the rules.",
            ).to_owned();
            return;
        }
    };
    if let Some(limit) = route.oversized_input(&speech_text) {
        stop(state);
        state.status = match settings.ui_language {
            UiLanguage::Japanese => format!("読み方を適用した台詞が音声合成の{limit}文字上限を超えています。台本は残し、分割・読み上げはしません。"),
            _ => format!("The spoken line exceeds the {limit}-character limit after pronunciation rules. The script stays unchanged and is not split or played."),
        };
        return;
    }
    state.studio.start_speech(&settings);
    let tts_started = Instant::now();
    let handoff_ms = run.handoff.next_worker_requested(tts_started);
    state.speech_started_at = Some(tts_started);
    state.speech_latency = (part == 1).then(|| {
        let mut trace = super::reply_latency::Trace::new(
            super::reply_latency::Source::DialogueQueue, queued_at,
        );
        trace.speech_started(tts_started, route.telemetry_id());
        trace
    });
    state.speech_cancel_requested_at = None;
    state.speech_cancel_reason = None;
    state.speech_playback_announced = false;
    state.speech_backend = Some(settings.tts_backend);
    state.speech_route = Some(route);
    state.speech_text_characters = Some(characters);
    state.status = match settings.ui_language {
        UiLanguage::Japanese => format!("会話台本 {part}/{total} · 話者 {speaker}"),
        _ => format!("Dialogue {part}/{total} · Speaker {speaker}"),
    };
    let caption_label = cue.caption_label.clone();
    let signals = state.speech_signals_for_new_worker();
    state.obs_captions.prepare_dialogue(
        super::obs_captions::PlaybackId::from_clock(&signals.playback_elapsed_ms), &caption_label, &turn.text,
    );
    let task = speak(
        speech_text,
        settings,
        signals.amplitude,
        signals.vowel,
        signals.playback_elapsed_ms,
    );
    state.speech_stage_marks = Some(task.stages);
    state.speech_pinned_output = Some(task.pinned_output);
    state.speech_cancel = Some(task.cancel);
    state.speech_pending = Some(Mutex::new(task.receiver));
    events.write(AppEvent::new(
        "info", "tts", "dialogue_turn_started",
        serde_json::json!({"turn": part, "speaker_slot": turn.slot, "total": total, "backend_route_id": route.telemetry_id(), "text_characters": characters, "previous_worker_finished_to_tts_request_ms": handoff_ms}),
        "会話台本の発話を開始しました（本文は記録しません）",
    ));
}

// Called after monitor_speech has cleaned up the old worker. Never enqueue a
// second worker until the previous one completed with an actual output clock.
pub(super) fn finish_turn(
    state: &mut ChatState,
    played: bool,
    events: &mut MessageWriter<AppEvent>,
) {
    if state.speech_pending.is_some() {
        // A premature notification cannot advance a still-owned output worker.
        return;
    }
    let Some(run) = state.dialogue_panel.run.as_mut() else {
        return;
    };
    if !played || state.audio_muted || state.restart_requested {
        stop(state);
        return;
    }
    run.handoff.prior_worker_completed(Instant::now());
    run.completed += 1;
    if run.queue.is_empty() {
        let language = state
            .dialogue_panel
            .run
            .as_ref()
            .and_then(|run| run.voices.audible.values().next())
            .map(|cue| cue.settings.ui_language)
            .unwrap_or(UiLanguage::Japanese);
        stop(state);
        state.status = language
            .text(
                "会話台本の再生が完了しました。",
                "Dialogue playback completed.",
            )
            .to_owned();
    } else {
        launch_next(state, events);
    }
}

fn save_voices(voices: [Voice; 2], readings: &[String; 2], language: UiLanguage) -> Result<(), String> {
    for (slot, source) in readings.iter().enumerate() {
        Pronunciation::parse(source)
            .map_err(|line| format!("{}: {}", speaker_label(slot), reading_error(line, language)))?;
    }
    let path = config_path().ok_or_else(|| "設定ディレクトリを特定できません。".to_owned())?;
    let mut doc = AppSettings::editable_settings(&path)?;
    doc.insert("dialogue_voices".to_owned(), serde_json::json!(voices));
    if readings_empty(readings) {
        doc.remove("dialogue_readings");
    } else {
        doc.insert("dialogue_readings".to_owned(), serde_json::json!(readings));
    }
    let bytes = serde_json::to_vec_pretty(&doc).map_err(|err| err.to_string())?;
    write_settings_atomically(&path, &bytes)
}

fn has_three_voice_slots(slots: impl IntoIterator<Item = usize>) -> bool {
    let mut two = false;
    let mut three = false;
    for slot in slots {
        two |= slot == 2;
        three |= slot == 3;
    }
    two && three
}

fn prepare_script(
    script: &str,
    settings: &AppSettings,
    cast: &cast_stage::Stage,
) -> Result<(VecDeque<Turn>, VoiceCues), String> {
    let queue = parse(script).map_err(|error| error.localized(settings.ui_language))?;
    let voices = prepare_voices(settings, cast, queue.iter().map(|line| line.slot))?;
    Ok((queue, voices))
}

fn handwritten_check(
    script: &str, language: UiLanguage, has_slot: impl Fn(usize) -> bool,
) -> Result<Vec<usize>, String> {
    let lines = parse_with_lines(script).map_err(|error| error.localized(language))?;
    let mut order = Vec::with_capacity(lines.len());
    for (line, turn) in lines {
        if !has_slot(turn.slot) {
            let context = ScriptError {
                line,
                ja: "この話者がステージにいません。",
                en: "This speaker is not on stage.",
            };
            return Err(format!("{} ({})", context.localized(language), speaker_label(turn.slot)));
        }
        order.push(turn.slot);
    }
    Ok(order)
}

fn script_preflight(
    script: &str, language: UiLanguage, cast_slot: impl Fn(usize) -> Option<bool>,
) -> Vec<String> {
    // None: unassigned; Some(true): assigned but muted; Some(false): available.
    if script.len() > MAX_SCRIPT_BYTES || script.trim().is_empty() {
        return parse_with_lines(script).err().map(|error| error.localized(language)).into_iter().collect();
    }
    let mut findings = Vec::new();
    let mut nonempty = 0;
    for (index, line) in script.lines().enumerate() {
        if line.trim().is_empty() { continue; }
        let physical = index + 1;
        nonempty += 1;
        if nonempty > MAX_TURNS {
            findings.push(ScriptError { line: physical, ja:"一度に16発話までです。", en:"A script can contain at most 16 turns." }.localized(language));
            break;
        }
        let result = parse(line);
        let warning = match result {
            Err(mut error) => {
                error.line = physical;
                findings.push(error.localized(language));
                continue;
            }
            Ok(queue) => {
                let turn = &queue[0];
                if turn.text.chars().any(char::is_control) || stage_direction_only(&turn.text) {
                    Some(("発話行に制御文字またはト書きがあります。", "A speaking line contains a control character or stage direction."))
                } else {
                    match cast_slot(turn.slot) {
                        None => Some(("話者が未割当です。", "The speaker is unassigned.")),
                        Some(true) => Some(("話者はミュート中です。", "The speaker is muted.")),
                        Some(false) => None,
                    }
                }
            }
        };
        if let Some((ja, en)) = warning {
            findings.push(ScriptError { line: physical, ja, en }.localized(language));
        }
    }
    findings
}

fn show_handwritten_check(
    ui: &mut egui::Ui, script: &str, language: UiLanguage, has_slot: impl Fn(usize) -> bool,
) {
    match handwritten_check(script, language, has_slot) {
        Ok(order) => {
            ui.small(format!("{}: {}", language.text("台詞数", "Lines"), order.len()));
            ui.small(format!("{}: {}", language.text("台本の話者順", "Written speaker order"),
                order.into_iter().map(speaker_label).collect::<Vec<_>>().join(" → ")));
        }
        Err(error) => { ui.small(error); }
    }
}

// An in-memory configured-voice comparison; identical configuration is not
// a measurement of perceived voice or expressive style.
#[derive(Clone, PartialEq, Eq)]
pub(super) struct VoiceIdentity {
    engine: &'static str,
    service: String,
    voice: String,
    pitch: u64,
}

pub(super) fn local_audition_voice(settings: &AppSettings, cast: &cast_stage::Stage, slot: usize) -> Result<AppSettings, &'static str> {
    if let Some((_, voice)) = cast.actor_voice(slot) {
        voice.route(settings)
    } else if slot == 0 {
        routed_settings(settings, settings.dialogue_voices[0])
    } else {
        Err("No prepared local voice for this role")
    }
}

pub(super) fn voice_identity(settings: &AppSettings, cast: &cast_stage::Stage, slot: usize) -> Option<VoiceIdentity> {
    let effective = if let Some((_, voice)) = cast.actor_voice(slot) {
        voice.route(settings)
    } else {
        routed_settings(settings, *settings.dialogue_voices.get(slot)?)
    }.ok()?;
    let (service, voice, pitch) = match effective.tts_backend {
        TtsBackend::MacOs => (String::new(), effective.voice.trim().to_owned(), u64::from(effective.macos_voice_pitch)),
        TtsBackend::Voicevox => (effective.voicevox_url, effective.voicevox_speaker.to_string(), effective.voicevox_pitch_scale.to_bits().into()),
        TtsBackend::Irodori => (effective.irodori_tts_url, effective.irodori_tts_voice, 0),
        _ => return None,
    };
    Some(VoiceIdentity { engine: effective.tts_backend.label(), service, voice, pitch })
}

fn role_route_preview(slot: usize, settings: &AppSettings) -> String {
    let pitch = match settings.tts_backend {
        TtsBackend::MacOs => format!(" · pitch {}", settings.macos_voice_pitch),
        TtsBackend::Voicevox => format!(" · pitch {:+.2}", settings.voicevox_pitch_scale),
        _ => String::new(),
    };
    format!("{}: {}{pitch}", speaker_label(slot), studio_controls::voice_label(settings))
}

pub(super) fn show(
    ui: &mut egui::Ui,
    state: &mut ChatState,
    settings: &mut AppSettings,
    cast: &cast_stage::Stage,
    pending_preset: bool,
    stop_requested: bool,
    events: &mut MessageWriter<AppEvent>,
) {
    let language = settings.ui_language;
    let tr = |ja, en| language.text(ja, en);
    egui::CollapsingHeader::new(tr("会話台本・複数話者", "Dialogue script · multiple voices"))
        .show(ui, |ui| {
            let running = is_running(state);
            ui.small(tr(
                "台本は 1: / 2: / 3: の番号順ではなく、書いた行順に読みます。旧形式 A: / B: / C1: も使えます。ローカル音声のみ。",
                "Write lines with 1:, 2:, 3:, etc. They play in the order written. Legacy A: / B: / C1: still work. Local voices only.",
            ));
            ui.add_enabled_ui(!running, |ui| {
                ui.horizontal_wrapped(|ui| {
                    for (label, preset) in [
                        (tr("macOS 同じ声・高低", "macOS pitch pair"), DEFAULT_VOICES),
                        (tr("VOICEVOX 同じ声・高低", "VOICEVOX pitch pair"), VOICEVOX_VOICES),
                        (tr("VOICEVOX＋Irodori", "VOICEVOX + Irodori"), MIXED_VOICES),
                    ] {
                        if ui.button(label).clicked() { settings.dialogue_voices = preset; }
                    }
                });
                for (i, voice) in settings.dialogue_voices.iter_mut().enumerate() {
                    ui.horizontal_wrapped(|ui| {
                        ui.label(if i == 0 { tr("1 · 主役", "1 · Lead") } else { "B" });
                        egui::ComboBox::from_id_salt(("dialogue-engine", i))
                            .selected_text(voice.engine.label())
                            .show_ui(ui, |ui| {
                                for engine in Engine::ALL {
                                    ui.selectable_value(&mut voice.engine, engine, engine.label());
                                }
                            });
                        show_pitch_offset(ui, voice, language);
                    });
                }
                for (slot, source) in settings.dialogue_readings.iter_mut().enumerate() {
                    if cast.actor_voice(slot).is_none() {
                        ui.push_id(("dialogue-readings", slot), |ui| {
                            ui.horizontal(|ui| {
                                ui.label(speaker_label(slot));
                                show_readings(ui, source, language, false);
                            });
                        });
                    }
                }
                ui.small(tr("B役に共演者を選んだ場合はその人の声を使用します。本文は保存せず、再生ボタンを押したときだけローカルTTSに渡します。",
                             "An assigned co-star uses their own voice for B. The script is not saved and is only sent to local TTS when you press Play."));
                if ui.button(tr("話者設定を保存", "Save speaker setup")).clicked() {
                    state.status = match save_voices(settings.dialogue_voices, &settings.dialogue_readings, language) {
                        Ok(()) => tr("話者設定を保存しました。", "Speaker setup saved.").to_owned(),
                        Err(error) => error,
                    };
                }
                let three_voice_sample = has_three_voice_slots(cast.actor_slots().map(|(slot, _)| slot));
                let sample_label = if three_voice_sample {
                    tr("1〜3の試聴台本を入れる", "Fill 1–3 voice check")
                } else {
                    tr("サンプルを入れる", "Fill sample")
                };
                if ui.add_enabled(state.dialogue_panel.script.trim().is_empty(), egui::Button::new(sample_label)).clicked() {
                    if three_voice_sample {
                        state.dialogue_panel.script = THREE_VOICE_SAMPLE.to_owned();
                    } else {
                        let mut sample = String::from("1: 今日はどんな話をしましょうか？");
                        for (slot, _) in cast.actor_slots().take(MAX_TURNS - 1) {
                            sample.push_str(&format!("\n{}: 私もこの場面に参加します。", speaker_label(slot)));
                        }
                        state.dialogue_panel.script = if cast.actor_slots().next().is_some() { sample } else { SAMPLE.to_owned() };
                    }
                }
                ui.add_enabled(state.dialogue_panel.row_draft.is_none(),
                    egui::TextEdit::multiline(&mut state.dialogue_panel.script)
                        .desired_rows(5).hint_text("A: こんにちは。\nB: 今日は何を話しますか？"));
                if state.dialogue_panel.row_draft.is_none() {
                    let parsed = parse(&state.dialogue_panel.script).is_ok();
                    if ui.add_enabled(parsed, egui::Button::new(tr("役番号ごとに台詞を編集", "Edit lines by role"))).clicked() {
                        state.dialogue_panel.row_draft = RowDraft::capture(&state.dialogue_panel.script).ok();
                    }
                }
                if let Some(draft) = state.dialogue_panel.row_draft.as_mut() {
                    for (line, turn) in &mut draft.rows {
                        ui.horizontal(|ui| {
                            ui.label(speaker_label(turn.slot));
                            ui.add(egui::TextEdit::singleline(&mut turn.text).id_salt(("manual-role-row", *line, turn.slot))
                                .char_limit(MAX_LINE_CHARS));
                        });
                    }
                    let updated = draft.apply(&state.dialogue_panel.script);
                    if ui.add_enabled(updated.is_some(), egui::Button::new(tr("編集を台本へ反映", "Apply edits to script"))).clicked() {
                        if let Some(updated) = updated {
                            state.dialogue_panel.script = updated;
                            state.dialogue_panel.row_draft = None;
                        }
                    } else if ui.button(tr("編集を破棄", "Discard edits")).clicked() {
                        state.dialogue_panel.row_draft = None;
                    } else if updated.is_none() {
                        ui.small(tr("空欄や不正な台詞は反映できません。", "Empty or invalid lines cannot be applied."));
                    }
                }
            });
            ui.add_enabled_ui(!running, |ui| {
                ui.checkbox(&mut state.dialogue_panel.check_only,
                    tr("台本を確認するだけ（無音）", "Check script only (silent)"));
            });
            if state.dialogue_panel.row_draft.is_some() && !running {
                return; // An unresolved editing copy is never a playback input.
            }
            if state.dialogue_panel.check_only && !running {
                // This branch reads only the draft and assignment metadata. It doesn't
                // prepare voices, change history, or render a Play action.
                show_handwritten_check(ui, &state.dialogue_panel.script, language,
                    |slot| slot < settings.dialogue_voices.len() || cast.actor_voice(slot).is_some());
                egui::CollapsingHeader::new(tr("配信前の台本検査", "Script preflight for streaming")).show(ui, |ui| {
                    let findings = script_preflight(&state.dialogue_panel.script, language, |slot| {
                        (slot < settings.dialogue_voices.len() || cast.actor_voice(slot).is_some())
                            .then(|| cast.speaker_muted(slot))
                    });
                    ui.small(format!("{}: {}", tr("注意", "Warnings"), findings.len()));
                    for finding in findings { ui.label(finding); }
                });
                return;
            }
            let can_play = cfg!(target_os = "macos") && !running && !stop_requested
                && can_start_voice_diagnostic(state, pending_preset);
            if !cfg!(target_os = "macos") {
                ui.small(tr("台本の実音声再生は現在macOSのみです。", "Dialogue audio playback is currently macOS only."));
            }
            let prepared = (!running && !state.dialogue_panel.script.trim().is_empty())
                .then(|| prepare_script(&state.dialogue_panel.script, settings, cast));
            match &prepared {
                Some(Ok((queue, voices))) => {
                    ui.small(format!(
                        "{} · {} · {}",
                        tr("再生前の確認", "Before playback"),
                        tr("この端末のみ", "This device only"),
                        studio_controls::output_label(settings, state),
                    ));
                    let order = queue.iter()
                        .filter(|turn| !voices.muted.contains(&turn.slot))
                        .map(|turn| speaker_label(turn.slot)).collect::<Vec<_>>();
                    ui.small(format!("{}: {}", tr("発話順", "Speaking order"), order.join(" → ")));
                    let mut shown = Vec::new();
                    for turn in queue {
                        if !shown.contains(&turn.slot) {
                            shown.push(turn.slot);
                            if let Some(cue) = voices.audible.get(&turn.slot) {
                                ui.small(role_route_preview(turn.slot, &cue.settings));
                            } else if voices.muted.contains(&turn.slot) {
                                ui.small(format!("{}: {}", speaker_label(turn.slot), tr("一時ミュート・字幕なし", "Muted; no live caption")));
                            }
                        }
                    }
                }
                Some(Err(error)) => { ui.small(error); }
                None => {}
            }
            if ui.add_enabled(can_play && matches!(&prepared, Some(Ok((_, voices))) if !voices.audible.is_empty()), egui::Button::new(tr("会話台本を再生", "Play dialogue"))).clicked() {
                if let Some(Ok((queue, voices))) = prepared {
                    // Send the same locally-validated queue and voice routes shown above.
                    begin_run(state, queue, voices, events);
                }
            }
            if ui.add_enabled(running, egui::Button::new(tr("台本を中止", "Stop dialogue"))).clicked() {
                stop(state);
                request_speech_cancel(state, "dialogue_stop");
                state.status = tr("会話台本を中止しました。", "Dialogue cancelled.").to_owned();
            }
        });
}

#[cfg(test)]
mod interruption_tests {
    use super::*;
    use std::sync::{Arc, atomic::{AtomicBool, Ordering}};

    #[test]
    fn manual_stop_discards_unspoken_lines_before_worker_ack() {
        let mut state = ChatState::default();
        state.dialogue_panel.run = Some(Run {
            queue: VecDeque::from([Turn { slot: 0, text: "未発話".to_owned() }]),
            voices: VoiceCues::default(),
            completed: 0,
            total: 2,
            active_actor: None,
            queued_at: Instant::now(),
            handoff: Default::default(),
        });
        let cancel = Arc::new(AtomicBool::new(false));
        state.speech_cancel = Some(cancel.clone());
        let (_sender, receiver) = std::sync::mpsc::channel();
        state.speech_pending = Some(Mutex::new(receiver));

        assert!(request_speech_cancel(&mut state, "dialogue_stop"));
        assert!(!is_running(&state));
        assert!(cancel.load(Ordering::Acquire));
        // Cancel discards the script now, but does not allow a new worker to
        // use the device until the old worker's real terminal result is read.
        state.draft = "次の台詞".to_owned();
        assert!(!super::super::can_submit_draft(&state, false));
    }
}

#[cfg(test)]
mod voice_check_tests {
    use super::*;

    #[test]
    fn a_muted_role_never_reaches_the_speech_queue_and_others_keep_their_order() {
        let mut queue = VecDeque::from([
            Turn { slot: 3, text: "最初".into() },
            Turn { slot: 2, text: "飛ばす".into() },
            Turn { slot: 0, text: "次".into() },
            Turn { slot: 3, text: "最後".into() },
        ]);
        omit_muted(&mut queue, &HashSet::from([2]));
        let remaining: Vec<_> = queue.iter().map(|turn| (turn.slot, turn.text.as_str())).collect();
        assert_eq!(remaining, [(3, "最初"), (0, "次"), (3, "最後")]);
        omit_muted(&mut queue, &HashSet::from([0, 3]));
        assert!(queue.is_empty());
    }

    #[test]
    fn voice_check_has_one_numbered_japanese_line_per_role() {
        let turns = parse(THREE_VOICE_SAMPLE).unwrap_or_else(|_| panic!("invalid voice check"));
        assert_eq!(turns.iter().map(|line| line.slot).collect::<Vec<_>>(), [0, 2, 3]);
        let expected = ["一番です。", "二番です。", "三番です。"];
        for (line, prefix) in turns.iter().zip(expected) {
            assert!(line.text.starts_with(prefix));
        }
        assert!(has_three_voice_slots([4, 3, 2]));
        assert!(!has_three_voice_slots([2, 4]));
    }

    #[test]
    fn legacy_cast_voice_defaults_to_no_readings_and_saved_readings_can_be_cleared() {
        let legacy = r#"{"config":{"engine":"mac","pitch":3},"mac_name":"","voicevox_style":null,"irodori_voice":""}"#;
        let mut actor: ActorVoice = serde_json::from_str(legacy).unwrap();
        assert!(actor.pronunciation.is_empty());
        assert_eq!(actor.config.gain_percent, super::super::voice_gain::MAX_PERCENT);
        actor.pronunciation = "VRM=ブイアールエム".into();
        let restored: ActorVoice = serde_json::from_value(serde_json::to_value(&actor).unwrap()).unwrap();
        assert_eq!(restored.pronunciation, actor.pronunciation);
        assert_eq!(
            Pronunciation::parse(&restored.pronunciation).unwrap().render("VRM").unwrap(),
            "ブイアールエム",
        );
        actor.pronunciation.clear();
        assert!(serde_json::to_value(&actor).unwrap().get("pronunciation").is_none());
    }

    #[test]
    fn missing_mac_voice_has_only_installed_japanese_replacements_and_no_automatic_choice() {
        let catalogue = [
            ("ja_JP".to_owned(), "Haruka".to_owned()),
            ("ja_JP".to_owned(), "Haruka".to_owned()),
            ("en_US".to_owned(), "Forest".to_owned()),
            ("ja_JP".to_owned(), "Nagisa".to_owned()),
        ];
        assert!(missing_mac_voice(" old-name ", &catalogue));
        assert!(!missing_mac_voice("  ", &catalogue));
        assert!(!missing_mac_voice(" Forest ", &catalogue));
        assert_eq!(available_japanese_alternatives(&catalogue), ["Haruka", "Nagisa"]);
    }

    #[test]
    fn cast_voicevox_only_uses_a_catalogue_for_the_current_connection() {
        let styles = [SpeakerStyle { speaker_name: "sample".into(), style_name: "normal".into(), id: 8 }];
        let mut catalogue = CastVoicevoxStyles {
            current_endpoint: 3,
            listed_endpoint: None,
            shared_style: 8,
            styles: &styles,
        };
        assert!(catalogue.matched_list().is_none());
        catalogue.listed_endpoint = Some(4);
        assert!(catalogue.matched_list().is_none());
        catalogue.listed_endpoint = Some(3);
        assert_eq!(catalogue.matched_list().unwrap()[0].id, 8);
        assert_eq!(catalogue.effective_style(None), 8);
        assert_eq!(catalogue.effective_style(Some(99)), 99);
        let mut actor = ActorVoice::new(2);
        actor.config.engine = Engine::Voicevox;
        actor.voicevox_style = Some(99);
        let base = AppSettings { voicevox_speaker: 8, ..Default::default() };
        assert_eq!(actor.route(&base).unwrap().voicevox_speaker, 99);
        assert_eq!(base.voicevox_speaker, 8);
    }

    #[test]
    fn voice_routes_keep_the_output_and_do_not_inherit_the_external_backend() {
        let base = AppSettings {
            tts_backend: TtsBackend::OpenAi,
            tts_output_device_id: Some("saved-output-fixture".to_string()),
            ..Default::default()
        };
        let stages = [
            (Engine::Mac, TtsBackend::MacOs, true),
            (Engine::Voicevox, TtsBackend::Voicevox, true),
            (Engine::Irodori, TtsBackend::Irodori, false),
        ];
        for (engine, expected, supports_pitch) in stages {
            let low = routed_settings(&base, voice(engine, -3)).unwrap();
            let high = routed_settings(&base, voice(engine, 3)).unwrap();
            assert_eq!(engine.supports_pitch_offset(), supports_pitch);
            assert_eq!(low.tts_backend, expected);
            assert_eq!(high.tts_backend, expected);
            assert_eq!(low.tts_output_device_id, base.tts_output_device_id);
            assert_eq!(high.tts_output_device_id, base.tts_output_device_id);
            match engine {
                Engine::Mac => assert!(low.macos_voice_pitch < high.macos_voice_pitch),
                Engine::Voicevox => assert!(low.voicevox_pitch_scale < high.voicevox_pitch_scale),
                Engine::Irodori => {
                    assert_eq!(low.macos_voice_pitch, high.macos_voice_pitch);
                    assert_eq!(low.voicevox_pitch_scale, high.voicevox_pitch_scale);
                    assert!(!role_route_preview(2, &low).contains("pitch "));
                }
            }
        }
        assert!(routed_settings(&AppSettings {
            voicevox_url: "https://example.invalid".to_string(),
            ..base
        }, voice(Engine::Voicevox, 0)).is_err());
    }
}

#[cfg(test)]
mod roleplay_order_regressions {
    use super::*;


    #[test]
    fn reconcile_v0010_a_recovered_bluetooth_route_is_only_sampled_for_the_following_speech() {
        // A fake controller delivers independent, explicit speech boundaries.
        // A disconnect never causes the interrupted turn to be inserted again.
        let mut queue=parse("1: 第一声\n2: 第二声\n3: 第三声").unwrap_or_else(|_| panic!("valid fixture script"));
        let mut starts=Vec::new();
        let start=|queue:&mut VecDeque<Turn>, pending, bt, starts:&mut Vec<(String,&'static str)>| {
            let Some(turn)=take_turn_for_output(queue,pending) else {return};
            let route=crate::audio_output::route_for_sync_fixture(bt);
            starts.push((turn.text,route));
        };
        start(&mut queue,false,true,&mut starts);
        start(&mut queue,true,false,&mut starts);
        assert_eq!(queue.len(),2);
        start(&mut queue,false,false,&mut starts);
        start(&mut queue,true,true,&mut starts);
        assert_eq!(starts.len(),2);
        start(&mut queue,false,true,&mut starts);
        assert!(queue.is_empty());
        assert_eq!(starts,[("第一声".into(),"bluetooth"),("第二声".into(),"wired"),("第三声".into(),"bluetooth")]);
    }



    #[test]
    fn active_output_worker_keeps_prepared_dialogue_in_fifo_order() {
        use super::take_turn_for_output;
        let mut script = parse("3: 最初です。\n2: 次です。\n1: 最後です。").ok().unwrap();
        assert_eq!(take_turn_for_output(&mut script, false).unwrap().slot, 3);
        for _ in 0..10 {
            assert!(take_turn_for_output(&mut script, true).is_none());
        }
        assert_eq!(script.len(), 2);
        assert_eq!(take_turn_for_output(&mut script, false).unwrap().slot, 2);
        assert_eq!(take_turn_for_output(&mut script, false).unwrap().slot, 0);
        assert!(take_turn_for_output(&mut script, false).is_none());
    }

    #[test]
    fn generated_voices_must_match_the_requested_turn_order_exactly() {
        let expected = [0, 2, 3];
        let valid = "1: はじめます。\n2: 続けます。\n3: 終えます。";
        let got = validated_roleplay_turns(valid, &expected).expect("ordered cast");
        assert_eq!(got.iter().map(|turn| turn.slot).collect::<Vec<_>>(), expected);
        for invalid in [
            "1: はじめます。\n3: 順番を変えます。\n2: 終えます。",
            "1: はじめます。\n1: 同じ役を繰り返します。\n3: 終えます。",
            "1: はじめます。\n900: 無関係な役です。\n3: 終えます。",
            "1: はじめます。\n0: 無効な番号です。\n3: 終えます。",
            "1: はじめます。\n2: 続けます。",
            "1: はじめます。\n2: 続けます。\n3: 終えます。\n3: もう一言。",
        ] {
            assert!(validated_roleplay_turns(invalid, &expected).is_none());
        }
    }

    #[test]
    fn manual_script_preserves_written_order_and_intentional_repeats() {
        // Manual scripts don't adopt generation's required cast rotation.
        let manual = "3: 最初です。\n2: 次です。\n2: もう一言。\n1: 最後です。";
        let parsed = parse(manual).ok().unwrap();
        assert_eq!(parsed.iter().map(|turn| turn.slot).collect::<Vec<_>>(), [3, 2, 2, 0]);
        assert_eq!(
            parsed.iter().map(|turn| turn.text.as_str()).collect::<Vec<_>>(),
            ["最初です。", "次です。", "もう一言。", "最後です。"]
        );
    }
}

#[cfg(test)]
mod handwritten_check_tests {
    use super::*;

    #[test]
    fn v0310_mixed_manual_labels_keep_order_and_do_not_echo_content() {
        let script = "C2: private-1\n1: private-2\nB: private-3\n2: private-4\nA: private-5";
        let slots = handwritten_check(script, UiLanguage::English, |slot| slot <= 3).unwrap();
        assert_eq!(slots, [3, 0, 1, 2, 0]);
        assert_eq!(slots, parse(script).ok().unwrap().iter().map(|turn| turn.slot).collect::<Vec<_>>());
        assert_eq!(slots.into_iter().map(speaker_label).collect::<Vec<_>>(), ["3", "1", "B", "2", "1"]);
    }

    #[test]
    fn v0311_headless_check_renders_summary_missing_and_invalid_without_exposing_text() {
        fn rendered(script: &str, present: impl Fn(usize) -> bool) -> Vec<String> {
            let ctx = egui::Context::default();
            let screen_rect = Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(480.0, 300.0)));
            let output = ctx.run_ui(egui::RawInput { screen_rect, ..Default::default() },
                |ui| show_handwritten_check(ui, script, UiLanguage::English, &present));
            fn text(shape: &egui::Shape, result: &mut Vec<String>) {
                match shape {
                    egui::Shape::Text(shape) => result.push(shape.galley.job.text.clone()),
                    egui::Shape::Vec(shapes) => {
                        for shape in shapes { text(shape, result); }
                    }
                    _ => {}
                }
            }
            let mut labels = Vec::new();
            for shape in output.shapes { text(&shape.shape, &mut labels); }
            labels
        }
        let ok = rendered("1: private-1\nB: private-2", |slot| slot <= 1);
        assert_eq!(ok, ["Lines: 2", "Written speaker order: 1 → B"]);
        let absent = rendered("1: private-1\n\n3: private-2", |slot| slot < 2);
        assert_eq!(absent, ["Line 3: This speaker is not on stage. (3)"]);
        let invalid = rendered("1: private-1\nprivate-2", |_| panic!("invalid script cannot prepare a voice"));
        assert_eq!(invalid, ["Line 2: Start the line with a speaker such as 1:, 2:, or 3:."]);
        assert!([ok, absent, invalid].into_iter().flatten().all(|label| !label.contains("private-")));
    }

    #[test]
    fn v0312_empty_physical_lines_count_for_localized_errors() {
        let draft = "1: 有効\r\n\r\n　\r\n3: \r\n";
        let error = handwritten_check(draft, UiLanguage::Japanese, |_| panic!("no check on invalid parse")).unwrap_err();
        assert!(error.starts_with("4行目:"));
        let missing = handwritten_check("1: 一\r\n\r\n3: 三", UiLanguage::English, |slot| slot == 0)
            .unwrap_err();
        assert_eq!(missing, "Line 3: This speaker is not on stage. (3)");
    }

    #[test]
    fn v0313_quote_and_clock_colons_are_literal_and_bad_prefixes_are_rejected() {
        let script = "1: 「3:」は番号の表記、12:30は時刻。\nC2：『A:』と書く。";
        let queue = parse(script).ok().unwrap();
        assert_eq!((queue[0].slot, queue[0].text.as_str()), (0, "「3:」は番号の表記、12:30は時刻。"));
        assert_eq!((queue[1].slot, queue[1].text.as_str()), (3, "『A:』と書く。"));
        for malformed in ["「3:」とあります。", "12時30分: メモ", "1: 「引用はまだ終わらない\n3: これは新しい話者にしない」"] {
            assert!(parse(malformed).is_err(), "{malformed}");
        }
    }

    #[test]
    fn v0314_blank_only_produces_no_turns_and_cannot_replace_prior_queue() {
        let old = parse("B: 前の台詞").ok().unwrap();
        let settings = AppSettings::default();
        let cast = cast_stage::Stage::default();
        for script in ["", " ", "　", "\r\n\n　\t"] {
            let error = handwritten_check(script, UiLanguage::English, |_| panic!("blank script has no roles"))
                .unwrap_err();
            assert_eq!(error, "Enter a script.");
            assert!(prepare_script(script, &settings, &cast).is_err());
            assert_eq!((old[0].slot, old[0].text.as_str()), (1, "前の台詞"));
        }
    }
}

#[test]
fn v0315_role_row_edit_changes_only_selected_payload_and_preserves_source() {
    let original = "A: 最初\r\n\r\nB：  同じ名の役  \r\n2: 三番目\r\n";
    let mut draft = RowDraft::capture(original).ok().unwrap();
    draft.rows[1].1.text = "変えた文".to_owned();
    let applied = draft.apply(original).unwrap();
    assert_eq!(applied, "A: 最初\r\n\r\nB：  変えた文  \r\n2: 三番目\r\n");
    assert_eq!(draft.original, original);
    assert_eq!(parse(&applied).ok().unwrap().iter().map(|t| t.slot).collect::<Vec<_>>(), [0, 1, 2]);
    assert!(draft.apply("1: 別の入力").is_none());
    draft.rows[1].1.text = "文字\n3: 別の役".to_owned();
    assert!(draft.apply(original).is_none());
}

#[test]
fn v0334_script_preflight_reports_physical_lines_and_leaves_clean_script_without_warnings() {
    let lookup = |slot| match slot { 0 => Some(false), 1 => Some(true), _ => None };
    assert!(script_preflight("1: 正常です。", UiLanguage::English, lookup).is_empty());
    let findings = script_preflight("1: OK\r\n\r\nB: muted\n3: missing\n1: （ト書き）\nBAD", UiLanguage::English, lookup);
    assert_eq!(findings, [
        "Line 3: The speaker is muted.",
        "Line 4: The speaker is unassigned.",
        "Line 5: A speaking line contains a control character or stage direction.",
        "Line 6: Start the line with a speaker such as 1:, 2:, or 3:.",
    ]);
    assert_eq!(script_preflight("　\n", UiLanguage::English, |_| panic!("blank draft has no slots")),
        ["Enter a script."]);
}
