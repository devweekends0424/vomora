# Third-party notices

- [bevy_vrm1 upstream](https://github.com/not-elm/bevy_vrm1), upstream reference revision `671b71fca7c24f905f71d1be7698a350da262f0e`. This copy contains local changes. Upstream license texts: [MIT](crates/bevy_vrm1/LICENSE-MIT) and [Apache-2.0](crates/bevy_vrm1/LICENSE-APACHE2).
- [Hugging Face Candle](https://github.com/huggingface/candle), vendored candle-transformers package upstream reference revision `31f35b147389700ed2a178ee66a91c3cc25cc80d`. License texts retained from that revision: [MIT](vendor/candle-transformers/LICENSE-MIT) and [Apache-2.0](vendor/candle-transformers/LICENSE-APACHE).
- [CPAL 0.17.3](https://github.com/RustAudio/cpal), vendored registry source with a macOS pinned-output opt-in. [Apache-2.0](vendor/cpal/LICENSE), [patch description](vendor/cpal/VOMORA-PATCH.md).
- No avatar, font assets, voice model weights or third-party framework binaries are bundled. Dependency notices do not determine permission to release the application itself.

## フォーク時に保存するファイル / Preserve on a fork

- アプリ本体 / Application: keep [LICENSE-MIT](LICENSE-MIT), [LICENSE-APACHE](LICENSE-APACHE), and this third-party notice.
- vendored コード / Vendored code: keep the exact license files and the upstream notices accompanying every redistributed component. The links above identify the retained texts for this source tree; they are not a blanket list for a modified fork.
- フレームワーク・フォント・VRM / Frameworks, fonts and VRMs: review separately if actually bundled. A source-only fork does not acquire permission to include them.
