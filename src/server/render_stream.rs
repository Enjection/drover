//! Virtual rendering helpers for headless client frame streaming.

use ratatui::backend::{Backend, ClearType, TestBackend, WindowSize};
use ratatui::layout::{Position, Rect, Size};

use crate::app::state::AppState;
use crate::app::Mode;
use crate::protocol::render_ansi::{BlitEncoder, EncodedBlit};
use crate::protocol::{CursorState, FrameData, RenderEncoding, ServerMessage, TerminalFrame};
use crate::terminal::TerminalRuntimeRegistry;

/// Per-client render baseline for the negotiated render encoding.
pub(crate) enum ClientRenderState {
    /// Semantic clients compare full frame data and skip identical frames.
    Semantic { last_frame: Option<FrameData> },
    /// Delta clients keep the same baseline but are sent only what changed.
    SemanticDelta {
        last_frame: Option<FrameData>,
        /// Input arrived and has not been answered yet.
        ///
        /// Kept apart from the baseline on purpose. A semantic client has only
        /// one lever — forget the last frame — so "answer this keypress" and
        /// "send the whole grid" are the same action for it. Here they are not,
        /// and conflating them makes a held key repaint the screen per repeat.
        owed_after_input: bool,
    },
    /// Terminal-ANSI clients keep a terminal diff encoder and sequence number.
    TerminalAnsi {
        blit_encoder: BlitEncoder,
        seq: u64,
        repaint_pending: bool,
    },
}

impl ClientRenderState {
    pub(crate) fn new(render_encoding: RenderEncoding) -> Self {
        match render_encoding {
            RenderEncoding::SemanticFrame => Self::Semantic { last_frame: None },
            RenderEncoding::SemanticDelta => Self::SemanticDelta {
                last_frame: None,
                owed_after_input: false,
            },
            RenderEncoding::TerminalAnsi => Self::TerminalAnsi {
                blit_encoder: BlitEncoder::new(),
                seq: 0,
                repaint_pending: false,
            },
        }
    }

    pub(crate) fn reset_baseline(&mut self) {
        match self {
            Self::Semantic { last_frame } => *last_frame = None,
            Self::SemanticDelta {
                last_frame,
                owed_after_input,
            } => {
                *last_frame = None;
                *owed_after_input = false;
            }
            Self::TerminalAnsi {
                blit_encoder,
                repaint_pending,
                ..
            } => {
                *blit_encoder = BlitEncoder::new();
                *repaint_pending = false;
            }
        }
    }

    pub(crate) fn request_repaint(&mut self) {
        match self {
            Self::Semantic { last_frame } | Self::SemanticDelta { last_frame, .. } => {
                *last_frame = None
            }
            Self::TerminalAnsi {
                repaint_pending, ..
            } => *repaint_pending = true,
        }
    }

    pub(crate) fn reset_semantic_input_baseline(&mut self) {
        match self {
            Self::Semantic { last_frame } => *last_frame = None,
            // The baseline stays. Only the obligation to answer is recorded,
            // so the answer costs a delta rather than a redraw.
            Self::SemanticDelta {
                owed_after_input, ..
            } => *owed_after_input = true,
            Self::TerminalAnsi { .. } => {}
        }
    }

    pub(crate) fn prepare_frame(&mut self, frame: FrameData) -> Option<PreparedRender> {
        match self {
            Self::Semantic { last_frame } => {
                if last_frame.as_ref() == Some(&frame) {
                    crate::render_prof::event("prepare_frame.semantic.skip_current");
                    return None;
                }
                crate::render_prof::event("prepare_frame.semantic.changed");
                Some(PreparedRender::Semantic {
                    message: ServerMessage::Frame(frame),
                })
            }
            Self::SemanticDelta {
                last_frame,
                owed_after_input,
            } => {
                if !*owed_after_input && last_frame.as_ref() == Some(&frame) {
                    crate::render_prof::event("prepare_frame.delta.skip_current");
                    return None;
                }
                // No baseline, a resize, or a frame that changed so completely
                // that describing it costs more than sending it: all of them
                // fall back to the frame itself, which is always correct.
                let delta = last_frame
                    .as_ref()
                    .and_then(|previous| crate::protocol::frame_delta::diff(previous, &frame))
                    .filter(crate::protocol::FrameDelta::is_cheaper_than_full);
                match delta {
                    Some(delta) => {
                        crate::render_prof::event("prepare_frame.delta.changed");
                        crate::render_prof::counter(
                            "prepare_frame.delta.cells",
                            delta.cells.len() as u64,
                        );
                        Some(PreparedRender::SemanticDelta {
                            message: ServerMessage::FrameDelta(delta),
                            frame,
                        })
                    }
                    None => {
                        crate::render_prof::event("prepare_frame.delta.full");
                        Some(PreparedRender::Semantic {
                            message: ServerMessage::Frame(frame),
                        })
                    }
                }
            }
            Self::TerminalAnsi {
                blit_encoder,
                seq,
                repaint_pending,
            } => {
                if !*repaint_pending && blit_encoder.is_current(&frame) {
                    crate::render_prof::event("prepare_frame.ansi.skip_current");
                    return None;
                }
                let mut encoded = blit_encoder.encode(&frame, *repaint_pending);
                crate::render_prof::event("prepare_frame.ansi.changed");
                crate::render_prof::counter("prepare_frame.ansi.bytes", encoded.bytes.len() as u64);
                if encoded.full {
                    crate::render_prof::event("prepare_frame.ansi.full");
                } else {
                    crate::render_prof::event("prepare_frame.ansi.partial");
                }
                insert_graphics_before_sync_end(&mut encoded.bytes, &frame.graphics);
                crate::render_prof::counter(
                    "prepare_frame.graphics.bytes",
                    frame.graphics.len() as u64,
                );
                Some(PreparedRender::TerminalAnsi {
                    message: ServerMessage::Terminal(TerminalFrame {
                        seq: *seq + 1,
                        width: frame.width,
                        height: frame.height,
                        full: encoded.full,
                        bytes: encoded.bytes.clone(),
                    }),
                    frame,
                    encoded: Some(encoded),
                })
            }
        }
    }

    pub(crate) fn last_frame(&self) -> Option<&FrameData> {
        match self {
            Self::Semantic { last_frame } | Self::SemanticDelta { last_frame, .. } => {
                last_frame.as_ref()
            }
            Self::TerminalAnsi { blit_encoder, .. } => blit_encoder.last_frame(),
        }
    }

    pub(crate) fn commit_sent_frame(&mut self, prepared: PreparedRender) {
        match (self, prepared) {
            (
                Self::Semantic { last_frame },
                PreparedRender::Semantic {
                    message: ServerMessage::Frame(frame),
                },
            ) => *last_frame = Some(frame),
            // Either shape discharges the obligation: what input is owed is an
            // answer, not a particular encoding of one.
            (
                Self::SemanticDelta {
                    last_frame,
                    owed_after_input,
                },
                PreparedRender::Semantic {
                    message: ServerMessage::Frame(frame),
                }
                | PreparedRender::SemanticDelta { frame, .. },
            ) => {
                *last_frame = Some(frame);
                *owed_after_input = false;
            }
            (
                Self::TerminalAnsi {
                    blit_encoder,
                    seq,
                    repaint_pending,
                },
                PreparedRender::TerminalAnsi {
                    frame,
                    encoded: Some(encoded),
                    ..
                },
            ) => {
                blit_encoder.commit(frame, encoded);
                *seq += 1;
                *repaint_pending = false;
            }
            _ => {}
        }
    }

    #[cfg(test)]
    pub(crate) fn terminal_seq(&self) -> Option<u64> {
        match self {
            Self::Semantic { .. } | Self::SemanticDelta { .. } => None,
            Self::TerminalAnsi { seq, .. } => Some(*seq),
        }
    }
}

fn insert_graphics_before_sync_end(encoded: &mut Vec<u8>, graphics: &[u8]) {
    if graphics.is_empty() {
        return;
    }

    if let Some(sync_end) = crate::protocol::render_ansi::final_sync_output_end(encoded) {
        encoded.splice(sync_end..sync_end, graphics.iter().copied());
    } else {
        encoded.extend_from_slice(graphics);
    }
}

/// A prepared client render message plus any baseline state needed after send.
pub(crate) enum PreparedRender {
    Semantic {
        message: ServerMessage,
    },
    /// A delta plus the frame it produces, because the baseline only advances
    /// once the delta is actually on its way — a dropped delta must leave the
    /// client and server describing the same frame.
    SemanticDelta {
        message: ServerMessage,
        frame: FrameData,
    },
    TerminalAnsi {
        message: ServerMessage,
        frame: FrameData,
        encoded: Option<EncodedBlit>,
    },
}

impl PreparedRender {
    pub(crate) fn message(&self) -> &ServerMessage {
        match self {
            Self::Semantic { message }
            | Self::SemanticDelta { message, .. }
            | Self::TerminalAnsi { message, .. } => message,
        }
    }

    pub(crate) fn into_frame(self) -> Option<FrameData> {
        match self {
            Self::Semantic {
                message: ServerMessage::Frame(frame),
            } => Some(frame),
            Self::SemanticDelta { frame, .. } | Self::TerminalAnsi { frame, .. } => Some(frame),
            _ => None,
        }
    }
}

struct CursorTrackingBackend {
    inner: TestBackend,
    rendered_cursor: Option<Position>,
}

impl CursorTrackingBackend {
    fn new(width: u16, height: u16) -> Self {
        Self {
            inner: TestBackend::new(width, height),
            rendered_cursor: None,
        }
    }

    fn buffer(&self) -> &ratatui::buffer::Buffer {
        self.inner.buffer()
    }

    fn rendered_cursor(&self) -> Option<CursorState> {
        self.rendered_cursor.map(|pos| CursorState {
            x: pos.x,
            y: pos.y,
            visible: true,
            shape: 0,
        })
    }
}

impl Backend for CursorTrackingBackend {
    type Error = std::convert::Infallible;

    fn draw<'a, I>(&mut self, content: I) -> Result<(), Self::Error>
    where
        I: Iterator<Item = (u16, u16, &'a ratatui::buffer::Cell)>,
    {
        self.inner.draw(content)
    }

    fn append_lines(&mut self, n: u16) -> Result<(), Self::Error> {
        self.inner.append_lines(n)
    }

    fn hide_cursor(&mut self) -> Result<(), Self::Error> {
        self.inner.hide_cursor()?;
        self.rendered_cursor = None;
        Ok(())
    }

    fn show_cursor(&mut self) -> Result<(), Self::Error> {
        self.inner.show_cursor()
    }

    fn get_cursor_position(&mut self) -> Result<Position, Self::Error> {
        self.inner.get_cursor_position()
    }

    fn set_cursor_position<P: Into<Position>>(&mut self, position: P) -> Result<(), Self::Error> {
        let position = position.into();
        self.inner.set_cursor_position(position)?;
        self.rendered_cursor = Some(position);
        Ok(())
    }

    fn clear(&mut self) -> Result<(), Self::Error> {
        self.inner.clear()
    }

    fn clear_region(&mut self, clear_type: ClearType) -> Result<(), Self::Error> {
        self.inner.clear_region(clear_type)
    }

    fn size(&self) -> Result<Size, Self::Error> {
        self.inner.size()
    }

    fn window_size(&mut self) -> Result<WindowSize, Self::Error> {
        self.inner.window_size()
    }

    fn flush(&mut self) -> Result<(), Self::Error> {
        self.inner.flush()
    }
}

/// Renders the AppState to an in-memory ratatui Buffer.
///
/// This produces the same output as the monolithic binary's terminal draw,
/// but writes to a `Buffer` instead of stdout. Cursor visibility is captured
/// from explicit frame cursor intent rather than incidental backend state.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn render_virtual(
    app_state: &mut AppState,
    area: Rect,
    resize_panes: bool,
) -> (ratatui::buffer::Buffer, Option<CursorState>) {
    let terminal_runtimes = TerminalRuntimeRegistry::new();
    render_virtual_with_runtime_registry(
        app_state,
        &terminal_runtimes,
        area,
        resize_panes,
        crate::kitty_graphics::HostCellSize::default(),
    )
}

pub(crate) fn render_virtual_with_runtime_registry(
    app_state: &mut AppState,
    terminal_runtimes: &TerminalRuntimeRegistry,
    area: Rect,
    resize_panes: bool,
    cell_size: crate::kitty_graphics::HostCellSize,
) -> (ratatui::buffer::Buffer, Option<CursorState>) {
    let popup_visible = app_state.popup_pane.is_some();
    let pre_compute_suppresses_focused_terminal_cursor =
        !popup_visible && focused_terminal_suppresses_host_cursor(app_state, terminal_runtimes);
    if resize_panes {
        // Only the foreground client's frame counts as a redraw: it is the one
        // that carries the pane resize, and it is the rate a divider drag is
        // paced against.
        app_state.render_seq = app_state.render_seq.wrapping_add(1);
        crate::ui::compute_view_with_cell_size(app_state, terminal_runtimes, area, cell_size);
    } else {
        crate::ui::compute_view_without_resizing_panes(app_state, terminal_runtimes, area);
    }
    let suppress_focused_terminal_cursor = pre_compute_suppresses_focused_terminal_cursor
        || (!popup_visible
            && focused_terminal_suppresses_host_cursor(app_state, terminal_runtimes));

    let backend = CursorTrackingBackend::new(area.width, area.height);
    let mut terminal = ratatui::Terminal::new(backend).expect("TestBackend::new should never fail");

    terminal
        .draw(|frame| {
            crate::ui::render_with_runtime_registry(app_state, terminal_runtimes, frame);
        })
        .expect("render to TestBackend should never fail");

    let buffer = terminal.backend().buffer().clone();
    let cursor = if popup_visible {
        popup_terminal_cursor(app_state, terminal_runtimes)
    } else if suppress_focused_terminal_cursor {
        None
    } else {
        focused_terminal_cursor(app_state, terminal_runtimes).or_else(|| {
            (!focused_terminal_owns_host_cursor(app_state, terminal_runtimes))
                .then(|| terminal.backend().rendered_cursor())
                .flatten()
        })
    };

    (buffer, cursor)
}

fn popup_terminal_cursor(
    app_state: &AppState,
    terminal_runtimes: &TerminalRuntimeRegistry,
) -> Option<CursorState> {
    let popup = app_state.popup_pane.as_ref()?;
    let runtime = terminal_runtimes.get(&popup.terminal_id)?;
    if runtime.synchronized_output_active() {
        return None;
    }
    let (_, inner) = crate::ui::popup_pane_rects(app_state, app_state.view.terminal_area)?;
    let cursor = runtime.cursor_state(inner, true)?;
    Some(CursorState {
        x: cursor.x,
        y: cursor.y,
        visible: cursor.visible && !crate::ui::pane_is_scrolled_back(runtime),
        shape: cursor.shape,
    })
}

/// Renders one server-owned terminal directly for `terminal attach` clients.
pub(crate) fn render_terminal_virtual(
    runtime: &crate::terminal::TerminalRuntime,
    area: Rect,
) -> (ratatui::buffer::Buffer, Option<CursorState>) {
    let suppress_cursor = runtime.synchronized_output_active();
    let backend = CursorTrackingBackend::new(area.width, area.height);
    let mut terminal = ratatui::Terminal::new(backend).expect("TestBackend::new should never fail");

    terminal
        .draw(|frame| {
            runtime.render(frame, area, true);
        })
        .expect("render to TestBackend should never fail");

    let buffer = terminal.backend().buffer().clone();
    let cursor = (!suppress_cursor)
        .then(|| runtime.cursor_state(area, true))
        .flatten()
        .map(|cursor| CursorState {
            x: cursor.x,
            y: cursor.y,
            visible: cursor.visible && !crate::ui::pane_is_scrolled_back(runtime),
            shape: cursor.shape,
        })
        .or_else(|| {
            (!suppress_cursor)
                .then(|| terminal.backend().rendered_cursor())
                .flatten()
        });

    (buffer, cursor)
}

pub(crate) fn visible_hyperlinks(
    app_state: &AppState,
    terminal_runtimes: &TerminalRuntimeRegistry,
) -> Vec<((u16, u16), String, String)> {
    crate::ui::tab_surface_hyperlinks(app_state, terminal_runtimes, app_state.view.tab_surface())
}

pub(crate) fn focused_terminal_cursor(
    app_state: &AppState,
    terminal_runtimes: &TerminalRuntimeRegistry,
) -> Option<CursorState> {
    crate::ui::tab_surface_cursor(app_state, terminal_runtimes, app_state.view.tab_surface())
}

fn focused_terminal_owns_host_cursor(
    app_state: &AppState,
    terminal_runtimes: &TerminalRuntimeRegistry,
) -> bool {
    if app_state.mode != Mode::Terminal {
        return false;
    }

    let Some(ws_idx) = app_state.active else {
        return false;
    };
    let Some(info) = app_state
        .view
        .pane_infos
        .iter()
        .find(|info| info.is_focused)
    else {
        return false;
    };
    if !app_state.pane_exposes_host_cursor(ws_idx, info.id) {
        return false;
    }

    app_state
        .runtime_for_pane_in_workspace(terminal_runtimes, ws_idx, info.id)
        .is_some()
}

fn focused_terminal_suppresses_host_cursor(
    app_state: &AppState,
    terminal_runtimes: &TerminalRuntimeRegistry,
) -> bool {
    if app_state.mode != Mode::Terminal {
        return false;
    }

    let Some(ws_idx) = app_state.active else {
        return false;
    };
    let Some(info) = app_state
        .view
        .pane_infos
        .iter()
        .find(|info| info.is_focused)
    else {
        return false;
    };
    if !app_state.pane_exposes_host_cursor(ws_idx, info.id) {
        return false;
    }

    app_state
        .runtime_for_pane_in_workspace(terminal_runtimes, ws_idx, info.id)
        .is_some_and(crate::terminal::TerminalRuntime::synchronized_output_active)
}

/// Extracts just the pane region from a full-screen render.
///
/// A client that draws its own chrome must not receive the server's, or it
/// would be drawing a sidebar over a sidebar. Rather than a second render path
/// that omits chrome — which would be a second thing to keep correct — the
/// server renders as it always has and hands back only the pane rectangle.
///
/// The cursor is translated into pane-local coordinates and dropped when it
/// falls outside, since a cursor sitting in chrome the client never receives
/// has nowhere to go.
pub(crate) fn crop_to_pane(
    buffer: &ratatui::buffer::Buffer,
    cursor: Option<crate::protocol::CursorState>,
    pane: ratatui::layout::Rect,
) -> (
    ratatui::buffer::Buffer,
    Option<crate::protocol::CursorState>,
) {
    let full = *buffer.area();
    let pane = pane.intersection(full);
    if pane.is_empty() {
        return (ratatui::buffer::Buffer::empty(pane), None);
    }

    let mut cropped =
        ratatui::buffer::Buffer::empty(ratatui::layout::Rect::new(0, 0, pane.width, pane.height));
    for row in 0..pane.height {
        for column in 0..pane.width {
            cropped[(column, row)] = buffer[(pane.x + column, pane.y + row)].clone();
        }
    }

    let cursor = cursor.and_then(|cursor| {
        let inside = cursor.x >= pane.x
            && cursor.y >= pane.y
            && cursor.x < pane.x.saturating_add(pane.width)
            && cursor.y < pane.y.saturating_add(pane.height);
        inside.then(|| crate::protocol::CursorState {
            x: cursor.x - pane.x,
            y: cursor.y - pane.y,
            ..cursor
        })
    });

    (cropped, cursor)
}

#[cfg(test)]
mod delta_stream_tests {
    use super::*;
    use crate::protocol::{CellData, CursorState};

    fn cell(symbol: &str) -> CellData {
        CellData {
            symbol: symbol.to_owned(),
            fg: 7,
            bg: 0,
            modifier: 0,
            skip: false,
            hyperlink: None,
        }
    }

    fn frame(width: u16, height: u16, fill: &str) -> FrameData {
        FrameData {
            cells: vec![cell(fill); width as usize * height as usize],
            width,
            height,
            cursor: Some(CursorState {
                x: 0,
                y: 0,
                visible: true,
                shape: 0,
            }),
            hyperlinks: Vec::new(),
            graphics: Vec::new(),
        }
    }

    fn encoded_len(message: &ServerMessage) -> usize {
        bincode::serde::encode_to_vec(message, bincode::config::standard())
            .expect("encodes")
            .len()
    }

    /// A delta needs something to be a delta of. The first frame on a
    /// connection has no baseline, so it goes whole.
    #[test]
    fn the_first_frame_is_sent_whole() {
        let mut state = ClientRenderState::new(RenderEncoding::SemanticDelta);
        let prepared = state.prepare_frame(frame(20, 6, "a")).expect("first frame");
        assert!(matches!(prepared.message(), ServerMessage::Frame(_)));
    }

    /// The whole point of the encoding.
    #[test]
    fn a_small_change_is_sent_as_a_delta() {
        let mut state = ClientRenderState::new(RenderEncoding::SemanticDelta);
        let base = frame(200, 50, "a");
        let prepared = state.prepare_frame(base.clone()).expect("first frame");
        let full_bytes = encoded_len(prepared.message());
        state.commit_sent_frame(prepared);

        let mut next = base.clone();
        next.cells[25 * 200 + 3] = cell("Z");
        let prepared = state.prepare_frame(next).expect("a changed frame is sent");
        let ServerMessage::FrameDelta(delta) = prepared.message() else {
            panic!("a one-cell change must not cost a whole frame");
        };
        assert_eq!(delta.cells.len(), 1);
        let delta_bytes = encoded_len(prepared.message());
        assert!(
            delta_bytes * 100 < full_bytes,
            "expected under a hundredth of a frame, got {delta_bytes} vs {full_bytes}"
        );
    }

    /// Identical frames are the common case while nothing is happening.
    #[test]
    fn an_identical_frame_is_still_skipped() {
        let mut state = ClientRenderState::new(RenderEncoding::SemanticDelta);
        let base = frame(20, 6, "a");
        let prepared = state.prepare_frame(base.clone()).expect("first frame");
        state.commit_sent_frame(prepared);
        assert!(state.prepare_frame(base).is_none());
    }

    /// A repaint exists because the client's screen is no longer trusted, so a
    /// description of changes since is worth nothing.
    #[test]
    fn a_repaint_request_sends_a_whole_frame() {
        let mut state = ClientRenderState::new(RenderEncoding::SemanticDelta);
        let base = frame(20, 6, "a");
        let prepared = state.prepare_frame(base.clone()).expect("first frame");
        state.commit_sent_frame(prepared);

        state.request_repaint();
        let mut next = base.clone();
        next.cells[0] = cell("Z");
        let prepared = state.prepare_frame(next).expect("a frame after a repaint");
        assert!(matches!(prepared.message(), ServerMessage::Frame(_)));
    }

    /// Nothing lines up across a resize, so there is no baseline to describe.
    #[test]
    fn a_resize_sends_a_whole_frame() {
        let mut state = ClientRenderState::new(RenderEncoding::SemanticDelta);
        let prepared = state.prepare_frame(frame(20, 6, "a")).expect("first frame");
        state.commit_sent_frame(prepared);

        let prepared = state
            .prepare_frame(frame(24, 6, "a"))
            .expect("a resized frame");
        assert!(matches!(prepared.message(), ServerMessage::Frame(_)));
    }

    /// Describing every cell costs more than sending them, and the position of
    /// each one on top.
    #[test]
    fn a_wholesale_repaint_is_sent_whole() {
        let mut state = ClientRenderState::new(RenderEncoding::SemanticDelta);
        let prepared = state.prepare_frame(frame(20, 6, "a")).expect("first frame");
        state.commit_sent_frame(prepared);

        let prepared = state
            .prepare_frame(frame(20, 6, "b"))
            .expect("a wholly different frame");
        assert!(matches!(prepared.message(), ServerMessage::Frame(_)));
    }

    /// The desync that matters. A render can be dropped when the client's
    /// queue is full, and the server only learns that after preparing it. If
    /// the baseline moved anyway, every later delta would describe a frame the
    /// client never received, and the two would drift apart silently — which
    /// is exactly the failure this encoding could introduce.
    #[test]
    fn a_dropped_delta_leaves_the_baseline_where_the_client_is() {
        let mut state = ClientRenderState::new(RenderEncoding::SemanticDelta);
        let base = frame(20, 6, "a");
        let prepared = state.prepare_frame(base.clone()).expect("first frame");
        state.commit_sent_frame(prepared);

        // Prepared, then dropped: no commit.
        let mut lost = base.clone();
        lost.cells[0] = cell("X");
        let _dropped = state.prepare_frame(lost).expect("a changed frame");

        let mut arrived = base.clone();
        arrived.cells[0] = cell("X");
        arrived.cells[1] = cell("Y");
        let prepared = state.prepare_frame(arrived.clone()).expect("a later frame");
        let ServerMessage::FrameDelta(delta) = prepared.message() else {
            panic!("still a delta");
        };
        assert_eq!(
            crate::protocol::frame_delta::apply(&base, delta),
            Some(arrived),
            "the delta must describe the frame the client actually has"
        );
    }

    /// Input must not cost a whole frame.
    ///
    /// Semantic clients have their baseline cleared after input so one frame
    /// goes out even when it compares equal. Doing that to a delta client
    /// throws away the very thing that makes it cheap, and on the one path
    /// where cheapness is felt most: a held key repeats, every repeat sends
    /// the whole grid, the render slot fills, and the screen stops moving
    /// until the key comes up. The ANSI encoder learned this already.
    #[test]
    fn input_does_not_force_a_whole_frame() {
        let mut state = ClientRenderState::new(RenderEncoding::SemanticDelta);
        let base = frame(200, 50, "a");
        let prepared = state.prepare_frame(base.clone()).expect("first frame");
        state.commit_sent_frame(prepared);

        state.reset_semantic_input_baseline();

        let mut next = base.clone();
        next.cells[7] = cell("Z");
        let prepared = state.prepare_frame(next).expect("a frame after input");
        assert!(
            matches!(prepared.message(), ServerMessage::FrameDelta(_)),
            "a keypress must still cost a delta, not a redraw"
        );
    }

    /// The reason that reset exists: the client has to hear something back
    /// after input even when the screen did not change, or a keystroke that
    /// changes nothing looks like a keystroke that was dropped.
    #[test]
    fn input_still_sends_a_frame_that_compares_equal() {
        let mut state = ClientRenderState::new(RenderEncoding::SemanticDelta);
        let base = frame(20, 6, "a");
        let prepared = state.prepare_frame(base.clone()).expect("first frame");
        state.commit_sent_frame(prepared);

        assert!(
            state.prepare_frame(base.clone()).is_none(),
            "an unchanged frame is skipped when no input is waiting on it"
        );

        state.reset_semantic_input_baseline();
        assert!(
            state.prepare_frame(base).is_some(),
            "after input, an unchanged frame must still be answered"
        );
    }

    /// A render can be dropped before it is sent, and the answer input is
    /// waiting on must not be dropped with it.
    #[test]
    fn a_dropped_post_input_render_is_retried() {
        let mut state = ClientRenderState::new(RenderEncoding::SemanticDelta);
        let base = frame(20, 6, "a");
        let prepared = state.prepare_frame(base.clone()).expect("first frame");
        state.commit_sent_frame(prepared);

        state.reset_semantic_input_baseline();
        let _dropped = state
            .prepare_frame(base.clone())
            .expect("a frame after input");

        assert!(
            state.prepare_frame(base).is_some(),
            "the post-input frame was never sent, so it is still owed"
        );
    }

    /// The oversized-graphics path re-prepares the frame without its images,
    /// which means it has to be able to get the frame back out of a delta.
    #[test]
    fn a_prepared_delta_still_yields_its_frame() {
        let mut state = ClientRenderState::new(RenderEncoding::SemanticDelta);
        let base = frame(20, 6, "a");
        let prepared = state.prepare_frame(base.clone()).expect("first frame");
        state.commit_sent_frame(prepared);

        let mut next = base.clone();
        next.cells[2] = cell("Z");
        let prepared = state.prepare_frame(next.clone()).expect("a changed frame");
        assert_eq!(prepared.into_frame(), Some(next));
    }

    /// Committing a delta must advance the baseline to the frame it produced,
    /// not leave it on the one before.
    #[test]
    fn committing_a_delta_advances_the_baseline() {
        let mut state = ClientRenderState::new(RenderEncoding::SemanticDelta);
        let base = frame(20, 6, "a");
        let prepared = state.prepare_frame(base.clone()).expect("first frame");
        state.commit_sent_frame(prepared);

        let mut next = base.clone();
        next.cells[2] = cell("Z");
        let prepared = state.prepare_frame(next.clone()).expect("a changed frame");
        state.commit_sent_frame(prepared);

        assert_eq!(state.last_frame(), Some(&next));
        assert!(
            state.prepare_frame(next).is_none(),
            "the same frame again is now a no-op"
        );
    }
}

#[cfg(test)]
mod crop_tests {
    use super::*;
    use ratatui::layout::Rect;

    fn buffer_with_marks() -> ratatui::buffer::Buffer {
        let mut buffer = ratatui::buffer::Buffer::empty(Rect::new(0, 0, 10, 4));
        for y in 0..4u16 {
            for x in 0..10u16 {
                buffer[(x, y)].set_symbol(if x < 3 { "c" } else { "p" });
            }
        }
        buffer
    }

    fn row_text(buffer: &ratatui::buffer::Buffer, row: u16) -> String {
        (0..buffer.area().width)
            .map(|x| buffer[(x, row)].symbol())
            .collect()
    }

    /// The chrome columns must not survive the crop, or the client would draw
    /// its sidebar on top of the server's.
    #[test]
    fn only_the_pane_region_survives() {
        let buffer = buffer_with_marks();
        let (cropped, _) = crop_to_pane(&buffer, None, Rect::new(3, 0, 7, 4));
        assert_eq!(*cropped.area(), Rect::new(0, 0, 7, 4));
        assert_eq!(row_text(&cropped, 0), "ppppppp");
    }

    #[test]
    fn the_cursor_becomes_pane_local() {
        let buffer = buffer_with_marks();
        let cursor = Some(crate::protocol::CursorState {
            x: 5,
            y: 2,
            visible: true,
            shape: Default::default(),
        });
        let (_, cursor) = crop_to_pane(&buffer, cursor, Rect::new(3, 1, 7, 3));
        let cursor = cursor.expect("cursor is inside the pane");
        assert_eq!((cursor.x, cursor.y), (2, 1));
        assert!(cursor.visible, "unrelated cursor state is preserved");
    }

    /// A cursor sitting in chrome the client never receives has nowhere to go.
    #[test]
    fn a_cursor_outside_the_pane_is_dropped() {
        let buffer = buffer_with_marks();
        let in_chrome = Some(crate::protocol::CursorState {
            x: 1,
            y: 0,
            visible: true,
            shape: Default::default(),
        });
        let (_, cursor) = crop_to_pane(&buffer, in_chrome, Rect::new(3, 0, 7, 4));
        assert_eq!(cursor, None);
    }

    /// A pane rect larger than the rendered buffer must clamp rather than
    /// index out of bounds — the client's idea of size can lag a resize.
    #[test]
    fn an_oversized_pane_rect_is_clamped() {
        let buffer = buffer_with_marks();
        let (cropped, _) = crop_to_pane(&buffer, None, Rect::new(3, 0, 999, 999));
        assert_eq!(*cropped.area(), Rect::new(0, 0, 7, 4));
    }

    #[test]
    fn an_empty_pane_rect_yields_an_empty_buffer() {
        let buffer = buffer_with_marks();
        let (cropped, cursor) = crop_to_pane(&buffer, None, Rect::new(0, 0, 0, 0));
        assert!(cropped.area().is_empty());
        assert_eq!(cursor, None);
    }
}
