//! Pointer frames and cursor serials.

use std::mem;

use beer_window::{CursorIcon, PointerButton, PointerEvent, Scroll, WindowId};
use wayland_client::{
  Connection,
  Dispatch,
  Proxy,
  QueueHandle,
  WEnum,
  protocol::wl_pointer::{self, Axis, ButtonState, Event, WlPointer},
};
use wayland_protocols::wp::cursor_shape::v1::client::wp_cursor_shape_device_v1::{
  self, Shape, WpCursorShapeDeviceV1,
};

use super::CursorShapes;
use crate::state::{Platform, WaylandState};

pub(super) struct Pointer {
  proxy:        WlPointer,
  shape_device: Option<WpCursorShapeDeviceV1>,
  wire_focus:   Option<WindowId>,
  position:     (f64, f64),
  // Advance this focus and its enter serial just before delivering the
  // event. Cursor requests from callbacks must not use a later queued enter.
  cursor_focus: Option<(WindowId, u32)>,
  pending:      Vec<Packet>,
  axis_packet:  Option<usize>,
}

struct Packet {
  window: WindowId,
  event:  PacketKind,
}

enum PacketKind {
  Input {
    event:  PointerEvent,
    serial: Option<u32>,
  },
  Axis {
    x:          f64,
    y:          f64,
    horizontal: AxisDelta,
    vertical:   AxisDelta,
  },
}

#[derive(Default)]
struct AxisDelta {
  absolute: f64,
  discrete: f64,
  value120: f64,
}

impl AxisDelta {
  fn amount(&self) -> f64 {
    if self.value120 != 0.0 {
      self.value120 / 120.0
    } else if self.discrete != 0.0 {
      self.discrete
    } else {
      self.absolute
    }
  }
}

impl Pointer {
  pub(super) const fn new(proxy: WlPointer) -> Self {
    Self {
      proxy,
      shape_device: None,
      wire_focus: None,
      position: (0.0, 0.0),
      cursor_focus: None,
      pending: Vec::new(),
      axis_packet: None,
    }
  }

  pub(super) fn ensure_shape_device(
    &mut self,
    manager: &CursorShapes,
    qh: &QueueHandle<WaylandState>,
    seat_name: u32,
  ) {
    self
      .shape_device
      .get_or_insert_with(|| manager.get_pointer(&self.proxy, qh, seat_name));
  }

  pub(super) fn release(self) {
    if let Some(shape) = self.shape_device {
      shape.destroy();
    }
    if self.proxy.version() >= wl_pointer::REQ_RELEASE_SINCE {
      self.proxy.release();
    }
  }

  pub(super) fn cursor_window(&self) -> Option<WindowId> {
    self.cursor_focus.map(|(id, _)| id)
  }

  pub(super) fn clear_window(&mut self, id: WindowId) {
    if self.wire_focus == Some(id) {
      self.wire_focus = None;
    }
    if self.cursor_window() == Some(id) {
      self.cursor_focus = None;
    }

    // A frame can be queued across calloop turns. Keep the scroll packet's
    // index valid when removing packets for a window that has just closed.
    let mut index = 0;
    let mut retained = 0;
    self.pending.retain(|packet| {
      let keep = packet.window != id;
      if self.axis_packet == Some(index) {
        self.axis_packet = keep.then_some(retained);
      }
      index += 1;
      retained += usize::from(keep);
      keep
    });
  }

  fn queue(&mut self, event: PointerEvent, serial: Option<u32>) {
    if let Some(window) = self.wire_focus {
      self.pending.push(Packet {
        window,
        event: PacketKind::Input { event, serial },
      });
    }
  }

  fn axis_delta(&mut self, axis: WEnum<Axis>) -> Option<&mut AxisDelta> {
    let horizontal_axis = match axis {
      WEnum::Value(Axis::HorizontalScroll) => true,
      WEnum::Value(Axis::VerticalScroll) => false,
      _ => return None,
    };
    let window = self.wire_focus?;
    let index = self.axis_packet.unwrap_or_else(|| {
      let index = self.pending.len();
      self.pending.push(Packet {
        window,
        event: PacketKind::Axis {
          x:          self.position.0,
          y:          self.position.1,
          horizontal: AxisDelta::default(),
          vertical:   AxisDelta::default(),
        },
      });
      self.axis_packet = Some(index);
      index
    });
    let PacketKind::Axis {
      horizontal,
      vertical,
      ..
    } = &mut self.pending.get_mut(index)?.event
    else {
      return None;
    };
    Some(if horizontal_axis {
      horizontal
    } else {
      vertical
    })
  }

  fn set_cursor(&self, id: WindowId, icon: CursorIcon) {
    let Some((window, enter_serial)) = self.cursor_focus else {
      return;
    };
    if window != id {
      return;
    }
    let shape = match icon {
      CursorIcon::Default => Shape::Default,
      CursorIcon::Text => Shape::Text,
      CursorIcon::Pointer => Shape::Pointer,
      CursorIcon::Hidden => {
        self.proxy.set_cursor(enter_serial, None, 0, 0);
        return;
      },
    };
    if let Some(device) = &self.shape_device {
      device.set_shape(enter_serial, shape);
    }
  }
}

impl Packet {
  fn apply(
    self,
    pointer: &mut Pointer,
    selection_serial: &mut Option<u32>,
  ) -> PointerEvent {
    let window = self.window;
    let (event, serial) = match self.event {
      PacketKind::Input { event, serial } => (event, serial),
      PacketKind::Axis {
        x,
        y,
        horizontal,
        vertical,
      } => {
        return PointerEvent::Axis {
          x,
          y,
          scroll: Scroll {
            dx:       horizontal.amount(),
            dy:       vertical.amount(),
            discrete: vertical.value120 != 0.0 || vertical.discrete != 0.0,
          },
        };
      },
    };
    match event {
      PointerEvent::Enter { .. } => {
        pointer.cursor_focus = serial.map(|serial| (window, serial));
      },
      PointerEvent::Leave if pointer.cursor_window() == Some(window) => {
        pointer.cursor_focus = None;
      },
      PointerEvent::Press { .. } | PointerEvent::Release { .. } => {
        *selection_serial = serial;
      },
      _ => {},
    }
    event
  }
}

impl Platform {
  pub fn set_pointer_cursor(&self, id: WindowId, icon: CursorIcon) {
    for pointer in self.seats.iter().filter_map(|seat| seat.pointer.as_ref()) {
      pointer.set_cursor(id, icon);
    }
  }
}

impl WaylandState {
  fn pointer_frame(&mut self, seat_index: usize, seat_name: u32) {
    let Some(pointer) = &mut self.plat.seats[seat_index].pointer else {
      return;
    };
    pointer.axis_packet = None;
    let mut packets = mem::take(&mut pointer.pending);

    #[expect(
      clippy::iter_with_drain,
      reason = "move packets in order and retain the buffer for the next frame"
    )]
    for packet in packets.drain(..) {
      let window = packet.window;
      if self.plat.window_index(window).is_none() {
        continue;
      }
      let seat = &mut self.plat.seats[seat_index];
      let Some(pointer) = &mut seat.pointer else {
        break;
      };
      let event = packet.apply(pointer, &mut seat.serial);
      let mods = seat.modifiers();
      self.plat.active_seat = Some(seat_name);
      self.app.on_pointer(&mut self.plat, window, event, mods);
    }

    if let Some(pointer) = &mut self.plat.seats[seat_index].pointer {
      pointer.pending = packets;
    }
  }
}

impl Dispatch<WlPointer, u32> for WaylandState {
  fn event(
    state: &mut Self,
    proxy: &WlPointer,
    event: Event,
    &seat_name: &u32,
    _: &Connection,
    _: &QueueHandle<Self>,
  ) {
    let Some(seat_index) = state.plat.seat_slot(seat_name) else {
      return;
    };
    let window = match &event {
      Event::Enter { surface, .. } | Event::Leave { surface, .. } => {
        state.plat.window_id_for_surface(surface)
      },
      _ => None,
    };
    let Some(pointer) = state.plat.seats[seat_index]
      .pointer
      .as_mut()
      .filter(|pointer| pointer.proxy == *proxy)
    else {
      return;
    };

    match event {
      Event::Enter {
        serial,
        surface_x: x,
        surface_y: y,
        ..
      } => {
        pointer.wire_focus = window;
        pointer.position = (x, y);
        pointer.axis_packet = None;
        pointer.queue(PointerEvent::Enter { x, y }, Some(serial));
      },
      Event::Leave { .. } => {
        if window == pointer.wire_focus {
          pointer.queue(PointerEvent::Leave, None);
          pointer.wire_focus = None;
          pointer.axis_packet = None;
        }
      },
      Event::Motion {
        surface_x: x,
        surface_y: y,
        ..
      } => {
        pointer.position = (x, y);
        pointer.queue(PointerEvent::Motion { x, y }, None);
      },
      Event::Button {
        serial,
        button: code,
        state: WEnum::Value(kind),
        ..
      } => {
        let (x, y) = pointer.position;
        let button = button(code);
        let event = match kind {
          ButtonState::Pressed => PointerEvent::Press { x, y, button },
          ButtonState::Released => PointerEvent::Release { x, y, button },
          _ => return,
        };
        pointer.queue(event, Some(serial));
      },
      Event::Axis { axis, value, .. } => {
        if let Some(delta) = pointer.axis_delta(axis) {
          delta.absolute += value;
        }
      },
      Event::AxisDiscrete { axis, discrete } => {
        if let Some(delta) = pointer.axis_delta(axis) {
          delta.discrete += f64::from(discrete);
        }
      },
      Event::AxisValue120 { axis, value120 } => {
        if let Some(delta) = pointer.axis_delta(axis) {
          delta.value120 += f64::from(value120);
        }
      },
      _ => {},
    }

    if matches!(event, Event::Frame)
      || proxy.version() < wl_pointer::EVT_FRAME_SINCE
    {
      state.pointer_frame(seat_index, seat_name);
    }
  }
}

fn button(code: u32) -> PointerButton {
  match code {
    0x110 => PointerButton::Left,
    0x111 => PointerButton::Right,
    0x112 => PointerButton::Middle,
    other => PointerButton::Other(u16::try_from(other).unwrap_or(u16::MAX)),
  }
}

impl Dispatch<WpCursorShapeDeviceV1, u32> for WaylandState {
  fn event(
    _: &mut Self,
    _: &WpCursorShapeDeviceV1,
    _: wp_cursor_shape_device_v1::Event,
    _: &u32,
    _: &Connection,
    _: &QueueHandle<Self>,
  ) {
  }
}
