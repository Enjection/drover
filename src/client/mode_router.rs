//! Which server the current mode is acting on.
//!
//! [`super::mode_ownership`] establishes that mode itself is client-global and
//! that only two modes — `Copy` and `Terminal` — are held against a server for
//! their duration. This tracks *which* server that is, and what
//! happens when it goes away.
//!
//! The case that matters is a bound server disappearing mid-mode. Leaving the
//! user in `Terminal` bound to a machine that no longer answers would swallow
//! every keystroke with no way out, so the router falls back to `Navigate`.
//!
//! `Navigate` remains a valid fallback even though it commits to a server:
//! `CommitsToSelectedServer` binds nothing on entry, so it is enterable with
//! every server gone. That distinction is the reason the variant exists — see
//! `mode_ownership::needs_a_server`.

use super::mode_ownership::needs_a_server;
#[cfg(test)]
use super::mode_ownership::{ownership, ModeOwnership};
use crate::app::Mode;

/// Why a mode could not be entered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RouteError {
    /// This mode acts on a server, and none was given.
    NeedsAServer(Mode),
}

/// The mode, and the server it is acting on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModeRouter {
    mode: Mode,
    bound_to: Option<String>,
}

impl ModeRouter {
    /// Starts in the mode that needs nothing, so a client with no servers yet
    /// is still in a valid state.
    pub fn new() -> Self {
        Self {
            mode: Mode::Navigate,
            bound_to: None,
        }
    }

    pub fn mode(&self) -> Mode {
        self.mode
    }

    /// The server this mode is acting on, if any.
    pub fn target(&self) -> Option<&str> {
        self.bound_to.as_deref()
    }

    /// Enters a mode, against a server when the mode needs one.
    ///
    /// Refuses rather than silently picking a server: guessing which machine a
    /// keystroke goes to is worse than not going.
    pub fn enter(&mut self, mode: Mode, server: Option<&str>) -> Result<(), RouteError> {
        if needs_a_server(mode) {
            let Some(handle) = server else {
                return Err(RouteError::NeedsAServer(mode));
            };
            self.bound_to = Some(handle.to_owned());
        } else {
            // Chrome does not act on anything, so it must not keep a binding
            // alive — that would make a later loss look relevant when it is not.
            self.bound_to = None;
        }
        self.mode = mode;
        Ok(())
    }

    /// Reacts to a server becoming unreachable.
    ///
    /// Returns the mode fallen back to, or `None` if the loss was irrelevant.
    /// Only modes *continuously* bound force a fallback: a dialog that has not
    /// been confirmed yet has done nothing, so it can stay open and simply fail
    /// on commit, which is a better experience than having it vanish.
    #[cfg(test)]
    pub fn on_server_lost(&mut self, handle: &str) -> Option<Mode> {
        if self.bound_to.as_deref() != Some(handle) {
            return None;
        }
        if ownership(self.mode) != ModeOwnership::BoundToFocusedServer {
            return None;
        }
        self.mode = Mode::Navigate;
        self.bound_to = None;
        Some(self.mode)
    }

    /// Whether input should currently be forwarded to a server.
    #[cfg(test)]
    pub fn forwards_input(&self) -> bool {
        matches!(ownership(self.mode), ModeOwnership::BoundToFocusedServer)
            && self.bound_to.is_some()
    }
}

impl Default for ModeRouter {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_router_needs_no_server() {
        let router = ModeRouter::new();
        assert_eq!(router.mode(), Mode::Navigate);
        assert_eq!(router.target(), None);
        assert!(!router.forwards_input());
    }

    /// Guessing which machine a keystroke goes to is worse than refusing.
    #[test]
    fn a_bound_mode_cannot_be_entered_without_a_server() {
        let mut router = ModeRouter::new();
        for mode in [Mode::Terminal, Mode::Copy, Mode::ConfirmClose] {
            assert_eq!(
                router.enter(mode, None),
                Err(RouteError::NeedsAServer(mode)),
                "{mode:?} must not be entered without a target"
            );
            assert_eq!(router.mode(), Mode::Navigate, "the refusal must not stick");
        }
    }

    #[test]
    fn entering_a_bound_mode_records_its_server() {
        let mut router = ModeRouter::new();
        router.enter(Mode::Terminal, Some("work")).expect("entered");
        assert_eq!(router.target(), Some("work"));
        assert!(router.forwards_input());
    }

    /// Chrome must not keep a stale binding, or a later loss would look
    /// relevant when the mode has nothing to do with that server.
    #[test]
    fn chrome_clears_any_previous_binding() {
        let mut router = ModeRouter::new();
        router.enter(Mode::Terminal, Some("work")).expect("entered");
        router
            .enter(Mode::Settings, None)
            .expect("chrome needs no server");
        assert_eq!(router.target(), None);
        assert!(!router.forwards_input());
        assert_eq!(router.on_server_lost("work"), None, "no longer relevant");
    }

    /// The case this exists for: leaving the user in Terminal bound to a dead
    /// machine would swallow every keystroke with no way out.
    #[test]
    fn losing_the_bound_server_falls_back_rather_than_trapping() {
        for mode in [Mode::Terminal, Mode::Copy] {
            let mut router = ModeRouter::new();
            router.enter(mode, Some("work")).expect("entered");

            assert_eq!(router.on_server_lost("work"), Some(Mode::Navigate));
            assert_eq!(router.mode(), Mode::Navigate);
            assert_eq!(router.target(), None);
            assert!(
                !router.forwards_input(),
                "{mode:?} must stop forwarding to a server that is gone"
            );
        }
    }

    #[test]
    fn losing_an_unrelated_server_leaves_the_mode_alone() {
        let mut router = ModeRouter::new();
        router.enter(Mode::Terminal, Some("work")).expect("entered");
        assert_eq!(router.on_server_lost("box3"), None);
        assert_eq!(router.mode(), Mode::Terminal);
        assert_eq!(router.target(), Some("work"));
    }

    /// An unconfirmed dialog has done nothing yet, so it stays open and fails
    /// on commit rather than vanishing under the user.
    #[test]
    fn an_open_dialog_survives_its_servers_loss() {
        let mut router = ModeRouter::new();
        router
            .enter(Mode::RenameWorkspace, Some("work"))
            .expect("entered");
        assert_eq!(router.on_server_lost("work"), None);
        assert_eq!(router.mode(), Mode::RenameWorkspace);
    }

    /// Losing every server must still leave a usable client.
    #[test]
    fn chrome_remains_available_with_nothing_connected() {
        let mut router = ModeRouter::new();
        router.enter(Mode::Terminal, Some("work")).expect("entered");
        router.on_server_lost("work");

        for mode in [Mode::Navigate, Mode::Settings, Mode::KeybindHelp] {
            assert!(
                router.enter(mode, None).is_ok(),
                "{mode:?} must be reachable with no servers left"
            );
        }
    }
}
