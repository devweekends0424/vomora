/// Local UI visibility only. This state cannot observe or change OBS.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) enum WindowCaptureGuard {
    #[default]
    Controls,
    HiddenTemporarily,
    CaptureLocked,
    ConfirmRestore,
}

impl WindowCaptureGuard {
    pub(super) fn hides_controls(self) -> bool {
        self != Self::Controls
    }

    pub(super) fn locked(self) -> bool {
        matches!(self, Self::CaptureLocked | Self::ConfirmRestore)
    }

    pub(super) fn confirmation_pending(self) -> bool {
        self == Self::ConfirmRestore
    }

    pub(super) fn request_toggle(&mut self) {
        *self = if self.locked() {
            Self::ConfirmRestore
        } else {
            Self::CaptureLocked
        };
    }

    pub(super) fn resolve_restore(&mut self, confirmed: bool) {
        if self.confirmation_pending() {
            *self = if confirmed {
                Self::Controls
            } else {
                Self::CaptureLocked
            };
        }
    }

    pub(super) fn escape(&mut self, shift: bool, other_modifier: bool) {
        if other_modifier {
            return;
        }
        *self = match (*self, shift) {
            (Self::CaptureLocked | Self::ConfirmRestore, true) => Self::ConfirmRestore,
            (Self::Controls, false) => Self::HiddenTemporarily,
            (Self::HiddenTemporarily, false) => Self::Controls,
            (state, _) => state,
        };
    }
}

/// The view is local; no enabled sender or cadence flag may assert reception.
pub(super) fn capture_status(
    view: WindowCaptureGuard,
    language: super::UiLanguage,
) -> [&'static str; 3] {
    [
        if view.locked() {
            language.text(
                "固定中（操作・演者名・話者枠を非表示）",
                "Locked (controls, cast names and speaker outlines hidden)",
            )
        } else if view.hides_controls() {
            language.text(
                "一時非表示（固定していません）",
                "Temporarily hidden (not locked)",
            )
        } else {
            language.text(
                "操作表示中（固定していません）",
                "Controls visible (not locked)",
            )
        },
        language.text(
            "未確認（OBSのプレビューで確認）",
            "Unverified (check the OBS preview)",
        ),
        language.text("取得不可（OBSで確認）", "Unavailable here (check OBS)"),
    ]
}

/// Allowlist by type: this never receives settings, device labels, source titles,
/// paths, credentials, captions, or any operator-entered string.
pub(super) struct ShareableSetup {
    pub(super) view: WindowCaptureGuard,
    pub(super) rust_page: bool,
    pub(super) syphon_enabled: bool,
    pub(super) captions_enabled: bool,
}

impl ShareableSetup {
    pub(super) fn text(&self, language: super::UiLanguage) -> String {
        let [local, receive, live] = capture_status(self.view, language);
        let mode = if self.rust_page {
            language.text("Rust映像", "Rust video")
        } else {
            language.text("OBSウィンドウ取り込み", "OBS window capture")
        };
        let flag = |value| {
            if value {
                language.text("オン", "On")
            } else {
                language.text("オフ", "Off")
            }
        };
        let fields = [
            (language.text("選択画面", "Selected page"), mode),
            (language.text("本体表示", "Local controls"), local),
            (
                language.text("Syphon送信設定", "Syphon sender enabled"),
                flag(self.syphon_enabled),
            ),
            (
                language.text("字幕出力設定", "Caption output enabled"),
                flag(self.captions_enabled),
            ),
            (language.text("OBS受信", "OBS reception"), receive),
            (language.text("OBS配信・録画", "OBS live/recording"), live),
        ];
        fields
            .into_iter()
            .map(|(label, value)| format!("{label}: {value}"))
            .collect::<Vec<_>>()
            .join("\n")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::UiLanguage;

    #[test]
    fn v0517_lock_or_armed_sender_does_not_claim_receiver_or_live_status() {
        let setup = ShareableSetup {
            view: WindowCaptureGuard::CaptureLocked,
            rust_page: false,
            syphon_enabled: true,
            captions_enabled: true,
        };
        let ja = setup.text(UiLanguage::Japanese);
        assert!(ja.contains("固定中"));
        assert!(ja.contains("OBS受信: 未確認"));
        assert!(ja.contains("OBS配信・録画: 取得不可"));
        assert!(!ja.contains("本番安全"));
    }

    #[test]
    fn v0518_ui_and_escape_cancel_leave_all_primary_overlays_hidden() {
        let mut view = WindowCaptureGuard::default();
        view.escape(false, false);
        assert!(view.hides_controls());
        view.request_toggle();
        assert!(view.locked() && view.hides_controls());
        view.escape(false, false);
        view.escape(true, true);
        assert!(!view.confirmation_pending());
        view.request_toggle();
        assert!(view.confirmation_pending() && view.hides_controls());
        view.resolve_restore(false);
        assert!(view.locked() && view.hides_controls());
        for _ in 0..10 {
            view.escape(true, false);
        }
        assert!(view.confirmation_pending() && view.hides_controls());
        view.resolve_restore(false);
        assert_eq!(view, WindowCaptureGuard::CaptureLocked);
        view.resolve_restore(true);
        assert_eq!(view, WindowCaptureGuard::CaptureLocked);
        view.escape(true, false);
        view.resolve_restore(true);
        assert!(!view.hides_controls() && !view.locked());
    }

    #[test]
    fn v0519_shareable_summary_does_not_copy_diagnostic_text_or_settings() {
        let setup = ShareableSetup {
            view: WindowCaptureGuard::CaptureLocked,
            rust_page: true,
            syphon_enabled: true,
            captions_enabled: false,
        };
        let raw_diagnostic =
            format!("capture-fixture-marker\n{}\nfixture-routing-marker", std::env::temp_dir().join("capture-fixture").display());
        let text = setup.text(UiLanguage::English);
        assert_eq!(text.lines().count(), 6);
        assert!(
            text.contains("Selected page: Rust video")
                && text.contains("Caption output enabled: Off")
        );
        assert!(raw_diagnostic.lines().all(|line| !text.contains(line)));
    }
}
