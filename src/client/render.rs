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
}
