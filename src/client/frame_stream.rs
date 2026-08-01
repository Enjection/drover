//! The client's half of the delta encoding.
//!
//! A client that asked for [`RenderEncoding::SemanticDelta`] is sent a whole
//! frame once and then only what changes, so it has to keep the last frame
//! around to change.
//!
//! This resolves a delta into the frame it describes the moment it arrives,
//! before anything else in the client sees it. That placement is load-bearing
//! rather than tidy. Each delta describes the frame the one before it produced,
//! so a chain of them cannot be thinned — but the connection inbox exists
//! precisely to thin renders, keeping only the newest when the client falls
//! behind. Frames may be dropped that way and nothing is lost. Deltas may not.
//!
//! Absorbing first means the inbox only ever holds whole frames, so it keeps
//! coalescing exactly as it did, and nothing downstream — compositing,
//! arbitration, repaint replay — has to know which encoding a server
//! negotiated.
//!
//! [`RenderEncoding::SemanticDelta`]: crate::protocol::RenderEncoding::SemanticDelta

use crate::protocol::{FrameData, ServerMessage};

/// Resolves a render message against one connection's baseline.
///
/// Returns the message to act on, with any delta already turned into the frame
/// it describes. `None` means a delta arrived that this client cannot place —
/// no baseline, or one of another size — so its picture and that server's have
/// parted. Nothing is drawn, and the baseline is dropped so the deltas that
/// follow are refused too rather than quietly landing on a frame the server
/// stopped describing.
pub(crate) fn absorb_pane_render(
    baseline: &mut Option<FrameData>,
    message: ServerMessage,
) -> Option<ServerMessage> {
    match message {
        ServerMessage::Frame(frame) => {
            *baseline = Some(frame.clone());
            Some(ServerMessage::Frame(frame))
        }
        ServerMessage::FrameDelta(delta) => {
            let rebuilt = baseline
                .as_ref()
                .and_then(|baseline| crate::protocol::frame_delta::apply(baseline, &delta));
            match rebuilt {
                Some(frame) => {
                    *baseline = Some(frame.clone());
                    Some(ServerMessage::Frame(frame))
                }
                None => {
                    *baseline = None;
                    None
                }
            }
        }
        other => Some(other),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{CellData, CellPatch, CursorState, FrameDelta};

    fn cell(symbol: &str) -> CellData {
        CellData {
            symbol: symbol.to_owned(),
            fg: 7,
            bg: 0,
            modifier: 0,
            skip: false,
            hyperlink: None,
        }
    }

    fn frame(width: u16, height: u16, fill: &str) -> FrameData {
        FrameData {
            cells: vec![cell(fill); width as usize * height as usize],
            width,
            height,
            cursor: Some(CursorState {
                x: 0,
                y: 0,
                visible: true,
                shape: 0,
            }),
            hyperlinks: Vec::new(),
            graphics: Vec::new(),
        }
    }

    fn patch(x: u16, y: u16, symbol: &str) -> ServerMessage {
        ServerMessage::FrameDelta(FrameDelta {
            width: 4,
            height: 3,
            scroll: 0,
            cells: vec![CellPatch {
                x,
                y,
                cell: cell(symbol),
            }],
            cursor: None,
            hyperlinks: Vec::new(),
            graphics: Vec::new(),
        })
    }

    fn shown(message: Option<ServerMessage>) -> FrameData {
        match message {
            Some(ServerMessage::Frame(frame)) => frame,
            other => panic!("expected a frame to draw, got {other:?}"),
        }
    }

    #[test]
    fn a_delta_lands_on_the_frame_before_it() {
        let mut baseline = None;
        absorb_pane_render(&mut baseline, ServerMessage::Frame(frame(4, 3, "a")));

        let drawn = shown(absorb_pane_render(&mut baseline, patch(1, 1, "Z")));
        assert_eq!(drawn.cells[4 + 1].symbol, "Z");
        assert_eq!(drawn.cells[0].symbol, "a", "the rest is untouched");
    }

    /// Each delta describes the frame the last one produced, so they have to
    /// accumulate rather than each re-apply to the original.
    #[test]
    fn deltas_accumulate() {
        let mut baseline = None;
        absorb_pane_render(&mut baseline, ServerMessage::Frame(frame(4, 3, "a")));
        absorb_pane_render(&mut baseline, patch(0, 0, "X"));
        let drawn = shown(absorb_pane_render(&mut baseline, patch(1, 0, "Y")));

        assert_eq!(drawn.cells[0].symbol, "X", "the first change survives");
        assert_eq!(drawn.cells[1].symbol, "Y");
    }

    /// Drawing a delta with nothing to apply it to would put whatever the
    /// patch happens to contain on screen and blank the rest.
    #[test]
    fn a_delta_with_no_baseline_is_refused() {
        let mut baseline = None;
        assert!(absorb_pane_render(&mut baseline, patch(0, 0, "Z")).is_none());
    }

    /// A baseline of another size means the two ends disagree about what is on
    /// screen, which no later delta repairs.
    #[test]
    fn a_delta_that_does_not_fit_the_baseline_is_refused() {
        let mut baseline = None;
        absorb_pane_render(&mut baseline, ServerMessage::Frame(frame(8, 3, "a")));
        assert!(absorb_pane_render(&mut baseline, patch(0, 0, "Z")).is_none());
    }

    /// Once the two ends have parted, later deltas describe a frame this client
    /// never had. Keeping the old baseline would let them apply cleanly and
    /// draw something plausible that is simply wrong.
    #[test]
    fn a_refused_delta_takes_the_baseline_with_it() {
        let mut baseline = None;
        absorb_pane_render(&mut baseline, ServerMessage::Frame(frame(8, 3, "a")));
        absorb_pane_render(&mut baseline, patch(0, 0, "Z"));

        assert!(baseline.is_none(), "the baseline is dropped");
        assert!(
            absorb_pane_render(
                &mut baseline,
                ServerMessage::FrameDelta(FrameDelta {
                    width: 8,
                    height: 3,
                    scroll: 0,
                    cells: Vec::new(),
                    cursor: None,
                    hyperlinks: Vec::new(),
                    graphics: Vec::new(),
                })
            )
            .is_none(),
            "a correctly sized delta must still be refused until a frame arrives"
        );
    }

    /// A whole frame is how a server restarts the stream, so it must clear
    /// whatever went wrong before it.
    #[test]
    fn a_whole_frame_restarts_a_broken_stream() {
        let mut baseline = None;
        absorb_pane_render(&mut baseline, ServerMessage::Frame(frame(8, 3, "a")));
        absorb_pane_render(&mut baseline, patch(0, 0, "Z"));

        absorb_pane_render(&mut baseline, ServerMessage::Frame(frame(4, 3, "b")));
        let drawn = shown(absorb_pane_render(&mut baseline, patch(0, 0, "Z")));
        assert_eq!(drawn.width, 4);
        assert_eq!(drawn.cells[1].symbol, "b");
    }

    /// Everything that is not a frame passes through untouched; this sits on
    /// the path every render message takes.
    #[test]
    fn other_messages_are_left_alone() {
        let mut baseline = None;
        let passed = absorb_pane_render(
            &mut baseline,
            ServerMessage::WindowTitle {
                title: Some("t".to_owned()),
            },
        );
        assert!(matches!(passed, Some(ServerMessage::WindowTitle { .. })));
        assert!(baseline.is_none());
    }
}
