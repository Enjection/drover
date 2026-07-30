//! How a client reaches a herdr server.
//!
//! A transport's whole contract is: *make a local endpoint appear that speaks
//! the herdr wire protocol*. SSH already works this way — it forwards a socket
//! and bridges stdio on the far side — so the client itself only ever speaks to
//! a local socket and knows nothing about how it got there.
//!
//! Naming that contract explicitly is what lets a second transport (a
//! container, a different tunnel, a test fixture) be added by implementing one
//! trait rather than by threading a new case through the client.
//!
//! This module deliberately does **not** depend on `crate::remote`. SSH is one
//! implementation of the seam, not its definition, and the seam must build on
//! platforms where SSH support is compiled out.

// Nothing routes through this seam yet — `--remote` still owns connection
// setup. Landed with its tests first so the shape is reviewable before the
// client is rewired onto it, which is the change that would otherwise bundle a
// seam design and a behavioural change into one diff.
#![allow(dead_code)]

use std::path::{Path, PathBuf};

/// Where a transport made the wire protocol available.
///
/// Opaque on purpose. A Unix domain socket is a filesystem path, but a Windows
/// local socket is a namespaced pipe rather than a path, so the seam must not
/// harden into `PathBuf` the way `--remote` did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Endpoint {
    inner: EndpointInner,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum EndpointInner {
    /// A filesystem path, as Unix domain sockets use.
    Path(PathBuf),
    /// A namespaced name, as Windows local sockets use.
    Named(String),
}

impl Endpoint {
    pub fn path(path: impl Into<PathBuf>) -> Self {
        Self {
            inner: EndpointInner::Path(path.into()),
        }
    }

    pub fn named(name: impl Into<String>) -> Self {
        Self {
            inner: EndpointInner::Named(name.into()),
        }
    }

    /// The filesystem path, when this endpoint is one.
    pub fn as_path(&self) -> Option<&Path> {
        match &self.inner {
            EndpointInner::Path(path) => Some(path),
            EndpointInner::Named(_) => None,
        }
    }

    /// The namespaced name, when this endpoint is one.
    pub fn as_name(&self) -> Option<&str> {
        match &self.inner {
            EndpointInner::Named(name) => Some(name),
            EndpointInner::Path(_) => None,
        }
    }
}

impl std::fmt::Display for Endpoint {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.inner {
            EndpointInner::Path(path) => write!(f, "{}", path.display()),
            EndpointInner::Named(name) => write!(f, "{name}"),
        }
    }
}

/// Roughly how far away a transport's server is.
///
/// Coarse on purpose: the only decision this drives is whether a client should
/// prefer diffed output and avoid chatty round trips, and that is a question of
/// order of magnitude, not milliseconds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LatencyClass {
    /// Same machine. Round trips are effectively free.
    Local,
    /// Another machine. Round trips are visible to a user.
    Remote,
}

/// What a transport can do, so callers can say something true about failures.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TransportCaps {
    /// Whether reconnecting can happen without asking the user for anything —
    /// a passphrase, a touch of a hardware key, a password prompt.
    pub reconnect_without_prompt: bool,
    pub latency: LatencyClass,
    /// Whether this transport can install or upgrade herdr on the far side.
    ///
    /// This is what makes a protocol mismatch actionable or not. `--remote`
    /// provisions, so "upgrade the server" is advice a user can act on;
    /// a transport that merely attaches to something already running cannot,
    /// and telling the user to retry would waste their time.
    pub can_provision: bool,
}

impl TransportCaps {
    pub fn local() -> Self {
        Self {
            reconnect_without_prompt: true,
            latency: LatencyClass::Local,
            can_provision: false,
        }
    }
}

/// Makes a local endpoint appear that speaks the herdr wire protocol.
pub trait Transport: Send + Sync {
    /// Establishes the endpoint, or returns it if it already exists.
    ///
    /// Must be idempotent: reconnect logic calls this without first checking
    /// whether a previous attempt left something usable behind.
    fn connect(&self) -> std::io::Result<Endpoint>;

    /// How to describe this transport to a user, e.g. in an error.
    fn describe(&self) -> String;

    fn capabilities(&self) -> TransportCaps;
}

/// A server already listening on this machine.
#[derive(Debug, Clone)]
pub struct LocalTransport {
    endpoint: Endpoint,
}

impl LocalTransport {
    pub fn new(endpoint: Endpoint) -> Self {
        Self { endpoint }
    }
}

impl Transport for LocalTransport {
    fn connect(&self) -> std::io::Result<Endpoint> {
        Ok(self.endpoint.clone())
    }

    fn describe(&self) -> String {
        format!("local ({})", self.endpoint)
    }

    fn capabilities(&self) -> TransportCaps {
        TransportCaps::local()
    }
}

/// Explains a protocol mismatch in terms of what the user can actually do.
///
/// Phase 1 reports both protocol numbers; this adds whether acting on that is
/// even possible over this transport. A transport that cannot provision must
/// not imply that retrying, or upgrading the far side, is within reach.
pub fn protocol_mismatch_advice(caps: TransportCaps, transport: &str) -> &'static str {
    if caps.can_provision {
        "upgrade the server over this connection and retry"
    } else if matches!(caps.latency, LatencyClass::Local) {
        "upgrade this machine's herdr and restart the server"
    } else {
        let _ = transport;
        "this connection cannot install herdr on the far side; upgrade it there, \
         or connect with a transport that can provision"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Criterion 15: a new transport is one trait impl, with no change to the
    /// wire protocol or to how clients consume transports.
    #[derive(Debug)]
    struct FixtureTransport {
        endpoint: Endpoint,
        connects: std::sync::atomic::AtomicUsize,
    }

    impl FixtureTransport {
        fn new() -> Self {
            Self {
                endpoint: Endpoint::path("/tmp/fixture.sock"),
                connects: std::sync::atomic::AtomicUsize::new(0),
            }
        }

        fn connect_count(&self) -> usize {
            self.connects.load(std::sync::atomic::Ordering::SeqCst)
        }
    }

    impl Transport for FixtureTransport {
        fn connect(&self) -> std::io::Result<Endpoint> {
            self.connects
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(self.endpoint.clone())
        }

        fn describe(&self) -> String {
            "fixture".to_owned()
        }

        fn capabilities(&self) -> TransportCaps {
            TransportCaps {
                reconnect_without_prompt: false,
                latency: LatencyClass::Remote,
                can_provision: false,
            }
        }
    }

    #[test]
    fn a_fixture_transport_satisfies_the_seam_without_touching_the_wire() {
        let transport = FixtureTransport::new();
        let boxed: &dyn Transport = &transport;
        assert_eq!(boxed.describe(), "fixture");
        assert_eq!(
            boxed.connect().expect("fixture connects").as_path(),
            Some(std::path::Path::new("/tmp/fixture.sock"))
        );
    }

    /// Reconnect logic calls `connect` without checking first, so repeated
    /// calls must be safe and must keep returning the same endpoint.
    #[test]
    fn connect_is_idempotent() {
        let transport = FixtureTransport::new();
        let first = transport.connect().expect("first");
        let second = transport.connect().expect("second");
        assert_eq!(first, second);
        assert_eq!(transport.connect_count(), 2, "both calls really ran");
    }

    #[test]
    fn a_local_transport_hands_back_its_endpoint() {
        let transport = LocalTransport::new(Endpoint::path("/run/herdr.sock"));
        assert_eq!(
            transport.connect().expect("local connects"),
            Endpoint::path("/run/herdr.sock")
        );
        assert!(transport.describe().contains("/run/herdr.sock"));
        assert_eq!(transport.capabilities().latency, LatencyClass::Local);
    }

    /// The seam must not assume a filesystem path: Windows local sockets are
    /// namespaced pipes.
    #[test]
    fn a_named_endpoint_is_not_a_path() {
        let named = Endpoint::named(r"\\.\pipe\herdr");
        assert_eq!(named.as_path(), None);
        assert_eq!(named.as_name(), Some(r"\\.\pipe\herdr"));
        assert_eq!(named.to_string(), r"\\.\pipe\herdr");

        let path = Endpoint::path("/run/herdr.sock");
        assert_eq!(path.as_name(), None);
        assert!(path.as_path().is_some());
    }

    /// Phase 1 criterion 3: a transport that cannot provision must not imply
    /// the user can fix a mismatch by retrying.
    #[test]
    fn mismatch_advice_does_not_promise_what_a_transport_cannot_do() {
        let provisioning = TransportCaps {
            reconnect_without_prompt: true,
            latency: LatencyClass::Remote,
            can_provision: true,
        };
        assert!(protocol_mismatch_advice(provisioning, "ssh").contains("retry"));

        let attaching = TransportCaps {
            reconnect_without_prompt: true,
            latency: LatencyClass::Remote,
            can_provision: false,
        };
        let advice = protocol_mismatch_advice(attaching, "container");
        assert!(
            !advice.contains("retry"),
            "must not suggest retrying when nothing would change: {advice}"
        );
        assert!(advice.contains("cannot install"), "{advice}");
    }

    #[test]
    fn local_mismatch_advice_talks_about_this_machine() {
        let advice = protocol_mismatch_advice(TransportCaps::local(), "local");
        assert!(advice.contains("this machine"), "{advice}");
    }
}
