//! Shared wire protocol and presentation encoding code.

pub(crate) mod frame_delta;
pub(crate) mod render_ansi;
mod wire;

pub use wire::*;
