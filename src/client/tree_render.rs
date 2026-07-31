//! Drawing the federated tree.
//!
//! Row *content* is not invented here: workspace rows go through
//! [`crate::ui::sidebar::tokens`], the same token pipeline the server renders
//! with, so a workspace reads identically whichever side drew it and a change
//! to token config reaches both. What this module adds is the tree itself —
//! indentation, chevrons, and the summary a folded row shows in place of what it
//! is hiding.
//!
//! Server headers are the one genuinely new row type. A server has no
//! representation in the token config because no server knows it is one of
//! several, so its header is composed here.

#![allow(dead_code)]

use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};

use super::federation::{FederatedModel, ServerHealth};
use super::tree::{tree_rows, RepoHead, TreeRow, TreeState};
use crate::api::schema::AgentStatus;
use crate::app::state::Palette;
use crate::config::FoldGlyphsConfig;
use crate::ui::sidebar::tokens::{space_rows, SpaceTokenContext};
use crate::ui::status::fold_glyph;

/// Columns of indent per level of nesting.
const INDENT: usize = 2;

/// The status glyph for a wire status, matching the server's own choice.
///
/// The client used to hardcode `●`, which made a client-drawn row read
/// differently from the same row drawn by the server. The mapping is pinned to
/// [`crate::ui::status::state_dot`] by
/// [`tests::status_dots_match_the_servers_glyphs`], so the two cannot drift.
pub fn status_dot(status: AgentStatus, palette: &Palette) -> (&'static str, Style) {
    match status {
        AgentStatus::Blocked => ("●", Style::default().fg(palette.red)),
        AgentStatus::Working => ("●", Style::default().fg(palette.yellow)),
        AgentStatus::Done => ("●", Style::default().fg(palette.teal)),
        AgentStatus::Idle => ("○", Style::default().fg(palette.green)),
        AgentStatus::Unknown => ("·", Style::default().fg(palette.overlay0)),
    }
}

/// How a server header reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum HeaderStyle {
    /// `- work ──────────` — a rule to the right edge. The default: with
    /// several remotes open the sections need a visible break, and a rule reads
    /// as one at a glance where a bare handle does not.
    #[default]
    Rule,
    /// `- work` — the handle alone, dim.
    Plain,
    /// `- WORK` — uppercased, the way section headings read elsewhere.
    Caps,
}

/// Everything the tree needs to draw that is not in the session model.
#[derive(Debug, Clone)]
pub struct TreeStyles<'a> {
    pub palette: &'a Palette,
    pub spaces: &'a crate::config::SpacesSidebarConfig,
    pub header: HeaderStyle,
    pub fold_glyphs: FoldGlyphsConfig,
}

/// Renders the whole tree to styled lines.
pub fn render_tree_lines(
    model: &FederatedModel,
    state: &TreeState,
    styles: &TreeStyles<'_>,
    width: usize,
) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    for row in tree_rows(model, state) {
        let selected = state.selected() == Some(&row.key());
        match &row {
            TreeRow::Server {
                handle,
                health,
                workspace_count,
                folded,
                folded_attention,
            } => lines.push(server_header(
                handle,
                health,
                *workspace_count,
                *folded,
                *folded_attention,
                selected,
                styles,
                width,
            )),
            TreeRow::Workspace {
                handle,
                workspace_id,
                depth,
                repo,
                worktree_child,
            } => lines.extend(workspace_lines(
                model,
                handle,
                workspace_id,
                *depth,
                repo.as_ref(),
                *worktree_child,
                selected,
                styles,
                width,
            )),
        }
    }
    lines
}

/// The same tree as plain text, for tests and for reading a layout without a
/// terminal.
pub fn render_tree_text(
    model: &FederatedModel,
    state: &TreeState,
    styles: &TreeStyles<'_>,
    width: usize,
) -> Vec<String> {
    render_tree_lines(model, state, styles, width)
        .iter()
        .map(|line| {
            line.spans
                .iter()
                .map(|span| span.content.as_ref())
                .collect::<String>()
                .trim_end()
                .to_string()
        })
        .collect()
}

#[allow(clippy::too_many_arguments)]
fn server_header(
    handle: &str,
    health: &ServerHealth,
    workspace_count: usize,
    folded: bool,
    folded_attention: Option<AgentStatus>,
    selected: bool,
    styles: &TreeStyles<'_>,
    width: usize,
) -> Line<'static> {
    use crate::ui::text::{display_width, truncate_end};

    let palette = styles.palette;
    let lost = matches!(health, ServerHealth::Lost { .. });

    // A section that has lost its server says so on the header. Its rows stay,
    // because the workspaces still exist — they are unreachable, not gone — so
    // without this the section would look ordinary and its rows merely dead.
    let summary = if lost {
        "unreachable".to_string()
    } else if folded {
        format!(
            "{workspace_count} space{}",
            if workspace_count == 1 { "" } else { "s" }
        )
    } else {
        String::new()
    };
    let dot = folded_attention.map(|status| status_dot(status, palette));

    // Three things compete for the same columns, and they are not equally
    // worth keeping:
    //
    // - the attention dot, reserved first. "Something in here is blocked" is
    //   the fact a folded section exists to carry; losing it makes folding
    //   unsafe rather than merely terse.
    // - the handle, which names the section. Truncating it to make room for a
    //   count would trade the identity for the trivia.
    // - the count, last, because it is only ever nice to know.
    let chevron_width = 2;
    let dot_width = dot.map_or(0, |(glyph, _)| display_width(glyph));
    let budget = width.saturating_sub(chevron_width);
    // A reserved column of gap so nothing abuts the dot.
    let reserved = if dot_width > 0 { dot_width + 1 } else { 0 };

    let label = match styles.header {
        HeaderStyle::Caps => handle.to_uppercase(),
        HeaderStyle::Plain | HeaderStyle::Rule => handle.to_string(),
    };
    let label = truncate_end(&label, budget.saturating_sub(reserved));

    let summary_width = display_width(&summary);
    let leftover = budget.saturating_sub(reserved + display_width(&label));
    // Strictly less: the count needs a column of gap after the handle, so
    // filling `leftover` exactly is already one column too many.
    let show_summary = summary_width > 0 && summary_width < leftover;
    let right_width = reserved + if show_summary { summary_width } else { 0 };

    let mut spans = vec![
        Span::styled(
            fold_glyph(styles.fold_glyphs, Some(folded)),
            Style::default().fg(palette.accent),
        ),
        Span::raw(" "),
        Span::styled(
            label.clone(),
            Style::default()
                .fg(if selected {
                    palette.text
                } else {
                    palette.subtext0
                })
                .add_modifier(Modifier::BOLD),
        ),
    ];

    let gap = budget.saturating_sub(display_width(&label) + right_width);
    if gap > 0 {
        spans.push(match styles.header {
            // The rule keeps a blank column at each end so it reads as a
            // separator rather than as text running into the handle.
            HeaderStyle::Rule if gap > 2 => Span::styled(
                format!(" {} ", "─".repeat(gap - 2)),
                Style::default().fg(palette.surface1),
            ),
            _ => Span::raw(" ".repeat(gap)),
        });
    }

    if show_summary {
        spans.push(Span::styled(
            summary,
            Style::default()
                .fg(if lost { palette.red } else { palette.overlay0 })
                .add_modifier(Modifier::DIM),
        ));
    }
    if let Some((glyph, style)) = dot {
        // The column reserved above, spent here whether or not a summary was
        // drawn, so the dot always lands on the right edge.
        spans.push(Span::raw(" "));
        spans.push(Span::styled(glyph, style));
    }
    Line::from(spans)
}

#[allow(clippy::too_many_arguments)]
fn workspace_lines(
    model: &FederatedModel,
    handle: &str,
    workspace_id: &str,
    depth: u8,
    repo: Option<&RepoHead>,
    worktree_child: bool,
    selected: bool,
    styles: &TreeStyles<'_>,
    width: usize,
) -> Vec<Line<'static>> {
    let Some(server) = model.server(handle) else {
        return Vec::new();
    };
    let Some(workspace) = server.model.workspace(workspace_id) else {
        return Vec::new();
    };
    let palette = styles.palette;

    // A folded repository shows the loudest status it is hiding, so folding
    // cannot bury a blocked agent behind a calm-looking row.
    let status = repo
        .filter(|repo| repo.folded)
        .and_then(|repo| repo.folded_attention)
        .unwrap_or(workspace.agent_status);

    let indent = INDENT * usize::from(depth);
    let prefix = indent + 2;
    let resolved = space_rows(
        styles.spaces,
        SpaceTokenContext {
            workspace: &workspace.label,
            branch: workspace.git.as_ref().and_then(|git| git.branch.as_deref()),
            cwd: workspace.cwd.as_deref().map(std::path::Path::new),
            state_text: crate::client::sidebar_source::state_text(status),
            ahead_behind: workspace
                .git
                .as_ref()
                .and_then(|git| git.ahead.zip(git.behind)),
            tokens: &workspace.tokens,
            // A worktree's repository details are its parent's, so showing them
            // again would read as a second repository rather than as a branch of
            // the one above. Keyed on being a worktree, not on being indented:
            // once a server header exists, every ordinary workspace is indented
            // too, and those still have details worth showing.
            suppress_git_details: worktree_child,
        },
    );

    let dot = status_dot(status, palette);
    let name_style = Style::default().fg(if selected {
        palette.text
    } else {
        palette.subtext0
    });

    resolved
        .iter()
        .enumerate()
        .map(|(index, tokens)| {
            let mut spans = vec![Span::raw(" ".repeat(indent))];
            if index == 0 {
                spans.push(Span::styled(
                    fold_glyph(styles.fold_glyphs, repo.map(|repo| repo.folded)),
                    Style::default().fg(palette.accent),
                ));
                spans.push(Span::raw(" "));
            } else {
                spans.push(Span::raw("  "));
            }
            spans.extend(crate::client::sidebar_layout::sidebar_row_spans(
                tokens,
                &crate::client::sidebar_layout::SidebarStyles {
                    state_icon: dot,
                    state_text: Style::default()
                        .fg(palette.overlay0)
                        .add_modifier(Modifier::DIM),
                    workspace: name_style,
                    secondary: Style::default().fg(palette.overlay0),
                    custom: Style::default().fg(palette.overlay0),
                    palette,
                },
                width.saturating_sub(prefix),
            ));
            Line::from(spans)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::tree::FoldKey;
    use crate::config::{SpaceSidebarToken, SpacesSidebarConfig};
    use serde_json::json;

    fn workspace(
        id: &str,
        label: &str,
        status: &str,
        branch: Option<&str>,
    ) -> crate::api::schema::WorkspaceInfo {
        let mut value = json!({
            "workspace_id": id,
            "number": 1,
            "label": label,
            "focused": false,
            "pane_count": 1,
            "tab_count": 1,
            "active_tab_id": format!("{id}:t1"),
            "agent_status": status,
        });
        if let Some(branch) = branch {
            value["git"] = json!({"branch": branch});
        }
        serde_json::from_value(value).expect("workspace fixture")
    }

    fn federation(servers: &[(&str, Vec<crate::api::schema::WorkspaceInfo>)]) -> FederatedModel {
        let mut model = FederatedModel::new();
        for (handle, workspaces) in servers {
            model.add_server(*handle).expect("handle is valid");
            model
                .server_mut(handle)
                .expect("just added")
                .model
                .reset_to_snapshot(workspaces.clone(), Vec::new(), Vec::new());
        }
        model
    }

    fn config() -> SpacesSidebarConfig {
        SpacesSidebarConfig {
            rows: vec![vec![
                SpaceSidebarToken::StateIcon,
                SpaceSidebarToken::Workspace,
            ]],
            ..Default::default()
        }
    }

    fn styles<'a>(
        palette: &'a Palette,
        spaces: &'a SpacesSidebarConfig,
        header: HeaderStyle,
    ) -> TreeStyles<'a> {
        TreeStyles {
            palette,
            spaces,
            header,
            fold_glyphs: FoldGlyphsConfig::default(),
        }
    }

    /// The glyph for a status must be the one the server would have drawn, or a
    /// client-drawn row reads differently from the same row drawn server-side.
    #[test]
    fn status_dots_match_the_servers_glyphs() {
        use crate::detect::AgentState;
        let palette = Palette::catppuccin();
        for state in [
            AgentState::Idle,
            AgentState::Working,
            AgentState::Blocked,
            AgentState::Unknown,
        ] {
            for seen in [true, false] {
                let status = crate::app::api_helpers::pane_agent_status(state, seen);
                assert_eq!(
                    status_dot(status, &palette),
                    crate::ui::status::state_dot(state, seen, &palette),
                    "glyph or colour disagrees for {state:?} seen={seen}"
                );
            }
        }
    }

    #[test]
    fn a_single_server_renders_a_flat_list_with_no_header() {
        let palette = Palette::catppuccin();
        let spaces = config();
        let model = federation(&[(
            "local",
            vec![
                workspace("w1", "alpha", "working", None),
                workspace("w2", "beta", "idle", None),
            ],
        )]);
        let text = render_tree_text(
            &model,
            &TreeState::new(),
            &styles(&palette, &spaces, HeaderStyle::Plain),
            40,
        );
        assert_eq!(text, vec!["  ● alpha", "  ○ beta"]);
    }

    #[test]
    fn several_servers_render_headers_and_indent_their_workspaces() {
        let palette = Palette::catppuccin();
        let spaces = config();
        let model = federation(&[
            ("work", vec![workspace("w1", "api", "working", None)]),
            ("box3", vec![workspace("w1", "infra", "idle", None)]),
        ]);
        let text = render_tree_text(
            &model,
            &TreeState::new(),
            &styles(&palette, &spaces, HeaderStyle::Plain),
            40,
        );
        assert_eq!(text, vec!["- work", "    ● api", "- box3", "    ○ infra"]);
    }

    #[test]
    fn a_folded_server_shows_its_count_and_the_loudest_status_it_hides() {
        let palette = Palette::catppuccin();
        let spaces = config();
        let model = federation(&[
            (
                "work",
                vec![
                    workspace("w1", "api", "idle", None),
                    workspace("w2", "web", "blocked", None),
                ],
            ),
            ("box3", vec![workspace("w1", "infra", "idle", None)]),
        ]);
        let mut state = TreeState::new();
        state.fold(FoldKey::server("work"));
        let text = render_tree_text(
            &model,
            &state,
            &styles(&palette, &spaces, HeaderStyle::Plain),
            30,
        );
        assert_eq!(text[0], "+ work              2 spaces ●");
        // Asserted through the shared enum rather than against a literal, so
        // this keeps testing "folded and open look different" rather than
        // needing an edit every time the glyph choice changes.
        let glyphs = FoldGlyphsConfig::default();
        assert!(text[0].starts_with(fold_glyph(glyphs, Some(true))));
        assert!(
            text[1].starts_with(fold_glyph(glyphs, Some(false))),
            "the unfolded section next to it must not look the same: {:?}",
            text[1]
        );
        assert_ne!(
            fold_glyph(glyphs, Some(true)),
            fold_glyph(glyphs, Some(false))
        );
    }

    #[test]
    fn a_lost_server_is_marked_on_its_header_and_keeps_its_rows() {
        let palette = Palette::catppuccin();
        let spaces = config();
        let mut model = federation(&[
            ("work", vec![workspace("w1", "api", "working", None)]),
            ("box3", vec![workspace("w1", "infra", "idle", None)]),
        ]);
        model.mark_lost("work", Some("connection reset".into()));
        let text = render_tree_text(
            &model,
            &TreeState::new(),
            &styles(&palette, &spaces, HeaderStyle::Plain),
            30,
        );
        assert_eq!(text[0], "- work             unreachable");
        assert_eq!(text[1], "    ● api", "its workspaces are still listed");
    }

    #[test]
    fn no_row_overflows_the_width_it_is_given() {
        let palette = Palette::catppuccin();
        let spaces = config();
        let mut model = federation(&[
            (
                "work",
                vec![workspace(
                    "w1",
                    "a-rather-long-workspace-name",
                    "working",
                    None,
                )],
            ),
            ("box3", vec![workspace("w1", "infra", "idle", None)]),
        ]);
        model.mark_lost("box3", None);
        for header in [HeaderStyle::Plain, HeaderStyle::Rule, HeaderStyle::Caps] {
            for width in [12usize, 20, 26, 40] {
                let mut state = TreeState::new();
                state.fold(FoldKey::server("work"));
                for line in
                    render_tree_text(&model, &state, &styles(&palette, &spaces, header), width)
                {
                    assert!(
                        crate::ui::text::display_width(&line) <= width,
                        "{header:?} at width {width}: {line:?} is {} columns",
                        crate::ui::text::display_width(&line)
                    );
                }
            }
        }
    }

    /// A two-row token config, so rows that render more than their first line
    /// are exercised. The single-row config above cannot see a dropped
    /// continuation row, which is exactly how the bug below survived.
    fn detailed_config() -> SpacesSidebarConfig {
        SpacesSidebarConfig {
            rows: vec![
                vec![SpaceSidebarToken::StateIcon, SpaceSidebarToken::Workspace],
                vec![SpaceSidebarToken::Branch, SpaceSidebarToken::GitStatus],
            ],
            ..Default::default()
        }
    }

    /// Regression. Git detail was suppressed for any indented row, but once a
    /// server header exists *every* workspace is indented, so every branch row
    /// in a federated sidebar silently disappeared. Only a worktree repeats its
    /// parent's repository, so only a worktree should lose the detail.
    #[test]
    fn a_server_header_does_not_strip_git_detail_from_ordinary_workspaces() {
        let palette = Palette::catppuccin();
        let spaces = detailed_config();
        let model = federation(&[
            (
                "work",
                vec![workspace("w1", "api", "working", Some("deploy"))],
            ),
            ("box3", vec![workspace("w1", "infra", "idle", Some("main"))]),
        ]);
        let text = render_tree_text(
            &model,
            &TreeState::new(),
            &styles(&palette, &spaces, HeaderStyle::Plain),
            40,
        );
        assert_eq!(
            text,
            vec![
                "- work",
                "    ● api",
                "    deploy",
                "- box3",
                "    ○ infra",
                "    main",
            ],
            "an indented workspace still shows its own branch"
        );
    }

    /// A worktree does repeat its parent's repository, so it keeps only its
    /// name — the distinction the regression above turned into a blanket rule.
    #[test]
    fn a_worktree_child_still_drops_the_detail_it_would_repeat() {
        let palette = Palette::catppuccin();
        let spaces = detailed_config();
        let mut main = workspace("w1", "herdr", "working", Some("master"));
        main.worktree = Some(
            serde_json::from_value(json!({
                "repo_key": "herdr", "repo_name": "herdr", "repo_root": "/r/herdr",
                "checkout_path": "/r/herdr", "is_linked_worktree": false,
            }))
            .expect("worktree"),
        );
        let mut child = workspace("w2", "issue-137", "blocked", Some("worktree/issue-137"));
        child.worktree = Some(
            serde_json::from_value(json!({
                "repo_key": "herdr", "repo_name": "herdr", "repo_root": "/r/herdr",
                "checkout_path": "/r/herdr/i137", "is_linked_worktree": true,
            }))
            .expect("worktree"),
        );
        let model = federation(&[("local", vec![main, child])]);
        let text = render_tree_text(
            &model,
            &TreeState::new(),
            &styles(&palette, &spaces, HeaderStyle::Plain),
            40,
        );
        assert_eq!(text, vec!["- ● herdr", "  master", "    ● issue-137"]);
    }

    /// Regression. When the count did not fit, the summary was dropped but the
    /// column reserved for the gap before the dot was not spent, leaving the
    /// attention dot one column short of the edge and the rows misaligned.
    #[test]
    fn the_attention_dot_stays_on_the_right_edge_when_the_count_is_dropped() {
        let palette = Palette::catppuccin();
        let spaces = config();
        let model = federation(&[
            (
                "work",
                vec![
                    workspace("w1", "api", "blocked", None),
                    workspace("w2", "web", "idle", None),
                ],
            ),
            ("box3", vec![workspace("w1", "infra", "idle", None)]),
        ]);
        let mut state = TreeState::new();
        state.fold(FoldKey::server("work"));

        let wide = render_tree_text(
            &model,
            &state,
            &styles(&palette, &spaces, HeaderStyle::Plain),
            30,
        );
        assert_eq!(wide[0], "+ work              2 spaces ●");

        let narrow = render_tree_text(
            &model,
            &state,
            &styles(&palette, &spaces, HeaderStyle::Plain),
            14,
        );
        assert_eq!(
            narrow[0], "+ work       ●",
            "the handle and the dot survive; the count is what gives way"
        );
        assert_eq!(crate::ui::text::display_width(&narrow[0]), 14);
    }

    #[test]
    fn an_empty_federation_renders_nothing() {
        let palette = Palette::catppuccin();
        let spaces = config();
        assert!(render_tree_text(
            &FederatedModel::new(),
            &TreeState::new(),
            &styles(&palette, &spaces, HeaderStyle::Plain),
            40,
        )
        .is_empty());
    }
}
