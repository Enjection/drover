//! Derives every input the space sidebar rows need from [`SessionModel`].
//!
//! This is the bridge between "what the API reports" and "what the sidebar
//! draws". It produces values, not widgets: the renderer still owns layout,
//! styling, selection and hit-testing. Keeping the derivation here is what
//! makes it testable against the server's own answers, which is how criterion 6
//! of the federation plan is checked.
//!
//! # Known gaps in API coverage
//!
//! One sidebar input still cannot come from the model: whether to **suppress
//! git detail on indented rows** is a presentation decision the renderer makes.
//!
//! Workspace cwd used to be a gap — it was approximated from the first listed
//! pane of the first listed tab, which only held while list order matched tree
//! order. `WorkspaceInfo.cwd` now reports it directly, so the approximation is
//! gone.

// Production draws the tree, which uses part of this module — row spans, hit
// testing, the text helpers. The rest is the older flat-list model, kept
// because tests pin the row and text contracts through it. Gating each item
// separately would scatter cfg attributes through what is otherwise a cohesive
// layout toolkit, so the allowance is stated once, here.
#![cfg_attr(not(test), allow(dead_code))]

use std::collections::HashMap;

use crate::api::schema::AgentStatus;
use crate::client::session_model::SessionModel;

/// Everything a space row needs, sourced from the API alone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpaceRowSource {
    pub workspace_id: String,
    pub label: String,
    pub state_text: &'static str,
    pub branch: Option<String>,
    pub ahead_behind: Option<(usize, usize)>,
    /// As reported by the server: the live directory, following `cd`.
    pub cwd: Option<String>,
    pub tokens: HashMap<String, String>,
}

/// The sidebar's state text for an API agent status.
///
/// The wire `AgentStatus` already folds the TUI's "seen" bit into the
/// `Done`/`Idle` split (`pane_agent_status`), so this needs no extra state.
/// [`state_text_matches_the_server_mapping`] pins the two together.
pub fn state_text(status: AgentStatus) -> &'static str {
    match status {
        AgentStatus::Blocked => "blocked",
        AgentStatus::Working => "working",
        AgentStatus::Done => "done",
        AgentStatus::Idle | AgentStatus::Unknown => "idle",
    }
}

/// Builds the row source for one workspace, or `None` if the model has never
/// heard of it.
pub fn space_row_source(model: &SessionModel, workspace_id: &str) -> Option<SpaceRowSource> {
    let workspace = model.workspace(workspace_id)?;
    let git = workspace.git.as_ref();
    Some(SpaceRowSource {
        workspace_id: workspace.workspace_id.clone(),
        label: workspace.label.clone(),
        state_text: state_text(workspace.agent_status),
        branch: git.and_then(|git| git.branch.clone()),
        // Both counts are reported together or not at all; zip rather than
        // defaulting so "not computed" never renders as "in sync".
        ahead_behind: git.and_then(|git| git.ahead.zip(git.behind)),
        cwd: workspace.cwd.clone(),
        tokens: workspace.tokens.clone(),
    })
}

/// Row sources for every workspace, in the order the sidebar draws them.
pub fn space_row_sources(model: &SessionModel) -> Vec<SpaceRowSource> {
    model
        .workspaces()
        .iter()
        .filter_map(|ws| space_row_source(model, &ws.workspace_id))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn model_with(git: Option<serde_json::Value>, cwd: Option<&str>) -> SessionModel {
        let mut workspace = json!({
            "workspace_id": "w1",
            "number": 1,
            "label": "alpha",
            "focused": true,
            "pane_count": 1,
            "tab_count": 1,
            "active_tab_id": "w1:t1",
            "agent_status": "working",
        });
        if let Some(git) = git {
            workspace["git"] = git;
        }
        if let Some(cwd) = cwd {
            workspace["cwd"] = json!(cwd);
        }
        let pane = json!({
            "pane_id": "w1:p1",
            "terminal_id": "term_1",
            "workspace_id": "w1",
            "tab_id": "w1:t1",
            "focused": true,
            "revision": 0,
            "agent_status": "working",
            "cwd": "/where/it/started",
            "scroll": {
                "offset_from_bottom": 0,
                "max_offset_from_bottom": 0,
                "viewport_rows": 24,
            },
        });
        let mut model = SessionModel::new();
        model.reset_to_snapshot(
            vec![serde_json::from_value(workspace).expect("workspace")],
            vec![serde_json::from_value(json!({
                "tab_id": "w1:t1",
                "workspace_id": "w1",
                "number": 1,
                "label": "1",
                "focused": true,
                "pane_count": 1,
                "agent_status": "working",
            }))
            .expect("tab")],
            vec![serde_json::from_value(pane).expect("pane")],
            Vec::new(),
        );
        model
    }

    /// The client's mapping must agree with the server's `state_label` for
    /// every status, or rows drawn client-side would read differently from the
    /// same rows drawn server-side.
    #[test]
    fn state_text_matches_the_server_mapping() {
        use crate::detect::AgentState;
        let cases = [
            (AgentStatus::Blocked, AgentState::Blocked, false),
            (AgentStatus::Working, AgentState::Working, false),
            (AgentStatus::Done, AgentState::Idle, false),
            (AgentStatus::Idle, AgentState::Idle, true),
            (AgentStatus::Unknown, AgentState::Unknown, false),
        ];
        for (status, state, seen) in cases {
            assert_eq!(
                state_text(status),
                crate::ui::status::state_label(state, seen),
                "status {status:?} must render the same text as the server"
            );
        }
    }

    #[test]
    fn row_source_carries_label_and_state() {
        let model = model_with(None, None);
        let row = space_row_source(&model, "w1").expect("workspace is known");
        assert_eq!(row.label, "alpha");
        assert_eq!(row.state_text, "working");
        assert_eq!(row.branch, None);
        assert_eq!(row.ahead_behind, None);
    }

    #[test]
    fn row_source_carries_git_state() {
        let model = model_with(
            Some(json!({"branch": "main", "ahead": 2, "behind": 3})),
            None,
        );
        let row = space_row_source(&model, "w1").expect("workspace is known");
        assert_eq!(row.branch.as_deref(), Some("main"));
        assert_eq!(row.ahead_behind, Some((2, 3)));
    }

    /// Absent counts must stay absent rather than becoming (0, 0), which the
    /// renderer would treat as "in sync" and hide for a different reason.
    #[test]
    fn uncomputed_counts_do_not_become_in_sync() {
        let model = model_with(Some(json!({"branch": "main"})), None);
        let row = space_row_source(&model, "w1").expect("workspace is known");
        assert_eq!(row.branch.as_deref(), Some("main"));
        assert_eq!(
            row.ahead_behind, None,
            "not computed must not be reported as level with upstream"
        );
    }

    /// The server reports the live directory, so the row follows a shell that
    /// has cd-ed rather than pinning to where the workspace was created.
    #[test]
    fn cwd_comes_from_the_server_not_from_pane_guesswork() {
        let model = model_with(None, Some("/where/it/went"));
        let row = space_row_source(&model, "w1").expect("workspace is known");
        assert_eq!(row.cwd.as_deref(), Some("/where/it/went"));
    }

    #[test]
    fn absent_cwd_stays_absent() {
        let model = model_with(None, None);
        let row = space_row_source(&model, "w1").expect("workspace is known");
        assert_eq!(row.cwd, None);
    }

    #[test]
    fn unknown_workspace_has_no_row_source() {
        let model = model_with(None, None);
        assert!(space_row_source(&model, "nope").is_none());
    }

    #[test]
    fn row_sources_follow_server_order() {
        let mut model = model_with(None, None);
        let second: crate::api::schema::WorkspaceInfo = serde_json::from_value(json!({
            "workspace_id": "w2",
            "number": 2,
            "label": "beta",
            "focused": false,
            "pane_count": 1,
            "tab_count": 1,
            "active_tab_id": "w2:t1",
            "agent_status": "idle",
        }))
        .expect("workspace");
        let mut workspaces = model.workspaces().to_vec();
        workspaces.push(second);
        let tabs = model.tabs().to_vec();
        let panes = model.panes().to_vec();
        model.reset_to_snapshot(workspaces, tabs, panes, Vec::new());

        let rows = space_row_sources(&model);
        let labels: Vec<&str> = rows.iter().map(|row| row.label.as_str()).collect();
        assert_eq!(labels, vec!["alpha", "beta"]);
    }
}

/// Row-level equivalence between the server's sidebar and the same rows built
/// from API data alone — plan criterion 6.
///
/// This is the check the whole client-side-chrome argument rests on: if the
/// API cannot reproduce the server's rows, moving chrome to the client changes
/// what users see.
///
/// Coverage limit, stated rather than implied: these workspaces have no
/// terminals, so their aggregate agent state is `Unknown` on both sides and
/// these tests do **not** discriminate the state-text mapping. That mapping is
/// pinned exhaustively and separately by
/// [`super::tests::state_text_matches_the_server_mapping`]. Verified
/// non-vacuous by mutation: breaking the branch derivation fails three of the
/// four tests below.
#[cfg(test)]
mod server_equivalence {
    use super::*;
    use crate::config::{Config, SpaceSidebarToken, SpacesSidebarConfig};
    use crate::ui::sidebar::tokens::{space_rows, SpaceTokenContext};
    use crate::workspace::Workspace;

    fn app_with_workspace(
        branch: Option<&str>,
        ahead_behind: Option<(usize, usize)>,
    ) -> crate::app::App {
        let (_api_tx, api_rx) = tokio::sync::mpsc::unbounded_channel();
        let mut app = crate::app::App::new(
            &Config::default(),
            true,
            None,
            api_rx,
            crate::api::EventHub::default(),
        );
        let mut workspace = Workspace::test_new("alpha");
        workspace.cached_git_branch = branch.map(str::to_owned);
        workspace.cached_git_ahead_behind = ahead_behind;
        app.state.workspaces.push(workspace);
        app.state.active = Some(0);
        app
    }

    /// Every space token the sidebar can be configured with, so the comparison
    /// is not accidentally limited to the ones that happen to be on by default.
    fn all_space_tokens() -> SpacesSidebarConfig {
        SpacesSidebarConfig {
            rows: vec![
                vec![SpaceSidebarToken::StateIcon, SpaceSidebarToken::Workspace],
                vec![SpaceSidebarToken::Branch, SpaceSidebarToken::GitStatus],
                vec![SpaceSidebarToken::StateText],
            ],
            ..Default::default()
        }
    }

    /// Resolves the same row config twice — once from server state the way
    /// `ui::sidebar` does, once from the API projection — and returns both.
    fn resolve_both(
        app: &crate::app::App,
        config: &SpacesSidebarConfig,
    ) -> (
        Vec<Vec<crate::ui::sidebar::tokens::ResolvedToken>>,
        Vec<Vec<crate::ui::sidebar::tokens::ResolvedToken>>,
    ) {
        let workspace = &app.state.workspaces[0];
        let (state, seen) = workspace.aggregate_state(&app.state.terminals);
        let label = workspace.display_name_from(&app.state.terminals, &app.terminal_runtimes);
        let server_cwd =
            workspace.resolved_identity_cwd_from(&app.state.terminals, &app.terminal_runtimes);
        let server_tokens = workspace.metadata_tokens.values();
        let server = space_rows(
            config,
            SpaceTokenContext {
                workspace: &label,
                branch: workspace.branch().as_deref(),
                cwd: server_cwd.as_deref(),
                state_text: crate::ui::status::state_label(state, seen),
                ahead_behind: workspace.git_ahead_behind(),
                tokens: &server_tokens,
                suppress_git_details: false,
            },
        );

        // The client side: nothing but what crosses the API.
        let info = app.workspace_info(0);
        let mut model = SessionModel::new();
        model.reset_to_snapshot(vec![info], Vec::new(), Vec::new(), Vec::new());
        let row = space_row_source(&model, &app.state.workspaces[0].id)
            .or_else(|| space_row_sources(&model).into_iter().next())
            .expect("the API must describe the workspace");
        let client_cwd = row.cwd.as_ref().map(std::path::PathBuf::from);
        let client = space_rows(
            config,
            SpaceTokenContext {
                workspace: &row.label,
                branch: row.branch.as_deref(),
                cwd: client_cwd.as_deref(),
                state_text: row.state_text,
                ahead_behind: row.ahead_behind,
                tokens: &row.tokens,
                suppress_git_details: false,
            },
        );
        (server, client)
    }

    #[test]
    fn rows_match_for_a_workspace_with_full_git_state() {
        let app = app_with_workspace(Some("main"), Some((2, 3)));
        let config = all_space_tokens();
        let (server, client) = resolve_both(&app, &config);
        assert_eq!(
            client, server,
            "rows built from API data alone must match the server-rendered rows"
        );
        assert!(!server.is_empty(), "the comparison must not be vacuous");
    }

    #[test]
    fn rows_match_for_a_workspace_with_no_upstream_counts() {
        let app = app_with_workspace(Some("main"), None);
        let config = all_space_tokens();
        let (server, client) = resolve_both(&app, &config);
        assert_eq!(client, server);
    }

    #[test]
    fn rows_match_for_a_workspace_outside_a_repository() {
        let app = app_with_workspace(None, None);
        let config = all_space_tokens();
        let (server, client) = resolve_both(&app, &config);
        assert_eq!(client, server);
    }

    /// A workspace level with upstream must render identically on both sides —
    /// this is where an Option collapsed to 0 would have shown up.
    #[test]
    fn rows_match_when_level_with_upstream() {
        let app = app_with_workspace(Some("main"), Some((0, 0)));
        let config = all_space_tokens();
        let (server, client) = resolve_both(&app, &config);
        assert_eq!(client, server);
    }
}

/// Everything an agent-panel row needs, sourced from the API alone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentRowSource {
    pub pane_id: String,
    pub workspace_label: String,
    pub tab_label: Option<String>,
    pub pane_label: Option<String>,
    pub agent_label: Option<String>,
    pub terminal_title: Option<String>,
    pub terminal_title_stripped: Option<String>,
    pub cwd: Option<String>,
    pub state_text: &'static str,
    pub agent: Option<crate::detect::Agent>,
    pub tokens: std::collections::HashMap<String, String>,
}

/// Agent-panel rows for every pane running an agent, in server order.
///
/// A pane qualifies by having an agent, not by its status: a pane whose agent
/// is idle is still an agent pane, and dropping it would make the panel flicker
/// as agents go quiet.
pub fn agent_row_sources(model: &SessionModel) -> Vec<AgentRowSource> {
    model
        .panes()
        .iter()
        .filter(|pane| pane.agent.is_some() || pane.display_agent.is_some())
        .map(|pane| {
            let workspace = model.workspace(&pane.workspace_id);
            let tab = model.tabs().iter().find(|tab| tab.tab_id == pane.tab_id);
            let agent_label = pane.display_agent.clone().or_else(|| pane.agent.clone());
            AgentRowSource {
                pane_id: pane.pane_id.clone(),
                workspace_label: workspace
                    .map(|ws| ws.label.clone())
                    .unwrap_or_else(|| pane.workspace_id.clone()),
                tab_label: tab.map(|tab| tab.label.clone()),
                pane_label: pane.label.clone(),
                agent: agent_label
                    .as_deref()
                    .and_then(crate::detect::parse_agent_label),
                agent_label,
                terminal_title: pane.terminal_title.clone(),
                terminal_title_stripped: pane.terminal_title_stripped.clone(),
                cwd: pane.foreground_cwd.clone().or_else(|| pane.cwd.clone()),
                state_text: state_text(pane.agent_status),
                tokens: std::collections::HashMap::new(),
            }
        })
        .collect()
}

#[cfg(test)]
mod agent_row_tests {
    use super::*;
    use serde_json::json;

    fn model_with(panes: Vec<serde_json::Value>) -> SessionModel {
        let workspace = serde_json::from_value(json!({
            "workspace_id": "w1", "number": 1, "label": "alpha", "focused": true,
            "pane_count": panes.len(), "tab_count": 1, "active_tab_id": "w1:t1",
            "agent_status": "working",
        }))
        .expect("workspace");
        let tab = serde_json::from_value(json!({
            "tab_id": "w1:t1", "workspace_id": "w1", "number": 1, "label": "1",
            "focused": true, "pane_count": panes.len(), "agent_status": "working",
        }))
        .expect("tab");
        let panes = panes
            .into_iter()
            .map(|pane| serde_json::from_value(pane).expect("pane"))
            .collect();
        let mut model = SessionModel::new();
        model.reset_to_snapshot(vec![workspace], vec![tab], panes, Vec::new());
        model
    }

    fn pane(id: &str, agent: Option<&str>) -> serde_json::Value {
        let mut value = json!({
            "pane_id": id, "terminal_id": format!("t_{id}"),
            "workspace_id": "w1", "tab_id": "w1:t1", "focused": true,
            "revision": 0, "agent_status": "working",
            "cwd": "/repo",
            "scroll": {"offset_from_bottom": 0, "max_offset_from_bottom": 0, "viewport_rows": 24},
        });
        if let Some(agent) = agent {
            value["agent"] = json!(agent);
        }
        value
    }

    #[test]
    fn only_panes_running_an_agent_appear() {
        let model = model_with(vec![
            pane("w1:p1", Some("claude")),
            pane("w1:p2", None),
            pane("w1:p3", Some("codex")),
        ]);
        let rows = agent_row_sources(&model);
        let ids: Vec<&str> = rows.iter().map(|row| row.pane_id.as_str()).collect();
        assert_eq!(ids, vec!["w1:p1", "w1:p3"]);
    }

    /// Membership is having an agent, not being busy — otherwise the panel
    /// would flicker as agents go idle.
    #[test]
    fn an_idle_agent_still_has_a_row() {
        let mut idle = pane("w1:p1", Some("claude"));
        idle["agent_status"] = json!("idle");
        let model = model_with(vec![idle]);
        let rows = agent_row_sources(&model);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].state_text, "idle");
    }

    #[test]
    fn a_row_carries_its_workspace_and_tab_labels() {
        let model = model_with(vec![pane("w1:p1", Some("claude"))]);
        let row = &agent_row_sources(&model)[0];
        assert_eq!(row.workspace_label, "alpha");
        assert_eq!(row.tab_label.as_deref(), Some("1"));
        assert_eq!(row.cwd.as_deref(), Some("/repo"));
    }

    /// The agent handle drives which row layout the config selects, so an
    /// unrecognised name must not silently pick the wrong one.
    #[test]
    fn an_unknown_agent_name_resolves_to_no_handle() {
        let model = model_with(vec![pane("w1:p1", Some("not-a-real-agent"))]);
        let row = &agent_row_sources(&model)[0];
        assert_eq!(row.agent, None);
        assert_eq!(
            row.agent_label.as_deref(),
            Some("not-a-real-agent"),
            "the label is still shown even when the handle is unknown"
        );
    }

    #[test]
    fn a_display_agent_overrides_the_detected_one() {
        let mut renamed = pane("w1:p1", Some("claude"));
        renamed["display_agent"] = json!("reviewer");
        let model = model_with(vec![renamed]);
        assert_eq!(
            agent_row_sources(&model)[0].agent_label.as_deref(),
            Some("reviewer")
        );
    }

    #[test]
    fn a_session_with_no_agents_has_no_rows() {
        let model = model_with(vec![pane("w1:p1", None)]);
        assert!(agent_row_sources(&model).is_empty());
    }
}
