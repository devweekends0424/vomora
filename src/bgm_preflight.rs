//! Explicit, bounded file-level check. No output stream or system mixer.
use crate::wav_audio::{decode_sample_le, parse_wav_layout};
use std::{fs::OpenOptions, io::Read, path::Path, sync::atomic::AtomicBool};

const MAX_BYTES: usize = 8 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Estimate {
    Measured(f64),
    Unsupported,
    OverLimit,
    Unavailable,
}

pub(super) fn estimate_label(value:Option<Estimate>, pending:bool, language:crate::UiLanguage)->String {
    let t=|ja,en| language.text(ja,en);
    match value {
        Some(Estimate::Measured(rms)) => format!("{}: {:.4}% ({})",t("音源の平均レベル（RMS）","Source RMS"),
            rms*100.0,t("実際の出力音量ではありません","not speaker volume")),
        Some(Estimate::Unsupported) => t("音源レベル: 未計測（WAVのみ対応）","Source level: not measured (WAV only)").into(),
        Some(Estimate::OverLimit) => t("音源レベル: 未計測（WAVの上限は8 MiB）","Source level: not measured (8 MiB WAV limit)").into(),
        Some(Estimate::Unavailable) => t("音源レベル: 未計測（ファイルなし・読取不可、または非対応のWAV）",
            "Source level: not measured (missing, unreadable, or unsupported WAV)").into(),
        None if pending => t("音源レベル: 計測中（再生しません）","Source level: measuring without playback").into(),
        None => t("音源レベル: 未計測","Source level: not measured").into(),
    }
}

pub(super) fn measure(path: &Path) -> Estimate {
    if !path.extension().and_then(|x| x.to_str()).is_some_and(|x| x.eq_ignore_ascii_case("wav")) {
        return Estimate::Unsupported;
    }
    let mut options = OpenOptions::new();
    options.read(true);
    // Do not block on a named pipe if a path was replaced after selection.
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NONBLOCK);
    }
    let Ok(file) = options.open(path) else { return Estimate::Unavailable };
    let Ok(meta) = file.metadata() else { return Estimate::Unavailable };
    if !meta.is_file() { return Estimate::Unavailable; }
    if meta.len() > MAX_BYTES as u64 { return Estimate::OverLimit; }
    let mut bytes = Vec::new();
    if file.take(MAX_BYTES as u64 + 1).read_to_end(&mut bytes).is_err() {
        return Estimate::Unavailable;
    }
    if bytes.len() > MAX_BYTES { return Estimate::OverLimit; }
    measure_bytes(&bytes)
}

fn measure_bytes(bytes: &[u8]) -> Estimate {
    let Ok(layout) = parse_wav_layout(bytes, &AtomicBool::new(false)) else {
        return Estimate::Unavailable;
    };
    let count = layout.frames * layout.channels;
    let mut energy = 0.0;
    let end = layout.start + count * layout.bytes_per_sample;
    for item in bytes[layout.start..end].chunks_exact(layout.bytes_per_sample) {
        let Some(sample) = decode_sample_le(item, layout.format, layout.bits) else {
            return Estimate::Unavailable;
        };
        energy += sample * sample;
    }
    Estimate::Measured((energy / count as f64).sqrt())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mono_fixture(samples: &[i16]) -> Vec<u8> {
        let size = samples.len() as u32 * 2;
        let mut wav = b"RIFF".to_vec();
        wav.extend((size + 36).to_le_bytes());
        wav.extend(b"WAVEfmt ");
        wav.extend(16u32.to_le_bytes());
        wav.extend(1u16.to_le_bytes());
        wav.extend(1u16.to_le_bytes());
        wav.extend(8_000u32.to_le_bytes());
        wav.extend(16_000u32.to_le_bytes());
        wav.extend(2u16.to_le_bytes());
        wav.extend(16u16.to_le_bytes());
        wav.extend(b"data");
        wav.extend(size.to_le_bytes());
        for sample in samples { wav.extend(sample.to_le_bytes()); }
        wav
    }

    #[test]
    fn bgm_preflight_measures_quiet_loud_and_real_zero_separately() {
        assert_eq!(measure_bytes(&mono_fixture(&[0, 0])), Estimate::Measured(0.0));
        assert_eq!(measure_bytes(&mono_fixture(&[8192, -8192])), Estimate::Measured(0.25));
        assert_eq!(measure_bytes(&mono_fixture(&[-16384, 16384])), Estimate::Measured(0.5));
        assert_eq!(measure_bytes(&mono_fixture(&[])), Estimate::Unavailable);
        assert_eq!(measure_bytes(&mono_fixture(&[8192])[..44]), Estimate::Unavailable);
    }

    #[test]
    fn reconcile_v0115_preplay_preview_displays_quiet_loud_zero_and_not_measured_distinctly() {
        let label=|samples| estimate_label(Some(measure_bytes(&mono_fixture(samples))),false,crate::UiLanguage::English);
        assert!(label(&[8192,-8192]).contains("25.0000%"));
        assert!(label(&[16384,-16384]).contains("50.0000%"));
        assert!(label(&[0,0]).contains("0.0000%"));
        for result in [None,Some(Estimate::Unavailable),Some(Estimate::Unsupported),Some(Estimate::OverLimit)] {
            let text=estimate_label(result,false,crate::UiLanguage::English);
            assert!(text.contains("not measured") && !text.contains('%'));
        }
    }

    #[test]
    fn bgm_preflight_explicit_read_accepts_wav_but_not_oversized_or_missing_sources() {
        let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("vomora-bgm-preflight-{}-{stamp}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let wav = dir.join("fixture.WAV");
        assert_eq!(measure(&wav), Estimate::Unavailable);
        assert_eq!(measure(&dir.join("skipped.mp3")), Estimate::Unsupported);
        std::fs::write(&wav, mono_fixture(&[8192])).unwrap();
        assert_eq!(measure(&wav), Estimate::Measured(0.25));
        OpenOptions::new().write(true).open(&wav).unwrap().set_len(MAX_BYTES as u64 + 1).unwrap();
        assert_eq!(measure(&wav), Estimate::OverLimit);
        assert_eq!(measure(&dir), Estimate::Unsupported);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
