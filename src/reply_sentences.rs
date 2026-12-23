//! Sentence counting for the reply-length guard.
fn ordered_list_body(line: &str) -> Option<&str> {
    let digit = |ch: char| ch.is_ascii_digit() || ('０'..='９').contains(&ch);
    let trimmed = line.trim_start_matches([' ', '\t', '　']);
    let marker_len: usize = trimmed.chars().take_while(|&ch| digit(ch)).map(char::len_utf8).sum();
    if marker_len == 0 || trimmed[..marker_len].chars().count() > 9 { return None; }
    let mut rest = trimmed[marker_len..].chars();
    let marker = rest.next()?;
    let after = rest.as_str();
    let spaced = after.starts_with([' ', '\t', '　']);
    match marker {
        '.' | ')' if spaced => Some(after.trim_start_matches([' ', '\t', '　'])),
        '．' | '）' if spaced || after.chars().next().is_some_and(|ch| !digit(ch)) =>
            Some(after.trim_start_matches([' ', '\t', '　'])),
        _ => None,
    }
}

fn abbreviation_period(before: &str, after: &str) -> bool {
    let Some(next) = after.trim_start().chars().next() else { return false; };
    if !next.is_ascii_alphabetic() { return false; }
    let word: String = before.chars().rev().take_while(|ch| ch.is_ascii_alphabetic()).take(8)
        .collect::<Vec<_>>().into_iter().rev().collect::<String>().to_ascii_lowercase();
    matches!(word.as_str(), "dr" | "mr" | "mrs" | "ms" | "prof" | "sr" | "jr" | "st" | "gen" | "rep" | "sen")
}

fn ascii_url_len(input: &str) -> Option<usize> {
    let scheme = ["https://", "http://"]
        .into_iter()
        .find(|scheme| input.starts_with(scheme))?;
    let after = &input[scheme.len()..];
    let token = after
        .bytes()
        .take_while(|c| c.is_ascii_graphic() && !matches!(c, b'"' | b'<' | b'>' | 0x60))
        .count();
    if token == 0 {
        return None;
    }
    let token = &after[..token];
    // An attached closing quote/bracket or full stop is prose punctuation.
    // A question mark or exclamation point can still belong to a URL query.
    let token = token.trim_end_matches(|c| matches!(c, '.' | ')' | ']' | '}' | '\''));
    // URLs containing only trimmed punctuation are not URLs.
    (!token.is_empty()).then_some(scheme.len() + token.len())
}

fn emoji_decoration(c: char) -> bool {
    matches!(
        c as u32,
        0x1F000..=0x1FAFF | 0x2600..=0x27BF | 0x200D | 0xFE0E..=0xFE0F
    )
}

pub(crate) fn count(body: &str) -> usize {
    let mut count = 0;
    let mut has_text = false;
    let mut has_emoji = false;
    let mut item_has_sentence = false;
    for line in body.split_inclusive('\n') {
        let mut text = if let Some(item) = ordered_list_body(line) {
            // The list marker is not a sentence, but an item without terminal
            // punctuation still ends before a new item starts.
            count += usize::from(has_text || (has_emoji && !item_has_sentence));
            has_text = false;
            has_emoji = false;
            item_has_sentence = false;
            item
        } else {
            line
        };
        while !text.is_empty() {
            if let Some(bytes) = ascii_url_len(text) {
                has_text = true;
                text = &text[bytes..];
                continue;
            }
            let before = &line[..line.len() - text.len()];
            if text.starts_with("...") || text.starts_with(['…', '⋯']) {
                text = text.trim_start_matches(['.', '…', '⋯']);
                continue;
            }
            let mut chars = text.chars();
            let character = chars.next().expect("nonempty sentence remainder");
            text = chars.as_str();
            if matches!(character, '。' | '！' | '？' | '!' | '?')
                || (character == '.'
                    && !abbreviation_period(before, text)
                    && text
                        .chars()
                        .next()
                        .is_none_or(|next| next.is_whitespace() || "」』”’\"')]}）".contains(next)))
            {
                if has_text || (has_emoji && !item_has_sentence) {
                    count += 1;
                    item_has_sentence = true;
                }
                has_text = false;
                has_emoji = false;
            } else if emoji_decoration(character) {
                has_emoji = true;
            } else if !character.is_whitespace() && !"「」『』“”‘’\"'()[]{}（）".contains(character)
            {
                has_text = true;
            }
        }
    }
    count + usize::from(has_text || (has_emoji && !item_has_sentence))
}

fn pipe_row(line: &str) -> Option<Vec<&str>> {
    let line = line.trim();
    let mut pieces = Vec::new();
    let mut start = 0;
    let (mut escaped, mut in_code) = (false, false);
    for (index, ch) in line.char_indices() {
        if escaped { escaped = false; continue; }
        if ch == char::from(92) { escaped = true; continue; }
        if ch == char::from(96) { in_code = !in_code; continue; }
        if ch == '|' && !in_code {
            pieces.push(line[start..index].trim());
            start = index + 1;
        }
    }
    pieces.push(line[start..].trim());
    if line.starts_with('|') && pieces.first() == Some(&"") { pieces.remove(0); }
    if line.ends_with('|') && pieces.last() == Some(&"") { pieces.pop(); }
    (pieces.len() >= 2).then_some(pieces)
}

pub(super) fn omit_markdown_table_rows(text: &str) -> Option<String> {
    let lines: Vec<_> = text.lines().collect();
    let mut prose = Vec::new();
    let mut index = 0;
    let mut seen = false;
    let mut fence = None;
    while index < lines.len() {
        let trimmed = lines[index].trim_start();
        if let Some(marker) = [char::from(96), '~'].into_iter().find(|&ch| trimmed.chars().take_while(|&c| c == ch).count() >= 3) {
            if fence == Some(marker) { fence = None; }
            else if fence.is_none() { fence = Some(marker); }
            prose.push(lines[index]);
            index += 1;
            continue;
        }
        if fence.is_some() { prose.push(lines[index]); index += 1; continue; }
        let cols = pipe_row(lines[index]).map(|row| row.len());
        let table = cols.is_some_and(|n| lines.get(index + 1).and_then(|line| pipe_row(line)).is_some_and(|row| {
            row.len() == n && row.iter().all(|cell| {
                let dashes = cell.trim_matches(':');
                dashes.len() >= 3 && dashes.bytes().all(|ch| ch == b'-')
            })
        })) && cols.is_some_and(|n| lines.get(index + 2).and_then(|line| pipe_row(line)).is_some_and(|row| row.len() == n));
        if table {
            seen = true;
            index += 2;
            while index < lines.len() && pipe_row(lines[index]).is_some_and(|row| Some(row.len()) == cols) {
                index += 1;
            }
        } else {
            prose.push(lines[index]);
            index += 1;
        }
    }
    seen.then(|| prose.join("\n"))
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

    #[test]
    fn japanese_urls_decimals_brackets_and_honorifics_are_not_extra_boundaries() {
        assert_eq!(
            count("田中さん、v3.14（暫定版）はこちら https://example.invalid/a?x=y!z です。"),
            1
        );
        assert_eq!(
            count("参照：https://example.invalid/?x=1。次をご覧ください。"),
            2
        );
        assert_eq!(count("See https://example.invalid/search?q=x. Thanks."), 2);
        assert_eq!(count("（『やってみる』なら10.5です。）"), 1);
    }

    #[test]
    fn trailing_emoji_is_decoration_but_emoji_only_can_be_an_answer() {
        assert_eq!(count("田中様、了解です！😊"), 1);
        assert_eq!(count("どうぞ。👩‍💻 次はこちらです。✨"), 2);
        assert_eq!(count("😊"), 1);
        assert_eq!(count("1. 😊\n2. もう一文。"), 2);
        assert_eq!(count("1. はい！😊\n2. もう一文。"), 2);
        assert_eq!(count("1. はい。\n2. 😊"), 2);
    }
}

#[test]
fn reply_format_fixture_abbreviations_numbering_and_ellipses_are_not_false_boundaries() {
    for (body, want) in [
        ("Dr. Lee arrived. Class began.", 2),
        ("Please ask Prof. Aki. She is here.", 2),
        ("He left. Dr. Lee waited...", 2),
        ("たぶん……。次に進みます。", 2),
        ("少し… 待ってください。", 1),
        ("Wait... a little longer. Ready?", 2),
        ("１．初めます。\n２）続けます…\n３．終わります。", 3),
        ("１）初めます\n２）続けます\n３）終わります", 3),
        ("３．１４は値です。次へ。", 2),
        ("… ... …", 0),
    ] {
        assert_eq!(count(body), want, "{body}");
    }
}
