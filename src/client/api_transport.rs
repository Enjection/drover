//! Per-handle JSON API transport for client-owned semantic actions.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::sync::{mpsc, Arc, RwLock};

use crate::app::ApiRequestTransport;
use crate::client::per_server::TargetedRequest;

const LOCAL_HANDLE: &str = "local";

#[derive(Clone)]
pub struct ClientApiRoute {
    selected: Arc<RwLock<String>>,
}

impl ClientApiRoute {
    pub fn select(&self, handle: &str) {
        let mut selected = self
            .selected
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *selected = handle.to_string();
    }

    fn selected(&self) -> String {
        self.selected
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }
}

pub struct ClientApiTransport {
    /// Shared so a connection added after startup can be reached.
    ///
    /// The map used to be fixed at construction, which meant a server attached
    /// from the sidebar could be drawn but never asked for anything — every
    /// request to it answered "unknown server handle".
    peers: Arc<RwLock<HashMap<String, PathBuf>>>,
    route: ClientApiRoute,
    /// One sender per server, each feeding a thread that owns the round trips
    /// to it. Created on first use and kept for the life of the client.
    ///
    /// Per server rather than one for all of them: a peer that has gone away
    /// costs a connect timeout per request, and that must not become every
    /// other server's problem.
    outbound: HashMap<String, mpsc::Sender<TargetedRequest<crate::api::schema::Request>>>,
}

/// Lets the chrome register a peer with an already-installed transport.
#[derive(Clone)]
pub struct ClientApiPeers {
    peers: Arc<RwLock<HashMap<String, PathBuf>>>,
}

impl ClientApiPeers {
    pub fn insert(&self, handle: String, api_socket: PathBuf) {
        self.peers
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(handle, api_socket);
    }

    pub fn remove(&self, handle: &str) {
        self.peers
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(handle);
    }
}

impl ClientApiTransport {
    pub fn new(
        peers: impl IntoIterator<Item = (String, PathBuf)>,
    ) -> (Self, ClientApiRoute, ClientApiPeers) {
        let peers = peers.into_iter().collect::<HashMap<_, _>>();
        let selected = peers.keys().next().cloned().unwrap_or_default();
        let peers = Arc::new(RwLock::new(peers));
        let route = ClientApiRoute {
            selected: Arc::new(RwLock::new(selected)),
        };
        let registry = ClientApiPeers {
            peers: Arc::clone(&peers),
        };
        (
            Self {
                peers,
                route: route.clone(),
                outbound: HashMap::new(),
            },
            route,
            registry,
        )
    }

    fn peer_socket(&self, handle: &str) -> Option<PathBuf> {
        self.peers
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(handle)
            .cloned()
    }

    fn knows(&self, handle: &str) -> bool {
        self.peers
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .contains_key(handle)
    }

    fn dispatch_request(
        &self,
        requested_handle: &str,
        request: crate::api::schema::Request,
    ) -> String {
        let request_id = request.id.clone();
        match self
            .resolve(requested_handle, request)
            .and_then(|targeted| {
                let socket = self
                    .peer_socket(&targeted.handle)
                    .ok_or_else(|| format!("unknown server handle {:?}", targeted.handle))?;
                call(&socket, &targeted.request).map_err(|err| err.to_string())
            }) {
            Ok(response) => {
                // Callers of the runtime mutations discard the response, so a
                // refusal here is invisible: the click is hit-tested, the
                // request is sent, nothing happens, and nothing says why.
                if let Ok(parsed) = serde_json::from_str::<serde_json::Value>(&response) {
                    if let Some(error) = parsed.get("error") {
                        tracing::warn!(
                            handle = %requested_handle,
                            %error,
                            "a federated server refused a client action"
                        );
                    }
                }
                response
            }
            Err(message) => {
                tracing::warn!(
                    handle = %requested_handle,
                    %message,
                    "could not deliver a client action to its server"
                );
                error_response(request_id, message)
            }
        }
    }

    fn resolve(
        &self,
        requested_handle: &str,
        request: crate::api::schema::Request,
    ) -> Result<TargetedRequest<crate::api::schema::Request>, String> {
        let mut value = serde_json::to_value(&request).map_err(|err| err.to_string())?;
        let qualified = qualified_handle(&value, &|handle: &str| self.knows(handle));
        let handle = if requested_handle != LOCAL_HANDLE {
            requested_handle.to_string()
        } else {
            qualified.unwrap_or_else(|| self.route.selected())
        };
        strip_qualified_ids(&mut value, &handle);
        let request = serde_json::from_value(value).map_err(|err| err.to_string())?;
        Ok(TargetedRequest::new(handle, request))
    }
}

impl ClientApiTransport {
    /// Hands a request to the thread that owns round trips to its server.
    ///
    /// Returns as soon as the request is queued. Callers of the runtime
    /// mutations discard the response, and the price of waiting for it was the
    /// client's own event loop: a full round trip per click, focus change and
    /// menu action, and a peer that had gone away cost the whole connect
    /// timeout before the next frame could be drawn.
    ///
    /// Anything that reads the answer asks for it explicitly, through
    /// [`ApiRequestTransport::dispatch_awaiting`].
    fn queue_request(&mut self, requested_handle: &str, request: crate::api::schema::Request) {
        let request_id = request.id.clone();
        let targeted = match self.resolve(requested_handle, request) {
            Ok(targeted) => targeted,
            Err(message) => {
                tracing::warn!(handle = %requested_handle, %message, "could not route a client action");
                return;
            }
        };
        let handle = targeted.handle.clone();
        let sender = match self.outbound.get(&handle) {
            Some(sender) => sender,
            None => {
                let peers = Arc::clone(&self.peers);
                let (tx, rx) = mpsc::channel::<TargetedRequest<crate::api::schema::Request>>();
                let worker_handle = handle.clone();
                // Detached on purpose: the queue closes when the transport is
                // dropped, which is when the client is going away anyway.
                std::thread::Builder::new()
                    .name(format!("herdr-api-{worker_handle}"))
                    .spawn(move || {
                        while let Ok(targeted) = rx.recv() {
                            let socket = peers
                                .read()
                                .unwrap_or_else(|poisoned| poisoned.into_inner())
                                .get(&targeted.handle)
                                .cloned();
                            let Some(socket) = socket else {
                                tracing::warn!(
                                    handle = %targeted.handle,
                                    "dropped a client action for an unknown server"
                                );
                                continue;
                            };
                            match call(&socket, &targeted.request) {
                                Ok(response) => report_refusal(&targeted.handle, &response),
                                Err(err) => tracing::warn!(
                                    handle = %targeted.handle,
                                    error = %err,
                                    "could not deliver a client action to its server"
                                ),
                            }
                        }
                    })
                    .expect("spawning an api worker thread");
                self.outbound.entry(handle.clone()).or_insert(tx)
            }
        };
        if sender.send(targeted).is_err() {
            tracing::warn!(
                handle = %handle,
                id = %request_id,
                "the api worker for this server has stopped"
            );
        }
    }
}

/// Logs a server refusing an action, which is otherwise invisible.
///
/// Callers discard the response, so a refusal shows up as the click simply
/// doing nothing, with nothing saying why.
fn report_refusal(handle: &str, response: &str) {
    if let Ok(parsed) = serde_json::from_str::<serde_json::Value>(response) {
        if let Some(error) = parsed.get("error") {
            tracing::warn!(%handle, %error, "a federated server refused a client action");
        }
    }
}

impl ApiRequestTransport for ClientApiTransport {
    fn dispatch(&mut self, handle: &str, request: crate::api::schema::Request) -> String {
        let id = request.id.clone();
        self.queue_request(handle, request);
        serde_json::json!({"id": id, "result": {"type": "queued"}}).to_string()
    }

    fn dispatch_awaiting(&mut self, handle: &str, request: crate::api::schema::Request) -> String {
        self.dispatch_request(handle, request)
    }

    fn dispatch_deferred(
        &mut self,
        handle: &str,
        request: crate::api::schema::Request,
    ) -> Option<String> {
        Some(self.dispatch_request(handle, request))
    }
}

/// Takes a predicate rather than the map, so the caller can hold the lock for
/// as short a time as each lookup needs.
fn qualified_handle(value: &serde_json::Value, knows: &dyn Fn(&str) -> bool) -> Option<String> {
    match value {
        serde_json::Value::Object(fields) => fields.iter().find_map(|(key, value)| {
            if key.ends_with("_id") {
                let candidate = value.as_str()?.split_once('/')?.0;
                if knows(candidate) {
                    return Some(candidate.to_string());
                }
            }
            qualified_handle(value, knows)
        }),
        serde_json::Value::Array(values) => values
            .iter()
            .find_map(|value| qualified_handle(value, knows)),
        _ => None,
    }
}

fn strip_qualified_ids(value: &mut serde_json::Value, handle: &str) {
    match value {
        serde_json::Value::Object(fields) => {
            for (key, value) in fields {
                if key.ends_with("_id") {
                    if let Some(id) = value.as_str().and_then(|id| {
                        id.strip_prefix(handle)
                            .and_then(|rest| rest.strip_prefix('/'))
                    }) {
                        *value = serde_json::Value::String(id.to_string());
                        continue;
                    }
                }
                strip_qualified_ids(value, handle);
            }
        }
        serde_json::Value::Array(values) => {
            for value in values {
                strip_qualified_ids(value, handle);
            }
        }
        _ => {}
    }
}

fn call(
    socket: &std::path::Path,
    request: &crate::api::schema::Request,
) -> std::io::Result<String> {
    let mut stream = crate::ipc::connect_local_stream(socket)?;
    serde_json::to_writer(&mut stream, request)?;
    stream.write_all(b"\n")?;
    stream.flush()?;
    let mut response = String::new();
    BufReader::new(stream).read_line(&mut response)?;
    Ok(response)
}

fn error_response(id: String, message: String) -> String {
    serde_json::json!({
        "id": id,
        "error": {"code": "server_transport_unavailable", "message": message}
    })
    .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::schema::{Method, Request, WorkspaceTarget, WorktreeRemoveParams};
    use std::os::unix::net::UnixListener;
    use std::sync::mpsc;
    use std::time::Duration;

    fn fixture_server(label: &str) -> (PathBuf, mpsc::Receiver<serde_json::Value>) {
        fixture_server_answering_after(label, std::time::Duration::ZERO)
    }

    /// A server that takes its time, the way a peer across a WAN does.
    fn fixture_server_answering_after(
        label: &str,
        delay: std::time::Duration,
    ) -> (PathBuf, mpsc::Receiver<serde_json::Value>) {
        fixture_server_for(label, delay, 1)
    }

    fn fixture_server_for(
        label: &str,
        delay: std::time::Duration,
        requests: usize,
    ) -> (PathBuf, mpsc::Receiver<serde_json::Value>) {
        let path = std::env::temp_dir().join(format!(
            "herdr-client-api-{}-{label}.sock",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&path);
        let listener = UnixListener::bind(&path).expect("bind fixture API");
        let (tx, rx) = mpsc::channel();
        let cleanup = path.clone();
        std::thread::spawn(move || {
            for _ in 0..requests {
                let Ok((mut stream, _)) = listener.accept() else {
                    break;
                };
                let mut line = String::new();
                if BufReader::new(stream.try_clone().expect("clone fixture stream"))
                    .read_line(&mut line)
                    .is_err()
                {
                    break;
                }
                let request: serde_json::Value = serde_json::from_str(&line).expect("fixture JSON");
                tx.send(request.clone()).expect("record fixture request");
                std::thread::sleep(delay);
                let response = serde_json::json!({"id": request["id"], "result": {}});
                let _ = writeln!(stream, "{response}");
            }
            let _ = std::fs::remove_file(cleanup);
        });
        (path, rx)
    }

    fn focus(id: &str, workspace_id: &str) -> Request {
        Request {
            id: id.into(),
            method: Method::WorkspaceFocus(WorkspaceTarget {
                workspace_id: workspace_id.into(),
            }),
        }
    }

    /// A client action must not stop the client.
    ///
    /// `dispatch` opened a connection and waited for the reply on whatever
    /// thread called it — which is the loop that reads input and draws frames.
    /// Every click, focus change and menu action cost a full round trip to the
    /// owning server before the next frame could be drawn, and a peer that had
    /// gone away cost the whole timeout.
    #[test]
    fn a_dispatched_action_does_not_wait_for_the_server_to_answer() {
        let (socket, seen) = fixture_server_answering_after("slow", Duration::from_millis(1500));
        let (mut transport, route, _peers) =
            ClientApiTransport::new([("slow".to_string(), socket)]);
        route.select("slow");

        let started = std::time::Instant::now();
        let _ = transport.dispatch("local", focus("focus", "w1"));
        let elapsed = started.elapsed();

        assert!(
            elapsed < Duration::from_millis(300),
            "dispatch blocked the caller for {elapsed:?}"
        );
        assert_eq!(
            seen.recv_timeout(Duration::from_secs(5))
                .expect("the request still has to arrive")["method"],
            "workspace.focus"
        );
    }

    /// Order is the whole contract of a mutation stream: two focus changes
    /// applied backwards leave the wrong space selected.
    #[test]
    fn dispatched_actions_reach_one_server_in_the_order_they_were_made() {
        let (socket, seen) = fixture_server_for("ordered", Duration::from_millis(60), 3);
        let (mut transport, route, _peers) =
            ClientApiTransport::new([("ordered".to_string(), socket)]);
        route.select("ordered");

        for id in ["first", "second", "third"] {
            let _ = transport.dispatch("local", focus(id, "w1"));
        }

        let mut ids = Vec::new();
        for _ in 0..3 {
            ids.push(
                seen.recv_timeout(Duration::from_secs(5))
                    .expect("every request arrives")["id"]
                    .as_str()
                    .expect("id is a string")
                    .to_string(),
            );
        }
        assert_eq!(ids, ["first", "second", "third"]);
    }

    /// One server going away must not stall the others.
    ///
    /// A peer that has gone costs a connect timeout on every request to it.
    /// Sharing one queue across servers would put that timeout in front of
    /// every other server's actions — the federated sidebar would freeze
    /// because one machine was unplugged.
    #[test]
    fn a_server_that_stopped_answering_does_not_hold_up_another() {
        let (slow, _slow_seen) =
            fixture_server_for("isolated-slow", Duration::from_millis(1500), 2);
        let (quick, quick_seen) = fixture_server_for("isolated-quick", Duration::ZERO, 2);
        let (mut transport, route, _peers) =
            ClientApiTransport::new([("slow".to_string(), slow), ("quick".to_string(), quick)]);

        // Two for the slow one first, so its queue is genuinely backed up.
        route.select("slow");
        let _ = transport.dispatch("local", focus("slow-1", "w1"));
        let _ = transport.dispatch("local", focus("slow-2", "w1"));
        route.select("quick");
        let _ = transport.dispatch("local", focus("quick-1", "w1"));

        let seen = quick_seen
            .recv_timeout(Duration::from_millis(800))
            .expect("the reachable server answers on its own schedule");
        assert_eq!(seen["id"], "quick-1");
    }

    #[test]
    fn immediate_and_deferred_requests_reach_the_designated_server() {
        let (socket_a, seen_a) = fixture_server("a");
        let (socket_b, seen_b) = fixture_server("b");
        let (mut transport, route, _peers) =
            ClientApiTransport::new([("a".to_string(), socket_a), ("b".to_string(), socket_b)]);

        route.select("a");
        let _ = transport.dispatch(
            "local",
            Request {
                id: "focus".into(),
                method: Method::WorkspaceFocus(WorkspaceTarget {
                    workspace_id: "b/w9".into(),
                }),
            },
        );
        route.select("b");
        let _ = transport.dispatch_deferred(
            "local",
            Request {
                id: "remove".into(),
                method: Method::WorktreeRemove(WorktreeRemoveParams {
                    workspace_id: "a/w2".into(),
                    force: false,
                }),
            },
        );

        let request_b = seen_b.recv().expect("B request");
        assert_eq!(request_b["method"], "workspace.focus");
        assert_eq!(request_b["params"]["workspace_id"], "w9");
        let request_a = seen_a.recv().expect("A request");
        assert_eq!(request_a["method"], "worktree.remove");
        assert_eq!(request_a["params"]["workspace_id"], "w2");
    }
}
