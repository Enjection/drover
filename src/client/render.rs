//! Rendering projected client state with the standard application renderer.

use ratatui::layout::Rect;

use crate::app::AppState;
use crate::terminal::TerminalRuntimeRegistry;

/// Renders the client's chrome with the server's pane content laid in.
///
/// The pane goes *into* the render rather than over the finished frame. Order
/// matters and is not cosmetic: `render_panes` runs before notifications,
/// popups and every modal overlay, so compositing the pane afterwards painted
/// over context menus, dialogs and inactive-pane dimming — they were drawn,
/// then erased.
pub fn render_client_frame_over(
    state: &mut AppState,
    terminal_runtimes: &TerminalRuntimeRegistry,
    area: Rect,
    pane: Option<&crate::protocol::FrameData>,
) -> ratatui::buffer::Buffer {
    crate::ui::compute_view_without_resizing_panes(state, terminal_runtimes, area);
    let backdrop = pane.map(|frame| crate::ui::PaneBackdrop {
        frame,
        area: state.view.terminal_area,
    });
    let backend = ratatui::backend::TestBackend::new(area.width, area.height);
    let mut terminal = infallible(ratatui::Terminal::new(backend));
    infallible(terminal.draw(|frame| {
        crate::ui::render_with_pane_backdrop(state, terminal_runtimes, frame, backdrop)
    }));
    terminal.backend().buffer().clone()
}

fn infallible<T>(result: Result<T, std::convert::Infallible>) -> T {
    match result {
        Ok(value) => value,
        Err(never) => match never {},
    }
}

/// Lays an "unreachable" notice over a pane whose server has gone away.
///
/// Without it the last frame that server sent simply stays on screen, which is
/// indistinguishable from a pane that is idle. Every reported symptom of a
/// federated server dying has been some version of "it just froze".
///
/// The old content is kept underneath rather than cleared: it is the last true
/// thing that machine said, and blanking it loses context for no gain.
pub(crate) fn overlay_unreachable(
    buffer: &mut ratatui::buffer::Buffer,
    area: ratatui::layout::Rect,
    handle: &str,
    reason: Option<&str>,
) {
    use ratatui::style::{Modifier, Style};

    let area = area.intersection(*buffer.area());
    if area.is_empty() {
        return;
    }

    for y in area.y..area.y.saturating_add(area.height) {
        for x in area.x..area.x.saturating_add(area.width) {
            let cell = &mut buffer[(x, y)];
            cell.set_style(cell.style().add_modifier(Modifier::DIM));
        }
    }

    let headline = format!("{handle} unreachable");
    let detail = match reason {
        Some(reason) if !reason.is_empty() => format!("reconnecting… ({reason})"),
        _ => "reconnecting…".to_owned(),
    };

    let mut row = area.y + area.height / 2;
    for (text, style) in [
        (headline, Style::default().add_modifier(Modifier::BOLD)),
        (detail, Style::default()),
    ] {
        if row >= area.y.saturating_add(area.height) {
            break;
        }
        let text: String = text.chars().take(area.width as usize).collect();
        let width = text.chars().count() as u16;
        let start = area.x + area.width.saturating_sub(width) / 2;
        buffer.set_string(start, row, &text, style);
        row = row.saturating_add(1);
    }
}

#[cfg(test)]
mod tests {

    mod unreachable_overlay {
        use ratatui::layout::Rect;
        use ratatui::style::Modifier;

        fn text_of(buffer: &ratatui::buffer::Buffer) -> String {
            let area = *buffer.area();
            (0..area.height)
                .map(|y| {
                    (0..area.width)
                        .map(|x| buffer[(x, y)].symbol())
                        .collect::<String>()
                })
                .collect::<Vec<_>>()
                .join("\n")
        }

        /// A pane whose server has gone must say so. Left alone it keeps the
        /// last frame that server sent, which looks exactly like a pane that
        /// is merely idle — every report of a federated server dying has been
        /// some version of "it just froze".
        #[test]
        fn a_lost_pane_says_so_over_its_last_frame() {
            let area = Rect::new(0, 0, 40, 9);
            let mut buffer = ratatui::buffer::Buffer::empty(area);
            buffer.set_string(
                0,
                0,
                "old content that was there before",
                ratatui::style::Style::default(),
            );

            super::super::overlay_unreachable(&mut buffer, area, "hetzner", None);

            let text = text_of(&buffer);
            assert!(text.contains("hetzner unreachable"), "{text}");
            assert!(text.contains("reconnecting"), "{text}");
            assert!(
                text.contains("old content"),
                "the last true thing that machine said is kept: {text}"
            );
        }

        /// Dimming is what separates "gone" from "quiet" at a glance.
        #[test]
        fn the_frozen_content_is_dimmed() {
            let area = Rect::new(0, 0, 30, 5);
            let mut buffer = ratatui::buffer::Buffer::empty(area);
            buffer.set_string(0, 0, "still here", ratatui::style::Style::default());

            super::super::overlay_unreachable(&mut buffer, area, "box", None);

            assert!(
                buffer[(0, 0)].style().add_modifier.contains(Modifier::DIM),
                "content under the notice is dimmed"
            );
        }

        /// The reason is worth showing when there is one — "connection reset"
        /// and "host unreachable" send you to different places.
        #[test]
        fn a_reason_is_shown_when_the_server_gave_one() {
            let area = Rect::new(0, 0, 50, 7);
            let mut buffer = ratatui::buffer::Buffer::empty(area);
            super::super::overlay_unreachable(&mut buffer, area, "box", Some("connection reset"));
            assert!(text_of(&buffer).contains("connection reset"));
        }

        /// The notice covers only the pane, never the sidebar beside it.
        #[test]
        fn only_the_pane_is_covered() {
            let full = Rect::new(0, 0, 40, 6);
            let mut buffer = ratatui::buffer::Buffer::empty(full);
            buffer.set_string(0, 0, "SIDEBAR", ratatui::style::Style::default());

            super::super::overlay_unreachable(&mut buffer, Rect::new(10, 0, 30, 6), "box", None);

            assert_eq!(
                buffer[(0, 0)].symbol(),
                "S",
                "the sidebar keeps its content"
            );
            assert!(
                !buffer[(0, 0)].style().add_modifier.contains(Modifier::DIM),
                "and is not dimmed with the pane"
            );
        }

        /// A pane too small for the notice must not panic or write outside it.
        #[test]
        fn a_tiny_pane_is_survivable() {
            let area = Rect::new(0, 0, 3, 1);
            let mut buffer = ratatui::buffer::Buffer::empty(area);
            super::super::overlay_unreachable(&mut buffer, area, "a-very-long-handle", None);
            assert_eq!(buffer.area().width, 3);

            let mut buffer = ratatui::buffer::Buffer::empty(Rect::new(0, 0, 10, 2));
            super::super::overlay_unreachable(&mut buffer, Rect::new(50, 50, 10, 2), "box", None);
        }
    }
    use super::*;
    use crate::app::state::{
        ColorPickerState, ColorTarget, ContextMenuKind, ContextMenuState, CopyFeedback,
        CopyModeSearchState, CopyModeState, MenuListState, PopupPaneState,
        ProductAnnouncementState, ReleaseNotesState, ToastKind, ToastNotification, ViewLayout,
        WorktreeCreateState, WorktreeOpenEntry, WorktreeOpenState, WorktreeRemoveState,
    };
    use crate::detect::{Agent, AgentState};
    use crate::layout::PaneId;
    use crate::terminal::{TerminalId, TerminalRuntime, TerminalState};
    use crate::ui::determinism::{SemanticCell, SemanticFrame};
    use crate::workspace::{Tab, Workspace};

    fn state() -> AppState {
        let pane = PaneId::alloc();
        let tab = Tab::projected(1, pane, TerminalId::alloc());
        let workspace = Workspace::projected(
            "ws".into(),
            Some("alpha".into()),
            "/projected".into(),
            vec![tab],
            0,
        )
        .expect("workspace fixture");
        let mut state = AppState::projected();
        state.workspaces.push(workspace);
        state.active = Some(0);
        state.mode = crate::app::Mode::Terminal;
        state.ensure_test_terminals();
        state
    }

    /// The client must not draw a divider the picture already contains.
    ///
    /// The content the server sends is its whole pane area — the borders
    /// between panes included, laid out around exactly the geometry the pane
    /// content was wrapped for. Drawing ours on top means the divider exists
    /// twice, from two layouts that agree only when neither is moving. During
    /// a drag the second one trails the first across the screen.
    #[test]
    fn a_backdrop_supplies_the_pane_borders_and_the_client_adds_none() {
        let mut state = state();
        state.workspaces[0].test_split(ratatui::layout::Direction::Horizontal);
        state.ensure_test_terminals();
        let area = Rect::new(0, 0, 120, 30);

        // A backdrop of nothing but a marker, so anything else inside the pane
        // area came from this client.
        let backdrop = crate::protocol::FrameData::from_ratatui_buffer_with_hyperlinks(
            &ratatui::buffer::Buffer::filled(
                Rect::new(0, 0, area.width, area.height),
                ratatui::buffer::Cell::new("."),
            ),
            None,
            &[],
        );
        let buffer = super::render_client_frame_over(
            &mut state,
            &TerminalRuntimeRegistry::new(),
            area,
            Some(&backdrop),
        );

        let pane = state.view.terminal_area;
        assert!(!state.view.split_borders.is_empty(), "the fixture is split");
        let drawn: Vec<(u16, u16, String)> = (pane.y..pane.y + pane.height)
            .flat_map(|y| (pane.x..pane.x + pane.width).map(move |x| (x, y)))
            .filter(|(x, y)| buffer[(*x, *y)].symbol() != ".")
            .map(|(x, y)| (x, y, buffer[(x, y)].symbol().to_string()))
            .collect();

        assert!(
            drawn.is_empty(),
            "the client painted {} cells over the server's picture, first {:?}",
            drawn.len(),
            drawn.first()
        );
    }

    fn state_with_tabs(count: usize) -> AppState {
        let mut state = state();
        for index in 1..count {
            state.workspaces[0].test_add_tab(Some(&format!("tab-{index}")));
        }
        state.ensure_test_terminals();
        state
    }

    fn client_snapshot(state: &mut AppState, width: u16, height: u16) -> SemanticFrame {
        let buffer = render_client_frame_over(
            state,
            &TerminalRuntimeRegistry::new(),
            Rect::new(0, 0, width, height),
            None,
        );
        (0..height)
            .map(|y| {
                (0..width)
                    .map(|x| {
                        let cell = &buffer[(x, y)];
                        SemanticCell {
                            symbol: cell.symbol().to_string(),
                            fg: cell.fg,
                            bg: cell.bg,
                            modifiers: cell.modifier,
                        }
                    })
                    .collect()
            })
            .collect()
    }

    /// Runs a server `AppState` through the production API encoders and back
    /// out through the client projection, returning what a real federated
    /// client would hold.
    ///
    /// Both halves are the production path: `App::session_snapshot` is what the
    /// server actually answers `session.snapshot` with, and
    /// `project_session`/`merge_sessions_with_state` are what
    /// `ClientChrome::resnapshot` actually calls.
    fn project_like_a_client(server: AppState, client_owned: AppState) -> (AppState, AppState) {
        let (_api_tx, api_rx) = tokio::sync::mpsc::unbounded_channel();
        let mut app = crate::app::App::new(
            &crate::config::Config::default(),
            true,
            None,
            api_rx,
            crate::api::EventHub::default(),
        );
        app.state = server;
        let snapshot = app.session_snapshot();

        let mut model = crate::client::session_model::SessionModel::new();
        model.reset_to_snapshot(
            snapshot.workspaces,
            snapshot.tabs,
            snapshot.panes,
            Vec::new(),
        );
        let projected = crate::client::projection::project_session(
            "local",
            &model,
            &mut crate::client::projection::ProjectionIds::default(),
        );
        // `merge_sessions_with_state` clears and repopulates exactly the
        // server-owned surface (terminals, workspaces, pane id aliases), so
        // everything surviving from `client_owned` is client state by
        // definition — which is what makes this a projection test rather than a
        // renderer test.
        let merged = crate::client::projection::merge_sessions_with_state(
            client_owned,
            vec![("local".to_string(), projected)],
            "local",
        )
        .merged;
        (app.state, merged)
    }

    /// Asserts the chrome a federated client draws from **projected** state is
    /// cell-identical to the chrome the server draws from its own state.
    ///
    /// The client half must come through the projection. Rendering both halves
    /// from the same hand-built `AppState` compares the standard renderer with
    /// itself and passes even when the projection drops the data outright —
    /// verified by mutation, which is how this was found.
    fn assert_chrome_contract<F>(factory: F, width: u16, height: u16) -> (AppState, SemanticFrame)
    where
        F: Fn() -> AppState,
    {
        // The second `factory()` supplies the client-owned chrome (§3.2 —
        // mode, toasts, sidebar splits, diagnostics): identical to the server's
        // by construction, so any difference the assertion catches is the
        // projection's.
        let (mut server, mut client) = project_like_a_client(factory(), factory());
        let server_frame = crate::ui::determinism::snapshot_with_runtimes(
            &mut server,
            &TerminalRuntimeRegistry::new(),
            width,
            height,
        );
        let client_frame = client_snapshot(&mut client, width, height);
        assert_eq!(server.view.terminal_area, client.view.terminal_area);
        let terminal = server.view.terminal_area;
        for y in 0..height {
            for x in 0..width {
                let inside_terminal = x >= terminal.x
                    && x < terminal.x.saturating_add(terminal.width)
                    && y >= terminal.y
                    && y < terminal.y.saturating_add(terminal.height);
                if !inside_terminal {
                    assert_eq!(
                        server_frame[usize::from(y)][usize::from(x)],
                        client_frame[usize::from(y)][usize::from(x)],
                        "chrome differs at ({x},{y}) for {width}x{height}"
                    );
                }
            }
        }
        (client, client_frame)
    }

    fn frame_text(frame: &SemanticFrame) -> String {
        frame
            .iter()
            .map(|row| {
                row.iter()
                    .map(|cell| cell.symbol.as_str())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn assert_full_frame_contract<F>(
        factory: F,
        width: u16,
        height: u16,
    ) -> (AppState, SemanticFrame)
    where
        F: Fn() -> AppState,
    {
        let mut server = factory();
        let mut client = factory();
        let server_frame = crate::ui::determinism::snapshot_with_runtimes(
            &mut server,
            &TerminalRuntimeRegistry::new(),
            width,
            height,
        );
        let client_frame = client_snapshot(&mut client, width, height);
        assert_eq!(server_frame, client_frame);
        (client, client_frame)
    }

    fn overlay_state(mode: crate::app::Mode) -> AppState {
        let mut state = state();
        state.mode = mode;
        state.name_input = "overlay-name".into();
        match mode {
            crate::app::Mode::ReleaseNotes => {
                state.release_notes = Some(ReleaseNotesState {
                    version: "9.9.9".into(),
                    body: "release contract body".into(),
                    scroll: 0,
                    preview: false,
                });
            }
            crate::app::Mode::ProductAnnouncement => {
                state.product_announcement = Some(ProductAnnouncementState {
                    version: "9.9.9".into(),
                    id: "contract".into(),
                    title: "contract announcement".into(),
                    body: "announcement body".into(),
                    scroll: 0,
                    preview: false,
                });
            }
            crate::app::Mode::Copy => {
                let pane_id = state.workspaces[0].tabs[0].root_pane;
                state.copy_mode = Some(CopyModeState {
                    pane_id,
                    cursor_row: 0,
                    cursor_col: 0,
                    entry_offset_from_bottom: 0,
                    selection: None,
                    search: CopyModeSearchState::default(),
                });
            }
            crate::app::Mode::NewLinkedWorktree => {
                state.worktree_create = Some(WorktreeCreateState {
                    source_workspace_id: "ws".into(),
                    source_checkout_path: "/repo".into(),
                    source_existing_membership: None,
                    source_repo_root: "/repo".into(),
                    repo_key: "repo".into(),
                    repo_name: "repo".into(),
                    branch: "contract".into(),
                    checkout_path: "/repo-contract".into(),
                    error: None,
                    creating: false,
                });
            }
            crate::app::Mode::OpenExistingWorktree => {
                state.worktree_open = Some(WorktreeOpenState {
                    source_workspace_id: "ws".into(),
                    source_existing_membership: None,
                    source_checkout_path: "/repo".into(),
                    source_repo_root: "/repo".into(),
                    repo_key: "repo".into(),
                    repo_name: "repo".into(),
                    entries: vec![WorktreeOpenEntry {
                        path: "/repo-contract".into(),
                        branch: Some("contract".into()),
                        is_linked_worktree: true,
                        already_open_ws_idx: None,
                    }],
                    selected: 0,
                    query: String::new(),
                    search_focused: false,
                    error: None,
                });
            }
            crate::app::Mode::ConfirmRemoveWorktree => {
                state.worktree_remove = Some(WorktreeRemoveState {
                    workspace_id: "ws".into(),
                    repo_root: "/repo".into(),
                    path: "/repo-contract".into(),
                    error: None,
                    removing: false,
                    force_confirmation: false,
                });
            }
            crate::app::Mode::ContextMenu => {
                state.context_menu = Some(ContextMenuState {
                    kind: ContextMenuKind::Workspace { ws_idx: 0 },
                    x: 35,
                    y: 5,
                    list: MenuListState::new(0),
                });
            }
            crate::app::Mode::ColorPicker => {
                state.color_picker = Some(ColorPickerState {
                    target: ColorTarget::Space { ws_idx: 0 },
                    selected: 0,
                });
            }
            _ => {}
        }
        state
    }

    #[test]
    fn client_and_server_view_state_match_at_three_sizes() {
        for (width, height) in [(80, 24), (120, 36), (200, 55)] {
            let runtimes = TerminalRuntimeRegistry::new();
            let area = Rect::new(0, 0, width, height);
            let mut shared_state = state();
            crate::ui::compute_view_with_runtime_registry(&mut shared_state, &runtimes, area);
            let server_view = shared_state.view.clone();
            let buffer = render_client_frame_over(&mut shared_state, &runtimes, area, None);

            assert_eq!(
                shared_state.view, server_view,
                "ViewState differs at {width}x{height}"
            );
            assert_eq!(buffer.area, area);
        }
    }

    #[test]
    fn a1_expanded_sidebar_matches_at_three_sizes_and_uses_client_width() {
        for (width, height) in [(80, 24), (120, 36), (200, 55)] {
            let (client, _) = assert_chrome_contract(
                || {
                    let mut state = state();
                    state.sidebar_width = 30;
                    state.sidebar_min_width = 18;
                    state.sidebar_max_width = 36;
                    state
                },
                width,
                height,
            );
            assert_eq!(client.view.sidebar_rect.width, 30);
        }
    }

    /// The A-checks above all set `custom_name`, which wins over the
    /// server-derived label when a space is drawn — so a projection that
    /// mangled `WorkspaceInfo.label` would leave them green. This fixture has
    /// no custom name, making the derived label the only thing that can name
    /// the space, and therefore the only thing that can drift.
    #[test]
    fn a1b_server_derived_label_survives_projection() {
        let factory = || {
            let pane = PaneId::alloc();
            let tab = Tab::projected(1, pane, TerminalId::alloc());
            let workspace =
                Workspace::projected("ws".into(), None, "/derived-label".into(), vec![tab], 0)
                    .expect("workspace fixture");
            let mut state = AppState::projected();
            state.workspaces.push(workspace);
            state.active = Some(0);
            state.mode = crate::app::Mode::Terminal;
            state.ensure_test_terminals();
            state
        };
        let (client, frame) = assert_chrome_contract(factory, 120, 36);
        assert!(
            client.workspaces[0].custom_name.is_none(),
            "the fixture must not fall back to a custom name"
        );
        assert!(
            frame_text(&frame).contains("derived-label"),
            "the derived label must actually reach the frame, or this pins nothing"
        );
    }

    #[test]
    fn a2_collapsed_sidebar_matches() {
        let (client, _) = assert_chrome_contract(
            || {
                let mut state = state();
                state.sidebar_collapsed = true;
                state
            },
            120,
            36,
        );
        assert!(client.view.sidebar_rect.width < client.sidebar_width);
    }

    #[test]
    fn a3_agents_panel_matches_for_every_rendered_dot_state() {
        let factory = || {
            let cases = [
                ("unknown", AgentState::Unknown, true),
                ("working", AgentState::Working, true),
                ("blocked", AgentState::Blocked, true),
                ("done", AgentState::Idle, false),
                ("idle", AgentState::Idle, true),
            ];
            let mut state = AppState::projected();
            for (name, _, _) in cases {
                state.workspaces.push(Workspace::test_new(name));
            }
            state.active = Some(0);
            state.ensure_test_terminals();
            for (index, (_, status, seen)) in cases.into_iter().enumerate() {
                let pane = state.workspaces[index].tabs[0].root_pane;
                state.workspaces[index].tabs[0]
                    .panes
                    .get_mut(&pane)
                    .expect("agent pane")
                    .seen = seen;
                let terminal_id = state.workspaces[index].tabs[0].panes[&pane]
                    .attached_terminal_id
                    .clone();
                let terminal = state
                    .terminals
                    .get_mut(&terminal_id)
                    .expect("agent terminal");
                terminal.detected_agent = Some(Agent::Codex);
                terminal.state = status;
            }
            state
        };
        let (client, _) = assert_chrome_contract(factory, 140, 42);
        let aggregate = client
            .workspaces
            .iter()
            .map(|workspace| workspace.aggregate_state(&client.terminals))
            .collect::<Vec<_>>();
        assert_eq!(
            aggregate,
            vec![
                (AgentState::Unknown, true),
                (AgentState::Working, true),
                (AgentState::Blocked, true),
                (AgentState::Idle, false),
                (AgentState::Idle, true),
            ]
        );
    }

    #[test]
    fn a4_new_and_menu_buttons_match_their_hit_areas() {
        let (desktop, _) = assert_chrome_contract(state, 120, 36);
        assert_ne!(desktop.view.new_tab_hit_area, Rect::default());
        assert_ne!(desktop.view.session_close_hit_area, Rect::default());

        let (mobile, _) = assert_chrome_contract(state, 40, 24);
        assert_ne!(mobile.view.mobile_menu_hit_area, Rect::default());
    }

    #[test]
    fn a5_sidebar_sections_match_at_two_split_values() {
        let mut frames = Vec::new();
        for split in [0.3, 0.7] {
            let (_, frame) = assert_chrome_contract(
                || {
                    let mut state = state();
                    state.sidebar_section_split = split;
                    state
                },
                120,
                36,
            );
            frames.push(frame);
        }
        assert_ne!(
            frames[0], frames[1],
            "the split input must move the divider"
        );
    }

    #[test]
    fn a6_mobile_header_matches() {
        let (client, _) = assert_chrome_contract(state, 40, 24);
        assert_eq!(client.view.layout, ViewLayout::Mobile);
        assert_ne!(client.view.mobile_header_rect, Rect::default());
        assert_ne!(client.view.mobile_menu_hit_area, Rect::default());
    }

    #[test]
    fn a7_tab_bar_matches_with_one_two_and_overflowing_tabs() {
        for count in [1, 2, 18] {
            let (client, _) = assert_chrome_contract(|| state_with_tabs(count), 90, 30);
            assert_eq!(client.view.tab_hit_areas.len(), count);
            assert_ne!(client.view.tab_bar_rect, Rect::default());
        }
    }

    #[test]
    fn a8_tab_controls_and_scroll_arrows_match_their_hit_areas() {
        let (client, _) = assert_chrome_contract(
            || {
                let mut state = state_with_tabs(18);
                state.tab_scroll = 1;
                state.tab_scroll_follow_active = false;
                state
            },
            90,
            30,
        );
        assert_ne!(client.view.tab_scroll_left_hit_area, Rect::default());
        assert_ne!(client.view.tab_scroll_right_hit_area, Rect::default());
        assert_ne!(client.view.new_tab_hit_area, Rect::default());
        assert_ne!(client.view.session_close_hit_area, Rect::default());
    }

    #[test]
    fn a9_live_toast_matches_and_has_a_hit_area() {
        let (client, _) = assert_chrome_contract(
            || {
                let mut state = state();
                state.toast = Some(ToastNotification {
                    kind: ToastKind::Finished,
                    title: "done".into(),
                    context: "alpha".into(),
                    position: None,
                    target: None,
                });
                state
            },
            120,
            36,
        );
        assert_ne!(client.view.toast_hit_area, Rect::default());
    }

    #[test]
    fn a10_copy_feedback_matches_while_visible() {
        let (_, frame) = assert_chrome_contract(
            || {
                let mut state = state();
                state.copy_feedback = Some(CopyFeedback {
                    message: "copied".into(),
                });
                state
            },
            120,
            36,
        );
        assert!(frame_text(&frame).contains("copied"));
    }

    #[test]
    fn a11_config_diagnostic_matches_and_never_draws_control_bytes() {
        let (_, frame) = assert_chrome_contract(
            || {
                let mut state = state();
                state.config_diagnostic = Some("bad\u{1b}[31m\u{7}\tvalue".into());
                state
            },
            120,
            36,
        );
        assert!(frame_text(&frame).contains("bad[31mvalue"));
        assert!(frame
            .iter()
            .flatten()
            .flat_map(|cell| cell.symbol.chars())
            .all(|ch| !ch.is_control()));
    }

    #[test]
    fn a12_empty_state_matches() {
        let (client, frame) = assert_chrome_contract(AppState::projected, 120, 36);
        assert!(client.workspaces.is_empty());
        assert!(frame_text(&frame).contains("No workspaces"));
    }

    #[test]
    fn a13_pane_and_split_border_geometry_matches() {
        let factory = || {
            let mut state = state();
            state.workspaces[0].test_split(ratatui::layout::Direction::Horizontal);
            state.workspaces[0].test_split(ratatui::layout::Direction::Vertical);
            state.ensure_test_terminals();
            state
        };
        let mut server = factory();
        let mut client = factory();
        let _ = crate::ui::determinism::snapshot(&mut server, 120, 36);
        let _ = client_snapshot(&mut client, 120, 36);
        assert!(!client.view.split_borders.is_empty());
        assert_eq!(server.view.split_borders, client.view.split_borders);
        assert_eq!(
            server
                .view
                .pane_infos
                .iter()
                .map(|pane| (
                    pane.rect,
                    pane.inner_rect,
                    pane.scrollbar_rect,
                    pane.borders
                ))
                .collect::<Vec<_>>(),
            client
                .view
                .pane_infos
                .iter()
                .map(|pane| (
                    pane.rect,
                    pane.inner_rect,
                    pane.scrollbar_rect,
                    pane.borders
                ))
                .collect::<Vec<_>>()
        );
    }

    #[tokio::test]
    async fn a14_popup_pane_is_absent_without_its_server_runtime() {
        let factory = || {
            let mut state = state();
            let terminal_id = TerminalId::projected("popup-contract".into());
            state.terminals.insert(
                terminal_id.clone(),
                TerminalState::new(terminal_id.clone(), "/popup".into()),
            );
            state.popup_pane = Some(PopupPaneState {
                pane_id: PaneId::alloc(),
                terminal_id,
                width: None,
                height: None,
            });
            state
        };
        let mut server = factory();
        let mut client = factory();
        let popup_terminal = server
            .popup_pane
            .as_ref()
            .expect("popup fixture")
            .terminal_id
            .clone();
        let mut runtimes = TerminalRuntimeRegistry::new();
        runtimes.insert(
            popup_terminal,
            TerminalRuntime::test_with_screen_bytes(40, 12, b"POPUP BODY"),
        );
        let server_frame =
            crate::ui::determinism::snapshot_with_runtimes(&mut server, &runtimes, 120, 36);
        let client_frame = client_snapshot(&mut client, 120, 36);
        assert!(frame_text(&server_frame).contains("popup"));
        assert!(!frame_text(&client_frame).contains("popup"));
    }

    #[test]
    fn b_all_twenty_overlay_modes_match_the_server_frame() {
        let cases = [
            (crate::app::Mode::Onboarding, "herdr"),
            (crate::app::Mode::ColorPicker, "colour"),
            (crate::app::Mode::ReleaseNotes, "v9.9.9"),
            (
                crate::app::Mode::ProductAnnouncement,
                "contract announcement",
            ),
            (crate::app::Mode::Navigate, "NAVIGATE"),
            (crate::app::Mode::Prefix, "PREFIX"),
            (crate::app::Mode::Copy, "COPY"),
            (crate::app::Mode::RenameWorkspace, "rename workspace"),
            (crate::app::Mode::RenameTab, "rename tab"),
            (crate::app::Mode::RenamePane, "rename pane"),
            (crate::app::Mode::NewLinkedWorktree, "new worktree"),
            (crate::app::Mode::OpenExistingWorktree, "open worktree"),
            (
                crate::app::Mode::ConfirmRemoveWorktree,
                "delete worktree checkout",
            ),
            (crate::app::Mode::Resize, "RESIZE"),
            (crate::app::Mode::ConfirmClose, "Close workspace?"),
            (crate::app::Mode::ContextMenu, "Rename"),
            (crate::app::Mode::Settings, "settings"),
            (crate::app::Mode::GlobalMenu, "reload config"),
            (crate::app::Mode::KeybindHelp, "keybinds"),
            (crate::app::Mode::Navigator, "search panes"),
        ];
        for (mode, expected) in cases {
            let (_, frame) = assert_full_frame_contract(|| overlay_state(mode), 120, 36);
            assert!(
                frame_text(&frame).contains(expected),
                "{mode:?} did not draw its expected content {expected:?}"
            );
        }
    }

    #[test]
    fn b1_navigator_row_detail_is_content_matched() {
        let (_, frame) =
            assert_full_frame_contract(|| overlay_state(crate::app::Mode::Navigator), 120, 36);
        let text = frame_text(&frame);
        assert!(text.contains("alpha · 1 panes"));
        assert!(!text.contains("placeholder"));
    }

    #[test]
    fn b2_confirm_close_names_the_same_workspace() {
        let (_, frame) =
            assert_full_frame_contract(|| overlay_state(crate::app::Mode::ConfirmClose), 120, 36);
        assert!(frame_text(&frame).contains("alpha"));
    }

    #[test]
    fn b3_mobile_navigate_switcher_content_matches() {
        let (client, frame) =
            assert_full_frame_contract(|| overlay_state(crate::app::Mode::Navigate), 40, 24);
        assert_eq!(client.view.layout, ViewLayout::Mobile);
        assert!(frame_text(&frame).contains("alpha"));
    }

    /// An overlay drawn over the pane must survive the pane content.
    ///
    /// The client has no PTYs, so pane cells arrive from the server as a
    /// finished frame. Compositing that frame *over* the rendered chrome put it
    /// above everything the client had drawn inside the pane rectangle —
    /// context menus, dialogs and dimming were rendered and then erased, which
    /// is why they never appeared. The pane now goes in as a backdrop at the
    /// point panes are drawn, leaving every later overlay on top.
    #[test]
    fn an_overlay_survives_the_pane_backdrop() {
        let mut state = overlay_state(crate::app::Mode::ContextMenu);
        let area = Rect::new(0, 0, 120, 36);

        // A backdrop that would obliterate anything it is painted over.
        let mut server_pane = AppState::projected();
        crate::ui::compute_view_without_resizing_panes(
            &mut state,
            &TerminalRuntimeRegistry::new(),
            area,
        );
        let pane_area = state.view.terminal_area;
        let _ = &mut server_pane;
        let mut filled =
            ratatui::buffer::Buffer::empty(Rect::new(0, 0, pane_area.width, pane_area.height));
        for y in 0..pane_area.height {
            for x in 0..pane_area.width {
                filled[(x, y)].set_symbol("\u{2588}");
            }
        }
        let backdrop =
            crate::protocol::FrameData::from_ratatui_buffer_with_hyperlinks(&filled, None, &[]);

        let with_backdrop = super::render_client_frame_over(
            &mut state,
            &TerminalRuntimeRegistry::new(),
            area,
            Some(&backdrop),
        );

        // The menu is drawn inside the pane rectangle, so if the backdrop won
        // there would be nothing but block characters there.
        let mut menu_cells = 0usize;
        for y in pane_area.y..pane_area.y + pane_area.height {
            for x in pane_area.x..pane_area.x + pane_area.width {
                if with_backdrop[(x, y)].symbol() != "\u{2588}" {
                    menu_cells += 1;
                }
            }
        }
        assert!(
            menu_cells > 0,
            "the context menu was completely painted over by the pane backdrop"
        );

        // And the backdrop must still be visible where no overlay covers it,
        // or this would pass by simply ignoring the pane.
        let mut backdrop_cells = 0usize;
        for y in pane_area.y..pane_area.y + pane_area.height {
            for x in pane_area.x..pane_area.x + pane_area.width {
                if with_backdrop[(x, y)].symbol() == "\u{2588}" {
                    backdrop_cells += 1;
                }
            }
        }
        assert!(
            backdrop_cells > 0,
            "the pane backdrop never reached the frame at all"
        );
    }

    /// Unfocused panes must dim on a client that owns no PTYs.
    ///
    /// The dim was applied inside the `if let Some(runtime)` arm of
    /// `render_panes`, so a client with no runtimes skipped it entirely and
    /// every pane looked focused. It now applies to the backdrop on the same
    /// A picture the client did not draw is tinted as one piece.
    ///
    /// Whether to dim depends on the mode this client is in, which the server
    /// does not know, so the client applies it. Which rectangle each pane
    /// occupies is the picture's business, and the client's own answer to that
    /// has proven able to disagree — leaving a lighter band down one side of a
    /// dimmed pane at the width of some earlier divider position.
    ///
    /// The focused pane loses its bright patch. The cue survives anyway: the
    /// picture already draws that pane's border in the accent colour.
    #[test]
    fn a_backdrop_is_dimmed_as_one_piece() {
        let mut state = state();
        state.workspaces[0].test_split(ratatui::layout::Direction::Horizontal);
        state.ensure_test_terminals();
        // Dimming is for when the terminal is not the active surface.
        state.mode = crate::app::Mode::Navigate;

        let area = Rect::new(0, 0, 120, 36);
        crate::ui::compute_view_without_resizing_panes(
            &mut state,
            &TerminalRuntimeRegistry::new(),
            area,
        );
        let pane_area = state.view.terminal_area;
        let backdrop = crate::protocol::FrameData::from_ratatui_buffer_with_hyperlinks(
            &ratatui::buffer::Buffer::filled(
                Rect::new(0, 0, pane_area.width, pane_area.height),
                ratatui::buffer::Cell::new("x"),
            ),
            None,
            &[],
        );

        let rendered = super::render_client_frame_over(
            &mut state,
            &TerminalRuntimeRegistry::new(),
            area,
            Some(&backdrop),
        );

        // Both panes, not just the unfocused one: the tint no longer depends
        // on where this client thinks the divider is.
        for info in &state.view.pane_infos {
            let probe = (
                info.inner_rect.x + info.inner_rect.width / 2,
                info.inner_rect.y + info.inner_rect.height / 2,
            );
            assert!(
                rendered[probe]
                    .modifier
                    .contains(ratatui::style::Modifier::DIM),
                "pane at {:?} escaped the tint",
                info.inner_rect
            );
        }

        // And the column beside the divider, which is where the band appeared.
        let widest = state
            .view
            .pane_infos
            .iter()
            .map(|info| info.inner_rect)
            .max_by_key(|rect| rect.x)
            .expect("two panes");
        let edge = (widest.x - 1, widest.y + 1);
        assert!(
            rendered[edge]
                .modifier
                .contains(ratatui::style::Modifier::DIM),
            "the divider's own column has to be tinted with everything else"
        );
    }

    #[test]
    fn terminal_mode_renders_no_overlay() {
        let (_, frame) =
            assert_full_frame_contract(|| overlay_state(crate::app::Mode::Terminal), 120, 36);
        let text = frame_text(&frame);
        for marker in ["NAVIGATE", "PREFIX", "COPY", "RESIZE", "search panes"] {
            assert!(!text.contains(marker));
        }
    }

    #[test]
    fn animation_compares_equal_at_a_fixed_tick_and_differs_across_ticks() {
        let spinner_state = |tick| {
            let mut state = state();
            let pane = state.workspaces[0].tabs[0].root_pane;
            let terminal_id = state.workspaces[0].tabs[0].panes[&pane]
                .attached_terminal_id
                .clone();
            let terminal = state
                .terminals
                .get_mut(&terminal_id)
                .expect("spinner terminal");
            terminal.detected_agent = Some(Agent::Codex);
            terminal.state = AgentState::Working;
            state.mode = crate::app::Mode::Navigator;
            state
                .navigator
                .expanded_workspaces
                .insert(state.workspaces[0].id.clone());
            state.spinner_tick = tick;
            state
        };

        let (_, fixed) = assert_full_frame_contract(|| spinner_state(3), 120, 36);
        let mut next = spinner_state(11);
        let next = client_snapshot(&mut next, 120, 36);
        assert!(
            !crate::ui::determinism::differing_rows(&fixed, &next).is_empty(),
            "the working-agent spinner should advance"
        );
    }

    #[test]
    #[ignore = "manual Phase 2 transport benchmark"]
    fn benchmark_full_frame_against_pane_only_at_sixteen_panes() {
        // This reproduces the D11 decision gate. Keep it ignored because it is
        // a release-mode comparison, not a stable wall-clock assertion.
        use std::hint::black_box;
        use std::time::Instant;

        let mut benchmark_state = state();
        for index in 1..16 {
            let direction = if index % 2 == 0 {
                ratatui::layout::Direction::Horizontal
            } else {
                ratatui::layout::Direction::Vertical
            };
            benchmark_state.workspaces[0].test_split(direction);
        }
        let area = Rect::new(0, 0, 200, 60);
        let runtimes = TerminalRuntimeRegistry::new();
        let iterations = 300u32;

        let render_started = Instant::now();
        let mut full_buffer = ratatui::buffer::Buffer::empty(area);
        for _ in 0..iterations {
            full_buffer = black_box(render_client_frame_over(
                &mut benchmark_state,
                &runtimes,
                area,
                None,
            ));
        }
        let render_elapsed = render_started.elapsed();
        let pane_area = benchmark_state.view.terminal_area;
        let pane_buffer =
            ratatui::buffer::Buffer::empty(Rect::new(0, 0, pane_area.width, pane_area.height));
        let full_frame = crate::protocol::FrameData::from_ratatui_buffer(&full_buffer, None);
        let pane_frame = crate::protocol::FrameData::from_ratatui_buffer(&pane_buffer, None);

        fn round_trip(frame: &crate::protocol::FrameData, iterations: u32) -> std::time::Duration {
            let started = Instant::now();
            for _ in 0..iterations {
                let message = crate::protocol::ServerMessage::Frame(frame.clone());
                let mut bytes = Vec::new();
                crate::protocol::write_message(&mut bytes, &message).expect("encode frame");
                let decoded: crate::protocol::ServerMessage = crate::protocol::read_message(
                    &mut bytes.as_slice(),
                    crate::protocol::MAX_FRAME_SIZE,
                )
                .expect("decode frame");
                black_box(decoded);
            }
            started.elapsed()
        }

        let full_elapsed = round_trip(&full_frame, iterations);
        let pane_elapsed = round_trip(&pane_frame, iterations);
        let per_frame_ms =
            |elapsed: std::time::Duration| elapsed.as_secs_f64() * 1000.0 / f64::from(iterations);
        let pane_ms = per_frame_ms(pane_elapsed);
        let full_ms = per_frame_ms(full_elapsed);
        let overhead_percent = if pane_ms == 0.0 {
            0.0
        } else {
            (full_ms - pane_ms) * 100.0 / pane_ms
        };
        eprintln!(
            "sixteen panes at 200x60: local_render={:.3}ms/frame, pane_only={pane_ms:.3}ms/frame, full_frame={full_ms:.3}ms/frame, full_overhead={overhead_percent:.1}%",
            per_frame_ms(render_elapsed),
        );
    }
}
