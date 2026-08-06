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

use std::io::{BufRead, BufReader, Write};
use std::time::Duration;

use interprocess::local_socket::traits::Stream as _;

use super::session_model::SessionModel;
use crate::api::schema::{
    EmptyParams, EventEnvelope, EventsSubscribeParams, Method, Request, Subscription,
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
    ///
    /// Bytes rather than a `String`, and read with `read_until` rather than
    /// `read_line`: `read_line` decodes whatever it has when the read ends, so
    /// a read ending inside a multi-byte character both fails *and* discards
    /// the bytes it consumed — the timeout stops being a no-op and the rest of
    /// the line arrives as garbage. Where a read lands is decided by timing
    /// alone and labels are whatever the user typed, so that is ordinary.
    pending: Vec<u8>,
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
            pending: Vec::new(),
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
        // One call rather than three lists: it carries the split geometry the
        // client cannot infer, and it is a single point in time. Three separate
        // lists can disagree with each other, which shows up as panes belonging
        // to tabs that no longer exist.
        let snapshot = match self.call(Method::SessionSnapshot(EmptyParams::default()), "snap")? {
            crate::api::schema::ResponseResult::SessionSnapshot { snapshot } => snapshot,
            other => return Err(unexpected("session.snapshot", &other)),
        };
        // Destructured exhaustively on purpose: no `..`. Adding a field to the
        // session payload then fails to compile here until someone decides
        // whether the chrome needs it. Three of these were being dropped in
        // silence — the split geometry among them, which is why a projected
        // client drew splits that did not exist.
        let crate::api::schema::SessionSnapshot {
            version: _,
            protocol: _,
            focused_workspace_id: _,
            focused_tab_id: _,
            focused_pane_id: _,
            workspaces,
            tabs,
            panes,
            layouts,
            // Agent state reaches the chrome through `PaneInfo::agent_status`,
            // which every pane above already carries.
            agents: _,
        } = *snapshot;
        model.reset_to_snapshot(workspaces, tabs, panes, layouts);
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
        // A refusal ends the connection: the server writes it and returns from
        // `stream_subscriptions` (`src/api/server.rs`), which drops the stream.
        // So the retry needs a new one. Asking again on the refused stream only
        // ever produced a broken pipe, which made every degradable server look
        // like an unreachable one — this fallback existed but could not run.
        self.events = BufReader::new(crate::ipc::connect_local_stream(&self.socket)?);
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
        match self.events.read_until(b'\n', &mut self.pending) {
            Ok(0) => Err(std::io::Error::other("event stream closed")),
            Ok(_) if !self.pending.ends_with(b"\n") => {
                // Stream ended mid-line; the rest is never coming.
                Err(std::io::Error::other("event stream closed mid-line"))
            }
            Ok(_) => {
                let line = std::mem::take(&mut self.pending);
                match String::from_utf8(line) {
                    Ok(line) => Ok(Some(self.apply_line(model, &line)?)),
                    // Treated like any other line this client cannot read: it
                    // costs what it carried and nothing more, and the hole it
                    // leaves in the sequence is closed by the next event's
                    // resnapshot.
                    Err(err) => {
                        tracing::warn!(%err, "undecodable event line; skipping it");
                        Ok(Some(false))
                    }
                }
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
        // The model folds these, so not subscribing left every worktree change
        // invisible to the sidebar that groups by repository.
        Subscription::WorktreeCreated {},
        Subscription::WorktreeOpened {},
        Subscription::WorktreeRemoved {},
        Subscription::TabCreated {},
        Subscription::TabUpdated {},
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
        // Without this the split geometry is correct exactly once, at the
        // snapshot, and wrong from the next tab or split onward.
        //
        // Agent status has no global subscription — `pane.agent_status_changed`
        // is per pane — so it rides on `pane.updated` above, which the server
        // now emits for it too.
        Subscription::LayoutUpdated {},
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

    /// Every event the server can publish is either watched by the chrome or
    /// explicitly declared irrelevant to it.
    ///
    /// This exists because the same defect landed four times: the model
    /// consumed a subset of what the server published, and the gap was always
    /// silent. `layout.updated` was folded but never subscribed, so the split
    /// geometry was right at the snapshot and wrong from the next split onward.
    /// Nothing failed; the picture was just quietly wrong.
    ///
    /// Adding an event kind now fails here until someone classifies it. That
    /// is the point: the decision becomes deliberate rather than accidental.
    #[test]
    fn every_event_kind_is_either_watched_or_deliberately_ignored() {
        use crate::api::schema::events::KNOWN_EVENT_KINDS;

        /// Events a sidebar has no use for. Each needs a reason, because a
        /// wrong entry here is exactly how the chrome goes stale in silence.
        const NOT_CHROME: &[(&str, &str)] = &[
            (
                "pane.agent_status_changed",
                "has no session-wide form — it is subscribed per pane — so the \
                 server also reports the change on pane.updated",
            ),
            (
                "pane.output_changed",
                "output is pane content, which arrives on the wire; it changes \
                 nothing about the shape of the session",
            ),
        ];

        let subscribed: std::collections::HashSet<String> = chrome_subscriptions()
            .iter()
            .map(|subscription| {
                let value = serde_json::to_value(subscription).expect("subscriptions serialize");
                value
                    .get("type")
                    .and_then(|tag| tag.as_str())
                    .map(str::to_owned)
                    .unwrap_or_else(|| panic!("no tag on {value}"))
            })
            .collect();

        let mut unclassified = Vec::new();
        for kind in KNOWN_EVENT_KINDS {
            let name = kind.dot_name();
            let excused = NOT_CHROME.iter().any(|(excused, _)| *excused == name);
            if !subscribed.contains(name) && !excused {
                unclassified.push(name);
            }
        }
        assert!(
            unclassified.is_empty(),
            "these events are neither watched by the chrome nor listed as \
             irrelevant, so a client drawing its own chrome would silently go \
             stale on them: {unclassified:?}"
        );

        // And the excuse list must not outlive its events.
        let known: std::collections::HashSet<&str> = KNOWN_EVENT_KINDS
            .iter()
            .map(|kind| kind.dot_name())
            .collect();
        let stale: Vec<&str> = NOT_CHROME
            .iter()
            .map(|(name, _)| *name)
            .filter(|name| !known.contains(name))
            .collect();
        assert!(
            stale.is_empty(),
            "these excuses name events that no longer exist: {stale:?}"
        );
    }
    use super::*;
    use crate::client::event_fixture::{
        empty_snapshot, sequenced, snapshot_of, workspace_created, EventStreamFixture, OnSubscribe,
    };

    /// Attaches a source to a fixture, handshake complete and streaming.
    fn attach(fixture: &EventStreamFixture) -> (ApiChromeSource, SessionModel) {
        let mut model = SessionModel::new();
        let source =
            ApiChromeSource::connect(fixture.path(), &mut model).expect("the fixture handshakes");
        fixture.wait_until_subscribed();
        (source, model)
    }

    /// Applies whatever is on the stream until it goes quiet.
    ///
    /// Returns how many reads produced something, so a test can tell "nothing
    /// arrived" from "something arrived and changed nothing".
    fn drain(source: &mut ApiChromeSource, model: &mut SessionModel) -> usize {
        let mut applied = 0;
        while let Some(_outcome) = source
            .apply_next(model, std::time::Duration::from_millis(200))
            .expect("the stream stays open")
        {
            applied += 1;
        }
        applied
    }

    fn labels(model: &SessionModel) -> Vec<String> {
        let mut labels: Vec<String> = model
            .workspaces()
            .iter()
            .map(|workspace| workspace.label.clone())
            .collect();
        labels.sort();
        labels
    }

    /// A hole in the delivery sequence is recovered from, exactly once.
    ///
    /// Events carry a per-connection delivery sequence, and the only sound
    /// recovery from a missing one is to stop trusting the model and take a
    /// fresh snapshot. What matters as much as doing it is doing it *once*: the
    /// resnapshot must re-seed the sequence, or every event after the hole pays
    /// for the same round trip.
    #[test]
    fn a_gap_in_the_sequence_costs_exactly_one_resnapshot() {
        let fixture = EventStreamFixture::start_with("gap", snapshot_of(&["from-snapshot"]));
        let (mut source, mut model) = attach(&fixture);
        assert_eq!(
            fixture.snapshot_count(),
            1,
            "the handshake takes one snapshot"
        );

        fixture.push(sequenced(workspace_created("a"), 1));
        fixture.push(sequenced(workspace_created("b"), 2));
        // 3 through 8 never arrive.
        fixture.push(sequenced(workspace_created("c"), 9));
        fixture.push(sequenced(workspace_created("d"), 10));
        fixture.wait_until_written(4);
        drain(&mut source, &mut model);

        assert_eq!(
            fixture.snapshot_count(),
            2,
            "the hole is recovered from once, not once per event after it"
        );
        // The resnapshot replaces everything, so `a` and `b` are gone with the
        // rest; `c` is the event that triggered it and is covered by it; `d`
        // arrives after and applies normally.
        assert_eq!(
            labels(&model),
            vec!["d".to_owned(), "from-snapshot".to_owned()]
        );
    }

    /// Attaching to a server that has been running for hours must not read as a
    /// gap.
    ///
    /// This client seeds `last_sequence` at 0 and so expects the first event to
    /// be 1. That is only sound because the number is a *delivery* sequence the
    /// server counts per connection — see `stream_subscriptions` in
    /// `src/api/server.rs`, which starts a fresh counter for every subscriber.
    /// If it ever became the event hub's session-wide sequence instead, every
    /// connect and every reconnect would look like a gap and cost a second
    /// snapshot immediately, and nothing else would notice.
    #[test]
    fn the_first_event_of_a_subscription_is_not_a_gap() {
        let fixture = EventStreamFixture::start("first-event");
        let (mut source, mut model) = attach(&fixture);

        fixture.push(sequenced(workspace_created("first"), 1));
        fixture.wait_until_written(1);
        drain(&mut source, &mut model);

        assert_eq!(
            fixture.snapshot_count(),
            1,
            "a fresh subscription starts at 1, so nothing is missing yet"
        );
        assert_eq!(labels(&model), vec!["first".to_owned()]);
    }

    /// A line this client cannot read is not a reason to drop the server.
    ///
    /// On a fork that rebases continuously the server is routinely newer than
    /// the client, so unreadable lines are ordinary. They must cost only what
    /// they carried: the source stays up, and the hole they leave in the
    /// sequence is closed by the same resnapshot any other hole would get —
    /// once, no matter how many unreadable lines caused it.
    #[test]
    fn unreadable_lines_are_survived_and_the_hole_closes_once() {
        let fixture = EventStreamFixture::start_with("junk", snapshot_of(&["from-snapshot"]));
        let (mut source, mut model) = attach(&fixture);

        fixture.push(sequenced(workspace_created("understood"), 1));
        // A reply, which a subscriber can be sent and which is not an event.
        fixture.push_raw("{\"id\":\"x\",\"result\":{\"type\":\"ok\"}}\n");
        // Two events from a newer server, whose kinds mean nothing here.
        for sequence in 2..=3 {
            let line = sequenced(
                serde_json::json!({"event": "pane.teleported", "data": {"type": "pane.teleported"}}),
                sequence,
            );
            fixture.push_raw(format!("{line}\n"));
        }
        fixture.push(sequenced(workspace_created("after"), 4));
        fixture.wait_until_written(5);
        drain(&mut source, &mut model);

        assert_eq!(
            fixture.snapshot_count(),
            2,
            "two unreadable events left one hole, which costs one snapshot"
        );
        // Still live: the next event applies on top of the recovered snapshot.
        fixture.push(sequenced(workspace_created("later"), 5));
        fixture.wait_until_written(1);
        drain(&mut source, &mut model);
        assert_eq!(
            labels(&model),
            vec!["from-snapshot".to_owned(), "later".to_owned()],
            "the source survived the junk and kept applying"
        );
    }

    /// A read that times out mid-line must be a no-op, not a loss.
    ///
    /// The bytes are already off the socket by then, so dropping them corrupts
    /// not just that event but every one after it — the stream never realigns.
    #[test]
    fn a_line_split_by_a_timeout_is_applied_whole() {
        let fixture = EventStreamFixture::start("split-line");
        let (mut source, mut model) = attach(&fixture);

        let line = format!("{}\n", sequenced(workspace_created("halved"), 1));
        let (head, tail) = line.split_at(line.len() / 2);
        fixture.push_raw(head);
        fixture.wait_until_written(1);

        assert!(
            source
                .apply_next(&mut model, std::time::Duration::from_millis(50))
                .expect("half a line is not a dead stream")
                .is_none(),
            "half an event is not an event"
        );

        fixture.push_raw(tail);
        fixture.wait_until_written(1);
        drain(&mut source, &mut model);

        assert_eq!(
            labels(&model),
            vec!["halved".to_owned()],
            "the two halves make one event"
        );
    }

    /// The same, cut in the middle of a character rather than between two.
    ///
    /// Labels are whatever the user typed, so a line carrying one is routinely
    /// not ASCII, and the byte a read stops on is chosen by timing alone.
    /// Decoding what has arrived so far as text is therefore a decision about
    /// where a network read is allowed to land, and it must be "anywhere".
    #[test]
    fn a_line_split_inside_a_character_is_applied_whole() {
        let fixture = EventStreamFixture::start("split-character");
        let (mut source, mut model) = attach(&fixture);

        let line = format!("{}\n", sequenced(workspace_created("работа"), 1));
        let bytes = line.as_bytes();
        // Land inside the first Cyrillic character of the label.
        let cut = line.find('р').expect("the label is on the line") + 1;
        assert!(
            !line.is_char_boundary(cut),
            "the cut has to be inside a character for this to test anything"
        );

        fixture.push_raw(&bytes[..cut]);
        fixture.wait_until_written(1);

        assert!(
            source
                .apply_next(&mut model, std::time::Duration::from_millis(50))
                .expect("a read landing mid-character is not a dead stream")
                .is_none(),
            "half an event is not an event"
        );

        fixture.push_raw(&bytes[cut..]);
        fixture.wait_until_written(1);
        drain(&mut source, &mut model);

        assert_eq!(
            labels(&model),
            vec!["работа".to_owned()],
            "the two halves make one event"
        );
    }

    /// A server that refuses the full subscription still gets a client.
    ///
    /// Version skew is ordinary under federation — joining machines is the
    /// whole point, and they do not upgrade together. A server that does not
    /// know one subscription must cost this client that subscription, not the
    /// whole feed.
    #[test]
    fn a_refused_subscription_degrades_to_the_baseline() {
        let baseline = baseline_chrome_subscriptions().len();
        assert!(
            baseline < chrome_subscriptions().len(),
            "the fallback has to ask for less, or there is nothing to fall back to"
        );
        let fixture = EventStreamFixture::start_refusing(
            "refuses-full",
            OnSubscribe::RefuseLargerThan(baseline),
        );

        let mut model = SessionModel::new();
        let source = ApiChromeSource::connect(fixture.path(), &mut model)
            .expect("a refused subscription is recoverable, not fatal");
        fixture.wait_until_subscribed();
        drop(source);

        let offered = fixture.subscription_sizes();
        assert_eq!(
            offered.len(),
            2,
            "the client asks once in full and once smaller, got {offered:?}"
        );
        assert!(
            offered[1] < offered[0],
            "the second attempt has to ask for strictly less, got {offered:?}"
        );
    }

    /// A server that refuses even the baseline is a failure to connect, not a
    /// client that attaches and then silently never updates.
    #[test]
    fn a_server_that_refuses_everything_fails_the_connect() {
        let fixture = EventStreamFixture::start_refusing("refuses-all", OnSubscribe::Refuse);
        let mut model = SessionModel::new();

        let outcome = ApiChromeSource::connect(fixture.path(), &mut model);

        assert!(
            outcome.is_err(),
            "attaching to a server that will send nothing has to be an error"
        );
    }

    /// The snapshot the fixture hands back is the one the model ends up with,
    /// which the tests above all rest on.
    #[test]
    fn the_handshake_snapshot_reaches_the_model() {
        let fixture = EventStreamFixture::start_with("handshake", snapshot_of(&["one", "two"]));
        let (_source, model) = attach(&fixture);

        assert_eq!(labels(&model), vec!["one".to_owned(), "two".to_owned()]);
        assert_eq!(empty_snapshot().workspaces.len(), 0);
    }

    #[test]
    fn injected_event_gap_is_detected_and_recovery_converges() {
        let mut model = SessionModel::new();
        let stale = serde_json::from_value(serde_json::json!({
            "workspace_id": "stale", "number": 1, "label": "stale",
            "focused": true, "pane_count": 0, "tab_count": 0,
            "active_tab_id": "stale:tab", "agent_status": "unknown"
        }))
        .expect("stale workspace");
        model.reset_to_snapshot(vec![stale], Vec::new(), Vec::new(), Vec::new());

        assert!(event_sequence_gap(1, 3), "sequence 2 was dropped");
        let authoritative = serde_json::from_value(serde_json::json!({
            "workspace_id": "fresh", "number": 1, "label": "fresh",
            "focused": true, "pane_count": 0, "tab_count": 0,
            "active_tab_id": "fresh:tab", "agent_status": "unknown"
        }))
        .expect("authoritative workspace");
        model.reset_to_snapshot(vec![authoritative], Vec::new(), Vec::new(), Vec::new());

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
