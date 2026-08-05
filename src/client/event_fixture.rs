//! A server that speaks just enough of the API for a chrome source to attach.
//!
//! `ApiChromeSource::connect` snapshots the session on one connection and then
//! subscribes on another, and everything after that is a one-way stream of
//! event lines. Tests that care about what the client does with that stream —
//! how fast it drains, what it does when the stream dies, what it does with a
//! gap in it — had no way to produce one, so those paths were covered only
//! through whatever a real server happened to send.
//!
//! This is deliberately not a server. It answers the two requests the handshake
//! makes and then writes whatever the test hands it, in order.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::sync::{mpsc, Arc, Mutex};

use crate::api::schema::{Method, Request, ResponseResult, SessionSnapshot, SuccessResponse};

pub(crate) struct EventStreamFixture {
    path: PathBuf,
    events: mpsc::Sender<String>,
    subscribed: mpsc::Receiver<()>,
    written: mpsc::Receiver<()>,
}

impl EventStreamFixture {
    /// Starts a fixture whose session is empty.
    pub(crate) fn start(label: &str) -> Self {
        Self::start_with(label, empty_snapshot())
    }

    /// Starts a fixture that answers the handshake with `snapshot`.
    pub(crate) fn start_with(label: &str, snapshot: SessionSnapshot) -> Self {
        let path = std::env::temp_dir().join(format!(
            "herdr-event-fixture-{}-{label}-{:?}.sock",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_file(&path);
        let listener = UnixListener::bind(&path).expect("bind event fixture");

        let (events_tx, events_rx) = mpsc::channel::<String>();
        let (subscribed_tx, subscribed_rx) = mpsc::channel();
        let (written_tx, written_rx) = mpsc::channel();
        // Handed to whichever connection subscribes; there is only ever one.
        let pending = Arc::new(Mutex::new(Some(events_rx)));
        let snapshot = Arc::new(snapshot);

        std::thread::spawn(move || {
            // One thread per connection: the source opens its subscription
            // connection first and leaves it silent while it snapshots on a
            // second one, so serving them in sequence would deadlock.
            while let Ok((stream, _)) = listener.accept() {
                let pending = Arc::clone(&pending);
                let snapshot = Arc::clone(&snapshot);
                let subscribed = subscribed_tx.clone();
                let written = written_tx.clone();
                std::thread::spawn(move || {
                    serve(stream, &snapshot, &pending, &subscribed, &written);
                });
            }
        });

        Self {
            path,
            events: events_tx,
            subscribed: subscribed_rx,
            written: written_rx,
        }
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    /// Blocks until the client has subscribed, so a test cannot push events
    /// into a stream nobody is reading yet.
    pub(crate) fn wait_until_subscribed(&self) {
        self.subscribed
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("the client subscribes during connect");
    }

    /// Blocks until `count` events have been written to the socket, so a test
    /// measuring what one drain yields is not really measuring how fast this
    /// fixture got out of bed.
    pub(crate) fn wait_until_written(&self, count: usize) {
        for _ in 0..count {
            self.written
                .recv_timeout(std::time::Duration::from_secs(5))
                .expect("the fixture writes what it was given");
        }
    }

    /// Queues one event line, exactly as the server would write it.
    pub(crate) fn push(&self, event: serde_json::Value) {
        self.events
            .send(event.to_string())
            .expect("the fixture stream is still open");
    }
}

impl Drop for EventStreamFixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

fn serve(
    mut stream: std::os::unix::net::UnixStream,
    snapshot: &SessionSnapshot,
    pending: &Mutex<Option<mpsc::Receiver<String>>>,
    subscribed: &mpsc::Sender<()>,
    written: &mpsc::Sender<()>,
) {
    let mut reader = BufReader::new(stream.try_clone().expect("clone fixture stream"));
    loop {
        let mut line = String::new();
        match reader.read_line(&mut line) {
            Ok(0) | Err(_) => return,
            Ok(_) => {}
        }
        let Ok(request) = serde_json::from_str::<Request>(&line) else {
            return;
        };
        match request.method {
            Method::SessionSnapshot(_) => {
                let response = SuccessResponse {
                    id: request.id,
                    result: ResponseResult::SessionSnapshot {
                        snapshot: Box::new(snapshot.clone()),
                    },
                };
                if writeln!(stream, "{}", json(&response)).is_err() {
                    return;
                }
            }
            Method::EventsSubscribe(_) => {
                let response = SuccessResponse {
                    id: request.id,
                    result: ResponseResult::Ok {},
                };
                if writeln!(stream, "{}", json(&response)).is_err() {
                    return;
                }
                let _ = subscribed.send(());
                let Some(events) = pending.lock().expect("fixture lock").take() else {
                    return;
                };
                // Everything from here is the stream itself.
                while let Ok(event) = events.recv() {
                    if writeln!(stream, "{event}").is_err() {
                        return;
                    }
                    let _ = stream.flush();
                    let _ = written.send(());
                }
                return;
            }
            _ => {
                let refusal = serde_json::json!({
                    "id": request.id,
                    "error": {"code": "unsupported", "message": "fixture speaks two methods"}
                });
                if writeln!(stream, "{refusal}").is_err() {
                    return;
                }
            }
        }
    }
}

fn json<T: serde::Serialize>(value: &T) -> String {
    serde_json::to_string(value).expect("fixture response serialises")
}

pub(crate) fn empty_snapshot() -> SessionSnapshot {
    SessionSnapshot {
        version: crate::build_info::version(),
        protocol: crate::protocol::PROTOCOL_VERSION,
        focused_workspace_id: None,
        focused_tab_id: None,
        focused_pane_id: None,
        workspaces: Vec::new(),
        tabs: Vec::new(),
        panes: Vec::new(),
        layouts: Vec::new(),
        agents: Vec::new(),
    }
}

/// A `workspace.created` line, which the model applies by adding a workspace —
/// so a test can count how many of them landed.
///
/// Built from the real types rather than hand-written JSON: the envelope is
/// internally tagged, and a hand-written one silently failed to parse, which
/// looks exactly like a client that is not draining.
pub(crate) fn workspace_created(id: &str) -> serde_json::Value {
    let workspace: crate::api::schema::WorkspaceInfo = serde_json::from_value(serde_json::json!({
        "workspace_id": id,
        "number": 1,
        "label": id,
        "focused": false,
        "pane_count": 0,
        "tab_count": 0,
        "active_tab_id": format!("{id}:t"),
        "agent_status": "unknown"
    }))
    .expect("workspace fixture");
    serde_json::to_value(crate::api::schema::EventEnvelope {
        event: crate::api::schema::EventKind::WorkspaceCreated,
        data: crate::api::schema::EventData::WorkspaceCreated { workspace },
    })
    .expect("event fixture serialises")
}
