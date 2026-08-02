//! Driving several server connections at once.
//!
//! This is where the federation pieces meet: [`FederatedModel`] owns who exists
//! and what they last reported, [`ConnectionInbox`] bounds each connection,
//! [`GlobalArbiter`] decides who may touch the things there is only one of, and
//! [`GraphicsIdMap`] keeps images from displacing each other.
//!
//! Deliberately I/O-free. Bytes arrive via [`FederatedClient::deliver`] and
//! decisions leave as [`Effect`]s, so the servicing policy — fairness,
//! arbitration, teardown ordering — is testable without sockets, threads or
//! timing. Wiring it to real transports is a separate concern with a separate
//! set of failure modes.

use std::collections::HashMap;

use super::arbitration::{ClipboardPolicy, GlobalArbiter, IgnoreReason, Verdict};
use super::federation::{FederatedModel, HandleError};
use super::graphics_ids::{remap_graphics_ids, GraphicsIdMap};
use super::inbox::ConnectionInbox;
use crate::protocol::ServerMessage;

/// Something the client should do as a result of servicing connections.
#[derive(Debug, Clone, PartialEq)]
pub enum Effect {
    /// Draw this, attributed to the server it came from.
    Render {
        handle: String,
        message: ServerMessage,
    },
    /// Apply a global — the sender owns it.
    Global {
        handle: String,
        message: ServerMessage,
    },
    /// A global was refused. Surfaced rather than swallowed so a refused
    /// clipboard write is explainable instead of just not happening.
    Refused {
        handle: String,
        reason: IgnoreReason,
    },
    /// Delete these client-side Kitty image ids from the terminal.
    DeleteGraphics(Vec<u32>),
    /// A server became unreachable.
    ServerLost {
        handle: String,
        reason: Option<String>,
    },
    /// A per-server modal fact. Focus decides whether it opens now or becomes
    /// attention on that server's tree row.
    ConfigDiagnostic {
        handle: String,
        diagnostic: Option<String>,
        focused: bool,
    },
}

/// Several servers behind one client.
#[derive(Debug)]
pub struct FederatedClient {
    federation: FederatedModel,
    inboxes: HashMap<String, ConnectionInbox>,
    arbiter: GlobalArbiter,
    graphics: GraphicsIdMap,
    /// Where the next round of servicing starts, so no connection is
    /// permanently first in line.
    cursor: usize,
    control_limit: usize,
}

impl FederatedClient {
    pub fn new(clipboard_policy: ClipboardPolicy, control_limit: usize) -> Self {
        Self {
            federation: FederatedModel::new(),
            inboxes: HashMap::new(),
            arbiter: GlobalArbiter::new(clipboard_policy),
            graphics: GraphicsIdMap::new(),
            cursor: 0,
            control_limit,
        }
    }

    pub fn add_server(&mut self, handle: impl Into<String>) -> Result<(), HandleError> {
        let handle = handle.into();
        self.federation.add_server(handle.clone())?;
        self.inboxes
            .insert(handle, ConnectionInbox::new(self.control_limit));
        Ok(())
    }

    /// Admits a server whether or not this client has met it before.
    ///
    /// The retry path cannot tell the two apart: a connection added from the
    /// sidebar is new here but already known to the chrome that scheduled the
    /// retry. [`Self::add_server`] refuses a handle it has, and
    /// [`Self::readmit_server`] refuses one it does not, so calling either
    /// alone leaves one of the two cases retrying forever.
    pub fn admit_server(&mut self, handle: &str) -> Result<(), HandleError> {
        if self.readmit_server(handle) {
            return Ok(());
        }
        self.add_server(handle.to_owned())
    }

    /// Takes a server back after it has been away.
    ///
    /// The inbox is replaced rather than reused. It holds the baseline a delta
    /// stream is described against, and the frame that baseline came from
    /// belongs to a connection that is gone; the new one starts by sending a
    /// whole frame of its own. Keeping the old one risks applying the new
    /// server's changes to the dead one's picture.
    ///
    /// Returns false for a handle this client does not know.
    pub fn readmit_server(&mut self, handle: &str) -> bool {
        if !self.federation.mark_connected(handle) {
            return false;
        }
        self.inboxes
            .insert(handle.to_owned(), ConnectionInbox::new(self.control_limit));
        true
    }

    pub fn focus(&mut self, handle: &str) {
        self.arbiter.focus(handle);
    }

    #[cfg(test)]
    pub fn federation(&self) -> &FederatedModel {
        &self.federation
    }

    pub fn focused(&self) -> Option<&str> {
        self.arbiter.focused()
    }

    /// Queues a message that arrived from one server.
    ///
    /// Unknown handles are dropped rather than trusted: a connection the client
    /// does not know about has no business affecting its state.
    pub fn deliver(&mut self, handle: &str, message: ServerMessage) -> bool {
        let message = super::trust::sanitize_server_message(message);
        match self.inboxes.get_mut(handle) {
            Some(inbox) => {
                if !inbox.accept(message) {
                    // Nothing is drawn and nothing is queued. The connection
                    // stays up: the server sends a whole frame on its next
                    // repaint and the stream resumes from there.
                    tracing::warn!(
                        %handle,
                        "dropped a frame delta that did not fit this client's picture"
                    );
                }
                true
            }
            None => false,
        }
    }

    /// Services every connection once, in rotating order.
    ///
    /// One message per connection per round, starting from a moving cursor, so
    /// a server with a deep queue cannot starve the others — round-robin rather
    /// than drain-each-in-turn.
    pub fn pump(&mut self) -> Vec<Effect> {
        let mut handles: Vec<String> = self.inboxes.keys().cloned().collect();
        handles.sort();
        if handles.is_empty() {
            return Vec::new();
        }
        let start = self.cursor % handles.len();
        self.cursor = self.cursor.wrapping_add(1);

        let mut effects = Vec::new();
        for offset in 0..handles.len() {
            let handle = &handles[(start + offset) % handles.len()];
            let Some(message) = self.inboxes.get_mut(handle).and_then(ConnectionInbox::next) else {
                continue;
            };
            effects.extend(self.dispatch(handle, message));
        }
        effects
    }

    fn dispatch(&mut self, handle: &str, message: ServerMessage) -> Vec<Effect> {
        let message = match message {
            ServerMessage::ServerShutdown { reason } => return self.lose_server(handle, reason),
            ServerMessage::ConfigDiagnostic { diagnostic } => {
                return vec![Effect::ConfigDiagnostic {
                    handle: handle.to_owned(),
                    diagnostic,
                    focused: self.arbiter.focused() == Some(handle),
                }];
            }
            message => message,
        };
        match self.arbiter.arbitrate(handle, &message) {
            Verdict::Ignore(reason) => vec![Effect::Refused {
                handle: handle.to_owned(),
                reason,
            }],
            Verdict::Apply => match message {
                // Image ids are rewritten before they reach the terminal, so
                // two servers' images coexist instead of overwriting.
                ServerMessage::Graphics { bytes } => {
                    let bytes = remap_graphics_ids(&bytes, handle, &mut self.graphics);
                    vec![Effect::Render {
                        handle: handle.to_owned(),
                        message: ServerMessage::Graphics { bytes },
                    }]
                }
                message if is_global(&message) => vec![Effect::Global {
                    handle: handle.to_owned(),
                    message,
                }],
                message => vec![Effect::Render {
                    handle: handle.to_owned(),
                    message,
                }],
            },
        }
    }

    /// Marks a server unreachable and cleans up only what it owned.
    ///
    /// Its model is kept — the workspaces still exist on that machine — but its
    /// images are deleted, because they are occupying ids in a terminal the
    /// other servers are still using.
    pub fn lose_server(&mut self, handle: &str, reason: Option<String>) -> Vec<Effect> {
        if !self.federation.mark_lost(handle, reason.clone()) {
            return Vec::new();
        }
        let mut effects = vec![Effect::ServerLost {
            handle: handle.to_owned(),
            reason,
        }];
        let doomed = self.graphics.forget_server(handle);
        if !doomed.is_empty() {
            effects.push(Effect::DeleteGraphics(doomed));
        }
        effects
    }
}

fn is_global(message: &ServerMessage) -> bool {
    matches!(
        message,
        ServerMessage::Clipboard { .. }
            | ServerMessage::WindowTitle { .. }
            | ServerMessage::MouseCapture { .. }
            | ServerMessage::KittyKeyboardReportAll { .. }
            | ServerMessage::PrefixInputSource { .. }
    )
}

#[cfg(test)]
mod tests {

    /// The bug this exists to stop: a connection added from the sidebar is new
    /// to the wire client but already known to the chrome that schedules the
    /// retry, so the retry path reached for `readmit_server`, which refuses a
    /// handle it has never seen. The server started, drew nothing, and was
    /// retried forever.
    #[test]
    fn a_server_can_be_admitted_whether_or_not_it_has_been_seen() {
        let mut client = FederatedClient::new(ClipboardPolicy::FocusedServerOnly, 8);

        assert!(
            !client.readmit_server("fresh"),
            "readmit alone cannot take a handle it has never met"
        );
        client.admit_server("fresh").expect("so admit adds it");
        assert_eq!(client.federation().servers().len(), 1);

        client.lose_server("fresh", Some("gone".into()));
        client.admit_server("fresh").expect("and revives it later");
        assert!(
            client.federation().servers()[0].health.is_connected(),
            "the same call has to serve both cases"
        );
        assert_eq!(
            client.federation().servers().len(),
            1,
            "reviving must not add a second copy"
        );
    }

    /// A restart must be recoverable. Losing a server keeps it in the model so
    /// its rows stay visible; taking it back has to be possible from there, or
    /// the only way back is relaunching the client.
    #[test]
    fn a_lost_server_can_be_taken_back() {
        let mut client = FederatedClient::new(ClipboardPolicy::FocusedServerOnly, 8);
        client.add_server("box").expect("added");
        client.lose_server("box", Some("gone".into()));
        assert!(!client.federation().servers()[0].health.is_connected());

        assert!(client.readmit_server("box"), "a known server comes back");
        assert!(
            client.federation().servers()[0].health.is_connected(),
            "and is reachable again"
        );
    }

    /// The inbox carries the baseline a delta stream is described against, and
    /// that baseline belongs to the connection that died. Applying the new
    /// server's changes to the dead one's picture would draw a frame that
    /// never existed on either.
    #[test]
    fn taking_a_server_back_starts_its_stream_over() {
        use crate::protocol::{CellData, CellPatch, CursorState, FrameData, FrameDelta};

        fn cell(symbol: &str) -> CellData {
            CellData {
                symbol: symbol.to_owned(),
                fg: 0,
                bg: 0,
                modifier: 0,
                skip: false,
                hyperlink: None,
            }
        }

        let mut client = FederatedClient::new(ClipboardPolicy::FocusedServerOnly, 8);
        client.add_server("box").expect("added");
        client.deliver(
            "box",
            ServerMessage::Frame(FrameData {
                cells: vec![cell("a"); 4],
                width: 2,
                height: 2,
                cursor: Some(CursorState {
                    x: 0,
                    y: 0,
                    visible: true,
                    shape: 0,
                }),
                hyperlinks: Vec::new(),
                graphics: Vec::new(),
            }),
        );
        let _ = client.pump();

        client.lose_server("box", None);
        assert!(client.readmit_server("box"));

        // A delta from the old stream must no longer land on anything.
        client.deliver(
            "box",
            ServerMessage::FrameDelta(FrameDelta {
                width: 2,
                height: 2,
                scroll: 0,
                cells: vec![CellPatch {
                    x: 0,
                    y: 0,
                    cell: cell("Z"),
                }],
                cursor: None,
                hyperlinks: Vec::new(),
                graphics: Vec::new(),
            }),
        );
        assert!(
            client.pump().is_empty(),
            "the old baseline is gone, so the stale delta draws nothing"
        );
    }

    /// A handle nobody added is not a server that went away.
    #[test]
    fn an_unknown_server_cannot_be_taken_back() {
        let mut client = FederatedClient::new(ClipboardPolicy::FocusedServerOnly, 8);
        assert!(!client.readmit_server("never-existed"));
    }
    use super::*;
    use crate::client::federation::ServerHealth;
    use crate::protocol::FrameData;

    fn frame(width: u16) -> ServerMessage {
        ServerMessage::Frame(FrameData {
            cells: Vec::new(),
            width,
            height: 0,
            cursor: None,
            hyperlinks: Vec::new(),
            graphics: Vec::new(),
        })
    }

    fn client() -> FederatedClient {
        let mut client = FederatedClient::new(ClipboardPolicy::FocusedServerOnly, 8);
        client.add_server("work").expect("valid handle");
        client.add_server("box3").expect("valid handle");
        client.focus("work");
        client
    }

    fn rendered(effects: &[Effect]) -> Vec<&str> {
        effects
            .iter()
            .filter_map(|effect| match effect {
                Effect::Render { handle, .. } => Some(handle.as_str()),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn both_servers_are_serviced_in_one_round() {
        let mut client = client();
        client.deliver("work", frame(1));
        client.deliver("box3", frame(1));
        let effects = client.pump();
        let mut handles = rendered(&effects);
        handles.sort();
        assert_eq!(handles, vec!["box3", "work"]);
    }

    /// The point of the rotating cursor: a deep queue on one server must not
    /// make it permanently first, or its work would always land sooner.
    #[test]
    fn servicing_order_rotates_between_rounds() {
        let mut client = client();
        let mut firsts = Vec::new();
        for _ in 0..4 {
            client.deliver("work", frame(1));
            client.deliver("box3", frame(1));
            let effects = client.pump();
            firsts.push(rendered(&effects)[0].to_owned());
        }
        assert!(
            firsts.iter().any(|h| h == "work") && firsts.iter().any(|h| h == "box3"),
            "both servers must get to go first: {firsts:?}"
        );
    }

    /// A flooding server gets one message per round like everyone else.
    #[test]
    fn a_server_with_a_backlog_cannot_starve_another() {
        let mut client = client();
        for index in 0..50 {
            client.deliver(
                "work",
                ServerMessage::Notify {
                    kind: crate::protocol::NotifyKind::Toast,
                    message: format!("n{index}"),
                    body: None,
                },
            );
        }
        client.deliver("box3", frame(1));

        let effects = client.pump();
        assert!(
            rendered(&effects).contains(&"box3"),
            "the quiet server is serviced in the same round as the noisy one"
        );
    }

    #[test]
    fn the_focused_server_owns_the_globals() {
        let mut client = client();
        client.deliver(
            "work",
            ServerMessage::WindowTitle {
                title: Some("mine".into()),
            },
        );
        let effects = client.pump();
        assert!(matches!(effects.as_slice(), [Effect::Global { handle, .. }] if handle == "work"));
    }

    #[test]
    fn two_diagnostics_keep_one_modal_and_one_attention_fact() {
        let mut client = client();
        client.deliver(
            "work",
            ServerMessage::ConfigDiagnostic {
                diagnostic: Some("focused warning".into()),
            },
        );
        client.deliver(
            "box3",
            ServerMessage::ConfigDiagnostic {
                diagnostic: Some("background warning".into()),
            },
        );

        let effects = client.pump();
        assert!(effects.iter().any(|effect| matches!(
            effect,
            Effect::ConfigDiagnostic {
                handle,
                diagnostic: Some(diagnostic),
                focused: true,
            } if handle == "work" && diagnostic == "focused warning"
        )));
        assert!(effects.iter().any(|effect| matches!(
            effect,
            Effect::ConfigDiagnostic {
                handle,
                diagnostic: Some(diagnostic),
                focused: false,
            } if handle == "box3" && diagnostic == "background warning"
        )));
    }

    /// A refused global is reported, not silently dropped, so a clipboard write
    /// that did not happen can be explained.
    #[test]
    fn an_unfocused_clipboard_write_is_refused_and_reported() {
        let mut client = client();
        client.deliver(
            "box3",
            ServerMessage::Clipboard {
                data: "c2VjcmV0".into(),
            },
        );
        let effects = client.pump();
        assert_eq!(
            effects,
            vec![Effect::Refused {
                handle: "box3".into(),
                reason: IgnoreReason::ClipboardFromUnfocusedServer,
            }]
        );
    }

    /// Two servers sending the same image id must not overwrite each other by
    /// the time the bytes reach the terminal.
    #[test]
    fn graphics_from_two_servers_are_remapped_apart() {
        let mut client = client();
        let bytes = b"\x1b_Ga=T,i=7;payload\x1b\\".to_vec();
        client.deliver(
            "work",
            ServerMessage::Graphics {
                bytes: bytes.clone(),
            },
        );
        client.deliver("box3", ServerMessage::Graphics { bytes });

        let effects = client.pump();
        let payloads: Vec<Vec<u8>> = effects
            .iter()
            .filter_map(|effect| match effect {
                Effect::Render {
                    message: ServerMessage::Graphics { bytes },
                    ..
                } => Some(bytes.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(payloads.len(), 2);
        assert_ne!(
            payloads[0], payloads[1],
            "both servers said i=7; the client must have made them differ"
        );
    }

    /// Criterion 14 end to end: losing one server keeps its workspaces, frees
    /// only its images, and leaves the other interactive.
    #[test]
    fn losing_a_server_cleans_up_only_what_it_owned() {
        let mut client = client();
        let bytes = b"\x1b_Ga=T,i=7;payload\x1b\\".to_vec();
        client.deliver(
            "work",
            ServerMessage::Graphics {
                bytes: bytes.clone(),
            },
        );
        client.deliver("box3", ServerMessage::Graphics { bytes });
        client.pump();

        let effects = client.lose_server("work", Some("reset".into()));
        let deleted: Vec<u32> = effects
            .iter()
            .find_map(|effect| match effect {
                Effect::DeleteGraphics(ids) => Some(ids.clone()),
                _ => None,
            })
            .expect("work's images are freed");
        assert_eq!(deleted.len(), 1, "only work's image is deleted");

        assert!(matches!(
            client
                .federation()
                .server("work")
                .map(|server| server.health.clone()),
            Some(ServerHealth::Lost { .. })
        ));
        assert!(client
            .federation()
            .server("box3")
            .expect("still there")
            .health
            .is_connected());

        // The surviving server keeps working.
        client.deliver("box3", frame(1));
        assert!(rendered(&client.pump()).contains(&"box3"));
    }

    #[test]
    fn messages_from_an_unknown_server_are_refused_at_the_door() {
        let mut client = client();
        assert!(!client.deliver("nowhere", frame(1)));
        assert!(client.pump().is_empty());
    }

    #[test]
    fn losing_an_unknown_server_does_nothing() {
        let mut client = client();
        assert!(client.lose_server("nowhere", None).is_empty());
    }

    #[test]
    fn pumping_an_idle_client_produces_nothing() {
        let mut client = client();
        assert!(client.pump().is_empty());
    }
}
