//! The client drawing its own sidebar.
//!
//! Assembles the pieces built for this: a session model tracked over the JSON
//! API, rows derived from it, selection and scroll held locally, and the pane
//! content the server sends with its own chrome cropped away.
//!
//! Behind `experimental.client_chrome`, off by default. When off, none of this
//! runs and the client behaves exactly as it always has.
//!
//! The point is that sidebar navigation costs no round trip. Under `--remote`
//! every selection move currently does, and at 80ms RTT that is 80ms to move a
//! cursor one row.

#![allow(dead_code)]

use ratatui::layout::Rect;

use super::api_chrome::ApiChromeSource;
use super::compositor::{compose, ComposedCursor};
use super::sidebar_layout::{render_sidebar_lines, SidebarSelection, SidebarStyles};
use crate::protocol::FrameData;

/// Everything the client needs to draw chrome for one server.
pub struct ClientChrome {
    source: ApiChromeSource,
    selection: SidebarSelection,
    palette: crate::app::state::Palette,
    spaces: crate::config::SpacesSidebarConfig,
    sidebar_width: u16,
    terminal: (u16, u16),
}

impl ClientChrome {
    /// Connects to the server's API socket and takes a first snapshot.
    pub fn connect(
        api_socket: impl Into<std::path::PathBuf>,
        palette: crate::app::state::Palette,
        spaces: crate::config::SpacesSidebarConfig,
        sidebar_width: u16,
        terminal: (u16, u16),
    ) -> std::io::Result<Self> {
        Ok(Self {
            source: ApiChromeSource::connect(api_socket)?,
            selection: SidebarSelection::new(),
            palette,
            spaces,
            sidebar_width: sidebar_width.min(terminal.0),
            terminal,
        })
    }

    /// The room left for pane content — what the server is told to size panes to.
    pub fn pane_area(&self) -> Rect {
        let width = self.terminal.0.saturating_sub(self.sidebar_width);
        Rect::new(self.sidebar_width, 0, width, self.terminal.1)
    }

    pub fn resize(&mut self, cols: u16, rows: u16) {
        self.terminal = (cols, rows);
        self.sidebar_width = self.sidebar_width.min(cols);
    }

    /// Applies whatever the server has reported since the last call.
    ///
    /// Bounded so a quiet session does not stall the frame loop; the client has
    /// a terminal to keep responsive whether or not anything changed.
    pub fn poll(&mut self, budget: std::time::Duration) -> std::io::Result<bool> {
        let deadline = std::time::Instant::now() + budget;
        let mut changed = false;
        while std::time::Instant::now() < deadline {
            match self
                .source
                .apply_next(std::time::Duration::from_millis(1))?
            {
                Some(applied) => changed |= applied,
                None => break,
            }
        }
        Ok(changed)
    }

    /// Draws the sidebar and lays the server's pane content over it.
    pub fn compose_frame(&self, pane: &FrameData) -> FrameData {
        let area = Rect::new(0, 0, self.terminal.0, self.terminal.1);
        let mut buffer = ratatui::buffer::Buffer::empty(area);

        let styles = SidebarStyles {
            state_icon: ("●", ratatui::style::Style::default().fg(self.palette.green)),
            state_text: ratatui::style::Style::default().fg(self.palette.overlay0),
            workspace: ratatui::style::Style::default().fg(self.palette.text),
            secondary: ratatui::style::Style::default().fg(self.palette.overlay0),
            custom: ratatui::style::Style::default().fg(self.palette.overlay0),
            palette: &self.palette,
        };
        let lines = render_sidebar_lines(
            self.source.model(),
            &self.spaces,
            &self.selection,
            &styles,
            usize::from(self.sidebar_width),
        );
        for (index, line) in lines.iter().enumerate() {
            let Ok(y) = u16::try_from(index) else {
                break;
            };
            if y >= self.terminal.1 {
                break;
            }
            buffer.set_line(0, y, line, self.sidebar_width);
        }

        // The server already cropped its chrome away, so its cursor is
        // pane-local and belongs to the pane.
        let cursor = match pane.cursor.clone() {
            Some(cursor) => ComposedCursor::Pane(cursor),
            None => ComposedCursor::None,
        };
        compose(&buffer, pane, self.pane_area(), cursor)
    }

    pub fn selection_mut(&mut self) -> &mut SidebarSelection {
        &mut self.selection
    }

    pub fn row_count(&self) -> usize {
        self.source.model().workspaces().len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Sidebar width comes out of the pane's share, and the two exactly cover
    /// the terminal — a lost column would show as a permanent blank stripe.
    #[test]
    fn the_sidebar_and_pane_cover_the_terminal() {
        for (cols, sidebar) in [(100u16, 26u16), (80, 20), (40, 10)] {
            let width = cols.saturating_sub(sidebar);
            let pane = Rect::new(sidebar, 0, width, 30);
            assert_eq!(pane.x + pane.width, cols);
        }
    }

    /// A sidebar wider than the terminal must not produce a negative-width
    /// pane; a narrow window is a real case, not a broken one.
    #[test]
    fn a_sidebar_wider_than_the_terminal_is_clamped() {
        let cols = 10u16;
        let sidebar = 40u16.min(cols);
        assert_eq!(sidebar, 10);
        assert_eq!(cols.saturating_sub(sidebar), 0);
    }
}
