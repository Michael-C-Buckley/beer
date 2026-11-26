//! Touch frames and surface latching for each seat.

use std::{
  collections::{HashMap, HashSet},
  mem,
};

use beer_window::{TouchEvent, WindowId};
use wayland_client::{
  Connection,
  Dispatch,
  Proxy,
  QueueHandle,
  protocol::wl_touch::{self, Event, WlTouch},
};

use crate::state::{Platform, WaylandState};

#[derive(Clone, Copy)]
struct TouchPoint {
  window: WindowId,
  app_id: i32,
}

pub(super) struct Touch {
  proxy:    WlTouch,
  // Track every contact on the wire, including contacts the app never sees.
  wire_ids: HashSet<i32>,
  points:   HashMap<i32, TouchPoint>,
  pending:  Vec<Event>,
}

impl Touch {
  pub(super) fn new(proxy: WlTouch) -> Self {
    Self {
      proxy,
      wire_ids: HashSet::new(),
      points: HashMap::new(),
      pending: Vec::new(),
    }
  }

  pub(super) fn clear_window(&mut self, id: WindowId) {
    self.points.retain(|_, point| point.window != id);
  }
}

impl Platform {
  // Wayland IDs are unique within one touch device, while the app compares
  // touch IDs within a window. Keep its IDs distinct when seats overlap.
  fn available_touch_id(&self, window: WindowId, mut app_id: i32) -> i32 {
    while self
      .seats
      .iter()
      .filter_map(|seat| seat.touch.as_ref())
      .any(|touch| {
        touch
          .points
          .values()
          .any(|point| point.window == window && point.app_id == app_id)
      })
    {
      app_id = app_id.wrapping_add(1);
    }
    app_id
  }
}

impl WaylandState {
  pub(super) fn remove_touch(&mut self, seat_index: usize) {
    if let Some(touch) = self.plat.seats[seat_index].touch.take() {
      if touch.proxy.version() >= wl_touch::REQ_RELEASE_SINCE {
        touch.proxy.release();
      }
      self.cancel_touches(touch.points);
    }
  }

  fn cancel_touches(&mut self, mut points: HashMap<i32, TouchPoint>) {
    // TouchEvent::Cancel ends the window's gesture, not a single finger.
    while let Some(window) = points.values().next().map(|point| point.window) {
      points.retain(|_, point| point.window != window);
      self
        .app
        .on_touch(&mut self.plat, window, TouchEvent::Cancel);
    }
  }

  fn touch_frame(&mut self, seat_index: usize, seat_name: u32) {
    let Some(touch) = &mut self.plat.seats[seat_index].touch else {
      return;
    };
    let mut events = mem::take(&mut touch.pending);

    for event in &events {
      self.touch_event(seat_index, seat_name, event);
    }
    events.clear();

    if let Some(touch) = &mut self.plat.seats[seat_index].touch {
      touch.pending = events;
    }
  }

  fn touch_event(&mut self, seat_index: usize, seat_name: u32, event: &Event) {
    let down_point = match event {
      Event::Down {
        surface,
        id: wire_id,
        ..
      } => {
        self.plat.window_id_for_surface(surface).map(|window| {
          TouchPoint {
            window,
            app_id: self.plat.available_touch_id(window, *wire_id),
          }
        })
      },
      _ => None,
    };
    let seat = &mut self.plat.seats[seat_index];
    let Some(touch) = &mut seat.touch else { return };
    let (point, event, serial) = match *event {
      Event::Down {
        serial,
        id: wire_id,
        x,
        y,
        ..
      } => {
        let Some(point) = down_point else { return };
        touch.points.insert(wire_id, point);
        let event = TouchEvent::Down {
          id: point.app_id,
          x,
          y,
        };
        (point, event, Some(serial))
      },
      Event::Up {
        serial,
        id: wire_id,
        ..
      } => {
        let Some(point) = touch.points.remove(&wire_id) else {
          return;
        };
        (point, TouchEvent::Up { id: point.app_id }, Some(serial))
      },
      Event::Motion {
        id: wire_id, x, y, ..
      } => {
        let Some(&point) = touch.points.get(&wire_id) else {
          return;
        };
        let event = TouchEvent::Motion {
          id: point.app_id,
          x,
          y,
        };
        (point, event, None)
      },
      _ => return,
    };

    self.plat.active_seat = Some(seat_name);
    if let Some(serial) = serial {
      seat.serial = Some(serial);
    }
    self.app.on_touch(&mut self.plat, point.window, event);
  }
}

impl Dispatch<WlTouch, u32> for WaylandState {
  fn event(
    state: &mut Self,
    proxy: &WlTouch,
    event: Event,
    &seat_name: &u32,
    _: &Connection,
    _: &QueueHandle<Self>,
  ) {
    let Some(seat_index) = state.plat.seat_slot(seat_name) else {
      return;
    };
    let Some(touch) = state.plat.seats[seat_index]
      .touch
      .as_mut()
      .filter(|touch| touch.proxy == *proxy)
    else {
      return;
    };

    match event {
      Event::Down { id, .. } => {
        touch.wire_ids.insert(id);
        touch.pending.push(event);
      },
      Event::Motion { .. } => touch.pending.push(event),
      Event::Up { id, .. } => {
        touch.wire_ids.remove(&id);
        touch.pending.push(event);
        // Some versions of Weston omit the final frame after the last up.
        if touch.wire_ids.is_empty() {
          state.touch_frame(seat_index, seat_name);
        }
      },
      Event::Frame => state.touch_frame(seat_index, seat_name),
      Event::Cancel => {
        touch.pending.clear();
        touch.wire_ids.clear();
        let points = mem::take(&mut touch.points);
        state.cancel_touches(points);
      },
      _ => {},
    }
  }
}
