//! Source acceptance fixtures; no vendor contact, waveform recording, or listening claim.
#[derive(Clone, Copy, Debug)]
enum RealtimeFinding {
    DifferentContent,
    AddedContent,
    DroppedTail,
    Unintelligible,
}

#[derive(serde::Serialize)]
struct FixedFixtureReceipt {
    fixture: &'static str,
    finding: &'static str,
    input_text_saved: bool,
    raw_audio_saved: bool,
    speaker_verified: bool,
}

fn mismatch_receipt(finding: RealtimeFinding) -> FixedFixtureReceipt {
    let finding = match finding {
        RealtimeFinding::DifferentContent => "changed_content",
        RealtimeFinding::AddedContent => "added_content",
        RealtimeFinding::DroppedTail => "dropped_tail",
        RealtimeFinding::Unintelligible => "unintelligible",
    };
    FixedFixtureReceipt {
        fixture: "mixed-tail-1",
        finding,
        input_text_saved: false,
        raw_audio_saved: false,
        speaker_verified: false,
    }
}

// Caller must provide synthetic or separately reviewed output tokens. This is
// a comparison, not speech recognition or evidence of a real speaker.
fn mixed_tail_fixture_matches(output: &str) -> bool {
    let token = output
        .trim_end_matches(|c: char| {
            c.is_whitespace() || matches!(c, '.' | '!' | '?' | '。' | '！' | '？')
        })
        .split_whitespace()
        .next_back();
    token.is_some_and(|last| last.eq_ignore_ascii_case("orchid"))
}

#[test]
fn reconcile_v0061_fixed_fixture_receipts_encode_four_listening_findings_without_content() {
    use RealtimeFinding::*;
    let mut observed = std::collections::BTreeSet::new();
    for f in [DifferentContent, AddedContent, DroppedTail, Unintelligible] {
        let receipt = mismatch_receipt(f);
        assert!(observed.insert(receipt.finding));
        let encoded = serde_json::to_value(&receipt).unwrap();
        assert_eq!(encoded.as_object().unwrap().len(), 5);
        for flag in ["input_text_saved", "raw_audio_saved", "speaker_verified"] {
            assert_eq!(encoded[flag], false);
        }
        assert!(!encoded.to_string().contains("orchid"));
    }
}

#[test]
fn reconcile_v0083_mixed_speech_tail_acceptance_fails_when_final_word_is_missing() {
    assert!(mixed_tail_fixture_matches(
        "確認したよ。 The final word is orchid."
    ));
    assert!(!mixed_tail_fixture_matches(
        "確認したよ。 The final word is"
    ));
    assert!(!mixed_tail_fixture_matches(
        "確認したよ。 orchid was not the last word."
    ));
    let failed = serde_json::to_value(mismatch_receipt(RealtimeFinding::DroppedTail)).unwrap();
    assert_eq!(failed["speaker_verified"], false);
}

#[test]
fn reconcile_v0084_registered_expression_only_and_mixed_literal_math_is_preserved() {
    let literal = "x < y, f[a] ≥ b。引用「[happy] と <happy>」と <unknown-cue>。";
    let input = format!("{literal}<happy>");
    let (text, cue) = super::parse_reply_expression(&input);
    assert_eq!(text, literal);
    assert!(matches!(cue, Some(super::FaceExpression::Happy)));
    let native = super::macos_say_safe_text(&text);
    assert!(
        native.contains("x ＜ y")
            && native.contains("f[a]")
            && native.contains("「[happy] と ＜happy＞」")
    );
    assert!(native.contains("＜unknown-cue＞"));
}
