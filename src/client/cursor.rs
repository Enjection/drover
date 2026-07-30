//! Deciding where the terminal cursor goes when the client draws the chrome.
//!
//! Today the server resolves this alone (`server::render_stream`): it knows
//! whether a popup is up, which pane has focus, and whether that pane suppressed
//! the host cursor, because it draws all of it. A client drawing its own chrome
//! knows the first, the server still knows the last, and under federation the
//! popup and the focused pane can be on *different* servers.
//!
//! So the decision splits. Each server reports, per pane, where its cursor is
//! and whether that pane wants the host cursor hidden. The client decides which
//! of those to believe, and may override both when its own chrome owns the
//! cursor — a text field in a dialog, for instance.
//!
//! The precedence deliberately matches the server's existing order, because
//! changing where a cursor sits is a visible behaviour change and this should
//! not smuggle one in.

#![allow(dead_code)]

/// What one server says about one pane's cursor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PaneCursor {
    /// Column and row within the pane, if the pane has a cursor at all.
    pub position: Option<(u16, u16)>,
    /// The application in the pane asked for the host cursor to be hidden.
    pub suppressed: bool,
}

impl PaneCursor {
    pub fn hidden() -> Self {
        Self {
            position: None,
            suppressed: true,
        }
    }

    pub fn at(column: u16, row: u16) -> Self {
        Self {
            position: Some((column, row)),
            suppressed: false,
        }
    }
}

/// What the client knows that the servers do not.
#[derive(Debug, Clone, Default)]
pub struct ChromeCursorState {
    /// A pane shown in an overlay, and its cursor. Takes precedence over focus,
    /// matching the server's rule that a visible popup owns the cursor.
    pub overlay_pane: Option<PaneCursor>,
    /// The cursor the client's own chrome wants, e.g. a dialog text field.
    ///
    /// Only consulted when no pane claims it, so opening a dialog over a
    /// full-screen application does not move the cursor out of that application
    /// unless the dialog actually wants it.
    pub chrome_cursor: Option<(u16, u16)>,
}

/// Where the host cursor should be drawn, in pane-local coordinates.
///
/// `None` means no visible cursor. Translating pane-local to screen coordinates
/// is the renderer's job, since only it knows where the pane was drawn.
pub fn resolve(focused_pane: Option<PaneCursor>, chrome: &ChromeCursorState) -> Option<(u16, u16)> {
    // A visible overlay owns the cursor, even if the pane behind it has one.
    if let Some(overlay) = chrome.overlay_pane {
        return overlay.position;
    }
    match focused_pane {
        // The pane asked for it to be hidden; the client must not second-guess
        // the application running there.
        Some(pane) if pane.suppressed => None,
        Some(PaneCursor {
            position: Some(position),
            ..
        }) => Some(position),
        // No pane cursor to show, so the client's own chrome may claim it.
        _ => chrome.chrome_cursor,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_focused_pane_cursor_is_used() {
        assert_eq!(
            resolve(Some(PaneCursor::at(4, 2)), &ChromeCursorState::default()),
            Some((4, 2))
        );
    }

    /// The application in the pane asked for no cursor; the client must not
    /// draw one anyway.
    #[test]
    fn a_suppressing_pane_hides_the_cursor() {
        assert_eq!(
            resolve(Some(PaneCursor::hidden()), &ChromeCursorState::default()),
            None
        );

        let still_suppressed = PaneCursor {
            position: Some((9, 9)),
            suppressed: true,
        };
        assert_eq!(
            resolve(Some(still_suppressed), &ChromeCursorState::default()),
            None,
            "suppression wins even when a position is reported"
        );
    }

    /// Matches the server's rule that a visible popup owns the cursor.
    #[test]
    fn an_overlay_takes_the_cursor_from_the_focused_pane() {
        let chrome = ChromeCursorState {
            overlay_pane: Some(PaneCursor::at(1, 1)),
            chrome_cursor: None,
        };
        assert_eq!(resolve(Some(PaneCursor::at(7, 7)), &chrome), Some((1, 1)));
    }

    /// An overlay that suppresses hides the cursor rather than falling through
    /// to the pane behind it, which would show a cursor in a hidden pane.
    #[test]
    fn an_overlay_without_a_cursor_does_not_fall_through() {
        let chrome = ChromeCursorState {
            overlay_pane: Some(PaneCursor::hidden()),
            chrome_cursor: Some((3, 3)),
        };
        assert_eq!(
            resolve(Some(PaneCursor::at(7, 7)), &chrome),
            None,
            "the overlay owns the cursor, including owning it being absent"
        );
    }

    /// Chrome only claims the cursor when no pane wants it — otherwise opening
    /// a dialog over a full-screen editor would yank the cursor out of it.
    #[test]
    fn chrome_claims_the_cursor_only_when_no_pane_does() {
        let chrome = ChromeCursorState {
            overlay_pane: None,
            chrome_cursor: Some((5, 0)),
        };
        assert_eq!(resolve(None, &chrome), Some((5, 0)));

        assert_eq!(
            resolve(Some(PaneCursor::at(2, 2)), &chrome),
            Some((2, 2)),
            "a pane with a cursor keeps it"
        );
        assert_eq!(
            resolve(Some(PaneCursor::hidden()), &chrome),
            None,
            "a pane that hid its cursor is not overridden by chrome"
        );
    }

    #[test]
    fn nothing_anywhere_means_no_cursor() {
        assert_eq!(resolve(None, &ChromeCursorState::default()), None);
    }

    /// A pane reporting no position but not suppressing is not claiming the
    /// cursor, so chrome may have it.
    #[test]
    fn a_pane_without_a_position_leaves_the_cursor_available() {
        let pane = PaneCursor {
            position: None,
            suppressed: false,
        };
        let chrome = ChromeCursorState {
            overlay_pane: None,
            chrome_cursor: Some((8, 1)),
        };
        assert_eq!(resolve(Some(pane), &chrome), Some((8, 1)));
    }
}
