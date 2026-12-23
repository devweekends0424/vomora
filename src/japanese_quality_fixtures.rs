//! Fixed Japanese diagnostic questions. Changing a question or scoring cue requires a new revision.
pub(super) const REVISION: &str = "jp-quality-v1";
pub(super) const CASES: [(&str, &str, &[&str], usize); 4] = [
    ("greeting", "こんにちは。", &["こんにちは"], 2),
    (
        "encouragement",
        "配信の準備で少し緊張しています。短く励ましてください。",
        &[],
        2,
    ),
    (
        "technical_one_sentence",
        "BevyとVRMの役割の違いを一文で説明してください。",
        &["エンジン", "モデル"],
        1,
    ),
    (
        "three_steps",
        "配信前にマイク入力、PCでの音声再生、音量を確認する手順を3項目で、各項目を1文ずつ短く教えてください。",
        &["マイク", "再生", "音量"],
        3,
    ),
];

pub(super) fn valid_revision(value: &str) -> bool {
    value.strip_prefix("jp-quality-v").is_some_and(|rest| {
        (1..=3).contains(&rest.len()) && rest.bytes().all(|byte| byte.is_ascii_digit())
    })
}

#[test]
fn reconcile_v0233_reply_comparison_benchmark_revision_pins_exact_questions_and_checks() {
    let mut fingerprint = 0xcbf29ce484222325_u64;
    for (name, prompt, terms, max) in CASES {
        let mut fields = vec![name, prompt];
        fields.extend_from_slice(terms);
        let max = max.to_string();
        fields.push(&max);
        for byte in (fields.join("|") + "\n").bytes() {
            fingerprint = (fingerprint ^ u64::from(byte)).wrapping_mul(0x100000001b3);
        }
    }
    assert_eq!(
        (REVISION, fingerprint),
        ("jp-quality-v1", 0x6cbb9cc91c134a60),
        "Change revision when editing benchmark content or scoring cues."
    );
}
