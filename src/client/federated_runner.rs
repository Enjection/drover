//! Attaching real connections to the federation driver.
//!
//! [`super::federated_client::FederatedClient`] decides what to do with what
//! arrives; this opens the connections that make things arrive. Kept apart
//! because they fail differently — the driver's failures are logic and are
//! tested exhaustively, while this one's are sockets, threads and timing.
//!
//! Each server gets a reader thread that turns wire messages into
//! [`ConnectionEvent`]s on one channel. A thread ending — cleanly or not — is
//! itself an event, so a server going away is ordinary traffic rather than a
//! condition someone has to remember to poll for.

#![allow(dead_code)]

use std::io;
use std::sync::mpsc;
use std::thread;

use super::federated_client::{Effect, FederatedClient};
use super::federation::HandleError;
use crate::protocol::{
    self, ClientKeybindings, ClientLaunchMode, ClientMessage, RenderEncoding, ServerMessage,
    MAX_GRAPHICS_FRAME_SIZE, PROTOCOL_VERSION,
};
use crate::transport::Transport;

/// Something that happened on a connection.
#[derive(Debug)]
pub enum ConnectionEvent {
    Message {
        handle: String,
        message: Box<ServerMessage>,
    },
    Disconnected {
        handle: String,
        reason: Option<String>,
    },
}

/// Why attaching failed.
#[derive(Debug)]
pub enum AttachError {
    Handle(HandleError),
    Connect(io::Error),
    /// The server answered, but refused us — a protocol mismatch, say. Carries
    /// its own words rather than a generic failure, since Phase 1 went to some
    /// trouble to make that message actionable.
    Rejected(String),
}

impl From<HandleError> for AttachError {
    fn from(err: HandleError) -> Self {
        Self::Handle(err)
    }
}

impl From<io::Error> for AttachError {
    fn from(err: io::Error) -> Self {
        Self::Connect(err)
    }
}

/// Drives real connections into a [`FederatedClient`].
pub struct FederatedRunner {
    client: FederatedClient,
    tx: mpsc::Sender<ConnectionEvent>,
    rx: mpsc::Receiver<ConnectionEvent>,
}

impl FederatedRunner {
    pub fn new(client: FederatedClient) -> Self {
        let (tx, rx) = mpsc::channel();
        Self { client, tx, rx }
    }

    pub fn client(&self) -> &FederatedClient {
        &self.client
    }

    pub fn client_mut(&mut self) -> &mut FederatedClient {
        &mut self.client
    }

    /// Connects a transport, handshakes, and starts reading from it.
    ///
    /// The handshake happens here rather than on the reader thread so a refusal
    /// is returned to the caller instead of surfacing later as a mysterious
    /// disconnect.
    pub fn attach(
        &mut self,
        handle: impl Into<String>,
        transport: &dyn Transport,
    ) -> Result<(), AttachError> {
        let handle = handle.into();
        self.client.add_server(handle.clone())?;

        let endpoint = transport.connect()?;
        let path = endpoint
            .as_path()
            .ok_or_else(|| io::Error::other("this build can only attach to path endpoints"))?;
        let mut stream = crate::ipc::connect_local_stream(path)?;

        handshake(&mut stream)?;

        let tx = self.tx.clone();
        let reader_handle = handle.clone();
        thread::Builder::new()
            .name(format!("herdr-fed-{handle}"))
            .spawn(move || read_loop(stream, reader_handle, tx))
            .map_err(AttachError::Connect)?;
        Ok(())
    }

    /// Drains everything that has arrived and services the connections once.
    pub fn pump(&mut self) -> Vec<Effect> {
        let mut effects = Vec::new();
        while let Ok(event) = self.rx.try_recv() {
            match event {
                ConnectionEvent::Message { handle, message } => {
                    self.client.deliver(&handle, *message);
                }
                ConnectionEvent::Disconnected { handle, reason } => {
                    effects.extend(self.client.lose_server(&handle, reason));
                }
            }
        }
        effects.extend(self.client.pump());
        effects
    }

    /// Blocks until something arrives or the timeout elapses, then pumps.
    ///
    /// Used by callers with nothing else to do; a caller with its own event
    /// loop should poll `pump` instead.
    pub fn pump_blocking(&mut self, timeout: std::time::Duration) -> Vec<Effect> {
        if let Ok(event) = self.rx.recv_timeout(timeout) {
            match event {
                ConnectionEvent::Message { handle, message } => {
                    self.client.deliver(&handle, *message);
                }
                ConnectionEvent::Disconnected { handle, reason } => {
                    let lost = self.client.lose_server(&handle, reason);
                    let mut effects = lost;
                    effects.extend(self.pump());
                    return effects;
                }
            }
        }
        self.pump()
    }
}

fn handshake(stream: &mut crate::ipc::LocalStream) -> Result<(), AttachError> {
    let hello = ClientMessage::Hello {
        version: PROTOCOL_VERSION,
        cols: 80,
        rows: 24,
        cell_width_px: 0,
        cell_height_px: 0,
        requested_encoding: RenderEncoding::TerminalAnsi,
        keybindings: ClientKeybindings::Server,
        launch_mode: ClientLaunchMode::App,
    };
    protocol::write_message(stream, &hello).map_err(|err| io::Error::other(err.to_string()))?;

    // Keep the raw payload so an undecodable Welcome still reports a protocol
    // number, the way Phase 1 made possible.
    let payload = protocol::read_frame_payload(stream, MAX_GRAPHICS_FRAME_SIZE)
        .map_err(|err| io::Error::other(err.to_string()))?;
    match protocol::decode_payload::<ServerMessage>(&payload) {
        Ok(ServerMessage::Welcome { error: Some(e), .. }) => Err(AttachError::Rejected(e)),
        Ok(ServerMessage::Welcome { .. }) => Ok(()),
        Ok(_) => Err(AttachError::Rejected(
            "server did not answer the handshake with a welcome".to_owned(),
        )),
        Err(_) => {
            let peer = protocol::peek_handshake_protocol_version(&payload);
            Err(AttachError::Rejected(
                protocol::undecodable_handshake_reason(peer, "server"),
            ))
        }
    }
}

fn read_loop(
    mut stream: crate::ipc::LocalStream,
    handle: String,
    tx: mpsc::Sender<ConnectionEvent>,
) {
    loop {
        match protocol::read_message::<_, ServerMessage>(&mut stream, MAX_GRAPHICS_FRAME_SIZE) {
            Ok(message) => {
                if tx
                    .send(ConnectionEvent::Message {
                        handle: handle.clone(),
                        message: Box::new(message),
                    })
                    .is_err()
                {
                    // Nobody is listening any more; the runner is gone.
                    return;
                }
            }
            Err(protocol::FramingError::UnexpectedEof) => {
                let _ = tx.send(ConnectionEvent::Disconnected {
                    handle,
                    reason: None,
                });
                return;
            }
            Err(err) => {
                let _ = tx.send(ConnectionEvent::Disconnected {
                    handle,
                    reason: Some(err.to_string()),
                });
                return;
            }
        }
    }
}

#[cfg(test)]
#[cfg(unix)]
mod tests {
    use super::*;
    use crate::client::arbitration::ClipboardPolicy;
    use crate::client::federation::ServerHealth;
    use crate::protocol::FrameData;
    use crate::transport::{Endpoint, LocalTransport};
    use std::io::Write as _;
    use std::path::PathBuf;
    use std::time::Duration;

    fn socket_path(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "herdr-fed-{name}-{}-{}.sock",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ))
    }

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

    /// A server that welcomes one client, sends what it is told to, then closes.
    fn spawn_fake_server(
        path: PathBuf,
        welcome_error: Option<String>,
        messages: Vec<ServerMessage>,
    ) -> thread::JoinHandle<()> {
        let listener = crate::ipc::bind_local_listener(&path).expect("bind fake server");
        thread::spawn(move || {
            use interprocess::local_socket::traits::ListenerExt as _;
            let Some(Ok(mut conn)) = listener.incoming().next() else {
                return;
            };
            let _ = protocol::read_frame_payload(&mut conn, MAX_GRAPHICS_FRAME_SIZE);
            let welcome = ServerMessage::Welcome {
                version: PROTOCOL_VERSION,
                encoding: RenderEncoding::TerminalAnsi,
                error: welcome_error,
            };
            let _ = protocol::write_message(&mut conn, &welcome);
            let _ = conn.flush();
            for message in messages {
                let _ = protocol::write_message(&mut conn, &message);
            }
            let _ = conn.flush();
            // Hold briefly so the client reads before the socket closes.
            thread::sleep(Duration::from_millis(200));
        })
    }

    fn runner() -> FederatedRunner {
        FederatedRunner::new(FederatedClient::new(ClipboardPolicy::FocusedServerOnly, 32))
    }

    fn drain_until<F>(runner: &mut FederatedRunner, mut done: F) -> Vec<Effect>
    where
        F: FnMut(&[Effect]) -> bool,
    {
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        let mut all = Vec::new();
        while std::time::Instant::now() < deadline {
            all.extend(runner.pump_blocking(Duration::from_millis(50)));
            if done(&all) {
                break;
            }
        }
        all
    }

    /// The integration this module exists for: a real socket, a real handshake,
    /// a real reader thread, and the message arriving attributed to its server.
    #[test]
    fn a_message_from_a_real_connection_reaches_the_driver() {
        let path = socket_path("basic");
        let server = spawn_fake_server(path.clone(), None, vec![frame(42)]);

        let mut runner = runner();
        let transport = LocalTransport::new(Endpoint::path(path.clone()));
        runner.attach("work", &transport).expect("attach succeeds");
        runner.client_mut().focus("work");

        let effects = drain_until(&mut runner, |effects| {
            effects
                .iter()
                .any(|effect| matches!(effect, Effect::Render { handle, .. } if handle == "work"))
        });
        assert!(
            effects
                .iter()
                .any(|e| matches!(e, Effect::Render { handle, .. } if handle == "work")),
            "expected a render attributed to work, got {effects:?}"
        );

        let _ = server.join();
        let _ = std::fs::remove_file(&path);
    }

    /// A refusal must come back from attach, not surface later as a mysterious
    /// disconnect — Phase 1 went to trouble to make that message actionable.
    #[test]
    fn a_rejected_handshake_is_reported_to_the_caller() {
        let path = socket_path("rejected");
        let server = spawn_fake_server(
            path.clone(),
            Some("client version 17 is older than server version 18".to_owned()),
            Vec::new(),
        );

        let mut runner = runner();
        let transport = LocalTransport::new(Endpoint::path(path.clone()));
        match runner.attach("work", &transport) {
            Err(AttachError::Rejected(reason)) => {
                assert!(reason.contains("17") && reason.contains("18"), "{reason}");
            }
            other => panic!("expected a rejection, got {other:?}"),
        }

        let _ = server.join();
        let _ = std::fs::remove_file(&path);
    }

    /// Criterion 14 over a real socket: the connection dropping marks that
    /// section Lost without the client noticing anything else.
    #[test]
    fn a_closed_connection_marks_its_server_lost() {
        let path = socket_path("lost");
        let server = spawn_fake_server(path.clone(), None, Vec::new());

        let mut runner = runner();
        let transport = LocalTransport::new(Endpoint::path(path.clone()));
        runner.attach("work", &transport).expect("attach succeeds");

        drain_until(&mut runner, |effects| {
            effects
                .iter()
                .any(|effect| matches!(effect, Effect::ServerLost { .. }))
        });

        assert!(
            matches!(
                runner
                    .client()
                    .federation()
                    .server("work")
                    .map(|s| s.health.clone()),
                Some(ServerHealth::Lost { .. })
            ),
            "the section must be marked Lost once its socket closed"
        );

        let _ = server.join();
        let _ = std::fs::remove_file(&path);
    }

    /// Two real connections, both live, each attributed correctly. This is the
    /// thing the whole phase is for.
    #[test]
    fn two_real_servers_are_driven_together() {
        let work_path = socket_path("two-work");
        let box_path = socket_path("two-box");
        let work = spawn_fake_server(work_path.clone(), None, vec![frame(1)]);
        let box3 = spawn_fake_server(box_path.clone(), None, vec![frame(2)]);

        let mut runner = runner();
        runner
            .attach(
                "work",
                &LocalTransport::new(Endpoint::path(work_path.clone())),
            )
            .expect("work attaches");
        runner
            .attach(
                "box3",
                &LocalTransport::new(Endpoint::path(box_path.clone())),
            )
            .expect("box3 attaches");
        runner.client_mut().focus("work");

        let effects = drain_until(&mut runner, |effects| {
            let handles: Vec<&str> = effects
                .iter()
                .filter_map(|effect| match effect {
                    Effect::Render { handle, .. } => Some(handle.as_str()),
                    _ => None,
                })
                .collect();
            handles.contains(&"work") && handles.contains(&"box3")
        });

        let handles: Vec<&str> = effects
            .iter()
            .filter_map(|effect| match effect {
                Effect::Render { handle, .. } => Some(handle.as_str()),
                _ => None,
            })
            .collect();
        assert!(
            handles.contains(&"work") && handles.contains(&"box3"),
            "both servers should have rendered, got {handles:?}"
        );

        let _ = work.join();
        let _ = box3.join();
        let _ = std::fs::remove_file(&work_path);
        let _ = std::fs::remove_file(&box_path);
    }

    #[test]
    fn attaching_the_same_handle_twice_is_refused() {
        let path = socket_path("dup");
        let server = spawn_fake_server(path.clone(), None, Vec::new());
        let mut runner = runner();
        let transport = LocalTransport::new(Endpoint::path(path.clone()));
        runner.attach("work", &transport).expect("first attach");
        assert!(matches!(
            runner.attach("work", &transport),
            Err(AttachError::Handle(HandleError::Duplicate))
        ));
        let _ = server.join();
        let _ = std::fs::remove_file(&path);
    }
}
