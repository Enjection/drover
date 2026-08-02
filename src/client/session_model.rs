//! A client's model of one server's session, built from the JSON API.
//!
//! This is the foundation for chrome that a client draws itself: the client
//! takes a snapshot from `workspace.list` / `tab.list` / `pane.list`, then keeps
//! it current by applying `events.subscribe` events, instead of waiting for the
//! server to render a sidebar and ship it back.
//!
//! Deliberately presentation-free. It holds the API's own types and says
//! nothing about layout, selection, scroll, colours or hit-testing — those stay
//! in whichever UI consumes this. That split is what keeps the model reusable
//! across the TUI, mobile and any future federated client.
//!
//! # Staleness
//!
//! Subscribers receive `{event, data}` with no sequence number, so a client
//! cannot tell a dropped event from a quiet period, nor detect a gap across a
//! reconnect. Until the envelope carries a sequence, the only sound recovery is
//! to take a fresh snapshot: see [`SessionModel::reset_to_snapshot`]. Callers
//! that reconnect must resync rather than resume.

// Nothing draws from this model yet. It is the data half of client-side chrome:
// landed with its tests ahead of the drawing half so the two can be reviewed
// separately, and so the event-application rules are pinned before any layout
// code depends on them. Remove this allow once a renderer consumes it.
use crate::api::schema::{EventData, EventEnvelope, PaneInfo, TabInfo, WorkspaceInfo};

/// What applying an event did to the model.
///
/// `Ignored` is not a failure: a subscriber sees only the kinds it asked for,
/// and events about entities it has never seen are legitimately skipped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Applied {
    /// The model changed.
    Changed,
    /// The event was understood but nothing changed.
    Unchanged,
    /// The event refers to something this model does not know about.
    Ignored,
}

/// A client-side view of one server's workspaces, tabs and panes.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SessionModel {
    /// Sidebar order is server order, so this stays a Vec, not a map.
    workspaces: Vec<WorkspaceInfo>,
    tabs: Vec<TabInfo>,
    panes: Vec<PaneInfo>,
    /// The server's split geometry per tab. Dropped on the floor until now,
    /// which is why a projected client drew splits that were not there.
    layouts: Vec<crate::api::schema::PaneLayoutSnapshot>,
}

impl SessionModel {
    pub fn new() -> Self {
        Self::default()
    }

    /// Replaces the whole model with a fresh snapshot.
    ///
    /// This is the recovery path after a reconnect or any suspected gap.
    pub fn reset_to_snapshot(
        &mut self,
        workspaces: Vec<WorkspaceInfo>,
        tabs: Vec<TabInfo>,
        panes: Vec<PaneInfo>,
        layouts: Vec<crate::api::schema::PaneLayoutSnapshot>,
    ) {
        self.layouts = layouts
            .into_iter()
            .map(super::trust::sanitize_schema)
            .collect();
        self.workspaces = workspaces
            .into_iter()
            .map(super::trust::sanitize_schema)
            .collect();
        self.tabs = tabs
            .into_iter()
            .map(super::trust::sanitize_schema)
            .collect();
        self.panes = panes
            .into_iter()
            .map(super::trust::sanitize_schema)
            .collect();
    }

    /// The server's own split geometry for a tab, if it has reported one.
    ///
    /// Without this the client invents a layout from the pane list — a chain of
    /// half-and-half horizontal splits — which draws splits that do not exist
    /// and gives every pane the wrong viewport.
    pub fn layout_of(&self, tab_id: &str) -> Option<&crate::api::schema::PaneLayoutSnapshot> {
        self.layouts.iter().find(|layout| layout.tab_id == tab_id)
    }

    pub fn workspaces(&self) -> &[WorkspaceInfo] {
        &self.workspaces
    }

    pub fn tabs(&self) -> &[TabInfo] {
        &self.tabs
    }

    #[cfg(test)]
    pub fn panes(&self) -> &[PaneInfo] {
        &self.panes
    }

    #[cfg(test)]
    pub fn workspace(&self, workspace_id: &str) -> Option<&WorkspaceInfo> {
        self.workspaces
            .iter()
            .find(|ws| ws.workspace_id == workspace_id)
    }

    /// Tabs belonging to a workspace, in server order.
    pub fn tabs_of<'a>(&'a self, workspace_id: &'a str) -> impl Iterator<Item = &'a TabInfo> + 'a {
        self.tabs
            .iter()
            .filter(move |tab| tab.workspace_id == workspace_id)
    }

    /// Panes belonging to a tab, in server order.
    pub fn panes_of<'a>(&'a self, tab_id: &'a str) -> impl Iterator<Item = &'a PaneInfo> + 'a {
        self.panes.iter().filter(move |pane| pane.tab_id == tab_id)
    }

    pub fn focused_workspace(&self) -> Option<&WorkspaceInfo> {
        self.workspaces.iter().find(|ws| ws.focused)
    }

    /// Applies one event, returning whether it changed anything.
    pub fn apply(&mut self, envelope: &EventEnvelope) -> Applied {
        let envelope = super::trust::sanitize_schema(envelope.clone());
        match &envelope.data {
            EventData::WorkspaceCreated { workspace }
            | EventData::WorkspaceUpdated { workspace }
            | EventData::WorkspaceMetadataUpdated { workspace }
            | EventData::WorkspaceGitUpdated { workspace } => self.upsert_workspace(workspace),

            EventData::WorktreeCreated { workspace, .. }
            | EventData::WorktreeOpened { workspace, .. } => self.upsert_workspace(workspace),

            EventData::WorktreeRemoved {
                workspace_id,
                workspace,
                ..
            } => match workspace {
                Some(workspace) => self.upsert_workspace(workspace),
                None => self.remove_workspace(workspace_id),
            },

            EventData::WorkspaceClosed { workspace_id, .. } => self.remove_workspace(workspace_id),

            EventData::WorkspaceRenamed {
                workspace_id,
                label,
            } => self.mutate_workspace(workspace_id, |ws| {
                if &ws.label == label {
                    return false;
                }
                ws.label = label.clone();
                true
            }),

            // Carries the full post-move order, so it is applied as a
            // replacement rather than as an index shuffle.
            EventData::WorkspaceMoved { workspaces, .. } => {
                if self.workspaces == *workspaces {
                    Applied::Unchanged
                } else {
                    self.workspaces = workspaces.clone();
                    Applied::Changed
                }
            }

            EventData::WorkspaceFocused { workspace_id } => {
                self.focus_workspace_exclusively(workspace_id)
            }

            EventData::TabCreated { tab } | EventData::TabUpdated { tab } => self.upsert_tab(tab),

            EventData::TabClosed { tab_id, .. } => self.remove_tab(tab_id),

            EventData::TabRenamed { tab_id, label, .. } => self.mutate_tab(tab_id, |tab| {
                if &tab.label == label {
                    return false;
                }
                tab.label = label.clone();
                true
            }),

            EventData::TabMoved {
                workspace_id, tabs, ..
            } => self.replace_tabs_of(workspace_id, tabs),

            EventData::TabFocused {
                tab_id,
                workspace_id,
            } => self.focus_tab_exclusively(workspace_id, tab_id),

            EventData::PaneCreated { pane } | EventData::PaneUpdated { pane } => {
                self.upsert_pane(pane)
            }

            EventData::PaneClosed { pane_id, .. } | EventData::PaneExited { pane_id, .. } => {
                self.remove_pane(pane_id)
            }

            EventData::PaneFocused {
                pane_id,
                workspace_id,
            } => self.focus_pane_exclusively(workspace_id, pane_id),

            EventData::PaneMoved {
                previous_pane_id,
                pane,
                created_workspace,
                created_tab,
                closed_workspace_id,
                closed_tab_id,
                ..
            } => {
                // Order matters: drop the old identity first, then add whatever
                // the move created, then the pane itself, then reap whatever the
                // move emptied. Reaping last avoids deleting a container the
                // pane has just moved into.
                let mut changed = self.remove_pane(previous_pane_id) == Applied::Changed;
                if let Some(workspace) = created_workspace {
                    changed |= self.upsert_workspace(workspace) == Applied::Changed;
                }
                if let Some(tab) = created_tab {
                    changed |= self.upsert_tab(tab) == Applied::Changed;
                }
                changed |= self.upsert_pane(pane) == Applied::Changed;
                if let Some(tab_id) = closed_tab_id {
                    changed |= self.remove_tab(tab_id) == Applied::Changed;
                }
                if let Some(workspace_id) = closed_workspace_id {
                    changed |= self.remove_workspace(workspace_id) == Applied::Changed;
                }
                if changed {
                    Applied::Changed
                } else {
                    Applied::Unchanged
                }
            }

            EventData::PaneOutputChanged {
                pane_id, revision, ..
            } => self.mutate_pane(pane_id, |pane| {
                if pane.revision == *revision {
                    return false;
                }
                pane.revision = *revision;
                true
            }),

            EventData::PaneAgentStatusChanged {
                pane_id,
                agent_status,
                agent,
                title,
                display_agent,
                state_labels,
                ..
            } => self.mutate_pane(pane_id, |pane| {
                let mut changed = false;
                if pane.agent_status != *agent_status {
                    pane.agent_status = *agent_status;
                    changed = true;
                }
                if agent.is_some() && &pane.agent != agent {
                    pane.agent = agent.clone();
                    changed = true;
                }
                if title.is_some() && &pane.title != title {
                    pane.title = title.clone();
                    changed = true;
                }
                if display_agent.is_some() && &pane.display_agent != display_agent {
                    pane.display_agent = display_agent.clone();
                    changed = true;
                }
                if !state_labels.is_empty() && &pane.state_labels != state_labels {
                    pane.state_labels = state_labels.clone();
                    changed = true;
                }
                changed
            }),

            EventData::PaneAgentDetected {
                pane_id,
                agent,
                released,
                final_status,
                ..
            } => self.mutate_pane(pane_id, |pane| {
                let mut changed = false;
                let next_agent = if *released { &None } else { agent };
                if &pane.agent != next_agent {
                    pane.agent = next_agent.clone();
                    changed = true;
                }
                if let Some(status) = final_status {
                    if pane.agent_status != *status {
                        pane.agent_status = *status;
                        changed = true;
                    }
                }
                changed
            }),

            // Pane geometry is not part of this model: it describes one
            // workspace's split tree, which the consumer asks for directly.
            EventData::LayoutUpdated { layout } => {
                let layout = layout.clone();
                match self
                    .layouts
                    .iter_mut()
                    .find(|known| known.tab_id == layout.tab_id)
                {
                    Some(known) if *known == layout => Applied::Unchanged,
                    Some(known) => {
                        *known = layout;
                        Applied::Changed
                    }
                    None => {
                        self.layouts.push(layout);
                        Applied::Changed
                    }
                }
            }
        }
    }

    fn upsert_workspace(&mut self, workspace: &WorkspaceInfo) -> Applied {
        match self
            .workspaces
            .iter_mut()
            .find(|ws| ws.workspace_id == workspace.workspace_id)
        {
            Some(existing) if existing == workspace => Applied::Unchanged,
            Some(existing) => {
                *existing = workspace.clone();
                Applied::Changed
            }
            None => {
                self.workspaces.push(workspace.clone());
                Applied::Changed
            }
        }
    }

    fn remove_workspace(&mut self, workspace_id: &str) -> Applied {
        let before = self.workspaces.len();
        self.workspaces.retain(|ws| ws.workspace_id != workspace_id);
        if self.workspaces.len() == before {
            return Applied::Ignored;
        }
        // A closed workspace takes its tabs and panes with it; the server does
        // not emit a close for each one.
        self.tabs.retain(|tab| tab.workspace_id != workspace_id);
        self.panes.retain(|pane| pane.workspace_id != workspace_id);
        Applied::Changed
    }

    fn mutate_workspace(
        &mut self,
        workspace_id: &str,
        edit: impl FnOnce(&mut WorkspaceInfo) -> bool,
    ) -> Applied {
        let Some(workspace) = self
            .workspaces
            .iter_mut()
            .find(|ws| ws.workspace_id == workspace_id)
        else {
            return Applied::Ignored;
        };
        if edit(workspace) {
            Applied::Changed
        } else {
            Applied::Unchanged
        }
    }

    fn focus_workspace_exclusively(&mut self, workspace_id: &str) -> Applied {
        if !self
            .workspaces
            .iter()
            .any(|ws| ws.workspace_id == workspace_id)
        {
            return Applied::Ignored;
        }
        let mut changed = false;
        for ws in &mut self.workspaces {
            let should_focus = ws.workspace_id == workspace_id;
            if ws.focused != should_focus {
                ws.focused = should_focus;
                changed = true;
            }
        }
        if changed {
            Applied::Changed
        } else {
            Applied::Unchanged
        }
    }

    fn upsert_tab(&mut self, tab: &TabInfo) -> Applied {
        match self.tabs.iter_mut().find(|t| t.tab_id == tab.tab_id) {
            Some(existing) if existing == tab => Applied::Unchanged,
            Some(existing) => {
                *existing = tab.clone();
                Applied::Changed
            }
            None => {
                self.tabs.push(tab.clone());
                Applied::Changed
            }
        }
    }

    fn remove_tab(&mut self, tab_id: &str) -> Applied {
        let before = self.tabs.len();
        self.tabs.retain(|tab| tab.tab_id != tab_id);
        if self.tabs.len() == before {
            return Applied::Ignored;
        }
        self.panes.retain(|pane| pane.tab_id != tab_id);
        Applied::Changed
    }

    fn mutate_tab(&mut self, tab_id: &str, edit: impl FnOnce(&mut TabInfo) -> bool) -> Applied {
        let Some(tab) = self.tabs.iter_mut().find(|tab| tab.tab_id == tab_id) else {
            return Applied::Ignored;
        };
        if edit(tab) {
            Applied::Changed
        } else {
            Applied::Unchanged
        }
    }

    /// Replaces one workspace's tabs while leaving every other workspace's
    /// tabs, and their relative order, untouched.
    fn replace_tabs_of(&mut self, workspace_id: &str, tabs: &[TabInfo]) -> Applied {
        let current: Vec<&TabInfo> = self
            .tabs
            .iter()
            .filter(|tab| tab.workspace_id == workspace_id)
            .collect();
        if current.len() == tabs.len() && current.into_iter().zip(tabs).all(|(a, b)| a == b) {
            return Applied::Unchanged;
        }
        self.tabs.retain(|tab| tab.workspace_id != workspace_id);
        self.tabs.extend(tabs.iter().cloned());
        Applied::Changed
    }

    fn focus_tab_exclusively(&mut self, workspace_id: &str, tab_id: &str) -> Applied {
        if !self.tabs.iter().any(|tab| tab.tab_id == tab_id) {
            return Applied::Ignored;
        }
        let mut changed = false;
        for tab in self
            .tabs
            .iter_mut()
            .filter(|tab| tab.workspace_id == workspace_id)
        {
            let should_focus = tab.tab_id == tab_id;
            if tab.focused != should_focus {
                tab.focused = should_focus;
                changed = true;
            }
        }
        // Keep the workspace's own pointer consistent with the focused tab.
        if let Some(ws) = self
            .workspaces
            .iter_mut()
            .find(|ws| ws.workspace_id == workspace_id)
        {
            if ws.active_tab_id != tab_id {
                ws.active_tab_id = tab_id.to_owned();
                changed = true;
            }
        }
        if changed {
            Applied::Changed
        } else {
            Applied::Unchanged
        }
    }

    fn upsert_pane(&mut self, pane: &PaneInfo) -> Applied {
        match self.panes.iter_mut().find(|p| p.pane_id == pane.pane_id) {
            Some(existing) if existing == pane => Applied::Unchanged,
            Some(existing) => {
                *existing = pane.clone();
                Applied::Changed
            }
            None => {
                self.panes.push(pane.clone());
                Applied::Changed
            }
        }
    }

    fn remove_pane(&mut self, pane_id: &str) -> Applied {
        let before = self.panes.len();
        self.panes.retain(|pane| pane.pane_id != pane_id);
        if self.panes.len() == before {
            Applied::Ignored
        } else {
            Applied::Changed
        }
    }

    fn mutate_pane(&mut self, pane_id: &str, edit: impl FnOnce(&mut PaneInfo) -> bool) -> Applied {
        let Some(pane) = self.panes.iter_mut().find(|pane| pane.pane_id == pane_id) else {
            return Applied::Ignored;
        };
        if edit(pane) {
            Applied::Changed
        } else {
            Applied::Unchanged
        }
    }

    fn focus_pane_exclusively(&mut self, workspace_id: &str, pane_id: &str) -> Applied {
        if !self.panes.iter().any(|pane| pane.pane_id == pane_id) {
            return Applied::Ignored;
        }
        let mut changed = false;
        for pane in self
            .panes
            .iter_mut()
            .filter(|pane| pane.workspace_id == workspace_id)
        {
            let should_focus = pane.pane_id == pane_id;
            if pane.focused != should_focus {
                pane.focused = should_focus;
                changed = true;
            }
        }
        if changed {
            Applied::Changed
        } else {
            Applied::Unchanged
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// Fixtures are built from JSON rather than struct literals: these types
    /// have many optional fields, and going through serde also checks that the
    /// shape a real server sends is enough to populate the model.
    fn workspace(id: &str, label: &str, focused: bool) -> WorkspaceInfo {
        serde_json::from_value(json!({
            "workspace_id": id,
            "number": 1,
            "label": label,
            "focused": focused,
            "pane_count": 1,
            "tab_count": 1,
            "active_tab_id": format!("{id}:t1"),
            "agent_status": "unknown",
        }))
        .expect("workspace fixture")
    }

    fn tab(id: &str, workspace_id: &str, label: &str, focused: bool) -> TabInfo {
        serde_json::from_value(json!({
            "tab_id": id,
            "workspace_id": workspace_id,
            "number": 1,
            "label": label,
            "focused": focused,
            "pane_count": 1,
            "agent_status": "unknown",
        }))
        .expect("tab fixture")
    }

    fn pane(id: &str, workspace_id: &str, tab_id: &str, focused: bool) -> PaneInfo {
        serde_json::from_value(json!({
            "pane_id": id,
            "terminal_id": format!("term_{id}"),
            "workspace_id": workspace_id,
            "tab_id": tab_id,
            "focused": focused,
            "revision": 0,
            "agent_status": "unknown",
            "scroll": {
                "offset_from_bottom": 0,
                "max_offset_from_bottom": 0,
                "viewport_rows": 24,
            },
        }))
        .expect("pane fixture")
    }

    fn envelope(data: EventData) -> EventEnvelope {
        EventEnvelope {
            event: match &data {
                EventData::WorkspaceCreated { .. } => {
                    crate::api::schema::EventKind::WorkspaceCreated
                }
                EventData::WorkspaceClosed { .. } => crate::api::schema::EventKind::WorkspaceClosed,
                EventData::WorkspaceFocused { .. } => {
                    crate::api::schema::EventKind::WorkspaceFocused
                }
                EventData::WorkspaceGitUpdated { .. } => {
                    crate::api::schema::EventKind::WorkspaceGitUpdated
                }
                EventData::TabCreated { .. } => crate::api::schema::EventKind::TabCreated,
                EventData::TabFocused { .. } => crate::api::schema::EventKind::TabFocused,
                EventData::TabMoved { .. } => crate::api::schema::EventKind::TabMoved,
                EventData::PaneCreated { .. } => crate::api::schema::EventKind::PaneCreated,
                EventData::PaneFocused { .. } => crate::api::schema::EventKind::PaneFocused,
                EventData::PaneMoved { .. } => crate::api::schema::EventKind::PaneMoved,
                _ => crate::api::schema::EventKind::WorkspaceUpdated,
            },
            data,
        }
    }

    fn seeded() -> SessionModel {
        let mut model = SessionModel::new();
        model.reset_to_snapshot(
            vec![
                workspace("w1", "alpha", true),
                workspace("w2", "beta", false),
            ],
            vec![
                tab("w1:t1", "w1", "1", true),
                tab("w1:t2", "w1", "2", false),
                tab("w2:t1", "w2", "1", true),
            ],
            vec![
                pane("w1:p1", "w1", "w1:t1", true),
                pane("w1:p2", "w1", "w1:t2", false),
                pane("w2:p1", "w2", "w2:t1", true),
            ],
            Vec::new(),
        );
        model
    }

    #[test]
    fn snapshot_populates_the_model() {
        let model = seeded();
        assert_eq!(model.workspaces().len(), 2);
        assert_eq!(model.tabs_of("w1").count(), 2);
        assert_eq!(model.panes_of("w1:t1").count(), 1);
        assert_eq!(
            model.focused_workspace().map(|ws| ws.label.as_str()),
            Some("alpha")
        );
    }

    #[test]
    fn remote_snapshot_and_event_text_is_sanitized_on_ingest() {
        let malicious = format!("label\x1b[2J\r\n{}", "x".repeat(10_000));
        let mut initial = workspace("w1", &malicious, true);
        initial.cwd = Some(malicious.clone());
        let mut model = SessionModel::new();
        model.reset_to_snapshot(vec![initial], Vec::new(), Vec::new(), Vec::new());

        let stored = model.workspace("w1").expect("workspace");
        assert!(!stored.label.contains('\x1b'));
        assert!(!stored.cwd.as_deref().unwrap_or_default().contains('\n'));
        assert_eq!(stored.label.chars().count(), 512);

        let updated = workspace(
            "w1",
            &format!("next\x1b]0;owned\x07{}", "y".repeat(10_000)),
            true,
        );
        assert_eq!(
            model.apply(&envelope(EventData::WorkspaceUpdated {
                workspace: updated
            })),
            Applied::Changed
        );
        let stored = model.workspace("w1").expect("updated workspace");
        assert!(!stored.label.contains('\x1b'));
        assert_eq!(stored.label.chars().count(), 512);
    }

    #[test]
    fn creating_a_workspace_appends_in_server_order() {
        let mut model = seeded();
        let applied = model.apply(&envelope(EventData::WorkspaceCreated {
            workspace: workspace("w3", "gamma", false),
        }));
        assert_eq!(applied, Applied::Changed);
        assert_eq!(
            model
                .workspaces()
                .iter()
                .map(|ws| ws.label.as_str())
                .collect::<Vec<_>>(),
            vec!["alpha", "beta", "gamma"]
        );
    }

    #[test]
    fn reapplying_an_identical_event_reports_no_change() {
        let mut model = seeded();
        let event = envelope(EventData::WorkspaceUpdated {
            workspace: workspace("w1", "alpha", true),
        });
        assert_eq!(model.apply(&event), Applied::Unchanged);
    }

    /// Focus is exclusive: a client that only set the new workspace would show
    /// two focused rows.
    #[test]
    fn focusing_a_workspace_unfocuses_the_previous_one() {
        let mut model = seeded();
        assert_eq!(
            model.apply(&envelope(EventData::WorkspaceFocused {
                workspace_id: "w2".into(),
            })),
            Applied::Changed
        );
        let focused: Vec<&str> = model
            .workspaces()
            .iter()
            .filter(|ws| ws.focused)
            .map(|ws| ws.workspace_id.as_str())
            .collect();
        assert_eq!(focused, vec!["w2"]);
    }

    /// The server does not emit a close for each child, so the client must
    /// cascade or it will render tabs belonging to a workspace that is gone.
    #[test]
    fn closing_a_workspace_takes_its_tabs_and_panes_with_it() {
        let mut model = seeded();
        assert_eq!(
            model.apply(&envelope(EventData::WorkspaceClosed {
                workspace_id: "w1".into(),
                workspace: None,
            })),
            Applied::Changed
        );
        assert_eq!(model.workspaces().len(), 1);
        assert_eq!(model.tabs().len(), 1, "w1's tabs must not survive it");
        assert_eq!(model.panes().len(), 1, "w1's panes must not survive it");
        assert!(model.tabs().iter().all(|tab| tab.workspace_id == "w2"));
    }

    #[test]
    fn reordering_one_workspaces_tabs_leaves_other_workspaces_alone() {
        let mut model = seeded();
        let reordered = vec![
            tab("w1:t2", "w1", "2", false),
            tab("w1:t1", "w1", "1", true),
        ];
        assert_eq!(
            model.apply(&envelope(EventData::TabMoved {
                tab_id: "w1:t2".into(),
                workspace_id: "w1".into(),
                insert_index: 0,
                tabs: reordered,
            })),
            Applied::Changed
        );
        assert_eq!(
            model
                .tabs_of("w1")
                .map(|t| t.tab_id.as_str())
                .collect::<Vec<_>>(),
            vec!["w1:t2", "w1:t1"]
        );
        assert_eq!(
            model
                .tabs_of("w2")
                .map(|t| t.tab_id.as_str())
                .collect::<Vec<_>>(),
            vec!["w2:t1"],
            "w2's tabs must be untouched"
        );
    }

    #[test]
    fn focusing_a_tab_updates_its_workspace_active_pointer() {
        let mut model = seeded();
        assert_eq!(
            model.apply(&envelope(EventData::TabFocused {
                tab_id: "w1:t2".into(),
                workspace_id: "w1".into(),
            })),
            Applied::Changed
        );
        assert_eq!(
            model.workspace("w1").map(|ws| ws.active_tab_id.as_str()),
            Some("w1:t2")
        );
        let focused: Vec<&str> = model
            .tabs_of("w1")
            .filter(|t| t.focused)
            .map(|t| t.tab_id.as_str())
            .collect();
        assert_eq!(focused, vec!["w1:t2"]);
    }

    /// Tab focus is per workspace: focusing a tab in w1 must not unfocus w2's
    /// tab, or switching back would show a workspace with no active tab.
    #[test]
    fn tab_focus_is_scoped_to_its_workspace() {
        let mut model = seeded();
        model.apply(&envelope(EventData::TabFocused {
            tab_id: "w1:t2".into(),
            workspace_id: "w1".into(),
        }));
        let w2_focused: Vec<&str> = model
            .tabs_of("w2")
            .filter(|t| t.focused)
            .map(|t| t.tab_id.as_str())
            .collect();
        assert_eq!(w2_focused, vec!["w2:t1"]);
    }

    /// A pane moving into a brand-new workspace must not be reaped by the
    /// same event's cleanup of the workspace it left.
    #[test]
    fn moving_a_pane_into_a_new_workspace_keeps_the_pane() {
        let mut model = seeded();
        let moved = pane("w3:p1", "w3", "w3:t1", true);
        assert_eq!(
            model.apply(&envelope(EventData::PaneMoved {
                previous_pane_id: "w1:p2".into(),
                previous_workspace_id: "w1".into(),
                previous_tab_id: "w1:t2".into(),
                pane: Box::new(moved),
                created_workspace: Some(workspace("w3", "delta", false)),
                created_tab: Some(tab("w3:t1", "w3", "1", true)),
                closed_workspace_id: None,
                closed_tab_id: Some("w1:t2".into()),
            })),
            Applied::Changed
        );

        assert!(
            model.workspace("w3").is_some(),
            "the new workspace must exist"
        );
        assert_eq!(
            model.panes_of("w3:t1").count(),
            1,
            "the moved pane must land"
        );
        assert!(
            !model.panes().iter().any(|p| p.pane_id == "w1:p2"),
            "the pane's previous identity must be gone"
        );
        assert!(
            !model.tabs().iter().any(|t| t.tab_id == "w1:t2"),
            "the emptied tab must be reaped"
        );
    }

    #[test]
    fn events_about_unknown_entities_are_ignored_not_invented() {
        let mut model = seeded();
        assert_eq!(
            model.apply(&envelope(EventData::TabFocused {
                tab_id: "nope:t9".into(),
                workspace_id: "nope".into(),
            })),
            Applied::Ignored
        );
        assert_eq!(model.tabs().len(), 3, "no phantom tab may appear");
    }

    #[test]
    fn git_updates_reach_the_model() {
        let mut model = seeded();
        let mut with_git = workspace("w1", "alpha", true);
        with_git.git = crate::api::schema::WorkspaceGitInfo::new(Some("main".into()), Some((2, 3)));
        assert_eq!(
            model.apply(&envelope(EventData::WorkspaceGitUpdated {
                workspace: with_git,
            })),
            Applied::Changed
        );
        let git = model
            .workspace("w1")
            .and_then(|ws| ws.git.as_ref())
            .expect("git block");
        assert_eq!(git.branch.as_deref(), Some("main"));
        assert_eq!((git.ahead, git.behind), (Some(2), Some(3)));
    }

    /// The documented recovery path: after a suspected gap, a fresh snapshot
    /// must fully replace the model rather than merge into it.
    #[test]
    fn resync_replaces_rather_than_merges() {
        let mut model = seeded();
        model.reset_to_snapshot(
            vec![workspace("w9", "only", true)],
            vec![],
            vec![],
            Vec::new(),
        );
        assert_eq!(model.workspaces().len(), 1);
        assert!(
            model.tabs().is_empty(),
            "stale tabs must not survive a resync"
        );
        assert!(
            model.panes().is_empty(),
            "stale panes must not survive a resync"
        );
    }
}
