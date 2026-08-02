//! The sidebar as a foldable tree, grouped per remote.
//!
//! Federation is the reason this exists. A server knows its own workspaces and
//! nothing else, so *no server* can draw a list that spans several machines —
//! whatever renders "work, box3 and this laptop, together" has to be the client.
//! This module is that list.
//!
//! Two levels of nesting, both foldable:
//!
//! ```text
//! ▾ work                          a server
//!   ▾ herdr           ↑41 ↓19     a repository with worktrees
//!       issue-137                 one of its worktrees
//!       issue-142
//!     scratch                     a workspace on its own
//! ▸ box3 · 3 spaces        ●      folded — one of them wants attention
//! ```
//!
//! Repository grouping is not reinvented here: [`crate::ui::sidebar::grouping`]
//! decides it, so a repository nests the same way whether the server drew it or
//! the client did.
//!
//! # What the client owns
//!
//! Fold state, selection and scroll never reach a server. They are how a user
//! moves around, and under `--remote` each such move currently costs a round
//! trip. Nothing in this module can reach a transport, so no navigation *can*
//! issue one.
//!
//! Fold state is keyed by identity — a server handle, or a handle and repository
//! — rather than by row index. Rows move constantly as workspaces open, close
//! and change status, and a fold that was stored positionally would attach
//! itself to whatever slid into the slot.

use std::collections::BTreeSet;

use super::federation::{FederatedModel, ServerHealth, ServerOrigin};
use crate::api::schema::AgentStatus;
use crate::ui::sidebar::grouping::{group_entries, GroupMember, GroupedEntry};

/// What a fold is attached to.
///
/// Identity rather than position: see the module note on why an index would not
/// survive the list changing underneath it.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum FoldKey {
    /// A whole server's section.
    Server(String),
    /// One repository's worktrees, within one server.
    Repo { handle: String, repo_key: String },
}

impl FoldKey {
    pub fn server(handle: impl Into<String>) -> Self {
        FoldKey::Server(handle.into())
    }

    pub fn repo(handle: impl Into<String>, repo_key: impl Into<String>) -> Self {
        FoldKey::Repo {
            handle: handle.into(),
            repo_key: repo_key.into(),
        }
    }
}

/// What a row points at, for selection that survives the list changing.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum RowKey {
    Server(String),
    Workspace {
        handle: String,
        workspace_id: String,
    },
}

/// A workspace row that heads a repository group.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepoHead {
    pub repo_key: String,
    pub folded: bool,
    /// Worktrees nested under it, whether or not they are currently shown.
    pub child_count: usize,
    /// The most demanding status among the workspaces it hides while folded.
    pub folded_attention: Option<AgentStatus>,
}

/// One drawable row of the tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TreeRow {
    /// A server's section header.
    ///
    /// Only emitted when more than one server is federated: a single server
    /// needs no header, because there is nothing to tell it apart from. That
    /// makes today's flat sidebar exactly this tree with one server, rather
    /// than a different thing that has to be kept in step.
    Server {
        handle: String,
        health: ServerHealth,
        /// Where this server is, so the section can say so.
        origin: ServerOrigin,
        workspace_count: usize,
        folded: bool,
        /// A background server has a modal available to open on demand.
        modal_attention: bool,
        /// The most demanding status in the section while it is folded.
        folded_attention: Option<AgentStatus>,
    },
    Workspace {
        handle: String,
        workspace_id: String,
        /// 0 at the left margin, +1 per enclosing fold.
        depth: u8,
        /// Set when this workspace heads a repository group.
        repo: Option<RepoHead>,
        /// This row is a worktree sitting under its main checkout.
        ///
        /// Distinct from `depth > 0`, which is also true of every ordinary
        /// workspace once a server header exists above it. Only a worktree
        /// repeats its parent's repository details, so only a worktree should
        /// have them suppressed.
        worktree_child: bool,
    },
}

impl TreeRow {
    pub fn key(&self) -> RowKey {
        match self {
            TreeRow::Server { handle, .. } => RowKey::Server(handle.clone()),
            TreeRow::Workspace {
                handle,
                workspace_id,
                ..
            } => RowKey::Workspace {
                handle: handle.clone(),
                workspace_id: workspace_id.clone(),
            },
        }
    }

    #[cfg(test)]
    pub fn depth(&self) -> u8 {
        match self {
            TreeRow::Server { .. } => 0,
            TreeRow::Workspace { depth, .. } => *depth,
        }
    }

    /// The fold this row toggles, or `None` when it is a leaf.
    #[cfg(test)]
    pub fn fold_key(&self) -> Option<FoldKey> {
        match self {
            TreeRow::Server { handle, .. } => Some(FoldKey::server(handle)),
            TreeRow::Workspace { handle, repo, .. } => repo
                .as_ref()
                .map(|repo| FoldKey::repo(handle, &repo.repo_key)),
        }
    }
}

/// Fold, selection and scroll — everything about the tree the client owns.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TreeState {
    folded: BTreeSet<FoldKey>,
    selected: Option<RowKey>,
    scroll_offset: usize,
}

impl TreeState {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_folded(&self, key: &FoldKey) -> bool {
        self.folded.contains(key)
    }

    /// Folds or unfolds, returning the new state.
    pub fn toggle_fold(&mut self, key: FoldKey) -> bool {
        if self.folded.remove(&key) {
            false
        } else {
            self.folded.insert(key);
            true
        }
    }

    #[cfg(test)]
    pub fn fold(&mut self, key: FoldKey) {
        self.folded.insert(key);
    }

    pub fn selected(&self) -> Option<&RowKey> {
        self.selected.as_ref()
    }

    pub fn select_key(&mut self, key: RowKey) {
        self.selected = Some(key);
    }

    /// Scrolls the tree. Counts rows, not workspaces: a section header is a
    /// row too, and a wrapped workspace is still one.
    pub fn set_scroll_offset(&mut self, offset: usize) {
        self.scroll_offset = offset;
    }

    pub fn scroll_offset(&self) -> usize {
        self.scroll_offset
    }

    /// Where the selection currently sits among `rows`, if it is still there.
    pub fn selected_index(&self, rows: &[TreeRow]) -> Option<usize> {
        let selected = self.selected.as_ref()?;
        rows.iter().position(|row| &row.key() == selected)
    }

    /// Moves the selection down one *visible* row.
    ///
    /// Folded-away rows are not skipped over so much as absent: they are not in
    /// `rows` at all, so a fold makes navigation shorter rather than making it
    /// pass through things the user cannot see.
    #[cfg(test)]
    pub fn select_next(&mut self, rows: &[TreeRow]) -> bool {
        self.step(rows, 1)
    }

    #[cfg(test)]
    pub fn select_previous(&mut self, rows: &[TreeRow]) -> bool {
        self.step(rows, -1)
    }

    #[cfg(test)]
    fn step(&mut self, rows: &[TreeRow], delta: isize) -> bool {
        if rows.is_empty() {
            return false;
        }
        let next = match self.selected_index(rows) {
            Some(current) => {
                let candidate = current as isize + delta;
                if candidate < 0 || candidate as usize >= rows.len() {
                    return false;
                }
                candidate as usize
            }
            // Selection that has fallen off the list restarts at an end rather
            // than refusing to move: a keypress that does nothing reads as a
            // broken terminal.
            None if delta > 0 => 0,
            None => rows.len() - 1,
        };
        self.selected = Some(rows[next].key());
        true
    }

    /// Re-anchors a selection whose row has gone — a workspace closed on another
    /// client, or a server that dropped out.
    ///
    /// Falls back to the nearest row at or before where it was, so the selection
    /// lands near what the user was looking at rather than jumping to the top.
    pub fn reanchor(&mut self, rows: &[TreeRow], previous_index: usize) {
        if self.selected_index(rows).is_some() {
            return;
        }
        self.selected = rows
            .get(previous_index.min(rows.len().saturating_sub(1)))
            .map(TreeRow::key);
    }

    /// Keeps the selection inside a viewport of `viewport_rows`.
    #[cfg(test)]
    pub fn ensure_visible(&mut self, rows: &[TreeRow], viewport_rows: usize) {
        let (Some(selected), true) = (self.selected_index(rows), viewport_rows > 0) else {
            self.scroll_offset = 0;
            return;
        };
        if selected < self.scroll_offset {
            self.scroll_offset = selected;
        } else if selected >= self.scroll_offset + viewport_rows {
            self.scroll_offset = selected + 1 - viewport_rows;
        }
        self.scroll_offset = self
            .scroll_offset
            .min(rows.len().saturating_sub(viewport_rows));
    }
}

/// How loudly a status asks to be looked at.
///
/// Pinned against the server's own ordering by
/// [`tests::attention_matches_the_servers_ordering`]; the two types differ (wire
/// status here, internal state there) so they cannot be one function, but they
/// can be held equal.
fn attention(status: AgentStatus) -> u8 {
    match status {
        AgentStatus::Blocked => 4,
        AgentStatus::Done => 3,
        AgentStatus::Working => 2,
        AgentStatus::Idle => 1,
        AgentStatus::Unknown => 0,
    }
}

/// The most demanding status among some workspaces, or `None` if there are none.
///
/// This is what a folded row reports. A fold that hid a blocked agent while
/// showing a calm summary would be a fold that loses work, so the summary
/// carries the loudest thing underneath it.
fn worst(statuses: impl IntoIterator<Item = AgentStatus>) -> Option<AgentStatus> {
    statuses.into_iter().max_by_key(|status| attention(*status))
}

/// Builds the visible rows of the tree.
pub fn tree_rows(model: &FederatedModel, state: &TreeState) -> Vec<TreeRow> {
    let servers = model.servers();
    // One server needs no header — there is nothing to distinguish it from.
    let headers = servers.len() > 1;
    let mut rows = Vec::new();

    for server in servers {
        let handle = server.handle.as_str();
        let workspaces = server.model.workspaces();
        let server_fold = FoldKey::server(handle);
        let server_folded = headers && state.is_folded(&server_fold);

        if headers {
            rows.push(TreeRow::Server {
                handle: handle.to_string(),
                health: server.health.clone(),
                origin: server.origin.clone(),
                workspace_count: workspaces.len(),
                folded: server_folded,
                modal_attention: server.modal_attention,
                folded_attention: server_folded
                    .then(|| worst(workspaces.iter().map(|ws| ws.agent_status)))
                    .flatten(),
            });
        }

        let base_depth = u8::from(headers);
        let members: Vec<GroupMember<'_>> = workspaces
            .iter()
            .map(|ws| GroupMember {
                repo_key: ws.worktree.as_ref().map(|wt| wt.repo_key.as_str()),
                is_linked_worktree: ws.worktree.as_ref().is_some_and(|wt| wt.is_linked_worktree),
            })
            .collect();

        // A folded server still shows the row the user is standing on. Hiding it
        // would make the selection invisible rather than merely nested, which is
        // the same choice the server's own sidebar makes for repository folds.
        let selected_here = |workspace_id: &str| {
            state.selected()
                == Some(&RowKey::Workspace {
                    handle: handle.to_string(),
                    workspace_id: workspace_id.to_string(),
                })
        };

        for entry in group_entries(&members) {
            match entry {
                GroupedEntry::Flat(index) => {
                    let Some(workspace) = workspaces.get(index) else {
                        continue;
                    };
                    if server_folded && !selected_here(&workspace.workspace_id) {
                        continue;
                    }
                    rows.push(TreeRow::Workspace {
                        handle: handle.to_string(),
                        workspace_id: workspace.workspace_id.clone(),
                        depth: base_depth,
                        repo: None,
                        worktree_child: false,
                    });
                }
                GroupedEntry::Group { parent, children } => {
                    let Some(head) = workspaces.get(parent) else {
                        continue;
                    };
                    let Some(repo_key) = members.get(parent).and_then(|m| m.repo_key) else {
                        continue;
                    };
                    let repo_folded = state.is_folded(&FoldKey::repo(handle, repo_key));
                    let hidden = repo_folded || server_folded;
                    let hidden_statuses: Vec<AgentStatus> = if hidden {
                        children
                            .iter()
                            .filter_map(|index| workspaces.get(*index))
                            .map(|ws| ws.agent_status)
                            .collect()
                    } else {
                        Vec::new()
                    };

                    let head_row = TreeRow::Workspace {
                        handle: handle.to_string(),
                        workspace_id: head.workspace_id.clone(),
                        depth: base_depth,
                        repo: Some(RepoHead {
                            repo_key: repo_key.to_string(),
                            folded: repo_folded,
                            child_count: children.len(),
                            folded_attention: worst(hidden_statuses),
                        }),
                        worktree_child: false,
                    };

                    let shown_children: Vec<&crate::api::schema::WorkspaceInfo> = children
                        .iter()
                        .filter_map(|index| workspaces.get(*index))
                        .filter(|ws| !hidden || selected_here(&ws.workspace_id))
                        .collect();

                    // A folded server drops the whole group unless something
                    // inside it is selected — and if a child is, its head comes
                    // with it, or the child would float unattached.
                    if server_folded
                        && !selected_here(&head.workspace_id)
                        && shown_children.is_empty()
                    {
                        continue;
                    }
                    rows.push(head_row);
                    for child in shown_children {
                        rows.push(TreeRow::Workspace {
                            handle: handle.to_string(),
                            workspace_id: child.workspace_id.clone(),
                            depth: base_depth + 1,
                            repo: None,
                            worktree_child: true,
                        });
                    }
                }
            }
        }
    }
    rows
}

/// Maps a click at `y_offset` lines below the top of the list to a row.
///
/// `heights` is how many lines each row occupies, in row order — a workspace
/// renders one line per configured token row, so rows are not uniformly tall.
/// A click past the last row selects nothing: empty space is not a row.
#[cfg(test)]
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
mod tests {
    use super::*;
    use serde_json::json;

    fn workspace(id: &str, label: &str, status: &str) -> crate::api::schema::WorkspaceInfo {
        serde_json::from_value(json!({
            "workspace_id": id,
            "number": 1,
            "label": label,
            "focused": false,
            "pane_count": 1,
            "tab_count": 1,
            "active_tab_id": format!("{id}:t1"),
            "agent_status": status,
        }))
        .expect("workspace fixture")
    }

    fn worktree_workspace(
        id: &str,
        label: &str,
        status: &str,
        repo_key: &str,
        linked: bool,
    ) -> crate::api::schema::WorkspaceInfo {
        let mut ws = workspace(id, label, status);
        ws.worktree = Some(
            serde_json::from_value(json!({
                "repo_key": repo_key,
                "repo_name": repo_key,
                "repo_root": format!("/repos/{repo_key}"),
                "checkout_path": format!("/repos/{repo_key}/{label}"),
                "is_linked_worktree": linked,
            }))
            .expect("worktree fixture"),
        );
        ws
    }

    fn federation(servers: &[(&str, Vec<crate::api::schema::WorkspaceInfo>)]) -> FederatedModel {
        let mut model = FederatedModel::new();
        for (handle, workspaces) in servers {
            model.add_server(*handle).expect("handle is valid");
            model
                .server_mut(handle)
                .expect("just added")
                .model
                .reset_to_snapshot(workspaces.clone(), Vec::new(), Vec::new(), Vec::new());
        }
        model
    }

    fn labels(rows: &[TreeRow]) -> Vec<String> {
        rows.iter()
            .map(|row| match row {
                TreeRow::Server { handle, .. } => format!("[{handle}]"),
                TreeRow::Workspace {
                    workspace_id,
                    depth,
                    ..
                } => format!("{}{workspace_id}", "  ".repeat(usize::from(*depth))),
            })
            .collect()
    }

    /// A single server is today's flat sidebar. The tree must generalise it
    /// rather than replace it, or every existing session gains a header row it
    /// never asked for.
    #[test]
    fn one_server_draws_no_header() {
        let model = federation(&[(
            "local",
            vec![
                workspace("w1", "alpha", "working"),
                workspace("w2", "beta", "idle"),
            ],
        )]);
        let rows = tree_rows(&model, &TreeState::new());
        assert_eq!(labels(&rows), vec!["w1", "w2"]);
        assert!(
            rows.iter().all(|row| row.depth() == 0),
            "nothing to indent under"
        );
    }

    #[test]
    fn several_servers_each_get_a_header_and_indent_their_workspaces() {
        let model = federation(&[
            ("work", vec![workspace("w1", "api", "working")]),
            ("box3", vec![workspace("w1", "infra", "idle")]),
        ]);
        let rows = tree_rows(&model, &TreeState::new());
        assert_eq!(labels(&rows), vec!["[work]", "  w1", "[box3]", "  w1"]);
    }

    #[test]
    fn folding_a_server_hides_its_workspaces_and_reports_the_count() {
        let model = federation(&[
            (
                "work",
                vec![
                    workspace("w1", "api", "idle"),
                    workspace("w2", "web", "idle"),
                ],
            ),
            ("box3", vec![workspace("w1", "infra", "idle")]),
        ]);
        let mut state = TreeState::new();
        state.fold(FoldKey::server("work"));
        let rows = tree_rows(&model, &state);
        assert_eq!(labels(&rows), vec!["[work]", "[box3]", "  w1"]);
        let TreeRow::Server {
            workspace_count,
            folded,
            ..
        } = &rows[0]
        else {
            panic!("expected a server header");
        };
        assert!(folded);
        assert_eq!(
            *workspace_count, 2,
            "a folded section still says how much it is hiding"
        );
    }

    /// A fold that hid a blocked agent behind a calm summary would be a fold
    /// that loses work.
    #[test]
    fn a_folded_server_reports_the_loudest_status_underneath_it() {
        let model = federation(&[
            (
                "work",
                vec![
                    workspace("w1", "api", "idle"),
                    workspace("w2", "web", "blocked"),
                    workspace("w3", "db", "working"),
                ],
            ),
            ("box3", vec![workspace("w1", "infra", "idle")]),
        ]);
        let mut state = TreeState::new();
        state.fold(FoldKey::server("work"));
        let rows = tree_rows(&model, &state);
        let TreeRow::Server {
            folded_attention, ..
        } = &rows[0]
        else {
            panic!("expected a server header");
        };
        assert_eq!(*folded_attention, Some(AgentStatus::Blocked));
    }

    /// An unfolded section has nothing hidden, so it summarises nothing — the
    /// rows speak for themselves.
    #[test]
    fn an_unfolded_server_summarises_nothing() {
        let model = federation(&[
            ("work", vec![workspace("w1", "api", "blocked")]),
            ("box3", vec![workspace("w1", "infra", "idle")]),
        ]);
        let rows = tree_rows(&model, &TreeState::new());
        let TreeRow::Server {
            folded_attention, ..
        } = &rows[0]
        else {
            panic!("expected a server header");
        };
        assert_eq!(*folded_attention, None);
    }

    /// Hiding the row the user is standing on would make the selection
    /// invisible rather than merely nested. This is the server sidebar's own
    /// choice for repository folds, kept here for server folds too.
    #[test]
    fn a_folded_server_still_shows_the_selected_workspace() {
        let model = federation(&[
            (
                "work",
                vec![
                    workspace("w1", "api", "idle"),
                    workspace("w2", "web", "idle"),
                ],
            ),
            ("box3", vec![workspace("w1", "infra", "idle")]),
        ]);
        let mut state = TreeState::new();
        state.select_key(RowKey::Workspace {
            handle: "work".into(),
            workspace_id: "w2".into(),
        });
        state.fold(FoldKey::server("work"));
        assert_eq!(
            labels(&tree_rows(&model, &state)),
            vec!["[work]", "  w2", "[box3]", "  w1"],
            "the selected workspace stays visible inside a folded section"
        );
    }

    #[test]
    fn worktrees_nest_under_their_main_checkout() {
        let model = federation(&[(
            "local",
            vec![
                worktree_workspace("w1", "herdr", "working", "herdr", false),
                worktree_workspace("w2", "issue-137", "idle", "herdr", true),
                worktree_workspace("w3", "issue-142", "blocked", "herdr", true),
                workspace("w4", "scratch", "idle"),
            ],
        )]);
        let rows = tree_rows(&model, &TreeState::new());
        assert_eq!(labels(&rows), vec!["w1", "  w2", "  w3", "w4"]);
    }

    /// Both levels fold, and they compose: a repository inside a server sits two
    /// levels deep.
    #[test]
    fn repositories_nest_one_level_deeper_under_a_server_header() {
        let model = federation(&[
            (
                "work",
                vec![
                    worktree_workspace("w1", "herdr", "working", "herdr", false),
                    worktree_workspace("w2", "issue-137", "idle", "herdr", true),
                ],
            ),
            ("box3", vec![workspace("w1", "infra", "idle")]),
        ]);
        let rows = tree_rows(&model, &TreeState::new());
        assert_eq!(
            labels(&rows),
            vec!["[work]", "  w1", "    w2", "[box3]", "  w1"]
        );
    }

    #[test]
    fn folding_a_repository_hides_its_worktrees_and_summarises_them() {
        let model = federation(&[(
            "local",
            vec![
                worktree_workspace("w1", "herdr", "idle", "herdr", false),
                worktree_workspace("w2", "issue-137", "blocked", "herdr", true),
                worktree_workspace("w3", "issue-142", "idle", "herdr", true),
            ],
        )]);
        let mut state = TreeState::new();
        state.fold(FoldKey::repo("local", "herdr"));
        let rows = tree_rows(&model, &state);
        assert_eq!(labels(&rows), vec!["w1"]);
        let TreeRow::Workspace { repo, .. } = &rows[0] else {
            panic!("expected a workspace row");
        };
        let repo = repo.as_ref().expect("heads a repository group");
        assert!(repo.folded);
        assert_eq!(repo.child_count, 2);
        assert_eq!(repo.folded_attention, Some(AgentStatus::Blocked));
    }

    /// Folds on two servers that happen to share a repository name must not
    /// move together — the same repo checked out on two machines is two things.
    #[test]
    fn a_repository_fold_is_scoped_to_its_server() {
        let tree = vec![
            worktree_workspace("w1", "herdr", "idle", "herdr", false),
            worktree_workspace("w2", "issue-137", "idle", "herdr", true),
        ];
        let model = federation(&[("work", tree.clone()), ("box3", tree)]);
        let mut state = TreeState::new();
        state.fold(FoldKey::repo("work", "herdr"));
        assert_eq!(
            labels(&tree_rows(&model, &state)),
            vec!["[work]", "  w1", "[box3]", "  w1", "    w2"],
            "only the fold on `work` applies"
        );
    }

    /// Criterion 14's visual half: a server that dropped keeps its section, so
    /// the user sees what is unreachable instead of watching rows vanish.
    #[test]
    fn a_lost_server_keeps_its_section_and_is_marked() {
        let mut model = federation(&[
            ("work", vec![workspace("w1", "api", "working")]),
            ("box3", vec![workspace("w1", "infra", "idle")]),
        ]);
        model.mark_lost("work", Some("connection reset".into()));
        let rows = tree_rows(&model, &TreeState::new());
        assert_eq!(labels(&rows), vec!["[work]", "  w1", "[box3]", "  w1"]);
        let TreeRow::Server { health, .. } = &rows[0] else {
            panic!("expected a server header");
        };
        assert_eq!(
            *health,
            ServerHealth::Lost {
                reason: Some("connection reset".into())
            }
        );
    }

    #[test]
    fn navigation_walks_only_visible_rows() {
        let model = federation(&[
            (
                "work",
                vec![
                    workspace("w1", "api", "idle"),
                    workspace("w2", "web", "idle"),
                ],
            ),
            ("box3", vec![workspace("w1", "infra", "idle")]),
        ]);
        let mut state = TreeState::new();
        state.fold(FoldKey::server("work"));
        let rows = tree_rows(&model, &state);

        state.select_key(rows[0].key());
        assert!(state.select_next(&rows));
        assert_eq!(
            state.selected(),
            Some(&RowKey::Server("box3".into())),
            "the folded server's workspaces are absent, not stepped through"
        );
    }

    #[test]
    fn navigation_stops_at_the_ends_rather_than_wrapping() {
        let model = federation(&[("local", vec![workspace("w1", "alpha", "idle")])]);
        let rows = tree_rows(&model, &TreeState::new());
        let mut state = TreeState::new();
        state.select_key(rows[0].key());
        assert!(!state.select_next(&rows));
        assert!(!state.select_previous(&rows));
    }

    /// Folding is pure client state: it changes what is drawn and nothing the
    /// server owns.
    #[test]
    fn folding_does_not_touch_the_session_model() {
        let model = federation(&[
            ("work", vec![workspace("w1", "api", "idle")]),
            ("box3", vec![workspace("w1", "infra", "idle")]),
        ]);
        let before = model.clone();
        let mut state = TreeState::new();
        state.toggle_fold(FoldKey::server("work"));
        state.toggle_fold(FoldKey::server("box3"));
        let rows = tree_rows(&model, &state);
        state.select_next(&rows);
        assert_eq!(model, before, "navigation must not mutate session state");
    }

    #[test]
    fn toggling_folds_and_unfolds() {
        let mut state = TreeState::new();
        assert!(state.toggle_fold(FoldKey::server("work")));
        assert!(state.is_folded(&FoldKey::server("work")));
        assert!(!state.toggle_fold(FoldKey::server("work")));
        assert!(!state.is_folded(&FoldKey::server("work")));
    }

    /// A fold outlives the rows it was applied to. Workspaces open and close
    /// constantly; a fold stored by position would attach to whatever slid into
    /// the slot.
    #[test]
    fn a_fold_survives_the_workspace_list_changing_underneath_it() {
        let mut model = federation(&[
            (
                "work",
                vec![
                    workspace("w1", "api", "idle"),
                    workspace("w2", "web", "idle"),
                ],
            ),
            ("box3", vec![workspace("w1", "infra", "idle")]),
        ]);
        let mut state = TreeState::new();
        state.fold(FoldKey::server("work"));

        model
            .server_mut("work")
            .expect("known server")
            .model
            .reset_to_snapshot(
                vec![
                    workspace("w7", "renamed", "idle"),
                    workspace("w8", "fresh", "idle"),
                    workspace("w9", "newer", "idle"),
                ],
                Vec::new(),
                Vec::new(),
                Vec::new(),
            );

        let rows = tree_rows(&model, &state);
        assert_eq!(labels(&rows), vec!["[work]", "[box3]", "  w1"]);
        assert!(
            state.is_folded(&FoldKey::server("work")),
            "the fold is keyed by handle, so replacing every workspace leaves it alone"
        );
    }

    /// A selection whose workspace was closed elsewhere must land somewhere
    /// sensible rather than disappearing or jumping to the top.
    #[test]
    fn a_vanished_selection_reanchors_near_where_it_was() {
        let model = federation(&[(
            "local",
            vec![
                workspace("w1", "a", "idle"),
                workspace("w2", "b", "idle"),
                workspace("w3", "c", "idle"),
            ],
        )]);
        let rows = tree_rows(&model, &TreeState::new());
        let mut state = TreeState::new();
        state.select_key(rows[2].key());
        assert_eq!(state.selected_index(&rows), Some(2));

        let smaller = federation(&[(
            "local",
            vec![workspace("w1", "a", "idle"), workspace("w2", "b", "idle")],
        )]);
        let rows = tree_rows(&smaller, &TreeState::new());
        assert_eq!(state.selected_index(&rows), None, "w3 is gone");
        state.reanchor(&rows, 2);
        assert_eq!(
            state.selected(),
            Some(&RowKey::Workspace {
                handle: "local".into(),
                workspace_id: "w2".into()
            }),
            "lands on the last row rather than the first"
        );
    }

    #[test]
    fn an_empty_federation_has_no_rows() {
        let model = FederatedModel::new();
        let mut state = TreeState::new();
        let rows = tree_rows(&model, &state);
        assert!(rows.is_empty());
        assert!(!state.select_next(&rows));
        assert_eq!(state.selected_index(&rows), None);
    }

    /// Two servers can each call their first workspace `w1`; rows must stay
    /// distinct or selecting one would select both.
    #[test]
    fn identical_workspace_ids_on_two_servers_are_different_rows() {
        let model = federation(&[
            ("work", vec![workspace("w1", "api", "idle")]),
            ("box3", vec![workspace("w1", "infra", "idle")]),
        ]);
        let rows = tree_rows(&model, &TreeState::new());
        let workspace_rows: Vec<RowKey> = rows
            .iter()
            .filter(|row| matches!(row, TreeRow::Workspace { .. }))
            .map(TreeRow::key)
            .collect();
        assert_eq!(workspace_rows.len(), 2);
        assert_ne!(workspace_rows[0], workspace_rows[1]);
    }

    #[test]
    fn a_server_header_toggles_its_own_fold_and_a_leaf_toggles_nothing() {
        let model = federation(&[
            (
                "work",
                vec![
                    worktree_workspace("w1", "herdr", "idle", "herdr", false),
                    worktree_workspace("w2", "issue-137", "idle", "herdr", true),
                ],
            ),
            ("box3", vec![workspace("w1", "infra", "idle")]),
        ]);
        let rows = tree_rows(&model, &TreeState::new());
        assert_eq!(rows[0].fold_key(), Some(FoldKey::server("work")));
        assert_eq!(rows[1].fold_key(), Some(FoldKey::repo("work", "herdr")));
        assert_eq!(rows[2].fold_key(), None, "a worktree leaf folds nothing");
    }

    /// The client's attention ordering must match the server's, or a folded
    /// section would summarise to a different status than the same workspaces
    /// summarise to when the server draws them.
    #[test]
    fn attention_matches_the_servers_ordering() {
        use crate::detect::AgentState;
        for state in [
            AgentState::Idle,
            AgentState::Working,
            AgentState::Blocked,
            AgentState::Unknown,
        ] {
            for seen in [true, false] {
                let status = crate::app::api_helpers::pane_agent_status(state, seen);
                assert_eq!(
                    attention(status),
                    crate::ui::sidebar::workspace_attention_priority(state, seen),
                    "priority disagrees for {state:?} seen={seen}"
                );
            }
        }
    }

    #[test]
    fn scrolling_follows_the_selection() {
        let model = federation(&[(
            "local",
            (1..=10)
                .map(|i| workspace(&format!("w{i}"), "x", "idle"))
                .collect(),
        )]);
        let rows = tree_rows(&model, &TreeState::new());
        let mut state = TreeState::new();
        state.select_key(rows[9].key());
        state.ensure_visible(&rows, 4);
        assert_eq!(state.scroll_offset(), 6, "10 rows, 4 visible");

        state.select_key(rows[0].key());
        state.ensure_visible(&rows, 4);
        assert_eq!(state.scroll_offset(), 0);
    }

    #[test]
    fn clicking_past_the_last_row_selects_nothing() {
        assert_eq!(hit_test(&[2, 2], 0, 4), None);
        assert_eq!(hit_test(&[2, 2], 0, 3), Some(1));
        assert_eq!(hit_test(&[], 0, 0), None);
    }

    #[test]
    fn hit_testing_accounts_for_scroll() {
        assert_eq!(hit_test(&[1, 2, 1], 1, 0), Some(1));
        assert_eq!(hit_test(&[1, 2, 1], 1, 2), Some(2));
    }
}
