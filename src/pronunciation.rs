//! Bounded, non-recursive literal reading overrides for local dialogue TTS.
use std::borrow::Cow;

pub(super) const MAX_EDIT_CHARS: usize = 672;
const MAX_RULES: usize = 12;
const MAX_OUTPUT_CHARS: usize = 512;

#[derive(Default)]
pub(super) struct Pronunciation {
    rules: Vec<(String, String)>,
}

impl Pronunciation {
    pub(super) fn parse(source: &str) -> Result<Self, usize> {
        if source.chars().take(MAX_EDIT_CHARS + 1).count() > MAX_EDIT_CHARS {
            return Err(0);
        }
        let mut rules = Vec::new();
        for (line_index, line) in source.lines().enumerate() {
            let line = line.trim();
            if line.is_empty() {
                continue;
            }
            let line_number = line_index + 1;
            let (term, reading) = line.split_once('=').ok_or(line_number)?;
            let (term, reading) = (term.trim(), reading.trim());
            if rules.len() >= MAX_RULES
                || term.is_empty()
                || term.chars().count() > 20
                || !term.chars().all(valid_term)
                || reading.is_empty()
                || reading.chars().count() > 32
                || !reading.chars().all(valid_reading)
                || rules.iter().any(|(previous, _)| previous == term)
            {
                return Err(line_number);
            }
            rules.push((term.to_owned(), reading.to_owned()));
        }
        // A longer literal matches first (for example 東京駅 before 東京).
        rules.sort_unstable_by_key(|(term, _)| std::cmp::Reverse(term.len()));
        Ok(Self { rules })
    }

    pub(super) fn render<'a>(&self, text: &'a str) -> Result<Cow<'a, str>, ()> {
        if self.rules.is_empty() {
            return Ok(Cow::Borrowed(text));
        }
        let mut result = String::new();
        let mut pos = 0;
        let mut char_count = 0;
        let mut changed = false;
        while pos < text.len() {
            let remaining = &text[pos..];
            let previous = text[..pos].chars().next_back();
            if let Some((term, reading)) = self.rules.iter().find(|(term, _)| {
                if let Some(after) = remaining.strip_prefix(term) {
                    (!ascii_word(term.chars().next()) || !ascii_word(previous))
                        && (!ascii_word(term.chars().next_back())
                            || !ascii_word(after.chars().next()))
                } else {
                    false
                }
            }) {
                result.push_str(reading);
                char_count += reading.chars().count();
                pos += term.len();
                changed = true;
            } else {
                let c = remaining
                    .chars()
                    .next()
                    .expect("byte offset is a character boundary");
                result.push(c);
                char_count += 1;
                pos += c.len_utf8();
            }
            if char_count > MAX_OUTPUT_CHARS {
                return Err(());
            }
        }
        Ok(if changed {
            Cow::Owned(result)
        } else {
            Cow::Borrowed(text)
        })
    }
}

fn valid_term(c: char) -> bool {
    c.is_alphanumeric() || matches!(c, ' ' | '_' | '-' | '.' | '・' | 'ー' | '々')
}

fn valid_reading(c: char) -> bool {
    matches!(c, 'ぁ'..='ゖ' | 'ァ'..='ヺ' | 'ー' | '・' | ' ' | '、' | '。')
}

fn ascii_word(c: Option<char>) -> bool {
    c.is_some_and(|c| c.is_ascii_alphanumeric() || c == '_')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replacements_are_role_isolated_longest_match_nonrecursive_and_tts_only() {
        let yuki =
            Pronunciation::parse("東京=とうきょう\n東京駅=とうきょうえき\nとうきょう=べつのよみ")
                .unwrap();
        let sora = Pronunciation::parse("東京=トウキョウ").unwrap();
        let subtitle = "東京駅から東京へ";
        assert_eq!(
            yuki.render(subtitle).unwrap(),
            "とうきょうえきからとうきょうへ"
        );
        assert_eq!(
            sora.render(subtitle).unwrap(),
            "トウキョウ駅からトウキョウへ"
        );
        assert_eq!(subtitle, "東京駅から東京へ");
        assert_eq!(Pronunciation::default().render(subtitle).unwrap(), subtitle);
    }

    #[test]
    fn protects_ascii_word_boundaries_and_rejects_invalid_markup_or_duplicates() {
        let dictionary = Pronunciation::parse("OS=オーエス").unwrap();
        assert_eq!(
            dictionary.render("POST OS・OS10 OS。").unwrap(),
            "POST オーエス・OS10 オーエス。"
        );
        assert!(Pronunciation::parse("OS=[[rate 700]]").is_err());
        assert!(Pronunciation::parse("OS=オーエス\nOS=おーえす").is_err());
        assert!(Pronunciation::parse("OS=オー\\tエス").is_err());
        assert!(Pronunciation::parse("OS-1=").is_err());
    }

    #[test]
    fn output_budget_fails_without_partial_results() {
        let dictionary = Pronunciation::parse(&format!("灯={}", "あ".repeat(32))).unwrap();
        assert_eq!(
            dictionary.render(&"灯".repeat(16)).unwrap().chars().count(),
            512
        );
        assert!(dictionary.render(&"灯".repeat(17)).is_err());
    }
}
