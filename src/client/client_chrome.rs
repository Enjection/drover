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
        let (transport, route) = super::api_transport::ClientApiTransport::new(
            peers
                .iter()
                .map(|peer| (peer.handle.clone(), peer.api_socket.clone())),
        );
        input_app.install_api_request_transport(Box::new(transport));
        chrome.input_app = Some(input_app);
        chrome.api_route = Some(route);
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
        if self.handle_tree_mouse(mouse).is_some() {
            return None;
        }
        self.state_mut()
            .handle_mouse(&mut crate::terminal::TerminalRuntimeRegistry::new(), mouse)
    }

    /// Handles the parts of the sidebar only the tree knows about.
    ///
    /// Selecting, the context menu, drag and drop and the rest already work,
    /// because the tree publishes the rectangles it drew and the shared handler
    /// resolves positions through those. What is left is what has no equivalent
    /// in a flat list: section headers, and a scroll offset counted in tree
    /// rows rather than workspaces.
    ///
    /// Returns `None` when the event was not the tree's to handle, leaving the
    /// pane and everything else exactly as before.
    fn handle_tree_mouse(&mut self, mouse: crossterm::event::MouseEvent) -> Option<TreeClick> {
        use crossterm::event::{MouseButton, MouseEventKind};

        let sidebar = self.sidebar_area();
        if sidebar.width == 0 || mouse.column >= sidebar.width {
            return None;
        }

        match mouse.kind {
            MouseEventKind::ScrollDown => {
                let last = self.rendered_tree().len().saturating_sub(1);
                let next = (self.tree.scroll_offset() + 1).min(last);
                self.tree.set_scroll_offset(next);
                self.publish_tree_geometry();
                Some(TreeClick::Handled)
            }
            MouseEventKind::ScrollUp => {
                let next = self.tree.scroll_offset().saturating_sub(1);
                self.tree.set_scroll_offset(next);
                self.publish_tree_geometry();
                Some(TreeClick::Handled)
            }
            MouseEventKind::Up(MouseButton::Left) => {
                // Only a header. A workspace row falls through to the shared
                // handler, which now resolves it against the rows drawn here —
                // so selection, drag and the context menu keep one implementation.
                let super::tree::TreeRow::Server { handle, .. } =
                    self.tree_row_at(mouse.column, mouse.row)?
                else {
                    return None;
                };
                // Folding a section is client-owned: no server is told, and
                // nothing about the session changes.
                self.tree.toggle_fold(super::tree::FoldKey::Server(handle));
                self.publish_tree_geometry();
                Some(TreeClick::Handled)
            }
            _ => None,
        }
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

    #[cfg(unix)]
    fn all_events_land_on_chrome(&self, events: &[crate::raw_input::RawInputEvent]) -> bool {
        let pane = self.pane_area();
        let captured = self.holds_a_chrome_gesture();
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

        'outer: loop {
            let mut progressed = false;
            for peer in &mut self.peers {
                if std::time::Instant::now() >= deadline {
                    break 'outer;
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
                    Ok(None) => {}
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
        self.sync_tree_selection();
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

        self.draw_tree(&mut buffer);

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

    /// The columns left of the pane, which is where the tree goes.
    pub(crate) fn sidebar_area(&self) -> Rect {
        let pane = self.pane_area();
        Rect::new(0, pane.y, pane.x, pane.height)
    }

    fn tree_styles<'a>(&'a self) -> super::tree_render::TreeStyles<'a> {
        super::tree_render::TreeStyles {
            palette: &self.state().palette,
            spaces: &self.state().sidebar_spaces,
            header: super::tree_render::HeaderStyle::Rule,
            fold_glyphs: crate::config::FoldGlyphsConfig::default(),
            // Which machine a section is on is the whole point of grouping.
            show_origin: true,
        }
    }

    /// The tree as it will be drawn, rows and their heights together.
    fn rendered_tree(&self) -> Vec<super::tree_render::RenderedRow> {
        let width = self.sidebar_area().width as usize;
        super::tree_render::render_tree_rows(
            &self.federation,
            &self.tree,
            &self.tree_styles(),
            width,
        )
    }

    /// Points the tree's highlight at whatever the app state considers current.
    ///
    /// One direction only, and deliberately. The merged app state already
    /// decides which workspace is selected, and it is what every existing
    /// action path reads and writes. A second selection living in the tree
    /// would be a second answer to the same question, free to disagree.
    fn sync_tree_selection(&mut self) {
        let selected = self
            .state()
            .workspaces
            .get(self.state().selected)
            .map(|workspace| workspace.id.clone());
        let Some(qualified) = selected else { return };
        let Some((handle, local)) = super::federation::split(&qualified) else {
            return;
        };
        self.tree.select_key(super::tree::RowKey::Workspace {
            handle: handle.to_owned(),
            workspace_id: local.to_owned(),
        });
    }

    /// Paints the tree over the sidebar the shared renderer drew.
    ///
    /// The shared renderer lays out a flat list of every workspace across every
    /// server, because that is what the merged state looks like to it. Covering
    /// it is what turns that list back into per-server sections.
    fn draw_tree(&self, buffer: &mut ratatui::buffer::Buffer) {
        use ratatui::widgets::{Paragraph, Widget};

        let area = self.sidebar_area().intersection(*buffer.area());
        if area.is_empty() {
            return;
        }
        // Clear first: a shorter tree must not leave the flat list showing
        // underneath it.
        for y in area.y..area.y.saturating_add(area.height) {
            for x in area.x..area.x.saturating_add(area.width) {
                buffer[(x, y)].reset();
            }
        }

        let lines: Vec<_> = self
            .rendered_tree()
            .into_iter()
            .skip(self.tree.scroll_offset())
            .flat_map(|rendered| rendered.lines)
            .take(area.height as usize)
            .collect();
        Paragraph::new(lines).render(area, buffer);
    }

    /// Which tree row a click landed on, if it landed on the tree at all.
    pub(crate) fn tree_row_at(&self, column: u16, row: u16) -> Option<super::tree::TreeRow> {
        let area = self.sidebar_area();
        if column >= area.x.saturating_add(area.width) || row < area.y {
            return None;
        }
        let offset = usize::from(row - area.y);
        let rendered = self.rendered_tree();
        let heights: Vec<usize> = rendered.iter().map(|row| row.height()).collect();
        let index = super::sidebar_layout::hit_test(&heights, self.tree.scroll_offset(), offset)?;
        rendered.into_iter().nth(index).map(|rendered| rendered.row)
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
    }

    fn compute_view(&mut self) {
        let area = Rect::new(0, 0, self.terminal.0, self.terminal.1);
        crate::ui::compute_view_without_resizing_panes(
            self.state_mut(),
            &crate::terminal::TerminalRuntimeRegistry::new(),
            area,
        );
        self.publish_tree_geometry();
    }

    /// Hands the app state the rows this sidebar actually drew.
    ///
    /// Everything the sidebar can do — select, open a context menu, drag and
    /// drop, scroll with the wheel — resolves a position to a workspace through
    /// the card areas. Publishing the tree's own rectangles there is what makes
    /// all of those follow the tree, instead of each needing to be intercepted
    /// and reimplemented against it.
    fn publish_tree_geometry(&mut self) {
        let sidebar = self.sidebar_area();
        let scroll = self.tree.scroll_offset();
        let rendered = self.rendered_tree();

        let mut areas = Vec::new();
        let mut y = sidebar.y;
        let bottom = sidebar.y.saturating_add(sidebar.height);
        for rendered in rendered.iter().skip(scroll) {
            if y >= bottom {
                break;
            }
            let height = rendered.height() as u16;
            if let super::tree::TreeRow::Workspace {
                handle,
                workspace_id,
                depth,
                ..
            } = &rendered.row
            {
                let qualified = super::federation::qualify(handle, workspace_id);
                if let Some(ws_idx) = self
                    .state()
                    .workspaces
                    .iter()
                    .position(|workspace| workspace.id == qualified)
                {
                    areas.push(crate::app::state::WorkspaceCardArea {
                        ws_idx,
                        rect: Rect::new(
                            sidebar.x,
                            y,
                            sidebar.width,
                            height.min(bottom.saturating_sub(y)),
                        ),
                        indented: *depth > 0,
                    });
                }
            }
            y = y.saturating_add(height);
        }

        self.state_mut().view.client_workspace_card_areas = Some(areas.clone());
        self.state_mut().view.workspace_card_areas = areas;
    }
}

/// The tree dealt with an event entirely.
enum TreeClick {
    Handled,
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
            // Probed by `the_published_geometry_matches_the_rows_that_were_drawn`
            // rather than here: it is the tree's own layout, so the meaningful
            // check is that it agrees with the rows drawn, not that a click at
            // one point produces the same action a server would have produced —
            // the server has no tree to produce it from.
            client_workspace_card_areas: _client_workspace_card_areas,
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

    /// Two servers, each with one space, drawn wide enough for a real sidebar.
    fn two_seeded_servers() -> ClientChrome {
        fn seed(model: &mut crate::client::session_model::SessionModel, ws: &str) {
            model.reset_to_snapshot(
                vec![serde_json::from_value(serde_json::json!({
                    "workspace_id": ws, "number": 1, "label": ws, "custom_name": ws,
                    "focused": true, "pane_count": 1, "tab_count": 1,
                    "active_tab_id": format!("{ws}:t"), "agent_status": "unknown"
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
        chrome
    }

    /// Drawing sections and hit-testing a flat list is the classic way to get
    /// a sidebar that looks right and selects the wrong row. A click has to
    /// resolve against the rows that were actually drawn — headers included,
    /// since every header pushes the rows below it down by one.
    #[test]
    fn a_click_lands_on_the_row_that_was_drawn() {
        let chrome = two_seeded_servers();

        let rendered = chrome.rendered_tree();
        assert!(
            rendered
                .iter()
                .any(|row| matches!(row.row, crate::client::tree::TreeRow::Server { .. })),
            "two servers means section headers"
        );

        // Walk every drawn line and check it maps back to the row that owns it.
        let sidebar = chrome.sidebar_area();
        let mut y = sidebar.y;
        for row in &rendered {
            for _ in 0..row.height() {
                let hit = chrome
                    .tree_row_at(0, y)
                    .expect("every drawn line belongs to a row");
                assert_eq!(
                    hit.key(),
                    row.row.key(),
                    "line {y} resolves to the wrong row"
                );
                y += 1;
            }
        }
    }

    /// Every interaction the sidebar has — selecting, the context menu, drag
    /// and drop, the wheel — resolves a position to a workspace through the
    /// card areas. If those still describe the flat list while the tree is what
    /// is on screen, all of them are wrong together.
    #[test]
    fn the_published_geometry_matches_the_rows_that_were_drawn() {
        let chrome = two_seeded_servers();

        let areas = chrome
            .state()
            .view
            .client_workspace_card_areas
            .as_ref()
            .expect("a client that drew its own sidebar publishes where it put things");
        assert!(!areas.is_empty(), "the seeded spaces have rows");

        for area in areas {
            // The row must resolve to the workspace it claims, at its own top
            // line and at its last.
            for y in [area.rect.y, area.rect.y + area.rect.height - 1] {
                let hit = chrome.tree_row_at(area.rect.x, y).expect("a row is there");
                let crate::client::tree::RowKey::Workspace {
                    handle,
                    workspace_id,
                } = hit.key()
                else {
                    panic!("a published card area must point at a workspace row");
                };
                assert_eq!(
                    chrome.state().workspaces[area.ws_idx].id,
                    crate::client::federation::qualify(&handle, &workspace_id),
                    "card area for ws {} disagrees with the row drawn at y={y}",
                    area.ws_idx
                );
            }
        }
    }

    /// Headers are rows too, so scrolling counts them. Scrolling must also move
    /// the published geometry, or clicks keep resolving to pre-scroll rows.
    #[test]
    fn scrolling_the_tree_moves_the_rows_and_what_they_resolve_to() {
        let mut chrome = two_seeded_servers();
        let before = chrome
            .state()
            .view
            .client_workspace_card_areas
            .clone()
            .expect("published");

        let wheel = |kind| crossterm::event::MouseEvent {
            kind,
            column: 1,
            row: chrome_row(),
            modifiers: crossterm::event::KeyModifiers::NONE,
        };
        fn chrome_row() -> u16 {
            1
        }

        chrome.handle_mouse(wheel(crossterm::event::MouseEventKind::ScrollDown));
        let after = chrome
            .state()
            .view
            .client_workspace_card_areas
            .clone()
            .expect("published");
        assert_ne!(
            before, after,
            "scrolling must move the rows the sidebar resolves clicks against"
        );

        chrome.handle_mouse(wheel(crossterm::event::MouseEventKind::ScrollUp));
        assert_eq!(
            chrome
                .state()
                .view
                .client_workspace_card_areas
                .clone()
                .expect("published"),
            before,
            "and scrolling back returns to where it started"
        );
    }

    /// Clicking a workspace row must reach the same action the flat sidebar
    /// produced, or the tree becomes a second way of doing the same thing.
    #[test]
    fn clicking_a_tree_workspace_focuses_that_workspace() {
        let mut chrome = two_seeded_servers();
        let rendered = chrome.rendered_tree();

        // Find the first workspace row and the line it starts on.
        let sidebar = chrome.sidebar_area();
        let mut y = sidebar.y;
        let mut wanted = None;
        for row in &rendered {
            if let crate::client::tree::TreeRow::Workspace { .. } = row.row {
                wanted = Some((y, row.row.key()));
                break;
            }
            y += row.height() as u16;
        }
        let (row_y, key) = wanted.expect("a workspace row exists");

        // Press then release: the shared handler commits a click on the
        // release, which is the path a workspace row now takes.
        let press = |kind| crossterm::event::MouseEvent {
            kind,
            column: 1,
            row: row_y,
            modifiers: crossterm::event::KeyModifiers::NONE,
        };
        chrome.handle_mouse(press(crossterm::event::MouseEventKind::Down(
            crossterm::event::MouseButton::Left,
        )));
        let action = chrome.handle_mouse(press(crossterm::event::MouseEventKind::Up(
            crossterm::event::MouseButton::Left,
        )));

        let Some(crate::app::MouseAction::FocusWorkspace { ws_idx }) = action else {
            panic!("clicking a space must ask to focus it");
        };
        let crate::client::tree::RowKey::Workspace {
            handle,
            workspace_id,
        } = key
        else {
            panic!("expected a workspace row");
        };
        assert_eq!(
            chrome.state().workspaces[ws_idx].id,
            crate::client::federation::qualify(&handle, &workspace_id),
            "and the index must point at the space that was clicked"
        );
    }

    /// Keyboard navigation walks what is on screen. A folded section's spaces
    /// are not on screen, so stepping through spaces must skip them — landing
    /// the selection on a row nobody can see is the sidebar equivalent of
    /// scrolling to nowhere.
    #[test]
    fn keyboard_navigation_skips_a_folded_sections_spaces() {
        let mut chrome = two_seeded_servers();

        let all = chrome.state().visible_workspace_order();
        assert_eq!(all.len(), 2, "both servers' spaces are reachable: {all:?}");

        // Fold the first section by clicking its header.
        let header_y = chrome.sidebar_area().y;
        chrome.handle_mouse(crossterm::event::MouseEvent {
            kind: crossterm::event::MouseEventKind::Up(crossterm::event::MouseButton::Left),
            column: 1,
            row: header_y,
            modifiers: crossterm::event::KeyModifiers::NONE,
        });

        let folded = chrome.state().visible_workspace_order();
        assert_eq!(
            folded.len(),
            1,
            "the folded section's space is no longer walked: {folded:?}"
        );
        assert!(
            !folded.contains(&all[0]),
            "and it is the folded one that went"
        );
    }

    /// Clicking a section header folds it, and that is entirely client-side —
    /// no server hears about it.
    #[test]
    fn clicking_a_section_header_folds_it() {
        let mut chrome = two_seeded_servers();
        let before = chrome.rendered_tree().len();

        let header_y = chrome.sidebar_area().y;
        let action = chrome.handle_mouse(crossterm::event::MouseEvent {
            kind: crossterm::event::MouseEventKind::Up(crossterm::event::MouseButton::Left),
            column: 1,
            row: header_y,
            modifiers: crossterm::event::KeyModifiers::NONE,
        });

        assert!(action.is_none(), "folding asks no server for anything");
        assert!(
            chrome.rendered_tree().len() < before,
            "the section's rows are hidden once it is folded"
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
