//! Keeping a [`SessionModel`] current against a live server.
//!
//! This is the link between the model and a real herdr: take a snapshot from
//! `*.list`, then hold a subscription open and apply what arrives. It is what
//! turns client-drawn chrome from a set of tested pieces into something that
//! tracks an actual session.
//!
//! Snapshot first, then subscribe, and accept that the order is imperfect:
//! anything that happens between the two is missed, and subscribers get no
//! sequence number with which to notice. The honest mitigation is that
//! [`resnapshot`](ApiChromeSource::resnapshot) is cheap and callers who suspect
//! a gap should take one. See the plan's open question 6.

#![allow(dead_code)]

use std::io::{BufRead, BufReader, Write};
use std::time::Duration;

use interprocess::local_socket::traits::Stream as _;

use super::session_model::SessionModel;
use crate::api::schema::{
    EmptyParams, EventEnvelope, EventsSubscribeParams, Method, PaneListParams, Request,
    Subscription, TabListParams,
};
use crate::ipc::LocalStream;

/// A live feed of one server's session changes.
///
/// Deliberately does **not** own the session model. Under federation the models
/// live together in `FederatedModel`, and a source that kept its own copy would
/// make the federation's copy a duplicate that has to be synced — one more place
/// for two views of the same server to disagree. The model is passed in instead,
/// so there is exactly one.
pub struct ApiChromeSource {
    /// The subscription connection. Held open: closing it ends the stream.
    events: BufReader<LocalStream>,
    socket: std::path::PathBuf,
    next_id: u64,
    /// Bytes of a line that has not arrived in full.
    ///
    /// A read that times out mid-line has already consumed those bytes from the
    /// socket; dropping them would corrupt every event after it. Held here so a
    /// timeout is genuinely a no-op.
    pending: String,
    last_sequence: u64,
}

impl ApiChromeSource {
    /// Snapshots the session, then opens a subscription for changes.
    pub fn connect(
        socket: impl Into<std::path::PathBuf>,
        model: &mut SessionModel,
    ) -> std::io::Result<Self> {
        let socket = socket.into();
        let mut source = Self {
            events: BufReader::new(crate::ipc::connect_local_stream(&socket)?),
            socket,
            next_id: 0,
            pending: String::new(),
            last_sequence: 0,
        };
        source.resnapshot(model)?;
        source.subscribe()?;
        Ok(source)
    }

    fn request_id(&mut self, prefix: &str) -> String {
        self.next_id += 1;
        format!("chrome:{prefix}:{}", self.next_id)
    }

    /// Replaces the model with a fresh snapshot.
    ///
    /// The recovery path for a suspected gap, and the only sound one while
    /// events carry no sequence.
    pub fn resnapshot(&mut self, model: &mut SessionModel) -> std::io::Result<()> {
        let workspaces = match self.call(Method::WorkspaceList(EmptyParams::default()), "ws")? {
            crate::api::schema::ResponseResult::WorkspaceList { workspaces } => workspaces,
            other => return Err(unexpected("workspace.list", &other)),
        };
        let tabs = match self.call(
            Method::TabList(TabListParams { workspace_id: None }),
            "tabs",
        )? {
            crate::api::schema::ResponseResult::TabList { tabs } => tabs,
            other => return Err(unexpected("tab.list", &other)),
        };
        let panes = match self.call(
            Method::PaneList(PaneListParams { workspace_id: None }),
            "panes",
        )? {
            crate::api::schema::ResponseResult::PaneList { panes } => panes,
            other => return Err(unexpected("pane.list", &other)),
        };
        model.reset_to_snapshot(workspaces, tabs, panes);
        Ok(())
    }

    /// One request on its own connection.
    ///
    /// Deliberately not sent down the subscription: a subscription connection
    /// is a stream of events, and interleaving replies with it would mean
    /// matching ids against a channel that is already carrying something else.
    fn call(
        &mut self,
        method: Method,
        prefix: &str,
    ) -> std::io::Result<crate::api::schema::ResponseResult> {
        let id = self.request_id(prefix);
        let mut stream = crate::ipc::connect_local_stream(&self.socket)?;
        let request = Request { id, method };
        let line = serde_json::to_string(&request)?;
        stream.write_all(line.as_bytes())?;
        stream.write_all(b"\n")?;
        stream.flush()?;

        let mut reader = BufReader::new(stream);
        let mut response = String::new();
        if reader.read_line(&mut response)? == 0 {
            return Err(std::io::Error::other("server closed before replying"));
        }
        let value: serde_json::Value = serde_json::from_str(&response)?;
        let result = value
            .get("result")
            .cloned()
            .ok_or_else(|| std::io::Error::other(format!("api error: {response}")))?;
        serde_json::from_value(result).map_err(std::io::Error::other)
    }

    /// Subscribes to everything chrome needs, degrading if the server is older
    /// than this client.
    ///
    /// Federation makes version skew ordinary: the whole point is joining
    /// machines, and they will not upgrade in lockstep. A server that does not
    /// know one of these subscriptions must cost us only that subscription, not
    /// the whole stream — so the newer ones are retried away rather than
    /// treated as a dead connection.
    fn subscribe(&mut self) -> std::io::Result<()> {
        if self.try_subscribe(chrome_subscriptions())? {
            return Ok(());
        }
        tracing::debug!(
            "server rejected the full chrome subscription; retrying without newer events"
        );
        if self.try_subscribe(baseline_chrome_subscriptions())? {
            return Ok(());
        }
        Err(std::io::Error::other(
            "server rejected even the baseline chrome subscription",
        ))
    }

    /// Sends one subscription request. `false` means the server refused it.
    fn try_subscribe(&mut self, subscriptions: Vec<Subscription>) -> std::io::Result<bool> {
        let id = self.request_id("sub");
        let request = Request {
            id,
            method: Method::EventsSubscribe(EventsSubscribeParams { subscriptions }),
        };
        let line = serde_json::to_string(&request)?;
        let stream = self.events.get_mut();
        stream.write_all(line.as_bytes())?;
        stream.write_all(b"\n")?;
        stream.flush()?;

        // The acknowledgement arrives before any event. It was previously read
        // and discarded, which meant a refusal looked exactly like success and
        // left the sidebar frozen at its first snapshot with no clue why.
        let mut ack = String::new();
        if self.events.read_line(&mut ack)? == 0 {
            return Err(std::io::Error::other("server closed before acknowledging"));
        }
        Ok(!acknowledgement_is_error(&ack))
    }

    /// Waits up to `timeout` for one event and applies it.
    ///
    /// `None` means nothing arrived in time — an ordinary outcome, since a
    /// quiet session sends nothing. Blocking without a bound would make any
    /// caller's deadline unreachable, which is exactly how the first version of
    /// this hung.
    pub fn apply_next(
        &mut self,
        model: &mut SessionModel,
        timeout: Duration,
    ) -> std::io::Result<Option<bool>> {
        self.events.get_mut().set_recv_timeout(Some(timeout))?;
        match self.events.read_line(&mut self.pending) {
            Ok(0) => Err(std::io::Error::other("event stream closed")),
            Ok(_) if !self.pending.ends_with('\n') => {
                // Stream ended mid-line; the rest is never coming.
                Err(std::io::Error::other("event stream closed mid-line"))
            }
            Ok(_) => {
                let line = std::mem::take(&mut self.pending);
                Ok(Some(self.apply_line(model, &line)?))
            }
            Err(err) if timed_out(&err) => Ok(None),
            Err(err) => Err(err),
        }
    }

    fn apply_line(&mut self, model: &mut SessionModel, line: &str) -> std::io::Result<bool> {
        let value: serde_json::Value = serde_json::from_str(line)?;
        let sequence = value.get("sequence").and_then(serde_json::Value::as_u64);

        // Events arrive unwrapped — `{"event": ..., "data": ...}` — while
        // replies to requests, including the subscription acknowledgement, are
        // wrapped in `result`. Try the bare form first and fall back, rather
        // than assuming one shape: reading only `result` is why the first
        // version of this saw every event as unrecognised.
        let envelope = serde_json::from_value::<EventEnvelope>(value.clone())
            .ok()
            .or_else(|| {
                value
                    .get("result")
                    .and_then(|result| serde_json::from_value(result.clone()).ok())
            });

        // Acknowledgements and anything else are not failures; a subscriber
        // sees whatever the server chooses to send it.
        let Some(envelope) = envelope else {
            return Ok(false);
        };
        if let Some(sequence) = sequence {
            let expected = self.last_sequence.wrapping_add(1);
            if event_sequence_gap(self.last_sequence, sequence) {
                tracing::warn!(
                    expected,
                    received = sequence,
                    "chrome event gap; resnapshotting"
                );
                self.resnapshot(model)?;
                self.last_sequence = sequence;
                return Ok(true);
            }
            self.last_sequence = sequence;
        }
        Ok(model.apply(&envelope) == super::session_model::Applied::Changed)
    }
}

fn event_sequence_gap(last_sequence: u64, received: u64) -> bool {
    received != last_sequence.wrapping_add(1)
}

/// Everything client-drawn chrome needs to stay current.
///
/// Git is included because `WorkspaceInfo.git` is part of a row, and
/// subscribing is also what tells the server to keep those facts fresh.
fn chrome_subscriptions() -> Vec<Subscription> {
    vec![
        Subscription::WorkspaceCreated {},
        Subscription::WorkspaceUpdated {},
        Subscription::WorkspaceMetadataUpdated {},
        Subscription::WorkspaceGitUpdated {},
        Subscription::WorkspaceRenamed {},
        Subscription::WorkspaceMoved {},
        Subscription::WorkspaceClosed {},
        Subscription::WorkspaceFocused {},
        Subscription::TabCreated {},
        Subscription::TabClosed {},
        Subscription::TabRenamed {},
        Subscription::TabMoved {},
        Subscription::TabFocused {},
        Subscription::PaneCreated {},
        Subscription::PaneClosed {},
        Subscription::PaneUpdated {},
        Subscription::PaneFocused {},
        Subscription::PaneMoved {},
        Subscription::PaneExited {},
        Subscription::PaneAgentDetected {},
    ]
}

/// Whether a reply is an error rather than an acknowledgement.
fn acknowledgement_is_error(ack: &str) -> bool {
    serde_json::from_str::<serde_json::Value>(ack)
        .ok()
        .is_none_or(|value| value.get("error").is_some())
}

/// The subscriptions every server that can serve chrome has always had.
///
/// The fallback when the full set is refused. Losing git updates costs a
/// sidebar its branch and upstream counts; losing the rest would cost it
/// everything.
fn baseline_chrome_subscriptions() -> Vec<Subscription> {
    chrome_subscriptions()
        .into_iter()
        .filter(|subscription| !matches!(subscription, Subscription::WorkspaceGitUpdated {}))
        .collect()
}

/// Whether an error is a read timeout rather than a real failure.
///
/// Platforms disagree on which kind a socket timeout produces, so both are
/// treated as "nothing arrived".
fn timed_out(err: &std::io::Error) -> bool {
    matches!(
        err.kind(),
        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
    )
}

fn unexpected(method: &str, got: &crate::api::schema::ResponseResult) -> std::io::Error {
    std::io::Error::other(format!("{method} answered with {got:?}"))
}

#[cfg(test)]
#[cfg(unix)]
mod tests {
    use super::*;

    #[test]
    fn injected_event_gap_is_detected_and_recovery_converges() {
        let mut model = SessionModel::new();
        let stale = serde_json::from_value(serde_json::json!({
            "workspace_id": "stale", "number": 1, "label": "stale",
            "focused": true, "pane_count": 0, "tab_count": 0,
            "active_tab_id": "stale:tab", "agent_status": "unknown"
        }))
        .expect("stale workspace");
        model.reset_to_snapshot(vec![stale], Vec::new(), Vec::new());

        assert!(event_sequence_gap(1, 3), "sequence 2 was dropped");
        let authoritative = serde_json::from_value(serde_json::json!({
            "workspace_id": "fresh", "number": 1, "label": "fresh",
            "focused": true, "pane_count": 0, "tab_count": 0,
            "active_tab_id": "fresh:tab", "agent_status": "unknown"
        }))
        .expect("authoritative workspace");
        model.reset_to_snapshot(vec![authoritative], Vec::new(), Vec::new());

        assert!(model.workspace("stale").is_none());
        assert_eq!(
            model.workspace("fresh").map(|ws| ws.label.as_str()),
            Some("fresh")
        );
    }

    /// Exercises the whole chain against a real herdr: snapshot, subscribe,
    /// apply. The pieces are unit-tested elsewhere; what this catches is the
    /// wiring between them being wrong — a method name, a params shape, a
    /// response envelope.
    ///
    /// Ignored by default because it spawns a server and needs a built binary.
    /// Run with: `cargo build && cargo test -- --ignored api_chrome`
    ///
    /// `CARGO_BIN_EXE_*` is only defined for integration tests in `tests/`, and
    /// this needs to reach a private module, so the binary is located by path
    /// and the test skips rather than fails when it is not built.
    #[test]
    #[ignore = "spawns a real herdr server"]
    fn tracks_a_live_server() {
        // Short, because a Unix socket path must fit sun_path (~104 bytes) and
        // the usual temp dir plus a descriptive name does not.
        let base = std::path::PathBuf::from("/tmp").join(format!(
            "hac{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
                % 1_000_000
        ));
        std::fs::create_dir_all(base.join("config/herdr")).unwrap();
        std::fs::create_dir_all(base.join("runtime")).unwrap();
        std::fs::write(
            base.join("config/herdr/config.toml"),
            "onboarding = false\n",
        )
        .unwrap();
        let socket = base.join("runtime/h.sock");

        let binary = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("target/debug/herdr");
        if !binary.exists() {
            eprintln!("skipping: {} is not built", binary.display());
            return;
        }

        let mut server = std::process::Command::new(&binary)
            .arg("server")
            .env("XDG_CONFIG_HOME", base.join("config"))
            .env("XDG_RUNTIME_DIR", base.join("runtime"))
            .env("HERDR_SOCKET_PATH", &socket)
            .env_remove("HERDR_CLIENT_SOCKET_PATH")
            .env("SHELL", "/bin/sh")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("spawn server");

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while std::time::Instant::now() < deadline && !socket.exists() {
            std::thread::sleep(std::time::Duration::from_millis(50));
        }

        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let mut model = SessionModel::new();
            let mut source =
                ApiChromeSource::connect(&socket, &mut model).expect("connect and snapshot");
            assert!(
                model.workspaces().is_empty(),
                "a fresh server has no workspaces"
            );

            // Create a workspace out-of-band; the subscription should carry it.
            let created = std::process::Command::new(&binary)
                .args(["workspace", "create", "--label", "tracked"])
                .env("HERDR_SOCKET_PATH", &socket)
                .output()
                .expect("create workspace");
            assert!(created.status.success(), "workspace create failed");

            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
            while std::time::Instant::now() < deadline {
                let _ = source
                    .apply_next(&mut model, std::time::Duration::from_millis(200))
                    .expect("event stream stays open");
                if model.workspaces().iter().any(|ws| ws.label == "tracked") {
                    return;
                }
            }
            panic!(
                "the created workspace never reached the model: {:?}",
                model.workspaces()
            );
        }));

        let _ = server.kill();
        let _ = server.wait();
        let _ = std::fs::remove_dir_all(&base);
        if let Err(panic) = outcome {
            std::panic::resume_unwind(panic);
        }
    }
}
