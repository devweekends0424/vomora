//! Distinguish local cancellation from a provider's explicit terminal ACK.
use crate::tts_failure::RemoteStop;

pub(super) fn message(receipt: Option<RemoteStop>) -> &'static str {
    match receipt {
        Some(RemoteStop::Acknowledged) => {
            "ローカルの読み上げ処理を中止しました。提供側の中止応答も受信しました。"
        }
        Some(RemoteStop::Sent) => {
            "ローカルの読み上げ処理を中止しました。中止通知は送信しましたが、提供側の受理は未確認です。"
        }
        Some(RemoteStop::SendUnconfirmed) => {
            "ローカルの読み上げ処理を中止しました。提供側への中止通知の送信・受理は未確認です。"
        }
        None => "ローカルの読み上げ処理を中止しました。提供側から中止応答は確認していません。",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_stop_and_send_receipts_never_claim_provider_acceptance() {
        for receipt in [
            None,
            Some(RemoteStop::SendUnconfirmed),
            Some(RemoteStop::Sent),
        ] {
            let status = message(receipt);
            assert!(status.starts_with("ローカルの読み上げ処理を中止しました。"));
            assert!(!status.contains("中止応答も受信しました"));
        }
        assert!(message(Some(RemoteStop::Acknowledged)).contains("提供側の中止応答も受信しました"));
        assert_ne!(
            message(Some(RemoteStop::Sent)),
            message(Some(RemoteStop::SendUnconfirmed))
        );
    }
}
