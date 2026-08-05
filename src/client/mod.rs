//! Thin client mode — connects to the server's client socket.
//!
//! The client:
//! - Connects to `herdr-client.sock`, sends Hello with terminal size and protocol version
//! - Sets up the real terminal (raw mode, mouse capture, keyboard enhancements)
//! - Receives Frame messages and blits them to the terminal (diff against last frame)
//! - Reads stdin events (keystrokes, mouse, paste) and sends them as ClientMessage::Input
//! - Detects terminal resize and sends ClientMessage::Resize
//! - Restores terminal on exit (normal or error)
//! - Handles ServerShutdown gracefully (clean exit, informative message to stderr)
//! - Handles server unreachable (clear error screen, not blank/hang)
//! - Forwards OSC 52 clipboard writes from server to its own stdout
//! - Displays sound/toast notifications forwarded from server

pub(crate) mod api_chrome;
pub(crate) mod api_transport;
pub(crate) mod arbitration;
pub(crate) mod client_chrome;
pub(crate) mod compositor;
#[cfg(test)]
pub(crate) mod config_ownership;
#[cfg(test)]
pub(crate) mod cursor;
#[cfg(test)]
pub(crate) mod drag;
#[cfg(all(test, unix))]
pub(crate) mod event_fixture;
pub(crate) mod federated_client;
pub(crate) mod federated_runner;
pub(crate) mod federation;
pub(crate) mod frame_stream;
pub(crate) mod graphics_ids;
pub(crate) mod inbox;
mod input;
pub(crate) mod input_routing;
pub(crate) mod mode_ownership;
pub(crate) mod mode_router;
pub(crate) mod per_server;
pub(crate) mod projection;
pub(crate) mod reconnect;
pub(crate) mod render;
pub(crate) mod session_model;
#[cfg(test)]
pub(crate) mod sidebar_layout;
#[cfg(test)]
pub(crate) mod sidebar_source;
pub(crate) mod tree;
#[cfg(test)]
pub(crate) mod tree_render;
pub(crate) mod trust;

use std::collections::{HashMap, HashSet, VecDeque};
use std::io::{self, BufRead, Write as _};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use base64::Engine;
use crossterm::event::{
    DisableBracketedPaste, DisableFocusChange, DisableMouseCapture, EnableBracketedPaste,
    EnableFocusChange, EnableMouseCapture,
};
#[cfg(unix)]
use crossterm::event::{KeyCode, KeyEventKind, KeyModifiers, MouseEventKind};
#[cfg(not(windows))]
use crossterm::event::{PopKeyboardEnhancementFlags, PushKeyboardEnhancementFlags};
use crossterm::execute;
use crossterm::terminal::{DisableLineWrap, EnableLineWrap};
use interprocess::local_socket::traits::Stream as _;
use interprocess::TryClone as _;
use tracing::{debug, info, warn};

use crate::ipc::LocalStream;
use crate::protocol::render_ansi;
#[cfg(unix)]
use crate::protocol::MAX_CLIPBOARD_IMAGE_PAYLOAD;
use crate::protocol::{
    self, AttachScrollDirection, AttachScrollSource, ClientKeybindings, ClientLaunchMode,
    ClientMessage, NotifyKind, RenderEncoding, ServerMessage, MAX_FRAME_SIZE,
    MAX_GRAPHICS_FRAME_SIZE, PROTOCOL_VERSION,
};
use crate::server::socket_paths::client_socket_path;

static RECEIVED_KITTY_GRAPHICS_IDS: OnceLock<Mutex<HashSet<u32>>> = OnceLock::new();

// ---------------------------------------------------------------------------
// Client state
// ---------------------------------------------------------------------------

struct ClientLoopConfig {
    sound_config: crate::config::SoundConfig,
    mouse_scroll_lines: usize,
    redraw_on_focus_gained: bool,
    host_cursor: crate::config::HostCursorModeConfig,
    kitty_graphics_enabled: bool,
    mouse_capture_active: bool,
    #[cfg(unix)]
    remote_image_paste_key: Option<(crossterm::event::KeyCode, crossterm::event::KeyModifiers)>,
    /// Draw the sidebar here rather than receiving it from the server.
    /// `experimental.client_chrome`, off by default.
    client_chrome: bool,
    /// Palette and token config the client draws its own chrome with. Only
    /// read when `client_chrome` is on.
    chrome_appearance: Option<Box<ChromeAppearance>>,
}

/// Client-side presentation inputs for self-drawn chrome.
struct ChromeAppearance {
    input_app: Box<crate::app::App>,
    /// Every server the sidebar should show, this one first.
    ///
    /// Client-side by construction: no server is told it appears in someone's
    /// sidebar, so two clients on the same server can federate differently.
    peers: Vec<client_chrome::PeerSpec>,
}

/// Every server this client's sidebar should show, starting with its own.
///
/// Resolution is deliberately client-side and inert: it reads configuration and
/// checks paths, and never asks any server whether it minds being federated,
/// because none of them are told. Two clients on the same server can therefore
/// list different peers, or none.
///
/// A peer that cannot be resolved is dropped with a warning rather than failing
/// the client. An experimental sidebar setting must not be able to stop herdr
/// starting.
fn chrome_peers(config: &crate::config::Config) -> Vec<client_chrome::PeerSpec> {
    let mut peers = vec![client_chrome::PeerSpec {
        handle: crate::session::active_name()
            .unwrap_or_else(|| crate::session::DEFAULT_SESSION_NAME.to_string()),
        api_socket: crate::api::socket_path(),
        origin: client_chrome::ServerOrigin::local(crate::session::active_name()),
    }];

    // `--federate` wins outright when given. Merging it with configuration
    // would make a one-off invocation carry along servers the user did not ask
    // for on this run, and there would be no way to ask for fewer.
    let cli = crate::session::federated_targets();
    let targets: Vec<(String, String)> = if cli.is_empty() {
        config
            .experimental
            .federate
            .iter()
            .map(|(handle, target)| (handle.clone(), target.clone()))
            .collect()
    } else {
        cli.iter().map(|target| split_peer_target(target)).collect()
    };

    for (handle, target) in targets {
        // The first `--federate` is also the session this client attached to,
        // so it is already in the list; adding it again would draw it twice.
        if peers.iter().any(|peer| peer.handle == handle) {
            continue;
        }
        match resolve_peer_socket(&target) {
            Ok((api_socket, origin)) => peers.push(client_chrome::PeerSpec {
                handle,
                api_socket,
                origin,
            }),
            Err(reason) => {
                warn!(%handle, %target, %reason, "ignoring a federated server");
            }
        }
    }
    peers
}

/// Splits `handle=target` into its parts, defaulting the handle to the target.
///
/// The default keeps the common case free of ceremony: `--federate box3` needs
/// no name because the target already is one.
fn split_peer_target(spec: &str) -> (String, String) {
    match spec.split_once('=') {
        Some((handle, target)) if !handle.is_empty() && !target.is_empty() => {
            (handle.to_string(), target.to_string())
        }
        _ => (default_handle_for(spec), spec.to_string()),
    }
}

/// A handle for a target the user did not name.
///
/// Handles cannot contain [`client_chrome::HANDLE_SEPARATOR`], which is how a
/// federated id is split back into server and local id. Using the raw spec
/// meant every `ssh://user@host` handle held three of them and was rejected —
/// silently, since the caller only skips the peer. `--federate ssh://host`
/// could not work at all in the form the help text documents.
///
/// So: name a remote by its destination, a socket by its file name, and
/// anything else by itself.
fn default_handle_for(spec: &str) -> String {
    let stripped = spec.strip_prefix("ssh://").unwrap_or(spec);
    let candidate = if spec.starts_with("ssh://") {
        // `user@host` for `ssh://user@host/session` — the session is part of
        // where it points, not of what to call it.
        stripped.split('/').next().unwrap_or(stripped)
    } else if spec.starts_with('/') || spec.starts_with('.') {
        std::path::Path::new(spec)
            .file_stem()
            .and_then(|stem| stem.to_str())
            .unwrap_or(spec)
    } else {
        spec
    };
    let candidate = candidate.trim();
    if candidate.is_empty() {
        return spec.replace(client_chrome::HANDLE_SEPARATOR, "-");
    }
    candidate.replace(client_chrome::HANDLE_SEPARATOR, "-")
}

/// Turns a configured target into an API socket on this machine, and a
/// description of where that server really is.
///
/// Three forms, because a federated sidebar wants all of them: a session that
/// already exists, one brought up to watch, and a machine that is not this one.
///
///  - `/path/to.sock`      a server already listening
///  - `name`               a local session, started if not running
///  - `ssh://user@host`    a remote session, its socket forwarded over SSH
///  - `ssh://user@host/s`  a named session on that host
fn resolve_peer_socket(
    target: &str,
) -> Result<(std::path::PathBuf, client_chrome::ServerOrigin), String> {
    let path = std::path::PathBuf::from(target);
    if path.is_absolute() || target.starts_with('.') {
        return path
            .exists()
            .then(|| {
                (
                    path.clone(),
                    client_chrome::ServerOrigin::socket(target.to_string()),
                )
            })
            .ok_or_else(|| format!("no socket at {target}"));
    }
    if let Some(rest) = target.strip_prefix("ssh://") {
        return remote_peer_socket(rest);
    }
    if target.contains('@') {
        return Err(format!(
            "{target} looks like an SSH destination; write it as ssh://{target}"
        ));
    }
    session_peer_socket(target)
}

/// The API socket of a local session, starting its server if needed.
///
/// Waiting for the socket rather than returning immediately matters: the caller
/// connects straight afterwards, and a server that is still binding would look
/// exactly like one that is not there.
fn session_peer_socket(
    session: &str,
) -> Result<(std::path::PathBuf, client_chrome::ServerOrigin), String> {
    crate::session::validate_name(session).map_err(|err| err.to_string())?;
    let socket = crate::session::api_socket_path_for(Some(session));
    let origin = client_chrome::ServerOrigin::local(Some(session.to_string()));
    if socket.exists() {
        return Ok((socket, origin));
    }

    info!(session, "federated session is not running; starting it");
    crate::server::autodetect::spawn_server_daemon_for_session(session)
        .map_err(|err| format!("could not start session {session}: {err}"))?;

    let deadline = std::time::Instant::now() + SESSION_START_TIMEOUT;
    while std::time::Instant::now() < deadline {
        if socket.exists() {
            return Ok((socket, origin));
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    Err(format!(
        "session {session} did not start listening within {}s",
        SESSION_START_TIMEOUT.as_secs()
    ))
}

/// A remote session's socket, forwarded to this machine over SSH.
fn remote_peer_socket(
    spec: &str,
) -> Result<(std::path::PathBuf, client_chrome::ServerOrigin), String> {
    let (destination, session) = match spec.split_once('/') {
        Some((destination, session)) if !session.is_empty() => (destination, Some(session)),
        Some((destination, _)) => (destination, None),
        None => (spec, None),
    };
    if destination.is_empty() {
        return Err("ssh:// needs a destination".to_string());
    }
    let forward = crate::remote::forward_api_socket(destination, session)?;
    let origin =
        client_chrome::ServerOrigin::ssh(destination.to_string(), session.map(str::to_string));
    Ok((forward, origin))
}

/// How long to wait for a freshly started session to bind its socket.
const SESSION_START_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

/// State tracking for the thin client.
struct ClientState {
    /// Stateful semantic-frame encoder used when the server sends FrameData.
    blit_encoder: render_ansi::BlitEncoder,
    /// Whether host mouse capture is currently active.
    mouse_capture_active: bool,
    /// Whether the host terminal currently reports all keys as Kitty sequences.
    keyboard_report_all_active: bool,
    /// The terminal size we reported to the server in our last Hello/Resize.
    reported_size: (u16, u16),
    /// Client-local sound playback config, refreshed on server request.
    sound_config: crate::config::SoundConfig,
    /// Whether this client may write Kitty graphics bytes to its host terminal.
    kitty_graphics_enabled: bool,
    /// Direct attach prefix escape state. None for full-app clients.
    attach_escape: Option<AttachEscapeState>,
    /// Rows scrolled for one direct-attach wheel notch.
    #[cfg(unix)]
    mouse_scroll_lines: usize,
    /// Local-client shortcut that sends a clipboard image to a remote Herdr session.
    #[cfg(unix)]
    remote_image_paste_key: Option<(crossterm::event::KeyCode, crossterm::event::KeyModifiers)>,
    /// Whether outer focus gain should force a full host-terminal redraw.
    redraw_on_focus_gained: bool,
    /// Whether the next semantic frame must repaint every cell without clearing the surface.
    repaint_pending: bool,
    /// Whether this client draws the cursor into frame cells instead of using the host cursor.
    draw_host_cursor: bool,
    /// Self-drawn chrome, when `experimental.client_chrome` is on and the API
    /// socket was reachable. `None` means the server draws chrome as always.
    chrome: Option<Box<client_chrome::ClientChrome>>,
    /// Per-server wire readers, writers and arbitration while client-drawn
    /// chrome is active. The primary reader remains in this loop and feeds the
    /// same driver; additional peers own reader threads in the runner.
    federation: Option<Box<federated_runner::FederatedRunner>>,
    primary_handle: Option<String>,
    /// Latest semantic pane frame per server, retained so client-owned chrome
    /// can repaint on API-only changes and focus switches without waiting for
    /// the newly focused pane to emit output.
    pane_frames: HashMap<String, crate::protocol::FrameData>,
}

#[derive(Debug, Default)]
#[cfg(windows)]
struct AttachEscapeState;

#[derive(Debug, Default)]
#[cfg(unix)]
struct AttachEscapeState {
    pending_prefix: bool,
}

#[derive(Debug)]
#[cfg(unix)]
enum AttachInputAction {
    Forward(Vec<u8>),
    Scroll {
        source: AttachScrollSource,
        direction: AttachScrollDirection,
        lines: u16,
        column: Option<u16>,
        row: Option<u16>,
        modifiers: u8,
    },
    Detach,
    None,
}

impl AttachEscapeState {
    #[cfg(unix)]
    fn filter_input(
        &mut self,
        data: Vec<u8>,
        viewport_rows: u16,
        mouse_scroll_lines: usize,
    ) -> AttachInputAction {
        const PREFIX: u8 = 0x02; // Ctrl+B

        let mut output = Vec::with_capacity(data.len());
        for byte in data {
            if self.pending_prefix {
                self.pending_prefix = false;
                match byte {
                    b'q' => return AttachInputAction::Detach,
                    PREFIX => output.push(PREFIX),
                    other => {
                        output.push(PREFIX);
                        output.push(other);
                    }
                }
                continue;
            }

            if byte == PREFIX {
                self.pending_prefix = true;
            } else {
                output.push(byte);
            }
        }

        if output.is_empty() {
            AttachInputAction::None
        } else if let Some(action) =
            attach_scroll_action(&output, viewport_rows, mouse_scroll_lines)
        {
            action
        } else {
            AttachInputAction::Forward(output)
        }
    }
}

#[cfg(unix)]
fn attach_scroll_action(
    data: &[u8],
    viewport_rows: u16,
    mouse_scroll_lines: usize,
) -> Option<AttachInputAction> {
    let mut events = crate::raw_input::parse_raw_input_bytes_sync(data);
    if events.len() != 1 {
        return None;
    }

    match events.pop()? {
        crate::raw_input::RawInputEvent::Mouse(mouse) => {
            let direction = match mouse.kind {
                MouseEventKind::ScrollUp => AttachScrollDirection::Up,
                MouseEventKind::ScrollDown => AttachScrollDirection::Down,
                _ => return Some(AttachInputAction::None),
            };
            Some(AttachInputAction::Scroll {
                source: AttachScrollSource::Wheel,
                direction,
                lines: mouse_scroll_lines.max(1).min(u16::MAX as usize) as u16,
                column: Some(mouse.column),
                row: Some(mouse.row),
                modifiers: mouse.modifiers.bits(),
            })
        }
        crate::raw_input::RawInputEvent::Key(key)
            if key.modifiers.is_empty()
                && matches!(key.kind, KeyEventKind::Press | KeyEventKind::Repeat) =>
        {
            let direction = match key.code {
                KeyCode::PageUp => AttachScrollDirection::Up,
                KeyCode::PageDown => AttachScrollDirection::Down,
                _ => return None,
            };
            Some(AttachInputAction::Scroll {
                source: AttachScrollSource::PageKey {
                    input: data.to_vec(),
                },
                direction,
                lines: viewport_rows.saturating_sub(1).max(1),
                column: None,
                row: None,
                modifiers: KeyModifiers::empty().bits(),
            })
        }
        crate::raw_input::RawInputEvent::Key(key)
            if key.modifiers.is_empty()
                && key.kind == KeyEventKind::Release
                && matches!(key.code, KeyCode::PageUp | KeyCode::PageDown) =>
        {
            Some(AttachInputAction::None)
        }
        _ => None,
    }
}

impl ClientState {
    fn request_repaint(&mut self) {
        self.repaint_pending = true;
    }
}

/// Queues a redraw for a change only the client knows about.
///
/// Resizing the sidebar, folding a row, collapsing, hovering and scrolling
/// change nothing any server is aware of, so no frame arrives to draw them.
/// `request_repaint` decides only *how* the next frame is blitted, not that
/// there is one — so without this, client-owned chrome updates its state and
/// then sits there looking frozen until the server happens to send output.
///
/// Replaying the focused server's last pane frame gives `compose_frame`
/// something to lay the chrome under. The server-lost, diagnostic and timer
/// paths already do exactly this; local input was the one that did not.
fn queue_chrome_repaint(
    state: &ClientState,
    pending: &mut std::collections::VecDeque<ClientLoopEvent>,
    focused: &str,
) {
    if let Some(frame) = state.pane_frames.get(focused).cloned() {
        pending.push_back(ClientLoopEvent::FederatedMessage(ServerMessage::Frame(
            frame,
        )));
    }
}

/// Resolves a destination the user typed and puts it in the sidebar.
///
/// Kept here rather than in the chrome because resolving is what starts an SSH
/// forward or waits for a local server to bind, and none of that belongs
/// anywhere near shared state.
fn attach_requested_connection(chrome: &mut client_chrome::ClientChrome) {
    let Some(target) = chrome.take_connection_add_request() else {
        return;
    };
    let (handle, target) = split_peer_target(&target);
    match resolve_peer_socket(&target) {
        Ok((api_socket, origin)) => {
            let spec = client_chrome::PeerSpec {
                handle,
                api_socket,
                origin,
            };
            match chrome.attach_peer(&spec) {
                Ok(()) => chrome.finish_connection_prompt(),
                Err(reason) => chrome.fail_connection_prompt(reason),
            }
        }
        Err(reason) => chrome.fail_connection_prompt(reason),
    }
}

/// Whether a forwarded socket still has something listening.
///
/// The file outlives the ssh process that created it, so its existence says
/// nothing; only a connection does.
fn forwarded_socket_is_live(path: &std::path::Path) -> bool {
    #[cfg(unix)]
    {
        std::os::unix::net::UnixStream::connect(path).is_ok()
    }
    #[cfg(not(unix))]
    {
        path.exists()
    }
}

/// Re-establishes the ssh tunnel behind a peer and points it at the new socket.
///
/// Returns the peer's new client-socket path, or `None` when it has no ssh
/// origin or the tunnel could not be raised — a host that is genuinely down
/// stays unreachable, and the ordinary backoff tries again later.
fn rebuild_ssh_forward(state: &mut ClientState, handle: &str) -> Option<std::path::PathBuf> {
    let (target, session) = state.chrome.as_ref()?.ssh_target(handle)?;
    match crate::remote::forward_api_socket(&target, session.as_deref()) {
        Ok(api_socket) => {
            info!(%handle, %target, "rebuilt the ssh forward behind a federated server");
            let chrome = state.chrome.as_mut()?;
            chrome.repoint_peer(handle, api_socket.clone());
            Some(crate::server::socket_paths::derive_client_socket_from_api_socket(&api_socket))
        }
        Err(reason) => {
            debug!(%handle, %target, %reason, "could not rebuild the ssh forward");
            None
        }
    }
}

/// Tries the servers whose next reconnection attempt is due.
///
/// Both connections have to come back for a server to be usable: the API feed
/// carries what its spaces are, the wire carries the pane. Reopening one alone
/// leaves a server that lists rows it cannot draw, or draws a pane it cannot
/// describe, so a partial success is treated as a failure and retried whole.
fn retry_lost_servers(state: &mut ClientState) {
    let now = std::time::Instant::now();
    let due = match state.chrome.as_ref() {
        Some(chrome) => chrome.reconnect_due(now),
        None => return,
    };
    if due.is_empty() {
        return;
    }
    let (cols, rows) = state.reported_size;
    let pane = state.chrome.as_ref().map_or((cols, rows), |chrome| {
        let pane = chrome.pane_area();
        (pane.width, pane.height)
    });

    for (handle, client_socket) in due {
        // A forwarded socket dies with the ssh process holding it up, and a
        // laptop that slept or changed networks takes the tunnel with it. The
        // path stays on disk and never answers again, so retrying the wire
        // against it retries forever — which is what "reconnecting…" sitting
        // there for hours actually was. Rebuild the tunnel first, then retry.
        let client_socket = match forwarded_socket_is_live(&client_socket) {
            true => client_socket,
            false => rebuild_ssh_forward(state, &handle).unwrap_or(client_socket),
        };
        let wire_back = match state.federation.as_mut() {
            Some(runner) => {
                let transport = crate::transport::LocalTransport::new(
                    crate::transport::Endpoint::path(client_socket),
                );
                match runner.connect_with_geometry(
                    handle.clone(),
                    &transport,
                    cols,
                    rows,
                    pane.0,
                    pane.1,
                ) {
                    Ok(()) => true,
                    Err(err) => {
                        tracing::debug!(%handle, %err, "federated wire is still down");
                        false
                    }
                }
            }
            None => false,
        };

        let Some(chrome) = state.chrome.as_mut() else {
            return;
        };
        if wire_back && chrome.reconnect_api(&handle) {
            chrome.note_reconnected(&handle);
            state.request_repaint();
        } else {
            if wire_back {
                // The wire came up but the API did not; drop back to lost so
                // the next attempt reopens both together.
                chrome.mark_wire_lost(&handle, Some("api feed unavailable".to_owned()));
            }
            chrome.note_reconnect_failed(&handle, now);
        }
    }
}

fn sync_federated_focus(state: &mut ClientState) {
    let focused = state
        .chrome
        .as_ref()
        .map(|chrome| chrome.focused_handle().to_owned());
    if let (Some(focused), Some(runner)) = (focused, state.federation.as_mut()) {
        runner.client_mut().focus(&focused);
    }
}

fn queue_federated_effects(
    state: &mut ClientState,
    pending: &mut VecDeque<ClientLoopEvent>,
    effects: Vec<federated_client::Effect>,
) {
    let focused = state
        .federation
        .as_ref()
        .and_then(|runner| runner.client().focused())
        .map(str::to_owned);
    for effect in effects {
        match effect {
            federated_client::Effect::Render { handle, message } => {
                if let ServerMessage::Frame(frame) = &message {
                    state.pane_frames.insert(handle.clone(), frame.clone());
                }
                let pane_output = matches!(
                    message,
                    ServerMessage::Frame(_)
                        | ServerMessage::Terminal(_)
                        | ServerMessage::Graphics { .. }
                        | ServerMessage::PaneCursor { .. }
                );
                if !pane_output || focused.as_deref() == Some(handle.as_str()) {
                    pending.push_back(ClientLoopEvent::FederatedMessage(message));
                }
            }
            federated_client::Effect::Global { message, .. } => {
                pending.push_back(ClientLoopEvent::FederatedMessage(message));
            }
            federated_client::Effect::Refused { handle, reason } => {
                warn!(%handle, ?reason, "refused global effect from federated server");
            }
            federated_client::Effect::DeleteGraphics(ids) => {
                if state.kitty_graphics_enabled {
                    let mut stdout = io::stdout();
                    for id in ids {
                        let _ = write!(stdout, "\x1b_Ga=d,d=I,i={id},q=2;\x1b\\");
                    }
                    let _ = stdout.flush();
                }
            }
            federated_client::Effect::ServerLost { handle, reason } => {
                if let Some(chrome) = state.chrome.as_mut() {
                    chrome.mark_wire_lost(&handle, reason.clone());
                }
                state.request_repaint();
                warn!(%handle, ?reason, "federated server wire disconnected");
                if let Some(frame) = state
                    .chrome
                    .as_ref()
                    .and_then(|chrome| state.pane_frames.get(chrome.focused_handle()))
                    .cloned()
                {
                    pending.push_back(ClientLoopEvent::FederatedMessage(ServerMessage::Frame(
                        frame,
                    )));
                }
            }
            federated_client::Effect::ConfigDiagnostic {
                handle,
                diagnostic,
                focused,
            } => {
                if let Some(chrome) = state.chrome.as_mut() {
                    chrome.apply_server_diagnostic(&handle, diagnostic);
                }
                state.request_repaint();
                debug!(%handle, focused, "updated federated config diagnostic");
                if let Some(frame) = state.pane_frames.get(&handle).cloned() {
                    if focused {
                        pending.push_back(ClientLoopEvent::FederatedMessage(ServerMessage::Frame(
                            frame,
                        )));
                    }
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Error types
// ---------------------------------------------------------------------------

/// Errors that can occur during client operation.
#[derive(Debug)]
pub enum ClientError {
    /// Could not connect to the server's client socket.
    ConnectionFailed(io::Error),
    /// Server rejected our handshake.
    HandshakeRejected { version: u32, error: String },
    /// The server's handshake reply could not be decoded, so it never got the
    /// chance to accept or reject us. Carries the protocol version recovered
    /// from the raw payload, when one could be recovered at all.
    HandshakeUndecodable { reason: String },
    /// Server shut down.
    ServerShutdown { reason: Option<String> },
    /// Lost connection to the server.
    ConnectionLost(io::Error),
    /// Protocol error (framing, deserialization).
    Protocol(protocol::FramingError),
}

impl std::fmt::Display for ClientError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ClientError::ConnectionFailed(err) => {
                write!(f, "failed to connect to server: {err}")?;
                let path = client_socket_path();
                write!(
                    f,
                    "\nIs herdr server running? Start it with `herdr server`."
                )?;
                write!(f, "\nSocket path: {}", path.display())
            }
            ClientError::HandshakeRejected { version, error } => {
                write!(f, "server rejected handshake (version {version}): {error}")
            }
            ClientError::HandshakeUndecodable { reason } => {
                write!(f, "{reason}")
            }
            ClientError::ServerShutdown { reason } => {
                match reason.as_deref() {
                    Some("detached") => {
                        if let Ok(reattach_command) =
                            std::env::var(crate::remote::REATTACH_COMMAND_ENV_VAR)
                        {
                            write!(f, "detached from remote server")?;
                            write!(f, "\nRun `{reattach_command}` to reattach")?;
                        } else {
                            write!(f, "detached from server")?;
                            write!(
                                f,
                                "\nRun `{}` to reattach",
                                crate::session::local_attach_command()
                            )?;
                        }
                    }
                    _ => {
                        write!(f, "server shut down")?;
                        if let Some(reason) = reason {
                            write!(f, ": {reason}")?;
                        }
                    }
                }
                Ok(())
            }
            ClientError::ConnectionLost(err) => {
                if let Ok(reattach_command) = std::env::var(crate::remote::REATTACH_COMMAND_ENV_VAR)
                {
                    write!(f, "lost connection to remote Herdr: {err}")?;
                    write!(f, "\nIf the remote server survived the SSH or network drop, its panes may still be running.")?;
                    write!(f, "\nRun `{reattach_command}` to reattach")
                } else {
                    write!(f, "lost connection to server: {err}")
                }
            }
            ClientError::Protocol(err) => {
                write!(f, "protocol error: {err}")
            }
        }
    }
}

impl std::error::Error for ClientError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            ClientError::ConnectionFailed(err) => Some(err),
            ClientError::ConnectionLost(err) => Some(err),
            ClientError::Protocol(err) => Some(err),
            _ => None,
        }
    }
}

impl From<protocol::FramingError> for ClientError {
    fn from(err: protocol::FramingError) -> Self {
        match err {
            protocol::FramingError::UnexpectedEof => ClientError::ConnectionLost(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "server closed connection",
            )),
            protocol::FramingError::Io(err) => ClientError::ConnectionLost(err),
            err => ClientError::Protocol(err),
        }
    }
}

// ---------------------------------------------------------------------------
// Terminal setup / restore
// ---------------------------------------------------------------------------

/// Sets up the terminal for client mode (raw mode, optional mouse, keyboard enhancements).
///
/// Returns a guard that restores the terminal when dropped.
fn setup_terminal(mouse_capture: bool) -> io::Result<TerminalGuard> {
    setup_terminal_with_capabilities(true, mouse_capture)
}

/// Sets up a direct attach terminal.
///
/// Direct attach forwards stdin to the attached PTY. It enables mouse capture
/// so wheel events can drive the attached viewport or be forwarded to child
/// programs that requested mouse input.
fn setup_direct_attach_terminal() -> io::Result<TerminalGuard> {
    setup_terminal_with_capabilities(false, true)
}

fn setup_terminal_with_capabilities(
    enable_client_protocols: bool,
    mouse_capture: bool,
) -> io::Result<TerminalGuard> {
    ratatui::init();
    crate::terminal_modes::clear_host_mouse_reporting(&mut io::stdout())?;
    let host_color_scheme_reports =
        should_enable_host_color_scheme_reports(enable_client_protocols);

    if enable_client_protocols {
        if mouse_capture {
            set_mouse_capture(true)?;
        } else {
            set_mouse_capture(false)?;
        }
        execute!(io::stdout(), EnableBracketedPaste, EnableFocusChange)?;
        if host_color_scheme_reports {
            write_host_color_scheme_report_mode(&mut io::stdout(), true)?;
        }
        push_keyboard_enhancement_flags()?;
    } else {
        if should_query_host_terminal_theme() {
            write_host_color_scheme_report_mode(&mut io::stdout(), false)?;
        }
        if mouse_capture {
            set_mouse_capture(true)?;
        } else {
            set_mouse_capture(false)?;
        }
    }

    #[cfg(windows)]
    let windows_virtual_terminal_input =
        if enable_client_protocols && windows_vti_input_backend_enabled() {
            enable_windows_virtual_terminal_input()
        } else {
            WindowsVirtualTerminalInputSetup::default()
        };

    #[cfg(windows)]
    if enable_client_protocols
        && windows_vti_input_backend_enabled()
        && windows_virtual_terminal_input.active
        && windows_win32_input_mode_enabled()
    {
        if let Err(err) = enable_windows_win32_input_mode(&mut io::stdout()) {
            if let Some(mode) = windows_virtual_terminal_input.restore_mode {
                restore_windows_input_mode_value(mode);
            }
            return Err(err);
        }
    }

    let modify_other_keys_mode = enable_client_protocols
        .then(crate::input::host_modify_other_keys_mode)
        .flatten();
    if let Some(mode) = modify_other_keys_mode {
        io::stdout().write_all(mode.set_sequence())?;
        io::stdout().flush()?;
    }

    execute!(io::stdout(), DisableLineWrap)?;

    Ok(TerminalGuard {
        reset_modify_other_keys: modify_other_keys_mode.is_some(),
        reset_host_color_scheme_reports: host_color_scheme_reports,
        #[cfg(windows)]
        restore_windows_input_mode: windows_virtual_terminal_input.restore_mode,
    })
}

fn should_enable_host_color_scheme_reports(enable_client_protocols: bool) -> bool {
    enable_client_protocols && should_query_host_terminal_theme()
}

/// Guard that restores the terminal when dropped.
struct TerminalGuard {
    reset_modify_other_keys: bool,
    reset_host_color_scheme_reports: bool,
    #[cfg(windows)]
    restore_windows_input_mode: Option<u32>,
}

fn write_host_color_scheme_report_mode(
    writer: &mut impl io::Write,
    enabled: bool,
) -> io::Result<()> {
    let sequence = if enabled {
        crate::terminal_theme::HOST_COLOR_SCHEME_REPORT_ENABLE_SEQUENCE
    } else {
        crate::terminal_theme::HOST_COLOR_SCHEME_REPORT_DISABLE_SEQUENCE
    };
    writer.write_all(sequence.as_bytes())?;
    writer.flush()
}

fn write_terminal_restore_postlude(
    writer: &mut impl io::Write,
    reset_host_color_scheme_reports: bool,
) -> io::Result<()> {
    if reset_host_color_scheme_reports {
        writer.write_all(
            crate::terminal_theme::HOST_COLOR_SCHEME_REPORT_DISABLE_SEQUENCE.as_bytes(),
        )?;
    }
    // Restore a visible cursor and reset DECSCUSR back to the terminal default.
    writer.write_all(b"\x1b[?25h\x1b[0 q")?;
    writer.flush()
}

fn should_draw_host_cursor(mode: crate::config::HostCursorModeConfig) -> bool {
    match mode {
        crate::config::HostCursorModeConfig::Auto => {
            crate::platform::should_draw_host_cursor_by_default()
        }
        crate::config::HostCursorModeConfig::Native => false,
        crate::config::HostCursorModeConfig::Drawn => true,
    }
}

#[cfg(windows)]
#[derive(Default)]
struct WindowsVirtualTerminalInputSetup {
    active: bool,
    restore_mode: Option<u32>,
}

#[cfg(windows)]
fn enable_windows_virtual_terminal_input() -> WindowsVirtualTerminalInputSetup {
    use windows_sys::Win32::Foundation::{HANDLE, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Console::{
        GetConsoleMode, GetStdHandle, SetConsoleMode, ENABLE_VIRTUAL_TERMINAL_INPUT,
        STD_INPUT_HANDLE,
    };

    let handle: HANDLE = unsafe { GetStdHandle(STD_INPUT_HANDLE) };
    if handle.is_null() || handle == INVALID_HANDLE_VALUE {
        tracing::warn!("failed to get Windows console input handle for VT input");
        return WindowsVirtualTerminalInputSetup::default();
    }

    let mut mode = 0;
    if unsafe { GetConsoleMode(handle, &mut mode) } == 0 {
        tracing::warn!("failed to read Windows console input mode for VT input");
        return WindowsVirtualTerminalInputSetup::default();
    }

    let desired = windows_virtual_terminal_input_mode(mode);
    if desired == mode {
        return WindowsVirtualTerminalInputSetup {
            active: true,
            restore_mode: None,
        };
    }

    if unsafe { SetConsoleMode(handle, desired) } == 0 {
        tracing::warn!("failed to enable Windows virtual terminal input");
        return WindowsVirtualTerminalInputSetup::default();
    }

    let mut applied = 0;
    if unsafe { GetConsoleMode(handle, &mut applied) } == 0 {
        tracing::warn!("failed to verify Windows virtual terminal input mode");
        let _ = unsafe { SetConsoleMode(handle, mode) };
        return WindowsVirtualTerminalInputSetup::default();
    }
    if applied & ENABLE_VIRTUAL_TERMINAL_INPUT == 0 {
        tracing::warn!("Windows virtual terminal input bit did not stick");
        let _ = unsafe { SetConsoleMode(handle, mode) };
        return WindowsVirtualTerminalInputSetup::default();
    }

    WindowsVirtualTerminalInputSetup {
        active: true,
        restore_mode: Some(mode),
    }
}

#[cfg(windows)]
fn windows_vti_input_backend_enabled() -> bool {
    std::env::var("HERDR_WINDOWS_INPUT_BACKEND")
        .map(|backend| !backend.eq_ignore_ascii_case("crossterm"))
        .unwrap_or(true)
}

#[cfg(any(windows, test))]
fn windows_virtual_terminal_input_mode(mode: u32) -> u32 {
    mode | 0x0200
}

#[cfg(windows)]
fn restore_windows_input_mode_value(mode: u32) {
    use windows_sys::Win32::Foundation::{HANDLE, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Console::{GetStdHandle, SetConsoleMode, STD_INPUT_HANDLE};

    let handle: HANDLE = unsafe { GetStdHandle(STD_INPUT_HANDLE) };
    if handle.is_null() || handle == INVALID_HANDLE_VALUE {
        return;
    }
    if unsafe { SetConsoleMode(handle, mode) } == 0 {
        tracing::warn!("failed to restore Windows console input mode");
    }
}

fn set_mouse_capture(enabled: bool) -> io::Result<()> {
    crate::terminal_modes::clear_host_mouse_reporting(&mut io::stdout())?;
    if enabled {
        execute!(io::stdout(), EnableMouseCapture)
    } else {
        match execute!(io::stdout(), DisableMouseCapture) {
            Ok(()) => Ok(()),
            #[cfg(windows)]
            Err(err) if err.to_string() == "Initial console modes not set" => Ok(()),
            Err(err) => Err(err),
        }
    }
}

fn restore_terminal_state(
    reset_modify_other_keys: bool,
    reset_host_color_scheme_reports: bool,
    #[cfg(windows)] restore_windows_input_mode: Option<u32>,
) {
    let _ = clear_received_kitty_graphics(&mut io::stdout());

    // Reset modifyOtherKeys if we enabled it.
    if reset_modify_other_keys {
        let _ = io::stdout().write_all(b"\x1b[>4;0m");
        let _ = io::stdout().flush();
    }

    let _ = pop_keyboard_enhancement_flags();

    let _ = execute!(
        io::stdout(),
        EnableLineWrap,
        DisableFocusChange,
        DisableBracketedPaste,
        DisableMouseCapture
    );
    let _ = crate::terminal_modes::clear_host_mouse_reporting(&mut io::stdout());
    #[cfg(windows)]
    if let Some(mode) = restore_windows_input_mode {
        restore_windows_input_mode_value(mode);
    }

    ratatui::restore();
    let _ = write_terminal_restore_postlude(&mut io::stdout(), reset_host_color_scheme_reports);

    #[cfg(windows)]
    if windows_vti_input_backend_enabled() && windows_win32_input_mode_enabled() {
        let _ = disable_windows_win32_input_mode(&mut io::stdout());
    }
}

#[cfg(not(windows))]
fn push_keyboard_enhancement_flags() -> io::Result<()> {
    execute!(
        io::stdout(),
        PushKeyboardEnhancementFlags(crate::input::ime_compatible_keyboard_enhancement_flags())
    )
}

#[cfg(windows)]
fn push_keyboard_enhancement_flags() -> io::Result<()> {
    Ok(())
}

#[cfg(not(windows))]
fn pop_keyboard_enhancement_flags() -> io::Result<()> {
    execute!(io::stdout(), PopKeyboardEnhancementFlags)
}

#[cfg(windows)]
fn pop_keyboard_enhancement_flags() -> io::Result<()> {
    Ok(())
}

#[cfg(windows)]
fn windows_win32_input_mode_enabled() -> bool {
    std::env::var("HERDR_WINDOWS_INPUT_PROBE")
        .map(|probe| probe.eq_ignore_ascii_case("win32"))
        .unwrap_or(true)
}

#[cfg(windows)]
fn enable_windows_win32_input_mode(writer: &mut impl std::io::Write) -> io::Result<()> {
    writer.write_all(b"\x1b[?9001h")?;
    writer.flush()
}

#[cfg(windows)]
fn disable_windows_win32_input_mode(writer: &mut impl std::io::Write) -> io::Result<()> {
    writer.write_all(b"\x1b[?9001l")?;
    writer.flush()
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        restore_terminal_state(
            self.reset_modify_other_keys,
            self.reset_host_color_scheme_reports,
            #[cfg(windows)]
            self.restore_windows_input_mode,
        );
    }
}

// ---------------------------------------------------------------------------
// Handshake
// ---------------------------------------------------------------------------

fn requested_render_encoding() -> RenderEncoding {
    match std::env::var("HERDR_RENDER_ENCODING").ok().as_deref() {
        Some("terminal-ansi" | "terminal_ansi" | "ansi") => RenderEncoding::TerminalAnsi,
        // Worth asking for over a network socket, where a whole frame per
        // change is the difference between usable and not. The default stays
        // whole frames because the usual connection is a unix socket, where
        // the saving is invisible and the extra pass is not.
        Some("semantic-delta" | "semantic_delta" | "delta") => RenderEncoding::SemanticDelta,
        _ => RenderEncoding::SemanticFrame,
    }
}

#[cfg(unix)]
fn is_remote_client_process() -> bool {
    std::env::var(crate::remote::REMOTE_KEYBINDINGS_ENV_VAR).is_ok()
}

/// Time to wait for the server's Welcome reply during the handshake.
///
/// A local client talks to an already-connected server, so 5s is plenty. The
/// remote bridge client (`herdr --remote`) sits behind a fresh per-attach ssh
/// connection whose cold-connect (TCP + key exchange + auth) happens inside this
/// window; on a high-latency link that easily exceeds 5s, so it gets a far
/// larger budget. See issue #753.
const LOCAL_HANDSHAKE_READ_TIMEOUT: Duration = Duration::from_secs(5);
#[cfg(unix)]
const REMOTE_HANDSHAKE_READ_TIMEOUT: Duration = Duration::from_secs(60);

fn handshake_read_timeout() -> Duration {
    #[cfg(unix)]
    if is_remote_client_process() {
        return REMOTE_HANDSHAKE_READ_TIMEOUT;
    }
    LOCAL_HANDSHAKE_READ_TIMEOUT
}

fn requested_keybindings() -> ClientKeybindings {
    match std::env::var(crate::remote::REMOTE_KEYBINDINGS_ENV_VAR)
        .ok()
        .as_deref()
    {
        Some("local") => crate::config::Config::load()
            .config
            .local_keybindings_profile_toml()
            .map(|keys_toml| ClientKeybindings::Local { keys_toml })
            .unwrap_or(ClientKeybindings::Server),
        _ => ClientKeybindings::Server,
    }
}

#[cfg(windows)]
fn set_handshake_recv_timeout(
    stream: &LocalStream,
    timeout: Option<Duration>,
    context: &'static str,
) -> Result<(), ClientError> {
    match stream.set_recv_timeout(timeout) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == io::ErrorKind::Unsupported => {
            debug!(err = %err, context, "client socket receive timeout unavailable");
            Ok(())
        }
        Err(err) => Err(ClientError::ConnectionFailed(err)),
    }
}

#[cfg(not(windows))]
fn set_handshake_recv_timeout(
    stream: &LocalStream,
    timeout: Option<Duration>,
    _context: &'static str,
) -> Result<(), ClientError> {
    stream
        .set_recv_timeout(timeout)
        .map_err(ClientError::ConnectionFailed)
}

/// Performs the client→server handshake.
///
/// Sends Hello with the terminal size and protocol version, reads the Welcome
/// response. Returns Ok(()) on success, or an error if the server rejects us.
fn do_handshake(
    stream: &mut LocalStream,
    cols: u16,
    rows: u16,
    cell_width_px: u32,
    cell_height_px: u32,
    requested_encoding: RenderEncoding,
    direct_attach_requested: bool,
) -> Result<RenderEncoding, ClientError> {
    stream
        .set_nonblocking(false)
        .map_err(ClientError::ConnectionFailed)?;

    // Send Hello.
    let hello = ClientMessage::Hello {
        version: PROTOCOL_VERSION,
        cols,
        rows,
        cell_width_px,
        cell_height_px,
        requested_encoding,
        keybindings: requested_keybindings(),
        launch_mode: if direct_attach_requested {
            ClientLaunchMode::TerminalAttach
        } else {
            ClientLaunchMode::App
        },
    };
    protocol::write_message(stream, &hello)
        .map_err(|e| ClientError::ConnectionFailed(io::Error::other(e.to_string())))?;

    // Read Welcome.
    set_handshake_recv_timeout(
        stream,
        Some(handshake_read_timeout()),
        "client handshake read timeout unavailable",
    )?;
    // Keep the raw payload: if the server's Welcome has a different shape, it
    // will not decode, and the peeked protocol version is the only thing that
    // can explain why. Mirrors the server side in `client_transport.rs`.
    let welcome_payload = protocol::read_frame_payload(stream, MAX_FRAME_SIZE)?;
    set_handshake_recv_timeout(
        stream,
        None,
        "failed to clear client handshake read timeout",
    )?;

    let welcome: ServerMessage = match protocol::decode_payload(&welcome_payload) {
        Ok(msg) => msg,
        Err(err) => {
            let peer_version = protocol::peek_handshake_protocol_version(&welcome_payload);
            warn!(
                err = %err,
                peer_protocol = ?peer_version,
                "server welcome failed to decode"
            );
            return Err(ClientError::HandshakeUndecodable {
                reason: protocol::undecodable_handshake_reason(peer_version, "server"),
            });
        }
    };

    match welcome {
        ServerMessage::Welcome {
            version,
            encoding,
            error,
        } => {
            if let Some(error) = error {
                return Err(ClientError::HandshakeRejected { version, error });
            }
            info!(version, ?encoding, "handshake succeeded");
            Ok(encoding)
        }
        _ => Err(ClientError::Protocol(protocol::FramingError::Io(
            io::Error::new(io::ErrorKind::InvalidData, "expected Welcome message"),
        ))),
    }
}

// ---------------------------------------------------------------------------
// Client event loop
// ---------------------------------------------------------------------------

/// Internal events for the client event loop.
pub(crate) enum ClientLoopEvent {
    /// Raw input bytes from stdin.
    #[cfg(unix)]
    StdinInput(Vec<u8>),
    /// Structured input events from platforms without Unix-style stdin bytes.
    #[cfg(windows)]
    StdinEvents(Vec<crate::protocol::ClientInputEvent>),
    /// Terminal resize detected.
    Resize(u16, u16, u32, u32),
    /// Server message received.
    ServerMessage(ServerMessage),
    /// Message already attributed and arbitrated by the federation driver.
    FederatedMessage(ServerMessage),
    /// Server reader thread exited (connection lost).
    ServerDisconnected,
    /// A federated peer put something in the runner's queue.
    ///
    /// Carries nothing: the loop drains that queue at the end of every
    /// iteration anyway, and this exists only to make sure there *is* a next
    /// iteration. Without it a peer's frame waits for local input or the
    /// timer, whichever comes first.
    FederatedReady,
    /// Timer tick.
    Timer,
}

/// Runs the thin client: connects to the server, performs the handshake,
/// and enters the main event loop.
///
/// This is the entry point called from `main.rs` when running in client mode.
pub fn run_client() -> io::Result<()> {
    run_client_with_mode(
        requested_render_encoding(),
        None,
        None,
        "connecting to server",
    )
}

/// Runs a direct terminal attach client.
#[cfg(unix)]
pub fn run_terminal_attach(terminal_id: String, takeover: bool) -> io::Result<()> {
    run_client_with_mode(
        RenderEncoding::TerminalAnsi,
        Some((terminal_id, takeover)),
        Some(AttachEscapeState::default()),
        "attaching to terminal",
    )
}

/// Direct terminal attach is Unix raw-byte input only until Windows gets a semantic attach path.
#[cfg(windows)]
pub fn run_terminal_attach(_terminal_id: String, _takeover: bool) -> io::Result<()> {
    debug_assert!(!crate::platform::capabilities().direct_terminal_attach);
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "direct terminal attach is not supported on Windows yet",
    ))
}

/// Runs a read-only terminal session observer and prints one JSON envelope per frame.
pub fn run_terminal_session_observe(target: String, cols: u16, rows: u16) -> io::Result<()> {
    let mut stream =
        connect_terminal_session_stream(target.clone(), cols, rows, "observing terminal session")?;
    write_to_server(&mut stream, &ClientMessage::ObserveTerminal { target })?;
    write_terminal_session_output(stream)
}

/// Runs a writable terminal session controller.
pub fn run_terminal_session_control(
    target: String,
    takeover: bool,
    cols: u16,
    rows: u16,
) -> io::Result<()> {
    let mut stream = connect_terminal_session_stream(
        target.clone(),
        cols,
        rows,
        "controlling terminal session",
    )?;
    write_to_server(
        &mut stream,
        &ClientMessage::ControlTerminal { target, takeover },
    )?;

    let mut write_stream = stream.try_clone()?;
    let _input_thread = std::thread::spawn(move || {
        let stdin = io::stdin();
        for line in stdin.lock().lines() {
            let Ok(line) = line else {
                break;
            };
            if line.trim().is_empty() {
                continue;
            }
            match terminal_control_command_from_json(&line) {
                Ok(message) => {
                    let release = matches!(message, ClientMessage::Detach);
                    if write_to_server(&mut write_stream, &message).is_err() {
                        return;
                    }
                    if release {
                        return;
                    }
                }
                Err(err) => eprintln!("herdr: terminal session control input ignored: {err}"),
            }
        }
        let _ = write_to_server(&mut write_stream, &ClientMessage::Detach);
    });

    write_terminal_session_output(stream)
}

fn connect_terminal_session_stream(
    target: String,
    cols: u16,
    rows: u16,
    log_message: &'static str,
) -> io::Result<LocalStream> {
    init_logging();

    let socket_path = client_socket_path();
    crate::logging::startup("client");
    info!(path = %socket_path.display(), target = %target, cols, rows, "{log_message}");

    let mut stream = match crate::ipc::connect_local_stream(&socket_path) {
        Ok(stream) => stream,
        Err(err) => {
            eprintln!("herdr: {}", ClientError::ConnectionFailed(err));
            std::process::exit(1);
        }
    };

    match do_handshake(
        &mut stream,
        cols,
        rows,
        0,
        0,
        RenderEncoding::TerminalAnsi,
        true,
    ) {
        Ok(RenderEncoding::TerminalAnsi) => {}
        Ok(encoding) => {
            eprintln!(
                "herdr: terminal session observe negotiated unsupported encoding {encoding:?}"
            );
            std::process::exit(1);
        }
        Err(err) => {
            eprintln!("herdr: {err}");
            std::process::exit(1);
        }
    }

    stream.set_nonblocking(false)?;
    Ok(stream)
}

fn write_terminal_session_output(mut stream: LocalStream) -> io::Result<()> {
    let mut stdout = io::stdout().lock();
    loop {
        match protocol::read_message(&mut stream, MAX_GRAPHICS_FRAME_SIZE) {
            Ok(ServerMessage::Terminal(frame)) => {
                let encoded = base64::engine::general_purpose::STANDARD.encode(&frame.bytes);
                let line = serde_json::json!({
                    "type": "terminal.frame",
                    "seq": frame.seq,
                    "encoding": "ansi",
                    "width": frame.width,
                    "height": frame.height,
                    "full": frame.full,
                    "bytes": encoded,
                });
                serde_json::to_writer(&mut stdout, &line)?;
                stdout.write_all(b"\n")?;
                stdout.flush()?;
            }
            Ok(ServerMessage::ServerShutdown { reason }) => {
                let line = serde_json::json!({
                    "type": "terminal.closed",
                    "reason": reason,
                });
                serde_json::to_writer(&mut stdout, &line)?;
                stdout.write_all(b"\n")?;
                stdout.flush()?;
                return Ok(());
            }
            Ok(ServerMessage::Graphics { .. }) => {}
            Ok(_) => {}
            Err(protocol::FramingError::UnexpectedEof) => return Ok(()),
            Err(err) => return Err(io::Error::other(err.to_string())),
        }
    }
}

#[derive(serde::Deserialize)]
#[serde(tag = "type")]
enum TerminalControlCommand {
    #[serde(rename = "terminal.input")]
    Input {
        text: Option<String>,
        bytes: Option<String>,
    },
    #[serde(rename = "terminal.resize")]
    Resize {
        cols: u16,
        rows: u16,
        #[serde(default)]
        cell_width_px: u32,
        #[serde(default)]
        cell_height_px: u32,
    },
    #[serde(rename = "terminal.scroll")]
    Scroll {
        direction: TerminalControlScrollDirection,
        lines: u16,
        #[serde(default)]
        source: TerminalControlScrollSource,
        #[serde(default)]
        column: Option<u16>,
        #[serde(default)]
        row: Option<u16>,
        #[serde(default)]
        modifiers: u8,
    },
    #[serde(rename = "terminal.release")]
    Release {},
}

#[derive(Clone, Copy, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
enum TerminalControlScrollDirection {
    Up,
    Down,
}

#[derive(Clone, Copy, Default, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
enum TerminalControlScrollSource {
    #[default]
    Wheel,
    PageKey,
}

fn terminal_control_command_from_json(raw: &str) -> Result<ClientMessage, String> {
    let command = serde_json::from_str::<TerminalControlCommand>(raw)
        .map_err(|err| format!("invalid json command: {err}"))?;
    match command {
        TerminalControlCommand::Input { text, bytes } => {
            let data = match (text, bytes) {
                (Some(_), Some(_)) => {
                    return Err("terminal.input accepts text or bytes, not both".into())
                }
                (Some(text), None) => text.into_bytes(),
                (None, Some(bytes)) => base64::engine::general_purpose::STANDARD
                    .decode(bytes)
                    .map_err(|err| format!("invalid terminal.input bytes: {err}"))?,
                (None, None) => Vec::new(),
            };
            Ok(ClientMessage::Input { data })
        }
        TerminalControlCommand::Resize {
            cols,
            rows,
            cell_width_px,
            cell_height_px,
        } => {
            if cols == 0 || rows == 0 {
                return Err("terminal.resize cols and rows must be greater than 0".into());
            }
            Ok(ClientMessage::Resize {
                cols,
                rows,
                cell_width_px,
                cell_height_px,
            })
        }
        TerminalControlCommand::Scroll {
            direction,
            lines,
            source,
            column,
            row,
            modifiers,
        } => {
            if lines == 0 {
                return Err("terminal.scroll lines must be greater than 0".into());
            }
            let direction = match direction {
                TerminalControlScrollDirection::Up => AttachScrollDirection::Up,
                TerminalControlScrollDirection::Down => AttachScrollDirection::Down,
            };
            let source = match source {
                TerminalControlScrollSource::Wheel => AttachScrollSource::Wheel,
                TerminalControlScrollSource::PageKey => AttachScrollSource::PageKey {
                    input: match direction {
                        AttachScrollDirection::Up => b"\x1b[5~".to_vec(),
                        AttachScrollDirection::Down => b"\x1b[6~".to_vec(),
                    },
                },
            };
            Ok(ClientMessage::AttachScroll {
                source,
                direction,
                lines,
                column,
                row,
                modifiers,
            })
        }
        TerminalControlCommand::Release {} => Ok(ClientMessage::Detach),
    }
}

fn run_client_with_mode(
    requested_encoding: RenderEncoding,
    attach_request: Option<(String, bool)>,
    attach_escape: Option<AttachEscapeState>,
    log_message: &'static str,
) -> io::Result<()> {
    init_logging();

    let loaded_config = crate::config::Config::load();
    crate::terminal_modes::clear_host_mouse_reporting(&mut io::stdout())?;
    let mouse_capture = loaded_config.config.ui.mouse_capture;
    let mouse_scroll_lines = loaded_config.config.ui.mouse_scroll_lines();
    let redraw_on_focus_gained = loaded_config.config.ui.redraw_on_focus_gained;
    let host_cursor = loaded_config.config.ui.host_cursor;
    let direct_attach_requested = attach_request.is_some();
    #[cfg(unix)]
    let remote_image_paste_key = client_remote_image_paste_key(&loaded_config.config);
    let kitty_graphics_enabled =
        loaded_config.config.experimental.kitty_graphics && !direct_attach_requested;
    // Resolved before the config is partially moved into the struct below.
    let chrome_peer_specs = chrome_peers(&loaded_config.config);
    let chrome_input_app = loaded_config.config.experimental.client_chrome.then(|| {
        let state = crate::app::AppState::projected_for_client(&loaded_config.config);
        Box::new(crate::app::App::projected_client(
            &loaded_config.config,
            state,
        ))
    });
    let loop_config = ClientLoopConfig {
        sound_config: loaded_config.config.ui.sound,
        mouse_scroll_lines,
        redraw_on_focus_gained,
        host_cursor,
        kitty_graphics_enabled,
        mouse_capture_active: mouse_capture,
        #[cfg(unix)]
        remote_image_paste_key,
        client_chrome: loaded_config.config.experimental.client_chrome && !direct_attach_requested,
        chrome_appearance: loaded_config.config.experimental.client_chrome.then(|| {
            Box::new(ChromeAppearance {
                input_app: chrome_input_app.unwrap_or_else(|| {
                    Box::new(crate::app::App::projected_client(
                        &crate::config::Config::default(),
                        crate::app::AppState::projected(),
                    ))
                }),
                peers: chrome_peer_specs,
            })
        }),
    };

    let socket_path = client_socket_path();
    crate::logging::startup("client");
    info!(path = %socket_path.display(), "{log_message}");

    // Try to connect to the server.
    let mut stream = match crate::ipc::connect_local_stream(&socket_path) {
        Ok(s) => s,
        Err(err) => {
            // Server unreachable — show clear error and exit.
            let client_err = ClientError::ConnectionFailed(err);
            eprintln!("herdr: {client_err}");
            std::process::exit(1);
        }
    };

    // Get the terminal geometry before handshake (before raw mode).
    let (cols, rows, cell_width_px, cell_height_px) =
        current_terminal_geometry(kitty_graphics_enabled);

    // Perform handshake while the stream is still in blocking mode.
    let negotiated_encoding = match do_handshake(
        &mut stream,
        cols,
        rows,
        cell_width_px,
        cell_height_px,
        requested_encoding,
        direct_attach_requested,
    ) {
        Ok(encoding) => encoding,
        Err(err) => {
            eprintln!("herdr: {err}");
            std::process::exit(1);
        }
    };

    if let Some((terminal_id, takeover)) = attach_request {
        let attach = ClientMessage::AttachTerminal {
            terminal_id,
            takeover,
        };
        if let Err(err) = write_to_server(&mut stream, &attach) {
            eprintln!("herdr: failed to request terminal attach: {err}");
            std::process::exit(1);
        }
    }

    // Now set up the terminal. This must happen AFTER the handshake succeeds,
    // so we don't leave the terminal in raw mode if the server rejects us.
    let direct_attach = attach_escape.is_some();
    let terminal_guard = if direct_attach {
        setup_direct_attach_terminal()
    } else {
        setup_terminal(mouse_capture)
    }
    .map_err(|err| {
        eprintln!("herdr: failed to set up terminal: {err}");
        err
    })?;

    // Install a panic hook to restore the terminal on panic (same as monolithic).
    let panic_resets_modify_other_keys = terminal_guard.reset_modify_other_keys;
    let panic_resets_host_color_scheme_reports = terminal_guard.reset_host_color_scheme_reports;
    #[cfg(windows)]
    let panic_restore_windows_input_mode = terminal_guard.restore_windows_input_mode;
    let original_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        restore_terminal_state(
            panic_resets_modify_other_keys,
            panic_resets_host_color_scheme_reports,
            #[cfg(windows)]
            panic_restore_windows_input_mode,
        );
        original_hook(info);
    }));

    // Create the tokio runtime.
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(io::Error::other)?;

    let should_quit = Arc::new(AtomicBool::new(false));

    // Install Ctrl+C handler.
    let quit_flag = should_quit.clone();
    let _ = ctrlc::set_handler(move || {
        quit_flag.store(true, Ordering::Release);
    });

    let result = rt.block_on(async {
        run_client_loop(
            stream,
            cols,
            rows,
            should_quit,
            loop_config,
            negotiated_encoding,
            attach_escape,
        )
        .await
    });

    // Restore the terminal before printing any final status message.
    drop(terminal_guard);

    if let Err(err) = result {
        eprintln!("herdr: {err}");
        rt.shutdown_timeout(Duration::from_millis(100));
        crate::logging::shutdown("client");

        if matches!(
            err,
            ClientError::ServerShutdown {
                reason: Some(reason)
            } if reason == "detached"
        ) {
            return Ok(());
        }

        std::process::exit(1);
    }

    rt.shutdown_timeout(Duration::from_millis(100));
    crate::logging::shutdown("client");
    Ok(())
}

/// The main client event loop.
///
/// Uses a threaded architecture:
/// - stdin reader thread → sends raw input bytes to main loop
/// - resize poller thread → sends resize events to main loop
/// - server reader thread → reads ServerMessages and sends to main loop
/// - main loop: coordinates input, output, and server communication
async fn run_client_loop(
    stream: LocalStream,
    cols: u16,
    rows: u16,
    should_quit: Arc<AtomicBool>,
    config: ClientLoopConfig,
    negotiated_encoding: RenderEncoding,
    attach_escape: Option<AttachEscapeState>,
) -> Result<(), ClientError> {
    #[cfg(windows)]
    let _ = config.mouse_scroll_lines;
    // Created before anything that might need to wake this loop. Federated
    // peers get their own reader threads which queue into the runner rather
    // than into this channel, and they have to be able to say so from the
    // moment their wire opens -- a wire that opens without a waker never gets
    // one, because each connection clones the sink it was given.
    let (event_tx, mut event_rx) = tokio::sync::mpsc::channel::<ClientLoopEvent>(256);
    let draw_host_cursor = attach_escape.is_none() && should_draw_host_cursor(config.host_cursor);
    #[cfg(unix)]
    let is_remote_client = is_remote_client_process();

    let mut state = ClientState {
        blit_encoder: render_ansi::BlitEncoder::new(),
        mouse_capture_active: config.mouse_capture_active,
        keyboard_report_all_active: false,
        reported_size: (cols, rows),
        sound_config: config.sound_config,
        kitty_graphics_enabled: config.kitty_graphics_enabled,
        attach_escape,
        #[cfg(unix)]
        mouse_scroll_lines: config.mouse_scroll_lines,
        #[cfg(unix)]
        remote_image_paste_key: config.remote_image_paste_key,
        redraw_on_focus_gained: config.redraw_on_focus_gained,
        repaint_pending: false,
        draw_host_cursor,
        chrome: None,
        federation: None,
        primary_handle: None,
        pane_frames: HashMap::new(),
    };

    // Self-drawn chrome is best-effort: if the API socket is unreachable the
    // client falls back to server-drawn chrome rather than refusing to start.
    // An experimental flag should not be able to make herdr unusable.
    if config.client_chrome {
        if let Some(appearance) = config.chrome_appearance {
            match client_chrome::ClientChrome::connect_interactive(
                &appearance.peers,
                appearance.input_app,
                (cols, rows),
            ) {
                Ok(chrome) => {
                    let primary = chrome.primary_handle().map(str::to_owned);
                    let focused = chrome.focused_handle().to_owned();
                    let pane = chrome.pane_area();
                    let wires: Vec<(String, std::path::PathBuf)> = chrome
                        .wire_peers()
                        .map(|(handle, socket)| (handle.to_owned(), socket.to_owned()))
                        .collect();
                    let mut runner = federated_runner::FederatedRunner::new(
                        federated_client::FederatedClient::new(
                            arbitration::ClipboardPolicy::FocusedServerOnly,
                            64,
                        ),
                        event_tx.clone(),
                    );
                    if let Some(primary) = primary.as_deref() {
                        if let Err(err) = runner.register_external(primary) {
                            warn!(%primary, ?err, "could not register primary federated wire");
                        }
                    }
                    runner.client_mut().focus(&focused);
                    for (handle, socket) in wires {
                        if primary.as_deref() == Some(handle.as_str()) {
                            continue;
                        }
                        let transport = crate::transport::LocalTransport::new(
                            crate::transport::Endpoint::path(socket.clone()),
                        );
                        if let Err(err) = runner.attach_with_geometry(
                            handle.clone(),
                            &transport,
                            cols,
                            rows,
                            pane.width,
                            pane.height,
                        ) {
                            let reason = err.to_string();
                            let _ = runner
                                .client_mut()
                                .lose_server(&handle, Some(reason.clone()));
                            warn!(%handle, socket = %socket.display(), %reason, "could not attach federated wire");
                        }
                    }
                    state.federation = Some(Box::new(runner));
                    state.primary_handle = primary;
                    state.chrome = Some(Box::new(chrome));
                }
                Err(err) => {
                    warn!(err = %err, "client chrome unavailable; using server chrome");
                }
            }
        }
    }
    debug!(?negotiated_encoding, "client render encoding active");
    let host_mouse_capture_active = Arc::new(AtomicBool::new(state.mouse_capture_active));

    // Spawn the stdin reader thread.
    let will_query_host_terminal_theme =
        state.attach_escape.is_none() && should_query_host_terminal_theme();
    let stdin_quit = should_quit.clone();
    let stdin_tx = event_tx.clone();
    let stdin_mouse_capture_active = host_mouse_capture_active.clone();
    std::thread::spawn(move || {
        input::stdin_reader_loop(
            stdin_tx,
            &stdin_quit,
            will_query_host_terminal_theme,
            stdin_mouse_capture_active,
        );
    });

    if will_query_host_terminal_theme {
        query_host_terminal_theme();
    }

    // Spawn the resize poller thread.
    let resize_quit = should_quit.clone();
    let resize_tx = event_tx.clone();
    let kitty_graphics_enabled = state.kitty_graphics_enabled;
    std::thread::spawn(move || {
        resize_poll_loop(resize_tx, cols, rows, kitty_graphics_enabled, &resize_quit);
    });

    // Spawn the server reader thread (blocking reads from the socket).
    // Clone the stream's file descriptor so we can read from a blocking stream.
    let server_read_quit = should_quit.clone();
    let server_read_tx = event_tx.clone();
    let read_stream = stream.try_clone().map_err(ClientError::ConnectionFailed)?;
    std::thread::spawn(move || {
        let max_frame_size = if kitty_graphics_enabled {
            MAX_GRAPHICS_FRAME_SIZE
        } else {
            MAX_FRAME_SIZE
        };
        server_reader_thread(
            read_stream,
            server_read_tx,
            &server_read_quit,
            max_frame_size,
        );
    });

    // Use the original stream for writing (blocking is fine since we write
    // from the async loop).
    let mut write_stream = stream;
    write_stream
        .set_nonblocking(false)
        .map_err(ClientError::ConnectionFailed)?;

    // Tell the server how much room self-drawn chrome leaves, which is also how
    // it learns to stop sending its own. Failing here drops back to
    // server-drawn chrome rather than leaving the two disagreeing about who
    // draws what.
    if let Some(chrome) = state.chrome.as_ref() {
        let pane = chrome.pane_area();
        match write_to_server(
            &mut write_stream,
            &ClientMessage::ChromeGeometry {
                cols: pane.width,
                rows: pane.height,
            },
        ) {
            Ok(()) => info!(
                sidebar = pane.x,
                pane_cols = pane.width,
                pane_rows = pane.height,
                "drawing chrome client-side"
            ),
            Err(err) => {
                warn!(err = %err, "could not report chrome geometry; using server chrome");
                state.chrome = None;
            }
        }
    }

    // This (foreground) client owns the prefix ASCII input-source switch; a no-op on non-macOS.
    use crate::platform::PrefixInputSource;
    let mut prefix_input_source = crate::platform::RealPrefixInputSource::default();
    let mut pending_events = VecDeque::new();

    // Main event loop.
    while !should_quit.load(Ordering::Acquire) {
        let event = match pending_events.pop_front() {
            Some(event) => event,
            None => tokio::select! {
                ev = event_rx.recv() => ev.unwrap_or(ClientLoopEvent::Timer),
                _ = tokio::time::sleep(Duration::from_millis(100)) => ClientLoopEvent::Timer,
            },
        };

        match event {
            #[cfg(unix)]
            ClientLoopEvent::StdinInput(data) => {
                let data = if let Some(attach_escape) = &mut state.attach_escape {
                    match attach_escape.filter_input(
                        data,
                        state.reported_size.1,
                        state.mouse_scroll_lines,
                    ) {
                        AttachInputAction::Forward(data) => data,
                        AttachInputAction::Scroll {
                            source,
                            direction,
                            lines,
                            column,
                            row,
                            modifiers,
                        } => {
                            let msg = ClientMessage::AttachScroll {
                                source,
                                direction,
                                lines,
                                column,
                                row,
                                modifiers,
                            };
                            if let Err(e) = write_to_server(&mut write_stream, &msg) {
                                return Err(ClientError::ConnectionLost(e));
                            }
                            continue;
                        }
                        AttachInputAction::Detach => {
                            let _ = write_to_server(&mut write_stream, &ClientMessage::Detach);
                            return Ok(());
                        }
                        AttachInputAction::None => continue,
                    }
                } else {
                    let events = crate::raw_input::parse_raw_input_bytes_sync(&data);
                    if crate::raw_input::events_require_host_surface_redraw(
                        &events,
                        state.redraw_on_focus_gained,
                    ) {
                        state.request_repaint();
                    }
                    if crate::raw_input::events_require_host_terminal_theme_query(&events) {
                        query_host_terminal_theme();
                    }
                    data
                };
                if should_bridge_clipboard_image_paste(
                    &data,
                    is_remote_client,
                    state.remote_image_paste_key,
                ) {
                    if let Some(image) = crate::platform::read_clipboard_image() {
                        if image.bytes.len() > MAX_CLIPBOARD_IMAGE_PAYLOAD {
                            warn!(
                                bytes = image.bytes.len(),
                                max = MAX_CLIPBOARD_IMAGE_PAYLOAD,
                                "local clipboard image is too large to bridge"
                            );
                            continue;
                        }
                        info!(
                            bytes = image.bytes.len(),
                            extension = image.extension,
                            "bridging local clipboard image paste to remote server"
                        );
                        let msg = ClientMessage::ClipboardImage {
                            extension: image.extension.to_owned(),
                            data: image.bytes,
                        };
                        if let Err(e) = write_to_server(&mut write_stream, &msg) {
                            return Err(ClientError::ConnectionLost(e));
                        }
                        continue;
                    }
                    info!(
                        "clipboard image paste trigger received, but local clipboard has no image"
                    );
                }
                if let Some(image) = read_image_file_from_terminal_drop(&data, is_remote_client) {
                    info!(
                        bytes = image.bytes.len(),
                        extension = image.extension,
                        "bridging local image file drop to remote server"
                    );
                    let msg = ClientMessage::ClipboardImage {
                        extension: image.extension.to_owned(),
                        data: image.bytes,
                    };
                    if let Err(e) = write_to_server(&mut write_stream, &msg) {
                        return Err(ClientError::ConnectionLost(e));
                    }
                    continue;
                }
                let data = if let Some(chrome) = state.chrome.as_mut() {
                    let primary = chrome.primary_handle().map(str::to_owned);
                    match chrome.route_host_input(data) {
                        input_routing::RoutedInput::Client(events) => {
                            chrome.apply_client_input(events);
                            if chrome.take_detach_request() {
                                return Err(ClientError::ServerShutdown {
                                    reason: Some("detached".to_owned()),
                                });
                            }
                            let reload_config = chrome.take_config_reload_request();
                            // Detaching or ending a session changes the
                            // sidebar itself, so the repaint below has to
                            // see it.
                            chrome.take_connection_request();
                            attach_requested_connection(chrome);
                            let focused = chrome.focused_handle().to_owned();
                            if let Some(runner) = state.federation.as_mut() {
                                runner.client_mut().focus(&focused);
                            }
                            if reload_config {
                                reload_local_client_config(
                                    &mut state.sound_config,
                                    &mut state.redraw_on_focus_gained,
                                    &mut state.draw_host_cursor,
                                    state.chrome.as_deref_mut(),
                                    #[cfg(unix)]
                                    &mut state.remote_image_paste_key,
                                );
                            }
                            state.request_repaint();
                            queue_chrome_repaint(&state, &mut pending_events, &focused);
                            continue;
                        }
                        input_routing::RoutedInput::Forward { handle, data }
                            if primary.as_deref() == Some(handle.as_str()) =>
                        {
                            data
                        }
                        input_routing::RoutedInput::Forward { handle, data } => {
                            let result = state.federation.as_mut().map_or_else(
                                || {
                                    Err(io::Error::new(
                                        io::ErrorKind::NotConnected,
                                        "federated wire driver is unavailable",
                                    ))
                                },
                                |runner| runner.send(&handle, &ClientMessage::Input { data }),
                            );
                            if let Err(err) = result {
                                warn!(%handle, %err, "could not forward input to federated server");
                            }
                            continue;
                        }
                        input_routing::RoutedInput::Refused { mode } => {
                            warn!(?mode, "client input refused without an owning server");
                            continue;
                        }
                    }
                } else {
                    data
                };
                let msg = ClientMessage::Input { data };
                if let Err(e) = write_to_server(&mut write_stream, &msg) {
                    return Err(ClientError::ConnectionLost(e));
                }
            }
            #[cfg(windows)]
            ClientLoopEvent::StdinEvents(events) => {
                if state.attach_escape.is_some() {
                    continue;
                }
                let raw_events = events
                    .iter()
                    .map(crate::protocol::ClientInputEvent::to_raw_input_event)
                    .collect::<Vec<_>>();
                if crate::raw_input::events_require_host_surface_redraw(
                    &raw_events,
                    state.redraw_on_focus_gained,
                ) {
                    state.request_repaint();
                }
                if let Some(chrome) = state.chrome.as_mut() {
                    let primary = chrome.primary_handle().map(str::to_owned);
                    match chrome.input_destination() {
                        input_routing::InputDestination::Client => {
                            chrome.apply_client_input(raw_events);
                            if chrome.take_detach_request() {
                                return Err(ClientError::ServerShutdown {
                                    reason: Some("detached".to_owned()),
                                });
                            }
                            let reload_config = chrome.take_config_reload_request();
                            // Detaching or ending a session changes the
                            // sidebar itself, so the repaint below has to
                            // see it.
                            chrome.take_connection_request();
                            attach_requested_connection(chrome);
                            let focused = chrome.focused_handle().to_owned();
                            if let Some(runner) = state.federation.as_mut() {
                                runner.client_mut().focus(&focused);
                            }
                            if reload_config {
                                reload_local_client_config(
                                    &mut state.sound_config,
                                    &mut state.redraw_on_focus_gained,
                                    &mut state.draw_host_cursor,
                                    state.chrome.as_deref_mut(),
                                    #[cfg(unix)]
                                    &mut state.remote_image_paste_key,
                                );
                            }
                            state.request_repaint();
                            queue_chrome_repaint(&state, &mut pending_events, &focused);
                            continue;
                        }
                        input_routing::InputDestination::Forward(handle)
                            if primary.as_deref() == Some(handle.as_str()) => {}
                        input_routing::InputDestination::Forward(handle) => {
                            let result = state.federation.as_mut().map_or_else(
                                || {
                                    Err(io::Error::new(
                                        io::ErrorKind::NotConnected,
                                        "federated wire driver is unavailable",
                                    ))
                                },
                                |runner| {
                                    runner.send(
                                        &handle,
                                        &ClientMessage::InputEvents {
                                            events: events.clone(),
                                        },
                                    )
                                },
                            );
                            if let Err(err) = result {
                                warn!(%handle, %err, "could not forward input to federated server");
                            }
                            continue;
                        }
                        input_routing::InputDestination::Refused(mode) => {
                            warn!(?mode, "client input refused without an owning server");
                            continue;
                        }
                    }
                }
                let msg = ClientMessage::InputEvents { events };
                if let Err(e) = write_to_server(&mut write_stream, &msg) {
                    return Err(ClientError::ConnectionLost(e));
                }
            }
            ClientLoopEvent::Resize(new_cols, new_rows, cell_width_px, cell_height_px) => {
                state.reported_size = (new_cols, new_rows);
                let msg = ClientMessage::Resize {
                    cols: new_cols,
                    rows: new_rows,
                    cell_width_px,
                    cell_height_px,
                };
                if let Err(e) = write_to_server(&mut write_stream, &msg) {
                    return Err(ClientError::ConnectionLost(e));
                }
                if let Some(runner) = state.federation.as_mut() {
                    for (handle, err) in runner.broadcast(&msg) {
                        warn!(%handle, %err, "could not resize federated server");
                    }
                }
                // Self-drawn chrome owns the sidebar's width, so the server
                // cannot work out the new pane area on its own — it only ever
                // hears the whole terminal. Without this the client composes
                // against the old size while the server keeps sizing panes to
                // the pane area reported at startup, and every resize leaves
                // the two disagreeing.
                if let Some(chrome) = state.chrome.as_mut() {
                    chrome.resize(new_cols, new_rows);
                    let pane = chrome.pane_area();
                    let geometry = ClientMessage::ChromeGeometry {
                        cols: pane.width,
                        rows: pane.height,
                    };
                    if let Err(e) = write_to_server(&mut write_stream, &geometry) {
                        return Err(ClientError::ConnectionLost(e));
                    }
                    if let Some(runner) = state.federation.as_mut() {
                        for (handle, err) in
                            runner.broadcast_chrome_geometry(pane.width, pane.height)
                        {
                            warn!(%handle, %err, "could not update federated chrome geometry");
                        }
                    }
                }
            }
            ClientLoopEvent::ServerMessage(msg) if state.federation.is_some() => {
                if let (Some(handle), Some(runner)) =
                    (state.primary_handle.as_deref(), state.federation.as_mut())
                {
                    let _ = runner.deliver_external(handle, msg);
                }
            }
            ClientLoopEvent::ServerMessage(msg) | ClientLoopEvent::FederatedMessage(msg) => {
                match msg {
                    // The thin client lets the server resolve the cursor for it, so
                    // it has no use for the per-pane inputs. Ignored rather than
                    // treated as unexpected: a server may send these to whichever
                    // client asked, and this one simply did not.
                    ServerMessage::PaneCursor { .. } => {}
                    ServerMessage::Frame(frame_data) => {
                        // With self-drawn chrome the server sends pane content
                        // only, so the sidebar is drawn here and the pane laid over
                        // it before anything reaches the blit encoder — which still
                        // sees one full-terminal frame, exactly as before.
                        let frame_data = match state.chrome.as_mut() {
                            Some(chrome) => {
                                let _ = chrome.poll(Duration::from_millis(2));
                                chrome.compose_frame(&frame_data)
                            }
                            None => frame_data,
                        };
                        let frame_data = if state.draw_host_cursor {
                            render_ansi::frame_with_drawn_cursor(frame_data)
                        } else {
                            frame_data
                        };
                        let encoded = if state.draw_host_cursor {
                            state.blit_encoder.encode_with_suppressed_visible_cursor(
                                &frame_data,
                                state.repaint_pending,
                            )
                        } else {
                            state
                                .blit_encoder
                                .encode(&frame_data, state.repaint_pending)
                        };
                        let mut stdout = io::stdout();
                        let graphics = if state.kitty_graphics_enabled {
                            frame_data.graphics.as_slice()
                        } else {
                            &[]
                        };
                        let _ = write_encoded_frame_with_graphics(
                            &mut stdout,
                            &encoded.bytes,
                            graphics,
                        );
                        let _ = stdout.flush();
                        state.blit_encoder.commit(frame_data, encoded);
                        state.repaint_pending = false;
                    }
                    // Unreachable in practice: only federated peers negotiate
                    // deltas, and those are resolved into whole frames as they
                    // enter the connection inbox. A delta here means a server
                    // sent an encoding this connection never asked for, which
                    // is worth saying rather than drawing.
                    ServerMessage::FrameDelta(_) => {
                        warn!("ignoring a frame delta on a connection that asked for whole frames");
                    }
                    ServerMessage::Terminal(frame) => {
                        if state.kitty_graphics_enabled
                            && contains_kitty_graphics_bytes(&frame.bytes)
                        {
                            record_received_kitty_graphics(&frame.bytes);
                        }
                        let mut stdout = io::stdout();
                        let _ = stdout.write_all(&frame.bytes);
                        let _ = stdout.flush();
                    }
                    ServerMessage::Graphics { bytes } => {
                        if state.kitty_graphics_enabled {
                            record_received_kitty_graphics(&bytes);
                            let mut stdout = io::stdout();
                            let _ = stdout.write_all(&bytes);
                            let _ = stdout.flush();
                        }
                    }
                    ServerMessage::ServerShutdown { reason } => {
                        return Err(ClientError::ServerShutdown { reason });
                    }
                    ServerMessage::Notify {
                        kind,
                        message,
                        body,
                    } => {
                        handle_notify(kind, &message, body.as_deref(), &state.sound_config);
                    }
                    ServerMessage::Clipboard { data } => {
                        forward_clipboard(&data);
                        let _ = io::stdout().flush();
                    }
                    ServerMessage::WindowTitle { title } => {
                        write_window_title(title.as_deref());
                        let _ = io::stdout().flush();
                    }
                    ServerMessage::ReloadSoundConfig => {
                        reload_local_client_config(
                            &mut state.sound_config,
                            &mut state.redraw_on_focus_gained,
                            &mut state.draw_host_cursor,
                            state.chrome.as_deref_mut(),
                            #[cfg(unix)]
                            &mut state.remote_image_paste_key,
                        );
                    }
                    ServerMessage::MouseCapture { enabled } => {
                        let desired = enabled;
                        if desired != state.mouse_capture_active {
                            set_mouse_capture(desired).map_err(ClientError::ConnectionFailed)?;
                            #[cfg(windows)]
                            if windows_vti_input_backend_enabled() {
                                let _ = enable_windows_virtual_terminal_input();
                            }
                            state.mouse_capture_active = desired;
                            host_mouse_capture_active.store(desired, Ordering::Release);
                        }
                    }
                    ServerMessage::KittyKeyboardReportAll { enabled } => {
                        if enabled != state.keyboard_report_all_active {
                            crate::terminal_modes::set_host_kitty_keyboard_report_all(
                                &mut io::stdout(),
                                enabled,
                            )
                            .map_err(ClientError::ConnectionFailed)?;
                            state.keyboard_report_all_active = enabled;
                        }
                    }
                    ServerMessage::PrefixInputSource { active } => {
                        if active {
                            prefix_input_source.switch_to_ascii();
                        } else {
                            prefix_input_source.restore();
                        }
                    }
                    ServerMessage::Welcome { .. } => {
                        debug!("received unexpected Welcome in main loop");
                    }
                    ServerMessage::ConfigDiagnostic { .. } => {
                        debug!("received config diagnostic without client chrome");
                    }
                }
            }
            ClientLoopEvent::ServerDisconnected => {
                if let (Some(handle), Some(runner)) =
                    (state.primary_handle.as_deref(), state.federation.as_mut())
                {
                    let effects = runner.client_mut().lose_server(handle, None);
                    queue_federated_effects(&mut state, &mut pending_events, effects);
                } else {
                    return Err(ClientError::ConnectionLost(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "server closed connection",
                    )));
                }
            }
            // Waking was the whole point; the pump at the end of this
            // iteration is what reads the queue.
            ClientLoopEvent::FederatedReady => {}
            ClientLoopEvent::Timer => {
                retry_lost_servers(&mut state);
                let polled = state
                    .chrome
                    .as_mut()
                    .is_some_and(|chrome| chrome.poll(Duration::from_millis(2)).unwrap_or(false));
                // A spinner has to keep moving while nothing else is happening,
                // and nothing else is happening is exactly when this timer
                // fires. Without it the animation stops the moment the pane
                // goes quiet, which is most of the time an agent is working.
                let animating = state
                    .chrome
                    .as_ref()
                    .is_some_and(|chrome| chrome.has_working_agent());
                let changed = polled || animating;
                if changed {
                    if let Some(frame) = state
                        .chrome
                        .as_ref()
                        .and_then(|chrome| state.pane_frames.get(chrome.focused_handle()))
                        .cloned()
                    {
                        pending_events.push_back(ClientLoopEvent::FederatedMessage(
                            ServerMessage::Frame(frame),
                        ));
                    }
                }
            }
        }

        sync_federated_focus(&mut state);
        if let Some(runner) = state.federation.as_mut() {
            let effects = runner.pump();
            queue_federated_effects(&mut state, &mut pending_events, effects);
        }
    }

    // Clean exit (Ctrl+C). Send Detach before closing.
    let detach = ClientMessage::Detach;
    let _ = write_to_server(&mut write_stream, &detach);
    let _ = io::stdout().flush();

    Ok(())
}

// ---------------------------------------------------------------------------
// Server reader thread
// ---------------------------------------------------------------------------

/// Blocking thread that reads ServerMessages from the server and sends them
/// to the main event loop.
fn server_reader_thread(
    mut stream: LocalStream,
    event_tx: tokio::sync::mpsc::Sender<ClientLoopEvent>,
    should_quit: &Arc<AtomicBool>,
    max_frame_size: usize,
) {
    // Ensure the read stream is in blocking mode to avoid WouldBlock errors
    // from read_exact inside read_message. The stream should already be
    // blocking after handshake, but we enforce it here as a safety measure.
    if stream.set_nonblocking(false).is_err() {
        // If we can't set blocking mode, the stream is likely broken.
        let _ = event_tx.blocking_send(ClientLoopEvent::ServerDisconnected);
        return;
    }

    loop {
        if should_quit.load(Ordering::Acquire) {
            break;
        }

        match protocol::read_message(&mut stream, max_frame_size) {
            Ok(msg) => {
                if event_tx
                    .blocking_send(ClientLoopEvent::ServerMessage(msg))
                    .is_err()
                {
                    break; // Main loop gone.
                }
            }
            Err(protocol::FramingError::UnexpectedEof) => {
                // Server closed connection.
                let _ = event_tx.blocking_send(ClientLoopEvent::ServerDisconnected);
                break;
            }
            Err(protocol::FramingError::Io(err)) if err.kind() == io::ErrorKind::WouldBlock => {
                // Should not happen with blocking mode, but handle gracefully
                // in case the stream was set nonblocking by another clone.
                std::thread::sleep(Duration::from_millis(1));
                continue;
            }
            Err(err) => {
                warn!(err = %err, "server read error");
                let _ = event_tx.blocking_send(ClientLoopEvent::ServerDisconnected);
                break;
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Write helper
// ---------------------------------------------------------------------------

/// Writes a message to the server stream (blocking).
fn write_to_server(stream: &mut LocalStream, msg: &ClientMessage) -> io::Result<()> {
    protocol::write_message(stream, msg).map_err(|e| io::Error::other(e.to_string()))
}

// ---------------------------------------------------------------------------
// Notifications
// ---------------------------------------------------------------------------

#[cfg(unix)]
fn client_remote_image_paste_key(
    config: &crate::config::Config,
) -> Option<(crossterm::event::KeyCode, crossterm::event::KeyModifiers)> {
    if !is_remote_client_process() {
        return None;
    }

    match config.remote_image_paste_key() {
        Ok(key) => key,
        Err(diagnostic) => {
            warn!(diagnostic = %diagnostic, "local remote image paste key config diagnostic");
            None
        }
    }
}

fn reload_local_client_config(
    sound_config: &mut crate::config::SoundConfig,
    redraw_on_focus_gained: &mut bool,
    draw_host_cursor: &mut bool,
    chrome: Option<&mut client_chrome::ClientChrome>,
    #[cfg(unix)] remote_image_paste_key: &mut Option<(
        crossterm::event::KeyCode,
        crossterm::event::KeyModifiers,
    )>,
) {
    match crate::config::load_live_config() {
        Ok(loaded) => {
            for diagnostic in loaded.config.ui.sound.diagnostics() {
                warn!(diagnostic = %diagnostic, "local sound config diagnostic");
            }
            #[cfg(unix)]
            let loaded_remote_image_paste_key = client_remote_image_paste_key(&loaded.config);
            if let Some(chrome) = chrome {
                chrome.apply_client_config(&loaded.config);
            }
            *sound_config = loaded.config.ui.sound;
            *redraw_on_focus_gained = loaded.config.ui.redraw_on_focus_gained;
            *draw_host_cursor = should_draw_host_cursor(loaded.config.ui.host_cursor);
            #[cfg(unix)]
            {
                *remote_image_paste_key = loaded_remote_image_paste_key;
            }
            debug!("reloaded local client config");
        }
        Err(diagnostics) => {
            warn!(diagnostics = ?diagnostics, "failed to reload local client config; keeping current client config");
        }
    }
}

fn handle_notify(
    kind: NotifyKind,
    message: &str,
    body: Option<&str>,
    sound_config: &crate::config::SoundConfig,
) {
    handle_notify_with_notifiers(
        kind,
        message,
        body,
        sound_config,
        crate::terminal_notify::show_notification,
        crate::platform::show_desktop_notification,
    );
}

fn handle_notify_with_notifiers(
    kind: NotifyKind,
    message: &str,
    body: Option<&str>,
    sound_config: &crate::config::SoundConfig,
    mut show_terminal_notification: impl FnMut(&str, Option<&str>) -> io::Result<bool>,
    mut show_system_notification: impl FnMut(&str, Option<&str>) -> io::Result<bool>,
) {
    match kind {
        NotifyKind::Sound => {
            let Some(sound) = sound_from_notify_message(message) else {
                warn!(
                    message = message,
                    "received unknown sound notification from server"
                );
                return;
            };
            if sound_config.enabled {
                crate::sound::play(sound, sound_config);
            }
        }
        NotifyKind::Toast => {
            debug!(
                message = message,
                "received terminal toast notification from server"
            );
            if let Err(err) = show_terminal_notification(message, body) {
                warn!(err = %err, "failed to emit terminal notification");
            }
        }
        NotifyKind::SystemToast => {
            debug!(
                message = message,
                "received system toast notification from server"
            );
            if let Err(err) = show_system_notification(message, body) {
                warn!(err = %err, "failed to emit system notification");
            }
        }
    }
}

fn sound_from_notify_message(message: &str) -> Option<crate::sound::Sound> {
    match message {
        "agent done" => Some(crate::sound::Sound::Done),
        "agent attention" => Some(crate::sound::Sound::Request),
        _ => None,
    }
}

#[cfg(unix)]
fn should_bridge_clipboard_image_paste(
    data: &[u8],
    is_remote_client: bool,
    remote_image_paste_key: Option<(crossterm::event::KeyCode, crossterm::event::KeyModifiers)>,
) -> bool {
    if data == b"\x1b[200~\x1b[201~" {
        return is_remote_client;
    }

    let Some(remote_image_paste_key) = remote_image_paste_key else {
        return false;
    };

    let events = crate::raw_input::parse_raw_input_bytes_sync(data);
    matches!(
        events.as_slice(),
        [crate::raw_input::RawInputEvent::Key(key)]
            if key.kind == crossterm::event::KeyEventKind::Press
                && crate::config::terminal_key_matches_combo(*key, remote_image_paste_key)
    )
}

#[cfg(unix)]
fn read_image_file_from_terminal_drop(
    data: &[u8],
    is_remote_client: bool,
) -> Option<crate::platform::ClipboardImage> {
    let (path, extension) = image_path_from_terminal_drop(data, is_remote_client)?;
    let metadata = std::fs::metadata(&path).ok()?;
    if !metadata.is_file() {
        return None;
    }

    let file = std::fs::File::open(&path).ok()?;
    let bytes =
        match crate::platform::read_limited_reader(file, MAX_CLIPBOARD_IMAGE_PAYLOAD).ok()? {
            crate::platform::LimitedRead::Complete(bytes) => bytes,
            crate::platform::LimitedRead::Empty => return None,
            crate::platform::LimitedRead::Oversized => {
                warn!(
                    max = MAX_CLIPBOARD_IMAGE_PAYLOAD,
                    "local image file drop is too large to bridge"
                );
                return None;
            }
        };

    Some(crate::platform::ClipboardImage { bytes, extension })
}

#[cfg(unix)]
fn image_path_from_terminal_drop(
    data: &[u8],
    is_remote_client: bool,
) -> Option<(std::path::PathBuf, &'static str)> {
    if !is_remote_client {
        return None;
    }

    let bytes = bracketed_paste_payload(data).unwrap_or(data);
    let text = std::str::from_utf8(bytes).ok()?;
    let text = text.trim_end_matches(['\r', '\n']);
    if text.is_empty() || text.contains(['\r', '\n']) {
        return None;
    }

    let text = unescape_terminal_drop_path(strip_matching_path_quotes(text));
    let path = std::path::PathBuf::from(text);
    if !path.is_absolute() {
        return None;
    }

    let extension = recognized_image_extension(path.extension()?.to_str()?)?;
    Some((path, extension))
}

#[cfg(unix)]
fn bracketed_paste_payload(data: &[u8]) -> Option<&[u8]> {
    const START: &[u8] = b"\x1b[200~";
    const END: &[u8] = b"\x1b[201~";
    data.strip_prefix(START)?.strip_suffix(END)
}

#[cfg(unix)]
fn strip_matching_path_quotes(text: &str) -> &str {
    if text.len() < 2 {
        return text;
    }

    let bytes = text.as_bytes();
    match (bytes.first(), bytes.last()) {
        (Some(b'\''), Some(b'\'')) | (Some(b'"'), Some(b'"')) => &text[1..text.len() - 1],
        _ => text,
    }
}

#[cfg(unix)]
fn unescape_terminal_drop_path(text: &str) -> String {
    let mut unescaped = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            if let Some(escaped) = chars.next() {
                unescaped.push(escaped);
            } else {
                unescaped.push(ch);
            }
        } else {
            unescaped.push(ch);
        }
    }
    unescaped
}

#[cfg(unix)]
fn recognized_image_extension(extension: &str) -> Option<&'static str> {
    if extension.eq_ignore_ascii_case("png") {
        Some("png")
    } else if extension.eq_ignore_ascii_case("jpg") || extension.eq_ignore_ascii_case("jpeg") {
        Some("jpg")
    } else if extension.eq_ignore_ascii_case("gif") {
        Some("gif")
    } else if extension.eq_ignore_ascii_case("webp") {
        Some("webp")
    } else if extension.eq_ignore_ascii_case("bmp") {
        Some("bmp")
    } else {
        None
    }
}

// ---------------------------------------------------------------------------
// Clipboard forwarding
// ---------------------------------------------------------------------------

/// Decode a clipboard payload forwarded by the server.
fn decode_clipboard_payload(data: &str) -> Option<Vec<u8>> {
    use base64::Engine;
    base64::engine::general_purpose::STANDARD.decode(data).ok()
}

/// Forwards a clipboard write from the server to the local client clipboard.
fn forward_clipboard(data: &str) {
    let Some(bytes) = decode_clipboard_payload(data) else {
        warn!("received invalid clipboard payload from server");
        return;
    };

    crate::selection::write_osc52_bytes(&bytes);
}

fn window_title_osc(title: Option<&str>) -> Vec<u8> {
    let title = title.unwrap_or("herdr");
    let safe_title = title
        .chars()
        .filter(|ch| !matches!(*ch, '\u{1b}' | '\u{7}' | '\u{9c}'))
        .collect::<String>();
    format!("\x1b]0;{safe_title}\x07").into_bytes()
}

fn write_window_title(title: Option<&str>) {
    let _ = io::stdout().write_all(&window_title_osc(title));
}

// ---------------------------------------------------------------------------
// Frame output
// ---------------------------------------------------------------------------

fn write_encoded_frame_with_graphics(
    mut writer: impl io::Write,
    encoded: &[u8],
    graphics: &[u8],
) -> io::Result<()> {
    if graphics.is_empty() {
        return writer.write_all(encoded);
    }

    let insertion = render_ansi::final_sync_output_end(encoded).unwrap_or(encoded.len());

    writer.write_all(&encoded[..insertion])?;
    record_received_kitty_graphics(graphics);
    writer.write_all(b"\x1b7")?;
    writer.write_all(graphics)?;
    writer.write_all(b"\x1b8")?;
    writer.write_all(&encoded[insertion..])
}

fn contains_kitty_graphics_bytes(bytes: &[u8]) -> bool {
    bytes.windows(3).any(|window| window == b"\x1b_G")
}

fn record_received_kitty_graphics(bytes: &[u8]) {
    let ids = kitty_graphics_image_ids(bytes);
    if ids.is_empty() {
        return;
    }
    let set = RECEIVED_KITTY_GRAPHICS_IDS.get_or_init(|| Mutex::new(HashSet::new()));
    if let Ok(mut set) = set.lock() {
        set.extend(ids);
    }
}

fn clear_received_kitty_graphics(mut writer: impl io::Write) -> io::Result<()> {
    let Some(set) = RECEIVED_KITTY_GRAPHICS_IDS.get() else {
        return Ok(());
    };
    let Ok(mut set) = set.lock() else {
        return Ok(());
    };
    for id in set.drain() {
        write!(writer, "\x1b_Ga=d,d=I,i={id},q=2;\x1b\\")?;
    }
    writer.flush()
}

fn kitty_graphics_image_ids(bytes: &[u8]) -> Vec<u32> {
    let mut ids = Vec::new();
    let mut index = 0usize;
    while let Some(start) = find_subslice(&bytes[index..], b"\x1b_G") {
        let command_start = index + start + 3;
        let Some(end) = find_subslice(&bytes[command_start..], b"\x1b\\") else {
            break;
        };
        let command = &bytes[command_start..command_start + end];
        if let Some(id) = kitty_graphics_command_image_id(command) {
            ids.push(id);
        }
        index = command_start + end + 2;
    }
    ids
}

fn kitty_graphics_command_image_id(command: &[u8]) -> Option<u32> {
    let header_end = command
        .iter()
        .position(|byte| *byte == b';')
        .unwrap_or(command.len());
    for part in command[..header_end].split(|byte| *byte == b',') {
        let Some(value) = part.strip_prefix(b"i=") else {
            continue;
        };
        let text = std::str::from_utf8(value).ok()?;
        if let Ok(id) = text.parse::<u32>() {
            return Some(id);
        }
    }
    None
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || needle.len() > haystack.len() {
        return None;
    }
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

// ---------------------------------------------------------------------------
// Resize polling
// ---------------------------------------------------------------------------

fn current_terminal_geometry(kitty_graphics_enabled: bool) -> (u16, u16, u32, u32) {
    let (cols, rows) = crossterm::terminal::size().unwrap_or((80, 24));
    if !kitty_graphics_enabled {
        return (cols, rows, 0, 0);
    }
    let Ok(size) = crossterm::terminal::window_size() else {
        return (cols, rows, 8, 16);
    };
    if size.columns == 0 || size.rows == 0 || size.width == 0 || size.height == 0 {
        return (cols, rows, 8, 16);
    }
    (
        cols,
        rows,
        (size.width as u32 / size.columns as u32).max(1),
        (size.height as u32 / size.rows as u32).max(1),
    )
}

/// Polls the terminal size and sends resize events when it changes.
fn resize_poll_loop(
    resize_tx: tokio::sync::mpsc::Sender<ClientLoopEvent>,
    initial_cols: u16,
    initial_rows: u16,
    kitty_graphics_enabled: bool,
    should_quit: &Arc<AtomicBool>,
) {
    let (_, _, initial_cell_width, initial_cell_height) =
        current_terminal_geometry(kitty_graphics_enabled);
    let mut last_size = (
        initial_cols,
        initial_rows,
        initial_cell_width,
        initial_cell_height,
    );
    while !should_quit.load(Ordering::Acquire) {
        std::thread::sleep(Duration::from_millis(100));
        let new_size = current_terminal_geometry(kitty_graphics_enabled);
        if new_size != last_size {
            last_size = new_size;
            if resize_tx
                .blocking_send(ClientLoopEvent::Resize(
                    new_size.0, new_size.1, new_size.2, new_size.3,
                ))
                .is_err()
            {
                break; // Main loop gone.
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Logging
// ---------------------------------------------------------------------------

/// Initialize logging for the client process.
fn query_host_terminal_theme() {
    let _ = write_host_terminal_theme_query(io::stdout());
}

fn should_query_host_terminal_theme() -> bool {
    !cfg!(windows)
}

fn write_host_terminal_theme_query(mut writer: impl io::Write) -> io::Result<()> {
    let query = crate::terminal_theme::host_terminal_theme_query_sequence();
    writer.write_all(query.as_bytes())?;
    writer.flush()
}

fn init_logging() {
    crate::logging::init_file_logging("herdr-client.log");
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {

    /// The socket file outlives the ssh process that made it, so its presence
    /// says nothing about whether anything is listening.
    ///
    /// Believing the file was the bug: after a laptop slept and the tunnel
    /// died, the path was still on disk, the reconnect loop kept dialling it,
    /// and the pane sat on "reconnecting…" for hours while the remote server
    /// was healthy the whole time.
    #[cfg(unix)]
    #[test]
    fn a_socket_file_with_nothing_behind_it_is_not_live() {
        let dir =
            std::env::temp_dir().join(format!("herdr-forward-liveness-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let path = dir.join("api.sock");
        let _ = std::fs::remove_file(&path);

        let listener = std::os::unix::net::UnixListener::bind(&path).expect("bind");
        assert!(
            super::forwarded_socket_is_live(&path),
            "a bound socket is live"
        );

        // Dropping the listener does not unlink the file -- which is precisely
        // the state a dead tunnel leaves behind.
        drop(listener);
        assert!(path.exists(), "the file survives its listener");
        assert!(
            !super::forwarded_socket_is_live(&path),
            "but nothing is listening, so it is not live"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// An `ssh://` peer must get a handle a federation will accept.
    ///
    /// Handles cannot contain the separator that splits a federated id back
    /// into server and local id. The raw spec was used as the handle, so every
    /// `ssh://user@host` held three of them and `add_server_from` rejected it —
    /// and the caller skipped the peer without a word. `--federate ssh://host`
    /// spawned its forward, drew nothing, and logged nothing.
    #[test]
    fn an_ssh_target_gets_a_handle_without_the_separator() {
        let (handle, target) = super::split_peer_target("ssh://root@10.0.0.1");
        assert_eq!(target, "ssh://root@10.0.0.1", "the target is unchanged");
        assert_eq!(handle, "root@10.0.0.1");
        assert!(!handle.contains(crate::client::client_chrome::HANDLE_SEPARATOR));

        // A named session on that host names the host, not the session.
        let (handle, _) = super::split_peer_target("ssh://root@10.0.0.1/work");
        assert_eq!(handle, "root@10.0.0.1");
        assert!(!handle.contains(crate::client::client_chrome::HANDLE_SEPARATOR));

        // A socket path is named by its file, not its directory.
        let (handle, _) = super::split_peer_target("/run/user/1000/herdr.sock");
        assert!(
            !handle.contains(crate::client::client_chrome::HANDLE_SEPARATOR),
            "{handle}"
        );

        // An explicit name still wins outright.
        let (handle, target) = super::split_peer_target("box3=ssh://root@10.0.0.1");
        assert_eq!(handle, "box3");
        assert_eq!(target, "ssh://root@10.0.0.1");

        // And a plain session name is untouched.
        assert_eq!(
            super::split_peer_target("work"),
            ("work".into(), "work".into())
        );
    }
    use super::*;
    use std::ffi::OsString;
    use std::sync::{Mutex, OnceLock};

    fn env_lock() -> &'static Mutex<()> {
        static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
        LOCK.get_or_init(|| Mutex::new(()))
    }

    fn restore_env_var(key: &str, value: Option<OsString>) {
        if let Some(value) = value {
            std::env::set_var(key, value);
        } else {
            std::env::remove_var(key);
        }
    }

    struct EnvVarGuard {
        key: &'static str,
        previous: Option<OsString>,
    }

    impl EnvVarGuard {
        fn set(key: &'static str, value: &str) -> Self {
            let previous = std::env::var_os(key);
            std::env::set_var(key, value);
            Self { key, previous }
        }
    }

    impl Drop for EnvVarGuard {
        fn drop(&mut self) {
            restore_env_var(self.key, self.previous.clone());
        }
    }

    #[test]
    fn windows_virtual_terminal_input_mode_sets_only_vti_bit() {
        assert_eq!(windows_virtual_terminal_input_mode(0x01f0), 0x03f0);
        assert_eq!(windows_virtual_terminal_input_mode(0x03f0), 0x03f0);
    }

    struct EnvVarsRemovedGuard {
        previous: Vec<(&'static str, Option<OsString>)>,
    }

    impl EnvVarsRemovedGuard {
        fn new(keys: &[&'static str]) -> Self {
            let previous: Vec<_> = keys
                .iter()
                .map(|key| (*key, std::env::var_os(key)))
                .collect();
            for key in keys {
                std::env::remove_var(key);
            }
            Self { previous }
        }
    }

    impl Drop for EnvVarsRemovedGuard {
        fn drop(&mut self) {
            for (key, value) in self.previous.clone() {
                restore_env_var(key, value);
            }
        }
    }

    #[test]
    fn host_cursor_policy_auto_uses_platform_default() {
        assert_eq!(
            should_draw_host_cursor(crate::config::HostCursorModeConfig::Auto),
            crate::platform::should_draw_host_cursor_by_default()
        );
    }

    #[test]
    fn host_cursor_policy_native_and_drawn_override_auto_detection() {
        let _guard = env_lock().lock().unwrap();
        let _env = EnvVarGuard::set("TERM_PROGRAM", "WezTerm");

        assert!(!should_draw_host_cursor(
            crate::config::HostCursorModeConfig::Native
        ));
        assert!(should_draw_host_cursor(
            crate::config::HostCursorModeConfig::Drawn
        ));
    }

    #[cfg(unix)]
    #[test]
    fn clipboard_image_paste_bridge_triggers_on_configured_key_and_empty_paste() {
        let ctrl_v = crate::config::parse_key_combo("ctrl+v").unwrap();
        assert!(should_bridge_clipboard_image_paste(
            &[0x16],
            true,
            Some(ctrl_v)
        ));
        assert!(should_bridge_clipboard_image_paste(
            b"\x1b[118;5u",
            true,
            Some(ctrl_v)
        ));
        assert!(should_bridge_clipboard_image_paste(
            b"\x1b[200~\x1b[201~",
            true,
            None
        ));
        assert!(!should_bridge_clipboard_image_paste(
            b"\x1b[200~\x1b[201~",
            false,
            Some(ctrl_v)
        ));
        assert!(!should_bridge_clipboard_image_paste(
            b"\x1b[200~text\x1b[201~",
            true,
            Some(ctrl_v)
        ));
        assert!(!should_bridge_clipboard_image_paste(&[0x16], true, None));
        assert!(!should_bridge_clipboard_image_paste(
            b"v",
            true,
            Some(ctrl_v)
        ));
    }

    #[cfg(unix)]
    struct TempImageFile {
        path: std::path::PathBuf,
    }

    #[cfg(unix)]
    impl TempImageFile {
        fn new(extension: &str, bytes: &[u8]) -> Self {
            Self::with_name_fragment("test", extension, bytes)
        }

        fn with_name_fragment(name_fragment: &str, extension: &str, bytes: &[u8]) -> Self {
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let path = std::env::temp_dir().join(format!(
                "herdr-client-drop-{name_fragment}-{}-{nanos}.{extension}",
                std::process::id()
            ));
            std::fs::write(&path, bytes).unwrap();
            Self { path }
        }
    }

    #[cfg(unix)]
    impl Drop for TempImageFile {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.path);
        }
    }

    #[cfg(unix)]
    #[test]
    fn remote_image_file_drop_bridge_reads_bracketed_absolute_image_path() {
        let file = TempImageFile::new("PNG", b"image-bytes");
        let input = format!("\x1b[200~{}\x1b[201~", file.path.display());

        let image = read_image_file_from_terminal_drop(input.as_bytes(), true).unwrap();

        assert_eq!(image.extension, "png");
        assert_eq!(image.bytes, b"image-bytes");
    }

    #[cfg(unix)]
    #[test]
    fn remote_image_file_drop_bridge_reads_plain_quoted_path_with_newline() {
        let file = TempImageFile::new("jpeg", b"jpeg-bytes");
        let input = format!("'{}'\n", file.path.display());

        let image = read_image_file_from_terminal_drop(input.as_bytes(), true).unwrap();

        assert_eq!(image.extension, "jpg");
        assert_eq!(image.bytes, b"jpeg-bytes");
    }

    #[cfg(unix)]
    #[test]
    fn remote_image_file_drop_bridge_unescapes_spaces_in_paths() {
        let file = TempImageFile::with_name_fragment("space test", "png", b"image-bytes");
        let escaped_path = file.path.display().to_string().replace(' ', "\\ ");

        let image = read_image_file_from_terminal_drop(escaped_path.as_bytes(), true).unwrap();

        assert_eq!(image.extension, "png");
        assert_eq!(image.bytes, b"image-bytes");
    }

    #[cfg(unix)]
    #[test]
    fn remote_image_file_drop_bridge_ignores_non_remote_and_non_image_input() {
        let file = TempImageFile::new("png", b"image-bytes");
        let path = file.path.display().to_string();

        assert!(read_image_file_from_terminal_drop(path.as_bytes(), false).is_none());
        assert!(read_image_file_from_terminal_drop(b"relative.png\n", true).is_none());
        assert!(read_image_file_from_terminal_drop(b"/tmp/file.txt\n", true).is_none());
        assert!(read_image_file_from_terminal_drop(
            format!("{}\nextra", file.path.display()).as_bytes(),
            true
        )
        .is_none());
    }

    #[test]
    fn graphics_bytes_are_written_inside_synchronized_blit_with_saved_cursor() {
        let mut output = Vec::new();
        write_encoded_frame_with_graphics(
            &mut output,
            b"\x1b[?2026htext\x1b[?2026lcursor",
            b"graphics",
        )
        .unwrap();

        assert_eq!(
            output,
            b"\x1b[?2026htext\x1b7graphics\x1b8\x1b[?2026lcursor"
        );
    }

    #[test]
    fn empty_graphics_writes_only_blit_frame() {
        let mut output = Vec::new();
        write_encoded_frame_with_graphics(&mut output, b"text", b"").unwrap();

        assert_eq!(output, b"text");
    }

    #[test]
    fn terminal_frame_kitty_detection_matches_apc_prefix() {
        assert!(contains_kitty_graphics_bytes(b"text\x1b_Ga=p;\x1b\\"));
        assert!(!contains_kitty_graphics_bytes(b"text\x1b[?2026h"));
    }

    #[test]
    fn kitty_graphics_image_id_parser_tracks_herdr_ids_only() {
        let ids = kitty_graphics_image_ids(
            b"text\x1b_Ga=t,t=d,f=32,s=1,v=1,i=10023,q=2;AAAA\x1b\\\x1b_Ga=p,i=10023,p=7;\x1b\\",
        );
        assert_eq!(ids, vec![10023, 10023]);
    }

    #[test]
    fn kitty_graphics_cleanup_deletes_tracked_images_not_all_images() {
        record_received_kitty_graphics(b"\x1b_Ga=t,i=123,q=2;AAAA\x1b\\");
        let mut output = Vec::new();
        clear_received_kitty_graphics(&mut output).unwrap();
        let text = String::from_utf8(output).unwrap();
        assert!(text.contains("a=d,d=I,i=123"));
        assert!(!text.contains("d=A"));
    }

    #[test]
    fn write_host_terminal_theme_query_emits_osc_queries() {
        let mut output = Vec::new();
        write_host_terminal_theme_query(&mut output).unwrap();
        assert_eq!(
            output,
            crate::terminal_theme::host_terminal_theme_query_sequence().as_bytes()
        );
    }

    #[test]
    fn write_host_color_scheme_report_mode_emits_mode_sequences() {
        let mut output = Vec::new();
        write_host_color_scheme_report_mode(&mut output, true).unwrap();
        write_host_color_scheme_report_mode(&mut output, false).unwrap();

        let mut expected = Vec::new();
        expected.extend_from_slice(
            crate::terminal_theme::HOST_COLOR_SCHEME_REPORT_ENABLE_SEQUENCE.as_bytes(),
        );
        expected.extend_from_slice(
            crate::terminal_theme::HOST_COLOR_SCHEME_REPORT_DISABLE_SEQUENCE.as_bytes(),
        );
        assert_eq!(output, expected);
    }

    #[test]
    fn color_scheme_change_event_requests_host_theme_query() {
        let events = crate::raw_input::parse_raw_input_bytes_sync(b"\x1b[?997;1n");

        assert!(crate::raw_input::events_require_host_terminal_theme_query(
            &events
        ));
    }

    #[test]
    fn host_terminal_theme_query_is_disabled_on_windows() {
        assert_eq!(should_query_host_terminal_theme(), !cfg!(windows));
    }

    #[test]
    fn color_scheme_reports_are_enabled_only_for_full_clients() {
        assert_eq!(
            should_enable_host_color_scheme_reports(true),
            !cfg!(windows)
        );
        assert!(!should_enable_host_color_scheme_reports(false));
    }

    #[test]
    fn terminal_restore_postlude_restores_visible_default_cursor() {
        let mut output = Vec::new();
        write_terminal_restore_postlude(&mut output, false).unwrap();
        assert_eq!(output, b"\x1b[?25h\x1b[0 q");
    }

    #[test]
    fn terminal_restore_postlude_disables_color_scheme_reports_when_enabled() {
        let mut output = Vec::new();
        write_terminal_restore_postlude(&mut output, true).unwrap();

        let mut expected = Vec::new();
        expected.extend_from_slice(
            crate::terminal_theme::HOST_COLOR_SCHEME_REPORT_DISABLE_SEQUENCE.as_bytes(),
        );
        expected.extend_from_slice(b"\x1b[?25h\x1b[0 q");
        assert_eq!(output, expected);
    }

    #[cfg(unix)]
    #[test]
    fn attach_escape_detaches_on_prefix_q() {
        let mut escape = AttachEscapeState::default();
        assert!(matches!(
            escape.filter_input(vec![0x02], 24, 3),
            AttachInputAction::None
        ));
        assert!(matches!(
            escape.filter_input(vec![b'q'], 24, 3),
            AttachInputAction::Detach
        ));
    }

    #[cfg(unix)]
    #[test]
    fn attach_escape_sends_literal_prefix_on_double_prefix() {
        let mut escape = AttachEscapeState::default();
        assert!(matches!(
            escape.filter_input(vec![0x02], 24, 3),
            AttachInputAction::None
        ));
        match escape.filter_input(vec![0x02], 24, 3) {
            AttachInputAction::Forward(bytes) => assert_eq!(bytes, vec![0x02]),
            other => panic!("expected forwarded prefix, got {other:?}"),
        }
    }

    #[cfg(unix)]
    #[test]
    fn attach_escape_forwards_prefix_before_non_escape_key() {
        let mut escape = AttachEscapeState::default();
        assert!(matches!(
            escape.filter_input(vec![b'a', 0x02], 24, 3),
            AttachInputAction::Forward(bytes) if bytes == b"a"
        ));
        match escape.filter_input(vec![b'x'], 24, 3) {
            AttachInputAction::Forward(bytes) => assert_eq!(bytes, vec![0x02, b'x']),
            other => panic!("expected forwarded bytes, got {other:?}"),
        }
    }

    #[cfg(unix)]
    #[test]
    fn attach_escape_turns_wheel_into_scroll_action() {
        let mut escape = AttachEscapeState::default();
        match escape.filter_input(b"\x1b[<64;11;6M".to_vec(), 24, 7) {
            AttachInputAction::Scroll {
                source,
                direction,
                lines,
                column,
                row,
                ..
            } => {
                assert_eq!(source, AttachScrollSource::Wheel);
                assert_eq!(direction, AttachScrollDirection::Up);
                assert_eq!(lines, 7);
                assert_eq!(column, Some(10));
                assert_eq!(row, Some(5));
            }
            other => panic!("expected scroll action, got {other:?}"),
        }
    }

    #[cfg(unix)]
    #[test]
    fn attach_escape_swallows_non_wheel_mouse_reports() {
        let mut escape = AttachEscapeState::default();
        assert!(matches!(
            escape.filter_input(b"\x1b[<0;11;6M".to_vec(), 24, 7),
            AttachInputAction::None
        ));
    }

    #[cfg(unix)]
    #[test]
    fn attach_escape_turns_plain_page_keys_into_scroll_actions() {
        let mut escape = AttachEscapeState::default();
        match escape.filter_input(b"\x1b[5~".to_vec(), 12, 3) {
            AttachInputAction::Scroll {
                source,
                direction,
                lines,
                ..
            } => {
                assert_eq!(
                    source,
                    AttachScrollSource::PageKey {
                        input: b"\x1b[5~".to_vec()
                    }
                );
                assert_eq!(direction, AttachScrollDirection::Up);
                assert_eq!(lines, 11);
            }
            other => panic!("expected page-up scroll action, got {other:?}"),
        }

        match escape.filter_input(b"\x1b[6~".to_vec(), 12, 3) {
            AttachInputAction::Scroll {
                source,
                direction,
                lines,
                ..
            } => {
                assert_eq!(
                    source,
                    AttachScrollSource::PageKey {
                        input: b"\x1b[6~".to_vec()
                    }
                );
                assert_eq!(direction, AttachScrollDirection::Down);
                assert_eq!(lines, 11);
            }
            other => panic!("expected page-down scroll action, got {other:?}"),
        }
    }

    #[cfg(unix)]
    #[test]
    fn attach_escape_forwards_modified_page_key() {
        let mut escape = AttachEscapeState::default();
        match escape.filter_input(b"\x1b[5;5~".to_vec(), 12, 3) {
            AttachInputAction::Forward(bytes) => assert_eq!(bytes, b"\x1b[5;5~"),
            other => panic!("expected modified page key to forward, got {other:?}"),
        }
    }

    #[test]
    fn client_error_display_connection_failed() {
        let err = ClientError::ConnectionFailed(io::Error::new(
            io::ErrorKind::ConnectionRefused,
            "connection refused",
        ));
        let msg = err.to_string();
        assert!(
            msg.contains("failed to connect to server"),
            "should mention connection failure: {msg}"
        );
        assert!(
            msg.contains("herdr server"),
            "should suggest starting server: {msg}"
        );
    }

    /// A server built from a different source tree whose `Welcome` gained a
    /// field. Encoding this and sending it makes the real client's decode fail.
    #[cfg(unix)]
    #[derive(serde::Serialize)]
    enum ForeignServerMessage {
        WelcomeWithExtraField {
            version: u32,
            encoding: RenderEncoding,
            error: Option<String>,
            server_name: String,
        },
    }

    /// The client-side half of the fix: when the server's Welcome cannot be
    /// decoded, the client must still report both protocol numbers instead of a
    /// bare framing error. Mirrors the server-side case proven in
    /// `client_transport`.
    #[cfg(unix)]
    #[test]
    fn undecodable_welcome_is_reported_with_both_protocol_versions() {
        use std::io::Write as _;

        let path = std::env::temp_dir().join(format!(
            "herdr-bad-welcome-{}-{}.sock",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_file(&path);
        let listener = crate::ipc::bind_local_listener(&path).expect("bind fake server");

        let server = std::thread::spawn(move || {
            use interprocess::local_socket::traits::ListenerExt as _;
            let mut conn = listener.incoming().next().expect("accept").expect("stream");
            // Consume the client's Hello so it does not see a broken pipe first.
            let _ = protocol::read_frame_payload(&mut conn, MAX_FRAME_SIZE);
            let payload = bincode::serde::encode_to_vec(
                ForeignServerMessage::WelcomeWithExtraField {
                    version: PROTOCOL_VERSION + 1,
                    encoding: RenderEncoding::SemanticFrame,
                    error: None,
                    server_name: "future".to_owned(),
                },
                bincode::config::standard(),
            )
            .expect("encode foreign welcome");
            let _ = conn.write_all(&(payload.len() as u32).to_le_bytes());
            let _ = conn.write_all(&payload);
            let _ = conn.flush();
            // Hold the connection open so the client sees a decode failure
            // rather than an EOF.
            std::thread::sleep(Duration::from_millis(500));
        });

        let mut stream = crate::ipc::connect_local_stream(&path).expect("connect to fake server");
        let result = do_handshake(
            &mut stream,
            80,
            24,
            0,
            0,
            RenderEncoding::SemanticFrame,
            false,
        );
        let _ = server.join();
        let _ = std::fs::remove_file(&path);

        match result {
            Err(ClientError::HandshakeUndecodable { reason }) => {
                assert!(
                    reason.contains(&(PROTOCOL_VERSION + 1).to_string()),
                    "should name the server's protocol, recovered from an \
                     undecodable payload: {reason}"
                );
                assert!(
                    reason.contains(&PROTOCOL_VERSION.to_string()),
                    "should name our own protocol: {reason}"
                );
            }
            other => panic!("expected HandshakeUndecodable, got {other:?}"),
        }
    }

    #[test]
    fn client_error_display_handshake_undecodable_surfaces_the_reason() {
        let err = ClientError::HandshakeUndecodable {
            reason: "server speaks protocol 19 but this build speaks protocol 18".into(),
        };
        let msg = err.to_string();
        assert!(msg.contains("protocol 19"), "{msg}");
        assert!(msg.contains("protocol 18"), "{msg}");
    }

    #[test]
    fn client_error_display_handshake_rejected() {
        let err = ClientError::HandshakeRejected {
            version: 1,
            error: "incompatible".into(),
        };
        let msg = err.to_string();
        assert!(
            msg.contains("rejected handshake"),
            "should mention rejection: {msg}"
        );
        assert!(msg.contains("incompatible"), "should include error: {msg}");
    }

    #[test]
    fn client_error_display_server_shutdown() {
        let err = ClientError::ServerShutdown {
            reason: Some("maintenance".into()),
        };
        let msg = err.to_string();
        assert!(
            msg.contains("server shut down"),
            "should mention shutdown: {msg}"
        );
        assert!(msg.contains("maintenance"), "should include reason: {msg}");
    }

    #[test]
    fn client_error_display_server_shutdown_no_reason() {
        let err = ClientError::ServerShutdown { reason: None };
        let msg = err.to_string();
        assert!(
            msg.contains("server shut down"),
            "should mention shutdown: {msg}"
        );
    }

    #[test]
    fn client_error_display_detached_default_session_reattach_hint() {
        let _guard = env_lock().lock().unwrap();
        let _env = EnvVarsRemovedGuard::new(&[
            crate::remote::REATTACH_COMMAND_ENV_VAR,
            crate::session::SESSION_ENV_VAR,
        ]);
        let err = ClientError::ServerShutdown {
            reason: Some("detached".into()),
        };
        let msg = err.to_string();
        assert!(
            msg.contains("Run `herdr` to reattach"),
            "should suggest default reattach command: {msg}"
        );
    }

    #[test]
    fn client_error_display_detached_named_session_reattach_hint() {
        let _guard = env_lock().lock().unwrap();
        let _remote_env = EnvVarsRemovedGuard::new(&[crate::remote::REATTACH_COMMAND_ENV_VAR]);
        let _session_env = EnvVarGuard::set(crate::session::SESSION_ENV_VAR, "work");
        let err = ClientError::ServerShutdown {
            reason: Some("detached".into()),
        };
        let msg = err.to_string();
        assert!(
            msg.contains("Run `herdr session attach work` to reattach"),
            "should suggest named session reattach command: {msg}"
        );
    }

    #[test]
    fn client_error_display_detached_remote_reattach_hint_takes_precedence() {
        let _guard = env_lock().lock().unwrap();
        let _remote_env = EnvVarGuard::set(
            crate::remote::REATTACH_COMMAND_ENV_VAR,
            "herdr --remote host --session work",
        );
        let _session_env = EnvVarGuard::set(crate::session::SESSION_ENV_VAR, "work");
        let err = ClientError::ServerShutdown {
            reason: Some("detached".into()),
        };
        let msg = err.to_string();
        assert!(
            msg.contains("Run `herdr --remote host --session work` to reattach"),
            "should prefer remote reattach command: {msg}"
        );
    }

    #[test]
    fn client_error_display_connection_lost() {
        let _guard = env_lock().lock().unwrap();
        let _env = EnvVarsRemovedGuard::new(&[crate::remote::REATTACH_COMMAND_ENV_VAR]);
        let err =
            ClientError::ConnectionLost(io::Error::new(io::ErrorKind::BrokenPipe, "broken pipe"));
        let msg = err.to_string();
        assert!(
            msg.contains("lost connection to server"),
            "should mention lost connection: {msg}"
        );
    }

    #[test]
    fn client_error_display_remote_connection_lost_has_reattach_hint() {
        let _guard = env_lock().lock().unwrap();
        let _remote_env = EnvVarGuard::set(
            crate::remote::REATTACH_COMMAND_ENV_VAR,
            "herdr --remote host --session work",
        );
        let err =
            ClientError::ConnectionLost(io::Error::new(io::ErrorKind::BrokenPipe, "broken pipe"));
        let msg = err.to_string();
        assert!(
            msg.contains("lost connection to remote Herdr"),
            "should mention remote connection loss: {msg}"
        );
        assert!(
            msg.contains("panes may still be running"),
            "should explain possible persistence: {msg}"
        );
        assert!(
            msg.contains("Run `herdr --remote host --session work` to reattach"),
            "should show remote reattach command: {msg}"
        );
    }

    #[test]
    fn sound_from_notify_message_maps_done() {
        assert_eq!(
            sound_from_notify_message("agent done"),
            Some(crate::sound::Sound::Done)
        );
    }

    #[test]
    fn sound_from_notify_message_maps_attention() {
        assert_eq!(
            sound_from_notify_message("agent attention"),
            Some(crate::sound::Sound::Request)
        );
    }

    #[test]
    fn sound_from_notify_message_rejects_unknown_payloads() {
        assert_eq!(sound_from_notify_message("toast"), None);
    }

    #[test]
    fn reload_local_client_config_refreshes_local_client_presentation_state() {
        let _guard = crate::config::test_config_env_lock().lock().unwrap();
        let path = std::env::temp_dir().join(format!(
            "herdr-client-config-reload-{}-{}.toml",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::write(
            &path,
            "[ui]\nredraw_on_focus_gained = false\nhost_cursor = \"drawn\"\n",
        )
        .unwrap();
        let path_string = path.to_string_lossy().to_string();
        let _env = EnvVarGuard::set(crate::config::CONFIG_PATH_ENV_VAR, &path_string);
        let mut sound_config = crate::config::SoundConfig::default();
        let mut redraw_on_focus_gained = true;
        let mut draw_host_cursor = false;
        #[cfg(unix)]
        let mut remote_image_paste_key = None;

        reload_local_client_config(
            &mut sound_config,
            &mut redraw_on_focus_gained,
            &mut draw_host_cursor,
            None,
            #[cfg(unix)]
            &mut remote_image_paste_key,
        );

        assert!(!redraw_on_focus_gained);
        assert!(draw_host_cursor);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn toast_notify_from_server_is_emitted_even_when_attach_config_was_off() {
        let sound_config = crate::config::SoundConfig::default();
        let mut emitted = None;

        handle_notify_with_notifiers(
            NotifyKind::Toast,
            "pi finished",
            Some("workspace 1"),
            &sound_config,
            |title, body| {
                emitted = Some((title.to_string(), body.map(str::to_string)));
                Ok(true)
            },
            |_, _| Ok(false),
        );

        assert_eq!(
            emitted,
            Some(("pi finished".to_string(), Some("workspace 1".to_string())))
        );
    }

    #[test]
    fn system_toast_notify_from_server_uses_system_notifier() {
        let sound_config = crate::config::SoundConfig::default();
        let mut emitted = None;

        handle_notify_with_notifiers(
            NotifyKind::SystemToast,
            "pi finished",
            Some("workspace 1"),
            &sound_config,
            |_, _| Ok(false),
            |title, body| {
                emitted = Some((title.to_string(), body.map(str::to_string)));
                Ok(true)
            },
        );

        assert_eq!(
            emitted,
            Some(("pi finished".to_string(), Some("workspace 1".to_string())))
        );
    }

    #[test]
    fn system_toast_notify_preserves_colon_in_title() {
        let sound_config = crate::config::SoundConfig::default();
        let mut emitted = None;

        handle_notify_with_notifiers(
            NotifyKind::SystemToast,
            "build: failed",
            Some("api workspace"),
            &sound_config,
            |_, _| Ok(false),
            |title, body| {
                emitted = Some((title.to_string(), body.map(str::to_string)));
                Ok(true)
            },
        );

        assert_eq!(
            emitted,
            Some((
                "build: failed".to_string(),
                Some("api workspace".to_string())
            ))
        );
    }

    #[test]
    fn decode_clipboard_payload_decodes_base64() {
        assert_eq!(decode_clipboard_payload("dGVzdA=="), Some(b"test".to_vec()));
    }

    #[test]
    fn decode_clipboard_payload_rejects_invalid_base64() {
        assert_eq!(decode_clipboard_payload("not-base64!!!"), None);
    }

    #[test]
    fn terminal_control_input_command_accepts_text() {
        let action =
            terminal_control_command_from_json(r#"{"type":"terminal.input","text":"hello"}"#)
                .unwrap();
        let ClientMessage::Input { data } = action else {
            panic!("expected input command");
        };
        assert_eq!(data, b"hello");
    }

    #[test]
    fn terminal_control_input_command_accepts_base64_bytes() {
        let action =
            terminal_control_command_from_json(r#"{"type":"terminal.input","bytes":"G1tB"}"#)
                .unwrap();
        let ClientMessage::Input { data } = action else {
            panic!("expected input command");
        };
        assert_eq!(data, b"\x1b[A");
    }

    #[test]
    fn terminal_control_resize_command_maps_to_client_resize() {
        let action = terminal_control_command_from_json(
            r#"{"type":"terminal.resize","cols":100,"rows":30,"cell_width_px":8,"cell_height_px":16}"#,
        )
        .unwrap();
        let ClientMessage::Resize {
            cols,
            rows,
            cell_width_px,
            cell_height_px,
        } = action
        else {
            panic!("expected resize command");
        };
        assert_eq!(
            (cols, rows, cell_width_px, cell_height_px),
            (100, 30, 8, 16)
        );
    }

    #[test]
    fn terminal_control_scroll_command_maps_to_attach_scroll() {
        let action = terminal_control_command_from_json(
            r#"{"type":"terminal.scroll","direction":"up","lines":3}"#,
        )
        .unwrap();
        let ClientMessage::AttachScroll {
            source,
            direction,
            lines,
            ..
        } = action
        else {
            panic!("expected scroll command");
        };
        assert_eq!(source, AttachScrollSource::Wheel);
        assert_eq!(direction, AttachScrollDirection::Up);
        assert_eq!(lines, 3);
    }

    #[test]
    fn forward_clipboard_uses_local_clipboard_path() {
        unsafe {
            std::env::set_var("SSH_CONNECTION", "1 2 3 4");
        }
        forward_clipboard("dGVzdA==");
        unsafe {
            std::env::remove_var("SSH_CONNECTION");
        }
    }

    #[test]
    fn window_title_osc_strips_terminators_and_defaults_to_herdr() {
        assert_eq!(
            window_title_osc(Some("herdr\x1b api\u{7}\u{9c}")),
            b"\x1b]0;herdr api\x07"
        );
        assert_eq!(window_title_osc(None), b"\x1b]0;herdr\x07");
    }
}
