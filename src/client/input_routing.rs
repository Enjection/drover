//! Deciding whether host input stays in client chrome or crosses one wire.

use super::mode_ownership::{ownership, ModeOwnership};
use super::mode_router::ModeRouter;
use crate::app::Mode;

/// The only two destinations host input may have before transport dispatch.
#[cfg(unix)]
pub enum RoutedInput {
    /// Semantic chrome input, parsed and retained by the client.
    Client(Vec<crate::raw_input::RawInputEvent>),
    /// Opaque pane input, preserving its original terminal bytes.
    Forward { handle: String, data: Vec<u8> },
    /// A bound mode without a live target. Refusal is safer than guessing.
    Refused { mode: Mode },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InputDestination {
    Client,
    Forward(String),
    Refused(Mode),
}

/// Maintains mode-entry ownership while classifying each input chunk.
pub struct ClientInputRouter {
    modes: ModeRouter,
}

impl ClientInputRouter {
    pub fn new() -> Self {
        Self {
            modes: ModeRouter::new(),
        }
    }

    pub fn target(&self) -> Option<&str> {
        self.modes.target()
    }

    #[cfg(unix)]
    pub fn route(
        &mut self,
        mode: Mode,
        selected_server: Option<&str>,
        data: Vec<u8>,
    ) -> RoutedInput {
        match self.destination(mode, selected_server) {
            InputDestination::Client => {
                RoutedInput::Client(crate::raw_input::parse_raw_input_bytes_sync(&data))
            }
            InputDestination::Forward(handle) => RoutedInput::Forward { handle, data },
            InputDestination::Refused(mode) => RoutedInput::Refused { mode },
        }
    }

    pub fn destination(&mut self, mode: Mode, selected_server: Option<&str>) -> InputDestination {
        let policy = ownership(mode);
        let entering = self.modes.mode() != mode;
        let route_result = match policy {
            // Continuously bound input follows the currently focused pane.
            ModeOwnership::BoundToFocusedServer => self.modes.enter(mode, selected_server),
            // The owner is captured only when the dialog opens; later selection
            // changes must not retarget its commit.
            ModeOwnership::CommitsToOwningServer if entering => {
                self.modes.enter(mode, selected_server)
            }
            ModeOwnership::CommitsToOwningServer => Ok(()),
            // Client-only and selected-at-commit modes hold no server binding.
            ModeOwnership::ClientOnly | ModeOwnership::CommitsToSelectedServer if entering => {
                self.modes.enter(mode, None)
            }
            ModeOwnership::ClientOnly | ModeOwnership::CommitsToSelectedServer => Ok(()),
        };

        if route_result.is_err() {
            return InputDestination::Refused(mode);
        }

        match policy {
            // This is the only ownership class that crosses a pane wire.
            ModeOwnership::BoundToFocusedServer => match self.modes.target() {
                Some(handle) => InputDestination::Forward(handle.to_string()),
                None => InputDestination::Refused(mode),
            },
            // All three chrome classes are parsed locally. Their eventual API
            // commit target is a separate semantic dispatch decision.
            ModeOwnership::ClientOnly
            | ModeOwnership::CommitsToOwningServer
            | ModeOwnership::CommitsToSelectedServer => InputDestination::Client,
        }
    }
}

impl Default for ClientInputRouter {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::Mode;

    #[test]
    fn a_terminal_key_reaches_only_the_focused_panes_server() {
        let mut router = ClientInputRouter::new();
        let route = router.route(Mode::Terminal, Some("server-b"), b"x".to_vec());

        assert!(matches!(
            route,
            RoutedInput::Forward { ref handle, ref data }
                if handle == "server-b" && data == b"x"
        ));
    }

    #[test]
    fn a_navigate_key_is_parsed_by_the_client_and_never_forwarded() {
        let mut router = ClientInputRouter::new();
        let route = router.route(Mode::Navigate, Some("server-a"), b"j".to_vec());

        assert!(matches!(route, RoutedInput::Client(ref events) if events.len() == 1));
    }

    #[test]
    fn every_ownership_class_has_an_explicit_route() {
        let mut router = ClientInputRouter::new();
        assert!(matches!(
            router.route(Mode::Terminal, Some("a"), b"t".to_vec()),
            RoutedInput::Forward { ref handle, .. } if handle == "a"
        ));
        assert!(matches!(
            router.route(Mode::Onboarding, None, b"o".to_vec()),
            RoutedInput::Client(_)
        ));
        assert!(matches!(
            router.route(Mode::ConfirmClose, Some("a"), b"c".to_vec()),
            RoutedInput::Client(_)
        ));
        assert!(matches!(
            router.route(Mode::ConfirmClose, Some("b"), b"c".to_vec()),
            RoutedInput::Client(_)
        ));
        assert_eq!(router.target(), Some("a"), "owner is fixed on mode entry");
        assert!(matches!(
            router.route(Mode::Navigator, Some("b"), b"n".to_vec()),
            RoutedInput::Client(_)
        ));
    }

    /// Executes every production mode arm with a harmless Escape input after
    /// asserting its ownership route. Bound modes must stay opaque; every
    /// other mode must survive the real projected-App semantic dispatcher.
    #[test]
    fn every_mode_obeys_its_ownership_in_the_production_handler() {
        let mut router = ClientInputRouter::new();
        let config = crate::config::Config::default();
        let mut app = crate::app::App::projected_client(&config, crate::app::AppState::test_new());

        for mode in crate::client::mode_ownership::ALL_MODES {
            let mut state = crate::app::AppState::test_new();
            state
                .workspaces
                .push(crate::workspace::Workspace::test_new("mode"));
            state.active = Some(0);
            state.selected = 0;
            state.mode = *mode;
            state.ensure_test_terminals();
            app.state = state;

            let route = router.route(*mode, Some("server-a"), vec![0x1b]);
            match crate::client::mode_ownership::ownership(*mode) {
                crate::client::mode_ownership::ModeOwnership::BoundToFocusedServer => {
                    assert!(
                        matches!(route, RoutedInput::Forward { ref handle, .. } if handle == "server-a"),
                        "{mode:?} must remain opaque pane input"
                    );
                }
                crate::client::mode_ownership::ModeOwnership::ClientOnly
                | crate::client::mode_ownership::ModeOwnership::CommitsToOwningServer
                | crate::client::mode_ownership::ModeOwnership::CommitsToSelectedServer => {
                    let RoutedInput::Client(events) = route else {
                        panic!("{mode:?} must stay in the client dispatcher");
                    };
                    app.route_client_events(events, false);
                    app.flush_projected_client_actions();
                }
            }
        }
    }
}
