//! Per-handle JSON API transport for client-owned semantic actions.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::sync::{Arc, RwLock};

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

impl ApiRequestTransport for ClientApiTransport {
    fn dispatch(&mut self, handle: &str, request: crate::api::schema::Request) -> String {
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

    fn fixture_server(label: &str) -> (PathBuf, mpsc::Receiver<serde_json::Value>) {
        let path = std::env::temp_dir().join(format!(
            "herdr-client-api-{}-{label}.sock",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&path);
        let listener = UnixListener::bind(&path).expect("bind fixture API");
        let (tx, rx) = mpsc::channel();
        let cleanup = path.clone();
        std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept fixture API");
            let mut line = String::new();
            BufReader::new(stream.try_clone().expect("clone fixture stream"))
                .read_line(&mut line)
                .expect("read fixture request");
            let request: serde_json::Value = serde_json::from_str(&line).expect("fixture JSON");
            tx.send(request.clone()).expect("record fixture request");
            let response = serde_json::json!({"id": request["id"], "result": {}});
            writeln!(stream, "{response}").expect("write fixture response");
            let _ = std::fs::remove_file(cleanup);
        });
        (path, rx)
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
