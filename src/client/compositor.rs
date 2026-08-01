//! Finishing the client's frame once chrome and pane content are one picture.
//!
//! The two halves are joined during the render, not here: the server's pane
//! rectangle goes in as a [`crate::ui::PaneBackdrop`] at the point panes would
//! normally be drawn, so notifications, popups, modals and inactive-pane
//! dimming all draw over it exactly as they do on the server.
//!
//! This module used to do the joining, by copying pane cells over the finished
//! chrome buffer. That inverted the z-order: anything the client drew inside
//! the pane rectangle — a context menu, a confirmation dialog, the dim on an
//! unfocused pane — was painted and then immediately erased. What is left here
//! is only what genuinely comes after: turning the buffer into a wire frame,
//! and moving the pane-local cursor into absolute coordinates.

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

/// Turns the rendered chrome buffer into a wire frame and places the cursor.
///
/// The pane content is **already** in `rendered`: it is passed into the render
/// as a [`crate::ui::PaneBackdrop`] so that overlays and dimming, which draw
/// after panes, land on top of it. This used to copy pane cells over the
/// finished chrome instead, which erased every context menu, dialog and dim
/// the client had just drawn.
///
/// `pane_area` is where the pane sits in the client's terminal — the same
/// rectangle the client reported to the server — and is still needed here to
/// translate the pane-local cursor into absolute coordinates.
pub fn finish_frame(
    rendered: &ratatui::buffer::Buffer,
    pane: &FrameData,
    pane_area: Rect,
    cursor: ComposedCursor,
) -> FrameData {
    let mut composed = FrameData::from_ratatui_buffer_with_hyperlinks(rendered, None, &[]);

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

    fn rendered(width: u16, height: u16, fill: &str) -> ratatui::buffer::Buffer {
        let mut buffer = ratatui::buffer::Buffer::empty(Rect::new(0, 0, width, height));
        for y in 0..height {
            for x in 0..width {
                buffer[(x, y)].set_symbol(fill);
            }
        }
        buffer
    }

    fn empty_pane(width: u16, height: u16) -> FrameData {
        FrameData::from_ratatui_buffer_with_hyperlinks(
            &ratatui::buffer::Buffer::empty(Rect::new(0, 0, width, height)),
            None,
            &[],
        )
    }

    fn row(frame: &FrameData, y: u16) -> String {
        frame
            .cells
            .chunks(usize::from(frame.width))
            .nth(usize::from(y))
            .expect("row exists")
            .iter()
            .map(|cell| cell.symbol.as_str())
            .collect()
    }

    /// The rendered buffer is the whole picture by now — pane content included,
    /// because it was laid in during the render. Nothing here may repaint it.
    #[test]
    fn the_rendered_buffer_is_carried_through_unchanged() {
        let composed = finish_frame(
            &rendered(6, 2, "r"),
            &empty_pane(4, 1),
            Rect::new(2, 0, 4, 1),
            ComposedCursor::None,
        );
        assert_eq!(composed.width, 6);
        assert_eq!(row(&composed, 0), "rrrrrr");
        assert_eq!(row(&composed, 1), "rrrrrr");
    }

    /// A pane cursor is pane-local; finishing has to make it absolute or the
    /// cursor lands in the sidebar.
    #[test]
    fn a_pane_cursor_is_translated_into_the_composed_frame() {
        let composed = finish_frame(
            &rendered(10, 3, "c"),
            &empty_pane(7, 2),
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
        let composed = finish_frame(
            &rendered(10, 3, "c"),
            &empty_pane(7, 3),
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

    /// Hyperlinks belong to the pane; the chrome never emits OSC 8.
    #[test]
    fn pane_hyperlinks_are_carried_over() {
        let mut pane = empty_pane(2, 1);
        pane.hyperlinks = vec!["https://example.invalid".to_string()];
        let composed = finish_frame(
            &rendered(4, 1, "c"),
            &pane,
            Rect::new(2, 0, 2, 1),
            ComposedCursor::None,
        );
        assert_eq!(composed.hyperlinks, vec!["https://example.invalid"]);
    }
}
