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

/// Renders one row's resolved tokens to text, matching the server's own
/// formatting: `separator` between tokens, arrows for upstream counts, and
/// zero counts omitted rather than shown as `↑0`.
///
/// Width budgeting is deliberately absent. The server truncates each token to a
/// per-token budget derived from the sidebar's laid-out width; that belongs
/// with the renderer that knows the width, so this produces the untruncated
/// form. `state_icon` is passed in because which glyph represents a state is
/// client configuration, not something the model decides.
pub fn row_text(tokens: &[crate::ui::sidebar::tokens::ResolvedToken], state_icon: &str) -> String {
    use crate::ui::sidebar::tokens::{separator, ResolvedTokenKind};

    let mut out = String::new();
    for (index, token) in tokens.iter().enumerate() {
        if index > 0 {
            out.push_str(separator(&tokens[index - 1], token));
        }
        match &token.kind {
            ResolvedTokenKind::StateIcon => out.push_str(state_icon),
            ResolvedTokenKind::GitStatus { ahead, behind } => {
                if *ahead > 0 {
                    out.push_str(&format!("↑{ahead}"));
                }
                if *ahead > 0 && *behind > 0 {
                    out.push(' ');
                }
                if *behind > 0 {
                    out.push_str(&format!("↓{behind}"));
                }
            }
            ResolvedTokenKind::StateText(text)
            | ResolvedTokenKind::Workspace(text)
            | ResolvedTokenKind::Tab(text)
            | ResolvedTokenKind::Pane(text)
            | ResolvedTokenKind::Agent(text)
            | ResolvedTokenKind::TerminalTitle(text)
            | ResolvedTokenKind::Cwd(text)
            | ResolvedTokenKind::Branch(text)
            | ResolvedTokenKind::Custom(text) => out.push_str(text),
        }
    }
    out
}

#[cfg(test)]
mod row_text_tests {
    use super::*;
    use crate::ui::sidebar::tokens::{ResolvedToken, ResolvedTokenKind};

    fn tok(kind: ResolvedTokenKind) -> ResolvedToken {
        ResolvedToken::unstyled(kind)
    }

    #[test]
    fn tokens_are_joined_with_the_servers_separator() {
        let row = vec![
            tok(ResolvedTokenKind::Workspace("alpha".into())),
            tok(ResolvedTokenKind::Branch("main".into())),
        ];
        assert_eq!(row_text(&row, "●"), "alpha · main");
    }

    /// The icon is followed by a plain space, not the middle dot.
    #[test]
    fn the_state_icon_uses_a_plain_space() {
        let row = vec![
            tok(ResolvedTokenKind::StateIcon),
            tok(ResolvedTokenKind::Workspace("alpha".into())),
        ];
        assert_eq!(row_text(&row, "●"), "● alpha");
    }

    #[test]
    fn upstream_counts_render_as_arrows() {
        let row = vec![
            tok(ResolvedTokenKind::Workspace("alpha".into())),
            tok(ResolvedTokenKind::GitStatus {
                ahead: 2,
                behind: 3,
            }),
        ];
        assert_eq!(row_text(&row, "●"), "alpha ↑2 ↓3");
    }

    /// Zero counts are omitted rather than shown, matching the server, so a
    /// branch level with upstream reads as a bare branch name.
    #[test]
    fn zero_counts_are_omitted() {
        let ahead_only = vec![tok(ResolvedTokenKind::GitStatus {
            ahead: 4,
            behind: 0,
        })];
        assert_eq!(row_text(&ahead_only, "●"), "↑4");

        let behind_only = vec![tok(ResolvedTokenKind::GitStatus {
            ahead: 0,
            behind: 7,
        })];
        assert_eq!(row_text(&behind_only, "●"), "↓7");

        let level = vec![tok(ResolvedTokenKind::GitStatus {
            ahead: 0,
            behind: 0,
        })];
        assert_eq!(row_text(&level, "●"), "");
    }

    #[test]
    fn an_empty_row_renders_as_nothing() {
        assert_eq!(row_text(&[], "●"), "");
    }
}

/// Renders the whole sidebar client-side, from the API model to finished text.
///
/// This is the full chain in one call — model → row sources → resolved tokens →
/// text — and exists mainly so it can be exercised end to end. A real renderer
/// wants spans and widths rather than strings, but every decision above the
/// styling layer is made here.
pub fn render_sidebar_text(
    model: &SessionModel,
    config: &crate::config::SpacesSidebarConfig,
    selection: &SidebarSelection,
    state_icon: &str,
) -> Vec<String> {
    use crate::ui::sidebar::tokens::{space_rows, SpaceTokenContext};

    let mut lines = Vec::new();
    for row in sidebar_rows(model, selection) {
        let cwd = row.source.cwd.as_ref().map(std::path::PathBuf::from);
        let resolved = space_rows(
            config,
            SpaceTokenContext {
                workspace: &row.source.label,
                branch: row.source.branch.as_deref(),
                cwd: cwd.as_deref(),
                state_text: row.source.state_text,
                ahead_behind: row.source.ahead_behind,
                tokens: &row.source.tokens,
                suppress_git_details: false,
            },
        );
        for token_row in resolved {
            lines.push(row_text(&token_row, state_icon));
        }
    }
    lines
}

#[cfg(test)]
mod end_to_end_tests {
    use super::*;
    use crate::config::{SpaceSidebarToken, SpacesSidebarConfig};
    use serde_json::json;

    fn model() -> SessionModel {
        let workspaces = vec![
            serde_json::from_value(json!({
                "workspace_id": "w1", "number": 1, "label": "alpha", "focused": true,
                "pane_count": 1, "tab_count": 1, "active_tab_id": "w1:t1",
                "agent_status": "working",
                "git": {"branch": "main", "ahead": 2, "behind": 3},
                "cwd": "/home/dev/alpha",
            }))
            .expect("workspace"),
            serde_json::from_value(json!({
                "workspace_id": "w2", "number": 2, "label": "beta", "focused": false,
                "pane_count": 1, "tab_count": 1, "active_tab_id": "w2:t1",
                "agent_status": "done",
                "git": {"branch": "release"},
            }))
            .expect("workspace"),
        ];
        let mut model = SessionModel::new();
        model.reset_to_snapshot(workspaces, Vec::new(), Vec::new());
        model
    }

    fn config() -> SpacesSidebarConfig {
        SpacesSidebarConfig {
            rows: vec![
                vec![SpaceSidebarToken::StateIcon, SpaceSidebarToken::Workspace],
                vec![SpaceSidebarToken::Branch, SpaceSidebarToken::GitStatus],
                vec![SpaceSidebarToken::StateText],
            ],
            ..Default::default()
        }
    }

    /// The whole client-side chain, with nothing from the server but its JSON.
    #[test]
    fn the_full_chain_renders_a_sidebar_from_api_data_alone() {
        let lines = render_sidebar_text(&model(), &config(), &SidebarSelection::new(), "●");
        assert_eq!(
            lines,
            vec![
                "● alpha",
                "main ↑2 ↓3",
                "working",
                "● beta",
                "release",
                "done",
            ]
        );
    }

    /// A workspace level with upstream drops the counts entirely rather than
    /// rendering an empty arrow pair — the row is just the branch.
    #[test]
    fn a_workspace_without_upstream_counts_shows_only_its_branch() {
        let lines = render_sidebar_text(&model(), &config(), &SidebarSelection::new(), "●");
        assert!(
            lines.contains(&"release".to_string()),
            "expected a bare branch row, got {lines:?}"
        );
    }

    #[test]
    fn an_empty_session_renders_nothing() {
        let model = SessionModel::new();
        assert!(render_sidebar_text(&model, &config(), &SidebarSelection::new(), "●").is_empty());
    }
}
