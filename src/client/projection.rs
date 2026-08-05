//! Projects one server's API session model into renderable application state.

use std::collections::HashMap;
use std::path::PathBuf;

use crate::api::schema::{AgentStatus, PaneInfo, PaneLayoutRect};
use crate::app::AppState;
use crate::client::federation::qualify;
#[cfg(test)]
use crate::client::federation::split;
use crate::client::session_model::SessionModel;
use crate::detect::AgentState;
use crate::layout::{Node, PaneId};
use crate::terminal::{TerminalId, TerminalState};
use crate::workspace::{Tab, Workspace, WorktreeSpaceMembership};
use ratatui::layout::Direction;

/// Collision-safe translation between public per-server pane ids and the
/// process-local numeric ids consumed by `AppState` and `TileLayout`.
#[derive(Default)]
pub struct ProjectionIds {
    panes: HashMap<String, PaneId>,
    public_panes: HashMap<PaneId, String>,
}

impl ProjectionIds {
    fn pane(&mut self, handle: &str, public_id: &str) -> PaneId {
        let qualified = qualify(handle, public_id);
        if let Some(id) = self.panes.get(&qualified) {
            return *id;
        }
        let id = PaneId::alloc();
        self.panes.insert(qualified.clone(), id);
        self.public_panes.insert(id, qualified);
        id
    }

    #[cfg(test)]
    pub fn public_pane(&self, pane_id: PaneId) -> Option<(&str, &str)> {
        self.public_panes
            .get(&pane_id)
            .and_then(|qualified| split(qualified))
    }
}

/// The state contributed by one server before federation merges all servers.
pub struct ProjectedSession {
    pub workspaces: Vec<Workspace>,
    pub terminals: HashMap<TerminalId, TerminalState>,
    pub facts: PerServerFacts,
    pub public_panes: HashMap<PaneId, String>,
}

/// Stable qualified workspace identity used by federation facts.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct WorkspaceId(String);

impl WorkspaceId {
    #[cfg(test)]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Per-server scalar facts that must survive merged-list reordering.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PerServerFacts {
    /// Never an index: merged workspace positions can change independently of
    /// the server that reported focus.
    pub active: Option<WorkspaceId>,
}

/// Renderable federation state plus the stable facts used to resolve indices.
pub struct FederatedProjection {
    pub merged: AppState,
    pub facts: HashMap<String, PerServerFacts>,
    pub focused: String,
}

impl FederatedProjection {
    pub fn resolve_active(&self) -> Option<usize> {
        let active = self.facts.get(&self.focused)?.active.as_ref()?;
        self.merged
            .workspaces
            .iter()
            .position(|workspace| workspace.id == active.0)
    }

    pub fn sync_active(&mut self) {
        self.merged.active = self.resolve_active();
        self.merged.selected = self.merged.active.unwrap_or(0);
    }
}

/// Project every structurally valid workspace in one server model.
pub fn project_session(
    handle: &str,
    model: &SessionModel,
    ids: &mut ProjectionIds,
) -> ProjectedSession {
    let mut terminals = HashMap::new();
    let mut public_panes = HashMap::new();
    let mut workspaces = Vec::new();

    for workspace_info in model.workspaces() {
        let mut tabs = Vec::new();
        for tab_info in model.tabs_of(&workspace_info.workspace_id) {
            let pane_infos = model.panes_of(&tab_info.tab_id).collect::<Vec<_>>();
            let Some(first_pane) = pane_infos.first() else {
                continue;
            };
            let focused = pane_infos
                .iter()
                .find(|pane| pane.focused)
                .copied()
                .unwrap_or(first_pane);
            let focused_id = ids.pane(handle, &focused.pane_id);
            let mut panes_and_terminals = Vec::with_capacity(pane_infos.len());
            for pane_info in pane_infos {
                let pane_id = ids.pane(handle, &pane_info.pane_id);
                public_panes.insert(pane_id, qualify(handle, &pane_info.pane_id));
                let terminal_id = TerminalId::projected(qualify(handle, &pane_info.terminal_id));
                let terminal = projected_terminal(terminal_id.clone(), pane_info);
                terminals.insert(terminal_id.clone(), terminal);
                panes_and_terminals.push((
                    pane_id,
                    terminal_id,
                    pane_info.agent_status != AgentStatus::Done,
                ));
            }
            let Some((first_pane, other_panes)) = panes_and_terminals.split_first() else {
                continue;
            };
            // The server's own geometry, rebuilt into the tree the rest of the
            // code expects. Falling back to the invented chain only when it
            // reported none.
            let mut server_layout = None;
            let mut zoomed = false;
            if let Some(snapshot) = model.layout_of(&tab_info.tab_id) {
                zoomed = snapshot.zoomed;
                let area = snapshot.area;
                let placed: Vec<(PaneId, PaneLayoutRect)> = snapshot
                    .panes
                    .iter()
                    .map(|pane| (ids.pane(handle, &pane.pane_id), pane.rect))
                    .collect();
                server_layout = layout_tree(&placed, area);
            }
            let mut tab = Tab::projected_with_layout(
                tab_info.number,
                tab_info.custom_name.clone(),
                first_pane.clone(),
                other_panes.to_vec(),
                focused_id,
                zoomed,
                server_layout,
            );
            tab.color = tab_info
                .color
                .as_deref()
                .and_then(crate::app::state::AccentColor::parse);
            tabs.push(tab);
        }

        let active_tab = tabs
            .iter()
            .position(|tab| {
                model
                    .tabs()
                    .iter()
                    .find(|candidate| {
                        candidate.workspace_id == workspace_info.workspace_id
                            && candidate.number == tab.number
                    })
                    .is_some_and(|candidate| candidate.tab_id == workspace_info.active_tab_id)
            })
            .unwrap_or(0);
        let identity_cwd = workspace_info
            .cwd
            .as_deref()
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("/"));
        let Some(mut workspace) = Workspace::projected(
            qualify(handle, &workspace_info.workspace_id),
            workspace_info.custom_name.clone(),
            identity_cwd,
            tabs,
            active_tab,
        ) else {
            continue;
        };
        let branch = workspace_info
            .git
            .as_ref()
            .and_then(|git| git.branch.clone());
        let ahead_behind = workspace_info
            .git
            .as_ref()
            .and_then(|git| Some((git.ahead?, git.behind?)));
        let worktree = workspace_info
            .worktree
            .as_ref()
            .map(|worktree| WorktreeSpaceMembership {
                // Qualified by handle: two servers checking out the same repo
                // report the same key, and an unqualified one would fold their
                // spaces into a single worktree group spanning both machines.
                key: qualify(handle, &worktree.repo_key),
                label: worktree.repo_name.clone(),
                repo_root: PathBuf::from(&worktree.repo_root),
                checkout_path: PathBuf::from(&worktree.checkout_path),
                is_linked_worktree: worktree.is_linked_worktree,
            });
        workspace.apply_projected_chrome(
            workspace_info.label.clone(),
            branch,
            ahead_behind,
            worktree,
            workspace_info.tokens.clone(),
        );
        // Colour is server-owned: one user across several servers is the common
        // case, so every client should agree and a restart should not lose it.
        workspace.color = workspace_info
            .color
            .as_deref()
            .and_then(crate::app::state::AccentColor::parse);
        // Which machine this space came from. The sidebar only turns it into a
        // header once a second handle shows up, so a lone server looks the same
        // as it did before federation existed.
        workspace.group_key = Some(handle.to_string());
        workspaces.push(workspace);
    }

    let active = model.focused_workspace().and_then(|focused| {
        let id = qualify(handle, &focused.workspace_id);
        workspaces
            .iter()
            .any(|workspace| workspace.id == id)
            .then_some(WorkspaceId(id))
    });
    ProjectedSession {
        workspaces,
        terminals,
        facts: PerServerFacts { active },
        public_panes,
    }
}

/// Merge per-server projections and resolve focus by stable id.
#[cfg(test)]
pub fn merge_sessions(
    sessions: Vec<(String, ProjectedSession)>,
    focused: impl Into<String>,
) -> FederatedProjection {
    merge_sessions_with_state(AppState::projected(), sessions, focused)
}

/// Merge into an existing client-owned state so config and interaction state
/// survive model refreshes.
pub fn merge_sessions_with_state(
    mut merged: AppState,
    sessions: Vec<(String, ProjectedSession)>,
    focused: impl Into<String>,
) -> FederatedProjection {
    // Colour used to be carried across resnapshots here, because it was
    // client presentation with no server field to read. It is server-owned
    // now, so re-applying the previous values would overwrite the authoritative
    // ones with whatever this client happened to be showing.
    merged.terminals.clear();
    merged.workspaces.clear();
    merged.public_pane_id_aliases.clear();
    merged.projected_public_pane_ids.clear();
    let mut facts = HashMap::new();
    for (handle, session) in sessions {
        merged.terminals.extend(session.terminals);
        merged.workspaces.extend(session.workspaces);
        for (pane_id, public_id) in session.public_panes {
            merged
                .public_pane_id_aliases
                .insert(public_id.clone(), pane_id);
            merged.projected_public_pane_ids.insert(pane_id, public_id);
        }
        facts.insert(handle, session.facts);
    }
    let mut projection = FederatedProjection {
        merged,
        facts,
        focused: focused.into(),
    };
    projection.sync_active();
    projection
}

/// Rebuilds a split tree from the flat rectangles a server reports.
///
/// The wire format lists panes and splits as rectangles, not as a tree, but
/// everything downstream — resizing, directional focus, border drawing —
/// expects a tree. Inferring it back is what lets a projected tab behave like
/// any other instead of being a special case in the renderer.
///
/// Without this the client invented a layout: the panes sorted by id and folded
/// into a chain of half-and-half horizontal splits. That drew splits that did
/// not exist, gave every pane a viewport the server disagreed with, and sent
/// input to whichever pane happened to occupy the guessed rectangle.
///
/// Returns `None` when the rectangles do not tile their area, rather than
/// guessing: a wrong tree is worse than the caller knowing it has none.
fn layout_tree(panes: &[(PaneId, PaneLayoutRect)], area: PaneLayoutRect) -> Option<Node> {
    if panes.is_empty() {
        return None;
    }
    if panes.len() == 1 {
        return Some(Node::Pane(panes[0].0));
    }

    // A cut is a coordinate where every rectangle lies wholly on one side.
    let vertical = panes
        .iter()
        .map(|(_, rect)| rect.x)
        .filter(|x| *x > area.x)
        .find(|cut| {
            panes
                .iter()
                .all(|(_, rect)| rect.x >= *cut || rect.x.saturating_add(rect.width) <= *cut)
        });
    if let Some(cut) = vertical {
        let (left, right): (Vec<_>, Vec<_>) =
            panes.iter().copied().partition(|(_, rect)| rect.x < cut);
        if !left.is_empty() && !right.is_empty() {
            let first_area = PaneLayoutRect {
                width: cut - area.x,
                ..area
            };
            let second_area = PaneLayoutRect {
                x: cut,
                width: area.width.saturating_sub(cut - area.x),
                ..area
            };
            return Some(Node::Split {
                direction: Direction::Horizontal,
                ratio: f32::from(cut - area.x) / f32::from(area.width.max(1)),
                first: Box::new(layout_tree(&left, first_area)?),
                second: Box::new(layout_tree(&right, second_area)?),
            });
        }
    }

    let horizontal = panes
        .iter()
        .map(|(_, rect)| rect.y)
        .filter(|y| *y > area.y)
        .find(|cut| {
            panes
                .iter()
                .all(|(_, rect)| rect.y >= *cut || rect.y.saturating_add(rect.height) <= *cut)
        });
    let cut = horizontal?;
    let (top, bottom): (Vec<_>, Vec<_>) = panes.iter().copied().partition(|(_, rect)| rect.y < cut);
    if top.is_empty() || bottom.is_empty() {
        return None;
    }
    let first_area = PaneLayoutRect {
        height: cut - area.y,
        ..area
    };
    let second_area = PaneLayoutRect {
        y: cut,
        height: area.height.saturating_sub(cut - area.y),
        ..area
    };
    Some(Node::Split {
        direction: Direction::Vertical,
        ratio: f32::from(cut - area.y) / f32::from(area.height.max(1)),
        first: Box::new(layout_tree(&top, first_area)?),
        second: Box::new(layout_tree(&bottom, second_area)?),
    })
}

fn projected_terminal(id: TerminalId, pane: &PaneInfo) -> TerminalState {
    let cwd = pane
        .foreground_cwd
        .as_deref()
        .or(pane.cwd.as_deref())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/"));
    let mut terminal = TerminalState::new(id, cwd);
    terminal.manual_label = pane.label.clone();
    terminal.agent_name = pane.agent.clone();
    terminal.detected_agent = pane
        .agent
        .as_deref()
        .and_then(crate::detect::parse_agent_label);
    terminal.state = match pane.agent_status {
        AgentStatus::Idle | AgentStatus::Done => AgentState::Idle,
        AgentStatus::Working => AgentState::Working,
        AgentStatus::Blocked => AgentState::Blocked,
        AgentStatus::Unknown => AgentState::Unknown,
    };
    terminal.terminal_title = pane.terminal_title.clone();
    terminal.last_agent_state_change_seq = pane.state_change_seq;
    terminal.revision = pane.revision;
    terminal.metadata_tokens.patch(
        pane.tokens
            .iter()
            .map(|(key, value)| (key.clone(), Some(value.clone())))
            .collect(),
        None,
        std::time::Instant::now(),
    );
    if pane.title.is_some() || pane.display_agent.is_some() || !pane.state_labels.is_empty() {
        let _ = terminal.set_agent_metadata(crate::terminal::AgentMetadataReport {
            source: "client-projection".into(),
            agent_label: pane.agent.clone(),
            applies_to_source: None,
            title: pane.title.clone(),
            display_agent: pane.display_agent.clone(),
            state_labels: pane.state_labels.clone(),
            clear_title: false,
            clear_display_agent: false,
            clear_state_labels: false,
            ttl: None,
            seq: None,
        });
    }
    terminal
}

#[cfg(test)]
mod tests {

    /// The server's split geometry must be rebuilt, not guessed.
    ///
    /// The wire format lists rectangles rather than a tree, and the client used
    /// to invent one: panes sorted by id, folded into half-and-half horizontal
    /// splits. That drew splits that did not exist and gave every pane a
    /// viewport the server disagreed with, so input landed in the wrong place.
    #[test]
    fn a_reported_layout_is_rebuilt_rather_than_invented() {
        use crate::api::schema::PaneLayoutRect;
        use crate::layout::{Node, PaneId};

        let rect = |x, y, width, height| PaneLayoutRect {
            x,
            y,
            width,
            height,
        };
        let area = rect(0, 0, 100, 40);
        let (a, b, c) = (PaneId::alloc(), PaneId::alloc(), PaneId::alloc());

        // Left half is one pane; right half is split top/bottom. The invented
        // chain could never produce this shape.
        let tree = super::layout_tree(
            &[
                (a, rect(0, 0, 50, 40)),
                (b, rect(50, 0, 50, 20)),
                (c, rect(50, 20, 50, 20)),
            ],
            area,
        )
        .expect("a tiling layout is rebuildable");

        let Node::Split {
            direction,
            ratio,
            first,
            second,
        } = tree
        else {
            panic!("the top level is a split");
        };
        assert_eq!(direction, ratatui::layout::Direction::Horizontal);
        assert!((ratio - 0.5).abs() < f32::EPSILON, "ratio was {ratio}");
        assert!(
            matches!(*first, Node::Pane(id) if id == a),
            "the left half is one pane"
        );
        let Node::Split {
            direction,
            first: top,
            second: bottom,
            ..
        } = *second
        else {
            panic!("the right half is split again");
        };
        assert_eq!(direction, ratatui::layout::Direction::Vertical);
        assert!(matches!(*top, Node::Pane(id) if id == b));
        assert!(matches!(*bottom, Node::Pane(id) if id == c));
    }

    /// A single pane is a single pane, not a split.
    #[test]
    fn one_pane_is_not_drawn_as_a_split() {
        use crate::api::schema::PaneLayoutRect;
        use crate::layout::{Node, PaneId};
        let only = PaneId::alloc();
        let tree = super::layout_tree(
            &[(
                only,
                PaneLayoutRect {
                    x: 0,
                    y: 0,
                    width: 80,
                    height: 24,
                },
            )],
            PaneLayoutRect {
                x: 0,
                y: 0,
                width: 80,
                height: 24,
            },
        );
        assert!(
            matches!(tree, Some(Node::Pane(id)) if id == only),
            "no split where there is none"
        );
    }
    use super::*;
    use crate::client::session_model::SessionModel;
    use serde_json::json;

    fn model(workspace_id: &str, pane_id: &str, label: &str) -> SessionModel {
        let workspace = serde_json::from_value(json!({
            "workspace_id": workspace_id,
            "number": 1,
            "label": label,
            "custom_name": label,
            "focused": true,
            "pane_count": 1,
            "tab_count": 1,
            "active_tab_id": format!("{workspace_id}:tab"),
            "agent_status": "working",
            "tokens": {"ticket": "HERDR-42"},
            "git": {"branch": "projection", "ahead": 2, "behind": 1},
            "cwd": format!("/repo/{label}")
        }))
        .expect("workspace fixture");
        let tab = serde_json::from_value(json!({
            "tab_id": format!("{workspace_id}:tab"),
            "workspace_id": workspace_id,
            "number": 1,
            "label": "build",
            "custom_name": "build",
            "focused": true,
            "pane_count": 1,
            "agent_status": "working"
        }))
        .expect("tab fixture");
        let pane = serde_json::from_value(json!({
            "pane_id": pane_id,
            "terminal_id": "terminal-1",
            "workspace_id": workspace_id,
            "tab_id": format!("{workspace_id}:tab"),
            "focused": true,
            "cwd": format!("/repo/{label}"),
            "foreground_cwd": format!("/repo/{label}"),
            "label": "compiler",
            "agent": "codex",
            "title": "implementing projection",
            "terminal_title": "cargo test",
            "terminal_title_stripped": "cargo test",
            "display_agent": "Codex",
            "agent_status": "working",
            "state_change_seq": 17,
            "state_labels": {"working": "coding"},
            "tokens": {"model": "gpt"},
            "revision": 9
        }))
        .expect("pane fixture");
        let mut model = SessionModel::new();
        model.reset_to_snapshot(vec![workspace], vec![tab], vec![pane], Vec::new());
        model
    }

    /// The sidebar groups by this and nothing else, so it has to be the handle
    /// the rest of the client already qualifies ids with.
    #[test]
    fn a_projected_space_carries_the_handle_it_came_from() {
        let mut ids = ProjectionIds::default();
        let projection = project_session("hetzner", &model("ws", "1", "projected"), &mut ids);

        assert_eq!(
            projection.workspaces[0].group_key.as_deref(),
            Some("hetzner")
        );
    }

    /// Two servers checking out the same repo report the same worktree key. An
    /// unqualified key would fold their spaces into one worktree group spanning
    /// both machines, which no fold or header could then untangle.
    #[test]
    fn identical_repos_on_two_servers_stay_separate_worktree_groups() {
        let worktree = json!({
            "repo_key": "herdr",
            "repo_name": "herdr",
            "repo_root": "/repo/herdr",
            "checkout_path": "/repo/herdr",
            "is_linked_worktree": false
        });
        let with_worktree = |handle: &str| {
            let mut session_model = model("ws", "1", "projected");
            let mut workspaces = session_model.workspaces().to_vec();
            workspaces[0].worktree = Some(serde_json::from_value(worktree.clone()).unwrap());
            let tabs = session_model.tabs().to_vec();
            let panes = session_model.panes().to_vec();
            session_model.reset_to_snapshot(workspaces, tabs, panes, Vec::new());
            let mut ids = ProjectionIds::default();
            project_session(handle, &session_model, &mut ids)
        };

        let local = with_worktree("local");
        let remote = with_worktree("hetzner");

        let key_of = |projection: &ProjectedSession| {
            projection.workspaces[0]
                .worktree_space
                .as_ref()
                .map(|space| space.key.clone())
        };
        assert_ne!(key_of(&local), key_of(&remote));
    }

    /// Every server snapshot rebuilds the merged state, which happens
    /// constantly. A fold that did not survive that would reopen itself within
    /// a second of being closed.
    #[test]
    fn a_group_fold_survives_the_next_snapshot() {
        let mut state = AppState::projected();
        state.collapsed_group_keys.insert("hetzner".into());

        let mut ids = ProjectionIds::default();
        let session = project_session("hetzner", &model("ws", "1", "projected"), &mut ids);
        let projection =
            merge_sessions_with_state(state, vec![("hetzner".to_string(), session)], "hetzner");

        assert!(projection.merged.collapsed_group_keys.contains("hetzner"));
    }

    #[test]
    fn projects_model_fields_without_a_runtime() {
        let mut ids = ProjectionIds::default();
        let projection = project_session("alpha", &model("ws", "1", "projected"), &mut ids);

        assert_eq!(
            projection.facts.active.as_ref().map(WorkspaceId::as_str),
            Some("alpha/ws")
        );
        assert_eq!(projection.workspaces.len(), 1);
        assert_eq!(projection.workspaces[0].id, "alpha/ws");
        assert_eq!(
            projection.workspaces[0].custom_name.as_deref(),
            Some("projected")
        );
        assert_eq!(
            projection.workspaces[0].display_name_from_terminals(&projection.terminals),
            "projected"
        );
        assert_eq!(
            projection.workspaces[0].branch().as_deref(),
            Some("projection")
        );
        assert_eq!(projection.workspaces[0].git_ahead_behind(), Some((2, 1)));
        assert_eq!(
            projection.workspaces[0]
                .metadata_tokens
                .values()
                .get("ticket")
                .map(String::as_str),
            Some("HERDR-42")
        );
        let tab = &projection.workspaces[0].tabs[0];
        assert_eq!(tab.custom_name.as_deref(), Some("build"));
        assert_eq!(tab.panes.len(), 1);
        let terminal = projection
            .terminals
            .values()
            .next()
            .expect("projected terminal");
        assert_eq!(terminal.cwd, std::path::PathBuf::from("/repo/projected"));
        assert_eq!(terminal.manual_label.as_deref(), Some("compiler"));
        assert_eq!(terminal.terminal_title.as_deref(), Some("cargo test"));
        assert_eq!(terminal.last_agent_state_change_seq, Some(17));
        assert_eq!(terminal.revision, 9);
        assert_eq!(
            terminal.effective_presentation().title.as_deref(),
            Some("implementing projection")
        );
        assert_eq!(
            terminal.effective_presentation().display_agent.as_deref(),
            Some("Codex")
        );
        assert_eq!(
            terminal
                .effective_presentation()
                .state_labels
                .get("working")
                .map(String::as_str),
            Some("coding")
        );
    }

    #[test]
    fn projection_preserves_rename_provenance_including_numeric_tab_names() {
        let mut source = model("ws", "1", "automatic");
        let mut workspace = source.workspaces()[0].clone();
        workspace.label = "automatic".into();
        workspace.custom_name = None;
        let mut tab = source.tabs()[0].clone();
        tab.label = "1".into();
        tab.custom_name = Some("1".into());
        let pane = source.panes().first().expect("pane").clone();
        source.reset_to_snapshot(vec![workspace], vec![tab], vec![pane], Vec::new());

        let mut ids = ProjectionIds::default();
        let projection = project_session("alpha", &source, &mut ids);
        assert_eq!(projection.workspaces[0].custom_name, None);
        assert_eq!(
            projection.workspaces[0].tabs[0].custom_name.as_deref(),
            Some("1")
        );
    }

    /// Colour comes from the server and a resnapshot re-asserts it.
    ///
    /// It used to be client presentation, carried across resnapshots because
    /// there was no field to read. That left a client drawing its own chrome
    /// with no colour at all — the server had the user's accents persisted and
    /// no way to say so, so every band was lost. Now the server owns it, which
    /// also means a stale client value must not win.
    #[test]
    fn server_colour_is_projected_and_wins_over_a_stale_client_value() {
        let mut ids = ProjectionIds::default();
        let mut coloured = model("ws", "1", "alpha");
        let mut workspaces = coloured.workspaces().to_vec();
        workspaces[0].color = Some("teal".into());
        let mut tabs = coloured.tabs().to_vec();
        tabs[0].color = Some("peach".into());
        coloured.reset_to_snapshot(workspaces, tabs, coloured.panes().to_vec(), Vec::new());

        let mut first = merge_sessions(
            vec![(
                "alpha".into(),
                project_session("alpha", &coloured, &mut ids),
            )],
            "alpha",
        );
        assert_eq!(
            first.merged.workspaces[0].color,
            Some(crate::app::state::AccentColor::Teal),
            "the server's workspace colour must reach the client"
        );
        assert_eq!(
            first.merged.workspaces[0].tabs[0].color,
            Some(crate::app::state::AccentColor::Peach),
            "the server's tab colour must reach the client"
        );

        // A client showing something else must not overwrite the server on the
        // next authoritative snapshot.
        first.merged.workspaces[0].color = Some(crate::app::state::AccentColor::Red);
        let refreshed = merge_sessions_with_state(
            first.merged,
            vec![(
                "alpha".into(),
                project_session("alpha", &coloured, &mut ids),
            )],
            "alpha",
        );
        assert_eq!(
            refreshed.merged.workspaces[0].color,
            Some(crate::app::state::AccentColor::Teal),
            "the server is authoritative for colour"
        );
    }

    #[test]
    fn colliding_server_pane_ids_get_distinct_internal_ids() {
        let mut ids = ProjectionIds::default();
        let alpha = project_session("alpha", &model("ws", "1", "alpha"), &mut ids);
        let beta = project_session("beta", &model("ws", "1", "beta"), &mut ids);

        let alpha_id = alpha.workspaces[0].tabs[0].root_pane;
        let beta_id = beta.workspaces[0].tabs[0].root_pane;
        assert_ne!(alpha_id, beta_id);
        assert_eq!(ids.public_pane(alpha_id), Some(("alpha", "1")));
        assert_eq!(ids.public_pane(beta_id), Some(("beta", "1")));

        let runtimes = crate::terminal::TerminalRuntimeRegistry::new();
        assert_eq!(
            alpha.workspaces[0].resolved_identity_cwd_from(&alpha.terminals, &runtimes),
            Some(PathBuf::from("/repo/alpha")),
            "alpha's root pane must resolve through alpha's terminal"
        );
        assert_eq!(
            beta.workspaces[0].resolved_identity_cwd_from(&beta.terminals, &runtimes),
            Some(PathBuf::from("/repo/beta")),
            "beta's colliding root pane must resolve through beta's terminal"
        );

        let merged = merge_sessions(
            vec![("alpha".into(), alpha), ("beta".into(), beta)],
            "alpha",
        );
        let app =
            crate::app::App::projected_client(&crate::config::Config::default(), merged.merged);
        assert_eq!(app.public_pane_id(0, alpha_id).as_deref(), Some("alpha/1"));
        assert_eq!(app.public_pane_id(1, beta_id).as_deref(), Some("beta/1"));
    }

    #[test]
    fn malformed_tabless_workspaces_are_omitted_instead_of_panicking() {
        let mut broken = model("ws", "1", "broken");
        broken.reset_to_snapshot(
            broken.workspaces().to_vec(),
            Vec::new(),
            broken.panes().to_vec(),
            Vec::new(),
        );
        let projection = project_session("alpha", &broken, &mut ProjectionIds::default());
        assert!(projection.workspaces.is_empty());
        assert_eq!(projection.facts.active, None);
    }

    #[test]
    fn merged_focus_follows_stable_workspace_id_after_reorder() {
        let mut ids = ProjectionIds::default();
        let alpha = project_session("alpha", &model("ws", "1", "alpha"), &mut ids);
        let beta = project_session("beta", &model("ws", "1", "beta"), &mut ids);
        let mut projection =
            merge_sessions(vec![("alpha".into(), alpha), ("beta".into(), beta)], "beta");

        assert_eq!(projection.merged.active, Some(1));
        projection.merged.workspaces.swap(0, 1);
        projection.sync_active();

        assert_eq!(projection.merged.active, Some(0));
        assert_eq!(projection.merged.workspaces[0].id, "beta/ws");
        assert_eq!(
            projection
                .facts
                .get("beta")
                .and_then(|facts| facts.active.as_ref())
                .map(WorkspaceId::as_str),
            Some("beta/ws")
        );
    }

    /// The geometry a server reports has to survive the trip into this
    /// client's layout unchanged.
    ///
    /// The server sends pane rectangles; this client turns them back into a
    /// split tree and then lays that tree out again to decide where its own
    /// chrome goes. If the round trip is lossy the two disagree by a column
    /// or two — permanently, until the ratio next changes — and everything
    /// the client paints from its own layout sits slightly off the picture
    /// the server drew.
    #[test]
    fn a_reported_layout_lays_back_out_exactly_where_it_was_reported() {
        use ratatui::layout::Rect;

        // The real thing: the server's area is the client's pane area, and the
        // ratio is whatever a drag happened to leave behind.
        let area = crate::api::schema::PaneLayoutRect {
            x: 26,
            y: 1,
            width: 321,
            height: 84,
        };
        for first_width in [1u16, 32, 133, 160, 161, 207, 319] {
            let left = PaneId::alloc();
            let right = PaneId::alloc();
            let placed = vec![
                (
                    left,
                    crate::api::schema::PaneLayoutRect {
                        width: first_width,
                        ..area
                    },
                ),
                (
                    right,
                    crate::api::schema::PaneLayoutRect {
                        x: area.x + first_width,
                        width: area.width - first_width,
                        ..area
                    },
                ),
            ];

            let tree = layout_tree(&placed, area).expect("two panes make a split");
            let layout = crate::layout::TileLayout::from_saved(tree, left);
            let laid_out = layout.panes(Rect::new(area.x, area.y, area.width, area.height));

            let got = laid_out
                .iter()
                .find(|info| info.id == left)
                .map(|info| info.rect.width);
            assert_eq!(
                got,
                Some(first_width),
                "a split reported {first_width} wide came back {got:?} wide"
            );
        }
    }
}
