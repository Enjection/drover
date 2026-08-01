//! Deciding which federated server may touch the things there is only one of.
//!
//! Most of what a server sends belongs to a pane, so N servers coexist without
//! arguing. A few messages do not: there is one clipboard, one window title,
//! one mouse-capture state, one keyboard mode, one input source. If every
//! server may set them, the last one to speak wins, and "last" is whichever
//! happened to be busy — not what the user was looking at.
//!
//! The rule is that the **focused** server owns them, with clipboard held to a
//! stricter standard: writing the host clipboard is the one thing here that
//! reaches outside the terminal, so an unfocused server is refused rather than
//! merely losing a race.

use crate::protocol::ServerMessage;

/// What to do with a message that arrived from some server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// Apply it. Either it is pane-scoped, or this server owns the global.
    Apply,
    /// Drop it, for a reason worth reporting rather than swallowing.
    Ignore(IgnoreReason),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IgnoreReason {
    /// A global that belongs to whichever server is focused.
    NotFocused,
    /// An unfocused server tried to write the host clipboard.
    ///
    /// Separate from `NotFocused` because it is a trust decision, not a
    /// tie-break: a background server silently replacing what the user is about
    /// to paste is the kind of thing that should be visible.
    ClipboardFromUnfocusedServer,
    /// Clipboard writes are disabled for federated servers entirely.
    #[cfg(test)]
    ClipboardDenied,
}

/// How much a client trusts federated servers with the host clipboard.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ClipboardPolicy {
    /// Only the focused server may write. The default: it matches what a single
    /// server does today, since there the focused server is the only server.
    #[default]
    FocusedServerOnly,
    /// No federated server may write the host clipboard.
    #[cfg(test)]
    Deny,
}

/// Decides who owns the globals.
#[derive(Debug, Clone, Default)]
pub struct GlobalArbiter {
    focused: Option<String>,
    clipboard_policy: ClipboardPolicy,
}

impl GlobalArbiter {
    pub fn new(clipboard_policy: ClipboardPolicy) -> Self {
        Self {
            focused: None,
            clipboard_policy,
        }
    }

    pub fn focus(&mut self, handle: impl Into<String>) {
        self.focused = Some(handle.into());
    }

    pub fn focused(&self) -> Option<&str> {
        self.focused.as_deref()
    }

    fn is_focused(&self, handle: &str) -> bool {
        self.focused.as_deref() == Some(handle)
    }

    /// Whether `handle`'s message should be applied.
    ///
    /// Pane-scoped messages are always applied: they carry their own
    /// destination, so two servers sending frames do not conflict.
    pub fn arbitrate(&self, handle: &str, message: &ServerMessage) -> Verdict {
        match message {
            ServerMessage::Clipboard { .. } => match self.clipboard_policy {
                #[cfg(test)]
                ClipboardPolicy::Deny => Verdict::Ignore(IgnoreReason::ClipboardDenied),
                ClipboardPolicy::FocusedServerOnly if self.is_focused(handle) => Verdict::Apply,
                ClipboardPolicy::FocusedServerOnly => {
                    Verdict::Ignore(IgnoreReason::ClipboardFromUnfocusedServer)
                }
            },

            ServerMessage::WindowTitle { .. }
            | ServerMessage::MouseCapture { .. }
            | ServerMessage::KittyKeyboardReportAll { .. }
            | ServerMessage::PrefixInputSource { .. } => {
                if self.is_focused(handle) {
                    Verdict::Apply
                } else {
                    Verdict::Ignore(IgnoreReason::NotFocused)
                }
            }

            // Everything else is pane-scoped or connection-scoped and needs no
            // arbitration. Listed by exclusion on purpose: a new globally
            // scoped variant should be a deliberate decision here, and the
            // exhaustiveness test below fails until someone makes it.
            _ => Verdict::Apply,
        }
    }
}

/// The message kinds that need an owner because the terminal has only one.
///
/// Kept as data so a test can assert the arbiter actually gates each of them.
#[cfg(test)]
pub const GLOBALLY_SCOPED: &[&str] = &[
    "Clipboard",
    "WindowTitle",
    "MouseCapture",
    "KittyKeyboardReportAll",
    "PrefixInputSource",
];

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{NotifyKind, RenderEncoding};

    fn arbiter() -> GlobalArbiter {
        let mut arbiter = GlobalArbiter::new(ClipboardPolicy::FocusedServerOnly);
        arbiter.focus("work");
        arbiter
    }

    fn globals() -> Vec<(&'static str, ServerMessage)> {
        vec![
            (
                "Clipboard",
                ServerMessage::Clipboard {
                    data: "aGk=".into(),
                },
            ),
            (
                "WindowTitle",
                ServerMessage::WindowTitle {
                    title: Some("herdr".into()),
                },
            ),
            (
                "MouseCapture",
                ServerMessage::MouseCapture { enabled: true },
            ),
            (
                "KittyKeyboardReportAll",
                ServerMessage::KittyKeyboardReportAll { enabled: true },
            ),
            (
                "PrefixInputSource",
                ServerMessage::PrefixInputSource { active: true },
            ),
        ]
    }

    /// Whether a message competes for something the terminal has only one of.
    #[derive(Debug, PartialEq, Eq)]
    enum Scope {
        Global,
        Modal,
        PaneOrConnection,
    }

    /// Classifies every `ServerMessage` variant, exhaustively and on purpose.
    ///
    /// The arbiter itself ends in a catch-all, which means a variant added to
    /// the protocol would default to "needs no owner" — and if it were actually
    /// global, the last server to speak would silently win. There is no `_` arm
    /// here, so adding a variant fails to compile until someone decides which
    /// side it belongs on.
    fn scope_of(message: &ServerMessage) -> Scope {
        match message {
            ServerMessage::Clipboard { .. }
            | ServerMessage::WindowTitle { .. }
            | ServerMessage::MouseCapture { .. }
            | ServerMessage::KittyKeyboardReportAll { .. }
            | ServerMessage::PrefixInputSource { .. } => Scope::Global,

            ServerMessage::ConfigDiagnostic { .. } => Scope::Modal,

            ServerMessage::Welcome { .. }
            | ServerMessage::PaneCursor { .. }
            | ServerMessage::Frame(_)
            | ServerMessage::FrameDelta(_)
            | ServerMessage::Terminal(_)
            | ServerMessage::Graphics { .. }
            | ServerMessage::ServerShutdown { .. }
            | ServerMessage::Notify { .. }
            | ServerMessage::ReloadSoundConfig => Scope::PaneOrConnection,
        }
    }

    /// The arbiter's catch-all must agree with the exhaustive classifier: every
    /// message classified `Global` is gated, and nothing else is.
    #[test]
    fn the_arbiter_agrees_with_the_exhaustive_classification() {
        let arbiter = arbiter();
        for (name, message) in globals() {
            assert_eq!(
                scope_of(&message),
                Scope::Global,
                "{name} is listed as global but not classified as one"
            );
            assert!(
                matches!(arbiter.arbitrate("box3", &message), Verdict::Ignore(_)),
                "{name} is global but the arbiter let an unfocused server through"
            );
        }
        let named: Vec<&str> = globals().iter().map(|(name, _)| *name).collect();
        assert_eq!(named, GLOBALLY_SCOPED);
    }

    /// Every message the terminal has only one of must be gated on focus.
    #[test]
    fn every_globally_scoped_message_is_gated_on_focus() {
        let arbiter = arbiter();
        for (name, message) in globals() {
            assert_eq!(
                arbiter.arbitrate("work", &message),
                Verdict::Apply,
                "{name} from the focused server must apply"
            );
            assert!(
                matches!(arbiter.arbitrate("box3", &message), Verdict::Ignore(_)),
                "{name} from an unfocused server must be ignored"
            );
        }
    }

    /// Clipboard is refused for a different reason than the rest: it reaches
    /// outside the terminal, so it is a trust decision, not a tie-break.
    #[test]
    fn an_unfocused_clipboard_write_is_refused_as_a_trust_decision() {
        let arbiter = arbiter();
        assert_eq!(
            arbiter.arbitrate(
                "box3",
                &ServerMessage::Clipboard {
                    data: "c2VjcmV0".into()
                }
            ),
            Verdict::Ignore(IgnoreReason::ClipboardFromUnfocusedServer),
        );
        assert_eq!(
            arbiter.arbitrate("box3", &ServerMessage::WindowTitle { title: None }),
            Verdict::Ignore(IgnoreReason::NotFocused),
            "a title is merely outvoted, not distrusted"
        );
    }

    macro_rules! singleton_focus_test {
        ($name:ident, $message:expr) => {
            #[test]
            fn $name() {
                let arbiter = arbiter();
                assert_eq!(arbiter.arbitrate("work", &$message), Verdict::Apply);
                assert_eq!(
                    arbiter.arbitrate("box3", &$message),
                    Verdict::Ignore(IgnoreReason::NotFocused)
                );
            }
        };
    }

    singleton_focus_test!(
        window_title_belongs_to_the_focused_server,
        ServerMessage::WindowTitle { title: None }
    );
    singleton_focus_test!(
        mouse_capture_belongs_to_the_focused_server,
        ServerMessage::MouseCapture { enabled: true }
    );
    singleton_focus_test!(
        kitty_keyboard_mode_belongs_to_the_focused_server,
        ServerMessage::KittyKeyboardReportAll { enabled: true }
    );
    singleton_focus_test!(
        prefix_input_source_belongs_to_the_focused_server,
        ServerMessage::PrefixInputSource { active: true }
    );

    #[test]
    fn clipboard_can_be_denied_to_every_server() {
        let mut arbiter = GlobalArbiter::new(ClipboardPolicy::Deny);
        arbiter.focus("work");
        assert_eq!(
            arbiter.arbitrate("work", &ServerMessage::Clipboard { data: "x".into() }),
            Verdict::Ignore(IgnoreReason::ClipboardDenied),
            "deny applies even to the focused server"
        );
    }

    /// Pane-scoped traffic is the common case and must never be gated, or two
    /// servers could not render at once.
    #[test]
    fn pane_scoped_messages_are_never_arbitrated() {
        let arbiter = arbiter();
        let pane_scoped = [
            ServerMessage::Graphics { bytes: vec![1, 2] },
            ServerMessage::Notify {
                kind: NotifyKind::Toast,
                message: "done".into(),
                body: None,
            },
            ServerMessage::ReloadSoundConfig,
            ServerMessage::Welcome {
                version: crate::protocol::PROTOCOL_VERSION,
                encoding: RenderEncoding::SemanticFrame,
                error: None,
            },
        ];
        for message in pane_scoped {
            assert_eq!(
                scope_of(&message),
                Scope::PaneOrConnection,
                "{message:?} should not need an owner"
            );
            assert_eq!(
                arbiter.arbitrate("box3", &message),
                Verdict::Apply,
                "unfocused servers must still render: {message:?}"
            );
        }
    }

    /// With nothing focused yet, no server owns the globals. Defaulting to
    /// "whoever asked" would let a background server grab the title at startup.
    #[test]
    fn nothing_owns_the_globals_before_focus_is_set() {
        let arbiter = GlobalArbiter::new(ClipboardPolicy::FocusedServerOnly);
        assert_eq!(arbiter.focused(), None);
        for (_, message) in globals() {
            assert!(matches!(
                arbiter.arbitrate("work", &message),
                Verdict::Ignore(_)
            ));
        }
    }

    #[test]
    fn focus_moves_ownership() {
        let mut arbiter = arbiter();
        assert_eq!(
            arbiter.arbitrate("box3", &ServerMessage::MouseCapture { enabled: true }),
            Verdict::Ignore(IgnoreReason::NotFocused)
        );
        arbiter.focus("box3");
        assert_eq!(
            arbiter.arbitrate("box3", &ServerMessage::MouseCapture { enabled: true }),
            Verdict::Apply
        );
        assert_eq!(
            arbiter.arbitrate("work", &ServerMessage::MouseCapture { enabled: true }),
            Verdict::Ignore(IgnoreReason::NotFocused),
            "the previous owner loses it"
        );
    }
}
