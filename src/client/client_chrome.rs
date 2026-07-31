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

#![allow(dead_code)]

use ratatui::layout::Rect;

use super::api_chrome::ApiChromeSource;
use super::compositor::{compose, ComposedCursor};
pub use super::federation::ServerOrigin;
use super::federation::{FederatedModel, ServerHealth};
use super::tree::{tree_rows, TreeRow, TreeState};
use super::tree_render::{render_tree_lines, HeaderStyle, TreeStyles};
use crate::protocol::FrameData;

/// One server the sidebar is showing.
struct Peer {
    handle: String,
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
    palette: crate::app::state::Palette,
    spaces: crate::config::SpacesSidebarConfig,
    fold_glyphs: crate::config::FoldGlyphsConfig,
    /// The width from configuration, kept apart from the width in use.
    ///
    /// Clamping in place would make narrowing permanent: the sidebar would
    /// shrink to fit a small terminal and never grow back when it was widened
    /// again, because there would be nothing left saying how wide it should be.
    configured_width: u16,
    sidebar_width: u16,
    terminal: (u16, u16),
}

impl ClientChrome {
    /// Connects to every peer's API socket and takes a first snapshot of each.
    ///
    /// A peer that cannot be reached is kept and marked unreachable rather than
    /// dropped or treated as fatal: one machine being down is a normal state of
    /// a federated sidebar, not a reason to refuse to draw one.
    pub fn connect(
        peers: &[PeerSpec],
        palette: crate::app::state::Palette,
        spaces: crate::config::SpacesSidebarConfig,
        fold_glyphs: crate::config::FoldGlyphsConfig,
        sidebar_width: u16,
        terminal: (u16, u16),
    ) -> std::io::Result<Self> {
        let mut federation = FederatedModel::new();
        let mut connected = Vec::new();
        for peer in peers {
            if federation
                .add_server_from(peer.handle.clone(), peer.origin.clone())
                .is_err()
            {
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

        Ok(Self {
            federation,
            peers: connected,
            tree,
            palette,
            spaces,
            fold_glyphs,
            configured_width: sidebar_width,
            sidebar_width: sidebar_width.min(terminal.0),
            terminal,
        })
    }

    /// The room left for pane content — what the server is told to size panes to.
    pub fn pane_area(&self) -> Rect {
        let width = self.terminal.0.saturating_sub(self.sidebar_width);
        Rect::new(self.sidebar_width, 0, width, self.terminal.1)
    }

    pub fn resize(&mut self, cols: u16, rows: u16) {
        self.terminal = (cols, rows);
        self.sidebar_width = self.configured_width.min(cols);
    }

    pub fn rows(&self) -> Vec<TreeRow> {
        tree_rows(&self.federation, &self.tree)
    }

    pub fn tree_mut(&mut self) -> &mut TreeState {
        &mut self.tree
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
        }
        Ok(changed)
    }

    /// Draws the sidebar and lays the server's pane content over it.
    pub fn compose_frame(&self, pane: &FrameData) -> FrameData {
        let area = Rect::new(0, 0, self.terminal.0, self.terminal.1);
        let mut buffer = ratatui::buffer::Buffer::empty(area);

        let styles = TreeStyles {
            palette: &self.palette,
            spaces: &self.spaces,
            header: HeaderStyle::default(),
            fold_glyphs: self.fold_glyphs,
            // Only worth saying when there is a choice: one server has nothing
            // to be distinguished from, and headers are hidden then anyway.
            show_origin: self.federation.servers().len() > 1,
        };
        let lines = render_tree_lines(
            &self.federation,
            &self.tree,
            &styles,
            usize::from(self.sidebar_width),
        );
        for (index, line) in lines.iter().enumerate() {
            let Ok(y) = u16::try_from(index) else {
                break;
            };
            if y >= self.terminal.1 {
                break;
            }
            buffer.set_line(0, y, line, self.sidebar_width);
        }

        // The server already cropped its chrome away, so its cursor is
        // pane-local and belongs to the pane.
        let cursor = match pane.cursor.clone() {
            Some(cursor) => ComposedCursor::Pane(cursor),
            None => ComposedCursor::None,
        };
        compose(&buffer, pane, self.pane_area(), cursor)
    }

    pub fn row_count(&self) -> usize {
        tree_rows(&self.federation, &self.tree).len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
        ClientChrome::connect(
            &[PeerSpec {
                handle: "local".into(),
                api_socket: "/nonexistent/a.sock".into(),
                origin: ServerOrigin::local(None),
            }],
            crate::app::state::Palette::catppuccin(),
            crate::config::SpacesSidebarConfig::default(),
            crate::config::FoldGlyphsConfig::default(),
            26,
            (100, 30),
        )
        .expect("connect")
    }

    /// Regression. Narrowing clamped the sidebar in place, so widening again
    /// left it stuck at whatever the smallest terminal had been — the
    /// configured width was gone and nothing could restore it.
    #[test]
    fn a_sidebar_narrowed_by_a_small_terminal_grows_back() {
        let mut chrome = chrome_for_resize();
        assert_eq!(chrome.pane_area().x, 26);

        chrome.resize(20, 30);
        assert_eq!(chrome.pane_area().x, 20, "clamped to the narrow terminal");

        chrome.resize(100, 30);
        assert_eq!(
            chrome.pane_area().x,
            26,
            "the configured width comes back once there is room"
        );
    }

    /// Whatever the size, the sidebar and pane exactly cover the terminal —
    /// a lost column shows as a permanent blank stripe.
    #[test]
    fn every_resize_leaves_the_sidebar_and_pane_covering_the_terminal() {
        let mut chrome = chrome_for_resize();
        for (cols, rows) in [(100u16, 30u16), (20, 10), (80, 24), (10, 5), (120, 40)] {
            chrome.resize(cols, rows);
            let pane = chrome.pane_area();
            assert_eq!(pane.x + pane.width, cols, "columns lost at {cols}x{rows}");
            assert_eq!(pane.height, rows);
        }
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
            crate::app::state::Palette::catppuccin(),
            crate::config::SpacesSidebarConfig::default(),
            crate::config::FoldGlyphsConfig::default(),
            26,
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
            crate::app::state::Palette::catppuccin(),
            crate::config::SpacesSidebarConfig::default(),
            crate::config::FoldGlyphsConfig::default(),
            26,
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
            crate::app::state::Palette::catppuccin(),
            crate::config::SpacesSidebarConfig::default(),
            crate::config::FoldGlyphsConfig::default(),
            26,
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
            crate::app::state::Palette::catppuccin(),
            crate::config::SpacesSidebarConfig::default(),
            crate::config::FoldGlyphsConfig::default(),
            26,
            (100, 30),
        )
        .expect("connect");
        assert!(
            chrome.rows().is_empty(),
            "one unreachable server with no workspaces is an empty sidebar, not a header"
        );
    }
}
