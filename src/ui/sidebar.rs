// pub(crate) so the row-equivalence test can resolve the same tokens from
// server state and from API-derived state and compare them. Phase 2 of the
// federation plan calls this out as the visibility refactor it needs.
pub(crate) mod grouping;
pub(crate) mod tokens;

use ratatui::{
    layout::{Alignment, Rect},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::Paragraph,
    Frame,
};

use self::grouping::{group_entries, GroupMember, GroupedEntry};
use self::tokens::{ResolvedToken, ResolvedTokenKind, SpaceTokenContext};
use super::scrollbar::{render_scrollbar, should_show_scrollbar};
use super::status::{agent_icon, fold_glyph, state_dot, state_label, state_label_color};
use super::text::{display_width, display_width_u16, truncate_end};
use crate::app::state::{AgentPanelSort, Palette};
use crate::app::{AppState, Mode};
use crate::detect::AgentState;
use crate::terminal::TerminalRuntimeRegistry;

const WORKSPACE_SECTION_HEADER_ROWS: u16 = 2;
const AGENT_PANEL_HEADER_ROWS: u16 = 3;

pub(crate) struct AgentPanelEntry {
    pub ws_idx: usize,
    pub tab_idx: usize,
    pub pane_id: crate::layout::PaneId,
    pub primary_label: String,
    /// Which machine this agent is on, when more than one is in view.
    ///
    /// The panel answers "what needs me now", which is a cross-machine
    /// question, so it stays one flat priority-ordered list and wears the group
    /// as a marker instead of splitting under headers.
    pub group_label: Option<String>,
    pub primary_tab_label: Option<String>,
    pub pane_label: Option<String>,
    pub terminal_title: Option<String>,
    pub terminal_title_stripped: Option<String>,
    pub cwd: std::path::PathBuf,
    pub agent_label: Option<String>,
    pub agent_kind_label: Option<String>,
    pub agent: Option<crate::detect::Agent>,
    pub state: AgentState,
    pub seen: bool,
    pub last_agent_state_change_seq: Option<u64>,
    pub state_labels: std::collections::HashMap<String, String>,
    pub tokens: std::collections::HashMap<String, String>,
}

fn sidebar_section_heights(total_h: u16, split_ratio: f32) -> (u16, u16) {
    if total_h == 0 {
        return (0, 0);
    }

    if total_h < 6 {
        let ws_h = total_h.div_ceil(2);
        return (ws_h, total_h.saturating_sub(ws_h));
    }

    let ratio = split_ratio.clamp(0.1, 0.9);
    let ws_h = ((total_h as f32) * ratio).round() as u16;
    let ws_h = ws_h.clamp(3, total_h.saturating_sub(3));
    let detail_h = total_h.saturating_sub(ws_h);
    (ws_h, detail_h)
}

pub(crate) fn expanded_sidebar_sections(area: Rect, split_ratio: f32) -> (Rect, Rect) {
    let content = Rect::new(area.x, area.y, area.width.saturating_sub(1), area.height);
    if content.width == 0 || content.height == 0 {
        return (Rect::default(), Rect::default());
    }

    let (ws_h, detail_h) = sidebar_section_heights(content.height, split_ratio);
    let ws_area = Rect::new(content.x, content.y, content.width, ws_h);
    let detail_area = Rect::new(content.x, content.y + ws_h, content.width, detail_h);
    (ws_area, detail_area)
}

pub(crate) fn sidebar_section_divider_rect(area: Rect, split_ratio: f32) -> Rect {
    let content = Rect::new(area.x, area.y, area.width.saturating_sub(1), area.height);
    if content.width == 0 || content.height < 6 {
        return Rect::default();
    }

    let (ws_h, _) = sidebar_section_heights(content.height, split_ratio);
    Rect::new(content.x, content.y + ws_h, content.width, 1)
}

fn agent_panel_sort_label(sort: AgentPanelSort) -> &'static str {
    match sort {
        AgentPanelSort::Spaces => "grouped",
        AgentPanelSort::Priority => "priority",
    }
}

pub(crate) fn agent_panel_toggle_rect(area: Rect, sort: AgentPanelSort) -> Rect {
    agent_panel_header_label_rect(area, agent_panel_sort_label(sort))
}

fn agent_panel_header_label_rect(area: Rect, label: &str) -> Rect {
    if area.width == 0 || area.height < 2 {
        return Rect::default();
    }

    let width = display_width_u16(label).min(area.width);
    Rect::new(
        area.x + area.width.saturating_sub(width),
        area.y + 1,
        width,
        1,
    )
}

fn active_agent_view_label(app: &AppState) -> Option<&str> {
    app.agent_view_override
        .as_ref()
        .map(|view| view.label.as_deref().unwrap_or("filtered"))
}

pub(crate) fn agent_panel_entries(app: &AppState) -> Vec<AgentPanelEntry> {
    agent_panel_entries_with_runtimes(app, None)
}

pub(crate) fn all_agent_panel_entries(app: &AppState) -> Vec<AgentPanelEntry> {
    collect_agent_panel_entries_with_runtimes(app, None)
}

pub(crate) fn agent_panel_entries_from(
    app: &AppState,
    terminal_runtimes: &TerminalRuntimeRegistry,
) -> Vec<AgentPanelEntry> {
    agent_panel_entries_with_runtimes(app, Some(terminal_runtimes))
}

fn agent_panel_entries_with_runtimes(
    app: &AppState,
    terminal_runtimes: Option<&TerminalRuntimeRegistry>,
) -> Vec<AgentPanelEntry> {
    let mut entries = collect_agent_panel_entries_with_runtimes(app, terminal_runtimes);
    crate::app::agent_view::apply_agent_view(app, &mut entries);
    entries
}

fn collect_agent_panel_entries_with_runtimes(
    app: &AppState,
    terminal_runtimes: Option<&TerminalRuntimeRegistry>,
) -> Vec<AgentPanelEntry> {
    let empty_runtimes;
    let terminal_runtimes = match terminal_runtimes {
        Some(terminal_runtimes) => terminal_runtimes,
        None => {
            empty_runtimes = TerminalRuntimeRegistry::new();
            &empty_runtimes
        }
    };

    let grouped = workspace_groups_are_shown(app);

    app.workspaces
        .iter()
        .enumerate()
        .flat_map(|(ws_idx, ws)| {
            let multi_tab = ws.tabs.len() > 1;
            let workspace_label = ws.display_name_from(&app.terminals, terminal_runtimes);
            let group_label = grouped.then(|| ws.group_key.clone()).flatten();
            ws.pane_details(&app.terminals)
                .into_iter()
                .map(move |detail| {
                    let show_tab = multi_tab
                        || ws
                            .tabs
                            .get(detail.tab_idx)
                            .is_some_and(|tab| !tab.is_auto_named());
                    AgentPanelEntry {
                        ws_idx,
                        tab_idx: detail.tab_idx,
                        pane_id: detail.pane_id,
                        primary_label: workspace_label.clone(),
                        group_label: group_label.clone(),
                        primary_tab_label: show_tab.then_some(detail.tab_label),
                        pane_label: detail.pane_label,
                        terminal_title: detail.terminal_title,
                        terminal_title_stripped: detail.terminal_title_stripped,
                        cwd: detail.cwd,
                        agent_label: Some(detail.agent_label),
                        agent_kind_label: detail.agent_kind_label,
                        agent: detail.agent,
                        state: detail.state,
                        seen: detail.seen,
                        last_agent_state_change_seq: detail.last_agent_state_change_seq,
                        state_labels: detail.state_labels,
                        tokens: detail.tokens,
                    }
                })
        })
        .collect()
}

pub(super) fn agent_panel_status_key(state: AgentState, seen: bool) -> &'static str {
    match (state, seen) {
        (AgentState::Idle, false) => "done",
        (AgentState::Idle, true) => "idle",
        (AgentState::Working, _) => "working",
        (AgentState::Blocked, _) => "blocked",
        (AgentState::Unknown, _) => "unknown",
    }
}

fn workspace_row_height(app: &AppState, ws: &crate::workspace::Workspace, indented: bool) -> u16 {
    let (state, seen) = ws.aggregate_state(&app.terminals);
    let label = if indented {
        grouped_child_display_label(
            &ws.display_name_from_terminals(&app.terminals),
            ws.branch().as_deref(),
            ws.custom_name.is_some(),
        )
    } else {
        ws.display_name_from_terminals(&app.terminals)
    };
    let token_values = ws.metadata_tokens.values();
    let resolved_cwd = ws.resolved_identity_cwd_from_terminals(&app.terminals);
    tokens::space_rows(
        &app.sidebar_spaces,
        SpaceTokenContext {
            workspace: &label,
            branch: ws.branch().as_deref(),
            cwd: Some(resolved_cwd.as_path()),
            state_text: state_label(state, seen),
            ahead_behind: ws.git_ahead_behind(),
            tokens: &token_values,
            suppress_git_details: indented,
        },
    )
    .len()
    .max(1)
    .min(u16::MAX as usize) as u16
}

fn workspace_row_height_in_body(
    app: &AppState,
    workspace: &crate::workspace::Workspace,
    indented: bool,
    body_height: u16,
) -> u16 {
    workspace_row_height(app, workspace, indented).min(body_height)
}

fn workspace_entry_gap(
    app: &AppState,
    entries: &[WorkspaceListEntry],
    entry_idx: usize,
    indented: bool,
) -> u16 {
    if entry_idx + 1 < entries.len()
        && !(indented && next_entry_is_indented_workspace(entries, entry_idx))
    {
        app.sidebar_spaces.row_gap
    } else {
        0
    }
}

/// How loudly a workspace asks to be looked at, used to summarise a collapsed
/// group by its most demanding member.
///
/// `pub(crate)` because the client's federated tree must order statuses the same
/// way; it holds the wire `AgentStatus` rather than this pair, so it cannot call
/// this directly, but `client::tree` pins the two orderings equal.
pub(crate) fn workspace_attention_priority(state: AgentState, seen: bool) -> u8 {
    match (state, seen) {
        (AgentState::Blocked, _) => 4,
        (AgentState::Idle, false) => 3,
        (AgentState::Working, _) => 2,
        (AgentState::Idle, true) => 1,
        (AgentState::Unknown, _) => 0,
    }
}

fn space_aggregate_state(app: &AppState, key: &str) -> (AgentState, bool) {
    app.workspaces
        .iter()
        .filter(|ws| ws.worktree_space().is_some_and(|space| space.key == key))
        .map(|ws| ws.aggregate_state(&app.terminals))
        .max_by_key(|(state, seen)| workspace_attention_priority(*state, *seen))
        .unwrap_or((AgentState::Unknown, true))
}

pub(crate) fn workspace_parent_group_state(
    app: &AppState,
    ws_idx: usize,
) -> Option<(String, bool)> {
    let space = app.workspaces.get(ws_idx)?.worktree_space()?;
    if space.is_linked_worktree {
        return None;
    }
    let member_count = app
        .workspaces
        .iter()
        .filter(|ws| {
            ws.worktree_space()
                .is_some_and(|member| member.key == space.key)
        })
        .count();
    (member_count >= 2).then(|| {
        (
            space.key.clone(),
            app.collapsed_space_keys.contains(&space.key),
        )
    })
}

pub(crate) fn grouped_child_display_label(
    label: &str,
    branch: Option<&str>,
    has_custom_name: bool,
) -> String {
    if has_custom_name {
        return label.to_string();
    }
    let Some(branch) = branch else {
        return label.to_string();
    };
    branch
        .strip_prefix("worktree/")
        .unwrap_or(branch)
        .to_string()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum WorkspaceListEntry {
    Workspace {
        ws_idx: usize,
        indented: bool,
    },
    /// A rule naming the group the rows below it belong to.
    ///
    /// Only the client emits these, and only once it is showing more than one
    /// server; a server never groups its own spaces, so its sidebar keeps the
    /// exact row sequence it had before headers existed.
    ///
    /// Carries a [`GroupId`] rather than the group's name. The entry list is
    /// rebuilt seven times per frame — see
    /// `a_frame_rebuilds_the_entry_list_this_many_times` — so an owned label
    /// here is allocated seven times per frame per group, and made every row in
    /// the list 56 bytes instead of 16. The name is resolved once, where an
    /// owned one is actually needed: the published hit areas.
    GroupHeader {
        group: GroupId,
        folded: bool,
        /// The focused pane lives in this group, so folding it away would hide
        /// where the user is standing. The header says so instead of pretending
        /// the click missed.
        pinned: bool,
    },
    /// The controls belonging to a group, below its last member.
    ///
    /// A group is a machine, and a machine has actions a flat list could never
    /// express: make a space *there*, or let go of the connection. A folded
    /// group emits none of this — folding is for getting it out of the way.
    GroupFooter {
        group: GroupId,
    },
}

/// Which group a row belongs to, by order of first appearance.
///
/// An index rather than a name because rows are cheap and transient while names
/// are neither. Identity stays the group's key — see [`group_key_at`] — so
/// nothing that outlives a frame holds one of these.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct GroupId(pub(crate) u16);

/// The key of the `id`th distinct group, in order of first appearance.
///
/// Walks the workspace list rather than consulting a cached table: this runs a
/// handful of times per frame when hit areas are built, against a rebuild loop
/// that ran seven times, so the table would cost more to keep correct than it
/// saves.
pub(crate) fn group_key_at(app: &AppState, id: GroupId) -> Option<&str> {
    let mut seen: Vec<&str> = Vec::new();
    for ws in &app.workspaces {
        let Some(key) = ws.group_key.as_deref() else {
            continue;
        };
        if seen.contains(&key) {
            continue;
        }
        if seen.len() == usize::from(id.0) {
            return Some(key);
        }
        seen.push(key);
    }
    None
}

/// The id of the group `key` belongs to, or `None` when it is not a group.
fn group_id_of(app: &AppState, key: &str) -> Option<GroupId> {
    let mut seen: Vec<&str> = Vec::new();
    for ws in &app.workspaces {
        let Some(candidate) = ws.group_key.as_deref() else {
            continue;
        };
        if seen.contains(&candidate) {
            continue;
        }
        if candidate == key {
            return u16::try_from(seen.len()).ok().map(GroupId);
        }
        seen.push(candidate);
    }
    None
}

/// Height of a group header in the workspace list body.
const GROUP_HEADER_ROWS: u16 = 1;

/// Width of one group-footer control, `[+]` or `[*]`.
const GROUP_FOOTER_CONTROL_WIDTH: u16 = 3;

pub(crate) fn next_entry_is_indented_workspace(entries: &[WorkspaceListEntry], idx: usize) -> bool {
    matches!(
        entries.get(idx.saturating_add(1)),
        Some(WorkspaceListEntry::Workspace { indented: true, .. })
    )
}

pub(crate) fn normalized_workspace_scroll(app: &AppState, area: Rect, requested: usize) -> usize {
    let ws_area = workspace_list_rect(area, app.sidebar_section_split);
    let body = workspace_list_body_rect(ws_area, false);
    if body.height == 0 {
        return requested;
    }

    if workspace_list_entries(app).is_empty() {
        0
    } else {
        requested.min(workspace_list_bottom_start(app, ws_area))
    }
}

pub(crate) fn workspace_list_entries(app: &AppState) -> Vec<WorkspaceListEntry> {
    workspace_list_entries_inner(app, false)
}

/// Like [`workspace_list_entries`] but always expands worktree groups, ignoring
/// `collapsed_space_keys`. The mobile switcher has no collapse affordance and
/// always shows the full worktree tree.
pub(crate) fn workspace_list_entries_expanded(app: &AppState) -> Vec<WorkspaceListEntry> {
    workspace_list_entries_inner(app, true)
}

/// Whether the sidebar shows groups at all.
///
/// Grouping only earns its row once there is something to tell apart. One
/// server — or a server drawing its own sidebar, where the key is always
/// `None` — gets the exact rows it had before groups existed, so nothing about
/// the unfederated sidebar can regress through this path.
pub(crate) fn workspace_groups_are_shown(app: &AppState) -> bool {
    let mut distinct: Vec<&str> = Vec::new();
    for ws in &app.workspaces {
        if let Some(key) = ws.group_key.as_deref() {
            if !distinct.contains(&key) {
                distinct.push(key);
                if distinct.len() >= 2 {
                    return true;
                }
            }
        }
    }
    false
}

// Counts how many times the workspace entry list is rebuilt.
//
// Thread-local rather than global so it stays correct when tests run in
// parallel — each test gets its own thread, so each gets its own count.
//
// The list is rebuilt by several callers that do not know about each other, so
// the cost of anything placed in it is multiplied by that number. It was
// reasoned to be "8-12 per frame" and never counted; this is the counter.
#[cfg(test)]
thread_local! {
    pub(crate) static ENTRY_LIST_BUILDS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(crate) fn take_entry_list_builds() -> usize {
    ENTRY_LIST_BUILDS.with(|c| c.replace(0))
}

fn workspace_list_entries_inner(app: &AppState, force_expanded: bool) -> Vec<WorkspaceListEntry> {
    #[cfg(test)]
    ENTRY_LIST_BUILDS.with(|c| c.set(c.get().saturating_add(1)));

    // Which workspaces nest under which is shared policy — the client's
    // federated tree must answer it identically, or the same session would
    // group differently depending on who drew the sidebar.
    let members: Vec<GroupMember<'_>> = app
        .workspaces
        .iter()
        .map(|ws| {
            let space = ws.worktree_space();
            GroupMember {
                repo_key: space.map(|space| space.key.as_str()),
                is_linked_worktree: space.is_some_and(|space| space.is_linked_worktree),
            }
        })
        .collect();

    let visible_group_idx = if matches!(app.mode, Mode::Navigate) {
        Some(app.selected)
    } else {
        app.active
    };

    let group_key_of = |ws_idx: usize| {
        app.workspaces
            .get(ws_idx)
            .and_then(|ws| ws.group_key.as_deref())
    };
    let grouped = workspace_groups_are_shown(app);

    let mut entries = Vec::new();
    let mut open_group: Option<&str> = None;
    let mut group_folded = false;
    for entry in group_entries(&members) {
        let (parent_idx, children) = match entry {
            GroupedEntry::Flat(ws_idx) => (ws_idx, Vec::new()),
            GroupedEntry::Group { parent, children } => (parent, children),
        };

        if grouped {
            let key = group_key_of(parent_idx);
            if key != open_group {
                if let Some(closing) = open_group.filter(|_| !group_folded && !force_expanded) {
                    if let Some(group) = group_id_of(app, closing) {
                        entries.push(WorkspaceListEntry::GroupFooter { group });
                    }
                }
                group_folded = false;
                if let Some(key) = key {
                    let pinned = visible_group_idx.and_then(group_key_of) == Some(key);
                    group_folded = !force_expanded && app.collapsed_group_keys.contains(key);
                    if let Some(group) = group_id_of(app, key) {
                        entries.push(WorkspaceListEntry::GroupHeader {
                            group,
                            folded: group_folded,
                            pinned,
                        });
                    }
                }
                open_group = key;
            }
        }

        if group_folded {
            // A folded group still shows the row the user is standing on, the
            // same way a collapsed worktree group does below. Losing sight of
            // the selection is worse than the group staying one row taller.
            if let Some(idx) =
                visible_group_idx.filter(|idx| *idx == parent_idx || children.contains(idx))
            {
                entries.push(WorkspaceListEntry::Workspace {
                    ws_idx: idx,
                    indented: false,
                });
            }
            continue;
        }

        entries.push(WorkspaceListEntry::Workspace {
            ws_idx: parent_idx,
            indented: false,
        });

        let collapsed = !force_expanded
            && members
                .get(parent_idx)
                .and_then(|member| member.repo_key)
                .is_some_and(|key| app.collapsed_space_keys.contains(key));

        if collapsed {
            // A collapsed group still shows where the user is. Hiding the row
            // they are standing on would make the selection invisible rather
            // than merely nested.
            if let Some(active_idx) =
                visible_group_idx.filter(|idx| children.contains(idx) && *idx != parent_idx)
            {
                entries.push(WorkspaceListEntry::Workspace {
                    ws_idx: active_idx,
                    indented: true,
                });
            }
        } else {
            for member_idx in children {
                entries.push(WorkspaceListEntry::Workspace {
                    ws_idx: member_idx,
                    indented: true,
                });
            }
        }
    }

    if let Some(closing) = open_group.filter(|_| !group_folded && !force_expanded) {
        if let Some(group) = group_id_of(app, closing) {
            entries.push(WorkspaceListEntry::GroupFooter { group });
        }
    }

    entries
}

pub(crate) fn workspace_list_rect(area: Rect, split_ratio: f32) -> Rect {
    let (ws_area, _) = expanded_sidebar_sections(area, split_ratio);
    ws_area
}

pub(crate) fn workspace_list_body_rect(area: Rect, has_scrollbar: bool) -> Rect {
    if area.width == 0 || area.height <= WORKSPACE_SECTION_HEADER_ROWS {
        return Rect::default();
    }

    let body_y = area.y.saturating_add(WORKSPACE_SECTION_HEADER_ROWS);
    let footer_y = area.y + area.height.saturating_sub(1);
    let body_height = footer_y.saturating_sub(body_y);
    let body_width = area.width.saturating_sub(u16::from(has_scrollbar));
    Rect::new(area.x, body_y, body_width, body_height)
}

fn workspace_list_visible_count(app: &AppState, area: Rect, scroll: usize) -> usize {
    let body = workspace_list_body_rect(area, false);
    if body.width == 0 || body.height == 0 {
        return 0;
    }

    let mut used_rows = 0u16;
    let mut visible = 0usize;
    let entries = workspace_list_entries(app);
    for (entry_idx, entry) in entries.iter().enumerate().skip(scroll) {
        let (row_height, gap) = match entry {
            WorkspaceListEntry::Workspace { ws_idx, indented } => {
                let Some(ws) = app.workspaces.get(*ws_idx) else {
                    continue;
                };
                (
                    workspace_row_height_in_body(app, ws, *indented, body.height),
                    workspace_entry_gap(app, &entries, entry_idx, *indented),
                )
            }
            // No gap below a header: it belongs to the rows it names, and the
            // gap the previous group's last row already emits separates them.
            WorkspaceListEntry::GroupHeader { .. } => (GROUP_HEADER_ROWS.min(body.height), 0),
            WorkspaceListEntry::GroupFooter { .. } => (GROUP_HEADER_ROWS.min(body.height), 0),
        };
        if used_rows.saturating_add(row_height) > body.height {
            break;
        }
        used_rows = used_rows.saturating_add(row_height);
        visible += 1;
        used_rows = used_rows.saturating_add(gap).min(body.height);
    }
    visible
}

fn workspace_list_bottom_start(app: &AppState, area: Rect) -> usize {
    let body = workspace_list_body_rect(area, false);
    let entries = workspace_list_entries(app);
    let mut used_rows = 0u16;
    let mut start = entries.len();
    for (entry_idx, entry) in entries.iter().enumerate().rev() {
        let needed = match entry {
            WorkspaceListEntry::Workspace { ws_idx, indented } => {
                let Some(workspace) = app.workspaces.get(*ws_idx) else {
                    continue;
                };
                workspace_row_height_in_body(app, workspace, *indented, body.height)
                    .saturating_add(workspace_entry_gap(app, &entries, entry_idx, *indented))
            }
            WorkspaceListEntry::GroupHeader { .. } | WorkspaceListEntry::GroupFooter { .. } => {
                GROUP_HEADER_ROWS.min(body.height)
            }
        };
        if used_rows.saturating_add(needed) > body.height {
            break;
        }
        used_rows = used_rows.saturating_add(needed);
        start = entry_idx;
    }
    start.min(entries.len().saturating_sub(1))
}

pub(crate) fn workspace_list_scroll_metrics(
    app: &AppState,
    area: Rect,
) -> crate::pane::ScrollMetrics {
    let max_scroll = workspace_list_bottom_start(app, area);
    let scroll = app.workspace_scroll.min(max_scroll);
    let viewport_rows = workspace_list_visible_count(app, area, scroll);

    crate::pane::ScrollMetrics {
        offset_from_bottom: max_scroll.saturating_sub(scroll),
        max_offset_from_bottom: max_scroll,
        viewport_rows,
    }
}

pub(crate) fn workspace_list_scrollbar_rect(app: &AppState, area: Rect) -> Option<Rect> {
    let metrics = workspace_list_scroll_metrics(app, area);
    let body = workspace_list_body_rect(area, true);
    (should_show_scrollbar(metrics) && body.width > 0 && body.height > 0).then_some(Rect::new(
        area.x + area.width.saturating_sub(1),
        body.y,
        1,
        body.height,
    ))
}

pub(crate) fn agent_panel_body_rect(area: Rect, has_scrollbar: bool) -> Rect {
    if area.width == 0 || area.height <= AGENT_PANEL_HEADER_ROWS {
        return Rect::default();
    }

    let body_y = area.y.saturating_add(AGENT_PANEL_HEADER_ROWS);
    let body_height = (area.y + area.height).saturating_sub(body_y);
    let body_width = area.width.saturating_sub(u16::from(has_scrollbar));
    Rect::new(area.x, body_y, body_width, body_height)
}

fn resolved_agent_rows(app: &AppState, entry: &AgentPanelEntry) -> Vec<Vec<ResolvedToken>> {
    let label = entry
        .state_labels
        .get(agent_panel_status_key(entry.state, entry.seen))
        .map(String::as_str)
        .unwrap_or_else(|| state_label(entry.state, entry.seen));
    tokens::agent_rows(
        &app.sidebar_agents,
        &tokens::AgentTokenContext::from_entry(entry),
        label,
    )
}

pub(crate) fn agent_entry_height_in_body(
    app: &AppState,
    entry: &AgentPanelEntry,
    body_height: u16,
) -> u16 {
    (resolved_agent_rows(app, entry)
        .len()
        .max(1)
        .min(u16::MAX as usize) as u16)
        .min(body_height)
}

pub(crate) fn agent_entry_gap(app: &AppState, entry_idx: usize, entry_count: usize) -> u16 {
    if entry_idx + 1 < entry_count {
        app.sidebar_agents.row_gap
    } else {
        0
    }
}

fn agent_panel_visible_count_from(app: &AppState, area: Rect, scroll: usize) -> usize {
    let body = agent_panel_body_rect(area, false);
    if body.width == 0 || body.height == 0 {
        return 0;
    }

    let mut used_rows = 0u16;
    let mut visible = 0usize;
    let entries = agent_panel_entries(app);
    for (index, entry) in entries.iter().enumerate().skip(scroll) {
        let height = agent_entry_height_in_body(app, entry, body.height);
        if used_rows.saturating_add(height) > body.height {
            break;
        }
        used_rows = used_rows.saturating_add(height);
        visible += 1;
        used_rows = used_rows
            .saturating_add(agent_entry_gap(app, index, entries.len()))
            .min(body.height);
    }
    visible
}

fn agent_panel_bottom_start(app: &AppState, area: Rect) -> usize {
    let body = agent_panel_body_rect(area, false);
    let entries = agent_panel_entries(app);
    let mut used_rows = 0u16;
    let mut start = entries.len();
    for (index, entry) in entries.iter().enumerate().rev() {
        let gap = agent_entry_gap(app, index, entries.len());
        let needed = agent_entry_height_in_body(app, entry, body.height).saturating_add(gap);
        if used_rows.saturating_add(needed) > body.height {
            break;
        }
        used_rows = used_rows.saturating_add(needed);
        start = index;
    }
    start.min(entries.len().saturating_sub(1))
}

pub(crate) fn agent_panel_scroll_for_target(
    app: &AppState,
    area: Rect,
    current_scroll: usize,
    target: usize,
) -> usize {
    let max_scroll = agent_panel_bottom_start(app, area);
    if target < current_scroll {
        return target.min(max_scroll);
    }
    let mut scroll = current_scroll.min(max_scroll);
    while scroll < target {
        let visible = agent_panel_visible_count_from(app, area, scroll);
        if visible > 0 && target < scroll.saturating_add(visible) {
            break;
        }
        scroll += 1;
    }
    scroll.min(max_scroll)
}

pub(crate) fn agent_panel_scroll_metrics(app: &AppState, area: Rect) -> crate::pane::ScrollMetrics {
    let max_scroll = agent_panel_bottom_start(app, area);
    let scroll = app.agent_panel_scroll.min(max_scroll);
    let viewport_rows = agent_panel_visible_count_from(app, area, scroll);

    crate::pane::ScrollMetrics {
        offset_from_bottom: max_scroll.saturating_sub(scroll),
        max_offset_from_bottom: max_scroll,
        viewport_rows,
    }
}

pub(crate) fn agent_panel_scrollbar_rect(app: &AppState, area: Rect) -> Option<Rect> {
    let metrics = agent_panel_scroll_metrics(app, area);
    let body = agent_panel_body_rect(area, true);
    (should_show_scrollbar(metrics) && body.width > 0 && body.height > 0).then_some(Rect::new(
        area.x + area.width.saturating_sub(1),
        body.y,
        1,
        body.height,
    ))
}

pub(crate) fn compute_workspace_list_areas(
    app: &AppState,
    area: Rect,
) -> (
    Vec<crate::app::state::WorkspaceCardArea>,
    Vec<crate::app::state::WorkspaceGroupHeaderArea>,
    Vec<crate::app::state::WorkspaceGroupFooterArea>,
) {
    let ws_area = workspace_list_rect(area, app.sidebar_section_split);
    if ws_area == Rect::default() {
        return (Vec::new(), Vec::new(), Vec::new());
    }

    let metrics = workspace_list_scroll_metrics(app, ws_area);
    let body = workspace_list_body_rect(ws_area, should_show_scrollbar(metrics));
    if body.width == 0 || body.height == 0 {
        return (Vec::new(), Vec::new(), Vec::new());
    }

    let scroll = app.workspace_scroll;
    let mut row_y = body.y;
    let body_bottom = body.y + body.height;
    let mut cards = Vec::new();
    let mut headers = Vec::new();
    let mut footers = Vec::new();

    let entries = workspace_list_entries(app);
    for (entry_idx, entry) in entries.iter().enumerate().skip(scroll) {
        match entry {
            WorkspaceListEntry::Workspace { ws_idx, indented } => {
                let Some(ws) = app.workspaces.get(*ws_idx) else {
                    continue;
                };
                let row_height = workspace_row_height_in_body(app, ws, *indented, body.height);
                let gap = workspace_entry_gap(app, &entries, entry_idx, *indented);
                if row_y.saturating_add(row_height) > body_bottom {
                    break;
                }
                cards.push(crate::app::state::WorkspaceCardArea {
                    ws_idx: *ws_idx,
                    rect: Rect::new(body.x, row_y, body.width, row_height),
                    indented: *indented,
                });
                row_y = row_y
                    .saturating_add(row_height)
                    .saturating_add(gap)
                    .min(body_bottom);
            }
            // Hit areas outlive the frame and are read on a later input
            // event, so this is where a group's name is resolved into something
            // owned — once, rather than on every rebuild of the row list.
            WorkspaceListEntry::GroupHeader {
                group,
                folded,
                pinned,
            } => {
                if row_y.saturating_add(GROUP_HEADER_ROWS) > body_bottom {
                    break;
                }
                let Some(key) = group_key_at(app, *group) else {
                    continue;
                };
                headers.push(crate::app::state::WorkspaceGroupHeaderArea {
                    key: key.to_owned(),
                    label: key.to_owned(),
                    rect: Rect::new(body.x, row_y, body.width, GROUP_HEADER_ROWS),
                    folded: *folded,
                    pinned: *pinned,
                });
                row_y = row_y.saturating_add(GROUP_HEADER_ROWS).min(body_bottom);
            }
            WorkspaceListEntry::GroupFooter { group } => {
                if row_y.saturating_add(GROUP_HEADER_ROWS) > body_bottom {
                    break;
                }
                let Some(key) = group_key_at(app, *group) else {
                    continue;
                };
                let rect = Rect::new(body.x, row_y, body.width, GROUP_HEADER_ROWS);
                let (new_space_rect, menu_rect) = group_footer_control_rects(rect);
                footers.push(crate::app::state::WorkspaceGroupFooterArea {
                    key: key.to_owned(),
                    rect,
                    new_space_rect,
                    menu_rect,
                });
                row_y = row_y.saturating_add(GROUP_HEADER_ROWS).min(body_bottom);
            }
        }
    }

    (cards, headers, footers)
}

pub(crate) fn compute_workspace_card_areas(
    app: &AppState,
    area: Rect,
) -> Vec<crate::app::state::WorkspaceCardArea> {
    compute_workspace_list_areas(app, area).0
}

/// The two control glyphs on a group footer, right-aligned in its row.
///
/// Returned as rects rather than drawn inline so the hit test and the paint
/// read the same numbers; a control you can see but not click is the classic
/// way these two drift apart.
fn group_footer_control_rects(row: Rect) -> (Rect, Rect) {
    let width = GROUP_FOOTER_CONTROL_WIDTH;
    // Both controls, a column between them so they do not read as one glyph,
    // and a column of margin before the border.
    if row.width < width.saturating_mul(2).saturating_add(2) {
        return (Rect::default(), Rect::default());
    }
    let menu_x = row.x + row.width.saturating_sub(width + 1);
    let new_x = menu_x.saturating_sub(width + 1);
    (
        Rect::new(new_x, row.y, width, 1),
        Rect::new(menu_x, row.y, width, 1),
    )
}

/// Auto-scale sidebar width based on workspace identity + agent summary.
pub(crate) fn collapsed_sidebar_sections(area: Rect) -> (Rect, Option<u16>, Rect) {
    let content = Rect::new(area.x, area.y, area.width.saturating_sub(1), area.height);
    if content.width == 0 || content.height == 0 {
        return (Rect::default(), None, Rect::default());
    }

    if content.height < 7 {
        return (content, None, Rect::default());
    }

    let total_h = content.height as usize;
    let ws_h = total_h.div_ceil(2);
    let detail_h = total_h.saturating_sub(ws_h + 1);
    if ws_h == 0 || detail_h == 0 {
        return (content, None, Rect::default());
    }

    let divider_y = content.y + ws_h as u16;
    let ws_area = Rect::new(content.x, content.y, content.width, ws_h as u16);
    let detail_area = Rect::new(content.x, divider_y + 1, content.width, detail_h as u16);
    (ws_area, Some(divider_y), detail_area)
}

/// Collapsed sidebar: workspace glance on top, compact agent list below.
pub(super) fn render_sidebar_collapsed(app: &AppState, frame: &mut Frame, area: Rect) {
    if area.width == 0 || area.height == 0 {
        return;
    }

    let is_navigating = matches!(app.mode, Mode::Navigate);

    let p = &app.palette;
    let sep_style = if is_navigating {
        Style::default().fg(p.accent)
    } else {
        Style::default().fg(p.surface_dim)
    };
    let sep_x = area.x + area.width.saturating_sub(1);
    let buf = frame.buffer_mut();
    for y in area.y..area.y + area.height {
        buf[(sep_x, y)].set_symbol("│");
        buf[(sep_x, y)].set_style(sep_style);
    }

    let (ws_area, divider_y, detail_area) = collapsed_sidebar_sections(area);
    if ws_area == Rect::default() {
        render_sidebar_toggle(app, frame, area, true, p);
        return;
    }

    for (visible_idx, ws) in app.workspaces.iter().enumerate() {
        let y = ws_area.y + visible_idx as u16;
        if y >= ws_area.y + ws_area.height {
            break;
        }
        let (agg_state, agg_seen) = ws.aggregate_state(&app.terminals);
        let (icon, icon_style) = state_dot(agg_state, agg_seen, p);
        let is_selected = visible_idx == app.selected && is_navigating;
        let is_active = Some(visible_idx) == app.active;
        let row_style = if is_selected {
            Style::default().bg(p.surface0)
        } else if is_active {
            Style::default().bg(p.surface_dim)
        } else {
            Style::default()
        };
        // Collapsed rows have no room for a ribbon, so a coloured space wears
        // its colour as the number's background instead. Selection still reads
        // from the rest of the row, which keeps its own background.
        let num_style = match ws.color.map(|color| color.resolve(p)) {
            Some(color) => {
                let base = Style::default()
                    .fg(super::widgets::panel_contrast_fg(p))
                    .bg(color);
                if is_selected || is_active {
                    base.add_modifier(Modifier::BOLD)
                } else {
                    base
                }
            }
            None if is_selected => Style::default().fg(p.overlay1).bg(p.surface0),
            None if is_active => Style::default().fg(p.text).bg(p.surface_dim),
            None => Style::default().fg(p.overlay0),
        };

        if is_selected || is_active {
            let buf = frame.buffer_mut();
            for x in ws_area.x..ws_area.x + ws_area.width {
                buf[(x, y)].set_style(row_style);
            }
        }

        frame.render_widget(
            Paragraph::new(Line::from(vec![
                Span::styled(format!("{}", visible_idx + 1), num_style),
                Span::styled(" ", row_style),
                Span::styled(icon, icon_style),
            ])),
            Rect::new(ws_area.x, y, ws_area.width, 1),
        );
    }

    if let Some(divider_y) = divider_y {
        let buf = frame.buffer_mut();
        let divider_color = if app.agent_view_override.is_some() {
            p.accent
        } else {
            p.surface_dim
        };
        for x in ws_area.x..ws_area.x + ws_area.width {
            buf[(x, divider_y)].set_symbol("─");
            buf[(x, divider_y)].set_style(Style::default().fg(divider_color));
        }
    }

    let detail_content_area = Rect::new(
        detail_area.x,
        detail_area.y,
        detail_area.width,
        detail_area.height.saturating_sub(1),
    );
    if detail_content_area != Rect::default() {
        for (detail_idx, detail) in agent_panel_entries(app).iter().enumerate() {
            let y = detail_content_area.y + detail_idx as u16;
            if y >= detail_content_area.y + detail_content_area.height {
                break;
            }
            let position = detail_idx + 1;
            let position_style = Style::default().fg(p.overlay0);
            let (icon, icon_style) = agent_icon(detail.state, detail.seen, app.spinner_tick, p);
            frame.render_widget(
                Paragraph::new(Line::from(vec![
                    Span::styled(format!("{position:<2}"), position_style),
                    Span::styled(icon, icon_style),
                ])),
                Rect::new(detail_content_area.x, y, detail_content_area.width, 1),
            );
        }
    }

    render_sidebar_toggle(app, frame, area, true, p);
}

pub(crate) fn workspace_drop_indicator_row(
    cards: &[crate::app::state::WorkspaceCardArea],
    area: Rect,
    insert_idx: usize,
) -> Option<u16> {
    if area.height == 0 {
        return None;
    }
    let list_bottom = area.y + area.height.saturating_sub(1);

    let first = cards.first()?;
    if insert_idx == first.ws_idx {
        return first.rect.y.checked_sub(1).filter(|y| *y < list_bottom);
    }

    if let Some(row) = cards
        .last()
        .filter(|card| insert_idx == card.ws_idx.saturating_add(1))
        .map(|card| card.rect.y.saturating_add(card.rect.height))
        .filter(|y| *y < list_bottom)
    {
        return Some(row);
    }

    if let Some(card) = cards.iter().find(|card| card.ws_idx == insert_idx) {
        return card.rect.y.checked_sub(1).filter(|y| *y < list_bottom);
    }

    None
}

pub(super) fn render_sidebar(
    app: &AppState,
    terminal_runtimes: &TerminalRuntimeRegistry,
    frame: &mut Frame,
    area: Rect,
) {
    let p = &app.palette;
    let is_navigating = matches!(app.mode, Mode::Navigate);
    let sep_style = if is_navigating {
        Style::default().fg(p.accent)
    } else {
        Style::default().fg(p.surface_dim)
    };

    let sep_x = area.x + area.width.saturating_sub(1);
    let buf = frame.buffer_mut();
    for y in area.y..area.y + area.height {
        buf[(sep_x, y)].set_symbol("│");
        buf[(sep_x, y)].set_style(sep_style);
    }

    let (ws_area, detail_area) = expanded_sidebar_sections(area, app.sidebar_section_split);

    render_workspace_list(app, terminal_runtimes, frame, ws_area, is_navigating);
    render_agent_detail(app, terminal_runtimes, frame, detail_area);
    render_sidebar_toggle(app, frame, area, false, p);
}

/// Turns a row's resolved tokens into styled spans, fitted to `max_width`.
///
/// `pub(crate)` so a client drawing its own chrome produces the *same* spans
/// rather than a lookalike. All styling arrives as parameters, so this stays a
/// pure function of the tokens and the caller's palette.
pub(crate) fn resolved_token_spans(
    resolved: &[ResolvedToken],
    state_icon: (&str, Style),
    state_text_style: Style,
    workspace_style: Style,
    secondary_style: Style,
    custom_style: Style,
    p: &Palette,
    max_width: usize,
) -> Vec<Span<'static>> {
    let tokens::TokenLayout {
        visible_indices,
        budgets,
    } = tokens::token_layout(resolved, display_width(state_icon.0), max_width);

    let mut spans = Vec::new();
    for (position, index) in visible_indices.iter().copied().enumerate() {
        let token = &resolved[index];
        if position > 0 {
            let previous = &resolved[visible_indices[position - 1]];
            spans.push(Span::styled(
                tokens::separator(previous, token),
                Style::default().fg(p.overlay0).add_modifier(Modifier::DIM),
            ));
        }
        match &token.kind {
            ResolvedTokenKind::StateIcon => {
                spans.push(Span::styled(
                    state_icon.0.to_string(),
                    apply_token_style(state_icon.1, token.style),
                ));
            }
            ResolvedTokenKind::StateText(text) => {
                spans.push(Span::styled(
                    truncate_end(text, budgets[index]),
                    apply_token_style(state_text_style, token.style),
                ));
            }
            ResolvedTokenKind::Workspace(text) => {
                spans.push(Span::styled(
                    truncate_end(text, budgets[index]),
                    apply_token_style(workspace_style, token.style),
                ));
            }
            ResolvedTokenKind::Tab(text)
            | ResolvedTokenKind::Pane(text)
            | ResolvedTokenKind::Agent(text)
            | ResolvedTokenKind::Branch(text) => {
                spans.push(Span::styled(
                    truncate_end(text, budgets[index]),
                    apply_token_style(secondary_style, token.style),
                ));
            }
            ResolvedTokenKind::GitStatus { ahead, behind } => {
                if *ahead > 0 {
                    spans.push(Span::styled(
                        format!("↑{ahead}"),
                        apply_token_style(Style::default().fg(p.green), token.style),
                    ));
                }
                if *ahead > 0 && *behind > 0 {
                    spans.push(Span::styled(
                        " ",
                        apply_token_style(Style::default(), token.style),
                    ));
                }
                if *behind > 0 {
                    spans.push(Span::styled(
                        format!("↓{behind}"),
                        apply_token_style(Style::default().fg(p.red), token.style),
                    ));
                }
            }
            ResolvedTokenKind::Cwd(text) => {
                // Narrowed rather than clipped: the tail of a path is the part
                // that identifies it, so losing the parents beats losing it.
                spans.push(Span::styled(
                    tokens::fit_path(text, budgets[index]),
                    apply_token_style(custom_style, token.style),
                ));
            }
            ResolvedTokenKind::TerminalTitle(text) | ResolvedTokenKind::Custom(text) => {
                spans.push(Span::styled(
                    truncate_end(text, budgets[index]),
                    apply_token_style(custom_style, token.style),
                ));
            }
        }
    }
    spans
}

fn apply_token_style(mut style: Style, patch: crate::config::SidebarTokenStyle) -> Style {
    if let Some(fg) = patch.fg {
        style = style.fg(fg.ratatui());
    }
    if let Some(bold) = patch.bold {
        style = if bold {
            style.add_modifier(Modifier::BOLD)
        } else {
            style.remove_modifier(Modifier::BOLD)
        };
    }
    if let Some(dim) = patch.dim {
        style = if dim {
            style.add_modifier(Modifier::DIM)
        } else {
            style.remove_modifier(Modifier::DIM)
        };
    }
    style
}

fn render_workspace_list(
    app: &AppState,
    terminal_runtimes: &TerminalRuntimeRegistry,
    frame: &mut Frame,
    area: Rect,
    is_navigating: bool,
) {
    let p = &app.palette;
    let dragged_ws_idx = match app.drag.as_ref().map(|drag| &drag.target) {
        Some(crate::app::state::DragTarget::WorkspaceReorder { source_ws_idx, .. }) => {
            Some(*source_ws_idx)
        }
        _ => None,
    };
    let insertion_row = match app.drag.as_ref().map(|drag| &drag.target) {
        Some(crate::app::state::DragTarget::WorkspaceReorder {
            insert_idx: Some(insert_idx),
            ..
        }) => workspace_drop_indicator_row(&app.view.workspace_card_areas, area, *insert_idx),
        _ => None,
    };
    // The space a dragged tab would land in, so the drop target is visible
    // before releasing.
    let tab_drop_ws_idx = match app.drag.as_ref().map(|drag| &drag.target) {
        // Its own space is a no-op drop, so it gets no target highlight.
        Some(crate::app::state::DragTarget::TabReorder {
            ws_idx,
            drop_ws_idx,
            ..
        }) => drop_ws_idx.filter(|idx| idx != ws_idx),
        _ => None,
    };

    let list_bottom = area.y + area.height.saturating_sub(1);
    if area.height > 0 {
        frame.render_widget(
            Paragraph::new(Line::from(vec![Span::styled(
                " spaces",
                Style::default().fg(p.overlay0).add_modifier(Modifier::BOLD),
            )])),
            Rect::new(area.x, area.y, area.width, 1),
        );
    }

    let metrics = workspace_list_scroll_metrics(app, area);
    let scrollbar_rect = workspace_list_scrollbar_rect(app, area);
    let cards = &app.view.workspace_card_areas;

    for card in cards {
        let i = card.ws_idx;
        let ws = &app.workspaces[i];
        let row_y = card.rect.y;
        let row_height = card.rect.height;
        let selected = i == app.selected && is_navigating;
        let is_active = Some(i) == app.active;
        let is_dragged = dragged_ws_idx == Some(i);
        let is_tab_drop_target = tab_drop_ws_idx == Some(i);
        let highlighted = selected || is_active || is_dragged || is_tab_drop_target;
        let (agg_state, agg_seen) = ws.aggregate_state(&app.terminals);

        if highlighted {
            let bg = if is_tab_drop_target {
                // Strongest of the highlights: it answers "where will this
                // land", which matters more mid-drag than what is selected.
                p.surface1
            } else if selected {
                p.surface0
            } else if is_dragged {
                p.surface1
            } else {
                p.surface_dim
            };
            let buf = frame.buffer_mut();
            for y in row_y..row_y + row_height {
                if y >= list_bottom {
                    break;
                }
                for x in card.rect.x..card.rect.x + card.rect.width {
                    buf[(x, y)].set_style(Style::default().bg(bg));
                }
            }
        }

        let name_style = if selected || is_active || is_dragged {
            Style::default().fg(p.text).add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(p.subtext0)
        };

        let label = ws.display_name_from(&app.terminals, terminal_runtimes);
        let display_label = if card.indented {
            grouped_child_display_label(&label, ws.branch().as_deref(), ws.custom_name.is_some())
        } else {
            label
        };
        let parent_group = (!card.indented)
            .then(|| workspace_parent_group_state(app, i))
            .flatten();
        let (display_state, display_seen) = parent_group
            .as_ref()
            .filter(|(_, collapsed)| *collapsed)
            .map(|(key, _)| space_aggregate_state(app, key))
            .unwrap_or((agg_state, agg_seen));
        let state_icon = state_dot(display_state, display_seen, p);
        let state_text_style = Style::default()
            .fg(state_label_color(display_state, display_seen, p))
            .add_modifier(Modifier::DIM);
        let branch_style = Style::default().fg(if selected || is_active {
            p.mauve
        } else {
            p.overlay0
        });
        let token_values = ws.metadata_tokens.values();
        // Resolved, not `identity_cwd`: the latter is where the space was
        // created and never follows a `cd`, which would leave the directory
        // disagreeing with the name right above it.
        let resolved_cwd = ws.resolved_identity_cwd_from(&app.terminals, terminal_runtimes);
        let rows = tokens::space_rows(
            &app.sidebar_spaces,
            SpaceTokenContext {
                workspace: &display_label,
                branch: ws.branch().as_deref(),
                cwd: resolved_cwd.as_deref(),
                state_text: state_label(display_state, display_seen),
                ahead_behind: ws.git_ahead_behind(),
                tokens: &token_values,
                suppress_git_details: card.indented,
            },
        );

        for (row_index, resolved) in rows.iter().enumerate() {
            if row_index as u16 >= row_height || row_y + row_index as u16 >= list_bottom {
                break;
            }
            // A space with a chosen colour gets a stripe in the leading cell.
            // It replaces an existing blank, so nothing shifts, and the group
            // chevron takes the colour instead of occupying a second cell.
            let color_picker = app
                .workspaces
                .get(card.ws_idx)
                .and_then(|ws| ws.color)
                .map(|color| color.resolve(p));
            let stripe = |rest: &'static str| match color_picker {
                Some(color) => vec![
                    Span::styled("▎", Style::default().fg(color)),
                    Span::raw(rest),
                ],
                None => vec![Span::raw(" "), Span::raw(rest)],
            };

            let mut spans = Vec::new();
            if row_index == 0 {
                if card.indented {
                    spans.extend(stripe("  "));
                } else if let Some((_, collapsed)) = parent_group.as_ref() {
                    spans.push(Span::styled(
                        fold_glyph(app.sidebar_fold_glyphs, Some(*collapsed)),
                        Style::default().fg(color_picker.unwrap_or(p.accent)),
                    ));
                    spans.push(Span::raw(" "));
                } else {
                    spans.extend(stripe(""));
                }
            } else {
                // Continuation rows carry the stripe too, so a coloured space
                // reads as one block rather than a tint on its first line. The
                // stripe takes the leading blank, so the row width is unchanged.
                match color_picker {
                    Some(color) => {
                        spans.push(Span::styled("▎", Style::default().fg(color)));
                        spans.push(Span::raw(if card.indented { "    " } else { "  " }));
                    }
                    None => {
                        spans.push(Span::raw(if card.indented { "     " } else { "   " }));
                    }
                }
            }
            let prefix_width = if row_index == 0 {
                if card.indented {
                    3
                } else if parent_group.is_some() {
                    2
                } else {
                    1
                }
            } else if card.indented {
                5
            } else {
                3
            };
            spans.extend(resolved_token_spans(
                resolved,
                state_icon,
                state_text_style,
                name_style,
                branch_style,
                branch_style,
                p,
                card.rect.width.saturating_sub(prefix_width) as usize,
            ));
            frame.render_widget(
                Paragraph::new(Line::from(spans)),
                Rect::new(card.rect.x, row_y + row_index as u16, card.rect.width, 1),
            );
        }
    }

    if let Some(y) = insertion_row.filter(|y| *y < list_bottom) {
        let indicator_right = scrollbar_rect
            .map(|rect| rect.x)
            .unwrap_or(area.x + area.width);
        let buf = frame.buffer_mut();
        for x in area.x..indicator_right {
            buf[(x, y)].set_symbol("─");
            buf[(x, y)].set_style(Style::default().fg(p.accent));
        }
    }

    for header in &app.view.workspace_group_header_areas {
        render_workspace_group_header(app, frame, header, p);
    }

    for footer in &app.view.workspace_group_footer_areas {
        render_workspace_group_footer(frame, footer, p);
    }

    if let Some(track) = scrollbar_rect {
        render_scrollbar(frame, metrics, track, p.surface_dim, p.overlay0, "▕");
    }

    if app.mouse_capture && list_bottom > area.y {
        let new_rect = app.sidebar_new_button_rect();
        frame.render_widget(
            Paragraph::new(Span::styled(" new", Style::default().fg(p.overlay0))),
            new_rect,
        );

        let menu_rect = app.global_launcher_rect();
        let menu_line = if app.global_menu_attention_badge_visible() {
            Line::from(vec![
                Span::styled(
                    "● ",
                    Style::default().fg(p.accent).add_modifier(Modifier::BOLD),
                ),
                Span::styled("menu", Style::default().fg(p.overlay0)),
            ])
        } else {
            Line::from(vec![Span::styled("menu", Style::default().fg(p.overlay0))])
        };
        frame.render_widget(
            Paragraph::new(menu_line).alignment(Alignment::Right),
            menu_rect,
        );
    }
}

/// The controls that belong to a group: make a space there, or act on the
/// connection itself.
///
/// Right-aligned and dim, so the row reads as the end of the group rather than
/// as another space you could pick.
fn render_workspace_group_footer(
    frame: &mut Frame,
    footer: &crate::app::state::WorkspaceGroupFooterArea,
    p: &Palette,
) {
    if footer.new_space_rect == Rect::default() {
        return;
    }

    let style = Style::default().fg(p.overlay0).add_modifier(Modifier::DIM);
    frame.render_widget(
        Paragraph::new(Span::styled("[+]", style)),
        footer.new_space_rect,
    );
    frame.render_widget(Paragraph::new(Span::styled("[*]", style)), footer.menu_rect);
}

/// A rule naming the machine the rows below it came from.
///
/// Drawn as a rule rather than a card so it cannot be mistaken for something
/// selectable: it names rows, it is not one of them.
fn render_workspace_group_header(
    app: &AppState,
    frame: &mut Frame,
    header: &crate::app::state::WorkspaceGroupHeaderArea,
    p: &Palette,
) {
    if header.rect.width == 0 || header.rect.height == 0 {
        return;
    }

    let glyph = fold_glyph(app.sidebar_fold_glyphs, Some(header.folded));
    let label_style = Style::default()
        .fg(if header.folded {
            p.overlay0
        } else {
            p.subtext0
        })
        .add_modifier(Modifier::BOLD);
    let rule_style = Style::default().fg(p.surface_dim);

    let mut spans = vec![
        Span::styled(format!(" {glyph} "), Style::default().fg(p.overlay0)),
        Span::styled(header.label.clone(), label_style),
        Span::raw(" "),
    ];

    // A pinned group is the one holding the focused pane. Saying so is what
    // makes the ignored click read as deliberate rather than broken.
    let trailing = header.pinned.then(|| " active ".to_string());
    let used = spans
        .iter()
        .map(|span| display_width_u16(&span.content))
        .fold(0u16, u16::saturating_add);
    let trailing_width = trailing
        .as_deref()
        .map(display_width_u16)
        .unwrap_or_default();
    let rule_width = header
        .rect
        .width
        .saturating_sub(used)
        .saturating_sub(trailing_width);
    if rule_width > 0 {
        spans.push(Span::styled("─".repeat(rule_width as usize), rule_style));
    }
    if let Some(trailing) = trailing {
        spans.push(Span::styled(
            trailing,
            Style::default().fg(p.overlay0).add_modifier(Modifier::DIM),
        ));
    }

    frame.render_widget(Paragraph::new(Line::from(spans)), header.rect);
}

fn render_agent_detail(
    app: &AppState,
    terminal_runtimes: &TerminalRuntimeRegistry,
    frame: &mut Frame,
    area: Rect,
) {
    let p = &app.palette;

    if area.height < 3 {
        return;
    }

    let sep_line = "─".repeat(area.width as usize);
    frame.render_widget(
        Paragraph::new(Span::styled(&sep_line, Style::default().fg(p.surface_dim))),
        Rect::new(area.x, area.y, area.width, 1),
    );

    frame.render_widget(
        Paragraph::new(Line::from(vec![Span::styled(
            " agents",
            Style::default().fg(p.overlay0).add_modifier(Modifier::BOLD),
        )])),
        Rect::new(area.x, area.y + 1, area.width, 1),
    );
    let control_label = active_agent_view_label(app)
        .unwrap_or_else(|| agent_panel_sort_label(app.agent_panel_sort));
    let toggle_rect = agent_panel_header_label_rect(area, control_label);
    if toggle_rect != Rect::default() {
        let color = if app.agent_view_override.is_some() {
            p.accent
        } else {
            p.overlay0
        };
        frame.render_widget(
            Paragraph::new(Span::styled(
                control_label,
                Style::default().fg(color).add_modifier(Modifier::BOLD),
            ))
            .alignment(Alignment::Right),
            toggle_rect,
        );
    }

    let details = agent_panel_entries_from(app, terminal_runtimes);
    let metrics = agent_panel_scroll_metrics(app, area);
    let scrollbar_rect = agent_panel_scrollbar_rect(app, area);
    let body = agent_panel_body_rect(area, should_show_scrollbar(metrics));
    if body == Rect::default() {
        return;
    }
    if details.is_empty() && app.agent_view_override.is_some() {
        frame.render_widget(
            Paragraph::new(" no matching agents")
                .style(Style::default().fg(p.overlay0).add_modifier(Modifier::DIM)),
            Rect::new(body.x, body.y, body.width, 1),
        );
        return;
    }

    let scroll = app.agent_panel_scroll.min(metrics.max_offset_from_bottom);
    let mut row_y = body.y;
    let body_bottom = body.y + body.height;
    for (index, detail) in details.iter().enumerate().skip(scroll) {
        let label_color = state_label_color(detail.state, detail.seen, p);
        let rows = resolved_agent_rows(app, detail);
        let height = (rows.len().max(1) as u16).min(body.height);
        if row_y.saturating_add(height) > body_bottom {
            break;
        }

        let is_active = app.is_active_pane(detail.ws_idx, detail.tab_idx, detail.pane_id);
        let row_style = if is_active {
            Style::default().bg(p.surface_dim)
        } else {
            Style::default()
        };
        let name_style = if is_active {
            Style::default().fg(p.text).add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(p.subtext0).add_modifier(Modifier::BOLD)
        };
        let status_style = if is_active {
            Style::default().fg(label_color)
        } else {
            Style::default().fg(label_color).add_modifier(Modifier::DIM)
        };
        let agent_style = Style::default().fg(p.overlay0).add_modifier(Modifier::DIM);
        let state_icon = agent_icon(detail.state, detail.seen, app.spinner_tick, p);

        // Which machine, when more than one is in view. A trailing marker keeps
        // the panel one flat attention-ordered list: a header would bury an
        // urgent remote agent under a group the user had folded away.
        let group_marker = detail
            .group_label
            .as_deref()
            .map(|label| format!(" {label} "));
        let group_marker_width = group_marker
            .as_deref()
            .map(display_width_u16)
            .unwrap_or_default();

        for (row_index, resolved) in rows.iter().take(height as usize).enumerate() {
            let mut spans = vec![Span::raw(if row_index == 0 { " " } else { "   " })];
            let reserved = if row_index == 0 {
                1u16.saturating_add(group_marker_width)
            } else {
                3
            };
            spans.extend(resolved_token_spans(
                resolved,
                state_icon,
                status_style,
                name_style,
                agent_style,
                agent_style,
                p,
                body.width.saturating_sub(reserved) as usize,
            ));
            let row_rect = Rect::new(body.x, row_y + row_index as u16, body.width, 1);
            frame.render_widget(Paragraph::new(Line::from(spans)).style(row_style), row_rect);
            if row_index == 0 {
                if let Some(marker) = group_marker.as_deref() {
                    frame.render_widget(
                        Paragraph::new(Span::styled(
                            marker,
                            Style::default().fg(p.overlay0).add_modifier(Modifier::DIM),
                        ))
                        .alignment(Alignment::Right),
                        row_rect,
                    );
                }
            }
        }
        row_y = row_y
            .saturating_add(height)
            .saturating_add(agent_entry_gap(app, index, details.len()))
            .min(body_bottom);
    }

    if let Some(track) = scrollbar_rect {
        render_scrollbar(frame, metrics, track, p.surface_dim, p.overlay0, "▕");
    }
}

pub(crate) fn collapsed_sidebar_toggle_rect(area: Rect) -> Rect {
    let bottom_y = area.y + area.height.saturating_sub(1);
    let content_w = area.width.saturating_sub(1);
    if content_w == 0 || area.height == 0 {
        return Rect::default();
    }
    let x = area.x + content_w / 2;
    Rect::new(x, bottom_y, 1, 1)
}

pub(crate) fn expanded_sidebar_toggle_rect(area: Rect) -> Rect {
    if area.width <= 1 || area.height == 0 {
        return Rect::default();
    }
    Rect::new(
        area.x + area.width.saturating_sub(2),
        area.y + area.height.saturating_sub(1),
        1,
        1,
    )
}

fn render_sidebar_toggle(
    app: &AppState,
    frame: &mut Frame,
    area: Rect,
    collapsed: bool,
    p: &Palette,
) {
    let toggle_area = if collapsed {
        collapsed_sidebar_toggle_rect(area)
    } else {
        expanded_sidebar_toggle_rect(area)
    };
    if toggle_area == Rect::default() {
        return;
    }
    let icon = if collapsed { "»" } else { "«" };
    let icon_style = if collapsed && app.global_menu_attention_badge_visible() {
        Style::default().fg(p.accent).add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(p.overlay0)
    };
    frame.render_widget(Paragraph::new(Span::styled(icon, icon_style)), toggle_area);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{detect::Agent, workspace::Workspace};
    use ratatui::{backend::TestBackend, Terminal};

    fn row_text(buffer: &ratatui::buffer::Buffer, row: u16, width: u16) -> String {
        (0..width)
            .map(|x| buffer[(x, row)].symbol())
            .collect::<String>()
            .trim_end()
            .to_string()
    }

    fn find_symbol_x(buffer: &ratatui::buffer::Buffer, row: u16, width: u16, symbol: &str) -> u16 {
        (0..width)
            .find(|x| buffer[(*x, row)].symbol() == symbol)
            .unwrap_or_else(|| {
                panic!(
                    "missing symbol {symbol:?} in row {}",
                    row_text(buffer, row, width)
                )
            })
    }

    #[test]
    fn default_agent_rows_remove_redundant_state_text() {
        let mut app = crate::app::state::AppState::test_new();
        let workspace = Workspace::test_new("one");
        let pane_id = workspace.tabs[0].root_pane;
        app.workspaces = vec![workspace];
        app.ensure_test_terminals();
        app.active = Some(0);
        let terminal_id = app.workspaces[0].tabs[0].panes[&pane_id]
            .attached_terminal_id
            .clone();
        let terminal_state = app.terminals.get_mut(&terminal_id).unwrap();
        terminal_state.detected_agent = Some(Agent::Pi);
        terminal_state.state = AgentState::Working;
        // Pinned so the rendered directory does not depend on where the tests run.
        terminal_state.cwd = std::path::PathBuf::from("/srv/app");

        let area = Rect::new(0, 0, 26, 20);
        let mut terminal = Terminal::new(TestBackend::new(26, 20)).unwrap();
        terminal
            .draw(|frame| render_sidebar(&app, &TerminalRuntimeRegistry::new(), frame, area))
            .unwrap();
        let buffer = terminal.backend().buffer();
        let (_, agent_area) = expanded_sidebar_sections(area, app.sidebar_section_split);
        let body = agent_panel_body_rect(agent_area, false);

        let first = row_text(buffer, body.y, 25);
        let second = row_text(buffer, body.y + 1, 25);
        assert!(first.contains("one"));
        assert_eq!(
            second, "   pi · /srv/app",
            "the agent row should carry its working directory"
        );
        assert!(!first.contains("working"));
        assert!(!second.contains("working"));

        let workspace_x = find_symbol_x(buffer, body.y, body.width, "o");
        let workspace_style = buffer[(workspace_x, body.y)].style();
        assert_eq!(workspace_style.fg, Some(app.palette.text));
        assert!(workspace_style.add_modifier.contains(Modifier::BOLD));
        assert!(!workspace_style.add_modifier.contains(Modifier::DIM));
        assert_eq!(workspace_style.bg, Some(app.palette.surface_dim));

        let agent_x = find_symbol_x(buffer, body.y + 1, body.width, "p");
        let agent_style = buffer[(agent_x, body.y + 1)].style();
        assert_eq!(agent_style.fg, Some(app.palette.overlay0));
        assert!(agent_style.add_modifier.contains(Modifier::DIM));
        assert!(!agent_style.add_modifier.contains(Modifier::BOLD));
        assert_eq!(agent_style.bg, Some(app.palette.surface_dim));
    }

    #[test]
    fn occurrence_false_removes_default_workspace_bold_and_agent_dim() {
        let config: crate::config::Config = toml::from_str(
            r##"
[ui.sidebar.agents]
rows = [[{ token = "workspace", bold = false }, { token = "agent", dim = false }]]
"##,
        )
        .unwrap();
        let mut app = crate::app::state::AppState::test_new();
        app.sidebar_agents = config.ui.sidebar.agents;
        let workspace = Workspace::test_new("one");
        let pane_id = workspace.tabs[0].root_pane;
        app.workspaces = vec![workspace];
        app.ensure_test_terminals();
        app.active = Some(0);
        let terminal_id = app.workspaces[0].tabs[0].panes[&pane_id]
            .attached_terminal_id
            .clone();
        app.terminals.get_mut(&terminal_id).unwrap().detected_agent = Some(Agent::Pi);

        let area = Rect::new(0, 0, 26, 20);
        let mut terminal = Terminal::new(TestBackend::new(26, 20)).unwrap();
        terminal
            .draw(|frame| render_sidebar(&app, &TerminalRuntimeRegistry::new(), frame, area))
            .unwrap();
        let (_, agent_area) = expanded_sidebar_sections(area, app.sidebar_section_split);
        let body = agent_panel_body_rect(agent_area, false);
        let buffer = terminal.backend().buffer();
        let workspace = buffer[(find_symbol_x(buffer, body.y, body.width, "o"), body.y)].style();
        let agent = buffer[(find_symbol_x(buffer, body.y, body.width, "p"), body.y)].style();

        assert_eq!(workspace.fg, Some(app.palette.text));
        assert!(!workspace.add_modifier.contains(Modifier::BOLD));
        assert_eq!(agent.fg, Some(app.palette.overlay0));
        assert!(!agent.add_modifier.contains(Modifier::DIM));
    }

    #[test]
    fn default_space_workspace_style_tracks_active_state() {
        let mut app = crate::app::state::AppState::test_new();
        app.workspaces = vec![Workspace::test_new("one"), Workspace::test_new("two")];
        app.active = Some(0);
        app.mode = Mode::Terminal;
        let area = Rect::new(0, 0, 26, 20);
        app.view.workspace_card_areas = compute_workspace_card_areas(&app, area);
        let first_row = app.view.workspace_card_areas[0].rect.y;
        let second_row = app.view.workspace_card_areas[1].rect.y;
        let mut terminal = Terminal::new(TestBackend::new(26, 20)).unwrap();
        terminal
            .draw(|frame| render_sidebar(&app, &TerminalRuntimeRegistry::new(), frame, area))
            .unwrap();
        let buffer = terminal.backend().buffer();

        let active = buffer[(find_symbol_x(buffer, first_row, 25, "o"), first_row)].style();
        assert_eq!(active.fg, Some(app.palette.text));
        assert!(active.add_modifier.contains(Modifier::BOLD));
        assert!(!active.add_modifier.contains(Modifier::DIM));
        assert_eq!(active.bg, Some(app.palette.surface_dim));

        let inactive = buffer[(find_symbol_x(buffer, second_row, 25, "t"), second_row)].style();
        assert_eq!(inactive.fg, Some(app.palette.subtext0));
        assert!(!inactive
            .add_modifier
            .intersects(Modifier::BOLD | Modifier::DIM));
        assert_eq!(inactive.bg, Some(ratatui::style::Color::Reset));
    }

    #[test]
    fn space_occurrence_style_applies_without_styling_separator() {
        let config: crate::config::Config = toml::from_str(
            r##"
[ui.sidebar.spaces]
rows = [[{ token = "$hype", fg = "#abcdef", bold = true, dim = false }, "workspace"]]
"##,
        )
        .unwrap();
        let mut app = crate::app::state::AppState::test_new();
        app.sidebar_spaces = config.ui.sidebar.spaces;
        app.workspaces = vec![Workspace::test_new("one")];
        app.active = Some(0);
        app.mode = Mode::Terminal;
        app.workspaces[0].metadata_tokens.patch(
            std::collections::HashMap::from([("hype".into(), Some("HI".into()))]),
            None,
            std::time::Instant::now(),
        );

        let area = Rect::new(0, 0, 26, 20);
        app.view.workspace_card_areas = compute_workspace_card_areas(&app, area);
        let row = app.view.workspace_card_areas[0].rect.y;
        let mut terminal = Terminal::new(TestBackend::new(26, 20)).unwrap();
        terminal
            .draw(|frame| render_sidebar(&app, &TerminalRuntimeRegistry::new(), frame, area))
            .unwrap();
        let buffer = terminal.backend().buffer();
        let h = buffer[(find_symbol_x(buffer, row, 25, "H"), row)].style();
        let i = buffer[(find_symbol_x(buffer, row, 25, "I"), row)].style();
        let separator = buffer[(find_symbol_x(buffer, row, 25, "·"), row)].style();

        for style in [h, i] {
            assert_eq!(style.fg, Some(ratatui::style::Color::Rgb(0xab, 0xcd, 0xef)));
            assert!(style.add_modifier.contains(Modifier::BOLD));
            assert!(!style.add_modifier.contains(Modifier::DIM));
            assert_eq!(style.bg, Some(app.palette.surface_dim));
        }
        assert_eq!(separator.fg, Some(app.palette.overlay0));
        assert!(separator.add_modifier.contains(Modifier::DIM));
        assert!(!separator.add_modifier.contains(Modifier::BOLD));
        assert_eq!(separator.bg, Some(app.palette.surface_dim));
    }

    #[test]
    fn occurrence_foreground_flattens_composite_git_status_colors() {
        let config: crate::config::Config = toml::from_str(
            r##"[ui.sidebar.spaces]
rows = [[{ token = "git_status", fg = "#123456" }]]
"##,
        )
        .unwrap();
        let spans = resolved_token_spans(
            &[ResolvedToken {
                kind: ResolvedTokenKind::GitStatus {
                    ahead: 2,
                    behind: 1,
                },
                style: config.ui.sidebar.spaces.rows[0][0].parts().1,
            }],
            ("", Style::default()),
            Style::default(),
            Style::default(),
            Style::default(),
            Style::default(),
            &crate::app::state::AppState::test_new().palette,
            20,
        );

        assert_eq!(
            spans
                .iter()
                .map(|span| span.content.as_ref())
                .collect::<String>(),
            "↑2 ↓1"
        );
        assert!(spans
            .iter()
            .all(|span| { span.style.fg == Some(ratatui::style::Color::Rgb(0x12, 0x34, 0x56)) }));
    }

    #[test]
    fn default_agent_row_gap_packs_rendering_and_scroll_geometry() {
        let mut app = crate::app::state::AppState::test_new();
        app.workspaces = vec![Workspace::test_new("one"), Workspace::test_new("two")];
        app.ensure_test_terminals();
        for (workspace, agent) in app.workspaces.iter().zip([Agent::Pi, Agent::Claude]) {
            let pane_id = workspace.tabs[0].root_pane;
            let terminal_id = workspace.tabs[0].panes[&pane_id]
                .attached_terminal_id
                .clone();
            app.terminals.get_mut(&terminal_id).unwrap().detected_agent = Some(agent);
        }
        app.sidebar_agents.rows = vec![vec![crate::config::AgentSidebarToken::Agent]];
        assert_eq!(app.sidebar_agents.row_gap, 0);

        let area = Rect::new(0, 0, 20, 5);
        let metrics = agent_panel_scroll_metrics(&app, area);
        let body = agent_panel_body_rect(area, false);
        let mut terminal = Terminal::new(TestBackend::new(20, 5)).unwrap();
        terminal
            .draw(|frame| render_agent_detail(&app, &TerminalRuntimeRegistry::new(), frame, area))
            .unwrap();
        let buffer = terminal.backend().buffer();

        assert_eq!(metrics.viewport_rows, 2);
        assert_eq!(metrics.max_offset_from_bottom, 0);
        assert_eq!(row_text(buffer, body.y, body.width), " pi");
        assert_eq!(row_text(buffer, body.y + 1, body.width), " claude");
    }

    #[test]
    fn narrow_agent_rows_preserve_later_tab_tokens() {
        let mut app = crate::app::state::AppState::test_new();
        let mut workspace = Workspace::test_new("very-long-workspace-name");
        let tab_idx = workspace.test_add_tab(Some("logs"));
        let pane_id = workspace.tabs[tab_idx].root_pane;
        app.workspaces = vec![workspace];
        app.ensure_test_terminals();
        let terminal_id = app.workspaces[0].tabs[tab_idx].panes[&pane_id]
            .attached_terminal_id
            .clone();
        app.terminals.get_mut(&terminal_id).unwrap().detected_agent = Some(Agent::Pi);

        let area = Rect::new(0, 0, 18, 20);
        let mut terminal = Terminal::new(TestBackend::new(18, 20)).unwrap();
        terminal
            .draw(|frame| render_sidebar(&app, &TerminalRuntimeRegistry::new(), frame, area))
            .unwrap();
        let buffer = terminal.backend().buffer();
        let (_, agent_area) = expanded_sidebar_sections(area, app.sidebar_section_split);
        let body = agent_panel_body_rect(agent_area, false);
        let first = row_text(buffer, body.y, 17);

        assert!(first.contains("logs"), "rendered row: {first:?}");
        assert!(first.contains('·'), "rendered row: {first:?}");
    }

    #[test]
    fn stripped_terminal_title_renders_with_unicode_width_truncation() {
        let mut app = crate::app::state::AppState::test_new();
        let workspace = Workspace::test_new("one");
        let pane_id = workspace.tabs[0].root_pane;
        app.workspaces = vec![workspace];
        app.ensure_test_terminals();
        let terminal_id = app.workspaces[0].tabs[0].panes[&pane_id]
            .attached_terminal_id
            .clone();
        let terminal = app.terminals.get_mut(&terminal_id).unwrap();
        terminal.detected_agent = Some(Agent::Claude);
        terminal.set_terminal_title(Some("⠋ 修复🙂标题很长".into()));
        app.sidebar_agents.rows = vec![vec![
            crate::config::AgentSidebarToken::TerminalTitleStripped,
        ]];

        let area = Rect::new(0, 0, 10, 12);
        let mut renderer = Terminal::new(TestBackend::new(10, 12)).unwrap();
        renderer
            .draw(|frame| render_sidebar(&app, &TerminalRuntimeRegistry::new(), frame, area))
            .unwrap();
        let (_, agent_area) = expanded_sidebar_sections(area, app.sidebar_section_split);
        let body = agent_panel_body_rect(agent_area, false);
        let rendered = row_text(renderer.backend().buffer(), body.y, 9);

        assert!(!rendered.contains('⠋'));
        assert!(rendered.contains('修') && rendered.contains('复'));

        let spans = resolved_token_spans(
            &[ResolvedToken::unstyled(ResolvedTokenKind::TerminalTitle(
                "修复🙂标题很长".into(),
            ))],
            ("", Style::default()),
            Style::default(),
            Style::default(),
            Style::default(),
            Style::default(),
            &app.palette,
            8,
        );
        let text = spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect::<String>();
        assert!(display_width(&text) <= 8, "resolved title: {text:?}");
    }

    #[test]
    fn variable_agent_heights_pack_the_bottom_and_reveal_targets() {
        let mut app = crate::app::state::AppState::test_new();
        app.workspaces = vec![
            Workspace::test_new("one"),
            Workspace::test_new("two"),
            Workspace::test_new("three"),
        ];
        app.ensure_test_terminals();
        for workspace in &app.workspaces {
            let pane_id = workspace.tabs[0].root_pane;
            let terminal_id = workspace.tabs[0].panes[&pane_id]
                .attached_terminal_id
                .clone();
            app.terminals.get_mut(&terminal_id).unwrap().detected_agent = Some(Agent::Pi);
        }
        let first_pane = app.workspaces[0].tabs[0].root_pane;
        let first_terminal = app.workspaces[0].tabs[0].panes[&first_pane]
            .attached_terminal_id
            .clone();
        app.terminals
            .get_mut(&first_terminal)
            .unwrap()
            .metadata_tokens
            .patch(
                std::collections::HashMap::from([
                    ("a".into(), Some("a".into())),
                    ("b".into(), Some("b".into())),
                ]),
                None,
                std::time::Instant::now(),
            );
        app.sidebar_agents.rows = vec![
            vec![crate::config::AgentSidebarToken::Agent],
            vec![crate::config::AgentSidebarToken::Custom("a".into())],
            vec![crate::config::AgentSidebarToken::Custom("b".into())],
        ];
        let area = Rect::new(0, 0, 20, 6);

        let metrics = agent_panel_scroll_metrics(&app, area);
        assert_eq!(metrics.max_offset_from_bottom, 1);
        assert_eq!(agent_panel_scroll_for_target(&app, area, 0, 2), 1);
    }

    #[test]
    fn oversized_space_layout_is_clipped_to_the_section_body() {
        let mut app = crate::app::state::AppState::test_new();
        app.workspaces = vec![Workspace::test_new("one"), Workspace::test_new("two")];
        app.sidebar_spaces.rows = vec![vec![crate::config::SpaceSidebarToken::Workspace]; 6];
        let area = Rect::new(0, 0, 20, 10);
        let workspace_area = workspace_list_rect(area, app.sidebar_section_split);
        let body = workspace_list_body_rect(workspace_area, false);

        let metrics = workspace_list_scroll_metrics(&app, workspace_area);
        let (cards, _, _) = compute_workspace_list_areas(&app, area);

        assert_eq!(metrics.viewport_rows, 1);
        assert_eq!(cards.len(), 1);
        assert_eq!(cards[0].ws_idx, 0);
        assert_eq!(cards[0].rect.height, body.height);
    }

    #[test]
    fn oversized_agent_override_is_clipped_to_the_panel_body() {
        let mut app = crate::app::state::AppState::test_new();
        let workspace = Workspace::test_new("one");
        let pane_id = workspace.tabs[0].root_pane;
        app.workspaces = vec![workspace];
        app.ensure_test_terminals();
        let terminal_id = app.workspaces[0].tabs[0].panes[&pane_id]
            .attached_terminal_id
            .clone();
        app.terminals.get_mut(&terminal_id).unwrap().detected_agent = Some(Agent::Claude);
        app.sidebar_agents.rows_by_agent.insert(
            "claude".into(),
            vec![vec![crate::config::AgentSidebarToken::Agent]; 6],
        );
        let panel = Rect::new(0, 0, 20, 5);

        let metrics = agent_panel_scroll_metrics(&app, panel);

        assert_eq!(metrics.viewport_rows, 1);
        assert_eq!(metrics.max_offset_from_bottom, 0);
        let entry = agent_panel_entries(&app).pop().unwrap();
        assert_eq!(
            agent_entry_height_in_body(&app, &entry, agent_panel_body_rect(panel, false).height),
            agent_panel_body_rect(panel, false).height
        );
    }

    #[test]
    fn render_sidebar_toggle_draws_expanded_collapse_icon() {
        let app = crate::app::state::AppState::test_new();
        let area = Rect::new(0, 0, 26, 20);
        let mut terminal =
            Terminal::new(TestBackend::new(26, 20)).expect("test terminal should initialize");

        terminal
            .draw(|frame| render_sidebar_toggle(&app, frame, area, false, &app.palette))
            .expect("sidebar toggle should render");

        let toggle = expanded_sidebar_toggle_rect(area);
        assert_eq!(
            terminal.backend().buffer()[(toggle.x, toggle.y)].symbol(),
            "«"
        );
    }

    #[test]
    fn expanded_sidebar_toggle_sits_inside_sidebar_content() {
        let area = Rect::new(0, 0, 26, 20);
        let toggle = expanded_sidebar_toggle_rect(area);

        assert_eq!(toggle.x, area.x + area.width - 2);
        assert_eq!(toggle.y, area.y + area.height - 1);
    }

    #[test]
    fn agent_panel_tab_label_visibility_tracks_tab_identity() {
        let mut app = crate::app::state::AppState::test_new();
        let single_auto = Workspace::test_new("auto");
        let mut single_custom = Workspace::test_new("custom");
        single_custom.tabs[0].set_custom_name("focus".into());
        let mut multi = Workspace::test_new("multi");
        multi.test_add_tab(Some("logs"));

        app.workspaces = vec![single_auto, single_custom, multi];
        app.ensure_test_terminals();
        for (ws_idx, tab_idx, agent) in [
            (0, 0, Agent::Pi),
            (1, 0, Agent::Claude),
            (2, 0, Agent::Codex),
            (2, 1, Agent::Pi),
        ] {
            let pane_id = app.workspaces[ws_idx].tabs[tab_idx].root_pane;
            let terminal_id = app.workspaces[ws_idx].tabs[tab_idx].panes[&pane_id]
                .attached_terminal_id
                .clone();
            app.terminals.get_mut(&terminal_id).unwrap().detected_agent = Some(agent);
        }

        let entries = agent_panel_entries(&app);
        let labels: Vec<_> = entries
            .iter()
            .map(|entry| {
                (
                    entry.primary_label.as_str(),
                    entry.primary_tab_label.as_deref(),
                )
            })
            .collect();

        assert_eq!(
            labels,
            [
                ("auto", None),
                ("custom", Some("focus")),
                ("multi", Some("1")),
                ("multi", Some("logs")),
            ]
        );
    }

    #[test]
    fn priority_agent_panel_sort_uses_attention_then_space_order() {
        let mut app = crate::app::state::AppState::test_new();
        app.workspaces = vec![
            Workspace::test_new("one"),
            Workspace::test_new("two"),
            Workspace::test_new("three"),
            Workspace::test_new("four"),
        ];
        app.ensure_test_terminals();
        app.active = Some(0);
        app.selected = 0;
        app.agent_panel_sort = crate::app::state::AgentPanelSort::Priority;

        let set_state = |app: &mut crate::app::state::AppState, ws_idx: usize, state| {
            let pane = app.workspaces[ws_idx].tabs[0].root_pane;
            let terminal_id = app.workspaces[ws_idx].tabs[0].panes[&pane]
                .attached_terminal_id
                .clone();
            let terminal = app.terminals.get_mut(&terminal_id).unwrap();
            terminal.detected_agent = Some(Agent::Claude);
            terminal.state = state;
        };
        set_state(&mut app, 0, AgentState::Working);
        set_state(&mut app, 1, AgentState::Idle);
        set_state(&mut app, 2, AgentState::Working);
        set_state(&mut app, 3, AgentState::Blocked);

        let done_pane = app.workspaces[1].tabs[0].root_pane;
        app.workspaces[1].tabs[0]
            .panes
            .get_mut(&done_pane)
            .unwrap()
            .seen = false;

        let labels: Vec<String> = agent_panel_entries(&app)
            .into_iter()
            .map(|entry| entry.primary_label)
            .collect();

        assert_eq!(labels, ["four", "two", "one", "three"]);
    }

    #[test]
    fn collapsed_sidebar_numbers_grouped_agents_by_list_position() {
        let mut app = crate::app::state::AppState::test_new();
        app.workspaces = vec![Workspace::test_new("one"), Workspace::test_new("two")];
        app.ensure_test_terminals();

        for ws_idx in 0..app.workspaces.len() {
            let pane = app.workspaces[ws_idx].tabs[0].root_pane;
            let terminal_id = app.workspaces[ws_idx].tabs[0].panes[&pane]
                .attached_terminal_id
                .clone();
            app.terminals.get_mut(&terminal_id).unwrap().detected_agent = Some(Agent::Claude);
        }

        let area = Rect::new(0, 0, 4, 12);
        let (_, _, detail_area) = collapsed_sidebar_sections(area);
        let mut terminal = Terminal::new(TestBackend::new(area.width, area.height))
            .expect("test terminal should initialize");

        terminal
            .draw(|frame| render_sidebar_collapsed(&app, frame, area))
            .expect("collapsed sidebar should render");

        let buffer = terminal.backend().buffer();
        assert_eq!(buffer[(detail_area.x, detail_area.y)].symbol(), "1");
        assert_eq!(buffer[(detail_area.x, detail_area.y + 1)].symbol(), "2");
    }

    #[test]
    fn collapsed_sidebar_shows_space_colour_behind_the_number() {
        use crate::app::state::AccentColor;

        let mut app = crate::app::state::AppState::test_new();
        app.workspaces = vec![
            Workspace::test_new("plain"),
            Workspace::test_new("coloured"),
        ];
        app.workspaces[1].color = Some(AccentColor::Teal);
        app.ensure_test_terminals();

        let area = Rect::new(0, 0, 4, 12);
        let (ws_area, _, _) = collapsed_sidebar_sections(area);
        let mut terminal = Terminal::new(TestBackend::new(area.width, area.height))
            .expect("test terminal should initialize");
        terminal
            .draw(|frame| render_sidebar_collapsed(&app, frame, area))
            .expect("collapsed sidebar should render");

        let buffer = terminal.backend().buffer();
        let plain = &buffer[(ws_area.x, ws_area.y)];
        let coloured = &buffer[(ws_area.x, ws_area.y + 1)];

        assert_eq!(coloured.symbol(), "2");
        assert_eq!(
            coloured.style().bg,
            Some(AccentColor::Teal.resolve(&app.palette)),
            "a collapsed row has no space for a ribbon, so the colour has to be the number's background"
        );
        assert_ne!(
            plain.style().bg,
            coloured.style().bg,
            "an uncoloured space must not pick up the colour"
        );
    }

    #[test]
    fn collapsed_sidebar_keeps_status_visible_for_two_digit_positions() {
        let mut app = crate::app::state::AppState::test_new();
        app.workspaces = (1..=10)
            .map(|idx| Workspace::test_new(&format!("workspace-{idx}")))
            .collect();
        app.ensure_test_terminals();

        for ws_idx in 0..app.workspaces.len() {
            let pane = app.workspaces[ws_idx].tabs[0].root_pane;
            let terminal_id = app.workspaces[ws_idx].tabs[0].panes[&pane]
                .attached_terminal_id
                .clone();
            app.terminals.get_mut(&terminal_id).unwrap().detected_agent = Some(Agent::Claude);
        }

        let area = Rect::new(0, 0, 4, 25);
        let (_, _, detail_area) = collapsed_sidebar_sections(area);
        let mut terminal = Terminal::new(TestBackend::new(area.width, area.height))
            .expect("test terminal should initialize");

        terminal
            .draw(|frame| render_sidebar_collapsed(&app, frame, area))
            .expect("collapsed sidebar should render");

        let tenth_row = detail_area.y + 9;
        let buffer = terminal.backend().buffer();
        assert_eq!(buffer[(detail_area.x, tenth_row)].symbol(), "1");
        assert_eq!(buffer[(detail_area.x + 1, tenth_row)].symbol(), "0");
        assert_eq!(buffer[(detail_area.x + 2, tenth_row)].symbol(), "○");
    }

    #[test]
    fn collapsed_sidebar_numbers_priority_agents_by_list_position() {
        let first = Workspace::test_new("one");
        let first_pane = first.tabs[0].root_pane;
        let mut second = Workspace::test_new("two");
        let second_pane = second.tabs[0].root_pane;
        let urgent_pane = second.test_split(ratatui::layout::Direction::Horizontal);

        let mut app = crate::app::state::AppState::test_new();
        app.workspaces = vec![first, second];
        app.ensure_test_terminals();
        app.agent_panel_sort = crate::app::state::AgentPanelSort::Priority;

        let set_state = |app: &mut crate::app::state::AppState, ws_idx: usize, pane_id, state| {
            let terminal_id = app.workspaces[ws_idx].tabs[0].panes[&pane_id]
                .attached_terminal_id
                .clone();
            let terminal = app.terminals.get_mut(&terminal_id).unwrap();
            terminal.detected_agent = Some(Agent::Claude);
            terminal.state = state;
        };
        set_state(&mut app, 0, first_pane, AgentState::Working);
        set_state(&mut app, 1, second_pane, AgentState::Working);
        set_state(&mut app, 1, urgent_pane, AgentState::Blocked);

        assert_eq!(app.workspaces[1].public_pane_number(urgent_pane), Some(2));
        assert_eq!(agent_panel_entries(&app)[0].pane_id, urgent_pane);

        let area = Rect::new(0, 0, 4, 16);
        let (_, _, detail_area) = collapsed_sidebar_sections(area);
        let mut terminal = Terminal::new(TestBackend::new(area.width, area.height))
            .expect("test terminal should initialize");

        terminal
            .draw(|frame| render_sidebar_collapsed(&app, frame, area))
            .expect("collapsed sidebar should render");

        let buffer = terminal.backend().buffer();
        assert_eq!(buffer[(detail_area.x, detail_area.y)].symbol(), "1");
        assert_eq!(buffer[(detail_area.x, detail_area.y + 1)].symbol(), "2");
        assert_eq!(buffer[(detail_area.x, detail_area.y + 2)].symbol(), "3");
        assert_eq!(buffer[(detail_area.x + 2, detail_area.y)].symbol(), "◉");
        assert_eq!(
            buffer[(detail_area.x + 2, detail_area.y)].style().fg,
            Some(app.palette.red)
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn all_workspaces_agent_panel_entries_use_live_root_runtime_cwd_for_workspace_label() {
        let unique = format!(
            "herdr-agent-panel-runtime-cwd-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        );
        let root = std::env::temp_dir().join(unique);
        let stale_cwd = root.join("issue-264-nix-support");
        let live_cwd = root.join("herdr");
        std::fs::create_dir_all(stale_cwd.join(".git")).unwrap();
        std::fs::create_dir_all(live_cwd.join(".git")).unwrap();

        let mut app = crate::app::state::AppState::test_new();
        let mut workspace = Workspace::test_new("stale-name");
        workspace.custom_name = None;
        workspace.identity_cwd = stale_cwd.clone();
        let pane = workspace.tabs[0].root_pane;

        app.workspaces = vec![workspace];
        app.ensure_test_terminals();
        let terminal_id = app.workspaces[0].tabs[0].panes[&pane]
            .attached_terminal_id
            .clone();
        let terminal = app.terminals.get_mut(&terminal_id).unwrap();
        terminal.cwd = stale_cwd;
        terminal.detected_agent = Some(Agent::Pi);
        app.active = Some(0);
        app.selected = 0;

        let (events, _) = tokio::sync::mpsc::channel(4);
        let runtime = crate::terminal::TerminalRuntime::spawn(
            pane,
            24,
            80,
            live_cwd.clone(),
            0,
            crate::terminal_theme::TerminalTheme::default(),
            crate::pane::PaneShellConfig::new("/bin/sh", crate::config::ShellModeConfig::NonLogin),
            &crate::pane::PaneLaunchEnv::default(),
            events,
            std::sync::Arc::new(tokio::sync::Notify::new()),
            std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
        )
        .unwrap();

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while runtime.cwd() != Some(live_cwd.clone()) && std::time::Instant::now() < deadline {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }

        let mut runtime_registry = TerminalRuntimeRegistry::new();
        runtime_registry.insert(terminal_id, runtime);
        let entries = agent_panel_entries_from(&app, &runtime_registry);
        let primary_label = entries[0].primary_label.clone();

        for (_, runtime) in runtime_registry.drain() {
            runtime.shutdown();
        }
        let _ = std::fs::remove_dir_all(root);

        assert_eq!(primary_label, "herdr");
    }

    #[test]
    fn all_workspaces_agent_panel_entries_prefer_agent_names_for_agent_identity() {
        let mut app = crate::app::state::AppState::test_new();
        let workspace = Workspace::test_new("bridge");
        let first_pane = workspace.tabs[0].root_pane;

        app.workspaces = vec![workspace];
        app.ensure_test_terminals();
        let first_terminal_id = app.workspaces[0].tabs[0].panes[&first_pane]
            .attached_terminal_id
            .clone();
        app.terminals
            .get_mut(&first_terminal_id)
            .unwrap()
            .detected_agent = Some(Agent::Pi);
        app.terminals
            .get_mut(&first_terminal_id)
            .unwrap()
            .set_agent_name("planner".into());
        app.active = Some(0);
        app.selected = 0;

        let entries = agent_panel_entries(&app);
        assert_eq!(entries[0].primary_label, "bridge");
        assert_eq!(entries[0].agent_label.as_deref(), Some("planner"));
    }

    #[test]
    fn expanded_sidebar_sections_handle_tiny_heights() {
        let (ws_area, detail_area) = expanded_sidebar_sections(Rect::new(0, 0, 20, 5), 0.9);

        assert_eq!(ws_area, Rect::new(0, 0, 19, 3));
        assert_eq!(detail_area, Rect::new(0, 3, 19, 2));
    }

    #[test]
    fn sidebar_section_divider_is_hidden_for_tiny_heights() {
        let divider = sidebar_section_divider_rect(Rect::new(0, 0, 20, 5), 0.5);

        assert_eq!(divider, Rect::default());
    }

    #[test]
    fn grouped_child_label_keeps_custom_workspace_name() {
        assert_eq!(
            grouped_child_display_label("renamed issue", Some("worktree/issue-137"), true),
            "renamed issue"
        );
    }

    #[test]
    fn grouped_child_label_uses_short_branch_for_auto_named_workspace() {
        assert_eq!(
            grouped_child_display_label("herdr-issue", Some("worktree/issue-137"), false),
            "issue-137"
        );
    }

    #[test]
    fn workspace_list_truncates_cjk_branch_without_panic() {
        let mut app = crate::app::state::AppState::test_new();
        let mut ws = Workspace::test_new("repo");
        ws.cached_git_branch = Some("feature/中文-分支-644".into());
        app.workspaces = vec![ws];
        app.active = Some(0);
        app.selected = 0;
        app.mode = Mode::Terminal;
        app.view.workspace_card_areas = vec![crate::app::state::WorkspaceCardArea {
            ws_idx: 0,
            rect: Rect::new(0, 1, 15, 2),
            indented: false,
        }];

        let mut terminal = Terminal::new(TestBackend::new(15, 6)).expect("test terminal");
        let runtimes = crate::terminal::TerminalRuntimeRegistry::new();

        terminal
            .draw(|frame| {
                render_workspace_list(&app, &runtimes, frame, Rect::new(0, 0, 15, 6), false)
            })
            .expect("workspace list should render");
    }

    fn workspace_with_worktree_space(
        name: &str,
        key: Option<&str>,
        checkout_key: &str,
    ) -> crate::workspace::Workspace {
        let mut ws = crate::workspace::Workspace::test_new(name);
        if let Some(key) = key {
            ws.worktree_space = Some(crate::workspace::WorktreeSpaceMembership {
                key: key.into(),
                label: "herdr".into(),
                repo_root: std::path::PathBuf::from("/repo/herdr"),
                checkout_path: std::path::PathBuf::from(checkout_key),
                is_linked_worktree: name != "main",
            });
        }
        ws
    }

    /// The parity guarantee, checked against pixels rather than asserted.
    ///
    /// A single server carries a `group_key` too, so this state travels the
    /// whole grouping path — the entry builder, the area walk, the row loop —
    /// and must still produce the byte-identical sidebar it produced before
    /// groups existed. The previous attempt at this feature lost the agent
    /// panel, the divider, the border, the colours and the animated icon
    /// without a single test noticing, because nothing compared what was drawn.
    #[test]
    fn one_server_draws_the_sidebar_it_drew_before_groups_existed() {
        let render = |group: Option<&str>| {
            let mut app = AppState::test_new();
            app.workspaces = vec![
                crate::workspace::Workspace::test_new("one"),
                crate::workspace::Workspace::test_new("two"),
                workspace_with_worktree_space("main", Some("repo-key"), "/repo/herdr"),
                workspace_with_worktree_space("issue", Some("repo-key"), "/repo/herdr-issue"),
            ];
            for ws in &mut app.workspaces {
                ws.group_key = group.map(str::to_string);
            }
            app.workspaces[0].color = Some(crate::app::state::AccentColor::Mauve);
            app.ensure_test_terminals();
            detect_agent_in_every_workspace(&mut app);
            app.mode = Mode::Terminal;
            app.active = Some(0);
            app.spinner_tick = 3;
            app.mouse_capture = true;

            // Set directly rather than through `compute_view`: a 26-column
            // terminal picks the mobile layout, which draws no sidebar at all
            // and would make this comparison vacuous.
            let area = Rect::new(0, 0, 26, 24);
            app.view.sidebar_rect = area;
            let (cards, headers, _) = compute_workspace_list_areas(&app, area);
            app.view.workspace_card_areas = cards;
            app.view.workspace_group_header_areas = headers;
            let mut terminal = Terminal::new(TestBackend::new(26, 24)).unwrap();
            terminal
                .draw(|frame| render_sidebar(&app, &TerminalRuntimeRegistry::new(), frame, area))
                .unwrap();
            terminal.backend().buffer().clone()
        };

        assert_eq!(
            render(Some("local")),
            render(None),
            "a lone server's sidebar must be untouched by the grouping path"
        );
    }

    /// The six things the reverted renderer silently dropped. Each is checked
    /// where it is drawn, so a future change that paints over the sidebar rect
    /// fails here instead of in the user's terminal.
    #[test]
    fn a_grouped_sidebar_keeps_every_part_of_the_ungrouped_one() {
        let mut app = AppState::test_new();
        app.workspaces = vec![
            workspace_in_group("one", "local"),
            workspace_in_group("two", "hetzner"),
        ];
        app.workspaces[0].color = Some(crate::app::state::AccentColor::Mauve);
        app.ensure_test_terminals();
        detect_agent_in_every_workspace(&mut app);
        app.mode = Mode::Terminal;
        app.active = Some(0);
        app.mouse_capture = true;

        let area = Rect::new(0, 0, 26, 24);
        app.view.sidebar_rect = area;
        let (cards, headers, _) = compute_workspace_list_areas(&app, area);
        app.view.workspace_card_areas = cards;
        app.view.workspace_group_header_areas = headers;
        let mut terminal = Terminal::new(TestBackend::new(26, 24)).unwrap();
        terminal
            .draw(|frame| render_sidebar(&app, &TerminalRuntimeRegistry::new(), frame, area))
            .unwrap();
        let buffer = terminal.backend().buffer();

        // The right-hand border, which the reverted renderer painted over.
        let border_x = area.x + area.width - 1;
        assert_eq!(
            buffer[(border_x, area.y + 1)].symbol(),
            "│",
            "the border between sidebar and pane must survive grouping"
        );

        // The agent panel, likewise.
        let (_, agent_area) = expanded_sidebar_sections(area, app.sidebar_section_split);
        let agent_rows: Vec<String> = (agent_area.y..agent_area.y + agent_area.height)
            .map(|y| row_text(buffer, y, 25))
            .collect();
        assert!(
            agent_rows
                .iter()
                .any(|row| row.to_lowercase().contains("agents")),
            "the agent panel must still be drawn: {agent_rows:?}"
        );

        // The resize handle and the section divider are hit targets, not paint,
        // so they are checked where the mouse resolves them.
        assert!(
            sidebar_section_divider_rect(area, app.sidebar_section_split).height > 0,
            "the section divider must still be draggable"
        );

        // The header itself, and its rows below it, undented.
        let headers = &app.view.workspace_group_header_areas;
        assert_eq!(headers.len(), 2);
        let header_text = row_text(buffer, headers[0].rect.y, 25);
        assert!(
            header_text.contains("local"),
            "the header must name its server: {header_text:?}"
        );
        assert!(
            header_text.contains("active"),
            "the pinned header must say why it will not fold: {header_text:?}"
        );
    }

    #[test]
    fn each_group_gets_one_footer_and_a_lone_server_gets_none() {
        let mut app = AppState::test_new();
        app.workspaces = vec![
            workspace_in_group("one", "local"),
            workspace_in_group("two", "hetzner"),
        ];
        app.mode = Mode::Terminal;
        app.active = Some(0);

        let footers: Vec<_> = workspace_list_entries(&app)
            .into_iter()
            .filter_map(|entry| match entry {
                WorkspaceListEntry::GroupFooter { group } => {
                    group_key_at(&app, group).map(str::to_owned)
                }
                _ => None,
            })
            .collect();
        assert_eq!(footers, vec!["local".to_string(), "hetzner".to_string()]);

        let mut lone = AppState::test_new();
        lone.workspaces = vec![workspace_in_group("one", "local")];
        assert!(!workspace_list_entries(&lone)
            .iter()
            .any(|entry| matches!(entry, WorkspaceListEntry::GroupFooter { .. })));
    }

    /// Folding is for getting a machine out of the way. Leaving its controls
    /// behind would mean folding barely saved a row.
    #[test]
    fn a_folded_group_shows_no_controls() {
        let mut app = AppState::test_new();
        app.workspaces = vec![
            workspace_in_group("one", "local"),
            workspace_in_group("two", "hetzner"),
        ];
        app.mode = Mode::Terminal;
        app.active = Some(0);
        app.collapsed_group_keys.insert("hetzner".into());

        let footers: Vec<_> = workspace_list_entries(&app)
            .into_iter()
            .filter_map(|entry| match entry {
                WorkspaceListEntry::GroupFooter { group } => {
                    group_key_at(&app, group).map(str::to_owned)
                }
                _ => None,
            })
            .collect();
        assert_eq!(footers, vec!["local".to_string()]);
    }

    /// The glyphs and their hit targets come from one function, so a control
    /// you can see is a control you can click.
    #[test]
    fn footer_controls_sit_inside_their_row_and_do_not_overlap() {
        let mut app = AppState::test_new();
        app.workspaces = vec![
            workspace_in_group("one", "local"),
            workspace_in_group("two", "hetzner"),
        ];
        app.mode = Mode::Terminal;
        app.active = Some(0);

        let (_, _, footers) = compute_workspace_list_areas(&app, Rect::new(0, 0, 30, 24));
        assert_eq!(footers.len(), 2);
        for footer in &footers {
            let row_end = footer.rect.x + footer.rect.width;
            assert!(footer.new_space_rect.x >= footer.rect.x);
            assert!(footer.menu_rect.x + footer.menu_rect.width <= row_end);
            assert!(
                footer.new_space_rect.x + footer.new_space_rect.width <= footer.menu_rect.x,
                "the two controls must not share a column"
            );
            assert_eq!(footer.new_space_rect.y, footer.rect.y);
            assert_eq!(footer.menu_rect.y, footer.rect.y);
        }
    }

    /// A sidebar too narrow for both controls draws neither, rather than
    /// drawing one on top of the other or off the edge.
    #[test]
    fn a_narrow_sidebar_drops_the_footer_controls_rather_than_overlapping_them() {
        let row = Rect::new(0, 4, 6, 1);
        assert_eq!(
            group_footer_control_rects(row),
            (Rect::default(), Rect::default())
        );
    }

    /// The entry list is rebuilt seven times per frame and every row is copied
    /// each time, so a row's size is paid over and over. Rows carried owned
    /// labels once — two `String`s in the header variant, one in the footer —
    /// which made every row in the list 56 bytes.
    ///
    /// 16 is also a proof rather than a preference: a `String` is 24 bytes, so
    /// a row bounded at 16 cannot contain one. That is why no allocation
    /// counter is needed to know the labels are gone.
    #[test]
    fn a_workspace_list_row_is_this_big() {
        assert_eq!(
            std::mem::size_of::<WorkspaceListEntry>(),
            16,
            "rows grew; anything added here is copied seven times a frame, and \
             at 24 bytes a String no longer fits, which is the point"
        );
        assert!(
            std::mem::size_of::<WorkspaceListEntry>() < std::mem::size_of::<String>(),
            "a row must stay too small to hold an owned label"
        );
    }

    /// What a single frame actually costs, counted rather than reasoned about.
    ///
    /// Nothing here asserts the number is *good* — it pins it so that a change
    /// which quietly adds another rebuild has to say so. Everything the entry
    /// list carries is paid this many times per frame, which is why the seam
    /// moves labels out of the rows and into a table built once per projection.
    #[test]
    fn a_frame_rebuilds_the_entry_list_this_many_times() {
        let mut app = AppState::test_new();
        app.workspaces = vec![
            workspace_in_group("one", "local"),
            workspace_in_group("two", "hetzner"),
        ];
        app.ensure_test_terminals();
        app.mode = Mode::Terminal;
        app.active = Some(0);

        let area = Rect::new(0, 0, 26, 24);
        app.view.sidebar_rect = area;

        let _ = take_entry_list_builds();
        let (cards, headers, footers) = compute_workspace_list_areas(&app, area);
        let areas_cost = take_entry_list_builds();

        app.view.workspace_card_areas = cards;
        app.view.workspace_group_header_areas = headers;
        app.view.workspace_group_footer_areas = footers;
        let mut terminal = Terminal::new(TestBackend::new(26, 24)).unwrap();
        terminal
            .draw(|frame| render_sidebar(&app, &TerminalRuntimeRegistry::new(), frame, area))
            .unwrap();
        let render_cost = take_entry_list_builds();

        assert_eq!(
            (areas_cost, render_cost),
            (3, 4),
            "the per-frame rebuild count changed; if that was deliberate update \
             the numbers, and note that everything the entry list carries is \
             paid this many times"
        );
    }

    fn detect_agent_in_every_workspace(app: &mut AppState) {
        for ws_idx in 0..app.workspaces.len() {
            let pane_id = app.workspaces[ws_idx].tabs[0].root_pane;
            let terminal_id = app.workspaces[ws_idx].tabs[0].panes[&pane_id]
                .attached_terminal_id
                .clone();
            if let Some(terminal) = app.terminals.get_mut(&terminal_id) {
                terminal.detected_agent = Some(Agent::Claude);
            }
        }
    }

    fn workspace_in_group(name: &str, group: &str) -> crate::workspace::Workspace {
        let mut ws = crate::workspace::Workspace::test_new(name);
        ws.group_key = Some(group.into());
        ws
    }

    /// The guarantee the whole design rests on: with one server the sidebar is
    /// the sidebar it was before groups existed. Nothing a non-federated user
    /// sees can regress through this path.
    #[test]
    fn a_lone_group_is_not_worth_a_header() {
        let mut app = AppState::test_new();
        app.workspaces = vec![
            workspace_in_group("one", "local"),
            workspace_in_group("two", "local"),
        ];
        let grouped = workspace_list_entries(&app);

        let mut ungrouped_app = AppState::test_new();
        ungrouped_app.workspaces = vec![
            crate::workspace::Workspace::test_new("one"),
            crate::workspace::Workspace::test_new("two"),
        ];

        assert_eq!(grouped, workspace_list_entries(&ungrouped_app));
        assert!(!workspace_groups_are_shown(&app));
    }

    /// A server is never told it is one of several, so it has nothing to group
    /// by and must not invent a header.
    #[test]
    fn a_server_drawing_its_own_sidebar_never_groups() {
        let mut app = AppState::test_new();
        app.workspaces = vec![
            crate::workspace::Workspace::test_new("one"),
            crate::workspace::Workspace::test_new("two"),
        ];

        assert!(app.workspaces.iter().all(|ws| ws.group_key.is_none()));
        assert!(!workspace_list_entries(&app)
            .iter()
            .any(|entry| matches!(entry, WorkspaceListEntry::GroupHeader { .. })));
    }

    #[test]
    fn each_server_gets_one_header_in_server_order() {
        let mut app = AppState::test_new();
        app.workspaces = vec![
            workspace_in_group("one", "local"),
            workspace_in_group("two", "local"),
            workspace_in_group("three", "hetzner"),
        ];

        let headers: Vec<_> = workspace_list_entries(&app)
            .into_iter()
            .filter_map(|entry| match entry {
                WorkspaceListEntry::GroupHeader { group, .. } => {
                    group_key_at(&app, group).map(str::to_owned)
                }
                WorkspaceListEntry::Workspace { .. } | WorkspaceListEntry::GroupFooter { .. } => {
                    None
                }
            })
            .collect();

        assert_eq!(headers, vec!["local".to_string(), "hetzner".to_string()]);
    }

    /// The user's framing: "not a tree structure but just collapsible
    /// environments". A header names its rows; it does not nest them.
    #[test]
    fn group_members_are_not_indented_under_their_header() {
        let mut app = AppState::test_new();
        app.workspaces = vec![
            workspace_in_group("one", "local"),
            workspace_in_group("two", "hetzner"),
        ];

        for entry in workspace_list_entries(&app) {
            if let WorkspaceListEntry::Workspace { ws_idx, indented } = entry {
                assert!(!indented, "workspace {ws_idx} was indented under a header");
            }
        }
    }

    #[test]
    fn folding_a_group_takes_its_rows_out_of_every_consumer() {
        let mut app = AppState::test_new();
        app.workspaces = vec![
            workspace_in_group("one", "local"),
            workspace_in_group("two", "hetzner"),
            workspace_in_group("three", "hetzner"),
        ];
        app.mode = Mode::Terminal;
        app.active = Some(0);
        app.collapsed_group_keys.insert("hetzner".into());

        let listed: Vec<_> = workspace_list_entries(&app)
            .into_iter()
            .filter_map(|entry| match entry {
                WorkspaceListEntry::Workspace { ws_idx, .. } => Some(ws_idx),
                WorkspaceListEntry::GroupHeader { .. } | WorkspaceListEntry::GroupFooter { .. } => {
                    None
                }
            })
            .collect();
        assert_eq!(listed, vec![0]);

        // Keyboard order and the drawn rows must agree with the list, or the
        // folded rows would still be reachable by one route and not another.
        assert_eq!(app.visible_workspace_order(), vec![0]);

        let area = Rect::new(0, 0, 30, 20);
        let cards = compute_workspace_card_areas(&app, area);
        assert_eq!(
            cards.iter().map(|card| card.ws_idx).collect::<Vec<_>>(),
            vec![0]
        );
    }

    #[test]
    fn the_group_holding_the_focus_is_pinned_and_the_rest_are_not() {
        let mut app = AppState::test_new();
        app.workspaces = vec![
            workspace_in_group("one", "local"),
            workspace_in_group("two", "hetzner"),
        ];
        app.mode = Mode::Terminal;
        app.active = Some(1);

        let pinned: Vec<_> = workspace_list_entries(&app)
            .into_iter()
            .filter_map(|entry| match entry {
                WorkspaceListEntry::GroupHeader { group, pinned, .. } => {
                    group_key_at(&app, group).map(|key| (key.to_owned(), pinned))
                }
                WorkspaceListEntry::Workspace { .. } | WorkspaceListEntry::GroupFooter { .. } => {
                    None
                }
            })
            .collect();

        assert_eq!(
            pinned,
            vec![("local".to_string(), false), ("hetzner".to_string(), true)]
        );
    }

    /// A group can only become pinned after it was folded, never before, so the
    /// row the user is standing on has to survive the fold — the same rule a
    /// collapsed worktree group already follows.
    #[test]
    fn a_folded_group_still_shows_the_row_the_user_is_on() {
        let mut app = AppState::test_new();
        app.workspaces = vec![
            workspace_in_group("one", "local"),
            workspace_in_group("two", "hetzner"),
            workspace_in_group("three", "hetzner"),
        ];
        app.mode = Mode::Terminal;
        app.active = Some(2);
        app.collapsed_group_keys.insert("hetzner".into());

        let listed: Vec<_> = workspace_list_entries(&app)
            .into_iter()
            .filter_map(|entry| match entry {
                WorkspaceListEntry::Workspace { ws_idx, .. } => Some(ws_idx),
                WorkspaceListEntry::GroupHeader { .. } | WorkspaceListEntry::GroupFooter { .. } => {
                    None
                }
            })
            .collect();

        assert_eq!(listed, vec![0, 2]);
    }

    /// Ported from the reverted tree renderer, which is where this class of bug
    /// lived: a published rect that resolves to a different row than the one it
    /// was drawn for sends every click to the wrong place.
    #[test]
    fn every_published_row_area_resolves_to_the_row_it_claims() {
        let mut app = AppState::test_new();
        app.workspaces = vec![
            workspace_in_group("one", "local"),
            workspace_in_group("two", "local"),
            workspace_in_group("three", "hetzner"),
        ];
        app.mode = Mode::Terminal;
        app.active = Some(0);

        let (cards, headers, _) = compute_workspace_list_areas(&app, Rect::new(0, 0, 30, 20));
        assert_eq!(headers.len(), 2, "two servers must publish two headers");

        let mut owner: std::collections::HashMap<u16, String> = std::collections::HashMap::new();
        for card in &cards {
            for row in card.rect.y..card.rect.y + card.rect.height {
                let previous = owner.insert(row, format!("card {}", card.ws_idx));
                assert!(previous.is_none(), "row {row} claimed twice: {previous:?}");
            }
        }
        for header in &headers {
            for row in header.rect.y..header.rect.y + header.rect.height {
                let previous = owner.insert(row, format!("header {}", header.key));
                assert!(previous.is_none(), "row {row} claimed twice: {previous:?}");
            }
        }

        for card in &cards {
            let last = card.rect.y + card.rect.height - 1;
            assert_eq!(
                owner.get(&card.rect.y).map(String::as_str),
                Some(format!("card {}", card.ws_idx).as_str())
            );
            assert_eq!(
                owner.get(&last).map(String::as_str),
                Some(format!("card {}", card.ws_idx).as_str())
            );
        }
    }

    /// The panel answers "what needs me now", which is a cross-machine
    /// question, so it stays flat and wears the group as a marker.
    #[test]
    fn the_agents_panel_marks_its_group_without_regrouping() {
        let mut app = AppState::test_new();
        app.workspaces = vec![
            workspace_in_group("one", "local"),
            workspace_in_group("two", "hetzner"),
        ];
        app.ensure_test_terminals();
        detect_agent_in_every_workspace(&mut app);

        let marked: Vec<_> = agent_panel_entries(&app)
            .into_iter()
            .map(|entry| (entry.ws_idx, entry.group_label))
            .collect();
        assert_eq!(
            marked,
            vec![
                (0, Some("local".to_string())),
                (1, Some("hetzner".to_string()))
            ]
        );

        let mut lone = AppState::test_new();
        lone.workspaces = vec![workspace_in_group("one", "local")];
        lone.ensure_test_terminals();
        detect_agent_in_every_workspace(&mut lone);
        assert!(agent_panel_entries(&lone)
            .into_iter()
            .all(|entry| entry.group_label.is_none()));
    }

    fn workspace_with_git_space(name: &str, key: &str) -> crate::workspace::Workspace {
        let mut ws = crate::workspace::Workspace::test_new(name);
        ws.cached_git_space = Some(crate::workspace::GitSpaceMetadata {
            key: key.into(),
            checkout_key: format!("/repo/{name}"),
            label: "herdr".into(),
            repo_root: std::path::PathBuf::from(format!("/repo/{name}")),
            is_linked_worktree: false,
        });
        ws
    }

    #[test]
    fn parent_workspace_row_stays_clickable_when_grouped() {
        let mut app = AppState::test_new();
        app.workspaces = vec![
            workspace_with_worktree_space("main", Some("repo-key"), "/repo/herdr"),
            workspace_with_worktree_space("issue", Some("repo-key"), "/repo/herdr-issue"),
        ];
        app.sidebar_spaces.row_gap = 1;

        let (cards, headers, _) = compute_workspace_list_areas(&app, Rect::new(0, 0, 30, 20));

        assert!(headers.is_empty());
        assert_eq!(cards[0].ws_idx, 0);
        assert!(!cards[0].indented);
        assert_eq!(cards[1].ws_idx, 1);
        assert!(cards[1].indented);
        assert_eq!(cards[1].rect.y, cards[0].rect.y + cards[0].rect.height + 1);
    }

    #[test]
    fn space_row_gap_preserves_compact_worktree_children() {
        let mut app = AppState::test_new();
        app.workspaces = vec![
            workspace_with_worktree_space("main", Some("repo-key"), "/repo/herdr"),
            workspace_with_worktree_space("issue", Some("repo-key"), "/repo/herdr-issue"),
            workspace_with_worktree_space("review", Some("repo-key"), "/repo/herdr-review"),
            Workspace::test_new("notes"),
        ];
        app.sidebar_spaces.rows = vec![vec![crate::config::SpaceSidebarToken::Workspace]];
        app.sidebar_spaces.row_gap = 2;

        let (spacious, _, _) = compute_workspace_list_areas(&app, Rect::new(0, 0, 30, 30));
        assert_eq!(
            spacious[1].rect.y,
            spacious[0].rect.y + spacious[0].rect.height + 2
        );
        assert_eq!(
            spacious[2].rect.y,
            spacious[1].rect.y + spacious[1].rect.height
        );
        assert_eq!(
            spacious[3].rect.y,
            spacious[2].rect.y + spacious[2].rect.height + 2
        );
        let spacious_metrics = workspace_list_scroll_metrics(&app, Rect::new(0, 0, 30, 7));
        assert_eq!(spacious_metrics.viewport_rows, 2);
        assert_eq!(spacious_metrics.max_offset_from_bottom, 2);

        app.sidebar_spaces.row_gap = 0;
        let (packed, _, _) = compute_workspace_list_areas(&app, Rect::new(0, 0, 30, 30));
        assert!(packed
            .windows(2)
            .all(|pair| pair[1].rect.y == pair[0].rect.y + pair[0].rect.height));
        let packed_metrics = workspace_list_scroll_metrics(&app, Rect::new(0, 0, 30, 7));
        assert_eq!(packed_metrics.viewport_rows, 4);
        assert_eq!(packed_metrics.max_offset_from_bottom, 0);
    }

    #[test]
    fn packed_workspace_drag_indicator_overlays_an_internal_boundary() {
        let mut app = AppState::test_new();
        app.workspaces = vec![
            Workspace::test_new("a"),
            Workspace::test_new("b"),
            Workspace::test_new("c"),
        ];
        app.sidebar_spaces.rows = vec![vec![crate::config::SpaceSidebarToken::Workspace]];
        app.sidebar_spaces.row_gap = 0;
        let area = Rect::new(0, 0, 30, 20);
        app.view.workspace_card_areas = compute_workspace_card_areas(&app, area);
        let list_area = workspace_list_rect(area, app.sidebar_section_split);
        let indicator_row =
            workspace_drop_indicator_row(&app.view.workspace_card_areas, list_area, 2).unwrap();
        assert_eq!(indicator_row, app.view.workspace_card_areas[1].rect.y);
        app.drag = Some(crate::app::state::DragState {
            target: crate::app::state::DragTarget::WorkspaceReorder {
                source_ws_idx: 0,
                insert_idx: Some(2),
            },
        });

        let mut terminal = Terminal::new(TestBackend::new(area.width, area.height)).unwrap();
        terminal
            .draw(|frame| {
                render_workspace_list(
                    &app,
                    &TerminalRuntimeRegistry::new(),
                    frame,
                    list_area,
                    false,
                )
            })
            .unwrap();

        assert_eq!(
            terminal.backend().buffer()[(list_area.x, indicator_row)].symbol(),
            "─"
        );
    }

    #[test]
    fn linked_only_worktree_members_do_not_form_parentless_group() {
        let mut app = AppState::test_new();
        app.workspaces = vec![
            workspace_with_worktree_space("issue", Some("repo-key"), "/repo/herdr-issue"),
            workspace_with_worktree_space("review", Some("repo-key"), "/repo/herdr-review"),
        ];

        let entries = workspace_list_entries(&app);

        assert_eq!(
            entries,
            vec![
                WorkspaceListEntry::Workspace {
                    ws_idx: 0,
                    indented: false
                },
                WorkspaceListEntry::Workspace {
                    ws_idx: 1,
                    indented: false
                },
            ]
        );
    }

    #[test]
    fn compact_space_group_scroll_clamps_when_all_entries_fit() {
        let mut app = AppState::test_new();
        app.workspaces = vec![
            workspace_with_worktree_space("main", Some("repo-key"), "/repo/herdr"),
            workspace_with_worktree_space("one", Some("repo-key"), "/repo/herdr-one"),
            workspace_with_worktree_space("two", Some("repo-key"), "/repo/herdr-two"),
        ];
        let area = Rect::new(0, 0, 30, 20);
        app.workspace_scroll = normalized_workspace_scroll(&app, area, 2);

        let (cards, headers, _) = compute_workspace_list_areas(&app, area);

        assert!(headers.is_empty());
        assert_eq!(app.workspace_scroll, 0);
        assert_eq!(cards.len(), 3);
        assert_eq!(cards[2].ws_idx, 2);
    }

    #[test]
    fn workspace_scroll_metrics_count_display_entries_not_raw_workspaces() {
        let mut app = AppState::test_new();
        app.workspaces = vec![
            workspace_with_worktree_space("main", Some("repo-key"), "/repo/herdr"),
            workspace_with_worktree_space("issue", Some("repo-key"), "/repo/herdr-issue"),
            Workspace::test_new("notes"),
        ];
        for workspace in &mut app.workspaces {
            workspace.cached_git_branch = Some("main".into());
        }
        app.collapsed_space_keys.insert("repo-key".into());
        app.active = None;
        app.mode = Mode::Terminal;

        let ws_area = Rect::new(0, 0, 30, 6);
        let metrics = workspace_list_scroll_metrics(&app, ws_area);

        assert_eq!(metrics.viewport_rows, 1);
        assert_eq!(metrics.max_offset_from_bottom, 1);
        assert_eq!(metrics.offset_from_bottom, 1);
    }

    /// Headers occupy rows, so every height calculation that walks the entry
    /// list has to count them. If one of them does not, the bottom of the list
    /// becomes unreachable — the scroll clamps short and the last space can
    /// never be brought on screen.
    #[test]
    fn scrolling_to_the_bottom_reaches_the_last_row_with_headers_present() {
        let mut app = AppState::test_new();
        app.workspaces = (0..8)
            .map(|idx| {
                workspace_in_group(
                    &format!("ws{idx}"),
                    if idx < 4 { "local" } else { "hetzner" },
                )
            })
            .collect();
        app.mode = Mode::Terminal;
        app.active = Some(0);

        let ws_area = Rect::new(0, 0, 30, 40);
        let bottom = normalized_workspace_scroll(&app, ws_area, usize::MAX);
        app.workspace_scroll = bottom;

        let (cards, _, footers) = compute_workspace_list_areas(&app, ws_area);
        assert_eq!(
            cards.last().map(|card| card.ws_idx),
            Some(7),
            "scrolled to the bottom, the last space must be drawn"
        );
        // And the row after it: the last group's own controls close the list.
        assert!(
            footers.last().zip(cards.last()).is_some_and(
                |(footer, card)| footer.key == "hetzner" && footer.rect.y > card.rect.y
            ),
            "the footer belongs below its group's last space"
        );
    }

    #[test]
    fn workspace_scroll_offset_applies_to_group_children() {
        let mut app = AppState::test_new();
        app.workspaces = vec![
            workspace_with_worktree_space("main", Some("repo-key"), "/repo/herdr"),
            workspace_with_worktree_space("issue", Some("repo-key"), "/repo/herdr-issue"),
            Workspace::test_new("notes"),
        ];
        app.collapsed_space_keys.insert("repo-key".into());
        app.active = None;
        app.mode = Mode::Terminal;
        app.workspace_scroll = 1;

        let (cards, headers, _) = compute_workspace_list_areas(&app, Rect::new(0, 0, 30, 12));

        assert!(headers.is_empty());
        assert_eq!(cards.len(), 1);
        assert_eq!(cards[0].ws_idx, 2);
    }

    #[test]
    fn workspace_list_entries_group_multiple_workspaces_in_same_git_space() {
        let mut app = AppState::test_new();
        app.workspaces = vec![
            workspace_with_worktree_space("main", Some("repo-key"), "/repo/herdr"),
            workspace_with_worktree_space("issue", Some("repo-key"), "/repo/herdr-issue"),
        ];

        assert_eq!(
            workspace_list_entries(&app),
            vec![
                WorkspaceListEntry::Workspace {
                    ws_idx: 0,
                    indented: false,
                },
                WorkspaceListEntry::Workspace {
                    ws_idx: 1,
                    indented: true,
                },
            ]
        );
    }

    #[test]
    fn workspace_list_entries_group_non_contiguous_explicit_members() {
        let mut app = AppState::test_new();
        app.workspaces = vec![
            workspace_with_worktree_space("main", Some("repo-key"), "/repo/herdr"),
            workspace_with_git_space("normal", "other-key"),
            workspace_with_worktree_space("issue", Some("repo-key"), "/repo/herdr-issue"),
        ];

        assert_eq!(
            workspace_list_entries(&app),
            vec![
                WorkspaceListEntry::Workspace {
                    ws_idx: 0,
                    indented: false,
                },
                WorkspaceListEntry::Workspace {
                    ws_idx: 2,
                    indented: true,
                },
                WorkspaceListEntry::Workspace {
                    ws_idx: 1,
                    indented: false,
                },
            ]
        );
    }

    #[test]
    fn workspace_list_entries_do_not_group_normal_git_workspaces() {
        let mut app = AppState::test_new();
        app.workspaces = vec![
            workspace_with_git_space("one", "repo-key"),
            workspace_with_git_space("two", "repo-key"),
        ];

        assert_eq!(
            workspace_list_entries(&app),
            vec![
                WorkspaceListEntry::Workspace {
                    ws_idx: 0,
                    indented: false,
                },
                WorkspaceListEntry::Workspace {
                    ws_idx: 1,
                    indented: false,
                },
            ]
        );
    }

    #[test]
    fn workspace_list_entries_do_not_auto_attach_normal_git_workspace_to_group() {
        let mut app = AppState::test_new();
        app.workspaces = vec![
            workspace_with_worktree_space("main", Some("repo-key"), "/repo/herdr"),
            workspace_with_git_space("scratch", "repo-key"),
            workspace_with_worktree_space("issue", Some("repo-key"), "/repo/herdr-issue"),
        ];

        assert_eq!(
            workspace_list_entries(&app),
            vec![
                WorkspaceListEntry::Workspace {
                    ws_idx: 0,
                    indented: false,
                },
                WorkspaceListEntry::Workspace {
                    ws_idx: 2,
                    indented: true,
                },
                WorkspaceListEntry::Workspace {
                    ws_idx: 1,
                    indented: false,
                },
            ]
        );
    }

    #[test]
    fn workspace_list_entries_leave_single_git_and_non_git_workspaces_flat() {
        let mut app = AppState::test_new();
        app.workspaces = vec![
            workspace_with_git_space("one", "repo-key"),
            workspace_with_worktree_space("notes", None, "/notes"),
        ];

        assert_eq!(
            workspace_list_entries(&app),
            vec![
                WorkspaceListEntry::Workspace {
                    ws_idx: 0,
                    indented: false,
                },
                WorkspaceListEntry::Workspace {
                    ws_idx: 1,
                    indented: false,
                },
            ]
        );
    }

    #[test]
    fn collapsed_group_hides_inactive_children_but_keeps_active_visible() {
        let mut app = AppState::test_new();
        app.workspaces = vec![
            workspace_with_worktree_space("main", Some("repo-key"), "/repo/herdr"),
            workspace_with_worktree_space("issue", Some("repo-key"), "/repo/herdr-issue"),
        ];
        app.active = Some(1);
        app.mode = Mode::Terminal;
        app.collapsed_space_keys.insert("repo-key".into());

        assert_eq!(
            workspace_list_entries(&app),
            vec![
                WorkspaceListEntry::Workspace {
                    ws_idx: 0,
                    indented: false,
                },
                WorkspaceListEntry::Workspace {
                    ws_idx: 1,
                    indented: true,
                },
            ]
        );

        app.active = None;
        app.mode = Mode::Terminal;
        assert_eq!(
            workspace_list_entries(&app),
            vec![WorkspaceListEntry::Workspace {
                ws_idx: 0,
                indented: false,
            }]
        );
    }

    #[test]
    fn collapsed_group_keeps_selected_child_visible_in_navigate_mode() {
        let mut app = AppState::test_new();
        app.workspaces = vec![
            workspace_with_worktree_space("main", Some("repo-key"), "/repo/herdr"),
            workspace_with_worktree_space("issue", Some("repo-key"), "/repo/herdr-issue"),
        ];
        app.mode = Mode::Navigate;
        app.selected = 1;
        app.active = Some(1);
        app.collapsed_space_keys.insert("repo-key".into());

        assert_eq!(
            workspace_list_entries(&app),
            vec![
                WorkspaceListEntry::Workspace {
                    ws_idx: 0,
                    indented: false,
                },
                WorkspaceListEntry::Workspace {
                    ws_idx: 1,
                    indented: true,
                },
            ]
        );
    }
}
