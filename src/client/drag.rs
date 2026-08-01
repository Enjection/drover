//! Dragging sidebar rows, client-side.
//!
//! Where a drag started and where the pointer is now are pure presentation, so
//! they never reach a server — only the drop does, and only when it changes
//! something.
//!
//! Federation adds one rule the single-server case never needed: a row may be
//! reordered within its own server, but dragging it onto another server's
//! section is refused. That would mean moving a live workspace between
//! machines, which the plan defers as a different problem — fd passing is
//! same-host by construction. Refusing is better than appearing to work.

#![allow(dead_code)]

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DragSurface {
    WorkspaceReorder,
    TabReorder,
    WorkspaceListScrollbar,
    AgentPanelScrollbar,
    PaneSplit,
    PaneScrollbar,
    ReleaseNotesScrollbar,
    ProductAnnouncementScrollbar,
    KeybindHelpScrollbar,
    SidebarDivider,
    SidebarSectionDivider,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DragRoute {
    Client,
    Server(String),
    Excluded,
}

pub fn route_surface(surface: DragSurface, owner: &str) -> DragRoute {
    match surface {
        DragSurface::WorkspaceReorder | DragSurface::TabReorder | DragSurface::PaneSplit => {
            DragRoute::Server(owner.to_string())
        }
        DragSurface::WorkspaceListScrollbar
        | DragSurface::AgentPanelScrollbar
        | DragSurface::ReleaseNotesScrollbar
        | DragSurface::ProductAnnouncementScrollbar
        | DragSurface::KeybindHelpScrollbar
        | DragSurface::SidebarDivider
        | DragSurface::SidebarSectionDivider => DragRoute::Client,
        DragSurface::PaneScrollbar => DragRoute::Excluded,
    }
}

/// A drag in progress, or none.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum DragState {
    #[default]
    Idle,
    Dragging {
        kind: DraggedRowKind,
        /// Server whose row is being dragged.
        handle: String,
        /// Index within that server's rows.
        from: usize,
        /// Where the pointer currently is, if it is over a droppable row.
        over: Option<DropTarget>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DraggedRowKind {
    Workspace,
    Tab,
}

/// Where the pointer is hovering.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DropTarget {
    pub handle: String,
    pub index: usize,
}

/// What a release should do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DropOutcome {
    /// Nothing changed: dropped where it started, or outside any row.
    ///
    /// A no-op on the row it came from is deliberate rather than incidental. A
    /// drag that wanders and returns should leave things alone, and reordering
    /// an item onto its own position would otherwise be an invisible edit that
    /// still writes to a server.
    NoOp,
    /// Reorder within one server.
    Reorder {
        kind: DraggedRowKind,
        handle: String,
        from: usize,
        to: usize,
    },
    /// Refused: this would move a workspace between machines.
    CrossServerRefused {
        kind: DraggedRowKind,
        from: String,
        to: String,
    },
}

impl DragState {
    pub fn begin(kind: DraggedRowKind, handle: impl Into<String>, from: usize) -> Self {
        Self::Dragging {
            kind,
            handle: handle.into(),
            from,
            over: None,
        }
    }

    /// Updates where the pointer is. `None` means it is over nothing droppable.
    pub fn hover(&mut self, target: Option<DropTarget>) {
        if let Self::Dragging { over, .. } = self {
            *over = target;
        }
    }

    pub fn is_dragging(&self) -> bool {
        matches!(self, Self::Dragging { .. })
    }

    /// Abandons the drag, changing nothing.
    pub fn cancel(&mut self) {
        *self = Self::Idle;
    }

    /// Releases, returning what should happen and ending the drag.
    pub fn release(&mut self) -> DropOutcome {
        let outcome = match self {
            Self::Idle => DropOutcome::NoOp,
            Self::Dragging { over: None, .. } => DropOutcome::NoOp,
            Self::Dragging {
                kind,
                handle,
                from,
                over: Some(target),
            } => {
                if *handle != target.handle {
                    DropOutcome::CrossServerRefused {
                        kind: *kind,
                        from: handle.clone(),
                        to: target.handle.clone(),
                    }
                } else if *from == target.index {
                    DropOutcome::NoOp
                } else {
                    DropOutcome::Reorder {
                        kind: *kind,
                        handle: handle.clone(),
                        from: *from,
                        to: target.index,
                    }
                }
            }
        };
        *self = Self::Idle;
        outcome
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn target(handle: &str, index: usize) -> DropTarget {
        DropTarget {
            handle: handle.to_owned(),
            index,
        }
    }

    #[test]
    fn a_drag_reorders_within_its_own_server() {
        let mut drag = DragState::begin(DraggedRowKind::Workspace, "work", 0);
        drag.hover(Some(target("work", 2)));
        assert_eq!(
            drag.release(),
            DropOutcome::Reorder {
                kind: DraggedRowKind::Workspace,
                handle: "work".into(),
                from: 0,
                to: 2,
            }
        );
        assert!(!drag.is_dragging(), "releasing ends the drag");
    }

    /// Dropping where it started must change nothing, or a drag that wanders
    /// and returns would write an invisible edit to a server.
    #[test]
    fn dropping_on_its_own_position_does_nothing() {
        let mut drag = DragState::begin(DraggedRowKind::Workspace, "work", 1);
        drag.hover(Some(target("work", 1)));
        assert_eq!(drag.release(), DropOutcome::NoOp);
    }

    #[test]
    fn dropping_outside_any_row_does_nothing() {
        let mut drag = DragState::begin(DraggedRowKind::Workspace, "work", 1);
        drag.hover(Some(target("work", 3)));
        drag.hover(None);
        assert_eq!(drag.release(), DropOutcome::NoOp);
    }

    /// Moving a live workspace between machines is a different problem — fd
    /// passing is same-host by construction — so this is refused rather than
    /// silently appearing to work.
    #[test]
    fn dropping_onto_another_server_is_refused() {
        let mut drag = DragState::begin(DraggedRowKind::Workspace, "work", 0);
        drag.hover(Some(target("box3", 0)));
        assert_eq!(
            drag.release(),
            DropOutcome::CrossServerRefused {
                kind: DraggedRowKind::Workspace,
                from: "work".into(),
                to: "box3".into(),
            }
        );
    }

    /// Even landing on the same index number, a different server is still a
    /// cross-machine move — indices are per server and mean nothing across them.
    #[test]
    fn the_same_index_on_another_server_is_still_cross_server() {
        let mut drag = DragState::begin(DraggedRowKind::Workspace, "work", 2);
        drag.hover(Some(target("box3", 2)));
        assert!(matches!(
            drag.release(),
            DropOutcome::CrossServerRefused { .. }
        ));
    }

    #[test]
    fn cancelling_changes_nothing() {
        let mut drag = DragState::begin(DraggedRowKind::Workspace, "work", 0);
        drag.hover(Some(target("work", 3)));
        drag.cancel();
        assert!(!drag.is_dragging());
        assert_eq!(drag.release(), DropOutcome::NoOp);
    }

    #[test]
    fn releasing_without_a_drag_does_nothing() {
        let mut drag = DragState::default();
        assert_eq!(drag.release(), DropOutcome::NoOp);
    }

    /// Hovering is pure presentation and must not be mistaken for a decision:
    /// only release produces an outcome.
    #[test]
    fn hovering_alone_decides_nothing() {
        let mut drag = DragState::begin(DraggedRowKind::Workspace, "work", 0);
        for index in 0..5 {
            drag.hover(Some(target("work", index)));
            assert!(drag.is_dragging(), "hovering must not end the drag");
        }
        assert_eq!(
            drag.release(),
            DropOutcome::Reorder {
                kind: DraggedRowKind::Workspace,
                handle: "work".into(),
                from: 0,
                to: 4,
            },
            "only the last hover matters"
        );
    }

    #[test]
    fn a_tab_drop_onto_another_server_is_refused_too() {
        let mut drag = DragState::begin(DraggedRowKind::Tab, "work", 0);
        drag.hover(Some(target("box3", 1)));
        assert_eq!(
            drag.release(),
            DropOutcome::CrossServerRefused {
                kind: DraggedRowKind::Tab,
                from: "work".into(),
                to: "box3".into(),
            }
        );
    }

    #[test]
    fn ten_supported_drag_surfaces_route_for_local_and_remote_owners() {
        let surfaces = [
            DragSurface::WorkspaceReorder,
            DragSurface::TabReorder,
            DragSurface::WorkspaceListScrollbar,
            DragSurface::AgentPanelScrollbar,
            DragSurface::PaneSplit,
            DragSurface::ReleaseNotesScrollbar,
            DragSurface::ProductAnnouncementScrollbar,
            DragSurface::KeybindHelpScrollbar,
            DragSurface::SidebarDivider,
            DragSurface::SidebarSectionDivider,
        ];
        for handle in ["local", "remote"] {
            for surface in surfaces {
                let route = route_surface(surface, handle);
                match surface {
                    DragSurface::WorkspaceReorder
                    | DragSurface::TabReorder
                    | DragSurface::PaneSplit => {
                        assert_eq!(route, DragRoute::Server(handle.to_string()))
                    }
                    _ => assert_eq!(route, DragRoute::Client),
                }
            }
        }
    }

    #[test]
    fn pane_scrollbar_is_the_single_pinned_exclusion() {
        for handle in ["local", "remote"] {
            assert_eq!(
                route_surface(DragSurface::PaneScrollbar, handle),
                DragRoute::Excluded
            );
        }
    }
}
