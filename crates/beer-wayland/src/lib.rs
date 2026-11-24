//! Wayland backend for the beer terminal.
//!
//! Implements the [`beer_window`] contract: owns the compositor connection,
//! calloop event loop, surfaces and shared-memory buffers, and drives a
//! [`beer_window::App`] by translating Wayland input and lifecycle events into
//! `App` calls. The app performs platform actions back through the
//! `WindowCtx` this backend supplies.

mod ctx;
mod ime;
mod input;
mod present;
mod run;
mod selection;
mod state;
mod window;

pub use run::run;

/// Identify the compositor instance for daemon discovery without connecting.
#[must_use]
pub fn instance_name() -> String {
  use std::env;

  env::var("WAYLAND_DISPLAY").unwrap_or_else(|_| "wayland-0".into())
}
