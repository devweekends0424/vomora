//! Typed reply-language preference; a preference is not proof of a reply's language.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Language { Japanese, English, Other }

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Decision {
    User(Language),
    Profile(Language),
    JapaneseDefault,
}

impl Decision {
    pub(super) fn is_non_japanese(self) -> bool {
        matches!(self, Self::User(Language::English | Language::Other) | Self::Profile(Language::English | Language::Other))
    }
}

const LANGUAGES: &[(&str, &str, Language)] = &[
    ("japanese", "日本語", Language::Japanese),
    ("english", "英語", Language::English),
    ("french", "フランス語", Language::Other),
    ("german", "ドイツ語", Language::Other),
    ("spanish", "スペイン語", Language::Other),
    ("italian", "イタリア語", Language::Other),
    ("chinese", "中国語", Language::Other),
    ("mandarin", "普通話", Language::Other),
    ("korean", "韓国語", Language::Other),
    ("portuguese", "ポルトガル語", Language::Other),
    ("russian", "ロシア語", Language::Other),
    ("arabic", "アラビア語", Language::Other),
    ("hindi", "ヒンディー語", Language::Other),
];

fn quoted_spans(text: &str) -> Vec<(usize, usize, &str)> {
    const MAX_SPANS: usize = 128;
    let mut spans = Vec::new();
    let mut cursor = 0;
    while cursor < text.len() && spans.len() < MAX_SPANS {
        let Some((offset, open)) = text[cursor..].char_indices().next() else { break; };
        let start = cursor + offset;
        let next = start + open.len_utf8();
        let close = match open {
            '「' => Some('」'), '『' => Some('』'), '“' => Some('”'), '‘' => Some('’'),
            '"' => Some('"'), '\'' if !text[..start].chars().next_back().is_some_and(char::is_alphanumeric)
                => Some('\''),
            c if c == char::from(96) => Some(c),
            _ => None,
        };
        let Some(close) = close else { cursor = next; continue; };
        let line = text[next..].split_once('\n').map_or(&text[next..], |(line, _)| line);
        if let Some(at) = line.find(close) {
            let closing = next + at;
            cursor = closing + close.len_utf8();
            spans.push((start, cursor, &text[next..closing]));
        } else {
            cursor = next;
        }
    }
    spans
}

fn without_spans(text: &str, selected: impl Fn(&str) -> bool) -> String {
    let mut clean = String::with_capacity(text.len());
    let mut cursor = 0;
    for (start, end, body) in quoted_spans(text) {
        if selected(body) {
            clean.push_str(&text[cursor..start]);
            clean.push(' ');
            cursor = end;
        }
    }
    clean.push_str(&text[cursor..]);
    clean
}

/// Do not edit text sent to history or speech. This only removes short,
/// clearly delimited Latin quotations from the language-check input.
pub(super) fn for_japanese_evaluation(text: &str) -> String {
    without_spans(text, |quote| {
        quote.chars().count() <= 80
            && quote.chars().any(|ch| ch.is_ascii_alphabetic())
            && !super::contains_japanese_script(quote)
    })
}

pub(super) fn explicit(text: &str) -> Option<Language> {
    let text = without_spans(text, |_| true).to_lowercase();
    let mut latest = None;
    for &(en, ja, language) in LANGUAGES {
        for phrase in [format!("in {en}"), format!("{ja}で")] {
            for (at, _) in text.match_indices(&phrase) {
                let before = text[..at].trim_end();
                let after = &text[at + phrase.len()..];
                if phrase.starts_with("in ") {
                    if text[..at].chars().next_back().is_some_and(char::is_alphanumeric)
                        || after.chars().next().is_some_and(char::is_alphanumeric)
                        || before.split_whitespace().next_back().is_some_and(|last| matches!(last, "not" | "never"))
                        || after.starts_with(" is ") || after.starts_with(" means ")
                    { continue; }
                } else if ["はなく", "なく", "は答えない", "答えない", "書かず", "は書かない", "書かない", "の表現"]
                    .iter().any(|suffix| after.starts_with(suffix))
                {
                    continue;
                }
                if latest.is_none_or(|(prior, _)| at > prior) {
                    latest = Some((at, language));
                }
            }
        }
    }
    latest.map(|(_, language)| language)
}

pub(super) fn choose(user: &str, profile: &str) -> Decision {
    explicit(user).map(Decision::User)
        .or_else(|| explicit(profile).map(Decision::Profile))
        .unwrap_or(Decision::JapaneseDefault)
}

pub(super) fn clearly_not_english(text: &str) -> bool {
    let unquoted = without_spans(text, |_| true);
    let latin = unquoted.chars().filter(char::is_ascii_alphabetic).count();
    let japanese = unquoted.chars().filter(|&ch| matches!(ch as u32, 0x3040..=0x30FF | 0x3400..=0x9FFF)).count();
    japanese > 0 && (latin < 3 || japanese > latin)
}

#[test]
fn reply_format_fixture_explicit_user_language_beats_profile_and_ignores_quotes() {
    use Decision::*;
    use Language::*;
    for (user, profile, want) in [
        ("普通に答えて", "", JapaneseDefault),
        ("How are you?", "", JapaneseDefault),
        ("Reply in English", "日本語で答えてください", User(English)),
        ("日本語で答えて。", "Always reply in English", User(Japanese)),
        ("短く説明して。", "Reply in French.", Profile(Other)),
        ("英語ではなく日本語で答えて", "", User(Japanese)),
        ("Answer in Japanese, not in English.", "Reply in Spanish.", User(Japanese)),
        ("Explain \"reply in English\".", "", JapaneseDefault),
        ("「英語で答えて」と書いてあります。説明して。", "", JapaneseDefault),
        ("初案は英語で、最終版は日本語で答えて。", "", User(Japanese)),
        ("Answer in German.", "", User(Other)),
    ] {
        assert_eq!(choose(user, profile), want, "{user}");
    }
}
