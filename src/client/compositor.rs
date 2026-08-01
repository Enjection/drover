//! Putting client-drawn chrome and server-drawn pane content into one frame.
//!
//! A client that draws its own chrome has two halves of a screen: chrome it
//! rendered locally, and a pane rectangle the server sent with no chrome in it.
//! The terminal wants one picture, so they are composed here.
//!
//! Chrome is the base and pane content is laid over it, rather than the other
//! way round. A pane is the thing whose exact cells matter — it is somebody's
//! editor — so it must not be clipped by chrome that happens to overlap.

use ratatui::layout::Rect;

use crate::protocol::{CursorState, FrameData};

/// Where the cursor should end up in the composed frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ComposedCursor {
    /// The pane owns it; coordinates are pane-local and get translated.
    Pane(CursorState),
    /// The client's chrome owns it; coordinates are already absolute.
    #[cfg(test)]
    Chrome(CursorState),
    None,
}

/// Lays pane content over locally drawn chrome.
///
/// `pane_area` is where the pane sits in the client's terminal — the same
/// rectangle the client reported to the server, so the pane arrives already the
/// right size. Content beyond the chrome buffer is dropped rather than
/// wrapping, which is what a stale size would otherwise cause.
pub fn compose(
    chrome: &ratatui::buffer::Buffer,
    pane: &FrameData,
    pane_area: Rect,
    cursor: ComposedCursor,
) -> FrameData {
    // Composed in FrameData space rather than by converting pane cells back
    // into ratatui cells: the wire form is what both halves already speak, and
    // a round trip through the other representation would be a second place for
    // colour and modifier handling to disagree.
    let mut composed = FrameData::from_ratatui_buffer_with_hyperlinks(chrome, None, &[]);

    for row in 0..pane.height {
        let y = pane_area.y.saturating_add(row);
        if y >= composed.height {
            break;
        }
        for column in 0..pane.width {
            let x = pane_area.x.saturating_add(column);
            if x >= composed.width {
                break;
            }
            let Some(cell) = pane
                .cells
                .get(usize::from(row) * usize::from(pane.width) + usize::from(column))
            else {
                continue;
            };
            let index = usize::from(y) * usize::from(composed.width) + usize::from(x);
            if let Some(slot) = composed.cells.get_mut(index) {
                *slot = cell.clone();
            }
        }
    }

    composed.cursor = match cursor {
        ComposedCursor::Pane(cursor) => Some(CursorState {
            x: pane_area.x.saturating_add(cursor.x),
            y: pane_area.y.saturating_add(cursor.y),
            ..cursor
        }),
        #[cfg(test)]
        ComposedCursor::Chrome(cursor) => Some(cursor),
        ComposedCursor::None => None,
    };
    composed.hyperlinks = pane.hyperlinks.clone();
    composed
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chrome(width: u16, height: u16, fill: &str) -> ratatui::buffer::Buffer {
        let mut buffer = ratatui::buffer::Buffer::empty(Rect::new(0, 0, width, height));
        for y in 0..height {
            for x in 0..width {
                buffer[(x, y)].set_symbol(fill);
            }
        }
        buffer
    }

    fn pane(width: u16, height: u16, fill: &str) -> FrameData {
        let mut buffer = ratatui::buffer::Buffer::empty(Rect::new(0, 0, width, height));
        for y in 0..height {
            for x in 0..width {
                buffer[(x, y)].set_symbol(fill);
            }
        }
        FrameData::from_ratatui_buffer_with_hyperlinks(&buffer, None, &[])
    }

    fn row(frame: &FrameData, row: u16) -> String {
        frame
            .cells
            .chunks(usize::from(frame.width))
            .nth(usize::from(row))
            .expect("row exists")
            .iter()
            .map(|cell| cell.symbol.as_str())
            .collect()
    }

    #[test]
    fn pane_content_lands_at_its_offset() {
        let composed = compose(
            &chrome(10, 3, "c"),
            &pane(7, 3, "p"),
            Rect::new(3, 0, 7, 3),
            ComposedCursor::None,
        );
        assert_eq!(composed.width, 10);
        assert_eq!(row(&composed, 0), "cccppppppp");
    }

    /// Chrome outside the pane must survive — that is the sidebar.
    #[test]
    fn chrome_outside_the_pane_is_preserved() {
        let composed = compose(
            &chrome(10, 2, "c"),
            &pane(4, 1, "p"),
            Rect::new(6, 1, 4, 1),
            ComposedCursor::None,
        );
        assert_eq!(
            row(&composed, 0),
            "cccccccccc",
            "untouched row stays chrome"
        );
        assert_eq!(row(&composed, 1), "ccccccpppp");
    }

    /// A pane cursor is pane-local; composing has to make it absolute or the
    /// cursor lands in the sidebar.
    #[test]
    fn a_pane_cursor_is_translated_into_the_composed_frame() {
        let composed = compose(
            &chrome(10, 3, "c"),
            &pane(7, 3, "p"),
            Rect::new(3, 1, 7, 2),
            ComposedCursor::Pane(CursorState {
                x: 2,
                y: 1,
                visible: true,
                shape: Default::default(),
            }),
        );
        let cursor = composed.cursor.expect("cursor is present");
        assert_eq!((cursor.x, cursor.y), (5, 2));
        assert!(cursor.visible);
    }

    /// A chrome cursor is already absolute — translating it would move it.
    #[test]
    fn a_chrome_cursor_is_left_where_it_is() {
        let composed = compose(
            &chrome(10, 3, "c"),
            &pane(7, 3, "p"),
            Rect::new(3, 0, 7, 3),
            ComposedCursor::Chrome(CursorState {
                x: 1,
                y: 2,
                visible: true,
                shape: Default::default(),
            }),
        );
        let cursor = composed.cursor.expect("cursor is present");
        assert_eq!((cursor.x, cursor.y), (1, 2));
    }

    /// A pane bigger than the room left for it must be clipped, not wrapped —
    /// a client's reported size can lag a resize, and wrapping would scramble
    /// the whole frame rather than lose an edge.
    #[test]
    fn an_oversized_pane_is_clipped_not_wrapped() {
        let composed = compose(
            &chrome(6, 2, "c"),
            &pane(10, 4, "p"),
            Rect::new(2, 0, 10, 4),
            ComposedCursor::None,
        );
        assert_eq!(composed.width, 6);
        assert_eq!(composed.height, 2);
        assert_eq!(row(&composed, 0), "ccpppp");
        assert_eq!(row(&composed, 1), "ccpppp");
    }

    #[test]
    fn an_empty_pane_leaves_chrome_alone() {
        let composed = compose(
            &chrome(5, 2, "c"),
            &pane(0, 0, "p"),
            Rect::new(2, 0, 0, 0),
            ComposedCursor::None,
        );
        assert_eq!(row(&composed, 0), "ccccc");
    }
}
