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
    /// owning whatever the mode was opened against. Because that target is known
    /// when the mode opens, entering binds to its server.
    CommitsToOwningServer,
    /// Commits to a server too, but the target is only known at commit time —
    /// it comes from wherever the selection happens to be.
    ///
    /// Distinct from [`Self::CommitsToOwningServer`] because entering binds
    /// nothing and needs no server: browsing chrome with nothing attached is
    /// exactly the state a federated client starts in, and the state it returns
    /// to when the last server goes away.
    CommitsToSelectedServer,
    /// Continuously bound to one server while active, not just at commit:
    /// keystrokes or reads flow to it for as long as the mode is held.
    BoundToFocusedServer,
}

/// Classifies a mode, exhaustively.
pub fn ownership(mode: Mode) -> ModeOwnership {
    match mode {
        // Pure client presentation: config, help, colour. None of these have a
        // server counterpart at all.
        Mode::Onboarding
        | Mode::ColorPicker
        | Mode::ReleaseNotes
        | Mode::ProductAnnouncement
        | Mode::ContextMenu
        | Mode::Settings
        | Mode::KeybindHelp
        | Mode::Navigator => ModeOwnership::ClientOnly,

        // Chrome navigation: entering needs nothing, but the actions dispatched
        // from it act on whichever server owns the selection at the time.
        // `Navigate` issues every `*_via_api` call in
        // `App::execute_tui_navigate_action`; `GlobalMenu` sets
        // `request_reload_config` and `request_detach`; `Prefix` captures a key
        // and then dispatches like `Navigate`.
        Mode::Navigate | Mode::GlobalMenu | Mode::Prefix => ModeOwnership::CommitsToSelectedServer,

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
        // every keystroke to a pane and Copy reads that pane's scrollback.
        Mode::Terminal | Mode::Copy => ModeOwnership::BoundToFocusedServer,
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

/// Whether *entering* this mode requires knowing which server is focused.
///
/// Not the same as "does it ever touch a server":
/// [`ModeOwnership::CommitsToSelectedServer`] does, but only at commit, so it
/// answers `false` here. Conflating the two is what made `Navigate` — the mode
/// that issues every runtime mutation — look purely client-side.
pub fn needs_a_server(mode: Mode) -> bool {
    matches!(
        ownership(mode),
        ModeOwnership::CommitsToOwningServer | ModeOwnership::BoundToFocusedServer
    )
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

    /// Every mode's classification, pinned individually.
    ///
    /// Aggregate counts are what let three wrong arms ship: `Navigate` was
    /// `ClientOnly` while issuing every `*_via_api` call, and a test asserting
    /// only "how many are client-only" stayed green. Each mode is named here so
    /// changing one has to be done on purpose.
    #[test]
    fn every_mode_is_classified_deliberately() {
        use ModeOwnership::*;
        let expected: &[(Mode, ModeOwnership)] = &[
            (Mode::Onboarding, ClientOnly),
            (Mode::ColorPicker, ClientOnly),
            (Mode::ReleaseNotes, ClientOnly),
            (Mode::ProductAnnouncement, ClientOnly),
            (Mode::ContextMenu, ClientOnly),
            (Mode::Settings, ClientOnly),
            (Mode::KeybindHelp, ClientOnly),
            (Mode::Navigator, ClientOnly),
            (Mode::Navigate, CommitsToSelectedServer),
            (Mode::GlobalMenu, CommitsToSelectedServer),
            (Mode::Prefix, CommitsToSelectedServer),
            (Mode::RenameWorkspace, CommitsToOwningServer),
            (Mode::RenameTab, CommitsToOwningServer),
            (Mode::RenamePane, CommitsToOwningServer),
            (Mode::NewLinkedWorktree, CommitsToOwningServer),
            (Mode::OpenExistingWorktree, CommitsToOwningServer),
            (Mode::ConfirmRemoveWorktree, CommitsToOwningServer),
            (Mode::Resize, CommitsToOwningServer),
            (Mode::ConfirmClose, CommitsToOwningServer),
            (Mode::Terminal, BoundToFocusedServer),
            (Mode::Copy, BoundToFocusedServer),
        ];
        assert_eq!(
            expected.len(),
            ALL_MODES.len(),
            "every mode needs a pinned classification"
        );
        for (mode, want) in expected {
            assert_eq!(ownership(*mode), *want, "{mode:?} is classified wrongly");
        }
    }

    /// Only the two modes that carry a live keystroke or read stream are held
    /// against a server for their duration. `Prefix` is not one: it *captures*
    /// the next key rather than forwarding it, and classifying it here made
    /// `ModeRouter::forwards_input()` return true while it waited.
    #[test]
    fn only_terminal_and_copy_are_continuously_bound_to_a_server() {
        let bound: Vec<Mode> = ALL_MODES
            .iter()
            .copied()
            .filter(|mode| ownership(*mode) == ModeOwnership::BoundToFocusedServer)
            .collect();
        assert_eq!(bound, vec![Mode::Copy, Mode::Terminal]);
    }

    /// Committing from chrome navigation still reaches a server — it just does
    /// not know which one until the user acts.
    #[test]
    fn chrome_navigation_commits_without_binding_on_entry() {
        for mode in [Mode::Navigate, Mode::GlobalMenu, Mode::Prefix] {
            assert_eq!(ownership(mode), ModeOwnership::CommitsToSelectedServer);
            assert!(
                !needs_a_server(mode),
                "{mode:?} must be enterable with nothing attached"
            );
        }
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
