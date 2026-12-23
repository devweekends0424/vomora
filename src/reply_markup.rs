//! Parse app controls without treating Markdown code or quotations as controls.
use super::FaceExpression;

// Return the byte length of a code or quotation span at a valid character boundary.
// An unfinished span is protected up to the end, as in an unfinished code sample.
fn literal_span(text: &str, at: usize) -> Option<usize> {
    let tail = &text[at..];
    let first = tail.chars().next()?;
    let at_line_start = || {
        text[..at]
            .bytes()
            .rev()
            .take(4)
            .find(|&byte| byte != b' ')
            .map_or(at <= 3, |byte| byte == b'\n')
    };
    if first == '>' && at_line_start() {
        return Some(tail.find('\n').unwrap_or(tail.len()));
    }
    if matches!(first, '`' | '~') {
        let width = tail.chars().take_while(|&c| c == first).count();
        let fence = width >= 3 && at_line_start();
        if fence {
            let mut offset = 0;
            for line in tail.split_inclusive('\n') {
                if offset != 0 {
                    let trimmed = line.trim_start_matches(' ');
                    let span = trimmed.chars().take_while(|&c| c == first).count();
                    if line.len() - trimmed.len() <= 3
                        && span >= width
                        && trimmed[span..].trim().is_empty()
                    {
                        return Some(offset + line.len());
                    }
                }
                offset += line.len();
            }
            return Some(tail.len());
        }
        if first == '`' {
            let mut remaining = &tail[width..];
            while let Some(index) = remaining.find('`') {
                let run = remaining[index..]
                    .bytes()
                    .take_while(|&b| b == b'`')
                    .count();
                remaining = &remaining[index + run..];
                if run == width {
                    return Some(tail.len() - remaining.len());
                }
            }
            return Some(tail.len());
        }
    }

    // Apostrophes in ordinary words are not opening quotation marks.
    let close = match first {
        '「' => '」',
        '『' => '』',
        '“' => '”',
        '‘' => '’',
        '"' => '"',
        '\'' if !text[..at]
            .chars()
            .next_back()
            .is_some_and(char::is_alphanumeric) =>
        {
            '\''
        }
        _ => return None,
    };
    let mut escaped = false;
    let mut depth = 1;
    for (offset, ch) in tail.char_indices().skip(1) {
        if !escaped {
            if ch == close {
                depth -= 1;
                if depth == 0 {
                    return Some(offset + ch.len_utf8());
                }
            } else if close != first && ch == first {
                depth += 1;
            }
        }
        escaped = ch == '\\' && !escaped;
    }
    Some(tail.len())
}

fn escaped_at(text: &str, at: usize) -> bool {
    matches!(
        text.as_bytes().get(at).copied(),
        Some(b'<' | b'`' | b'~' | b'"' | b'\'' | 0xe2 | 0xe3)
    ) && text[..at].bytes().rev().take_while(|&b| b == b'\\').count() % 2 == 1
}

const THINK_OPEN: &str = "<think>";
const THINK_CLOSE: &str = "</think>";

pub(super) fn without_think(text: &str) -> String {
    let mut body = String::with_capacity(text.len());
    let mut at = 0;
    let mut hidden = 0usize;
    while at < text.len() {
        let tail = &text[at..];
        if hidden == 0
            && !escaped_at(text, at)
            && let Some(len) = literal_span(text, at)
        {
            body.push_str(&tail[..len]);
            at += len;
        } else if !escaped_at(text, at) && tail.starts_with(THINK_OPEN) {
            hidden += 1;
            at += THINK_OPEN.len();
        } else if !escaped_at(text, at) && tail.starts_with(THINK_CLOSE) {
            hidden = hidden.saturating_sub(1);
            at += THINK_CLOSE.len();
        } else if hidden == 0
            && !escaped_at(text, at)
            && (tail.starts_with("<t") || tail.starts_with("</t"))
            && (THINK_OPEN.starts_with(tail) || THINK_CLOSE.starts_with(tail))
        {
            break;
        } else {
            let ch = tail.chars().next().expect("nonempty tail");
            if hidden == 0 {
                body.push(ch);
            }
            at += ch.len_utf8();
        }
    }
    body
}

fn expression_control(tail: &str) -> Option<(usize, Option<FaceExpression>)> {
    const OPEN: &str = "<expression>";
    const CLOSE: &str = "</expression>";
    if let Some(inner) = tail.strip_prefix(OPEN) {
        let (value, _) = inner.split_once(CLOSE)?;
        // Only a simple mood value is control syntax; never swallow embedded markup or code.
        let mood = value.trim();
        if mood.is_empty()
            || !mood
                .bytes()
                .all(|b| b.is_ascii_alphabetic() || b == b'-' || b == b'_')
        {
            return None;
        }
        return Some((
            OPEN.len() + value.len() + CLOSE.len(),
            FaceExpression::from_llm_tag(mood),
        ));
    }
    let word = tail.strip_prefix('<')?;
    let end = word.bytes().take_while(u8::is_ascii_alphabetic).count();
    if word.as_bytes().get(end) != Some(&b'>') {
        return None;
    }
    Some((end + 2, Some(FaceExpression::from_llm_tag(&word[..end])?)))
}

pub(super) fn split_expression(text: &str) -> (String, Option<FaceExpression>) {
    let mut at = 0;
    let mut suffix_start = None;
    let mut selected = None;
    while at < text.len() {
        let tail = &text[at..];
        let ch = tail.chars().next().expect("nonempty tail");
        if ch.is_whitespace() {
            at += ch.len_utf8();
            continue;
        }
        if !escaped_at(text, at)
            && ch == '<'
            && let Some((len, mood)) = expression_control(tail)
        {
            suffix_start.get_or_insert(at);
            selected = mood.or(selected);
            at += len;
        } else {
            suffix_start = None;
            selected = None;
            // Retain the whole literal span regardless of any tags inside it.
            at += if escaped_at(text, at) {
                ch.len_utf8()
            } else {
                literal_span(text, at).unwrap_or(ch.len_utf8())
            };
        }
    }
    if let Some(start) = suffix_start {
        (text[..start].trim_end().to_owned(), selected)
    } else {
        (text.to_owned(), None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn v0302_preserves_inline_fenced_and_quoted_literals() {
        let body = "  x  y\n\n`<happy>`\n```xml\n<expression>sad</expression>\n```\n「<neutral>」、\"<angry>\"";
        assert_eq!(split_expression(body), (body.to_owned(), None));
        let reply = format!("{body}\n<expression>happy</expression>");
        assert_eq!(
            split_expression(&reply),
            (body.to_owned(), Some(FaceExpression::Happy))
        );
        let unclosed = "~~~xml\n<expression>sad</expression>";
        assert_eq!(split_expression(unclosed), (unclosed.to_owned(), None));
        assert_eq!(
            split_expression("> <happy>"),
            ("> <happy>".to_owned(), None)
        );
        let markdown_quote = "> <happy>\n\n<sad>";
        assert_eq!(
            split_expression(markdown_quote),
            ("> <happy>".to_owned(), Some(FaceExpression::Sad))
        );
        let escaped = r"literal \<happy>";
        assert_eq!(split_expression(escaped), (escaped.to_owned(), None));
    }

    #[test]
    fn v0303_last_valid_trailing_expression_wins_and_invalid_is_not_body() {
        let text = "ok\n<expression>happy</expression>\n<expression>unknown</expression>\n<sad>\n<expression>invalid</expression>";
        assert_eq!(
            split_expression(text),
            ("ok".to_owned(), Some(FaceExpression::Sad))
        );
        assert_eq!(
            split_expression("ok\n<expression>unknown</expression>"),
            ("ok".to_owned(), None)
        );
        assert_eq!(
            split_expression("<neutral>"),
            (String::new(), Some(FaceExpression::Neutral))
        );
    }

    #[test]
    fn v0304_removes_complete_nested_and_incomplete_reasoning_outside_literals() {
        assert_eq!(
            without_think("<think>hidden<think>x</think>y</think>回答。"),
            "回答。"
        );
        assert_eq!(without_think("回答。<think>no close"), "回答。");
        assert_eq!(without_think("回答。<thi"), "回答。");
        assert_eq!(without_think("回答。<t"), "回答。");
        assert_eq!(without_think("x < y"), "x < y");
        let literal = "`<think>例</think>`、『<think>』";
        assert_eq!(without_think(literal), literal);
    }
}
