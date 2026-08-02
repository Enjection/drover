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

use std::collections::HashMap;
use std::io;
use std::sync::mpsc;
use std::thread;

use interprocess::TryClone as _;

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

/// Where a reader thread puts what it read, and how it says so.
///
/// Queueing alone is not enough. The client loop drains this queue at the end
/// of an iteration, but it only *has* an iteration when something wakes it —
/// local input, a resize, the attached server, or a 100ms timer. A federated
/// server's frame is none of those, so without a nudge it sat in the queue
/// until the next keystroke or the timer, whichever came first. Pressing a key
/// and seeing the result appear on the key *release* is that exact gap: the
/// release was the next thing to wake the loop.
#[derive(Clone)]
pub(crate) struct ConnectionSink {
    tx: mpsc::Sender<ConnectionEvent>,
    wake: Option<tokio::sync::mpsc::Sender<super::ClientLoopEvent>>,
}

impl ConnectionSink {
    pub(crate) fn send(
        &self,
        event: ConnectionEvent,
    ) -> Result<(), mpsc::SendError<ConnectionEvent>> {
        self.tx.send(event)?;
        if let Some(wake) = &self.wake {
            // A full wake channel means the loop is already awake and behind,
            // and it drains the whole queue when it gets there. Dropping the
            // nudge is right; blocking a reader thread on it would not be.
            let _ = wake.try_send(super::ClientLoopEvent::FederatedReady);
        }
        Ok(())
    }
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

impl std::fmt::Display for AttachError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Handle(err) => write!(formatter, "invalid server handle: {err:?}"),
            Self::Connect(err) => write!(formatter, "connection failed: {err}"),
            Self::Rejected(reason) => formatter.write_str(reason),
        }
    }
}

impl std::error::Error for AttachError {}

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
    writers: HashMap<String, crate::ipc::LocalStream>,
    tx: ConnectionSink,
    rx: mpsc::Receiver<ConnectionEvent>,
}

impl FederatedRunner {
    /// Builds a runner that can already wake the client loop.
    ///
    /// The waker is taken here rather than installed afterwards because every
    /// connection clones this sink when its wire opens, so a wire opened before
    /// the waker arrived could never wake the loop for the rest of its life.
    /// That is exactly what happened: peers attached at startup got a sink with
    /// no waker, their frames waited for the next local keystroke, and the bug
    /// looked fixed only because reconnecting opened a *new* wire — by then the
    /// waker existed.
    ///
    /// Passing it to the constructor makes the ordering unstateable rather than
    /// merely documented.
    pub fn new(
        client: FederatedClient,
        wake: tokio::sync::mpsc::Sender<super::ClientLoopEvent>,
    ) -> Self {
        let (tx, rx) = mpsc::channel();
        let tx = ConnectionSink {
            tx,
            wake: Some(wake),
        };
        Self {
            client,
            writers: HashMap::new(),
            tx,
            rx,
        }
    }

    pub fn client(&self) -> &FederatedClient {
        &self.client
    }

    pub fn client_mut(&mut self) -> &mut FederatedClient {
        &mut self.client
    }

    /// Registers a connection whose reader and writer are owned by the
    /// surrounding client loop (the already-attached primary connection).
    pub fn register_external(&mut self, handle: impl Into<String>) -> Result<(), HandleError> {
        self.client.add_server(handle)
    }

    /// Attributes a message read by that surrounding loop to its server.
    pub fn deliver_external(&mut self, handle: &str, message: ServerMessage) -> bool {
        self.client.deliver(handle, message)
    }

    /// Connects a transport, handshakes, and starts reading from it.
    ///
    /// The handshake happens here rather than on the reader thread so a refusal
    /// is returned to the caller instead of surfacing later as a mysterious
    /// disconnect.
    #[cfg(test)]
    pub fn attach(
        &mut self,
        handle: impl Into<String>,
        transport: &dyn Transport,
    ) -> Result<(), AttachError> {
        self.attach_with_geometry(handle, transport, 80, 24, 80, 24)
    }

    /// Connects a peer using the pane area available beneath client-drawn
    /// chrome. Every peer receives this independently: it cannot infer the
    /// client's sidebar width from another connection.
    pub fn attach_with_geometry(
        &mut self,
        handle: impl Into<String>,
        transport: &dyn Transport,
        terminal_cols: u16,
        terminal_rows: u16,
        pane_cols: u16,
        pane_rows: u16,
    ) -> Result<(), AttachError> {
        let handle = handle.into();
        self.client.add_server(handle.clone())?;
        self.open_wire(
            handle,
            transport,
            terminal_cols,
            terminal_rows,
            pane_cols,
            pane_rows,
        )
    }

    /// Opens a wire to a server whether or not this runner has met it before.
    ///
    /// The retry path cannot tell the two apart: a connection added from the
    /// sidebar is new to the wire runner but already old to the chrome, which
    /// is what schedules the retry. Attaching only knows how to add and
    /// reattaching only knows how to revive, so a newly added server would
    /// have been retried forever without either succeeding.
    pub fn connect_with_geometry(
        &mut self,
        handle: impl Into<String>,
        transport: &dyn Transport,
        terminal_cols: u16,
        terminal_rows: u16,
        pane_cols: u16,
        pane_rows: u16,
    ) -> Result<(), AttachError> {
        let handle = handle.into();
        self.client.admit_server(&handle)?;
        self.open_wire(
            handle,
            transport,
            terminal_cols,
            terminal_rows,
            pane_cols,
            pane_rows,
        )
    }

    fn open_wire(
        &mut self,
        handle: String,
        transport: &dyn Transport,
        terminal_cols: u16,
        terminal_rows: u16,
        pane_cols: u16,
        pane_rows: u16,
    ) -> Result<(), AttachError> {
        let endpoint = transport.connect()?;
        let path = endpoint
            .as_path()
            .ok_or_else(|| io::Error::other("this build can only attach to path endpoints"))?;
        let mut stream = crate::ipc::connect_local_stream(path)?;

        handshake(&mut stream, terminal_cols, terminal_rows)?;
        protocol::write_message(
            &mut stream,
            &ClientMessage::ChromeGeometry {
                cols: pane_cols,
                rows: pane_rows,
            },
        )
        .map_err(|err| AttachError::Connect(io::Error::other(err.to_string())))?;
        let writer = stream.try_clone().map_err(AttachError::Connect)?;

        let tx = self.tx.clone();
        let reader_handle = handle.clone();
        thread::Builder::new()
            .name(format!("herdr-fed-{handle}"))
            .spawn(move || read_loop(stream, reader_handle, tx))
            .map_err(AttachError::Connect)?;
        self.writers.insert(handle, writer);
        Ok(())
    }

    /// Sends one wire message to the named server.
    pub fn send(&mut self, handle: &str, message: &ClientMessage) -> io::Result<()> {
        let writer = self.writers.get_mut(handle).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotConnected,
                format!("federated server {handle} has no live wire"),
            )
        })?;
        protocol::write_message(writer, message).map_err(|err| io::Error::other(err.to_string()))
    }

    /// Reports a changed pane area to every connected server.
    pub fn broadcast_chrome_geometry(&mut self, cols: u16, rows: u16) -> Vec<(String, io::Error)> {
        self.broadcast(&ClientMessage::ChromeGeometry { cols, rows })
    }

    /// Sends one connection-wide message to every runner-owned peer. The
    /// externally owned primary writer is deliberately not in this map.
    pub fn broadcast(&mut self, message: &ClientMessage) -> Vec<(String, io::Error)> {
        let handles: Vec<String> = self.writers.keys().cloned().collect();
        let mut failures = Vec::new();
        for handle in handles {
            if let Err(err) = self.send(&handle, message) {
                failures.push((handle, err));
            }
        }
        failures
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
                    self.writers.remove(&handle);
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
    #[cfg(test)]
    pub fn pump_blocking(&mut self, timeout: std::time::Duration) -> Vec<Effect> {
        if let Ok(event) = self.rx.recv_timeout(timeout) {
            match event {
                ConnectionEvent::Message { handle, message } => {
                    self.client.deliver(&handle, *message);
                }
                ConnectionEvent::Disconnected { handle, reason } => {
                    self.writers.remove(&handle);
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

/// What a federated peer is asked for at connection time.
///
/// A peer is reached over an ssh tunnel, where a whole frame per change costs
/// tens of kilobytes and a description of the change costs tens of bytes. The
/// pane still arrives as cells rather than escape bytes, because this client
/// composites it under chrome of its own.
fn peer_hello(pane_cols: u16, pane_rows: u16) -> ClientMessage {
    ClientMessage::Hello {
        version: PROTOCOL_VERSION,
        cols: pane_cols,
        rows: pane_rows,
        cell_width_px: 0,
        cell_height_px: 0,
        requested_encoding: RenderEncoding::SemanticDelta,
        keybindings: ClientKeybindings::Server,
        launch_mode: ClientLaunchMode::App,
    }
}

fn handshake(
    stream: &mut crate::ipc::LocalStream,
    pane_cols: u16,
    pane_rows: u16,
) -> Result<(), AttachError> {
    let hello = peer_hello(pane_cols, pane_rows);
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

fn read_loop(mut stream: crate::ipc::LocalStream, handle: String, tx: ConnectionSink) {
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

    /// A federated server's frame has to wake the client loop.
    ///
    /// The loop drains the runner's queue at the end of an iteration, but only
    /// has an iteration when something wakes it: local input, a resize, the
    /// attached server, or a 100ms timer. A peer is none of those. Queued and
    /// unannounced, its frame waited for the next keystroke — which is why
    /// pressing a key showed its result on the key release.
    #[test]
    fn a_peer_message_wakes_the_client_loop() {
        let (tx, rx) = mpsc::channel();
        let (wake_tx, mut wake_rx) = tokio::sync::mpsc::channel(8);
        let sink = ConnectionSink {
            tx,
            wake: Some(wake_tx),
        };

        sink.send(ConnectionEvent::Disconnected {
            handle: "box".to_owned(),
            reason: None,
        })
        .expect("the queue is open");

        assert!(rx.try_recv().is_ok(), "the event is queued as before");
        assert!(
            matches!(
                wake_rx.try_recv(),
                Ok(super::super::ClientLoopEvent::FederatedReady)
            ),
            "and the loop is told there is something to drain"
        );
    }

    /// A runner nobody gave a waker to must still queue normally, because that
    /// is every test and every non-federated path.
    #[test]
    fn a_sink_without_a_waker_still_queues() {
        let (tx, rx) = mpsc::channel();
        let sink = ConnectionSink { tx, wake: None };
        sink.send(ConnectionEvent::Disconnected {
            handle: "box".to_owned(),
            reason: None,
        })
        .expect("the queue is open");
        assert!(rx.try_recv().is_ok());
    }

    /// The reason federation felt slow: every change to a federated pane
    /// crossed an ssh tunnel as a whole grid of cells. A 200x50 pane spends
    /// 83 KB that way to report one typed character.
    #[test]
    fn a_peer_is_asked_for_deltas_rather_than_whole_frames() {
        let ClientMessage::Hello {
            requested_encoding,
            cols,
            rows,
            launch_mode,
            ..
        } = peer_hello(120, 40)
        else {
            panic!("a peer opens with a hello");
        };
        assert_eq!(requested_encoding, RenderEncoding::SemanticDelta);
        assert_eq!(
            (cols, rows),
            (120, 40),
            "the pane size it asked for is unchanged"
        );
        assert_eq!(
            launch_mode,
            ClientLaunchMode::App,
            "a peer is still a full app client, not a terminal attach"
        );
    }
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

    /// A server that stays usable after another peer has gone away. It reports
    /// every client message after Hello so the test can pin both geometry and
    /// input routing, then acknowledges input with a distinctive frame.
    fn spawn_interactive_fake_server(
        path: PathBuf,
    ) -> (thread::JoinHandle<()>, mpsc::Receiver<ClientMessage>) {
        let listener = crate::ipc::bind_local_listener(&path).expect("bind interactive server");
        let (tx, rx) = mpsc::channel();
        let thread = thread::spawn(move || {
            use interprocess::local_socket::traits::ListenerExt as _;
            let Some(Ok(mut conn)) = listener.incoming().next() else {
                return;
            };
            let _hello =
                protocol::read_message::<_, ClientMessage>(&mut conn, MAX_GRAPHICS_FRAME_SIZE)
                    .expect("read hello");
            protocol::write_message(
                &mut conn,
                &ServerMessage::Welcome {
                    version: PROTOCOL_VERSION,
                    encoding: RenderEncoding::SemanticFrame,
                    error: None,
                },
            )
            .expect("write welcome");
            conn.flush().expect("flush welcome");

            let geometry =
                protocol::read_message::<_, ClientMessage>(&mut conn, MAX_GRAPHICS_FRAME_SIZE)
                    .expect("read geometry");
            tx.send(geometry).expect("report geometry");
            protocol::write_message(&mut conn, &frame(2)).expect("write initial frame");
            conn.flush().expect("flush initial frame");

            let input =
                protocol::read_message::<_, ClientMessage>(&mut conn, MAX_GRAPHICS_FRAME_SIZE)
                    .expect("read input");
            tx.send(input).expect("report input");
            protocol::write_message(&mut conn, &frame(88)).expect("write input frame");
            conn.flush().expect("flush input frame");
            thread::sleep(Duration::from_millis(200));
        });
        (thread, rx)
    }

    fn runner() -> FederatedRunner {
        let (wake, _rx) = tokio::sync::mpsc::channel(8);
        FederatedRunner::new(
            FederatedClient::new(ClipboardPolicy::FocusedServerOnly, 32),
            wake,
        )
    }

    /// Every wire a runner opens must be able to wake the client loop, from the
    /// moment it opens.
    ///
    /// The waker used to be installed after construction, and each connection
    /// clones the sink it was handed when its wire opened — so peers attached
    /// at startup got one with no waker and never woke the loop again. Their
    /// frames waited for the next local keystroke, which is why a keypress
    /// appeared to take effect on release. It read as fixed only because
    /// reconnecting opens a *new* wire, by which time the waker existed.
    ///
    /// Taking the waker in the constructor makes that ordering unstateable.
    /// This asserts the property the constructor is there to guarantee.
    #[test]
    fn every_connection_a_runner_opens_can_wake_the_loop() {
        let (wake, mut rx) = tokio::sync::mpsc::channel(8);
        let runner = FederatedRunner::new(
            FederatedClient::new(ClipboardPolicy::FocusedServerOnly, 32),
            wake,
        );

        // What `open_wire` hands to a connection's reader thread.
        let sink = runner.tx.clone();
        sink.send(ConnectionEvent::Disconnected {
            handle: "box".to_owned(),
            reason: None,
        })
        .expect("the queue is open");

        assert!(
            matches!(
                rx.try_recv(),
                Ok(super::super::ClientLoopEvent::FederatedReady)
            ),
            "a connection cloned from the runner must wake the loop"
        );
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
    fn losing_one_real_peer_leaves_the_other_live_and_writable() {
        let doomed_path = socket_path("isol-a");
        let live_path = socket_path("isol-b");
        let doomed = spawn_fake_server(doomed_path.clone(), None, vec![frame(1)]);
        let (live, received) = spawn_interactive_fake_server(live_path.clone());

        let mut runner = runner();
        runner
            .attach_with_geometry(
                "doomed",
                &LocalTransport::new(Endpoint::path(doomed_path.clone())),
                80,
                24,
                61,
                19,
            )
            .expect("doomed attaches");
        runner
            .attach_with_geometry(
                "live",
                &LocalTransport::new(Endpoint::path(live_path.clone())),
                80,
                24,
                61,
                19,
            )
            .expect("live attaches");
        runner.client_mut().focus("live");

        assert_eq!(
            received.recv_timeout(Duration::from_secs(2)).unwrap(),
            ClientMessage::ChromeGeometry { cols: 61, rows: 19 }
        );
        let lost = drain_until(&mut runner, |effects| {
            effects.iter().any(
                |effect| matches!(effect, Effect::ServerLost { handle, .. } if handle == "doomed"),
            )
        });
        assert!(lost.iter().all(
            |effect| !matches!(effect, Effect::ServerLost { handle, .. } if handle == "live")
        ));
        assert_eq!(
            runner
                .client()
                .federation()
                .server("live")
                .map(|server| &server.health),
            Some(&ServerHealth::Connected)
        );

        runner
            .send(
                "live",
                &ClientMessage::Input {
                    data: b"still-live".to_vec(),
                },
            )
            .expect("surviving peer remains writable");
        assert_eq!(
            received.recv_timeout(Duration::from_secs(2)).unwrap(),
            ClientMessage::Input {
                data: b"still-live".to_vec()
            }
        );
        let rendered = drain_until(&mut runner, |effects| {
            effects.iter().any(|effect| {
                matches!(
                    effect,
                    Effect::Render {
                        handle,
                        message: ServerMessage::Frame(FrameData { width: 88, .. })
                    } if handle == "live"
                )
            })
        });
        assert!(rendered.iter().any(|effect| {
            matches!(
                effect,
                Effect::Render {
                    handle,
                    message: ServerMessage::Frame(FrameData { width: 88, .. })
                } if handle == "live"
            )
        }));

        let _ = doomed.join();
        let _ = live.join();
        let _ = std::fs::remove_file(&doomed_path);
        let _ = std::fs::remove_file(&live_path);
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
