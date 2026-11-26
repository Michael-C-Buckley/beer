//! The internals of the `beer` binary, split out so the benchmarks can reach
//! them. Not a stable API.
#![expect(
  clippy::must_use_candidate,
  clippy::missing_errors_doc,
  reason = "not a public API"
)]

mod app;
mod bindings;
mod config;
mod font;
mod graphics;
mod grid;
mod pty;
mod render;
mod theme;
mod vt;

use beer_ipc as ipc;

pub use crate::{app::App, config::Config};

/// What `benches/` uses.
#[doc(hidden)]
pub mod bench {
  pub use crate::{
    config::Subpixel,
    font::{FontOptions, Fonts},
    grid::Grid,
    render::{Frame, Renderer},
    vt::Term,
  };
}
