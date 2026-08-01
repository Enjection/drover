//! Bringing a remote server's API socket to this machine.
//!
//! A federated sidebar needs to read another machine's session over the JSON
//! API, and that API is a unix socket. OpenSSH forwards unix sockets natively,
//! so the whole job is: find out where the socket is over there, pick a short
//! path for it over here, and keep the tunnel up for as long as the client runs.
//!
//! The remote path is **asked for**, never assumed. It depends on the remote's
//! session name, XDG settings and home directory, and a guessed path that is
//! wrong reads as "server not running" — which would send someone looking in
//! the wrong place entirely.

use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// How long to wait for a forwarded socket to appear.
const FORWARD_TIMEOUT: Duration = Duration::from_secs(15);

/// How long ssh may spend establishing a connection before giving up.
///
/// Without this, a destination that does not answer — a typo in the host, a
/// machine that is off, a blocked port — hangs the TCP connect for the OS
/// default, well over a minute. Peer resolution runs during client startup and
/// before logging is set up, so herdr simply sits there drawing nothing and
/// saying nothing. `BatchMode` alone does not bound this; it only stops
/// prompts.
const SSH_CONNECT_TIMEOUT_SECS: u64 = 8;

/// Tunnels held for the process's lifetime.
///
/// A forward is only useful while the client is running and must not outlive
/// it, so the children are kept here and killed on drop. Leaking `ssh -N`
/// processes would leave sockets bound and confuse the next run.
static FORWARDS: Mutex<Vec<Forward>> = Mutex::new(Vec::new());

struct Forward {
    child: Child,
    sockets: Vec<PathBuf>,
}

impl Drop for Forward {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        for socket in &self.sockets {
            let _ = std::fs::remove_file(socket);
        }
    }
}

/// Forwards a remote session's API socket and returns its local path.
pub fn forward_api_socket(destination: &str, session: Option<&str>) -> Result<PathBuf, String> {
    let remote_socket = remote_api_socket(destination, session)?;
    let local_socket = local_socket_path(destination, session);
    let remote_client_socket = crate::server::socket_paths::derive_client_socket_from_api_socket(
        std::path::Path::new(&remote_socket),
    );
    let local_client_socket =
        crate::server::socket_paths::derive_client_socket_from_api_socket(&local_socket);
    for socket in [&local_socket, &local_client_socket] {
        let _ = std::fs::remove_file(socket);
    }
    if let Some(parent) = local_socket.parent() {
        let _ = std::fs::create_dir_all(parent);
    }

    let child = Command::new("ssh")
        .arg("-N")
        .arg("-o")
        .arg("BatchMode=yes")
        .arg("-o")
        .arg(format!("ConnectTimeout={SSH_CONNECT_TIMEOUT_SECS}"))
        .arg("-o")
        .arg("ExitOnForwardFailure=yes")
        .arg("-L")
        .arg(format!("{}:{remote_socket}", local_socket.display()))
        .arg("-L")
        .arg(format!(
            "{}:{}",
            local_client_socket.display(),
            remote_client_socket.display()
        ))
        .arg(destination)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|err| format!("could not start ssh forward to {destination}: {err}"))?;

    let forward = Forward {
        child,
        sockets: vec![local_socket.clone(), local_client_socket.clone()],
    };
    let deadline = Instant::now() + FORWARD_TIMEOUT;
    while Instant::now() < deadline {
        if local_socket.exists() && local_client_socket.exists() {
            if let Ok(mut held) = FORWARDS.lock() {
                held.push(forward);
            }
            return Ok(local_socket);
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    // Dropping kills the child, so a forward that never came up leaves nothing
    // behind.
    drop(forward);
    Err(format!(
        "ssh API and client forwards to {destination} did not appear within {}s",
        FORWARD_TIMEOUT.as_secs()
    ))
}

/// Explains why listing sessions on a remote failed.
///
/// ssh reports its own failures as 255, so an unreachable host and a host
/// missing herdr are different problems with different fixes. Blaming the
/// install for a mistyped address sends the reader the wrong way entirely —
/// which is exactly what happened.
fn describe_listing_failure(destination: &str, code: Option<i32>, stderr: &str) -> String {
    if code == Some(255) {
        let detail = stderr.lines().next_back().unwrap_or("").trim();
        return if detail.is_empty() {
            format!("could not reach {destination} over ssh")
        } else {
            format!("could not reach {destination} over ssh: {detail}")
        };
    }
    let status = code.map_or_else(
        || "terminated by signal".to_string(),
        |c| format!("exit status: {c}"),
    );
    format!("{destination} could not list sessions ({status}); is herdr installed there?")
}

/// Asks the remote herdr where its API socket is.
fn remote_api_socket(destination: &str, session: Option<&str>) -> Result<String, String> {
    let output = Command::new("ssh")
        .arg("-o")
        .arg("BatchMode=yes")
        .arg("-o")
        .arg(format!("ConnectTimeout={SSH_CONNECT_TIMEOUT_SECS}"))
        .arg(destination)
        .arg(REMOTE_SESSION_LIST_COMMAND)
        .stdin(Stdio::null())
        .output()
        .map_err(|err| format!("could not query {destination}: {err}"))?;
    if !output.status.success() {
        return Err(describe_listing_failure(
            destination,
            output.status.code(),
            &String::from_utf8_lossy(&output.stderr),
        ));
    }
    let listing: SessionListing = serde_json::from_slice(&output.stdout)
        .map_err(|err| format!("{destination} returned an unreadable session list: {err}"))?;

    let wanted = session.unwrap_or(crate::session::DEFAULT_SESSION_NAME);
    listing
        .sessions
        .into_iter()
        .find(|entry| entry.name == wanted)
        .map(|entry| entry.socket_path)
        .ok_or_else(|| format!("{destination} has no session named {wanted}"))
}

/// Run on the remote to locate its socket.
///
/// Tries the installed path first because `--remote` puts it there and it is
/// commonly absent from a non-interactive `PATH`, then falls back to whatever
/// `PATH` offers.
const REMOTE_SESSION_LIST_COMMAND: &str =
    "if [ -x \"$HOME/.local/bin/herdr\" ]; then \"$HOME/.local/bin/herdr\" session list --json; \
     else herdr session list --json; fi";

#[derive(serde::Deserialize)]
struct SessionListing {
    sessions: Vec<SessionEntry>,
}

#[derive(serde::Deserialize)]
struct SessionEntry {
    name: String,
    socket_path: String,
}

/// Where to put the local end of the tunnel.
///
/// Kept short deliberately: `sun_path` is about 104 bytes, and a destination
/// plus a session name in a long directory overruns it, which fails as a
/// confusing bind error rather than as anything about names.
fn local_socket_path(destination: &str, session: Option<&str>) -> PathBuf {
    let mut key = String::new();
    for ch in destination.chars().chain(
        session
            .iter()
            .flat_map(|s| std::iter::once('-').chain(s.chars())),
    ) {
        if ch.is_ascii_alphanumeric() {
            key.push(ch);
        } else if !key.ends_with('-') {
            key.push('-');
        }
    }
    let key: String = key.trim_matches('-').chars().take(24).collect();
    std::env::temp_dir().join(format!("herdr-fed-{key}-{}.sock", std::process::id()))
}

/// Drops every forward, killing its ssh child.
///
/// Process exit does this anyway; kept for a caller that wants the tunnels gone
/// before then.
#[allow(dead_code)]
pub fn shutdown_forwards() {
    if let Ok(mut held) = FORWARDS.lock() {
        held.clear();
    }
}

#[cfg(test)]
mod tests {

    /// A host that cannot be reached must not be reported as a missing install.
    ///
    /// The two have different fixes — check the address versus install herdr —
    /// and a mistyped address is by far the likelier of the two. Reporting it
    /// as a missing install sent a real debugging session the wrong way.
    #[test]
    fn an_unreachable_host_is_not_blamed_on_a_missing_install() {
        let unreachable = super::describe_listing_failure(
            "root@10.0.0.1",
            Some(255),
            "ssh: connect to host 10.0.0.1 port 22: Operation timed out\n",
        );
        assert!(
            unreachable.contains("could not reach root@10.0.0.1"),
            "{unreachable}"
        );
        assert!(
            unreachable.contains("Operation timed out"),
            "ssh's own words are the useful part: {unreachable}"
        );
        assert!(
            !unreachable.contains("installed"),
            "an unreachable host says nothing about the install: {unreachable}"
        );

        // A host that answered but could not run herdr is the other case.
        let missing = super::describe_listing_failure("root@10.0.0.1", Some(127), "");
        assert!(missing.contains("is herdr installed there?"), "{missing}");
    }
    use super::*;

    /// The socket path must fit `sun_path`, whatever the destination looks
    /// like. Overrunning it fails as an opaque bind error.
    #[test]
    fn local_socket_paths_stay_short_enough_to_bind() {
        let long = "someone@a-very-long-hostname.example.internal.corp.net";
        let path = local_socket_path(long, Some("a-long-session-name-as-well"));
        assert!(
            path.as_os_str().len() < 104,
            "{} is {} bytes",
            path.display(),
            path.as_os_str().len()
        );
    }

    /// Two destinations must not share a socket, or federating both would have
    /// one quietly shadow the other.
    #[test]
    fn different_destinations_get_different_sockets() {
        assert_ne!(
            local_socket_path("root@a", None),
            local_socket_path("root@b", None)
        );
        assert_ne!(
            local_socket_path("root@a", Some("one")),
            local_socket_path("root@a", Some("two"))
        );
    }

    /// Punctuation in a destination must not reach the filename.
    #[test]
    fn a_destination_is_reduced_to_a_safe_name() {
        let path = local_socket_path("root@10.0.0.1", None);
        let name = path.file_name().and_then(|n| n.to_str()).expect("a name");
        assert!(
            name.chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '.' || c == '_'),
            "unexpected characters in {name}"
        );
    }
}
