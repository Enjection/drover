//! Which side owns each `Mode`, once the client draws its own chrome.
//!
//! The plan treats this as Phase 3's largest item: 21 variants driving ~4,341
//! lines of overlay code, each needing a side. Working through them shows the
//! split is not per-variant at all — **every mode is client-global**. A user is
//! in one mode across the whole client; being in `Prefix` on one server and
//! `Terminal` on another could not route a keystroke coherently.
//!
//! What actually varies is narrower: whether a mode, on commit, sends a request
//! somewhere, and if so *which* server it targets. That is the real Phase 3
//! question, and it is much smaller than "move Mode".
//!
//! This classification is exhaustive with no wildcard arm on purpose: adding a
//! mode should not silently inherit a federation policy.

#![allow(dead_code)]

use crate::app::Mode;

/// What a mode needs from a server, if anything.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModeOwnership {
    /// Entirely client-side. Entering, moving within, and leaving it touch
    /// nothing a server owns.
    ClientOnly,
    /// Client-side, but committing performs an action on one server — the one
    /// owning whatever the mode was opened against.
    CommitsToOwningServer,
    /// Continuously bound to one server while active, not just at commit:
    /// keystrokes or reads flow to it for as long as the mode is held.
    BoundToFocusedServer,
}

/// Classifies a mode, exhaustively.
pub fn ownership(mode: Mode) -> ModeOwnership {
    match mode {
        // Pure client presentation: config, help, chrome navigation. None of
        // these have a server counterpart at all.
        Mode::Onboarding
        | Mode::ColorPicker
        | Mode::ReleaseNotes
        | Mode::ProductAnnouncement
        | Mode::Navigate
        | Mode::ContextMenu
        | Mode::Settings
        | Mode::GlobalMenu
        | Mode::KeybindHelp
        | Mode::Navigator => ModeOwnership::ClientOnly,

        // A dialog the client draws and drives; only the confirmation becomes a
        // request, aimed at whichever server owns the thing being renamed,
        // resized, closed or created.
        Mode::RenameWorkspace
        | Mode::RenameTab
        | Mode::RenamePane
        | Mode::NewLinkedWorktree
        | Mode::OpenExistingWorktree
        | Mode::ConfirmRemoveWorktree
        | Mode::Resize
        | Mode::ConfirmClose => ModeOwnership::CommitsToOwningServer,

        // Held against one server for their whole duration: Terminal forwards
        // every keystroke to a pane, Copy reads that pane's scrollback, and
        // Prefix suppresses forwarding while it waits for the next key.
        Mode::Terminal | Mode::Copy | Mode::Prefix => ModeOwnership::BoundToFocusedServer,
    }
}

/// A dense index per mode, assigned by an exhaustive `match`.
///
/// Exists so `ALL_MODES` can be checked for completeness. Adding a variant
/// fails to compile here; the coverage test then fails until it is also added
/// to `ALL_MODES`. Without this, a forgotten entry would silently shrink every
/// count derived from that list.
fn dense_index(mode: Mode) -> usize {
    match mode {
        Mode::Onboarding => 0,
        Mode::ColorPicker => 1,
        Mode::ReleaseNotes => 2,
        Mode::ProductAnnouncement => 3,
        Mode::Navigate => 4,
        Mode::Prefix => 5,
        Mode::Copy => 6,
        Mode::Terminal => 7,
        Mode::RenameWorkspace => 8,
        Mode::RenameTab => 9,
        Mode::RenamePane => 10,
        Mode::NewLinkedWorktree => 11,
        Mode::OpenExistingWorktree => 12,
        Mode::ConfirmRemoveWorktree => 13,
        Mode::Resize => 14,
        Mode::ConfirmClose => 15,
        Mode::ContextMenu => 16,
        Mode::Settings => 17,
        Mode::GlobalMenu => 18,
        Mode::KeybindHelp => 19,
        Mode::Navigator => 20,
    }
}

/// Highest index `dense_index` assigns. Kept next to it so both move together.
const HIGHEST_MODE_INDEX: usize = 20;

/// Every mode, so tests can assert the classification covers them.
pub const ALL_MODES: &[Mode] = &[
    Mode::Onboarding,
    Mode::ColorPicker,
    Mode::ReleaseNotes,
    Mode::ProductAnnouncement,
    Mode::Navigate,
    Mode::Prefix,
    Mode::Copy,
    Mode::Terminal,
    Mode::RenameWorkspace,
    Mode::RenameTab,
    Mode::RenamePane,
    Mode::NewLinkedWorktree,
    Mode::OpenExistingWorktree,
    Mode::ConfirmRemoveWorktree,
    Mode::Resize,
    Mode::ConfirmClose,
    Mode::ContextMenu,
    Mode::Settings,
    Mode::GlobalMenu,
    Mode::KeybindHelp,
    Mode::Navigator,
];

/// Whether entering this mode requires knowing which server is focused.
///
/// The federation question in one predicate: modes that answer `false` can be
/// entered with no server attached at all, which is what makes a `Lost` section
/// still navigable.
pub fn needs_a_server(mode: Mode) -> bool {
    !matches!(ownership(mode), ModeOwnership::ClientOnly)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `ALL_MODES` must list every variant, or every count derived from it is
    /// quietly wrong. Checked against `dense_index`, whose exhaustive `match`
    /// is what actually knows the enum's membership.
    #[test]
    fn all_modes_lists_every_variant_exactly_once() {
        let mut seen = [false; HIGHEST_MODE_INDEX + 1];
        for mode in ALL_MODES {
            let index = dense_index(*mode);
            assert!(!seen[index], "{mode:?} appears twice in ALL_MODES");
            seen[index] = true;
        }
        let missing: Vec<usize> = seen
            .iter()
            .enumerate()
            .filter_map(|(index, seen)| (!seen).then_some(index))
            .collect();
        assert!(
            missing.is_empty(),
            "ALL_MODES is missing the variants at dense indices {missing:?}"
        );
        assert_eq!(ALL_MODES.len(), HIGHEST_MODE_INDEX + 1);
    }

    /// The finding that shrinks Phase 3: most modes need no server at all.
    #[test]
    fn most_modes_are_purely_client_side() {
        let client_only = ALL_MODES
            .iter()
            .filter(|mode| ownership(**mode) == ModeOwnership::ClientOnly)
            .count();
        assert_eq!(
            client_only, 10,
            "half the modes are chrome the server never needed to know about"
        );
    }

    /// Only three modes are held against a server for their duration. Those are
    /// the ones federation has to route continuously; the rest route once.
    #[test]
    fn only_three_modes_are_continuously_bound_to_a_server() {
        let bound: Vec<Mode> = ALL_MODES
            .iter()
            .copied()
            .filter(|mode| ownership(*mode) == ModeOwnership::BoundToFocusedServer)
            .collect();
        assert_eq!(bound, vec![Mode::Prefix, Mode::Copy, Mode::Terminal]);
    }

    /// A section whose server is gone must still be navigable, or losing one
    /// machine would trap the user.
    #[test]
    fn chrome_modes_can_be_entered_without_any_server() {
        for mode in [
            Mode::Navigate,
            Mode::Settings,
            Mode::GlobalMenu,
            Mode::KeybindHelp,
            Mode::Navigator,
            Mode::ContextMenu,
        ] {
            assert!(
                !needs_a_server(mode),
                "{mode:?} must work while every server is unreachable"
            );
        }
    }

    #[test]
    fn modes_that_act_on_a_server_say_so() {
        for mode in [
            Mode::RenameWorkspace,
            Mode::ConfirmClose,
            Mode::Resize,
            Mode::Terminal,
            Mode::Copy,
        ] {
            assert!(needs_a_server(mode), "{mode:?} cannot act with no server");
        }
    }
}
