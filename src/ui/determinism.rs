//! Whether a rendered frame can be compared against a recorded baseline.
//!
//! Plan criterion 10 wants `SemanticFrame` clients pinned against a baseline,
//! and the plan gates Phase 3 on whether building that is affordable. This
//! module answers that by construction rather than by estimate.
//!
//! The answer turns out to be cheap, for a structural reason:
//! `ui::render(app: &AppState, frame)` takes only `&AppState`, so a frame is a
//! pure function of state. Nothing in rendering reads a clock, spawns work or
//! touches a PTY — anything time-varying has already been folded into state by
//! the runtime before rendering sees it. Pinning those fields is therefore the
//! whole harness; there is no need to stub git, fake detection or intercept
//! time.
//!
//! What *is* needed is knowing which fields vary, because those are exactly the
//! allowlist criterion 10 asks for.

// Phase 1 deliberately compiles this gate in production before Phase 2 makes
// the client-render comparison its first production caller.
#![allow(dead_code)]

use crate::app::AppState;
use crate::terminal::TerminalRuntimeRegistry;
use ratatui::style::{Color, Modifier};

/// One cell's complete semantic render identity.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SemanticCell {
    pub symbol: String,
    pub fg: Color,
    pub bg: Color,
    pub modifiers: Modifier,
}

/// A fixed-size frame. Rows retain trailing blank cells so width and height
/// mismatches cannot be hidden by text normalisation.
pub type SemanticFrame = Vec<Vec<SemanticCell>>;

/// State that changes on its own between otherwise identical frames.
///
/// Pinning these makes a render reproducible. Each one is listed because it
/// varies with time rather than with what the user did.
#[derive(Debug, Clone, Copy, Default)]
pub struct TimeVarying {
    /// Drives spinner animation frames (`ui::spinner_frame`).
    pub spinner_tick: u32,
}

/// Pins everything that would otherwise drift between two renders of the same
/// session.
pub fn pin(state: &mut AppState, values: TimeVarying) {
    state.spinner_tick = values.spinner_tick;
}

/// Renders with an empty runtime registry.
///
/// Computes layout first. `render` only draws — it reads geometry that
/// `compute_view` produced — so rendering a state that has never been laid out
/// yields a blank frame. A baseline built that way would compare empty buffers
/// and pass no matter what changed, which is how this was found.
pub fn snapshot(state: &mut AppState, width: u16, height: u16) -> SemanticFrame {
    let terminal_runtimes = TerminalRuntimeRegistry::new();
    snapshot_with_runtimes(state, &terminal_runtimes, width, height)
}

/// Renders to a fixed-size semantic buffer with the supplied server runtimes.
pub fn snapshot_with_runtimes(
    state: &mut AppState,
    terminal_runtimes: &TerminalRuntimeRegistry,
    width: u16,
    height: u16,
) -> SemanticFrame {
    super::compute_view_without_resizing_panes(
        state,
        terminal_runtimes,
        ratatui::layout::Rect::new(0, 0, width, height),
    );

    let backend = ratatui::backend::TestBackend::new(width, height);
    let mut terminal = infallible(ratatui::Terminal::new(backend));
    infallible(
        terminal.draw(|frame| super::render_with_runtime_registry(state, terminal_runtimes, frame)),
    );
    let buffer = terminal.backend().buffer();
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

fn infallible<T>(result: Result<T, std::convert::Infallible>) -> T {
    match result {
        Ok(value) => value,
        Err(never) => match never {},
    }
}

/// Row indices where two snapshots differ.
pub fn differing_rows(left: &SemanticFrame, right: &SemanticFrame) -> Vec<usize> {
    assert_eq!(
        left.len(),
        right.len(),
        "snapshot heights differ: left={}, right={}",
        left.len(),
        right.len()
    );
    left.iter()
        .zip(right)
        .enumerate()
        .filter_map(|(index, (a, b))| (a != b).then_some(index))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::PaneId;
    use crate::terminal::TerminalId;
    use crate::workspace::{Tab, Workspace};

    fn session() -> AppState {
        let mut state = AppState::test_new();
        state.workspaces.push(Workspace::test_new("alpha"));
        state.workspaces.push(Workspace::test_new("beta"));
        state.active = Some(0);
        pin(&mut state, TimeVarying::default());
        state
    }

    #[test]
    fn projected_state_with_workspace_renders_without_a_pty() {
        let pane_id = PaneId::alloc();
        let tab = Tab::projected(1, pane_id, TerminalId::alloc());
        let workspace = Workspace::projected(
            "projected-workspace".to_string(),
            Some("projected".to_string()),
            std::path::PathBuf::from("/projected"),
            vec![tab],
            0,
        )
        .expect("a projected workspace with one tab is valid");
        let mut state = AppState::projected();
        state.workspaces.push(workspace);
        state.active = Some(0);

        let frame = snapshot(&mut state, 100, 30);

        assert!(
            frame.iter().any(|row| row
                .iter()
                .map(|cell| cell.symbol.as_str())
                .collect::<String>()
                .contains("projected")),
            "a PTY-free projected workspace should be visible in the rendered chrome"
        );
    }

    #[test]
    fn empty_projected_payload_renders_without_panicking() {
        let mut state = AppState::projected();

        let frame = snapshot(&mut state, 100, 30);

        assert_eq!(frame.len(), 30);
    }

    /// The result that decides whether criterion 10 is affordable: with
    /// time-varying state pinned, the same session renders identically every
    /// time. No stubbing of git, detection or clocks was required.
    #[test]
    fn a_pinned_session_renders_identically_twice() {
        let mut state = session();
        let first = snapshot(&mut state, 100, 30);
        let second = snapshot(&mut state, 100, 30);
        assert_eq!(
            differing_rows(&first, &second),
            Vec::<usize>::new(),
            "rendering is a pure function of state, so two renders must match"
        );
    }

    /// Rendering must not mutate what it draws from. If it did, a baseline
    /// comparison would be measuring the renderer's side effects.
    #[test]
    fn rendering_does_not_disturb_the_state_it_draws() {
        let mut before = session();
        let mut after = {
            let mut state = session();
            let _ = snapshot(&mut state, 100, 30);
            state
        };
        assert_eq!(
            snapshot(&mut before, 100, 30),
            snapshot(&mut after, 100, 30),
            "a rendered state must still render the same afterwards"
        );
    }

    /// The allowlist criterion 10 asks for: which cells legitimately differ
    /// between frames. Established by varying the tick rather than assumed.
    #[test]
    fn only_the_spinner_tick_varies_on_its_own() {
        let mut state = session();
        pin(&mut state, TimeVarying { spinner_tick: 0 });
        let at_zero = snapshot(&mut state, 100, 30);

        for tick in 1..8u32 {
            pin(&mut state, TimeVarying { spinner_tick: tick });
            let at_tick = snapshot(&mut state, 100, 30);
            let differing = differing_rows(&at_zero, &at_tick);
            assert!(
                differing.len() <= 4,
                "spinner animation should touch a handful of rows, not the frame: \
                 tick {tick} differed on {differing:?}"
            );
        }
    }

    /// Different sessions must produce different frames, or the comparison
    /// above would pass for the wrong reason.
    #[test]
    fn the_snapshot_actually_reflects_the_session() {
        let mut one = session();
        let mut two = session();
        two.workspaces.push(Workspace::test_new("gamma"));

        assert_ne!(
            snapshot(&mut one, 100, 30),
            snapshot(&mut two, 100, 30),
            "an extra workspace must be visible, or the harness sees nothing"
        );
    }

    #[test]
    fn snapshots_are_the_size_they_were_asked_for() {
        let mut state = session();
        let rows = snapshot(&mut state, 80, 24);
        assert_eq!(rows.len(), 24);
        assert!(rows.iter().all(|row| row.len() == 80));
    }

    #[test]
    #[should_panic(expected = "snapshot heights differ")]
    fn differing_rows_rejects_height_mismatches() {
        let mut state = session();
        let short = snapshot(&mut state, 80, 23);
        let tall = snapshot(&mut state, 80, 24);
        differing_rows(&short, &tall);
    }

    #[test]
    fn semantic_snapshot_captures_cell_styles() {
        let mut state = session();
        let frame = snapshot(&mut state, 100, 30);
        assert!(frame.iter().flatten().any(|cell| {
            cell.fg != Color::Reset
                || cell.bg != Color::Reset
                || cell.modifiers != Modifier::empty()
        }));
    }

    #[test]
    fn empty_registry_wrapper_matches_explicit_empty_registry() {
        let mut wrapped_state = session();
        let mut explicit_state = session();
        let wrapped = snapshot(&mut wrapped_state, 100, 30);
        let explicit = snapshot_with_runtimes(
            &mut explicit_state,
            &TerminalRuntimeRegistry::new(),
            100,
            30,
        );
        assert_eq!(wrapped, explicit);
    }

    #[test]
    fn projected_and_server_chrome_match_outside_terminal_at_three_sizes() {
        use crate::client::projection::{merge_sessions, project_session, ProjectionIds};
        use crate::client::session_model::SessionModel;
        use serde_json::json;

        let workspace_info = serde_json::from_value(json!({
            "workspace_id": "ws", "number": 1, "label": "alpha", "focused": true,
            "pane_count": 1, "tab_count": 1, "active_tab_id": "ws:tab",
            "agent_status": "unknown", "cwd": "/projected"
        }))
        .expect("workspace fixture");
        let tab_info = serde_json::from_value(json!({
            "tab_id": "ws:tab", "workspace_id": "ws", "number": 1, "label": "1",
            "focused": true, "pane_count": 1, "agent_status": "unknown"
        }))
        .expect("tab fixture");
        let pane_info = serde_json::from_value(json!({
            "pane_id": "1", "terminal_id": "terminal-1", "workspace_id": "ws",
            "tab_id": "ws:tab", "focused": true, "cwd": "/projected",
            "agent_status": "unknown", "revision": 0
        }))
        .expect("pane fixture");
        let mut model = SessionModel::new();
        model.reset_to_snapshot(
            vec![workspace_info],
            vec![tab_info],
            vec![pane_info],
            Vec::new(),
        );

        for (width, height) in [(80, 24), (120, 36), (200, 55)] {
            let server_pane = PaneId::alloc();
            let server_tab = Tab::projected(1, server_pane, TerminalId::alloc());
            let mut server_workspace =
                Workspace::projected("ws".into(), None, "/projected".into(), vec![server_tab], 0)
                    .expect("server workspace fixture");
            server_workspace.apply_projected_chrome(
                "alpha".into(),
                None,
                None,
                None,
                std::collections::HashMap::new(),
            );
            let mut server = AppState::projected();
            server.workspaces.push(server_workspace);
            server.active = Some(0);

            let projected = project_session("local", &model, &mut ProjectionIds::default());
            let mut client = merge_sessions(vec![("local".into(), projected)], "local").merged;
            let server_frame =
                snapshot_with_runtimes(&mut server, &TerminalRuntimeRegistry::new(), width, height);
            let client_frame =
                snapshot_with_runtimes(&mut client, &TerminalRuntimeRegistry::new(), width, height);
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
        }
    }
}
