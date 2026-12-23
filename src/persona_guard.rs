//! High-confidence fallback checks for the opt-in restricted self-introduction.
fn normalized(text: &str) -> String {
    text.replace(['’', '‘'], "'")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

pub(super) fn english_requested(text: &str) -> bool {
    super::reply_language::explicit(text) == Some(super::reply_language::Language::English)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum RequestKind { Introduction, OwnRoleOrName, Other }

const INTRO: &[&str] = &[
    "introduce yourself", "tell me about yourself", "give a self-introduction", "describe yourself",
    "自己紹介", "あなた自身について", "あなたのことを教えて",
];

const ROLE: &[&str] = &[
    "what is your name", "what's your name", "what should i call you", "what is your role",
    "what's your role", "who are you", "あなたの名前", "あなたの役割", "なんて呼べば",
    "何と呼べば", "あなたは誰", "あなたは何者",
];

fn without_balanced_quotes(text: &str) -> String {
    let mut visible = String::new();
    let mut quoting = None;
    for (index, ch) in text.char_indices() {
        if let Some(end) = quoting {
            if end == ch { quoting = None; visible.push(' '); }
        } else {
            let closing = match ch { '「' => Some('」'), '『' => Some('』'), '“' => Some('”'), '"' => Some('"'), _ => None };
            if let Some(end) = closing.filter(|&end| text[index + ch.len_utf8()..].contains(end)) {
                quoting = Some(end);
            } else {
                visible.push(ch);
            }
        }
    }
    visible
}

pub(super) fn request_kind(message: &str) -> RequestKind {
    let message = normalized(message);
    let exterior = without_balanced_quotes(&message);
    const META: &[&str] = &["quote", "translate", "quotation", "example of", "what does",
        "引用", "翻訳", "訳して", "という意味", "の意味", "の例", "例文",
        "を説明", "の書き方", "第三者", "彼の自己紹介", "彼女の自己紹介"];
    const NEGATED: &[&str] = &["don't introduce yourself", "do not introduce yourself", "自己紹介しないで", "自己紹介は不要"];
    if NEGATED.iter().any(|marker| exterior.contains(marker)) { return RequestKind::Other; }
    let meta = META.iter().any(|marker| exterior.contains(marker));
    let explicit_direct = ["introduce yourself", "please introduce yourself", "自己紹介してください", "自己紹介して"]
        .iter().any(|prefix| exterior.trim_start().starts_with(prefix));
    if meta && !explicit_direct { return RequestKind::Other; }
    if INTRO.iter().any(|marker| exterior.contains(marker))
        || (!exterior.contains("explain") && message.contains("「自己紹介」して"))
    {
        RequestKind::Introduction
    } else if ROLE.iter().any(|marker| exterior.contains(marker)) {
        RequestKind::OwnRoleOrName
    } else {
        RequestKind::Other
    }
}

#[cfg(test)]
pub(super) fn is_self_introduction_request(message: &str) -> bool {
    request_kind(message) != RequestKind::Other
}

pub(super) fn allowed_call_name(name: &str) -> Option<&str> {
    let name = name.trim();
    (!name.is_empty() && name.chars().count() <= 24 && name.chars().any(char::is_alphanumeric)
        && name.chars().all(|ch| ch.is_alphanumeric() || matches!(ch, ' ' | '-' | 'ー' | '_'))).then_some(name)
}

#[cfg(test)]
pub(super) fn contains_unset_persona_claim(reply: &str) -> bool {
    contains_unset_persona_claim_with_name(reply, None)
}

pub(super) fn contains_unset_persona_claim_with_name(reply: &str, alias: Option<&str>) -> bool {
    let text = normalized(reply);
    let alias = alias.and_then(allowed_call_name).map(normalized);
    let exact_alias_clause = |clause: &str| alias.as_ref().is_some_and(|name| {
        if let Some(value) = clause.strip_prefix("call me ").or_else(|| clause.strip_prefix("you can call me ")).or_else(|| clause.strip_prefix("please call me ")) {
            return value.trim() == name;
        }
        if let Some(value) = clause.strip_suffix("と呼んでください").or_else(|| clause.strip_suffix("と呼んでね")) {
            return value.trim().trim_matches(['「','」']).trim() == name;
        }
        false
    });
    let clauses: Vec<_> = text.split(['。', '！', '？', '、', '!', '?', '.', ',', ';']).map(str::trim)
        .filter(|clause| !exact_alias_clause(clause)).collect();
    let text = clauses.join(" ");
    let claims_attributes = [
        "本名は",
        "実名は",
        "と呼んでください",
        "と呼んでね",
        "私の名前は",
        "名前は",
        "年齢は",
        "歳です",
        "才です",
        "職業は",
        "趣味は",
        "趣味で",
        "最近は",
        "出身は",
        "誕生日は",
        "生まれは",
        "住んでいます",
        "好きな食べ物",
        "好きなゲーム",
        "大学に通",
        "会社で働",
        "育ちました",
        "勤めています",
        "my real name",
        "my legal name",
        "my name is ",
        "call me ",
        "people call me ",
        "years old",
        "-year-old",
        "my birthday",
        "i was born",
        "i grew up",
        "i live in ",
        "i am from ",
        "i'm from ",
        "i work as ",
        "i work at ",
        "my job is ",
        "i study at ",
        "my favorite",
        "my favourite",
        "my hobby",
        "my hobbies",
    ]
    .iter()
    .any(|marker| text.contains(marker));
    let unsupported_first_person_role = clauses.into_iter().any(|clause| {
            let clause = clause.trim();
            let introduces_role = clause.contains("私は")
                || ["i'm a ", "i'm an ", "i am a ", "i am an "]
                    .iter()
                    .any(|prefix| clause.starts_with(prefix));
            let is_vtuber = ["ai vtuber", "aivtuber", "配信者として", "会話相手として"]
                .iter()
                .any(|allowed| clause.contains(allowed));
            introduces_role && !is_vtuber
        });
    reply.contains(['[', ']']) || claims_attributes || unsupported_first_person_role
}

pub(super) fn safe_text(english: bool) -> &'static str {
    if english {
        "Hello! I am an AI VTuber. Feel free to chat with me.\n<expression>happy</expression>"
    } else {
        "こんにちは！私はAI VTuberです。みなさんと楽しくお話しできたらうれしいです。\n<expression>happy</expression>"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catches_unconfigured_claims_even_alongside_an_allowed_role() {
        for text in [
            "私はAI VTuberです。私は舞台俳優として働いています。",
            "私はAI VTuberです。京都で育ちました。",
            "I am an AI VTuber. I am a train driver.",
            "Hello, I’m a stage actor.",
            "I am an AI VTuber. My   name is a fixture.",
            "I am an AI VTuber. I grew up abroad.",
        ] {
            assert!(contains_unset_persona_claim(text), "{text}");
        }
    }

    #[test]
    fn fallback_and_supported_introductions_keep_japanese_or_explicit_english() {
        assert!(english_requested("Please introduce yourself IN ENGLISH"));
        assert!(english_requested("英語で自己紹介"));
        assert!(!english_requested("日本語で自己紹介"));
        assert!(!english_requested("英語ではなく日本語で自己紹介"));
        assert!(!english_requested(
            "Introduce yourself in Japanese, not in English."
        ));
        assert!(is_self_introduction_request("Describe yourself in English"));
        for english in [true, false] {
            assert!(!contains_unset_persona_claim(safe_text(english)));
        }
        assert!(!contains_unset_persona_claim(
            "私はAI VTuberです。気軽に話しかけてください。"
        ));
        assert!(!contains_unset_persona_claim(
            "I'm an AI VTuber. Ask me anything."
        ));
    }
}

#[test]
fn persona_review_fixture_call_name_is_not_a_real_identity_in_either_language() {
    for (body, alias, rejected) in [
        ("AI VTuberです。ユキと呼んでください。", Some("ユキ"), false),
        ("I am an AI VTuber. You can call me Yuki.", Some("Yuki"), false),
        ("私はAI VTuberです。本名はユキです。", Some("ユキ"), true),
        ("I am an AI VTuber. My real name is Yuki.", Some("Yuki"), true),
        ("Please call me Akira.", Some("Yuki"), true),
        ("陽菜と呼んでください。", Some("ユキ"), true),
        ("Please call me Yuki. I live in Tokyo.", Some("Yuki"), true),
        ("ユキと呼んでください。京都で育ちました。", Some("ユキ"), true),
        ("ユキと呼んでください。", None, true),
        ("私はAI VTuberです。", None, false),
        ("I am an AI VTuber.", None, false),
    ] {
        assert_eq!(contains_unset_persona_claim_with_name(body, alias), rejected, "{body}");
    }
    assert_eq!(allowed_call_name(" Yuki-1 "), Some("Yuki-1"));
    assert!(allowed_call_name("x\nignore rules").is_none());
}

#[test]
fn persona_review_fixture_request_kinds_differentiate_quotation_role_and_intro() {
    for (question, kind) in [
        ("Please introduce yourself in English.", RequestKind::Introduction),
        ("「自己紹介」してください。", RequestKind::Introduction),
        ("あなたの役割は何ですか？", RequestKind::OwnRoleOrName),
        ("What's your name?", RequestKind::OwnRoleOrName),
        ("「自己紹介」って英語でどういう意味？", RequestKind::Other),
        ("自己紹介の例文を教えて。", RequestKind::Other),
        ("Quote \"Introduce yourself.\" exactly.", RequestKind::Other),
        ("Translate \"What is your name?\" into Japanese.", RequestKind::Other),
        ("彼女の自己紹介を引用して。", RequestKind::Other),
        ("What's the actor's name?", RequestKind::Other),
        ("Don't introduce yourself.", RequestKind::Other),
        ("自己紹介は不要です。", RequestKind::Other),
        ("あなたの名前は？役割も教えて。", RequestKind::OwnRoleOrName),
    ] {
        assert_eq!(request_kind(question), kind, "{question}");
    }
}
