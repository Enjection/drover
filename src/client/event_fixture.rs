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
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex};

use crate::api::schema::{Method, Request, ResponseResult, SessionSnapshot, SuccessResponse};

/// What the fixture does when asked to subscribe.
#[derive(Clone, Copy)]
pub(crate) enum OnSubscribe {
    Accept,
    /// Refuse every subscription request, as a server that knows none of them.
    Refuse,
    /// Refuse a set larger than this, accept anything at or below it — an older
    /// server that does not recognise the newer subscriptions in a full set.
    RefuseLargerThan(usize),
}

impl OnSubscribe {
    fn refuses(self, count: usize) -> bool {
        match self {
            Self::Accept => false,
            Self::Refuse => true,
            Self::RefuseLargerThan(limit) => count > limit,
        }
    }
}

/// One thing for the fixture to put on the wire.
enum Directive {
    /// A complete event, newline appended.
    Line(String),
    /// Bytes exactly as given — a half line, junk, several lines at once.
    ///
    /// Bytes rather than text on purpose: a line can be cut in the middle of a
    /// multi-byte character, and that is a case the client has to survive.
    Raw(Vec<u8>),
    /// Drop the stream, as a server that went away mid-session.
    Close,
}

pub(crate) struct EventStreamFixture {
    path: PathBuf,
    events: mpsc::Sender<Directive>,
    subscribed: mpsc::Receiver<()>,
    written: mpsc::Receiver<()>,
    requests: Arc<Mutex<Vec<Request>>>,
    running: Arc<AtomicBool>,
    /// Cleared by [`stop`](Self::stop), which has already unlinked the path.
    /// Without this a stopped fixture's drop would delete the socket file of
    /// whatever replaced it.
    owns_path: bool,
}

impl EventStreamFixture {
    /// Starts a fixture whose session is empty.
    pub(crate) fn start(label: &str) -> Self {
        Self::start_with(label, empty_snapshot())
    }

    /// Starts a fixture that answers the handshake with `snapshot`.
    pub(crate) fn start_with(label: &str, snapshot: SessionSnapshot) -> Self {
        Self::start_at(fixture_path(label), snapshot, OnSubscribe::Accept)
    }

    /// Starts a fixture that answers `events.subscribe` as `on_subscribe` says.
    pub(crate) fn start_refusing(label: &str, on_subscribe: OnSubscribe) -> Self {
        Self::start_at(fixture_path(label), empty_snapshot(), on_subscribe)
    }

    /// Starts a fixture on a chosen path, so a test can put a second one where
    /// the first was and let a client reconnect to it by path.
    pub(crate) fn start_at(
        path: PathBuf,
        snapshot: SessionSnapshot,
        on_subscribe: OnSubscribe,
    ) -> Self {
        let _ = std::fs::remove_file(&path);
        let listener = UnixListener::bind(&path).expect("bind event fixture");
        listener
            .set_nonblocking(true)
            .expect("fixture listener polls so it can be stopped");

        let (events_tx, events_rx) = mpsc::channel::<Directive>();
        let (subscribed_tx, subscribed_rx) = mpsc::channel();
        let (written_tx, written_rx) = mpsc::channel();
        // Handed to whichever connection subscribes successfully; a refused
        // attempt leaves it for the next one.
        let pending = Arc::new(Mutex::new(Some(events_rx)));
        let snapshot = Arc::new(snapshot);
        let requests = Arc::new(Mutex::new(Vec::new()));
        let running = Arc::new(AtomicBool::new(true));

        let served = Served {
            snapshot,
            pending,
            requests: Arc::clone(&requests),
            on_subscribe,
            subscribed: subscribed_tx,
            written: written_tx,
        };
        let accepting = Arc::clone(&running);
        std::thread::spawn(move || {
            // One thread per connection: the source opens its subscription
            // connection first and leaves it silent while it snapshots on a
            // second one, so serving them in sequence would deadlock.
            while accepting.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        // Accepted sockets inherit the listener's non-blocking
                        // flag on some platforms; the connection threads want
                        // to block.
                        let _ = stream.set_nonblocking(false);
                        let served = served.clone();
                        std::thread::spawn(move || served.serve(stream));
                    }
                    Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(std::time::Duration::from_millis(1));
                    }
                    Err(_) => return,
                }
            }
        });

        Self {
            path,
            events: events_tx,
            subscribed: subscribed_rx,
            written: written_rx,
            requests,
            running,
            owns_path: true,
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
        for written in 0..count {
            self.written
                .recv_timeout(std::time::Duration::from_secs(5))
                .unwrap_or_else(|_| {
                    // Almost always the client, not the fixture: a unix stream
                    // holds about 8KB, so a client draining slower than the
                    // test writes will fill it and block this. Said here
                    // because the panic otherwise reads as a broken fixture.
                    panic!(
                        "the fixture wrote {written} of {count} events before \
                         stalling — either nothing is reading the stream, or \
                         the client is draining slower than it is being fed"
                    )
                });
        }
    }

    /// Queues one event line, exactly as the server would write it.
    pub(crate) fn push(&self, event: serde_json::Value) {
        self.send(Directive::Line(event.to_string()));
    }

    /// Queues bytes verbatim: half a line, two at once, or something that is
    /// not an event at all. Newlines are the caller's to supply.
    pub(crate) fn push_raw(&self, bytes: impl Into<Vec<u8>>) {
        self.send(Directive::Raw(bytes.into()));
    }

    /// Drops the event stream, as a server that went away mid-session. The
    /// fixture still accepts new connections; use [`stop`](Self::stop) for a
    /// server that is gone entirely.
    pub(crate) fn close(&self) {
        self.send(Directive::Close);
    }

    /// Stops listening and unlinks the socket, so connecting fails until
    /// something else binds the path.
    pub(crate) fn stop(&mut self) {
        self.close();
        self.running.store(false, Ordering::Relaxed);
        let _ = std::fs::remove_file(&self.path);
        self.owns_path = false;
    }

    /// Every request the fixture has been asked, in order, so a test can assert
    /// that a *re*snapshot happened rather than infer it from state.
    pub(crate) fn requests(&self) -> Vec<Request> {
        self.requests.lock().expect("fixture lock").clone()
    }

    /// How many `session.snapshot` calls have arrived. The handshake makes one,
    /// so anything above that is a resnapshot.
    pub(crate) fn snapshot_count(&self) -> usize {
        self.requests()
            .iter()
            .filter(|request| matches!(request.method, Method::SessionSnapshot(_)))
            .count()
    }

    /// The size of each `events.subscribe` set the fixture was offered, in
    /// order — how a test sees the client degrade to a smaller one.
    pub(crate) fn subscription_sizes(&self) -> Vec<usize> {
        self.requests()
            .iter()
            .filter_map(|request| match &request.method {
                Method::EventsSubscribe(params) => Some(params.subscriptions.len()),
                _ => None,
            })
            .collect()
    }

    fn send(&self, directive: Directive) {
        // A closed stream is an ordinary end state for a test that asked for
        // it; pushing after that is a no-op rather than a panic.
        let _ = self.events.send(directive);
    }
}

impl Drop for EventStreamFixture {
    fn drop(&mut self) {
        self.running.store(false, Ordering::Relaxed);
        if self.owns_path {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

/// What every connection thread needs; cloned per connection.
#[derive(Clone)]
struct Served {
    snapshot: Arc<SessionSnapshot>,
    pending: Arc<Mutex<Option<mpsc::Receiver<Directive>>>>,
    requests: Arc<Mutex<Vec<Request>>>,
    on_subscribe: OnSubscribe,
    subscribed: mpsc::Sender<()>,
    written: mpsc::Sender<()>,
}

impl Served {
    fn serve(&self, mut stream: std::os::unix::net::UnixStream) {
        let Ok(clone) = stream.try_clone() else {
            return;
        };
        let mut reader = BufReader::new(clone);
        loop {
            let mut line = String::new();
            match reader.read_line(&mut line) {
                Ok(0) | Err(_) => return,
                Ok(_) => {}
            }
            let Ok(request) = serde_json::from_str::<Request>(&line) else {
                return;
            };
            self.requests
                .lock()
                .expect("fixture lock")
                .push(request.clone());
            match &request.method {
                Method::SessionSnapshot(_) => {
                    let response = SuccessResponse {
                        id: request.id,
                        result: ResponseResult::SessionSnapshot {
                            snapshot: Box::new((*self.snapshot).clone()),
                        },
                    };
                    if writeln!(stream, "{}", json(&response)).is_err() {
                        return;
                    }
                }
                Method::EventsSubscribe(params) => {
                    if self.on_subscribe.refuses(params.subscriptions.len()) {
                        let refusal = serde_json::json!({
                            "id": request.id,
                            "error": {
                                "code": "unsupported",
                                "message": "unknown subscription",
                            }
                        });
                        let _ = writeln!(stream, "{refusal}");
                        // Mirrors the real server, which returns from
                        // `stream_subscriptions` after refusing and so drops
                        // the connection. A fixture that stayed open would make
                        // the client's fallback look like it works.
                        return;
                    }
                    let response = SuccessResponse {
                        id: request.id,
                        result: ResponseResult::Ok {},
                    };
                    if writeln!(stream, "{}", json(&response)).is_err() {
                        return;
                    }
                    let _ = self.subscribed.send(());
                    let Some(events) = self.pending.lock().expect("fixture lock").take() else {
                        return;
                    };
                    self.stream_events(stream, &events);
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

    /// Everything from here is the stream itself.
    fn stream_events(
        &self,
        mut stream: std::os::unix::net::UnixStream,
        events: &mpsc::Receiver<Directive>,
    ) {
        while let Ok(directive) = events.recv() {
            let written = match directive {
                Directive::Line(line) => writeln!(stream, "{line}"),
                Directive::Raw(bytes) => stream.write_all(&bytes),
                Directive::Close => return,
            };
            if written.is_err() || stream.flush().is_err() {
                return;
            }
            let _ = self.written.send(());
        }
    }
}

/// A socket path short enough to bind.
///
/// A unix socket path has to fit `sun_path`, which is about 104 bytes, and the
/// platform temp dir on macOS spends most of that before the name starts. So:
/// `/tmp`, a truncated label to keep a failure legible, and a counter rather
/// than a thread id — shorter, and unique even when one test starts two.
fn fixture_path(label: &str) -> PathBuf {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let label: String = label.chars().take(12).collect();
    PathBuf::from("/tmp").join(format!(
        "hef-{}-{label}-{}.sock",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ))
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

/// A snapshot holding exactly the named workspaces, so a test can tell one
/// server's session — or one moment of it — from another.
pub(crate) fn snapshot_of(ids: &[&str]) -> SessionSnapshot {
    let mut snapshot = empty_snapshot();
    snapshot.workspaces = ids.iter().map(|id| workspace_info(id)).collect();
    snapshot
}

/// A `workspace.created` line, which the model applies by adding a workspace —
/// so a test can count how many of them landed.
///
/// Built from the real types rather than hand-written JSON: the envelope is
/// internally tagged, and a hand-written one silently failed to parse, which
/// looks exactly like a client that is not draining.
pub(crate) fn workspace_created(id: &str) -> serde_json::Value {
    serde_json::to_value(crate::api::schema::EventEnvelope {
        event: crate::api::schema::EventKind::WorkspaceCreated,
        data: crate::api::schema::EventData::WorkspaceCreated {
            workspace: workspace_info(id),
        },
    })
    .expect("event fixture serialises")
}

/// The same event carrying a chosen delivery sequence, which is how the server
/// stamps them: a field added to the envelope on the way out.
pub(crate) fn sequenced(mut event: serde_json::Value, sequence: u64) -> serde_json::Value {
    if let serde_json::Value::Object(fields) = &mut event {
        fields.insert("sequence".into(), sequence.into());
    }
    event
}

fn workspace_info(id: &str) -> crate::api::schema::WorkspaceInfo {
    serde_json::from_value(serde_json::json!({
        "workspace_id": id,
        "number": 1,
        "label": id,
        "focused": false,
        "pane_count": 0,
        "tab_count": 0,
        "active_tab_id": format!("{id}:t"),
        "agent_status": "unknown"
    }))
    .expect("workspace fixture")
}
