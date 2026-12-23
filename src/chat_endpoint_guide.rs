//! Static hints only: nothing here resolves a name, applies an example or sends a request.
use reqwest::Url;
use std::net::IpAddr;

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Scope {
    Loopback,
    PrivateAddress,
    RemoteHttps,
    Other,
}

pub(super) fn scope(url: &Url) -> Scope {
    if super::url_host_is_loopback(url) {
        return Scope::Loopback;
    }
    let host = url.host_str().unwrap_or_default();
    let raw = host
        .strip_prefix('[')
        .and_then(|value| value.strip_suffix(']'))
        .unwrap_or(host);
    let private = raw.parse::<IpAddr>().is_ok_and(|ip| match ip {
        IpAddr::V4(ip) => ip.is_private(),
        IpAddr::V6(ip) => {
            ip.is_unique_local()
                || ip
                    .to_ipv4_mapped()
                    .is_some_and(|mapped| mapped.is_private())
        }
    });
    if private {
        Scope::PrivateAddress
    } else if url.scheme() == "https" {
        Scope::RemoteHttps
    } else {
        Scope::Other
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum PathHint {
    Base,
    Complete,
    CheckDuplicate,
}

pub(super) fn path_hint(raw: &str) -> Option<PathHint> {
    let url = Url::parse(raw.trim()).ok()?;
    if !matches!(url.scheme(), "http" | "https")
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return None;
    }
    let path = url.path().trim_end_matches('/');
    let segments: Vec<_> = path.split('/').collect();
    let repeated_version = segments
        .windows(2)
        .any(|p| matches!(p[0], "v1" | "v1beta") && p[0] == p[1]);
    let endpoint_count = segments
        .windows(2)
        .filter(|p| p[0] == "chat" && p[1] == "completions")
        .count();
    let full = path.ends_with("/chat/completions");
    Some(
        if repeated_version || endpoint_count > 1 || (endpoint_count == 1 && !full) {
            PathHint::CheckDuplicate
        } else if full {
            PathHint::Complete
        } else {
            PathHint::Base
        },
    )
}

pub(super) const EXAMPLES: &[(&str, &str)] = &[
    ("LM Studio", "http://127.0.0.1:1234/v1"),
    ("llama.cpp", "http://127.0.0.1:8080/v1"),
    ("Ollama", "http://127.0.0.1:11434/v1"),
    ("oMLX", "http://127.0.0.1:8000/v1"),
    (
        "Gemini",
        "https://generativelanguage.googleapis.com/v1beta/openai/",
    ),
];

pub(super) const PLACEMENTS: &[(&str, &str)] = &[
    (
        "同じ実行環境: 両方が同じネットワーク空間なら、その環境内の localhost と実際のサーバーポート。接続は未確認。",
        "Same runtime/network namespace: use its localhost and the actual server port. Not connection-tested.",
    ),
    (
        "WSL側にサーバー、Windows側にクライアント: Windows側から届く転送先・ポートを確認。WSL内の localhost がそのまま届くとは限りません。接続は未確認。",
        "Server in WSL, client on Windows: check the address and port reachable from Windows. WSL localhost is not necessarily reachable as-is. Not connection-tested.",
    ),
    (
        "Docker内にクライアント、ホストにサーバー: コンテナの localhost はコンテナ自身。ホストへの接続用に構成したアドレスとポートを確認。接続は未確認。",
        "Client in Docker, server on the host: container localhost is the container itself. Check the address and port configured to reach the host. Not connection-tested.",
    ),
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chat_endpoint_guide_scope_does_not_guess_hostname_routes() {
        for (address, expected) in [
            ("http://localhost:8000", Scope::Loopback),
            ("http://127.0.0.9:9999", Scope::Loopback),
            ("http://[::1]:8000", Scope::Loopback),
            (format!("https://{}", std::net::Ipv4Addr::new(10, 211, 31, 17)).as_str(), Scope::PrivateAddress),
            (format!("https://{}", std::net::Ipv4Addr::new(172, 23, 31, 17)).as_str(), Scope::PrivateAddress),
            (format!("https://{}", std::net::Ipv4Addr::new(192, 168, 241, 17)).as_str(), Scope::PrivateAddress),
            (format!("https://[{}]", std::net::Ipv6Addr::new(0xfd90, 7, 0, 0, 0, 0, 0, 29)).as_str(), Scope::PrivateAddress),
            ("https://172.32.7.2", Scope::RemoteHttps),
            ("https://[::2]", Scope::RemoteHttps),
            ("https://server.local", Scope::RemoteHttps),
            ("https://public.example.invalid", Scope::RemoteHttps),
            ("http://demo.invalid", Scope::Other),
        ] {
            assert_eq!(scope(&Url::parse(address).unwrap()), expected, "{address}");
        }
    }

    #[test]
    fn reconcile_v0189_chat_endpoint_guide_path_hints_keep_input_and_support_proxy_prefix() {
        for (raw, expected) in [
            ("https://proxy.invalid/edge/v1/", Some(PathHint::Base)),
            (
                "https://proxy.invalid/edge/v1/chat/completions/",
                Some(PathHint::Complete),
            ),
            (
                "https://proxy.invalid/v1/v1/chat/completions",
                Some(PathHint::CheckDuplicate),
            ),
            (
                "https://proxy.invalid/v1/chat/completions/chat/completions",
                Some(PathHint::CheckDuplicate),
            ),
            (
                "https://proxy.invalid/v1/chat/completions/other",
                Some(PathHint::CheckDuplicate),
            ),
            ("https://proxy.invalid/v1?token=fixture", None),
            ("malformed", None),
        ] {
            let input = raw.to_owned();
            assert_eq!(path_hint(&input), expected);
            assert_eq!(input, raw);
        }
    }

    #[test]
    fn reconcile_v0188_chat_endpoint_guide_examples_have_distinct_ports_and_no_reachability_claim() {
        let mut ports = std::collections::BTreeSet::new();
        for (_, raw) in EXAMPLES {
            let url = Url::parse(raw).unwrap();
            if scope(&url) == Scope::Loopback {
                assert!(ports.insert(url.port().unwrap()));
            }
        }
        assert_eq!(ports, [1234, 8000, 8080, 11434].into());
        assert_eq!(PLACEMENTS.len(), 3);
        assert!(PLACEMENTS[0].0.contains("同じ実行環境"));
        assert!(PLACEMENTS[1].0.contains("Windows側") && PLACEMENTS[1].1.contains("WSL"));
        assert!(PLACEMENTS[2].0.contains("コンテナ自身") && PLACEMENTS[2].1.contains("host"));
        for (ja, en) in PLACEMENTS {
            assert!(ja.contains("接続は未確認") && en.contains("Not connection-tested"));
            assert!(ja.contains("localhost") && en.contains("localhost"));
        }
    }
}
