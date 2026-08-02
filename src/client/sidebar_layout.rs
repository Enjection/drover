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

// Production draws the tree, which uses part of this module — row spans, hit
// testing, the text helpers. The rest is the older flat-list model, kept
// because tests pin the row and text contracts through it. Gating each item
// separately would scatter cfg attributes through what is otherwise a cohesive
// layout toolkit, so the allowance is stated once, here.
#![cfg_attr(not(test), allow(dead_code))]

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
        model.reset_to_snapshot(workspaces, Vec::new(), Vec::new(), Vec::new());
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
/// Fitting into `max_width` uses `tokens::token_layout` — the *same* allocation
/// the server renderer uses, not a second implementation. Truncation rules
/// drift silently, so there is deliberately only one.
///
/// `state_icon` is passed in because which glyph represents a state is client
/// configuration, not something the model decides.
///
/// This is a second formatting path alongside [`sidebar_row_spans`], kept
/// because a palette-free text form is useful on its own. The two are pinned
/// together by `span_tests::spans_carry_the_same_text_as_the_text_renderer`, so
/// they cannot drift unnoticed.
pub fn row_text(
    tokens: &[crate::ui::sidebar::tokens::ResolvedToken],
    state_icon: &str,
    max_width: usize,
) -> String {
    use crate::ui::sidebar::tokens::{fit_path, separator, token_layout, ResolvedTokenKind};
    use crate::ui::text::{display_width, truncate_end};

    let layout = token_layout(tokens, display_width(state_icon), max_width);
    let mut out = String::new();
    for (position, index) in layout.visible_indices.iter().copied().enumerate() {
        let token = &tokens[index];
        if position > 0 {
            let previous = &tokens[layout.visible_indices[position - 1]];
            out.push_str(separator(previous, token));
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
            // A path's tail identifies it, so narrow the parents rather than
            // clipping the end — same choice the server makes.
            ResolvedTokenKind::Cwd(text) => out.push_str(&fit_path(text, layout.budgets[index])),
            ResolvedTokenKind::StateText(text)
            | ResolvedTokenKind::Workspace(text)
            | ResolvedTokenKind::Tab(text)
            | ResolvedTokenKind::Pane(text)
            | ResolvedTokenKind::Agent(text)
            | ResolvedTokenKind::TerminalTitle(text)
            | ResolvedTokenKind::Branch(text)
            | ResolvedTokenKind::Custom(text) => {
                out.push_str(&truncate_end(text, layout.budgets[index]))
            }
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
        assert_eq!(row_text(&row, "●", 80), "alpha · main");
    }

    /// The icon is followed by a plain space, not the middle dot.
    #[test]
    fn the_state_icon_uses_a_plain_space() {
        let row = vec![
            tok(ResolvedTokenKind::StateIcon),
            tok(ResolvedTokenKind::Workspace("alpha".into())),
        ];
        assert_eq!(row_text(&row, "●", 80), "● alpha");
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
        assert_eq!(row_text(&row, "●", 80), "alpha ↑2 ↓3");
    }

    /// Zero counts are omitted rather than shown, matching the server, so a
    /// branch level with upstream reads as a bare branch name.
    #[test]
    fn zero_counts_are_omitted() {
        let ahead_only = vec![tok(ResolvedTokenKind::GitStatus {
            ahead: 4,
            behind: 0,
        })];
        assert_eq!(row_text(&ahead_only, "●", 80), "↑4");

        let behind_only = vec![tok(ResolvedTokenKind::GitStatus {
            ahead: 0,
            behind: 7,
        })];
        assert_eq!(row_text(&behind_only, "●", 80), "↓7");

        let level = vec![tok(ResolvedTokenKind::GitStatus {
            ahead: 0,
            behind: 0,
        })];
        assert_eq!(row_text(&level, "●", 80), "");
    }

    #[test]
    fn an_empty_row_renders_as_nothing() {
        assert_eq!(row_text(&[], "●", 80), "");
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
    max_width: usize,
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
            lines.push(row_text(&token_row, state_icon, max_width));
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
        model.reset_to_snapshot(workspaces, Vec::new(), Vec::new(), Vec::new());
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
        let lines = render_sidebar_text(&model(), &config(), &SidebarSelection::new(), "●", 80);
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
        let lines = render_sidebar_text(&model(), &config(), &SidebarSelection::new(), "●", 80);
        assert!(
            lines.contains(&"release".to_string()),
            "expected a bare branch row, got {lines:?}"
        );
    }

    /// Under width pressure the shared allocator drops flexible tokens and
    /// re-admits them from the right, so the rightmost survive. Reproducing
    /// this client-side by hand is exactly what sharing `token_layout` avoids.
    #[test]
    fn a_narrow_sidebar_keeps_the_rightmost_tokens() {
        let wide = render_sidebar_text(&model(), &config(), &SidebarSelection::new(), "●", 80);
        let narrow = render_sidebar_text(&model(), &config(), &SidebarSelection::new(), "●", 8);
        assert_ne!(wide, narrow, "a narrow sidebar must render differently");
        for line in &narrow {
            assert!(
                crate::ui::text::display_width(line) <= 8,
                "row {line:?} overflows the width it was given"
            );
        }
    }

    /// Rows fit the width they are given, once that width can hold the tokens
    /// the allocator refuses to drop. For this fixture the widest such content
    /// is the upstream arrows `↑2 ↓3`, five columns. See
    /// [`fixed_tokens_are_never_dropped_so_tiny_widths_overflow`] for below it.
    #[test]
    fn rows_never_overflow_their_width() {
        for width in [5usize, 6, 8, 12, 40] {
            let lines =
                render_sidebar_text(&model(), &config(), &SidebarSelection::new(), "●", width);
            for line in &lines {
                assert!(
                    crate::ui::text::display_width(line) <= width,
                    "width {width}: row {line:?} is {} columns",
                    crate::ui::text::display_width(line)
                );
            }
        }
    }

    /// Documents a pre-existing limit of the shared allocator rather than
    /// asserting desired behaviour: `token_layout` only ever deactivates
    /// *flexible* tokens, so fixed ones — the state icon and the upstream
    /// arrows — survive any width and overflow when the width cannot hold them.
    ///
    /// The server has always behaved this way; the terminal clips the overflow.
    /// Recorded here because sharing the allocator is what made it visible, and
    /// because a client that clips differently would diverge.
    #[test]
    fn fixed_tokens_are_never_dropped_so_tiny_widths_overflow() {
        let lines = render_sidebar_text(&model(), &config(), &SidebarSelection::new(), "●", 0);
        assert!(
            lines.iter().any(|line| !line.is_empty()),
            "the state icon survives a zero width rather than being dropped"
        );
    }

    #[test]
    fn an_empty_session_renders_nothing() {
        let model = SessionModel::new();
        assert!(
            render_sidebar_text(&model, &config(), &SidebarSelection::new(), "●", 80).is_empty()
        );
    }
}

/// Styles a client applies to sidebar rows.
///
/// The client owns these: palette and glyph choice are presentation config, and
/// the server never needed to know them. Passing them explicitly is what lets
/// [`sidebar_row_spans`] be a pure function of tokens plus appearance.
#[derive(Debug, Clone)]
pub struct SidebarStyles<'a> {
    pub state_icon: (&'a str, ratatui::style::Style),
    pub state_text: ratatui::style::Style,
    pub workspace: ratatui::style::Style,
    pub secondary: ratatui::style::Style,
    pub custom: ratatui::style::Style,
    pub palette: &'a crate::app::state::Palette,
}

/// Renders one row's tokens to styled spans, through the same function the
/// server renderer uses.
///
/// Sharing it is the point: a client that built lookalike spans would drift the
/// first time styling changed on one side only.
pub fn sidebar_row_spans(
    tokens: &[crate::ui::sidebar::tokens::ResolvedToken],
    styles: &SidebarStyles<'_>,
    max_width: usize,
) -> Vec<ratatui::text::Span<'static>> {
    crate::ui::sidebar::resolved_token_spans(
        tokens,
        styles.state_icon,
        styles.state_text,
        styles.workspace,
        styles.secondary,
        styles.custom,
        styles.palette,
        max_width,
    )
}

/// Renders the whole sidebar to styled lines, ready for a client to draw.
pub fn render_sidebar_lines(
    model: &SessionModel,
    config: &crate::config::SpacesSidebarConfig,
    selection: &SidebarSelection,
    styles: &SidebarStyles<'_>,
    max_width: usize,
) -> Vec<ratatui::text::Line<'static>> {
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
            lines.push(ratatui::text::Line::from(sidebar_row_spans(
                &token_row, styles, max_width,
            )));
        }
    }
    lines
}

#[cfg(test)]
mod span_tests {
    use super::*;
    use crate::app::state::Palette;
    use crate::config::{SpaceSidebarToken, SpacesSidebarConfig};
    use ratatui::style::Style;
    use serde_json::json;

    fn model() -> SessionModel {
        let workspaces = vec![serde_json::from_value(json!({
            "workspace_id": "w1", "number": 1, "label": "alpha", "focused": true,
            "pane_count": 1, "tab_count": 1, "active_tab_id": "w1:t1",
            "agent_status": "working",
            "git": {"branch": "main", "ahead": 2, "behind": 3},
        }))
        .expect("workspace")];
        let mut model = SessionModel::new();
        model.reset_to_snapshot(workspaces, Vec::new(), Vec::new(), Vec::new());
        model
    }

    fn config() -> SpacesSidebarConfig {
        SpacesSidebarConfig {
            rows: vec![
                vec![SpaceSidebarToken::StateIcon, SpaceSidebarToken::Workspace],
                vec![SpaceSidebarToken::Branch, SpaceSidebarToken::GitStatus],
            ],
            ..Default::default()
        }
    }

    fn styles(palette: &Palette) -> SidebarStyles<'_> {
        SidebarStyles {
            state_icon: ("●", Style::default()),
            state_text: Style::default(),
            workspace: Style::default(),
            secondary: Style::default(),
            custom: Style::default(),
            palette,
        }
    }

    /// The spans a client draws must carry the same text as the shared text
    /// renderer produces, or the two views of the same row would disagree.
    #[test]
    fn spans_carry_the_same_text_as_the_text_renderer() {
        let palette = Palette::catppuccin();
        let styles = styles(&palette);
        let lines =
            render_sidebar_lines(&model(), &config(), &SidebarSelection::new(), &styles, 40);
        let text = render_sidebar_text(&model(), &config(), &SidebarSelection::new(), "●", 40);

        let from_spans: Vec<String> = lines
            .iter()
            .map(|line| {
                line.spans
                    .iter()
                    .map(|span| span.content.as_ref())
                    .collect::<String>()
            })
            .collect();
        assert_eq!(from_spans, text);
    }

    #[test]
    fn spans_respect_the_width_they_are_given() {
        let palette = Palette::catppuccin();
        let styles = styles(&palette);
        for width in [6usize, 10, 20, 40] {
            let lines = render_sidebar_lines(
                &model(),
                &config(),
                &SidebarSelection::new(),
                &styles,
                width,
            );
            for line in &lines {
                let rendered: String = line
                    .spans
                    .iter()
                    .map(|span| span.content.as_ref())
                    .collect();
                assert!(
                    crate::ui::text::display_width(&rendered) <= width,
                    "width {width}: {rendered:?} is {} columns",
                    crate::ui::text::display_width(&rendered)
                );
            }
        }
    }

    #[test]
    fn an_empty_session_renders_no_lines() {
        let palette = Palette::catppuccin();
        let styles = styles(&palette);
        let model = SessionModel::new();
        assert!(
            render_sidebar_lines(&model, &config(), &SidebarSelection::new(), &styles, 40)
                .is_empty()
        );
    }
}

/// How many lines each workspace occupies, in sidebar order.
///
/// A workspace is not one line: it renders one line per configured token row,
/// and rows that resolve to nothing are dropped. Hit-testing and scrolling both
/// need the real heights, not a count of workspaces.
pub fn row_heights(
    model: &SessionModel,
    config: &crate::config::SpacesSidebarConfig,
    selection: &SidebarSelection,
) -> Vec<usize> {
    use crate::ui::sidebar::tokens::{space_rows, SpaceTokenContext};

    sidebar_rows(model, selection)
        .into_iter()
        .map(|row| {
            let cwd = row.source.cwd.as_ref().map(std::path::PathBuf::from);
            space_rows(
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
            )
            .len()
            // A workspace always occupies at least one line, even if every
            // configured token resolved to nothing — otherwise it would be
            // unclickable and invisible while still existing. The server's own
            // height calculation does the same `.len().max(1)`, so the two
            // agree on how tall a row is.
            .max(1)
        })
        .collect()
}

/// Maps a click to a workspace index.
///
/// `y_offset` is measured from the top of the list area, in lines. Returns
/// `None` for a click below the last row, which must not select the last
/// workspace by accident — clicking empty space is not clicking a row.
///
/// Pure, and client-side by construction: resolving a click to a row is
/// presentation, so it never needs the server.
pub fn hit_test(heights: &[usize], scroll_offset: usize, y_offset: usize) -> Option<usize> {
    let mut consumed = 0usize;
    for (index, height) in heights.iter().enumerate().skip(scroll_offset) {
        let next = consumed + height;
        if y_offset < next {
            return Some(index);
        }
        consumed = next;
    }
    None
}

#[cfg(test)]
mod hit_test_tests {
    use super::*;
    use crate::config::{SpaceSidebarToken, SpacesSidebarConfig};
    use serde_json::json;

    fn model(count: usize) -> SessionModel {
        let workspaces = (0..count)
            .map(|i| {
                serde_json::from_value(json!({
                    "workspace_id": format!("w{}", i + 1),
                    "number": i + 1,
                    "label": format!("ws{}", i + 1),
                    "focused": i == 0,
                    "pane_count": 1, "tab_count": 1,
                    "active_tab_id": format!("w{}:t1", i + 1),
                    "agent_status": "working",
                    "git": {"branch": "main"},
                }))
                .expect("workspace")
            })
            .collect();
        let mut model = SessionModel::new();
        model.reset_to_snapshot(workspaces, Vec::new(), Vec::new(), Vec::new());
        model
    }

    fn two_line_config() -> SpacesSidebarConfig {
        SpacesSidebarConfig {
            rows: vec![
                vec![SpaceSidebarToken::Workspace],
                vec![SpaceSidebarToken::Branch],
            ],
            ..Default::default()
        }
    }

    #[test]
    fn heights_count_the_lines_a_workspace_actually_renders() {
        let heights = row_heights(&model(3), &two_line_config(), &SidebarSelection::new());
        assert_eq!(heights, vec![2, 2, 2]);
    }

    /// A configured row that resolves to nothing is dropped, so height follows
    /// what renders rather than what was configured.
    #[test]
    fn a_row_that_resolves_to_nothing_does_not_take_a_line() {
        let config = SpacesSidebarConfig {
            rows: vec![
                vec![SpaceSidebarToken::Workspace],
                // No workspace here has upstream counts, so this row vanishes.
                vec![SpaceSidebarToken::GitStatus],
            ],
            ..Default::default()
        };
        let heights = row_heights(&model(2), &config, &SidebarSelection::new());
        assert_eq!(heights, vec![1, 1]);
    }

    #[test]
    fn every_line_of_a_multi_line_row_hits_the_same_workspace() {
        let heights = vec![2usize, 2, 2];
        assert_eq!(hit_test(&heights, 0, 0), Some(0));
        assert_eq!(hit_test(&heights, 0, 1), Some(0));
        assert_eq!(hit_test(&heights, 0, 2), Some(1));
        assert_eq!(hit_test(&heights, 0, 3), Some(1));
        assert_eq!(hit_test(&heights, 0, 4), Some(2));
    }

    /// Clicking below the last row is clicking nothing. Returning the last
    /// workspace instead would make empty space silently selectable.
    #[test]
    fn clicking_past_the_end_selects_nothing() {
        let heights = vec![2usize, 2];
        assert_eq!(hit_test(&heights, 0, 4), None);
        assert_eq!(hit_test(&heights, 0, 99), None);
    }

    #[test]
    fn hit_testing_accounts_for_scroll() {
        let heights = vec![2usize, 2, 2];
        // Scrolled past the first workspace, the top line belongs to the second.
        assert_eq!(hit_test(&heights, 1, 0), Some(1));
        assert_eq!(hit_test(&heights, 1, 2), Some(2));
        assert_eq!(hit_test(&heights, 1, 4), None);
    }

    #[test]
    fn an_empty_sidebar_has_nothing_to_hit() {
        assert_eq!(hit_test(&[], 0, 0), None);
    }

    /// Round-trip: whatever hit_test resolves must be selectable, and selecting
    /// it must not move anything else.
    #[test]
    fn a_hit_can_be_turned_into_a_selection() {
        let model = model(3);
        let config = two_line_config();
        let mut selection = SidebarSelection::new();
        let heights = row_heights(&model, &config, &selection);

        let hit = hit_test(&heights, 0, 3).expect("line 3 is inside the second workspace");
        assert_eq!(hit, 1);
        assert!(selection.select(hit, heights.len()));
        assert_eq!(selection.selected(), 1);
        assert!(sidebar_rows(&model, &selection)[1].selected);
    }
}

/// The pane area a client-drawn chrome leaves for server content.
///
/// Geometry currently runs one way: the server lays out chrome and derives each
/// pane's PTY size from what is left. Once the client owns sidebar width, the
/// server no longer knows that, so the direction inverts — the client computes
/// the remaining area and reports it.
///
/// This uses `ui::split_chrome`, the same function the server's layout uses, so
/// during the transition both sides necessarily agree. Duplicating the
/// calculation would let them drift, and a pane sized from a stale rect is a
/// shell that wraps its output in the wrong place.
pub fn pane_area(
    total: ratatui::layout::Rect,
    widths: &crate::ui::ChromeWidths,
) -> ratatui::layout::Rect {
    crate::ui::split_chrome(total, widths).main
}

#[cfg(test)]
mod geometry_tests {
    use super::*;
    use crate::config::SidebarCollapsedModeConfig;
    use crate::ui::ChromeWidths;
    use ratatui::layout::Rect;

    fn widths(collapsed: bool, mode: SidebarCollapsedModeConfig, width: u16) -> ChromeWidths {
        ChromeWidths {
            collapsed,
            collapsed_mode: mode,
            width,
            min_width: 10,
            max_width: 60,
        }
    }

    #[test]
    fn an_expanded_sidebar_takes_its_width_from_the_pane() {
        let total = Rect::new(0, 0, 100, 30);
        let area = pane_area(
            total,
            &widths(false, SidebarCollapsedModeConfig::Compact, 26),
        );
        assert_eq!(area.x, 26);
        assert_eq!(area.width, 74);
        assert_eq!(area.height, 30, "chrome is horizontal here, not vertical");
    }

    /// Width is clamped, so a configured value outside the allowed range must
    /// not silently produce a pane of the wrong size.
    #[test]
    fn sidebar_width_is_clamped_before_the_pane_is_sized() {
        let total = Rect::new(0, 0, 100, 30);
        let too_wide = pane_area(
            total,
            &widths(false, SidebarCollapsedModeConfig::Compact, 500),
        );
        assert_eq!(too_wide.x, 60, "clamped to max_width");

        let too_narrow = pane_area(
            total,
            &widths(false, SidebarCollapsedModeConfig::Compact, 1),
        );
        assert_eq!(too_narrow.x, 10, "clamped to min_width");
    }

    #[test]
    fn a_hidden_sidebar_gives_the_pane_the_whole_width() {
        let total = Rect::new(0, 0, 100, 30);
        let area = pane_area(total, &widths(true, SidebarCollapsedModeConfig::Hidden, 26));
        assert_eq!(area.x, 0);
        assert_eq!(area.width, 100);
    }

    #[test]
    fn a_compact_sidebar_still_reserves_its_columns() {
        let total = Rect::new(0, 0, 100, 30);
        let area = pane_area(
            total,
            &widths(true, SidebarCollapsedModeConfig::Compact, 26),
        );
        assert!(
            area.x > 0 && area.width < 100,
            "compact mode is narrow, not absent: {area:?}"
        );
    }

    /// Whatever the sidebar takes, the pane gets the rest — no column is lost
    /// or double-counted between them.
    #[test]
    fn the_sidebar_and_pane_exactly_cover_the_terminal() {
        for width in [40u16, 80, 100, 200] {
            for sidebar in [0u16, 12, 26, 60] {
                let total = Rect::new(0, 0, width, 30);
                let widths = widths(false, SidebarCollapsedModeConfig::Compact, sidebar);
                let split = crate::ui::split_chrome(total, &widths);
                assert_eq!(
                    split.sidebar.width + split.main.width,
                    width,
                    "columns lost at total={width} sidebar={sidebar}"
                );
                assert_eq!(split.main.x, split.sidebar.width);
            }
        }
    }
}
