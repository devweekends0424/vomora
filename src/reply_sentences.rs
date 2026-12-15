//! Sentence counting for the reply-length guard.
fn ordered_list_body(line: &str) -> Option<&str> {
    let trimmed = line.trim_start_matches([' ', '\t']);
    let marker_len = trimmed.bytes().take_while(u8::is_ascii_digit).count();
    if !(1..=9).contains(&marker_len) {
        return None;
    }
    let after = trimmed[marker_len..].strip_prefix(['.', ')'])?;
    after
        .starts_with([' ', '\t'])
        .then(|| after.trim_start_matches([' ', '\t']))
}

pub(crate) fn count(body: &str) -> usize {
    let mut count = 0;
    let mut has_text = false;
    for line in body.split_inclusive('\n') {
        let text = if let Some(item) = ordered_list_body(line) {
            // The list marker is not a sentence, but an item without terminal
            // punctuation still ends before a new item starts.
            count += usize::from(has_text);
            has_text = false;
            item
        } else {
            line
        };
        let mut chars = text.chars().peekable();
        while let Some(character) = chars.next() {
            if matches!(character, '。' | '！' | '？' | '!' | '?')
                || (character == '.' && chars.peek().is_none_or(|next| next.is_whitespace()))
            {
                count += usize::from(has_text);
                has_text = false;
            } else if !character.is_whitespace() && !"」』”’\"".contains(character) {
                has_text = true;
            }
        }
    }
    count + usize::from(has_text)
}

#[cfg(test)]
mod tests {
    use super::count;

    #[test]
    fn japanese_audio_checklist_is_three_sentences_not_six() {
        assert_eq!(
            count(
                "1. マイク入力を確認します。\n2. テスト音声を再生します。\n3. 音量を調整します。"
            ),
            3
        );
    }

    #[test]
    fn indented_numbered_items_count_their_body_without_punctuation() {
        assert_eq!(count("  1) First\n  2) Second\n  3. Third"), 3);
        assert_eq!(count("1. Test! Again?\n2. Done."), 3);
    }

    #[test]
    fn non_marker_numbers_and_wrapped_prose_keep_existing_meaning() {
        assert_eq!(
            count("3.14 is pi.\nNext line wraps\nwithout a boundary。"),
            2
        );
        assert_eq!(count("3.14。数字は文に残ります。"), 2);
        assert_eq!(count("「一文です。」\n\n"), 1);
        assert_eq!(count(""), 0);
    }
}
