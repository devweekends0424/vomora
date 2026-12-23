//! Exact signed integer lists and bounded decimal/percentage observations.
pub(super) fn is_japanese_digit(character: char) -> bool {
    matches!(
        character,
        '零' | '〇' | '一' | '二' | '三' | '四' | '五' | '六' | '七' | '八' | '九' | '十' | '百'
    )
}

fn japanese_digit(character: char) -> Option<u32> {
    Some(match character {
        '一' => 1,
        '二' => 2,
        '三' => 3,
        '四' => 4,
        '五' => 5,
        '六' => 6,
        '七' => 7,
        '八' => 8,
        '九' => 9,
        _ => return None,
    })
}

pub(super) fn japanese_value(text: &str) -> Option<u32> {
    if matches!(text, "零" | "〇") {
        return Some(0);
    }
    let mut total = 0;
    let mut pending = None;
    let mut largest_next_unit = 1000;
    for character in text.chars() {
        if let Some(digit) = japanese_digit(character) {
            if pending.replace(digit).is_some() {
                return None;
            }
            continue;
        }
        let unit = match character {
            '十' => 10,
            '百' => 100,
            _ => return None,
        };
        if unit >= largest_next_unit {
            return None;
        }
        largest_next_unit = unit;
        total += pending.take().unwrap_or(1) * unit;
    }
    (!text.is_empty()).then_some(total + pending.unwrap_or(0))
}

pub(super) fn decimal_value(text: &str) -> Option<u32> {
    let mut value: u32 = 0;
    for character in text.chars() {
        let digit = match character {
            '０'..='９' => character as u32 - '０' as u32,
            '0'..='9' => character as u32 - '0' as u32,
            _ => return None,
        };
        value = value.checked_mul(10)?.checked_add(digit)?;
    }
    (!text.is_empty()).then_some(value)
}

fn is_digit(ch: char) -> bool {
    ch.is_ascii_digit() || ('０'..='９').contains(&ch)
}

pub(super) fn is_minus(ch: char) -> bool { matches!(ch, '-' | '−' | '－') }

pub(super) fn signed_integer(text: &str) -> Option<i32> {
    let (negative, digits) = if let Some(digits) = text.strip_prefix(['-', '−', '－']) {
        (true, digits)
    } else if let Some(digits) = text.strip_prefix(['+', '＋']) {
        (false, digits)
    } else { (false, text) };
    let value = decimal_value(digits).or_else(|| japanese_value(digits))?;
    i32::try_from(if negative { -(value as i64) } else { value as i64 }).ok()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum QuantityKind { Integer, Decimal, Percent }

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Unit { Plain, Seconds, Percent }

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Quantity {
    pub(super) kind: QuantityKind,
    mantissa: i64,
    scale: u32,
    pub(super) unit: Unit,
}

impl Quantity {
    pub(super) fn same_value(self, other: Self) -> bool {
        self.unit == other.unit &&
            i128::from(self.mantissa) * 10_i128.pow(other.scale) == i128::from(other.mantissa) * 10_i128.pow(self.scale)
    }

    fn as_count(self) -> Option<i32> {
        (self.kind == QuantityKind::Integer && self.unit == Unit::Plain)
            .then(|| i32::try_from(self.mantissa).ok()).flatten()
    }
}

/// Consume one bounded lexical quantity. A decimal point requires a digit on
/// both sides, so terminal punctuation does not alter type. No floating point.
fn quantity_prefix(mut input: &str) -> Option<(usize, Option<Quantity>)> {
    let len = input.len();
    let negative = input.starts_with(is_minus);
    if negative || input.starts_with(['+', '＋']) {
        input = &input[input.chars().next()?.len_utf8()..];
    }
    let digits = |value: &str| value.chars().take_while(|&ch| is_digit(ch)).map(char::len_utf8).sum::<usize>();
    let n = digits(input);
    if n == 0 { return None; }
    let leading = &input[..n];
    input = &input[n..];
    let fraction = if let Some(ch) = input.chars().next().filter(|ch| matches!(ch, '.' | '．')) {
        let tail = &input[ch.len_utf8()..];
        let n = digits(tail);
        if n == 0 { "" } else {
            input = &tail[n..];
            &tail[..n]
        }
    } else { "" };
    let mut unit = Unit::Plain;
    let suffix = input.trim_start_matches([' ', '\t', '　']);
    for (marker, candidate) in [("%", Unit::Percent), ("％", Unit::Percent), ("パーセント", Unit::Percent), ("秒", Unit::Seconds)] {
        if let Some(rest) = suffix.strip_prefix(marker) {
            input = rest;
            unit = candidate;
            break;
        }
    }
    let used = len - input.len();
    let scale = fraction.chars().count() as u32;
    if scale > 6 || leading.chars().count() > 10 { return Some((used, None)); }
    let mantissa = leading.chars().chain(fraction.chars()).try_fold(0_i64, |value, ch| {
        let d = if ch.is_ascii_digit() { u32::from(ch) - u32::from('0') } else { u32::from(ch) - u32::from('０') };
        value.checked_mul(10)?.checked_add(i64::from(d))
    });
    let kind = if unit == Unit::Percent { QuantityKind::Percent }
        else if scale > 0 { QuantityKind::Decimal } else { QuantityKind::Integer };
    Some((used, mantissa.map(|value| Quantity { kind, mantissa: if negative { -value } else { value }, scale, unit })))
}

pub(super) struct Quantities<'a>(&'a str);
pub(super) fn quantities(text: &str) -> Quantities<'_> { Quantities(text) }

impl Iterator for Quantities<'_> {
    type Item = Option<Quantity>;
    fn next(&mut self) -> Option<Self::Item> {
        while let Some(ch) = self.0.chars().next() {
            if let Some((used, quantity)) = quantity_prefix(self.0) {
                self.0 = &self.0[used..];
                return Some(quantity);
            }
            self.0 = &self.0[ch.len_utf8()..];
        }
        None
    }
}

fn list_separator(c: char) -> bool {
    c.is_whitespace() || matches!(c, '、' | '。' | '，' | ',' | '；' | ';' | '・' | '！' | '!')
}

pub(super) fn count_values(start: i32, end: i32) -> Option<impl Iterator<Item = i32>> {
    let steps = start.abs_diff(end);
    if steps > 200 { return None; }
    let direction = if start <= end { 1_i64 } else { -1_i64 };
    Some((0..=steps).map(move |step| (i64::from(start) + direction * i64::from(step)) as i32))
}

pub(super) fn covers_range(body: &str, start: i32, end: i32) -> bool {
    let Some(expected) = count_values(start, end) else { return false; };
    // A plain numeral list may mix Arabic and Japanese numerals. Periods only
    // terminate tokens; a decimal/percentage cannot impersonate its digits.
    let trimmed = body.trim().trim_end_matches(['。', '.', '！', '!']);
    let trimmed = trimmed.strip_suffix("です").unwrap_or(trimmed);
    let tokens: Vec<_> = trimmed.split(list_separator).filter(|token| !token.is_empty()).collect();
    if tokens.iter().any(|token| token.chars().any(is_japanese_digit)
        && signed_integer(token).is_some())
    {
        return expected.map(Some).eq(tokens.into_iter().map(signed_integer));
    }
    let mut numbers = quantities(body);
    for value in expected {
        if numbers.next().flatten().and_then(Quantity::as_count) != Some(value) { return false; }
    }
    numbers.next().is_none()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn equivalent_decimal_and_kanji_lists_cover_the_same_requested_range() {
        for list in ["九、十、十一、十二。", "９、十、11、１２", "9, 10, 11, 12"] {
            assert!(covers_range(list, 9, 12), "{list}");
        }
        assert!(covers_range("〇、1、二、３", 0, 3));
        assert!(covers_range("九十八、九十九、百、百一", 98, 101));
        assert!(covers_range("一緒に数えます。1, 2, 3。", 1, 3));
    }

    #[test]
    fn repeats_skips_malformed_numerals_or_extra_mixed_items_fail() {
        for list in [
            "九、十、十、十二",
            "九、十一、十二",
            "九、十、十一一、十二",
            "9、10、11、12、十三",
        ] {
            assert!(!covers_range(list, 9, 12), "{list}");
        }
        for malformed in ["十十", "二一", "零二", "十百", "一百二三", ""] {
            assert!(japanese_value(malformed).is_none(), "{malformed}");
        }
        assert!(!covers_range("九", 10, 9));
        assert!(!covers_range("九", 1, 202));
    }
}

#[test]
fn numeric_reply_fixture_separates_integers_decimals_ranges_and_percentages() {
    let found: Vec<_> = quantities("−２、０、2／0.5秒〜１．２５秒、25％、０．２５").flatten().collect();
    assert_eq!(found.iter().map(|n| (n.kind,n.unit)).collect::<Vec<_>>(), [
        (QuantityKind::Integer,Unit::Plain),(QuantityKind::Integer,Unit::Plain),(QuantityKind::Integer,Unit::Plain),
        (QuantityKind::Decimal,Unit::Seconds),(QuantityKind::Decimal,Unit::Seconds),
        (QuantityKind::Percent,Unit::Percent),(QuantityKind::Decimal,Unit::Plain),
    ]);
    let normalized = quantities("1.250秒").next().unwrap().unwrap();
    assert!(found[4].same_value(normalized));
    assert!(!found[5].same_value(found[6]));
    assert!(!covers_range("1.2、3。",1,3));
    assert!(!covers_range("1、2％、3。",1,3));
    assert!(!covers_range("1秒、2秒、3秒。",1,3));
}

#[test]
fn numeric_reply_fixture_signed_descending_values_require_exact_order() {
    assert!(covers_range("−2、-1、０、1、２。",-2,2));
    assert!(covers_range("五、四、三、二、一です。",5,1));
    assert!(covers_range("5、4、3、2、1。",5,1));
    assert!(!covers_range("2、1、0、-1、-2。",-2,2));
    assert!(!covers_range("5、4、4、2、1。",5,1));
    assert!(!covers_range("1、2、3、4、5。",5,1));
    assert!(count_values(i32::MAX,i32::MIN).is_none());
    assert_eq!(count_values(i32::MIN,i32::MIN+1).unwrap().collect::<Vec<_>>(),[i32::MIN,i32::MIN+1]);
}
