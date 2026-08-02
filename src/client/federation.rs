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

use super::session_model::SessionModel;
#[cfg(test)]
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

/// How a federated server is reached.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum ServerLocation {
    /// A server on this machine.
    #[default]
    Local,
    /// A socket the user pointed at directly, already listening.
    Socket(String),
    /// Reached over SSH, carrying the destination as the user wrote it.
    Ssh(String),
}

/// Where a federated server is and which session it runs.
///
/// Carried so the sidebar can say it. A section headed only by a handle looks
/// identical whether it is this laptop or a machine three timezones away, and
/// the whole point of federating is that those are different.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ServerOrigin {
    /// The session's name, or `None` for the default session.
    pub session: Option<String>,
    pub location: ServerLocation,
}

impl ServerOrigin {
    pub fn local(session: Option<String>) -> Self {
        Self {
            session,
            location: ServerLocation::Local,
        }
    }

    pub fn ssh(target: impl Into<String>, session: Option<String>) -> Self {
        Self {
            session,
            location: ServerLocation::Ssh(target.into()),
        }
    }

    pub fn socket(path: impl Into<String>) -> Self {
        Self {
            session: None,
            location: ServerLocation::Socket(path.into()),
        }
    }

    /// Ways to say the location, longest first, for a renderer to pick from.
    ///
    /// A sidebar is narrow and `ssh://user@host` rarely fits beside a name, so
    /// rather than truncating — which would cut the host, the one part that
    /// says *which machine* — the label gives up whole pieces in order of how
    /// little they identify: the scheme first, then the user, leaving the host.
    #[cfg(test)]
    pub fn location_labels(&self) -> Vec<String> {
        match &self.location {
            ServerLocation::Local => vec!["local".to_string()],
            ServerLocation::Socket(path) => {
                let mut labels = vec![path.clone()];
                if let Some(name) = std::path::Path::new(path)
                    .file_name()
                    .and_then(|name| name.to_str())
                {
                    labels.push(name.to_string());
                }
                labels
            }
            ServerLocation::Ssh(target) => {
                let mut labels = vec![format!("ssh://{target}"), target.clone()];
                if let Some((_, host)) = target.split_once('@') {
                    labels.push(host.to_string());
                }
                labels
            }
        }
    }

    /// Every way to describe this origin, longest first.
    #[cfg(test)]
    pub fn labels(&self, handle: &str) -> Vec<String> {
        let named = match self.session.as_deref() {
            Some(session) if session != handle => Some(session.to_string()),
            _ => None,
        };
        self.location_labels()
            .into_iter()
            .flat_map(|location| match &named {
                Some(session) => vec![format!("{session} · {location}"), location],
                None => vec![location],
            })
            .collect()
    }
}

/// One server's place in the federation.
#[derive(Debug, Clone, PartialEq)]
pub struct FederatedServer {
    pub handle: String,
    pub model: SessionModel,
    pub health: ServerHealth,
    pub origin: ServerOrigin,
    /// A server-owned modal is waiting while another server has focus.
    pub modal_attention: bool,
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
        self.add_server_from(handle, ServerOrigin::default())
    }

    /// Adds a server, recording where it is.
    pub fn add_server_from(
        &mut self,
        handle: impl Into<String>,
        origin: ServerOrigin,
    ) -> Result<(), HandleError> {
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
            origin,
            modal_attention: false,
        });
        Ok(())
    }

    /// Removes a server, for a client that has stopped showing it.
    ///
    /// Nothing is sent anywhere: no server was ever told it was in someone's
    /// sidebar, so none needs telling that it no longer is.
    pub fn remove_server(&mut self, handle: &str) -> bool {
        let before = self.servers.len();
        self.servers.retain(|server| server.handle != handle);
        self.servers.len() != before
    }

    pub fn servers(&self) -> &[FederatedServer] {
        &self.servers
    }

    pub fn servers_mut(&mut self) -> &mut [FederatedServer] {
        &mut self.servers
    }

    #[cfg(test)]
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

    /// Marks a server reachable again after it came back.
    ///
    /// Its model is left alone: the caller re-snapshots over the top, and
    /// keeping the old rows until then means the sidebar does not blink empty
    /// during a restart.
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
    #[cfg(test)]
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
    #[cfg(test)]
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
            .reset_to_snapshot(
                vec![workspace("w1", "api")],
                Vec::new(),
                Vec::new(),
                Vec::new(),
            );
        federation
            .server_mut("box3")
            .expect("just added")
            .model
            .reset_to_snapshot(
                vec![workspace("w1", "infra")],
                Vec::new(),
                Vec::new(),
                Vec::new(),
            );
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
