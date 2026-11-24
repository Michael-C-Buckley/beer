//! Seat-scoped Wayland input and selection serials.

mod keyboard;
mod pointer;
mod touch;

use beer_window::{ImeEvent, PointerEvent, WindowId};
use wayland_client::{
  Connection,
  Dispatch,
  Proxy,
  QueueHandle,
  WEnum,
  globals::GlobalList,
  protocol::wl_seat::{self, WlSeat},
};
use wayland_protocols::wp::cursor_shape::v1::client::wp_cursor_shape_manager_v1 as cursor_shape;

use self::{keyboard::Keyboard, pointer::Pointer, touch::Touch};
use crate::{
  ime::{TextInput, TextInputGlobal},
  run::bind_global,
  selection::SeatClipboard,
  state::{Platform, WaylandState},
};

type CursorShapes = cursor_shape::WpCursorShapeManagerV1;

pub struct InputProtocols {
  cursor_shape: Option<CursorShapes>,
  text_input:   Option<TextInputGlobal>,
}

impl InputProtocols {
  pub(crate) fn bind(
    globals: &GlobalList,
    qh: &QueueHandle<WaylandState>,
  ) -> Self {
    Self {
      cursor_shape: bind_global(globals, qh),
      text_input:   bind_global(globals, qh),
    }
  }
}

wayland_client::delegate_noop!(WaylandState: ignore CursorShapes);

pub struct SeatData {
  /// Registry global name, stable when other seats are removed.
  pub name:       u32,
  pub seat:       WlSeat,
  /// Input serial used to claim clipboard or primary selection on this seat.
  pub serial:     Option<u32>,
  pub clipboard:  SeatClipboard,
  pub text_input: Option<TextInput>,
  keyboard:       Option<Keyboard>,
  pointer:        Option<Pointer>,
  touch:          Option<Touch>,
}

impl Platform {
  pub fn add_seat(&mut self, seat_name: u32, seat: WlSeat) {
    self.seats.push(SeatData {
      name: seat_name,
      serial: None,
      clipboard: SeatClipboard::new(self, &seat),
      seat,
      text_input: None,
      keyboard: None,
      pointer: None,
      touch: None,
    });
  }

  pub(crate) fn seat_slot(&self, seat_name: u32) -> Option<usize> {
    self.seats.iter().position(|seat| seat.name == seat_name)
  }

  pub fn clear_input_window(&mut self, id: WindowId) {
    for seat in &mut self.seats {
      if let Some(keyboard) = &mut seat.keyboard
        && keyboard.focus == Some(id)
      {
        keyboard.clear_focus(&self.loop_handle);
      }

      if let Some(pointer) = &mut seat.pointer {
        pointer.clear_window(id);
      }
      if let Some(touch) = &mut seat.touch {
        touch.clear_window(id);
      }

      if let Some(input) = &mut seat.text_input
        && input.focus() == Some(id)
      {
        input.leave();
      }
    }
  }
}

impl WaylandState {
  pub fn remove_seat(&mut self, seat_name: u32) {
    let Some(seat_index) = self.plat.seat_slot(seat_name) else {
      return;
    };
    self.remove_keyboard(seat_index);
    self.remove_pointer(seat_index);
    self.remove_touch(seat_index);

    let seat = self.plat.seats.remove(seat_index);
    if self.plat.active_seat == Some(seat_name) {
      self.plat.active_seat = None;
    }
    seat.clipboard.destroy();
    if seat.seat.version() >= wl_seat::REQ_RELEASE_SINCE {
      seat.seat.release();
    }
  }

  fn keyboard_focus_lost(&mut self, id: WindowId) {
    if !self.keyboard_focused(id) {
      self.app.on_focus(&mut self.plat, id, false);
    }
  }

  fn keyboard_focused(&self, id: WindowId) -> bool {
    self.plat.seats.iter().any(|seat| {
      seat.keyboard.as_ref().and_then(|keyboard| keyboard.focus) == Some(id)
    })
  }

  fn remove_keyboard(&mut self, seat_index: usize) {
    let seat = &mut self.plat.seats[seat_index];
    let focus = seat.keyboard.take().and_then(|mut keyboard| {
      let focus = keyboard.focus;
      keyboard.release(&self.plat.loop_handle);
      focus
    });
    let ime_focus = seat.text_input.take().and_then(|input| {
      let focus = input.focus();
      input.destroy();
      focus
    });

    if let Some(id) = focus {
      self.keyboard_focus_lost(id);
    }
    if let Some(id) = ime_focus {
      self.app.on_ime(&mut self.plat, id, ImeEvent::Disable);
    }
  }

  fn remove_pointer(&mut self, seat_index: usize) {
    let seat = &mut self.plat.seats[seat_index];
    let Some(pointer) = seat.pointer.take() else {
      return;
    };
    let focus = pointer.cursor_window();
    pointer.release();

    if let Some(id) = focus {
      let mods = seat.modifiers();
      self
        .app
        .on_pointer(&mut self.plat, id, PointerEvent::Leave, mods);
    }
  }
}

impl SeatData {
  fn modifiers(&self) -> beer_window::Modifiers {
    self
      .keyboard
      .as_ref()
      .map_or_else(Default::default, Keyboard::modifiers)
  }
}

impl Dispatch<WlSeat, u32> for WaylandState {
  fn event(
    state: &mut Self,
    proxy: &WlSeat,
    event: wl_seat::Event,
    &seat_name: &u32,
    _: &Connection,
    qh: &QueueHandle<Self>,
  ) {
    let wl_seat::Event::Capabilities {
      capabilities: WEnum::Value(caps),
    } = event
    else {
      return;
    };
    let Some(seat_index) = state.plat.seat_slot(seat_name) else {
      return;
    };
    if state.plat.seats[seat_index].seat != *proxy {
      return;
    }

    if caps.contains(wl_seat::Capability::Keyboard) {
      let seat = &mut state.plat.seats[seat_index];
      seat.keyboard.get_or_insert_with(|| {
        Keyboard::new(proxy.get_keyboard(qh, seat_name))
      });
      if seat.text_input.is_none()
        && let Some(manager) = &state.plat.input.text_input
      {
        seat.text_input =
          Some(TextInput::new(manager.get_text_input(proxy, qh, seat_name)));
      }
    } else {
      state.remove_keyboard(seat_index);
    }

    if caps.contains(wl_seat::Capability::Pointer) {
      let seat = &mut state.plat.seats[seat_index];
      let pointer = seat
        .pointer
        .get_or_insert_with(|| Pointer::new(proxy.get_pointer(qh, seat_name)));
      if let Some(manager) = &state.plat.input.cursor_shape {
        pointer.ensure_shape_device(manager, qh, seat_name);
      }
    } else {
      state.remove_pointer(seat_index);
    }

    if caps.contains(wl_seat::Capability::Touch) {
      state.plat.seats[seat_index]
        .touch
        .get_or_insert_with(|| Touch::new(proxy.get_touch(qh, seat_name)));
    } else {
      state.remove_touch(seat_index);
    }
  }
}
