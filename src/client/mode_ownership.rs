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
        // Pure client presentation: help, announcements, and colour. None of
        // these has a server counterpart at all. In particular, ColorPicker
        // deliberately has no API: projection carries its qualified
        // workspace/tab colours across authoritative server resnapshots.
        // `ConfirmCloseConnection` joins them: it asks about the client's own
        // list of servers, and the server it names is never told it was asked.
        Mode::Onboarding
        | Mode::ColorPicker
        | Mode::ReleaseNotes
        | Mode::ProductAnnouncement
        | Mode::ConfirmCloseConnection
        | Mode::NewConnection
        | Mode::KeybindHelp => ModeOwnership::ClientOnly,

        // Chrome navigation: entering needs nothing, but the actions dispatched
        // from it act on whichever server owns the selection at the time.
        // `Navigate` issues every `*_via_api` call in
        // `App::execute_tui_navigate_action`; `GlobalMenu` sets
        // `request_reload_config` and `request_detach`; `Prefix` captures a key
        // and then dispatches like `Navigate`.
        Mode::Navigate | Mode::GlobalMenu | Mode::Prefix | Mode::Settings | Mode::Navigator => {
            ModeOwnership::CommitsToSelectedServer
        }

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
        | Mode::ConfirmClose
        | Mode::ContextMenu => ModeOwnership::CommitsToOwningServer,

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
#[cfg(test)]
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
        Mode::ConfirmCloseConnection => 21,
        Mode::NewConnection => 22,
    }
}

/// Highest index `dense_index` assigns. Kept next to it so both move together.
#[cfg(test)]
const HIGHEST_MODE_INDEX: usize = 22;

/// Every mode, so tests can assert the classification covers them.
#[cfg(test)]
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
    Mode::ConfirmCloseConnection,
    Mode::NewConnection,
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

    // One content test per mode. Aggregate-count tests let wrong arms trade
    // places without failing; these names and messages pin the handler effect
    // from which each classification was derived.
    macro_rules! pins_mode_ownership {
        ($name:ident, $mode:expr, $ownership:ident, $handler_effect:literal) => {
            #[test]
            fn $name() {
                assert_eq!(ownership($mode), ModeOwnership::$ownership, $handler_effect);
            }
        };
    }

    pins_mode_ownership!(
        onboarding_writes_client_config_and_opens_client_settings,
        Mode::Onboarding,
        ClientOnly,
        "handle_onboarding_key only completes onboarding and opens client settings"
    );
    pins_mode_ownership!(
        color_picker_changes_client_owned_presentation,
        Mode::ColorPicker,
        ClientOnly,
        "handle_color_picker_key changes client-owned colour, which projection preserves by qualified identity without a server API"
    );
    pins_mode_ownership!(
        release_notes_only_scroll_or_dismiss_client_chrome,
        Mode::ReleaseNotes,
        ClientOnly,
        "handle_release_notes_key only scrolls or dismisses release notes"
    );
    pins_mode_ownership!(
        product_announcement_only_scrolls_or_dismisses_client_chrome,
        Mode::ProductAnnouncement,
        ClientOnly,
        "handle_product_announcement_key only scrolls or dismisses the announcement"
    );
    pins_mode_ownership!(
        keybind_help_only_edits_client_search_and_scroll,
        Mode::KeybindHelp,
        ClientOnly,
        "handle_keybind_help_key only edits client-side search, scroll, and modal state"
    );
    pins_mode_ownership!(
        navigate_dispatches_actions_to_the_current_selection,
        Mode::Navigate,
        CommitsToSelectedServer,
        "handle_navigate_key resolves API actions from the current chrome selection"
    );
    pins_mode_ownership!(
        prefix_dispatches_captured_navigation_actions,
        Mode::Prefix,
        CommitsToSelectedServer,
        "handle_prefix_key captures one key and dispatches its selected navigation action"
    );
    pins_mode_ownership!(
        global_menu_commits_reload_or_detach_from_the_current_selection,
        Mode::GlobalMenu,
        CommitsToSelectedServer,
        "handle_global_menu_key can request reload or detach without an entry-time binding"
    );
    pins_mode_ownership!(
        settings_keeps_preferences_local_and_targets_selected_machine_actions,
        Mode::Settings,
        CommitsToSelectedServer,
        "handle_settings_key mixes client preferences with selected-machine integration install"
    );
    pins_mode_ownership!(
        navigator_commits_to_its_selected_workspace,
        Mode::Navigator,
        CommitsToSelectedServer,
        "handle_navigator_key accepts whichever workspace is selected at commit time"
    );
    pins_mode_ownership!(
        rename_workspace_commits_to_the_workspace_that_opened_it,
        Mode::RenameWorkspace,
        CommitsToOwningServer,
        "handle_rename_key_via_api commits against the workspace target captured on entry"
    );
    pins_mode_ownership!(
        rename_tab_commits_to_the_tab_that_opened_it,
        Mode::RenameTab,
        CommitsToOwningServer,
        "handle_rename_key_via_api commits against the tab target captured on entry"
    );
    pins_mode_ownership!(
        rename_pane_commits_to_the_pane_that_opened_it,
        Mode::RenamePane,
        CommitsToOwningServer,
        "handle_rename_key_via_api uses rename_pane_target captured on entry"
    );
    pins_mode_ownership!(
        new_worktree_commits_to_its_source_workspace,
        Mode::NewLinkedWorktree,
        CommitsToOwningServer,
        "handle_worktree_create_key submits the source workspace stored by the dialog"
    );
    pins_mode_ownership!(
        open_worktree_commits_to_its_source_workspace,
        Mode::OpenExistingWorktree,
        CommitsToOwningServer,
        "handle_worktree_open_key submits the source workspace stored by the dialog"
    );
    pins_mode_ownership!(
        remove_worktree_commits_to_its_workspace,
        Mode::ConfirmRemoveWorktree,
        CommitsToOwningServer,
        "handle_worktree_remove_key submits the workspace stored by the dialog"
    );
    pins_mode_ownership!(
        resize_streams_requests_to_the_focused_pane_owner,
        Mode::Resize,
        CommitsToOwningServer,
        "handle_resize_key_via_api resizes the pane that owned the mode on entry"
    );
    pins_mode_ownership!(
        confirm_close_commits_to_its_armed_target,
        Mode::ConfirmClose,
        CommitsToOwningServer,
        "handle_confirm_close_key_via_api consumes the target armed when the dialog opened"
    );
    pins_mode_ownership!(
        context_menu_commits_to_the_item_that_opened_it,
        Mode::ContextMenu,
        CommitsToOwningServer,
        "handle_context_menu_key_via_api dispatches mutations using its captured item indices"
    );
    pins_mode_ownership!(
        terminal_forwards_every_key_to_the_focused_server,
        Mode::Terminal,
        BoundToFocusedServer,
        "handle_terminal_key forwards a live byte stream to the focused pane runtime"
    );
    pins_mode_ownership!(
        copy_reads_the_focused_server_for_its_duration,
        Mode::Copy,
        BoundToFocusedServer,
        "handle_copy_mode_key continuously reads and scrolls the focused pane runtime"
    );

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
            Mode::ContextMenu,
            Mode::Terminal,
            Mode::Copy,
        ] {
            assert!(needs_a_server(mode), "{mode:?} cannot act with no server");
        }
    }
}
