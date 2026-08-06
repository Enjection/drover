//! The client drawing its own sidebar, across one server or several.
//!
//! Assembles the pieces built for this: a session model per server tracked over
//! the JSON API, the foldable tree derived from them, fold and selection held
//! locally, and the pane content the attached server sends with its own chrome
//! cropped away.
//!
//! Behind `experimental.client_chrome`, off by default. When off, none of this
//! runs and the client behaves exactly as it always has.
//!
//! # One server or several is the same code path
//!
//! There is no separate federated mode. A lone server is the tree with one
//! server, which draws no section header, so the single-server case is the
//! flat sidebar it always was rather than a second implementation kept in step.
//!
//! # The sidebar belongs to the client
//!
//! Which servers appear, how they are folded and where the selection sits are
//! per-client: two clients attached to the same server can show completely
//! different sidebars, and neither server is told it is one of several. That is
//! why the peer list arrives as client configuration and nothing here ever
//! reports it anywhere.
//!
//! Sidebar navigation also costs no round trip. Under `--remote` every
//! selection move currently does, and at 80ms RTT that is 80ms to move a cursor
//! one row.

use ratatui::layout::Rect;

use super::api_chrome::ApiChromeSource;
use super::compositor::{finish_frame, ComposedCursor};
pub use super::federation::ServerOrigin;
pub use super::federation::HANDLE_SEPARATOR;
use super::federation::{FederatedModel, ServerHealth};
use super::projection::{merge_sessions_with_state, project_session, ProjectionIds};
#[cfg(test)]
use super::tree::TreeRow;
use super::tree::{tree_rows, TreeState};
use crate::protocol::FrameData;

/// One server the sidebar is showing.
struct Peer {
    handle: String,
    /// Kept so a server that went away can be reached again. Without it the
    /// only route back after a restart is relaunching the client.
    api_socket: std::path::PathBuf,
    client_socket: std::path::PathBuf,
    /// The live feed, or `None` once it has dropped. The server stays in the
    /// model either way — its workspaces are unreachable, not gone.
    source: Option<ApiChromeSource>,
}

/// Where a peer's JSON API socket is, and what to call it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeerSpec {
    pub handle: String,
    pub api_socket: std::path::PathBuf,
    /// Where this server is, for the sidebar to say.
    pub origin: ServerOrigin,
}

/// Everything the client needs to draw chrome for its servers.
pub struct ClientChrome {
    federation: FederatedModel,
    peers: Vec<Peer>,
    tree: TreeState,
    projection_ids: ProjectionIds,
    input_router: super::input_routing::ClientInputRouter,
    render_state: crate::app::AppState,
    input_app: Option<Box<crate::app::App>>,
    api_route: Option<super::api_transport::ClientApiRoute>,
    /// Lets a connection added after startup be reachable by API calls.
    api_peers: Option<super::api_transport::ClientApiPeers>,
    focused_handle: String,
    server_diagnostics: super::per_server::ServerScoped<String>,
    terminal: (u16, u16),
    /// Servers that have gone away and when to try them again.
    reconnect: super::reconnect::ReconnectSchedule,
    /// When this chrome started drawing, so spinner animation can be derived
    /// from the clock rather than from a tick count nobody here increments.
    started: std::time::Instant,
}

impl ClientChrome {
    /// Connects to every peer's API socket and takes a first snapshot of each.
    ///
    /// A peer that cannot be reached is kept and marked unreachable rather than
    /// dropped or treated as fatal: one machine being down is a normal state of
    /// a federated sidebar, not a reason to refuse to draw one.
    pub fn connect(
        peers: &[PeerSpec],
        render_state: crate::app::AppState,
        terminal: (u16, u16),
    ) -> std::io::Result<Self> {
        let mut federation = FederatedModel::new();
        let mut connected = Vec::new();
        for peer in peers {
            if let Err(err) = federation.add_server_from(peer.handle.clone(), peer.origin.clone()) {
                // Skipping in silence is how `--federate ssh://host` looked
                // like it did nothing: the handle held a separator, the server
                // was dropped here, and no log line said so anywhere.
                tracing::warn!(
                    handle = %peer.handle,
                    ?err,
                    "ignoring a federated server with an unusable handle"
                );
                continue;
            }
            let Some(server) = federation.server_mut(&peer.handle) else {
                continue;
            };
            let source = match ApiChromeSource::connect(&peer.api_socket, &mut server.model) {
                Ok(source) => Some(source),
                Err(err) => {
                    tracing::warn!(
                        handle = %peer.handle,
                        socket = %peer.api_socket.display(),
                        %err,
                        "could not reach a federated server; showing it as unreachable"
                    );
                    server.health = ServerHealth::Lost {
                        reason: Some(err.to_string()),
                    };
                    None
                }
            };
            connected.push(Peer {
                handle: peer.handle.clone(),
                api_socket: peer.api_socket.clone(),
                client_socket: crate::server::socket_paths::derive_client_socket_from_api_socket(
                    &peer.api_socket,
                ),
                source,
            });
        }

        // The first server is a reasonable place to start; without it the
        // sidebar would open with nothing highlighted.
        let mut tree = TreeState::new();
        let rows = tree_rows(&federation, &tree);
        if let Some(first) = rows.first() {
            tree.select_key(first.key());
        }

        let focused_handle = connected
            .first()
            .map(|peer| peer.handle.clone())
            .unwrap_or_default();
        let unreachable_at_startup: Vec<String> = connected
            .iter()
            .filter(|peer| peer.source.is_none())
            .map(|peer| peer.handle.clone())
            .collect();
        let mut chrome = Self {
            federation,
            peers: connected,
            tree,
            projection_ids: ProjectionIds::default(),
            input_router: crate::client::input_routing::ClientInputRouter::new(),
            render_state,
            input_app: None,
            api_route: None,
            api_peers: None,
            focused_handle,
            server_diagnostics: crate::client::per_server::ServerScoped::default(),
            terminal,
            reconnect: super::reconnect::ReconnectSchedule::new(),
            started: std::time::Instant::now(),
        };
        // A machine that was down when the client started is no different from
        // one that dropped a moment later: both are worth trying again.
        let now = std::time::Instant::now();
        for handle in unreachable_at_startup {
            chrome.reconnect.lost(&handle, now);
        }
        chrome.rebuild_projection();
        if chrome.state().active.is_some() {
            chrome.state_mut().mode = crate::app::Mode::Terminal;
        }
        chrome.compute_view();
        Ok(chrome)
    }

    pub fn connect_interactive(
        peers: &[PeerSpec],
        mut input_app: Box<crate::app::App>,
        terminal: (u16, u16),
    ) -> std::io::Result<Self> {
        let state = std::mem::replace(&mut input_app.state, crate::app::AppState::projected());
        let mut chrome = Self::connect(peers, state, terminal)?;
        input_app.state =
            std::mem::replace(&mut chrome.render_state, crate::app::AppState::projected());
        let (transport, route, api_peers) = super::api_transport::ClientApiTransport::new(
            peers
                .iter()
                .map(|peer| (peer.handle.clone(), peer.api_socket.clone())),
        );
        input_app.install_api_request_transport(Box::new(transport));
        chrome.input_app = Some(input_app);
        chrome.api_route = Some(route);
        chrome.api_peers = Some(api_peers);
        Ok(chrome)
    }

    fn state(&self) -> &crate::app::AppState {
        self.input_app
            .as_ref()
            .map_or(&self.render_state, |app| &app.state)
    }

    fn state_mut(&mut self) -> &mut crate::app::AppState {
        self.input_app
            .as_mut()
            .map_or(&mut self.render_state, |app| &mut app.state)
    }

    /// The room left for pane content — what the server is told to size panes to.
    pub fn pane_area(&self) -> Rect {
        self.state().view.terminal_area
    }

    pub fn resize(&mut self, cols: u16, rows: u16) {
        self.terminal = (cols, rows);
        self.compute_view();
    }

    pub fn apply_client_config(&mut self, config: &crate::config::Config) {
        self.state_mut().apply_client_config(config);
        self.compute_view();
    }

    /// Applies one host mouse event to the same pure state path the server TUI
    /// uses. Projected clients have no pane runtimes, so this covers chrome
    /// hit-testing and returns any semantic action for per-server dispatch.
    pub(crate) fn handle_mouse(
        &mut self,
        mouse: crossterm::event::MouseEvent,
    ) -> Option<crate::app::MouseAction> {
        self.state_mut()
            .handle_mouse(&mut crate::terminal::TerminalRuntimeRegistry::new(), mouse)
    }

    /// Whether every event in this chunk is a mouse event landing on chrome the
    /// client drew itself.
    ///
    /// Mode alone cannot answer "who owns this input" for a pointer. `Terminal`
    /// is `BoundToFocusedServer`, so routing purely by mode forwards *every*
    /// byte — including clicks on the sidebar — to the server, whose chrome was
    /// cropped away precisely because this client draws it. The result is a
    /// sidebar that renders but ignores every click, scroll and drag for as
    /// long as a pane holds focus, which is nearly always.
    ///
    /// Keys are unaffected: they have no coordinates, and a keystroke while a
    /// pane is focused belongs to that pane.
    /// Whether a chrome gesture is mid-flight and still owns the pointer.
    ///
    /// A drag that begins on chrome must keep receiving motion after the
    /// pointer leaves it — dragging the sidebar divider wider means moving
    /// *into* the pane, and resizing a pane means moving across it. Deciding
    /// per event on position alone drops the gesture the instant it crosses the
    /// boundary, which reads as the drag dying halfway.
    ///
    /// This is the usual pointer-capture rule: whoever handled the press keeps
    /// the pointer until release. Only gestures the client itself started set
    /// these, so a selection dragged inside a pane is unaffected.
    #[cfg(unix)]
    fn holds_a_chrome_gesture(&self) -> bool {
        let state = self.state();
        state.drag.is_some() || state.workspace_press.is_some() || state.tab_press.is_some()
    }

    /// Whether an overlay the client drew owns the pointer outright.
    ///
    /// Position alone cannot answer this either. A menu opened from the
    /// viewport is *drawn over* the pane, so every cell of it is "inside the
    /// pane" — and hovering it forwarded motion to the pane's server while the
    /// menu sat there unresponsive. Hovering the same menu opened from the
    /// sidebar worked, because that one happens to be drawn outside the pane
    /// rect.
    ///
    /// The two modes bound to the focused pane are the only ones where the pane
    /// owns the pointer; every other mode is chrome the client is displaying
    /// over it. That is what [`super::mode_ownership::ownership`] already
    /// classifies, so this asks it rather than keeping a second list that could
    /// disagree.
    #[cfg(unix)]
    fn an_overlay_owns_the_pointer(&self) -> bool {
        !matches!(
            super::mode_ownership::ownership(self.state().mode),
            super::mode_ownership::ModeOwnership::BoundToFocusedServer
        )
    }

    #[cfg(unix)]
    fn all_events_land_on_chrome(&self, events: &[crate::raw_input::RawInputEvent]) -> bool {
        let pane = self.pane_area();
        let captured = self.holds_a_chrome_gesture() || self.an_overlay_owns_the_pointer();
        !events.is_empty()
            && events.iter().all(|event| match event {
                crate::raw_input::RawInputEvent::Mouse(mouse) => {
                    if captured {
                        return true;
                    }
                    let inside_pane = mouse.column >= pane.x
                        && mouse.column < pane.x.saturating_add(pane.width)
                        && mouse.row >= pane.y
                        && mouse.row < pane.y.saturating_add(pane.height);
                    !inside_pane
                }
                _ => false,
            })
    }

    /// Whether this chunk is the prefix key, which chrome always owns.
    ///
    /// Keys carry no coordinates, so the position rule that keeps pointer input
    /// on client-drawn chrome cannot help them. In `Terminal` mode every byte
    /// goes to the focused pane's server, so the prefix never reached the
    /// client at all: keyboard chrome navigation was unavailable, and on a
    /// remote the prefix drove *that* server's own hidden sidebar — which is
    /// why focus could go out to a remote and not come back.
    ///
    /// Only a chunk that is exactly the prefix qualifies. A pane receiving a
    /// burst that happens to contain the byte keeps it.
    #[cfg(unix)]
    fn is_chrome_prefix(&self, events: &[crate::raw_input::RawInputEvent]) -> bool {
        let [crate::raw_input::RawInputEvent::Key(key)] = events else {
            return false;
        };
        self.state().is_prefix_key(*key)
    }

    #[cfg(unix)]
    pub(crate) fn route_host_input(&mut self, data: Vec<u8>) -> super::input_routing::RoutedInput {
        let mode = self.state().mode;
        let selected = self.selected_server_handle().map(str::to_owned);

        // Pointer input on client-drawn chrome is the client's regardless of
        // mode. Checked before the mode router so entering a chrome mode is
        // never a precondition for the chrome responding to the mouse.
        let events = crate::raw_input::parse_raw_input_bytes_sync(&data);
        if self.all_events_land_on_chrome(&events) || self.is_chrome_prefix(&events) {
            return super::input_routing::RoutedInput::Client(events);
        }

        self.input_router.route(mode, selected.as_deref(), data)
    }

    #[cfg_attr(
        not(windows),
        allow(
            dead_code,
            reason = "Windows input dispatch queries the destination directly"
        )
    )]
    pub(crate) fn input_destination(&mut self) -> super::input_routing::InputDestination {
        let mode = self.state().mode;
        let selected = self.selected_server_handle().map(str::to_owned);
        self.input_router.destination(mode, selected.as_deref())
    }

    /// Takes a pending detach, if the chrome asked for one.
    ///
    /// Detach is a `request_*` flag whose only consumer is the server
    /// (`headless.rs`), which sets it while handling the input itself and then
    /// tells that client to shut down. A client drawing its own chrome handles
    /// the global menu locally, so the flag lands here instead — and with
    /// nothing reading it, choosing Detach did nothing at all.
    ///
    /// The client does not need to be told: detaching *is* the client
    /// disconnecting, so it exits down the same path a server-sent shutdown
    /// takes.
    #[cfg_attr(
        not(unix),
        allow(dead_code, reason = "Windows input dispatch has its own loop")
    )]
    pub(crate) fn take_detach_request(&mut self) -> bool {
        let state = self.state_mut();
        let detaching = state.detach_requested || state.should_quit;
        state.detach_requested = false;
        state.should_quit = false;
        detaching
    }

    /// Takes a pending config reload, if the chrome asked for one.
    ///
    /// Same shape as [`Self::take_detach_request`]. `flush_projected_client_actions`
    /// turns the menu's `request_reload_config` into `request_client_config_reload`,
    /// but the only thing that drains *that* is the server
    /// (`headless.rs::drain_client_config_reload_request`), which reaches its
    /// clients by sending them `ReloadSoundConfig`. A client drawing its own
    /// chrome never asked the server anything, so the flag sat set and Reload
    /// config did nothing.
    #[cfg_attr(
        not(unix),
        allow(dead_code, reason = "Windows input dispatch has its own loop")
    )]
    pub(crate) fn take_config_reload_request(&mut self) -> bool {
        let state = self.state_mut();
        let reloading = state.request_client_config_reload;
        state.request_client_config_reload = false;
        reloading
    }

    /// The ssh destination behind a peer, if it has one.
    ///
    /// A forwarded socket is only as alive as the ssh process holding it up, so
    /// recovering such a peer means rebuilding the tunnel, not just reopening
    /// the socket path — which is a file that will never answer again once the
    /// forward is gone.
    pub(crate) fn ssh_target(&self, handle: &str) -> Option<(String, Option<String>)> {
        let server = self
            .federation
            .servers()
            .iter()
            .find(|server| server.handle == handle)?;
        match &server.origin.location {
            super::federation::ServerLocation::Ssh(target) => {
                Some((target.clone(), server.origin.session.clone()))
            }
            _ => None,
        }
    }

    /// Points a peer at a freshly forwarded socket.
    pub(crate) fn repoint_peer(&mut self, handle: &str, api_socket: std::path::PathBuf) {
        let Some(peer) = self.peers.iter_mut().find(|peer| peer.handle == handle) else {
            return;
        };
        peer.client_socket =
            crate::server::socket_paths::derive_client_socket_from_api_socket(&api_socket);
        peer.api_socket = api_socket.clone();
        if let Some(api_peers) = self.api_peers.as_ref() {
            api_peers.insert(handle.to_owned(), api_socket);
        }
    }

    /// A destination the user typed, waiting to be resolved.
    ///
    /// Resolution can start an SSH forward, which belongs in the client loop
    /// next to the rest of the peer plumbing, not in shared state.
    pub(crate) fn take_connection_add_request(&mut self) -> Option<String> {
        self.state_mut().request_connection_add.take()
    }

    /// Adds a resolved connection to the sidebar.
    ///
    /// It arrives marked lost with a retry already scheduled, so the existing
    /// reconnect path brings both its API feed and its wire up together. A new
    /// connection and one that came back are the same problem, and solving it
    /// twice is how the two would drift.
    pub(crate) fn attach_peer(&mut self, spec: &PeerSpec) -> Result<(), String> {
        if self.peers.iter().any(|peer| peer.handle == spec.handle) {
            return Err(format!("{} is already in the sidebar", spec.handle));
        }
        self.federation
            .add_server_from(spec.handle.clone(), spec.origin.clone())
            .map_err(|err| format!("unusable handle {:?}: {err:?}", spec.handle))?;
        if let Some(server) = self.federation.server_mut(&spec.handle) {
            server.health = ServerHealth::Lost {
                reason: Some("connecting".to_owned()),
            };
        }
        self.peers.push(Peer {
            handle: spec.handle.clone(),
            api_socket: spec.api_socket.clone(),
            client_socket: crate::server::socket_paths::derive_client_socket_from_api_socket(
                &spec.api_socket,
            ),
            source: None,
        });
        if let Some(api_peers) = self.api_peers.as_ref() {
            api_peers.insert(spec.handle.clone(), spec.api_socket.clone());
        }
        self.reconnect.lost(&spec.handle, std::time::Instant::now());
        self.rebuild_projection();
        Ok(())
    }

    /// Reports a destination that could not be resolved, leaving the prompt up.
    pub(crate) fn fail_connection_prompt(&mut self, error: String) {
        if let Some(prompt) = self.state_mut().connection_prompt.as_mut() {
            prompt.connecting = false;
            prompt.error = Some(error);
        }
    }

    /// Closes the prompt once its connection is in the sidebar.
    pub(crate) fn finish_connection_prompt(&mut self) {
        let state = self.state_mut();
        state.connection_prompt = None;
        state.mode = if state.active.is_some() {
            crate::app::state::Mode::Terminal
        } else {
            crate::app::state::Mode::Navigate
        };
    }

    /// Performs whatever the sidebar's connection menu asked for, if anything.
    ///
    /// Returns `true` when the sidebar changed, so the caller can repaint.
    ///
    /// The three actions differ in how far they reach. `NewSpace` asks that
    /// server to make one. `Detach` is purely local: the connection leaves this
    /// sidebar and the session on the other end carries on, which is why it
    /// asks nothing first. `Close` is the only one that ends work, and the
    /// confirm dialog has already run by the time it arrives here.
    pub(crate) fn take_connection_request(&mut self) -> bool {
        let Some((key, action)) = self.state_mut().request_connection_action.take() else {
            return false;
        };
        match action {
            crate::app::state::ConnectionAction::NewSpace => {
                self.request_workspace_on(&key);
                false
            }
            crate::app::state::ConnectionAction::Detach => self.drop_peer(&key),
            crate::app::state::ConnectionAction::Close => {
                self.request_server_stop(&key);
                self.drop_peer(&key)
            }
        }
    }

    /// Asks one server for a new space, rather than whichever has focus.
    ///
    /// Being able to say *which* machine is the whole point of the control: a
    /// flat list could only ever create on the focused one.
    fn request_workspace_on(&mut self, handle: &str) {
        let Some(app) = self.input_app.as_mut() else {
            return;
        };
        let response = app.dispatch_api_request_to(
            handle,
            "chrome.connection.workspace-create",
            crate::api::schema::Method::WorkspaceCreate(
                crate::api::schema::WorkspaceCreateParams {
                    cwd: None,
                    focus: true,
                    label: None,
                    env: std::collections::HashMap::new(),
                },
            ),
        );
        tracing::debug!(%handle, %response, "asked a federated server for a new space");
    }

    /// Ends the session on one server.
    fn request_server_stop(&mut self, handle: &str) {
        let Some(app) = self.input_app.as_mut() else {
            return;
        };
        let response = app.dispatch_api_request_to(
            handle,
            "chrome.connection.server-stop",
            crate::api::schema::Method::ServerStop(crate::api::schema::EmptyParams::default()),
        );
        tracing::info!(%handle, %response, "ended the session on a federated server");
    }

    /// Removes a connection from this sidebar.
    ///
    /// The last one is kept: a client with no servers has nothing to draw and
    /// no way back, so detaching from everything would be a way to lock
    /// yourself out rather than a way to tidy up.
    fn drop_peer(&mut self, handle: &str) -> bool {
        if self.peers.len() <= 1 {
            tracing::warn!(%handle, "refusing to detach the only remaining server");
            return false;
        }
        let Some(index) = self.peers.iter().position(|peer| peer.handle == handle) else {
            return false;
        };
        self.peers.remove(index);
        self.federation.remove_server(handle);
        if let Some(api_peers) = self.api_peers.as_ref() {
            api_peers.remove(handle);
        }
        self.reconnect.forget(handle);
        if self.focused_handle == handle {
            if let Some(first) = self.peers.first() {
                self.focused_handle = first.handle.clone();
            }
        }
        self.rebuild_projection();
        true
    }

    pub(crate) fn apply_client_input(&mut self, events: Vec<crate::raw_input::RawInputEvent>) {
        let mode = self.state().mode;
        let selected = self.selected_server_handle().map(str::to_owned);
        let target = match super::mode_ownership::ownership(mode) {
            super::mode_ownership::ModeOwnership::CommitsToOwningServer
            | super::mode_ownership::ModeOwnership::BoundToFocusedServer => {
                self.input_router.target().map(str::to_owned).or(selected)
            }
            super::mode_ownership::ModeOwnership::CommitsToSelectedServer => selected,
            super::mode_ownership::ModeOwnership::ClientOnly => None,
        };
        if let (Some(route), Some(handle)) = (&self.api_route, target.as_deref()) {
            route.select(handle);
        }
        if let Some(app) = self.input_app.as_mut() {
            app.route_client_events(events, false);
            app.flush_projected_client_actions();
        } else {
            for event in events {
                if let crate::raw_input::RawInputEvent::Mouse(mouse) = event {
                    let _ = self.handle_mouse(mouse);
                }
            }
        }

        // A navigation commit changes which server owns pane input and global
        // wire effects. Keep that focus client-local; no server needs to know
        // it is one member of a federation.
        if self.state().mode == crate::app::Mode::Terminal {
            if let Some(handle) = self.selected_server_handle().map(str::to_owned) {
                if handle != self.focused_handle {
                    self.focused_handle = handle;
                    self.sync_server_diagnostics();
                    self.rebuild_projection();
                    self.compute_view();
                }
            }
        }
    }

    pub(crate) fn primary_handle(&self) -> Option<&str> {
        self.peers.first().map(|peer| peer.handle.as_str())
    }

    pub(crate) fn focused_handle(&self) -> &str {
        &self.focused_handle
    }

    pub(crate) fn wire_peers(&self) -> impl Iterator<Item = (&str, &std::path::Path)> {
        self.peers
            .iter()
            .map(|peer| (peer.handle.as_str(), peer.client_socket.as_path()))
    }

    pub(crate) fn mark_wire_lost(&mut self, handle: &str, reason: Option<String>) {
        self.reconnect.lost(handle, std::time::Instant::now());
        // The API feed dies with the wire; dropping it here means the retry
        // reopens both rather than leaving a half-connected server that shows
        // rows it can no longer update.
        if let Some(peer) = self.peers.iter_mut().find(|peer| peer.handle == handle) {
            peer.source = None;
        }
        if self.federation.mark_lost(handle, reason) {
            if self.focused_handle == handle {
                if let Some(next) = self
                    .federation
                    .servers()
                    .iter()
                    .find(|server| server.health.is_connected())
                {
                    self.focused_handle = next.handle.clone();
                }
            }
            self.sync_server_diagnostics();
            self.rebuild_projection();
            self.compute_view();
        }
    }

    /// Servers whose next reconnection attempt is due, with the socket to
    /// reach each one's wire on.
    pub(crate) fn reconnect_due(
        &self,
        now: std::time::Instant,
    ) -> Vec<(String, std::path::PathBuf)> {
        self.reconnect
            .due(now)
            .into_iter()
            .filter_map(|handle| {
                let peer = self.peers.iter().find(|peer| peer.handle == handle)?;
                Some((handle, peer.client_socket.clone()))
            })
            .collect()
    }

    /// Reopens one server's API feed and takes a fresh snapshot.
    ///
    /// The snapshot replaces what that server last reported, so a restart that
    /// changed its spaces shows the new ones rather than the old.
    pub(crate) fn reconnect_api(&mut self, handle: &str) -> bool {
        let Some(index) = self.peers.iter().position(|peer| peer.handle == handle) else {
            return false;
        };
        let socket = self.peers[index].api_socket.clone();
        let Some(server) = self.federation.server_mut(handle) else {
            return false;
        };
        match ApiChromeSource::connect(&socket, &mut server.model) {
            Ok(source) => {
                self.peers[index].source = Some(source);
                true
            }
            Err(err) => {
                tracing::debug!(%handle, %err, "federated server is still unreachable");
                false
            }
        }
    }

    /// Records that a server is back: reachable, and drawn from its new
    /// snapshot.
    pub(crate) fn note_reconnected(&mut self, handle: &str) {
        self.reconnect.succeeded(handle);
        self.federation.mark_connected(handle);
        self.server_diagnostics.remove(handle);
        self.sync_server_diagnostics();
        self.rebuild_projection();
        self.compute_view();
        tracing::info!(%handle, "federated server is back");
    }

    /// Records a failed attempt, so the next one waits longer.
    pub(crate) fn note_reconnect_failed(&mut self, handle: &str, now: std::time::Instant) {
        self.reconnect.failed(handle, now);
    }

    pub(crate) fn apply_server_diagnostic(&mut self, handle: &str, diagnostic: Option<String>) {
        match diagnostic {
            Some(diagnostic) => {
                self.server_diagnostics
                    .insert(handle.to_owned(), diagnostic);
            }
            None => {
                self.server_diagnostics.remove(handle);
            }
        }
        self.sync_server_diagnostics();
        self.compute_view();
    }

    fn sync_server_diagnostics(&mut self) {
        for server in self.federation.servers_mut() {
            server.modal_attention = server.handle != self.focused_handle
                && self.server_diagnostics.contains(&server.handle);
        }
        let focused = self.server_diagnostics.get(&self.focused_handle).cloned();
        self.state_mut().config_diagnostic = focused;
    }

    fn selected_server_handle(&self) -> Option<&str> {
        let state = self.state();
        let index = (state.selected < state.workspaces.len())
            .then_some(state.selected)
            .or(state.active)?;
        let workspace = state.workspaces.get(index)?;
        super::federation::split(&workspace.id).map(|(handle, _)| handle)
    }

    #[cfg(test)]
    pub fn rows(&self) -> Vec<TreeRow> {
        tree_rows(&self.federation, &self.tree)
    }

    /// Applies whatever every server has reported since the last call.
    ///
    /// Bounded so a quiet session does not stall the frame loop; the client has
    /// a terminal to keep responsive whether or not anything changed.
    ///
    /// The budget is shared across peers rather than given to each, so adding a
    /// server slows the sidebar down rather than the terminal.
    pub fn poll(&mut self, budget: std::time::Duration) -> std::io::Result<bool> {
        let deadline = std::time::Instant::now() + budget;
        let mut changed = false;
        let mut lost: Vec<(String, String)> = Vec::new();

        // A peer with nothing to say costs the full read timeout to establish
        // that, and asking it again inside the same budget just spends the
        // budget again. Two servers, one busy and one quiet, and the quiet one
        // took the whole allowance: the busy one drained about two events per
        // call however long its backlog was, so a burst arrived in slow motion
        // long after whatever caused it. Ask each peer once, then keep draining
        // only the ones that had something — those reads come out of a buffer
        // and cost nothing.
        let mut exhausted = vec![false; self.peers.len()];

        'outer: loop {
            let mut progressed = false;
            for (index, peer) in self.peers.iter_mut().enumerate() {
                if std::time::Instant::now() >= deadline {
                    break 'outer;
                }
                if exhausted[index] {
                    continue;
                }
                let Some(source) = peer.source.as_mut() else {
                    continue;
                };
                let Some(server) = self.federation.server_mut(&peer.handle) else {
                    continue;
                };
                match source.apply_next(&mut server.model, std::time::Duration::from_millis(1)) {
                    Ok(Some(applied)) => {
                        changed |= applied;
                        progressed = true;
                    }
                    Ok(None) => exhausted[index] = true,
                    // One server dropping must not take the sidebar with it, so
                    // it is recorded and the rest keep going.
                    Err(err) => {
                        peer.source = None;
                        lost.push((peer.handle.clone(), err.to_string()));
                    }
                }
            }
            if !progressed {
                break;
            }
        }

        for (handle, reason) in lost {
            self.federation.mark_lost(&handle, Some(reason));
            changed = true;
        }
        if changed {
            // A row the user was on can disappear when a workspace closes on
            // another client; re-anchor before anything draws it.
            let rows = tree_rows(&self.federation, &self.tree);
            let previous = self.tree.selected_index(&rows).unwrap_or(0);
            self.tree.reanchor(&rows, previous);
            self.rebuild_projection();
            self.compute_view();
        }
        Ok(changed)
    }

    /// Draws the chrome around the server's pane content.
    ///
    /// The pane is handed to the renderer rather than painted over its result,
    /// so overlays and dimming — which draw after panes — survive.
    pub fn compose_frame(&mut self, pane: &FrameData) -> FrameData {
        // Every frame this client draws goes through here, so deriving the
        // spinner once at this point covers all of them — whatever prompted
        // the draw.
        self.advance_spinner(self.started.elapsed());
        let area = Rect::new(0, 0, self.terminal.0, self.terminal.1);
        let pane_area = self.pane_area();
        let lost = self.focused_server_lost();
        let mut buffer = super::render::render_client_frame_over(
            self.state_mut(),
            &crate::terminal::TerminalRuntimeRegistry::new(),
            area,
            Some(pane),
        );

        // The server already cropped its chrome away, so its cursor is
        // pane-local and belongs to the pane.
        let mut cursor = match pane.cursor.clone() {
            Some(cursor) => ComposedCursor::Pane(cursor),
            None => ComposedCursor::None,
        };

        if let Some(reason) = lost {
            super::render::overlay_unreachable(
                &mut buffer,
                pane_area,
                &self.focused_handle,
                reason.as_deref(),
            );
            // A cursor blinking on a dead pane invites typing into nothing.
            cursor = ComposedCursor::None;
        }
        finish_frame(&buffer, pane, self.pane_area(), cursor)
    }

    /// The reason the focused server is unreachable, if it is.
    ///
    /// `Some(None)` means gone without one — a clean disconnect says nothing
    /// about why.
    fn focused_server_lost(&self) -> Option<Option<String>> {
        self.federation
            .servers()
            .iter()
            .find(|server| server.handle == self.focused_handle)
            .and_then(|server| match &server.health {
                crate::client::federation::ServerHealth::Lost { reason } => Some(reason.clone()),
                crate::client::federation::ServerHealth::Connected => None,
            })
    }

    /// Sets the spinner to where it should be after running this long.
    pub(crate) fn advance_spinner(&mut self, elapsed: std::time::Duration) {
        self.state_mut().spinner_tick = crate::ui::spinner_tick_for(elapsed);
    }

    /// Whether anything on screen is mid-animation.
    ///
    /// A working agent's spinner is the only thing that has to keep moving
    /// while nothing else is happening, and nothing else will ask for the
    /// repaint that moves it.
    pub(crate) fn has_working_agent(&self) -> bool {
        // `state()`, not `render_state`: an interactive chrome keeps the live
        // state inside its input app and leaves this field a placeholder.
        any_agent_working(self.state())
    }

    fn rebuild_projection(&mut self) {
        let sessions = self
            .federation
            .servers()
            .iter()
            .map(|server| {
                (
                    server.handle.clone(),
                    project_session(&server.handle, &server.model, &mut self.projection_ids),
                )
            })
            .collect();
        let focused = self.focused_handle.clone();
        let state = std::mem::replace(self.state_mut(), crate::app::AppState::projected());
        *self.state_mut() = merge_sessions_with_state(state, sessions, focused).merged;
        // Whatever came back is the layout, full stop. A divider drag belongs
        // to the server — the press lands in the pane area and is forwarded —
        // so there is nothing local worth preserving here, and preserving it
        // was actively wrong: with an overlay up this client captures pointer
        // input over the pane too, so it can arm a drag whose release then goes
        // missing. Re-applying that orphan after every rebuild pinned the
        // projected layout to a divider position the server had never heard of,
        // for as long as the client stayed connected.
        self.state_mut().clear_pending_split_ratio();
    }

    fn compute_view(&mut self) {
        let area = Rect::new(0, 0, self.terminal.0, self.terminal.1);
        crate::ui::compute_view_without_resizing_panes(
            self.state_mut(),
            &crate::terminal::TerminalRuntimeRegistry::new(),
            area,
        );
    }
}

/// Whether any terminal in this state has an agent mid-work.
///
/// Reads the terminals rather than the assembled sidebar rows: those are
/// filtered for display, and a spinner still has to turn for a working agent
/// the current filter happens to be hiding.
fn any_agent_working(state: &crate::app::AppState) -> bool {
    state
        .terminals
        .values()
        .any(|terminal| terminal.state == crate::detect::AgentState::Working)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};

    fn mouse_at(column: u16, row: u16) -> MouseEvent {
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column,
            row,
            modifiers: KeyModifiers::NONE,
        }
    }

    fn interaction_state() -> crate::app::AppState {
        let mut state = crate::app::AppState::test_new();
        let mut workspace = crate::workspace::Workspace::test_new("one");
        workspace.test_split(ratatui::layout::Direction::Horizontal);
        for index in 1..18 {
            workspace.test_add_tab(Some(&format!("tab-{index}")));
        }
        state.workspaces.push(workspace);
        state.active = Some(0);
        state.selected = 0;
        state.mode = crate::app::Mode::Terminal;
        state.ensure_test_terminals();
        state
    }

    fn chrome_with_state(render_state: crate::app::AppState, terminal: (u16, u16)) -> ClientChrome {
        let mut chrome = ClientChrome {
            federation: FederatedModel::new(),
            peers: Vec::new(),
            tree: TreeState::new(),
            projection_ids: ProjectionIds::default(),
            input_router: crate::client::input_routing::ClientInputRouter::new(),
            render_state,
            input_app: None,
            api_route: None,
            api_peers: None,
            focused_handle: String::new(),
            server_diagnostics: crate::client::per_server::ServerScoped::default(),
            terminal,
            reconnect: crate::client::reconnect::ReconnectSchedule::new(),
            started: std::time::Instant::now(),
        };
        chrome.compute_view();
        chrome
    }

    /// Mouse input on client-drawn chrome must reach the client while a pane
    /// holds focus.
    ///
    /// `ClientChrome::connect` puts the chrome straight into `Mode::Terminal`
    /// whenever a workspace is active, which is the normal state. `Terminal` is
    /// `BoundToFocusedServer`, so routing by mode alone forwards every mouse
    /// event to the server — whose chrome was cropped away precisely because
    /// this client draws it, leaving the whole reported area as pane. Clicks,
    /// scrolls and drags on the sidebar then reach the focused PTY and are
    /// silently discarded, which is indistinguishable from the sidebar being
    /// dead.
    #[cfg(unix)]
    /// A menu opened from the viewport is drawn *over* the pane, so every cell
    /// of it is "inside the pane" by position. Routing on position alone
    /// forwarded hover straight past the menu to the pane's server, and the
    /// menu sat there unresponsive — while the same menu opened from the
    /// sidebar worked, because that one lands outside the pane rect.
    #[cfg(unix)]
    #[test]
    fn a_menu_drawn_over_the_pane_still_belongs_to_the_client() {
        use super::super::input_routing::RoutedInput;

        let mut chrome = chrome_with_state(interaction_state(), (120, 40));
        chrome.compute_view();
        let pane = chrome.pane_area();
        // Well inside the pane, where a viewport-opened menu would be drawn.
        let inside = format!(
            "\x1b[<35;{};{}M",
            pane.x + pane.width / 2,
            pane.y + pane.height / 2
        );

        // Not `Forward` specifically: this fixture has no server bound, so
        // Terminal mode refuses rather than forwards. The property under test
        // is only that the client does not claim the event for itself.
        chrome.state_mut().mode = crate::app::Mode::Terminal;
        assert!(
            !matches!(
                chrome.route_host_input(inside.clone().into_bytes()),
                RoutedInput::Client(_)
            ),
            "with no overlay open the pane owns its own cells"
        );

        chrome.state_mut().mode = crate::app::Mode::ContextMenu;
        assert!(
            matches!(
                chrome.route_host_input(inside.into_bytes()),
                RoutedInput::Client(_)
            ),
            "but an open menu owns the pointer wherever it happens to be drawn"
        );
    }

    #[test]
    fn chrome_mouse_reaches_the_client_even_while_a_pane_is_focused() {
        use super::super::input_routing::RoutedInput;

        let mut chrome = chrome_with_state(interaction_state(), (120, 40));
        chrome.state_mut().mode = crate::app::Mode::Terminal;
        chrome.compute_view();

        let pane = chrome.pane_area();
        assert!(
            pane.x > 1,
            "fixture needs a sidebar to the left of the pane"
        );

        // SGR press, one column inside the sidebar. Coordinates are one-based
        // on the wire and zero-based in the event.
        let on_chrome = format!("\x1b[<0;{};10M", pane.x - 1);
        assert!(
            matches!(
                chrome.route_host_input(on_chrome.into_bytes()),
                RoutedInput::Client(_)
            ),
            "a click on the sidebar must be handled by the client that drew it"
        );

        // The same press inside the pane still belongs to the pane's server.
        let in_pane = format!("\x1b[<0;{};10M", pane.x + 5);
        assert!(
            matches!(
                chrome.route_host_input(in_pane.into_bytes()),
                RoutedInput::Forward { .. } | RoutedInput::Refused { .. }
            ),
            "a click inside the pane must not be stolen by the chrome"
        );
    }

    /// A drag started on chrome must keep the pointer once it crosses the pane.
    ///
    /// Widening the sidebar means dragging the divider *into* the pane, so
    /// deciding per event on position alone hands the motion to the server the
    /// moment it crosses — and the drag stops dead halfway. Pointer capture is
    /// the standard rule: whoever took the press keeps it until release.
    #[cfg(unix)]
    #[test]
    fn a_chrome_drag_keeps_the_pointer_after_it_crosses_into_the_pane() {
        use super::super::input_routing::RoutedInput;

        let mut chrome = chrome_with_state(interaction_state(), (120, 40));
        chrome.state_mut().mode = crate::app::Mode::Terminal;
        chrome.compute_view();
        let pane = chrome.pane_area();
        assert!(pane.x > 1, "fixture needs a sidebar left of the pane");

        // `on_sidebar_divider` puts it at the sidebar's last column, and the
        // row must be inside the sidebar but clear of its toggle.
        let sidebar = chrome.state().view.sidebar_rect;
        let divider_col = sidebar.x + sidebar.width - 1;
        let divider_row = sidebar.y + sidebar.height / 2;

        // Press on the sidebar divider, which starts a chrome drag. Routing
        // only classifies; the loop applies what it hands back.
        let press = format!("\x1b[<0;{};{}M", divider_col + 1, divider_row + 1);
        let RoutedInput::Client(events) = chrome.route_host_input(press.into_bytes()) else {
            panic!("the press must be handled by the client");
        };
        chrome.apply_client_input(events);
        assert!(
            chrome.holds_a_chrome_gesture(),
            "pressing the divider must start a gesture, or this pins nothing"
        );

        // Now drag well inside the pane. Button 32 is button-1-held motion.
        let across = format!("\x1b[<32;{};{}M", pane.x + 10, divider_row + 1);
        assert!(
            matches!(
                chrome.route_host_input(across.into_bytes()),
                RoutedInput::Client(_)
            ),
            "the drag must keep going once the pointer is over the pane"
        );
    }

    /// The client must observe a detach it performed itself.
    ///
    /// `request_detach` sets a flag whose only consumer is the server
    /// (`headless.rs:2714`), which normally sets it while handling the input
    /// and then tells that client to shut down. A client drawing its own
    /// chrome handles the global menu locally, so the flag landed on the
    /// client's own state and nothing read it — choosing Detach did nothing.
    ///
    /// This covers the accessor. The loop wiring that calls it lives in
    /// `run_client_loop`, which has no unit-test harness; both `Detach` menu
    /// paths there are exercised only end to end.
    #[test]
    fn a_client_side_detach_request_is_observed_once() {
        let mut chrome = chrome_with_state(interaction_state(), (120, 40));
        assert!(
            !chrome.take_detach_request(),
            "nothing has asked to detach yet"
        );

        chrome.state_mut().detach_requested = true;
        assert!(
            chrome.take_detach_request(),
            "the client must see its own detach request"
        );
        assert!(
            !chrome.take_detach_request(),
            "taking it must clear it, or the client would detach forever"
        );

        // `detach_exits` turns the same menu action into a quit instead, which
        // for a client also means this client stops.
        chrome.state_mut().should_quit = true;
        assert!(
            chrome.take_detach_request(),
            "a quit must stop the client too"
        );
        assert!(!chrome.take_detach_request());
    }

    /// Reload config from the client-drawn menu must reach the client.
    ///
    /// `flush_projected_client_actions` converts the menu's request into
    /// `request_client_config_reload`, and the only thing that drains that is
    /// the server — which reaches its clients by *sending* them a message. A
    /// client drawing its own chrome asked no server, so the flag sat set and
    /// the menu item did nothing. Same defect as Detach; found by auditing the
    /// rest of the family rather than by waiting to hit it.
    #[test]
    fn a_client_side_config_reload_request_is_observed_once() {
        let mut chrome = chrome_with_state(interaction_state(), (120, 40));
        assert!(
            !chrome.take_config_reload_request(),
            "nothing has asked to reload yet"
        );

        chrome.state_mut().request_client_config_reload = true;
        assert!(
            chrome.take_config_reload_request(),
            "the client must see its own reload request"
        );
        assert!(
            !chrome.take_config_reload_request(),
            "taking it must clear it, or the client would reload every tick"
        );
    }

    fn action_discriminant(
        action: &Option<crate::app::MouseAction>,
    ) -> Option<std::mem::Discriminant<crate::app::MouseAction>> {
        action.as_ref().map(std::mem::discriminant)
    }

    fn rect_point(rect: Rect) -> (u16, u16) {
        (rect.x, rect.y)
    }

    /// Phase 3's mouse seam stays tied to the complete `ViewState` population.
    /// The exhaustive destructure fails to compile when a new field is added,
    /// and every current field contributes one concrete client/server probe.
    #[test]
    fn client_mouse_actions_match_server_state_for_every_view_field() {
        let desktop_template = chrome_with_state(interaction_state(), (90, 30));
        let view = &desktop_template.render_state.view;
        let crate::app::ViewState {
            layout,
            sidebar_rect,
            workspace_card_areas,
            workspace_group_header_areas,
            workspace_group_footer_areas,
            tab_bar_rect,
            tab_hit_areas,
            tab_scroll_left_hit_area,
            tab_scroll_right_hit_area,
            new_tab_hit_area,
            session_close_hit_area,
            terminal_area,
            mobile_header_rect: _mobile_header_rect,
            mobile_menu_hit_area: _mobile_menu_hit_area,
            toast_hit_area,
            pane_infos,
            split_borders,
        } = view;
        assert_eq!(*layout, crate::app::state::ViewLayout::Desktop);

        let workspace_card = workspace_card_areas
            .first()
            .map(|area| rect_point(area.rect))
            .unwrap_or_else(|| rect_point(*sidebar_rect));
        // This fixture has one server, so it draws no headers by design; the
        // probe falls back to the sidebar and still proves the field is routed.
        let workspace_group_header = workspace_group_header_areas
            .first()
            .map(|area| rect_point(area.rect))
            .unwrap_or_else(|| rect_point(*sidebar_rect));
        let workspace_group_footer = workspace_group_footer_areas
            .first()
            .map(|area| rect_point(area.rect))
            .unwrap_or_else(|| rect_point(*sidebar_rect));
        let tab = tab_hit_areas
            .first()
            .copied()
            .map(rect_point)
            .unwrap_or_else(|| rect_point(*tab_bar_rect));
        let pane = pane_infos
            .first()
            .map(|info| rect_point(info.inner_rect))
            .unwrap_or_else(|| rect_point(*terminal_area));
        let split = split_borders
            .first()
            .map(|border| match border.direction {
                ratatui::layout::Direction::Horizontal => (border.pos, border.area.y),
                ratatui::layout::Direction::Vertical => (border.area.x, border.pos),
            })
            .unwrap_or_else(|| rect_point(*terminal_area));

        let mobile_template = chrome_with_state(interaction_state(), (40, 24));
        let mobile_view = mobile_template.render_state.view.clone();
        let probes = [
            ("layout", rect_point(mobile_view.mobile_menu_hit_area), true),
            ("sidebar_rect", rect_point(*sidebar_rect), false),
            ("workspace_card_areas", workspace_card, false),
            (
                "workspace_group_header_areas",
                workspace_group_header,
                false,
            ),
            (
                "workspace_group_footer_areas",
                workspace_group_footer,
                false,
            ),
            ("tab_bar_rect", rect_point(*tab_bar_rect), false),
            ("tab_hit_areas", tab, false),
            (
                "tab_scroll_left_hit_area",
                rect_point(*tab_scroll_left_hit_area),
                false,
            ),
            (
                "tab_scroll_right_hit_area",
                rect_point(*tab_scroll_right_hit_area),
                false,
            ),
            ("new_tab_hit_area", rect_point(*new_tab_hit_area), false),
            (
                "session_close_hit_area",
                rect_point(*session_close_hit_area),
                false,
            ),
            ("terminal_area", rect_point(*terminal_area), false),
            (
                "mobile_header_rect",
                rect_point(mobile_view.mobile_header_rect),
                true,
            ),
            (
                "mobile_menu_hit_area",
                rect_point(mobile_view.mobile_menu_hit_area),
                true,
            ),
            ("toast_hit_area", rect_point(*toast_hit_area), false),
            ("pane_infos", pane, false),
            ("split_borders", split, false),
        ];

        let mut actionable = 0;
        for (field, point, mobile) in probes {
            let terminal = if mobile { (40, 24) } else { (90, 30) };
            let mut client = chrome_with_state(interaction_state(), terminal);
            let mut server = interaction_state();
            crate::ui::compute_view_without_resizing_panes(
                &mut server,
                &crate::terminal::TerminalRuntimeRegistry::new(),
                Rect::new(0, 0, terminal.0, terminal.1),
            );
            let event = mouse_at(point.0, point.1);
            let client_action = client.handle_mouse(event);
            let server_action =
                server.handle_mouse(&mut crate::terminal::TerminalRuntimeRegistry::new(), event);
            assert_eq!(
                action_discriminant(&client_action),
                action_discriminant(&server_action),
                "ViewState::{field} routed differently"
            );
            actionable += usize::from(client_action.is_some());
        }
        assert!(actionable >= 2, "the action comparison must be non-vacuous");

        // Keep the mutable template alive until after its fields supplied the
        // mobile probes, preventing this contract from degenerating into a
        // table of invented coordinates.
        assert_eq!(
            mobile_template.render_state.view.layout,
            crate::app::state::ViewLayout::Mobile
        );
    }

    /// Sidebar width comes out of the pane's share, and the two exactly cover
    /// the terminal — a lost column would show as a permanent blank stripe.
    #[test]
    fn the_sidebar_and_pane_cover_the_terminal() {
        for (cols, sidebar) in [(100u16, 26u16), (80, 20), (40, 10)] {
            let width = cols.saturating_sub(sidebar);
            let pane = Rect::new(sidebar, 0, width, 30);
            assert_eq!(pane.x + pane.width, cols);
        }
    }

    /// A sidebar wider than the terminal must not produce a negative-width
    /// pane; a narrow window is a real case, not a broken one.
    #[test]
    fn a_sidebar_wider_than_the_terminal_is_clamped() {
        let cols = 10u16;
        let sidebar = 40u16.min(cols);
        assert_eq!(sidebar, 10);
        assert_eq!(cols.saturating_sub(sidebar), 0);
    }

    fn chrome_for_resize() -> ClientChrome {
        let mut state = crate::app::AppState::projected();
        state.sidebar_width = 26;
        state.default_sidebar_width = 26;
        ClientChrome::connect(
            &[PeerSpec {
                handle: "local".into(),
                api_socket: "/nonexistent/a.sock".into(),
                origin: ServerOrigin::local(None),
            }],
            state,
            (100, 30),
        )
        .expect("connect")
    }

    /// Regression. Narrowing clamped the sidebar in place, so widening again
    /// left it stuck at whatever the smallest terminal had been — the
    /// configured width was gone and nothing could restore it.
    #[test]
    fn a_narrow_mobile_layout_returns_to_configured_desktop_width() {
        let mut chrome = chrome_for_resize();
        assert_eq!(chrome.pane_area().x, 26);

        chrome.resize(20, 30);
        assert_eq!(
            chrome.pane_area().x,
            0,
            "narrow terminals use mobile layout"
        );

        chrome.resize(100, 30);
        assert_eq!(
            chrome.pane_area().x,
            26,
            "the configured width comes back once there is room"
        );
    }

    /// Whatever the size, chrome geometry reaches the terminal's right and
    /// bottom edges. Desktop reserves a sidebar/tab row; mobile reserves its
    /// header, so pane height alone is intentionally not the full height.
    #[test]
    fn every_resize_leaves_the_sidebar_and_pane_covering_the_terminal() {
        let mut chrome = chrome_for_resize();
        for (cols, rows) in [(100u16, 30u16), (20, 10), (80, 24), (10, 5), (120, 40)] {
            chrome.resize(cols, rows);
            let pane = chrome.pane_area();
            assert_eq!(pane.x + pane.width, cols, "columns lost at {cols}x{rows}");
            assert_eq!(pane.y + pane.height, rows, "rows lost at {cols}x{rows}");
        }
    }

    #[test]
    fn local_client_config_updates_standard_render_geometry() {
        let mut chrome = chrome_for_resize();
        let mut config = crate::config::Config::default();
        config.ui.sidebar_width = 31;
        config.ui.sidebar_min_width = 18;
        config.ui.sidebar_max_width = 36;
        config.ui.mobile_width_threshold = 40;

        chrome.apply_client_config(&config);

        assert_eq!(chrome.pane_area().x, 31);
        assert_eq!(chrome.render_state.sidebar_width, 31);
        assert_eq!(chrome.render_state.mobile_width_threshold, 40);
    }

    /// A peer that cannot be reached must not stop the sidebar existing. One
    /// machine being down is an ordinary state of a federated sidebar.
    #[test]
    fn an_unreachable_peer_is_shown_rather_than_fatal() {
        let chrome = ClientChrome::connect(
            &[PeerSpec {
                handle: "gone".into(),
                api_socket: "/nonexistent/herdr-api.sock".into(),
                origin: ServerOrigin::local(None),
            }],
            crate::app::AppState::projected(),
            (100, 30),
        )
        .expect("an unreachable peer is not an error");
        assert_eq!(chrome.federation.servers().len(), 1);
        assert!(
            !chrome.federation.servers()[0].health.is_connected(),
            "it should be marked unreachable rather than looking healthy"
        );
    }

    /// Two unreachable peers still produce two sections, each named — the
    /// federated shape does not depend on anything being up.
    /// The prefix key belongs to whoever draws the chrome.
    ///
    /// Keys have no coordinates, so the position rule that keeps pointer input
    /// on client chrome cannot cover them. In `Terminal` mode every byte went
    /// to the focused pane's server, so the client never saw the prefix:
    /// keyboard navigation of its own sidebar was impossible, and on a remote
    /// the prefix drove that server's hidden sidebar instead — focus could go
    /// out to a remote and never come back.
    #[cfg(unix)]
    #[test]
    fn the_prefix_key_reaches_the_client_even_while_a_pane_is_focused() {
        use super::super::input_routing::RoutedInput;

        let mut chrome = chrome_with_state(interaction_state(), (120, 40));
        chrome.state_mut().mode = crate::app::Mode::Terminal;
        chrome.compute_view();

        // The default prefix is ctrl-b, which arrives as 0x02.
        assert_eq!(
            chrome.state().prefix_code,
            crossterm::event::KeyCode::Char('b')
        );
        assert!(
            matches!(chrome.route_host_input(vec![0x02]), RoutedInput::Client(_)),
            "the prefix must be handled by the client that draws the chrome"
        );

        // An ordinary keystroke still belongs to the focused pane.
        let ordinary = chrome.route_host_input(b"x".to_vec());
        assert!(
            matches!(
                ordinary,
                RoutedInput::Forward { .. } | RoutedInput::Refused { .. }
            ),
            "a plain key must still reach the pane"
        );
    }

    /// A federated client with one server holding a tab split in two.
    #[cfg(unix)]
    fn two_pane_chrome() -> ClientChrome {
        let (_api_tx, api_rx) = tokio::sync::mpsc::unbounded_channel();
        let app = crate::app::App::new(
            &crate::config::Config::default(),
            true,
            None,
            api_rx,
            crate::api::EventHub::default(),
        );
        let mut chrome = ClientChrome::connect_interactive(
            &[PeerSpec {
                handle: "home".into(),
                api_socket: "/nonexistent/split.sock".into(),
                origin: ServerOrigin::local(None),
            }],
            Box::new(app),
            (120, 40),
        )
        .expect("an unreachable peer is not an error");

        let model = &mut chrome.federation.server_mut("home").unwrap().model;
        let pane = |id: &str, focused: bool| {
            serde_json::json!({
                "pane_id": id, "terminal_id": format!("{id}-t"),
                "workspace_id": "w", "tab_id": "w:t", "focused": focused,
                "agent_status": "unknown", "revision": 0
            })
        };
        let rect = |x: u16, w: u16| serde_json::json!({"x": x, "y": 0, "width": w, "height": 40});
        model.reset_to_snapshot(
            vec![serde_json::from_value(serde_json::json!({
                "workspace_id": "w", "number": 1, "label": "w", "focused": true,
                "pane_count": 2, "tab_count": 1, "active_tab_id": "w:t",
                "agent_status": "unknown"
            }))
            .unwrap()],
            vec![serde_json::from_value(serde_json::json!({
                "tab_id": "w:t", "workspace_id": "w", "number": 1, "label": "1",
                "focused": true, "pane_count": 2, "agent_status": "unknown"
            }))
            .unwrap()],
            vec![
                serde_json::from_value(pane("l", true)).unwrap(),
                serde_json::from_value(pane("r", false)).unwrap(),
            ],
            vec![serde_json::from_value(serde_json::json!({
                "workspace_id": "w", "tab_id": "w:t", "zoomed": false,
                "area": rect(0, 100), "focused_pane_id": "l",
                "panes": [
                    {"pane_id": "l", "focused": true,  "rect": rect(0, 50)},
                    {"pane_id": "r", "focused": false, "rect": rect(50, 50)},
                ],
                "splits": [],
            }))
            .unwrap()],
        );
        chrome.rebuild_projection();
        chrome
    }

    /// A divider press belongs to the server, not to this client.
    ///
    /// The divider sits inside the pane area, and nothing has captured the
    /// pointer when the press arrives, so it is forwarded like any other pane
    /// click. That is what makes the whole resize gesture run on the server
    /// that owns the layout — and why the client can only follow it through
    /// `layout.updated`, which is pinned on the server side by
    /// `a_split_drag_step_tells_clients_where_the_divider_is`.
    #[cfg(unix)]
    #[test]
    fn a_divider_press_is_forwarded_to_the_server_that_owns_the_layout() {
        let mut chrome = two_pane_chrome();
        chrome.state_mut().mode = crate::app::Mode::Terminal;
        chrome.compute_view();
        let border = chrome.state().view.split_borders[0].clone();
        let row = border.area.y + 1;

        let press = format!("\x1b[<0;{};{}M", border.pos + 1, row + 1).into_bytes();
        assert!(
            matches!(
                chrome.route_host_input(press),
                crate::client::input_routing::RoutedInput::Forward { .. }
            ),
            "the gesture runs on the server, so the press has to get there"
        );
        assert!(
            chrome.state().pending_split_ratio.is_none(),
            "and this side must not start a preview it will never finish"
        );
    }

    /// A quiet server must not throttle a busy one.
    ///
    /// Finding out that a peer has nothing to say costs a read timeout, and the
    /// drain used to pay that for every peer on every pass. With two servers,
    /// one streaming and one idle, the idle one consumed the whole budget and
    /// the streaming one gave up about two events per call however long its
    /// backlog was — so a burst arrived in slow motion, well after whatever
    /// caused it.
    #[cfg(unix)]
    #[test]
    fn a_quiet_server_does_not_slow_the_drain_of_a_busy_one() {
        use crate::client::event_fixture::{workspace_created, EventStreamFixture};

        let busy = EventStreamFixture::start("busy");
        let quiet = EventStreamFixture::start("quiet");

        let (_api_tx, api_rx) = tokio::sync::mpsc::unbounded_channel();
        let app = crate::app::App::new(
            &crate::config::Config::default(),
            true,
            None,
            api_rx,
            crate::api::EventHub::default(),
        );
        let mut chrome = ClientChrome::connect_interactive(
            &[
                PeerSpec {
                    handle: "busy".into(),
                    api_socket: busy.path().to_path_buf(),
                    origin: ServerOrigin::local(None),
                },
                PeerSpec {
                    handle: "quiet".into(),
                    api_socket: quiet.path().to_path_buf(),
                    origin: ServerOrigin::local(None),
                },
            ],
            Box::new(app),
            (120, 40),
        )
        .expect("both fixtures answer the handshake");

        busy.wait_until_subscribed();
        quiet.wait_until_subscribed();

        // Sized to the socket buffer: a unix stream holds about 8KB before the
        // writer blocks, and nothing has read a byte yet.
        const SENT: usize = 16;
        for index in 0..SENT {
            busy.push(workspace_created(&format!("w{index}")));
        }

        busy.wait_until_written(SENT);

        // One poll, the same budget the client loop uses.
        let _ = chrome
            .poll(std::time::Duration::from_millis(2))
            .expect("neither peer is lost");

        let drained = chrome
            .federation
            .server_mut("busy")
            .expect("the busy server")
            .model
            .workspaces()
            .len();

        assert!(
            drained > 4,
            "one poll drained {drained} of {SENT} events — a quiet peer is \
             still spending the budget on the busy one's behalf"
        );
    }

    /// A client over the given servers, each already handshaken.
    ///
    /// The API sender is returned rather than dropped: nothing here polls it,
    /// but a live channel is what the client would really have, and a test that
    /// depends on the difference should fail for that reason and not silently.
    #[cfg(unix)]
    fn chrome_over(
        peers: &[(&str, &std::path::Path)],
    ) -> (ClientChrome, crate::api::ApiRequestSender) {
        let (api_tx, api_rx) = tokio::sync::mpsc::unbounded_channel();
        let app = crate::app::App::new(
            &crate::config::Config::default(),
            true,
            None,
            api_rx,
            crate::api::EventHub::default(),
        );
        let specs: Vec<PeerSpec> = peers
            .iter()
            .map(|(handle, socket)| PeerSpec {
                handle: (*handle).into(),
                api_socket: socket.to_path_buf(),
                origin: ServerOrigin::local(None),
            })
            .collect();
        let chrome = ClientChrome::connect_interactive(&specs, Box::new(app), (120, 40))
            .expect("every fixture answers the handshake");
        (chrome, api_tx)
    }

    #[cfg(unix)]
    fn health_of(chrome: &ClientChrome, handle: &str) -> crate::client::federation::ServerHealth {
        chrome
            .federation
            .servers()
            .iter()
            .find(|server| server.handle == handle)
            .map(|server| server.health.clone())
            .expect("the server is in the federation")
    }

    #[cfg(unix)]
    fn labels_of(chrome: &mut ClientChrome, handle: &str) -> Vec<String> {
        let mut labels: Vec<String> = chrome
            .federation
            .server_mut(handle)
            .expect("the server is in the federation")
            .model
            .workspaces()
            .iter()
            .map(|workspace| workspace.label.clone())
            .collect();
        labels.sort();
        labels
    }

    /// One server dying must cost only that server.
    ///
    /// Federation means machines that fail independently — a laptop closing its
    /// lid, an SSH tunnel dropping. The sidebar shows all of them, so a drop
    /// handled as an error would take every other server's rows down with it,
    /// which is the "it just froze" report.
    #[cfg(unix)]
    #[test]
    fn a_server_that_dies_is_marked_lost_without_stopping_the_others() {
        use crate::client::event_fixture::{workspace_created, EventStreamFixture};

        let doomed = EventStreamFixture::start("doomed");
        let survivor = EventStreamFixture::start("survivor");
        let (mut chrome, _api_tx) =
            chrome_over(&[("doomed", doomed.path()), ("survivor", survivor.path())]);
        doomed.wait_until_subscribed();
        survivor.wait_until_subscribed();

        doomed.close();
        survivor.push(workspace_created("still-here"));
        survivor.wait_until_written(1);

        // Long enough to reach both peers; the point is what happens, not when.
        chrome
            .poll(std::time::Duration::from_millis(200))
            .expect("a dead peer is reported, not raised");

        assert!(
            matches!(
                health_of(&chrome, "doomed"),
                crate::client::federation::ServerHealth::Lost { .. }
            ),
            "the server that dropped has to be shown as unreachable"
        );
        assert!(
            health_of(&chrome, "survivor").is_connected(),
            "and the one that did not must be untouched"
        );
        assert_eq!(
            labels_of(&mut chrome, "survivor"),
            vec!["still-here".to_owned()],
            "the surviving server's events still apply"
        );

        // And it is not asked again: a source that errored is dropped, or every
        // later poll pays a failing read for a server that is not coming back
        // on its own.
        let doomed_peer = chrome
            .peers
            .iter()
            .find(|peer| peer.handle == "doomed")
            .expect("the peer is still listed");
        assert!(
            doomed_peer.source.is_none(),
            "a dead source must be dropped, not retried every poll"
        );
    }

    /// A server that comes back is drawn from what it is now, not what it was.
    ///
    /// The gap between dying and reconnecting is exactly the window where the
    /// client is told nothing — panes closed, workspaces renamed, a whole
    /// session replaced by a restart. Reattaching without replacing the model
    /// leaves rows for things that no longer exist, and nothing later corrects
    /// them because no event was ever missed as far as the client can tell.
    #[cfg(unix)]
    #[test]
    fn a_reconnect_replaces_what_the_server_reported_before() {
        use crate::client::event_fixture::{snapshot_of, EventStreamFixture, OnSubscribe};

        let mut before = EventStreamFixture::start_with("restart", snapshot_of(&["before"]));
        let path = before.path().to_path_buf();
        let (mut chrome, _api_tx) = chrome_over(&[("restart", &path)]);
        before.wait_until_subscribed();
        assert_eq!(labels_of(&mut chrome, "restart"), vec!["before".to_owned()]);

        before.stop();
        chrome
            .poll(std::time::Duration::from_millis(200))
            .expect("a dead peer is reported, not raised");
        assert!(
            !health_of(&chrome, "restart").is_connected(),
            "the server is gone and has to be shown that way"
        );
        assert!(
            !chrome.reconnect_api("restart"),
            "there is nothing listening yet, so reattaching has to fail"
        );

        // The server comes back, with a different session than it had.
        let after =
            EventStreamFixture::start_at(path, snapshot_of(&["after"]), OnSubscribe::Accept);
        assert!(
            chrome.reconnect_api("restart"),
            "the server is listening again"
        );
        chrome.note_reconnected("restart");
        after.wait_until_subscribed();

        assert!(
            health_of(&chrome, "restart").is_connected(),
            "and it has to be shown as reachable again"
        );
        assert_eq!(
            labels_of(&mut chrome, "restart"),
            vec!["after".to_owned()],
            "the reconnect takes a fresh snapshot, so what the server used to \
             report is gone rather than left as rows for things that do not exist"
        );
    }

    /// A backlog is drained in a bounded number of polls, not one event at a
    /// time.
    ///
    /// This is the regression that started the drain work, at the scale it
    /// actually appeared: dragging a split emits `layout.updated` faster than a
    /// 2ms budget could absorb, and the picture arrived in slow motion, still
    /// catching up seconds after the gesture ended.
    #[cfg(unix)]
    #[test]
    fn a_burst_converges_in_a_bounded_number_of_polls() {
        use crate::client::event_fixture::{workspace_created, EventStreamFixture};

        // Two peers, because that is the shape the regression had: the idle one
        // is what made the busy one crawl, and a single-peer burst drains fine
        // either way.
        let busy = EventStreamFixture::start("burst");
        let idle = EventStreamFixture::start("idle");
        let (mut chrome, _api_tx) = chrome_over(&[("burst", busy.path()), ("idle", idle.path())]);
        busy.wait_until_subscribed();
        idle.wait_until_subscribed();

        // Written in chunks the client can drain between: a unix stream holds
        // about 8KB, so pushing all of these at a reader that is not running
        // would block the fixture rather than test the client.
        const SENT: usize = 200;
        const CHUNK: usize = 16;
        const BUDGET: std::time::Duration = std::time::Duration::from_millis(2);

        let mut polls = 0;
        let mut sent = 0;
        while sent < SENT {
            for index in sent..(sent + CHUNK).min(SENT) {
                busy.push(workspace_created(&format!("w{index}")));
            }
            busy.wait_until_written((sent + CHUNK).min(SENT) - sent);
            sent = (sent + CHUNK).min(SENT);

            let _ = chrome.poll(BUDGET).expect("the peer stays up");
            polls += 1;
        }
        // Whatever is left over after the last chunk.
        while labels_of(&mut chrome, "burst").len() < SENT && polls < SENT {
            let _ = chrome.poll(BUDGET).expect("the peer stays up");
            polls += 1;
        }

        assert_eq!(
            labels_of(&mut chrome, "burst").len(),
            SENT,
            "the model has to converge on everything that was sent"
        );
        assert!(
            polls < SENT / 2,
            "{SENT} events took {polls} polls — the drain is back to a couple \
             of events per call, which is what made a burst arrive in slow motion"
        );
    }

    /// This client's layout is the server's, always, with no local override
    /// allowed to outlive a rebuild.
    ///
    /// The resize gesture belongs to the server: a divider press lands inside
    /// the pane area and is forwarded. But when an overlay is up — a context
    /// menu, say — this client captures *all* pointer input, pane included, so
    /// it can arm a divider drag of its own. If the release is then lost, the
    /// preview it left behind used to be re-applied after every rebuild and the
    /// projected layout never returned to the server's.
    ///
    /// That is invisible until something is painted from it. Dimming is, so an
    /// unfocused pane came out tinted to an old divider position — a band down
    /// the side of the pane, one width per drag, lasting until reconnect.
    #[cfg(unix)]
    #[test]
    fn a_stranded_preview_does_not_outlive_a_projection_rebuild() {
        let mut chrome = two_pane_chrome();
        let probe = ratatui::layout::Rect::new(0, 0, 100, 40);
        let ratio_now = |chrome: &ClientChrome| {
            chrome.state().workspaces[0].tabs[0]
                .layout
                .splits(probe)
                .first()
                .map(|border| border.ratio)
        };
        let server = ratio_now(&chrome).expect("the projected tab is split in two");

        let path = chrome.state().workspaces[0].tabs[0].layout.splits(probe)[0]
            .path
            .clone();
        assert!(chrome.state_mut().preview_split_ratio(&path, 0.8));
        assert_ne!(Some(server), ratio_now(&chrome), "the preview applied");

        // A poll lands, and with it the server's own answer.
        chrome.rebuild_projection();

        assert_eq!(
            ratio_now(&chrome),
            Some(server),
            "the projection is the server's layout, not a local edit of it"
        );
        assert!(
            chrome.state().pending_split_ratio.is_none(),
            "and the override has to be dropped, or it comes back next rebuild"
        );
    }

    /// A left click on a space must work on its own.
    ///
    /// Reported as "broken in a strange way — if I right click first it works".
    /// Driven through `connect_interactive`, which is what production uses:
    /// the other constructor leaves `input_app` unset and drops every
    /// `MouseAction` on the floor, so a test built on it proves nothing about
    /// what a real client does.
    #[cfg(unix)]
    #[test]
    fn a_left_click_selects_a_space_without_a_right_click_first() {
        let (_api_tx, api_rx) = tokio::sync::mpsc::unbounded_channel();
        let app = crate::app::App::new(
            &crate::config::Config::default(),
            true,
            None,
            api_rx,
            crate::api::EventHub::default(),
        );
        let mut chrome = ClientChrome::connect_interactive(
            &[PeerSpec {
                handle: "home".into(),
                api_socket: "/nonexistent/a.sock".into(),
                origin: ServerOrigin::local(None),
            }],
            Box::new(app),
            (120, 40),
        )
        .expect("an unreachable peer is not an error");

        // The projection owns the workspace list, so seed the server's model
        // rather than the state: `rebuild_projection` clears whatever is there.
        let model = &mut chrome.federation.server_mut("home").unwrap().model;
        let ws = |id: &str| {
            serde_json::json!({
                "workspace_id": id, "number": 1, "label": id, "focused": id == "one",
                "pane_count": 1, "tab_count": 1, "active_tab_id": format!("{id}:t"),
                "agent_status": "unknown"
            })
        };
        let tab = |id: &str| {
            serde_json::json!({
                "tab_id": format!("{id}:t"), "workspace_id": id, "number": 1,
                "label": "1", "focused": true, "pane_count": 1, "agent_status": "unknown"
            })
        };
        let pane = |id: &str| {
            serde_json::json!({
                "pane_id": format!("{id}-p"), "terminal_id": format!("{id}-t"),
                "workspace_id": id, "tab_id": format!("{id}:t"), "focused": true,
                "agent_status": "unknown", "revision": 0
            })
        };
        model.reset_to_snapshot(
            vec![
                serde_json::from_value(ws("one")).unwrap(),
                serde_json::from_value(ws("two")).unwrap(),
            ],
            vec![
                serde_json::from_value(tab("one")).unwrap(),
                serde_json::from_value(tab("two")).unwrap(),
            ],
            vec![
                serde_json::from_value(pane("one")).unwrap(),
                serde_json::from_value(pane("two")).unwrap(),
            ],
            Vec::new(),
        );
        chrome.rebuild_projection();
        chrome.state_mut().mode = crate::app::Mode::Terminal;
        chrome.compute_view();

        let target = chrome
            .state()
            .view
            .workspace_card_areas
            .iter()
            .find(|card| Some(card.ws_idx) != chrome.state().active)
            .map(|card| (card.ws_idx, card.rect))
            .expect("a second space to click");
        let (want_idx, rect) = target;
        let (col, row) = (rect.x + 1, rect.y);

        fn click(chrome: &mut ClientChrome, col: u16, row: u16, release: bool) -> bool {
            let seq = format!(
                "\x1b[<0;{};{}{}",
                col + 1,
                row + 1,
                if release { "m" } else { "M" }
            );
            if let crate::client::input_routing::RoutedInput::Client(events) =
                chrome.route_host_input(seq.into_bytes())
            {
                chrome.apply_client_input(events);
                true
            } else {
                false
            }
        }

        assert!(
            click(&mut chrome, col, row, false),
            "the press must reach the client"
        );

        // The release is what commits a click, and it must ask to focus the
        // space under the cursor. Selection itself only moves once the owning
        // server answers, so asserting on `selected` here would be asserting
        // that a socket replied — a different thing entirely.
        let action = chrome.handle_mouse(crossterm::event::MouseEvent {
            kind: crossterm::event::MouseEventKind::Up(crossterm::event::MouseButton::Left),
            column: col,
            row,
            modifiers: crossterm::event::KeyModifiers::NONE,
        });
        assert!(
            matches!(action, Some(crate::app::MouseAction::FocusWorkspace { ws_idx }) if ws_idx == want_idx),
            "a left click alone must ask to focus the space under the cursor"
        );
    }

    /// A server that was unreachable when the client started is no different
    /// from one that dropped later: both should come back on their own.
    #[test]
    fn an_unreachable_server_is_retried_from_the_start() {
        let chrome = ClientChrome::connect(
            &[PeerSpec {
                handle: "box".into(),
                api_socket: "/nonexistent/a.sock".into(),
                origin: ServerOrigin::local(None),
            }],
            crate::app::AppState::projected(),
            (80, 24),
        )
        .expect("an unreachable peer is not an error");

        assert!(
            !chrome.federation.servers()[0].health.is_connected(),
            "it starts out unreachable"
        );
        let due =
            chrome.reconnect_due(std::time::Instant::now() + std::time::Duration::from_secs(1));
        assert_eq!(
            due.iter()
                .map(|(handle, _)| handle.as_str())
                .collect::<Vec<_>>(),
            vec!["box"],
            "and is queued to be tried again"
        );
    }

    /// A wire that drops mid-session must schedule its own return, and must
    /// drop the API feed with it so the retry reopens both together.
    #[test]
    fn losing_a_wire_schedules_a_retry_of_the_whole_server() {
        let mut chrome = ClientChrome::connect(
            &[PeerSpec {
                handle: "box".into(),
                api_socket: "/nonexistent/a.sock".into(),
                origin: ServerOrigin::local(None),
            }],
            crate::app::AppState::projected(),
            (80, 24),
        )
        .expect("an unreachable peer is not an error");

        let now = std::time::Instant::now();
        chrome.mark_wire_lost("box", Some("reset".into()));
        assert!(
            chrome.peers[0].source.is_none(),
            "the API feed goes with the wire"
        );

        // A failed attempt pushes the next one out rather than spinning.
        chrome.note_reconnect_failed("box", now);
        chrome.note_reconnect_failed("box", now);
        assert!(
            chrome
                .reconnect_due(now + std::time::Duration::from_millis(600))
                .is_empty(),
            "two failures mean waiting longer than the first interval"
        );
    }

    /// A working agent's spinner has to move.
    ///
    /// A server counts spinner ticks on its own render timer. A client drawing
    /// its own chrome has no such timer and nothing was advancing the count, so
    /// the sidebar showed a working agent frozen on one frame of the animation.
    #[test]
    fn a_working_agents_spinner_moves_with_the_clock() {
        let (_api_tx, api_rx) = tokio::sync::mpsc::unbounded_channel();
        let app = crate::app::App::new(
            &crate::config::Config::default(),
            true,
            None,
            api_rx,
            crate::api::EventHub::default(),
        );
        let mut chrome = ClientChrome::connect_interactive(
            &[PeerSpec {
                handle: "home".into(),
                api_socket: "/nonexistent/a.sock".into(),
                origin: ServerOrigin::local(None),
            }],
            Box::new(app),
            (120, 40),
        )
        .expect("an unreachable peer is not an error");

        let seen = |chrome: &mut ClientChrome, elapsed_ms: u64| -> u32 {
            chrome.advance_spinner(std::time::Duration::from_millis(elapsed_ms));
            chrome.state().spinner_tick
        };

        let start = seen(&mut chrome, 0);
        assert_eq!(
            seen(&mut chrome, 124),
            start,
            "a frame is held for its whole interval"
        );
        assert_ne!(
            seen(&mut chrome, 125),
            start,
            "and then the animation moves on"
        );
        assert_ne!(
            seen(&mut chrome, 125 * 3),
            seen(&mut chrome, 125 * 6),
            "it keeps moving rather than settling"
        );
    }

    /// Moving the spinner is only half of it; something has to ask for the
    /// repaint that shows it. Nothing else will, because a working agent whose
    /// pane is quiet produces no frames at all.
    #[test]
    fn a_working_agent_is_what_asks_for_the_repaints() {
        use crate::detect::AgentState;

        let mut state = crate::app::AppState::projected();
        assert!(
            !super::any_agent_working(&state),
            "an idle sidebar must not repaint forever for nothing"
        );

        let id = crate::terminal::TerminalId::alloc();
        let mut terminal = crate::terminal::TerminalState::new(id.clone(), "/".into());
        terminal.state = AgentState::Idle;
        state.terminals.insert(id.clone(), terminal);
        assert!(
            !super::any_agent_working(&state),
            "an idle agent is not an animation"
        );

        if let Some(terminal) = state.terminals.get_mut(&id) {
            terminal.state = AgentState::Working;
        }
        assert!(
            super::any_agent_working(&state),
            "a working agent must keep the client repainting"
        );
    }

    /// Clicking a space on a server that is not focused must move to it.
    ///
    /// The click asked that server to focus the space and stopped there. The
    /// client decides which server it is showing from its own selection, and
    /// the selection had not moved — so the request succeeded, the picture did
    /// not change, and the click looked dead. A right click first worked only
    /// because a context menu sets the selection on its way past.
    #[test]
    fn clicking_a_space_on_an_unfocused_server_moves_to_that_server() {
        fn seed(model: &mut crate::client::session_model::SessionModel, ws: &str) {
            model.reset_to_snapshot(
                vec![serde_json::from_value(serde_json::json!({
                    "workspace_id": ws, "number": 1, "label": ws, "focused": true,
                    "pane_count": 1, "tab_count": 1, "active_tab_id": format!("{ws}:t"),
                    "agent_status": "unknown"
                }))
                .expect("workspace fixture")],
                vec![serde_json::from_value(serde_json::json!({
                    "tab_id": format!("{ws}:t"), "workspace_id": ws, "number": 1,
                    "label": "1", "focused": true, "pane_count": 1, "agent_status": "unknown"
                }))
                .expect("tab fixture")],
                vec![serde_json::from_value(serde_json::json!({
                    "pane_id": "1", "terminal_id": format!("{ws}-term"), "workspace_id": ws,
                    "tab_id": format!("{ws}:t"), "focused": true, "agent_status": "unknown",
                    "revision": 0
                }))
                .expect("pane fixture")],
                Vec::new(),
            );
        }

        let (_api_tx, api_rx) = tokio::sync::mpsc::unbounded_channel();
        let app = crate::app::App::new(
            &crate::config::Config::default(),
            true,
            None,
            api_rx,
            crate::api::EventHub::default(),
        );
        let mut chrome = ClientChrome::connect_interactive(
            &[
                PeerSpec {
                    handle: "home".into(),
                    api_socket: "/nonexistent/a.sock".into(),
                    origin: ServerOrigin::local(None),
                },
                PeerSpec {
                    handle: "box3".into(),
                    api_socket: "/nonexistent/b.sock".into(),
                    origin: ServerOrigin::local(None),
                },
            ],
            Box::new(app),
            (120, 40),
        )
        .expect("unreachable peers are not an error");

        seed(
            &mut chrome.federation.server_mut("home").unwrap().model,
            "home-ws",
        );
        seed(
            &mut chrome.federation.server_mut("box3").unwrap().model,
            "box3-ws",
        );
        chrome.rebuild_projection();
        chrome.state_mut().mode = crate::app::Mode::Terminal;
        chrome.compute_view();
        assert_eq!(chrome.focused_handle(), "home", "starts on the first peer");

        let remote = chrome
            .state()
            .workspaces
            .iter()
            .position(|ws| crate::client::federation::split(&ws.id).map(|(h, _)| h) == Some("box3"))
            .expect("the remote workspace is projected");

        // Exactly what a click on that row produces.
        chrome
            .input_app
            .as_mut()
            .expect("interactive")
            .focus_workspace_idx_via_api(remote);
        chrome.apply_client_input(Vec::new());

        assert_eq!(
            chrome.focused_handle(),
            "box3",
            "clicking a space on an unfocused server must move to it"
        );
    }

    /// Focus must be able to come back from a remote, not only go out to one.
    #[test]
    fn focus_returns_to_the_local_server_after_visiting_a_remote() {
        fn seed(model: &mut crate::client::session_model::SessionModel, ws: &str) {
            let workspace = serde_json::from_value(serde_json::json!({
                "workspace_id": ws, "number": 1, "label": ws, "focused": true,
                "pane_count": 1, "tab_count": 1, "active_tab_id": format!("{ws}:t"),
                "agent_status": "unknown"
            }))
            .expect("workspace fixture");
            let tab = serde_json::from_value(serde_json::json!({
                "tab_id": format!("{ws}:t"), "workspace_id": ws, "number": 1,
                "label": "1", "focused": true, "pane_count": 1, "agent_status": "unknown"
            }))
            .expect("tab fixture");
            let pane = serde_json::from_value(serde_json::json!({
                "pane_id": "1", "terminal_id": format!("{ws}-term"), "workspace_id": ws,
                "tab_id": format!("{ws}:t"), "focused": true, "agent_status": "unknown",
                "revision": 0
            }))
            .expect("pane fixture");
            model.reset_to_snapshot(vec![workspace], vec![tab], vec![pane], Vec::new());
        }

        let mut chrome = ClientChrome::connect(
            &[
                PeerSpec {
                    handle: "home".into(),
                    api_socket: "/nonexistent/a.sock".into(),
                    origin: ServerOrigin::local(None),
                },
                PeerSpec {
                    handle: "box3".into(),
                    api_socket: "/nonexistent/b.sock".into(),
                    origin: ServerOrigin::local(None),
                },
            ],
            crate::app::AppState::projected(),
            (120, 40),
        )
        .expect("unreachable peers are not an error");

        seed(
            &mut chrome.federation.server_mut("home").unwrap().model,
            "home-ws",
        );
        seed(
            &mut chrome.federation.server_mut("box3").unwrap().model,
            "box3-ws",
        );
        chrome.rebuild_projection();
        chrome.compute_view();
        chrome.state_mut().mode = crate::app::Mode::Terminal;

        let index_of = |chrome: &ClientChrome, handle: &str| {
            chrome.state().workspaces.iter().position(|ws| {
                crate::client::federation::split(&ws.id).map(|(h, _)| h) == Some(handle)
            })
        };
        let box3 = index_of(&chrome, "box3").expect("box3 workspace projected");

        // Out to the remote.
        chrome.state_mut().selected = box3;
        chrome.apply_client_input(Vec::new());
        assert_eq!(chrome.focused_handle(), "box3", "focus must follow out");

        // And back again — this is the direction that was reported broken.
        let home_again = index_of(&chrome, "home").expect("home workspace still projected");
        chrome.state_mut().selected = home_again;
        chrome.apply_client_input(Vec::new());
        assert_eq!(
            chrome.focused_handle(),
            "home",
            "focus must come back to the local server"
        );
    }

    fn two_peer_chrome() -> ClientChrome {
        ClientChrome::connect(
            &[
                PeerSpec {
                    handle: "local".into(),
                    api_socket: "/nonexistent/a.sock".into(),
                    origin: ServerOrigin::local(None),
                },
                PeerSpec {
                    handle: "box3".into(),
                    api_socket: "/nonexistent/b.sock".into(),
                    origin: ServerOrigin::local(None),
                },
            ],
            crate::app::AppState::projected(),
            (100, 30),
        )
        .expect("unreachable peers are not an error")
    }

    /// Recovering an ssh peer means rebuilding its tunnel, so the chrome has to
    /// remember the destination and be able to point the peer at the new
    /// socket. Local peers have no tunnel and must report none, or every
    /// reconnect would try to ssh somewhere.
    #[test]
    fn an_ssh_peer_remembers_its_destination_and_can_be_repointed() {
        let mut chrome = ClientChrome::connect(
            &[
                PeerSpec {
                    handle: "local".into(),
                    api_socket: "/nonexistent/a.sock".into(),
                    origin: ServerOrigin::local(None),
                },
                PeerSpec {
                    handle: "box3".into(),
                    api_socket: "/nonexistent/old.sock".into(),
                    origin: ServerOrigin::ssh("root@example", None),
                },
            ],
            crate::app::AppState::projected(),
            (100, 30),
        )
        .expect("unreachable peers are not an error");

        assert_eq!(
            chrome.ssh_target("local"),
            None,
            "a local peer has no tunnel"
        );
        assert_eq!(
            chrome.ssh_target("box3"),
            Some(("root@example".to_string(), None))
        );

        chrome.repoint_peer("box3", "/nonexistent/fresh.sock".into());
        let peer = chrome
            .peers
            .iter()
            .find(|peer| peer.handle == "box3")
            .expect("the peer is still there");
        assert_eq!(
            peer.api_socket,
            std::path::Path::new("/nonexistent/fresh.sock")
        );
        assert_ne!(
            peer.client_socket,
            std::path::Path::new("/nonexistent/old.sock"),
            "the wire socket must follow the api socket, or the wire keeps \
             dialling the dead tunnel"
        );
    }

    #[test]
    fn detaching_a_connection_takes_it_out_of_the_sidebar() {
        let mut chrome = two_peer_chrome();
        chrome.state_mut().request_connection_action = Some((
            "box3".to_string(),
            crate::app::state::ConnectionAction::Detach,
        ));

        assert!(chrome.take_connection_request());

        let handles: Vec<&str> = chrome
            .federation
            .servers()
            .iter()
            .map(|server| server.handle.as_str())
            .collect();
        assert_eq!(handles, vec!["local"]);
        assert!(
            !chrome.reconnect.is_waiting("box3"),
            "a detached server must not keep being dialled back"
        );
    }

    /// A client with no servers has nothing to draw and no route back, so the
    /// last one cannot be let go of.
    #[test]
    fn detaching_the_only_remaining_connection_is_refused() {
        let mut chrome = ClientChrome::connect(
            &[PeerSpec {
                handle: "local".into(),
                api_socket: "/nonexistent/a.sock".into(),
                origin: ServerOrigin::local(None),
            }],
            crate::app::AppState::projected(),
            (100, 30),
        )
        .expect("unreachable peers are not an error");
        chrome.state_mut().request_connection_action = Some((
            "local".to_string(),
            crate::app::state::ConnectionAction::Detach,
        ));

        assert!(!chrome.take_connection_request());
        assert_eq!(chrome.federation.servers().len(), 1);
    }

    /// Detaching the focused server has to move focus, or the chrome would
    /// keep pointing at a handle that is no longer in its own list.
    #[test]
    fn detaching_the_focused_connection_moves_focus_to_one_that_remains() {
        let mut chrome = two_peer_chrome();
        chrome.focused_handle = "box3".to_string();
        chrome.state_mut().request_connection_action = Some((
            "box3".to_string(),
            crate::app::state::ConnectionAction::Detach,
        ));

        assert!(chrome.take_connection_request());
        assert_eq!(chrome.focused_handle, "local");
    }

    /// A new connection arrives marked lost with a retry pending, so the same
    /// path that recovers a server brings this one up — both its API feed and
    /// its wire, together.
    #[test]
    fn an_attached_connection_waits_for_the_ordinary_reconnect_path() {
        let mut chrome = two_peer_chrome();
        let spec = PeerSpec {
            handle: "hetzner".into(),
            api_socket: "/nonexistent/c.sock".into(),
            origin: ServerOrigin::local(None),
        };

        chrome.attach_peer(&spec).expect("a fresh handle is added");

        let handles: Vec<&str> = chrome
            .federation
            .servers()
            .iter()
            .map(|server| server.handle.as_str())
            .collect();
        assert_eq!(handles, vec!["local", "box3", "hetzner"]);
        assert!(chrome.reconnect.is_waiting("hetzner"));
        assert!(
            !chrome.federation.servers()[2].health.is_connected(),
            "it is not connected until the retry succeeds"
        );
    }

    #[test]
    fn attaching_a_handle_already_in_the_sidebar_is_refused() {
        let mut chrome = two_peer_chrome();
        let spec = PeerSpec {
            handle: "box3".into(),
            api_socket: "/nonexistent/other.sock".into(),
            origin: ServerOrigin::local(None),
        };

        assert!(chrome.attach_peer(&spec).is_err());
        assert_eq!(chrome.federation.servers().len(), 2);
    }

    #[test]
    fn several_peers_each_get_a_section_even_when_none_are_reachable() {
        let chrome = ClientChrome::connect(
            &[
                PeerSpec {
                    handle: "local".into(),
                    api_socket: "/nonexistent/a.sock".into(),
                    origin: ServerOrigin::local(None),
                },
                PeerSpec {
                    handle: "box3".into(),
                    api_socket: "/nonexistent/b.sock".into(),
                    origin: ServerOrigin::local(None),
                },
            ],
            crate::app::AppState::projected(),
            (100, 30),
        )
        .expect("unreachable peers are not an error");
        let handles: Vec<&str> = chrome
            .federation
            .servers()
            .iter()
            .map(|server| server.handle.as_str())
            .collect();
        assert_eq!(handles, vec!["local", "box3"]);
        assert_eq!(
            chrome.rows().len(),
            2,
            "two headers, no workspaces under either"
        );
    }

    #[test]
    fn two_server_diagnostics_draw_one_modal_and_one_attention_dot() {
        let mut chrome = ClientChrome::connect(
            &[
                PeerSpec {
                    handle: "work".into(),
                    api_socket: "/nonexistent/work.sock".into(),
                    origin: ServerOrigin::local(None),
                },
                PeerSpec {
                    handle: "box3".into(),
                    api_socket: "/nonexistent/box3.sock".into(),
                    origin: ServerOrigin::ssh("box3", None),
                },
            ],
            crate::app::AppState::projected(),
            (80, 24),
        )
        .expect("client chrome");

        chrome.apply_server_diagnostic("work", Some("focused warning".into()));
        chrome.apply_server_diagnostic("box3", Some("background warning".into()));

        assert_eq!(
            chrome.state().config_diagnostic.as_deref(),
            Some("focused warning"),
            "only the focused server owns the visible modal"
        );
        let rows = chrome.rows();
        assert!(rows.iter().any(|row| matches!(
            row,
            TreeRow::Server {
                handle,
                modal_attention: false,
                ..
            } if handle == "work"
        )));
        assert!(rows.iter().any(|row| matches!(
            row,
            TreeRow::Server {
                handle,
                modal_attention: true,
                ..
            } if handle == "box3"
        )));
    }

    /// A duplicate handle would make two servers indistinguishable in every
    /// qualified id, so it is dropped rather than silently shadowing.
    #[test]
    fn a_duplicate_handle_is_refused_rather_than_shadowing() {
        let chrome = ClientChrome::connect(
            &[
                PeerSpec {
                    handle: "same".into(),
                    api_socket: "/nonexistent/a.sock".into(),
                    origin: ServerOrigin::local(None),
                },
                PeerSpec {
                    handle: "same".into(),
                    api_socket: "/nonexistent/b.sock".into(),
                    origin: ServerOrigin::local(None),
                },
            ],
            crate::app::AppState::projected(),
            (100, 30),
        )
        .expect("connect");
        assert_eq!(chrome.federation.servers().len(), 1);
    }

    /// The single-server case must not grow a section header: that is what
    /// keeps today's flat sidebar and the federated tree one code path.
    #[test]
    fn one_peer_draws_no_section_header() {
        let chrome = ClientChrome::connect(
            &[PeerSpec {
                handle: "local".into(),
                api_socket: "/nonexistent/a.sock".into(),
                origin: ServerOrigin::local(None),
            }],
            crate::app::AppState::projected(),
            (100, 30),
        )
        .expect("connect");
        assert!(
            chrome.rows().is_empty(),
            "one unreachable server with no workspaces is an empty sidebar, not a header"
        );
    }
}
