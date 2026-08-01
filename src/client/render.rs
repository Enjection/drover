//! Rendering projected client state with the standard application renderer.

use ratatui::layout::Rect;

use crate::app::AppState;
use crate::terminal::TerminalRuntimeRegistry;

/// Compute client-owned geometry and render a full local frame.
pub fn render_client_frame(
    state: &mut AppState,
    terminal_runtimes: &TerminalRuntimeRegistry,
    area: Rect,
) -> ratatui::buffer::Buffer {
    crate::ui::compute_view_without_resizing_panes(state, terminal_runtimes, area);
    let backend = ratatui::backend::TestBackend::new(area.width, area.height);
    let mut terminal = infallible(ratatui::Terminal::new(backend));
    infallible(
        terminal
            .draw(|frame| crate::ui::render_with_runtime_registry(state, terminal_runtimes, frame)),
    );
    terminal.backend().buffer().clone()
}

fn infallible<T>(result: Result<T, std::convert::Infallible>) -> T {
    match result {
        Ok(value) => value,
        Err(never) => match never {},
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::PaneId;
    use crate::terminal::TerminalId;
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
            let buffer = render_client_frame(&mut shared_state, &runtimes, area);

            assert_eq!(
                shared_state.view, server_view,
                "ViewState differs at {width}x{height}"
            );
            assert_eq!(buffer.area, area);
        }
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
            full_buffer = black_box(render_client_frame(&mut benchmark_state, &runtimes, area));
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
