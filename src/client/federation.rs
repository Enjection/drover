//! Several servers behind one client.
//!
//! Each server keeps its own [`SessionModel`]; this layer only decides who owns
//! what and how ids stay distinct. Servers number their workspaces, tabs and
//! panes independently, so `w1:t1:p1` from two machines is two different panes
//! with the same name. Ids are therefore qualified by a client-side handle
//! (`work/w1:t1:p1`) and stripped again before crossing that server's wire —
//! the server must never see a name it did not issue.
//!
//! A section that has lost its server stays in the list rather than
//! disappearing: the workspaces still exist, the client just cannot reach them,
//! and silently dropping them would look like data loss.

#![allow(dead_code)]

use super::session_model::SessionModel;
use crate::api::schema::WorkspaceInfo;

/// Separates a server handle from a server-local id.
///
/// `/` is chosen because herdr's own ids never contain it: they are built from
/// `PUBLIC_ID_ALPHABET` (`123456789ABCDEFGHJKMNPQRSTVWXYZ0`) joined with `:`.
/// That makes qualifying unambiguous and reversible, and
/// `id_alphabet_cannot_collide_with_the_separator` fails if the alphabet ever
/// gains a character that would break it.
pub const HANDLE_SEPARATOR: char = '/';

/// Whether a federated section can currently be reached.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServerHealth {
    Connected,
    /// The connection dropped. The section stays visible so the user can see
    /// what is unreachable rather than watching rows vanish.
    Lost {
        reason: Option<String>,
    },
}

impl ServerHealth {
    pub fn is_connected(&self) -> bool {
        matches!(self, ServerHealth::Connected)
    }
}

/// One server's place in the federation.
#[derive(Debug, Clone, PartialEq)]
pub struct FederatedServer {
    pub handle: String,
    pub model: SessionModel,
    pub health: ServerHealth,
}

/// Every server a client is federating, in the order they are drawn.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct FederatedModel {
    servers: Vec<FederatedServer>,
}

/// Why a handle was refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HandleError {
    Empty,
    /// Contains the separator, which would make qualified ids ambiguous.
    ContainsSeparator,
    Duplicate,
}

impl FederatedModel {
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds a server. Handles must be unique and free of the separator, or
    /// qualified ids could not be split back apart reliably.
    pub fn add_server(&mut self, handle: impl Into<String>) -> Result<(), HandleError> {
        let handle = handle.into();
        if handle.is_empty() {
            return Err(HandleError::Empty);
        }
        if handle.contains(HANDLE_SEPARATOR) {
            return Err(HandleError::ContainsSeparator);
        }
        if self.servers.iter().any(|server| server.handle == handle) {
            return Err(HandleError::Duplicate);
        }
        self.servers.push(FederatedServer {
            handle,
            model: SessionModel::new(),
            health: ServerHealth::Connected,
        });
        Ok(())
    }

    pub fn servers(&self) -> &[FederatedServer] {
        &self.servers
    }

    pub fn server(&self, handle: &str) -> Option<&FederatedServer> {
        self.servers.iter().find(|server| server.handle == handle)
    }

    pub fn server_mut(&mut self, handle: &str) -> Option<&mut FederatedServer> {
        self.servers
            .iter_mut()
            .find(|server| server.handle == handle)
    }

    /// Marks a server unreachable without discarding what it last reported.
    ///
    /// Keeping the model means reconnecting can diff against it, and the user
    /// keeps seeing which workspaces exist on the machine that went away.
    pub fn mark_lost(&mut self, handle: &str, reason: Option<String>) -> bool {
        match self.server_mut(handle) {
            Some(server) => {
                server.health = ServerHealth::Lost { reason };
                true
            }
            None => false,
        }
    }

    pub fn mark_connected(&mut self, handle: &str) -> bool {
        match self.server_mut(handle) {
            Some(server) => {
                server.health = ServerHealth::Connected;
                true
            }
            None => false,
        }
    }

    /// Every workspace across every server, qualified, in draw order.
    ///
    /// Includes lost servers: their workspaces are unreachable, not gone.
    pub fn workspaces(&self) -> Vec<(String, &WorkspaceInfo)> {
        self.servers
            .iter()
            .flat_map(|server| {
                server
                    .model
                    .workspaces()
                    .iter()
                    .map(move |ws| (qualify(&server.handle, &ws.workspace_id), ws))
            })
            .collect()
    }

    /// Resolves a qualified id to the server that owns it and its local form.
    ///
    /// This is the step that must happen before anything crosses a wire: the
    /// server never sees the handle, because it never issued it.
    pub fn route<'a>(&'a self, qualified: &'a str) -> Option<(&'a FederatedServer, &'a str)> {
        let (handle, local) = split(qualified)?;
        let server = self.server(handle)?;
        Some((server, local))
    }
}

/// Prefixes a server-local id with its handle.
pub fn qualify(handle: &str, local_id: &str) -> String {
    format!("{handle}{HANDLE_SEPARATOR}{local_id}")
}

/// Splits a qualified id back into handle and server-local id.
///
/// Splits on the *first* separator: handles cannot contain one, but this leaves
/// the local id untouched even if a future id form ever did.
pub fn split(qualified: &str) -> Option<(&str, &str)> {
    let (handle, local) = qualified.split_once(HANDLE_SEPARATOR)?;
    if handle.is_empty() || local.is_empty() {
        return None;
    }
    Some((handle, local))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn workspace(id: &str, label: &str) -> WorkspaceInfo {
        serde_json::from_value(json!({
            "workspace_id": id,
            "number": 1,
            "label": label,
            "focused": true,
            "pane_count": 1,
            "tab_count": 1,
            "active_tab_id": format!("{id}:t1"),
            "agent_status": "unknown",
        }))
        .expect("workspace fixture")
    }

    fn two_servers_with_colliding_ids() -> FederatedModel {
        let mut federation = FederatedModel::new();
        federation.add_server("work").expect("handle is valid");
        federation.add_server("box3").expect("handle is valid");
        federation
            .server_mut("work")
            .expect("just added")
            .model
            .reset_to_snapshot(vec![workspace("w1", "api")], Vec::new(), Vec::new());
        federation
            .server_mut("box3")
            .expect("just added")
            .model
            .reset_to_snapshot(vec![workspace("w1", "infra")], Vec::new(), Vec::new());
        federation
    }

    /// Criterion 13. Two servers both call their first workspace `w1`; the
    /// client must keep them apart.
    #[test]
    fn colliding_ids_from_two_servers_stay_distinct() {
        let federation = two_servers_with_colliding_ids();
        let workspaces = federation.workspaces();
        let ids: Vec<&str> = workspaces.iter().map(|(id, _)| id.as_str()).collect();
        assert_eq!(ids, vec!["work/w1", "box3/w1"]);

        let labels: Vec<&str> = workspaces.iter().map(|(_, ws)| ws.label.as_str()).collect();
        assert_eq!(
            labels,
            vec!["api", "infra"],
            "each id names its own workspace"
        );
    }

    /// The other half of criterion 13: an action on a qualified id must reach
    /// the server that owns it, carrying the name that server issued.
    #[test]
    fn a_qualified_id_routes_to_its_own_server_in_local_form() {
        let federation = two_servers_with_colliding_ids();

        let (server, local) = federation.route("box3/w1:t1:p1").expect("routes");
        assert_eq!(server.handle, "box3");
        assert_eq!(
            local, "w1:t1:p1",
            "the server must receive the id it issued, without the handle"
        );

        let (server, local) = federation.route("work/w1:t1:p1").expect("routes");
        assert_eq!(server.handle, "work");
        assert_eq!(local, "w1:t1:p1");
    }

    /// Federation's id scheme rests on herdr ids never containing the
    /// separator. If that stops being true, qualified ids silently become
    /// ambiguous, so fail here rather than in routing.
    #[test]
    fn id_alphabet_cannot_collide_with_the_separator() {
        let alphabet = crate::workspace::public_id_alphabet();
        assert!(
            !alphabet.contains(&(HANDLE_SEPARATOR as u8)),
            "id alphabet must not contain the federation separator"
        );
        for value in [1usize, 31, 32, 33, 1024, 99_999] {
            let encoded = crate::workspace::encode_public_number(value);
            assert!(
                !encoded.contains(HANDLE_SEPARATOR),
                "encoded id {encoded:?} contains the separator"
            );
        }
    }

    #[test]
    fn qualifying_and_splitting_round_trip() {
        let qualified = qualify("work", "w1:t1:p1");
        assert_eq!(qualified, "work/w1:t1:p1");
        assert_eq!(split(&qualified), Some(("work", "w1:t1:p1")));
    }

    #[test]
    fn an_unqualified_or_malformed_id_does_not_route() {
        let federation = two_servers_with_colliding_ids();
        assert_eq!(split("w1:t1:p1"), None, "no handle");
        assert_eq!(split("/w1"), None, "empty handle");
        assert_eq!(split("work/"), None, "empty local id");
        assert!(federation.route("nowhere/w1").is_none(), "unknown handle");
    }

    /// A handle containing the separator would make qualified ids ambiguous, so
    /// it is refused at the door rather than producing ids that cannot be split.
    #[test]
    fn handles_that_would_break_splitting_are_refused() {
        let mut federation = FederatedModel::new();
        assert_eq!(federation.add_server(""), Err(HandleError::Empty));
        assert_eq!(
            federation.add_server("a/b"),
            Err(HandleError::ContainsSeparator)
        );
        federation.add_server("work").expect("valid");
        assert_eq!(federation.add_server("work"), Err(HandleError::Duplicate));
    }

    /// Criterion 14. Losing one server must not remove its workspaces or
    /// disturb the others.
    #[test]
    fn losing_a_server_keeps_its_rows_and_leaves_the_others_alone() {
        let mut federation = two_servers_with_colliding_ids();
        assert!(federation.mark_lost("work", Some("connection reset".into())));

        assert_eq!(
            federation.workspaces().len(),
            2,
            "a lost server's workspaces are unreachable, not gone"
        );
        assert_eq!(
            federation.server("work").map(|s| s.health.clone()),
            Some(ServerHealth::Lost {
                reason: Some("connection reset".into())
            })
        );
        assert!(
            federation
                .server("box3")
                .expect("still there")
                .health
                .is_connected(),
            "the surviving server stays interactive"
        );
    }

    /// Reconnecting restores the section without the client restarting, and
    /// without having thrown away what the server last reported.
    #[test]
    fn a_lost_server_can_come_back() {
        let mut federation = two_servers_with_colliding_ids();
        federation.mark_lost("work", None);
        assert!(federation.mark_connected("work"));
        assert!(federation
            .server("work")
            .expect("still there")
            .health
            .is_connected());
        assert_eq!(
            federation
                .server("work")
                .expect("still there")
                .model
                .workspaces()
                .len(),
            1,
            "its model survived the outage, so reconnect can diff against it"
        );
    }

    #[test]
    fn marking_an_unknown_server_reports_failure() {
        let mut federation = FederatedModel::new();
        assert!(!federation.mark_lost("nowhere", None));
        assert!(!federation.mark_connected("nowhere"));
    }
}
