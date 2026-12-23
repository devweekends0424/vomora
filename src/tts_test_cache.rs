//! Process-local cache for exactly one built-in, explicitly clicked voice test.
//! No conversation, free-form sample text, device IDs, or server routes are cached.
#[cfg(any(target_os = "macos", test))]
use std::{
    collections::VecDeque,
    sync::Arc,
    time::{Duration, Instant},
};

pub(super) const FIXED_SAMPLE: &str = "日本語の読み上げを確認しています。";
const ENGLISH_SAMPLE: &str = "This is a short test of the English voice.";

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash)]
pub(super) enum PreviewLanguage {
    #[default]
    Japanese,
    English,
}

#[cfg(any(target_os = "macos", test))]
const MAX_ENTRIES: usize = 4;
#[cfg(any(target_os = "macos", test))]
const MAX_ENTRY_BYTES: usize = 1024 * 1024;
#[cfg(any(target_os = "macos", test))]
const MAX_TOTAL_BYTES: usize = 2 * 1024 * 1024;
#[cfg(any(target_os = "macos", test))]
const TTL: Duration = Duration::from_secs(600);

pub(super) enum SpeechText {
    Ordinary(String),
    ManualVoiceCheck,
    ManualEnglishVoiceCheck,
    ManualVoiceCheckWithReading(String),
}

impl SpeechText {
    pub(super) fn as_str(&self) -> &str {
        match self {
            Self::Ordinary(text) => text,
            Self::ManualVoiceCheck => FIXED_SAMPLE,
            Self::ManualEnglishVoiceCheck => ENGLISH_SAMPLE,
            Self::ManualVoiceCheckWithReading(text) => text,
        }
    }

    pub(super) fn manual_sample(readings: &str, language: PreviewLanguage) -> Result<Self, usize> {
        if language == PreviewLanguage::English { return Ok(Self::ManualEnglishVoiceCheck); }
        let rules = super::pronunciation::Pronunciation::parse(readings)?;
        match rules.render(FIXED_SAMPLE).map_err(|()| 0usize)? {
            std::borrow::Cow::Borrowed(_) => Ok(Self::ManualVoiceCheck),
            std::borrow::Cow::Owned(text) => Ok(Self::ManualVoiceCheckWithReading(text)),
        }
    }

    #[cfg(any(target_os = "macos", test))]
    pub(super) fn cache_allowed(&self, macos_builtin_voice: bool) -> bool {
        macos_builtin_voice && matches!(self, Self::ManualVoiceCheck | Self::ManualEnglishVoiceCheck | Self::ManualVoiceCheckWithReading(_))
    }
}

#[cfg(any(target_os = "macos", test))]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct VoiceKey {
    pub(super) voice: String,
    pub(super) spoken_sample: String,
    pub(super) rate_wpm: u32,
    pub(super) pitch: u32,
    pub(super) sample_rate_hz: u32,
}

#[cfg(any(target_os = "macos", test))]
struct Entry {
    key: VoiceKey,
    wav: Arc<[u8]>,
    born: Instant,
}

#[cfg(any(target_os = "macos", test))]
#[derive(Default)]
pub(super) struct TestCache {
    entries: VecDeque<Entry>,
    generation: u64,
}

#[cfg(any(target_os = "macos", test))]
impl TestCache {
    fn expire(&mut self, now: Instant) {
        self.entries
            .retain(|entry| now.saturating_duration_since(entry.born) < TTL);
    }

    pub(super) fn get(&mut self, key: &VoiceKey, now: Instant) -> Option<Arc<[u8]>> {
        self.expire(now);
        let index = self.entries.iter().position(|entry| entry.key == *key)?;
        let entry = self.entries.remove(index)?;
        let wav = entry.wav.clone();
        self.entries.push_back(entry);
        Some(wav)
    }

    pub(super) fn generation(&self) -> u64 { self.generation }

    pub(super) fn clear(&mut self) {
        self.entries.clear();
        self.generation = self.generation.wrapping_add(1);
    }

    pub(super) fn put_if_current(&mut self, generation: u64, key: VoiceKey, wav: &[u8], now: Instant) {
        if generation == self.generation { self.put(key, wav, now); }
    }

    fn put(&mut self, key: VoiceKey, wav: &[u8], now: Instant) {
        self.expire(now);
        if wav.is_empty() || wav.len() > MAX_ENTRY_BYTES {
            return;
        }
        self.entries.retain(|entry| entry.key != key);
        while self.entries.len() >= MAX_ENTRIES
            || self
                .entries
                .iter()
                .map(|entry| entry.wav.len())
                .sum::<usize>()
                + wav.len()
                > MAX_TOTAL_BYTES
        {
            self.entries.pop_front();
        }
        self.entries.push_back(Entry {
            key,
            wav: Arc::from(wav),
            born: now,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(pitch: u32) -> VoiceKey {
        VoiceKey {
            voice: "fixture".to_owned(),
            spoken_sample: FIXED_SAMPLE.to_owned(),
            rate_wpm: 180,
            pitch,
            sample_rate_hz: 24_000,
        }
    }

    #[test]
    fn even_identical_conversation_text_and_non_builtin_voice_are_not_cacheable() {
        let ordinary = SpeechText::Ordinary(FIXED_SAMPLE.to_owned());
        assert_eq!(ordinary.as_str(), SpeechText::ManualVoiceCheck.as_str());
        assert!(!ordinary.cache_allowed(true));
        assert!(!SpeechText::ManualVoiceCheck.cache_allowed(false));
        assert!(SpeechText::ManualVoiceCheck.cache_allowed(true));
    }

    #[test]
    fn size_bounds_and_lru_hold_under_different_fixture_keys() {
        let now = Instant::now();
        let mut cache = TestCache::default();
        let wav = vec![0x22; MAX_ENTRY_BYTES];
        cache.put(key(41), &wav, now);
        cache.put(key(42), &wav, now);
        assert_eq!(cache.get(&key(41), now).as_deref(), Some(wav.as_slice()));
        cache.put(key(43), &wav, now);
        assert!(cache.get(&key(42), now).is_none());
        assert!(cache.get(&key(41), now).is_some());
        assert!(cache.get(&key(43), now).is_some());
        cache.put(key(44), &vec![0; MAX_ENTRY_BYTES + 1], now);
        assert!(cache.get(&key(44), now).is_none());
        for i in 45..50 {
            cache.put(key(i), &[1], now);
        }
        assert_eq!(cache.entries.len(), MAX_ENTRIES);
        assert!(cache.get(&key(45), now).is_none());
    }

    #[test]
    fn parallel_readers_keep_their_snapshot_after_expiry_eviction_or_clear() {
        let now = Instant::now();
        let cache = Arc::new(std::sync::Mutex::new(TestCache::default()));
        cache.lock().unwrap().put(key(41), &[1, 2, 3], now);
        let reader = || {
            let cache = cache.clone();
            std::thread::spawn(move || cache.lock().unwrap().get(&key(41), now).unwrap())
        };
        let first = reader();
        let second = reader();
        let first = first.join().unwrap();
        let second = second.join().unwrap();
        assert!(Arc::ptr_eq(&first, &second));
        let mut cache = cache.lock().unwrap();
        assert!(cache.get(&key(41), now + TTL).is_none());
        cache.put(key(41), &[8], now + TTL);
        for i in 42..46 { cache.put(key(i), &[9], now + TTL); }
        assert!(cache.get(&key(41), now + TTL).is_none());
        let older_worker = cache.generation();
        cache.clear();
        cache.put_if_current(older_worker, key(41), &[77], now + TTL);
        assert!(cache.get(&key(41), now + TTL).is_none());
        let fresh_worker = cache.generation();
        cache.put_if_current(fresh_worker, key(41), &[88], now + TTL);
        assert_eq!(cache.get(&key(41), now + TTL).as_deref(), Some(&[88][..]));
        assert_eq!(&first[..], [1, 2, 3]);
    }

    #[test]
    fn japanese_and_english_voice_preview_have_distinct_cache_keys() {
        let ja = SpeechText::manual_sample("", PreviewLanguage::Japanese).unwrap();
        let en = SpeechText::manual_sample("ignored outside Japanese", PreviewLanguage::English).unwrap();
        assert_eq!(ja.as_str(), FIXED_SAMPLE);
        assert_eq!(en.as_str(), ENGLISH_SAMPLE);
        let now = Instant::now();
        let mut cache = TestCache::default();
        cache.put(VoiceKey { spoken_sample: ja.as_str().into(), ..key(41) }, &[1], now);
        assert!(cache.get(&VoiceKey { spoken_sample: en.as_str().into(), ..key(41) }, now).is_none());
    }

    #[test]
    fn effective_preview_readings_are_part_of_the_key_and_do_not_affect_ordinary_speech() {
        let before = SpeechText::manual_sample("日本語=かみ", PreviewLanguage::Japanese).unwrap();
        let after = SpeechText::manual_sample("日本語=しん", PreviewLanguage::Japanese).unwrap();
        assert!(before.as_str().starts_with("かみ"));
        assert!(after.as_str().starts_with("しん"));
        assert!(before.cache_allowed(true) && after.cache_allowed(true));
        assert!(!SpeechText::Ordinary(before.as_str().to_owned()).cache_allowed(true));
        assert!(!after.cache_allowed(false));
        let former = VoiceKey { spoken_sample: before.as_str().to_owned(), ..key(41) };
        let latter = VoiceKey { spoken_sample: after.as_str().to_owned(), ..key(41) };
        let now = Instant::now();
        let mut cache = TestCache::default();
        cache.put(former, &[1], now);
        assert!(cache.get(&latter, now).is_none());
    }

    #[test]
    fn hits_do_not_extend_expiry_and_different_voice_settings_miss() {
        let now = Instant::now();
        let mut cache = TestCache::default();
        cache.put(key(41), &[1], now);
        assert!(
            cache
                .get(&key(41), now + TTL - Duration::from_secs(1))
                .is_some()
        );
        assert!(cache.get(&key(41), now + TTL).is_none());
        cache.put(key(41), &[1], now + TTL);
        for other in [
            VoiceKey {
                voice: "other".into(),
                ..key(41)
            },
            VoiceKey {
                rate_wpm: 181,
                ..key(41)
            },
            VoiceKey {
                sample_rate_hz: 48_000,
                ..key(41)
            },
            key(42),
        ] {
            assert!(cache.get(&other, now + TTL).is_none());
        }
    }
}
