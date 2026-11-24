//! Wayland backend for the beer terminal.
//!
//! Implements the [`beer_window`] contract: owns the sctk connection, the
//! calloop event loop, the surfaces and shm buffers, and drives a
//! [`beer_window::App`] by translating Wayland input and lifecycle events into
//! `App` calls. The app performs platform actions back through the
//! `WindowCtx` this backend supplies.

mod ctx;
mod handlers;
mod handlers_dispatch;
mod ime;
mod present;
mod run;
mod state;

pub use run::run;

/// Identify the compositor instance for daemon discovery without connecting.
#[must_use]
pub fn instance_name() -> String {
  use std::env;

  env::var("WAYLAND_DISPLAY").unwrap_or_else(|_| "wayland-0".into())
}
