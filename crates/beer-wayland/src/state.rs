//! Wayland objects and the application driven by the backend.

use std::collections::HashMap;

use beer_window::{App, WindowId};
use calloop::{LoopHandle, RegistrationToken};
use wayland_client::{
  QueueHandle,
  protocol::{wl_shm::WlShm, wl_surface::WlSurface},
};

use crate::{
  input::{InputProtocols, SeatData},
  selection::SelectionProtocols,
  window::{Output, PlatformWindow, Shell},
};

/// Platform state exposed to application callbacks through `WindowCtx`.
pub struct Platform {
  pub loop_handle: LoopHandle<'static, WaylandState>,
  pub qh:          QueueHandle<WaylandState>,
  pub shm:         WlShm,
  pub shell:       Shell,
  pub selections:  SelectionProtocols,
  pub input:       InputProtocols,

  pub outputs:     Vec<Output>,
  pub seats:       Vec<SeatData>,
  /// Registry name of the seat that last interacted with one of our surfaces.
  pub active_seat: Option<u32>,

  pub windows:        Vec<PlatformWindow>,
  pub next_window_id: u64,

  /// App-registered sources, indexed by the token passed to the app.
  pub sources: HashMap<u64, RegistrationToken>,

  pub exit:      bool,
  pub exit_code: u8,
}

pub struct WaylandState {
  pub app:  Box<dyn App>,
  pub plat: Platform,
}

impl Platform {
  pub fn window_index(&self, id: WindowId) -> Option<usize> {
    self.windows.iter().position(|window| window.id == id)
  }

  pub fn window_id_for_surface(&self, surface: &WlSurface) -> Option<WindowId> {
    self
      .windows
      .iter()
      .find(|window| &window.surface == surface)
      .map(|window| window.id)
  }

  pub const fn alloc_window_id(&mut self) -> WindowId {
    let id = WindowId(self.next_window_id);
    self.next_window_id += 1;
    id
  }
}
