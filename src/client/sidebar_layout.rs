//! Client-owned sidebar presentation: which rows exist, which is selected, and
//! where the viewport sits.
//!
//! This is the half of chrome that must **never** reach the server. Selection
//! and scroll are what a user moves constantly, and under `--remote` every such
//! move currently costs a round trip — measured at ~1 KB of diffed output per
//! interaction, which is cheap in bytes but still a full round trip, so at 80ms
//! RTT it is 80ms of latency for a cursor moving one row.
//!
//! Keeping this state client-side is the entire responsiveness argument for
//! client-drawn chrome. The types here enforce it structurally: nothing in this
//! module can reach a transport, so no selection movement *can* issue a request.
//!
//! Row content comes from [`super::sidebar_source`]; this module only orders,
//! selects and scrolls it.

#![allow(dead_code)]

use super::session_model::SessionModel;
use super::sidebar_source::{space_row_sources, SpaceRowSource};

/// One sidebar row, ready for a renderer to draw.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SidebarRow {
    pub source: SpaceRowSource,
    pub selected: bool,
}

/// Selection and viewport, owned entirely by the client.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SidebarSelection {
    selected: usize,
    scroll_offset: usize,
}

impl SidebarSelection {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn selected(&self) -> usize {
        self.selected
    }

    pub fn scroll_offset(&self) -> usize {
        self.scroll_offset
    }

    /// Moves down one row, stopping at the last. Returns whether it moved.
    ///
    /// Stops rather than wrapping: the incumbent sidebar does not wrap, and a
    /// client that wrapped would feel different from the same list drawn
    /// server-side.
    pub fn select_next(&mut self, row_count: usize) -> bool {
        if row_count == 0 || self.selected + 1 >= row_count {
            return false;
        }
        self.selected += 1;
        true
    }

    /// Moves up one row, stopping at the first. Returns whether it moved.
    pub fn select_previous(&mut self, _row_count: usize) -> bool {
        if self.selected == 0 {
            return false;
        }
        self.selected -= 1;
        true
    }

    pub fn select(&mut self, index: usize, row_count: usize) -> bool {
        let clamped = index.min(row_count.saturating_sub(1));
        if row_count == 0 || clamped == self.selected {
            return false;
        }
        self.selected = clamped;
        true
    }

    /// Keeps the selection inside a viewport of `viewport_rows`, scrolling the
    /// minimum distance needed.
    pub fn ensure_visible(&mut self, viewport_rows: usize, row_count: usize) {
        if viewport_rows == 0 || row_count == 0 {
            self.scroll_offset = 0;
            return;
        }
        // Never leave blank space below when there is more list above.
        let max_offset = row_count.saturating_sub(viewport_rows);
        if self.selected < self.scroll_offset {
            self.scroll_offset = self.selected;
        } else if self.selected >= self.scroll_offset + viewport_rows {
            self.scroll_offset = self.selected + 1 - viewport_rows;
        }
        self.scroll_offset = self.scroll_offset.min(max_offset);
    }

    /// Re-clamps after the row list changes underneath the selection, e.g. when
    /// the workspace the user was on is closed on another client.
    pub fn clamp_to(&mut self, row_count: usize) {
        if row_count == 0 {
            self.selected = 0;
            self.scroll_offset = 0;
            return;
        }
        self.selected = self.selected.min(row_count - 1);
        self.scroll_offset = self.scroll_offset.min(row_count - 1);
    }
}

/// Builds the rows a renderer draws, in server order, with the client's
/// selection applied.
pub fn sidebar_rows(model: &SessionModel, selection: &SidebarSelection) -> Vec<SidebarRow> {
    space_row_sources(model)
        .into_iter()
        .enumerate()
        .map(|(index, source)| SidebarRow {
            source,
            selected: index == selection.selected(),
        })
        .collect()
}

/// The rows currently inside the viewport, for a renderer that draws only what
/// it can show.
pub fn visible_rows(
    rows: &[SidebarRow],
    selection: &SidebarSelection,
    viewport_rows: usize,
) -> Vec<SidebarRow> {
    rows.iter()
        .skip(selection.scroll_offset())
        .take(viewport_rows)
        .cloned()
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn model_with(labels: &[&str]) -> SessionModel {
        let workspaces = labels
            .iter()
            .enumerate()
            .map(|(i, label)| {
                serde_json::from_value(json!({
                    "workspace_id": format!("w{}", i + 1),
                    "number": i + 1,
                    "label": label,
                    "focused": i == 0,
                    "pane_count": 1,
                    "tab_count": 1,
                    "active_tab_id": format!("w{}:t1", i + 1),
                    "agent_status": "unknown",
                }))
                .expect("workspace fixture")
            })
            .collect();
        let mut model = SessionModel::new();
        model.reset_to_snapshot(workspaces, Vec::new(), Vec::new());
        model
    }

    #[test]
    fn rows_follow_server_order_with_selection_applied() {
        let model = model_with(&["alpha", "beta", "gamma"]);
        let mut selection = SidebarSelection::new();
        selection.select(1, 3);
        let rows = sidebar_rows(&model, &selection);
        assert_eq!(
            rows.iter()
                .map(|r| r.source.label.as_str())
                .collect::<Vec<_>>(),
            vec!["alpha", "beta", "gamma"]
        );
        assert_eq!(
            rows.iter().map(|r| r.selected).collect::<Vec<_>>(),
            vec![false, true, false]
        );
    }

    /// Plan criterion 8. Selection is pure client state: moving it changes
    /// nothing the server owns. The type system carries the real guarantee —
    /// nothing in this module can reach a transport — and this pins the
    /// observable half.
    #[test]
    fn moving_the_selection_does_not_touch_server_state() {
        let model = model_with(&["alpha", "beta", "gamma"]);
        let before = model.clone();
        let mut selection = SidebarSelection::new();

        assert!(selection.select_next(3));
        assert!(selection.select_next(3));
        assert!(selection.select_previous(3));
        selection.ensure_visible(2, 3);

        assert_eq!(
            model, before,
            "sidebar navigation must not mutate the session model"
        );
        assert_eq!(selection.selected(), 1);
    }

    #[test]
    fn selection_stops_at_the_ends_rather_than_wrapping() {
        let mut selection = SidebarSelection::new();
        assert!(!selection.select_previous(3), "already at the top");
        assert!(selection.select_next(3));
        assert!(selection.select_next(3));
        assert!(!selection.select_next(3), "already at the bottom");
        assert_eq!(selection.selected(), 2);
    }

    #[test]
    fn selection_is_inert_on_an_empty_sidebar() {
        let mut selection = SidebarSelection::new();
        assert!(!selection.select_next(0));
        assert!(!selection.select(5, 0));
        selection.ensure_visible(10, 0);
        assert_eq!(selection.selected(), 0);
        assert_eq!(selection.scroll_offset(), 0);
    }

    #[test]
    fn scrolling_follows_the_selection_down_and_back_up() {
        let mut selection = SidebarSelection::new();
        let rows = 10;
        let viewport = 3;

        for _ in 0..4 {
            selection.select_next(rows);
        }
        selection.ensure_visible(viewport, rows);
        assert_eq!(selection.selected(), 4);
        assert_eq!(
            selection.scroll_offset(),
            2,
            "should scroll the minimum needed to reveal the selection"
        );

        for _ in 0..4 {
            selection.select_previous(rows);
        }
        selection.ensure_visible(viewport, rows);
        assert_eq!(selection.scroll_offset(), 0);
    }

    /// Scrolling must not leave blank space below while list remains above.
    #[test]
    fn scroll_offset_never_exceeds_the_last_full_page() {
        let mut selection = SidebarSelection::new();
        selection.select(9, 10);
        selection.ensure_visible(4, 10);
        assert_eq!(
            selection.scroll_offset(),
            6,
            "10 rows, 4 visible => last page starts at 6"
        );
    }

    #[test]
    fn a_viewport_larger_than_the_list_does_not_scroll() {
        let mut selection = SidebarSelection::new();
        selection.select(2, 3);
        selection.ensure_visible(10, 3);
        assert_eq!(selection.scroll_offset(), 0);
    }

    /// Another client closing the workspace the user was on must not leave the
    /// selection pointing past the end.
    #[test]
    fn selection_reclamps_when_rows_disappear_underneath_it() {
        let mut selection = SidebarSelection::new();
        selection.select(4, 5);
        selection.clamp_to(2);
        assert_eq!(selection.selected(), 1);

        selection.clamp_to(0);
        assert_eq!(selection.selected(), 0);
        assert_eq!(selection.scroll_offset(), 0);
    }

    #[test]
    fn visible_rows_are_the_window_the_renderer_draws() {
        let model = model_with(&["a", "b", "c", "d", "e"]);
        let mut selection = SidebarSelection::new();
        selection.select(4, 5);
        selection.ensure_visible(2, 5);
        let rows = sidebar_rows(&model, &selection);
        let visible = visible_rows(&rows, &selection, 2);
        assert_eq!(
            visible
                .iter()
                .map(|r| r.source.label.as_str())
                .collect::<Vec<_>>(),
            vec!["d", "e"]
        );
        assert!(visible.last().expect("a visible row").selected);
    }
}
