//! Seat-local text-input focus and committed cursor state.

use beer_window::WindowId;
use wayland_protocols::wp::text_input::zv3::client::zwp_text_input_v3::{
  ContentHint,
  ContentPurpose,
  ZwpTextInputV3,
};

/// A seat's text-input object and the window it currently serves.
#[derive(Debug)]
pub struct TextInput {
  proxy:  ZwpTextInputV3,
  focus:  Option<WindowId>,
  cursor: Option<(i32, i32, i32, i32)>,
}

impl TextInput {
  pub(crate) const fn new(proxy: ZwpTextInputV3) -> Self {
    Self {
      proxy,
      focus: None,
      cursor: None,
    }
  }

  pub(crate) const fn proxy(&self) -> &ZwpTextInputV3 {
    &self.proxy
  }

  pub(crate) const fn focus(&self) -> Option<WindowId> {
    self.focus
  }

  pub(crate) fn enter(&mut self, id: WindowId) {
    self.focus = Some(id);
    // Enabling text input invalidates all previously committed state.
    self.cursor = None;
    self.proxy.enable();
    self
      .proxy
      .set_content_type(ContentHint::None, ContentPurpose::Terminal);
    self.proxy.commit();
  }

  pub(crate) fn leave(&mut self) -> Option<WindowId> {
    self.cursor = None;
    let id = self.focus.take()?;
    self.proxy.disable();
    self.proxy.commit();
    Some(id)
  }

  pub(crate) fn set_cursor(
    &mut self,
    id: WindowId,
    (x, y, w, h): (i32, i32, i32, i32),
  ) {
    if self.focus != Some(id) {
      return;
    }
    let rect = (x, y, w.max(1), h.max(1));
    if self.cursor == Some(rect) {
      return;
    }
    // A compositor can answer commit with done, which asks for this rectangle
    // again. Only commit changed state so that exchange can become idle.
    self
      .proxy
      .set_cursor_rectangle(rect.0, rect.1, rect.2, rect.3);
    self.proxy.commit();
    self.cursor = Some(rect);
  }
}

#[cfg(test)]
mod tests {
  use std::{io::{ErrorKind, Read as _}, os::unix::net::UnixStream};

  use wayland_client::{Connection, EventQueue, Proxy as _, delegate_noop,
    protocol::{wl_registry::WlRegistry, wl_seat::WlSeat}};
  use wayland_protocols::wp::text_input::zv3::client::zwp_text_input_manager_v3::ZwpTextInputManagerV3;

  use super::{TextInput, WindowId, ZwpTextInputV3};

  struct TestState;
  delegate_noop!(TestState: ignore WlRegistry);
  delegate_noop!(TestState: ignore WlSeat);
  delegate_noop!(TestState: ignore ZwpTextInputManagerV3);
  delegate_noop!(TestState: ignore ZwpTextInputV3);

  /// Observe real client requests without requiring a compositor or threads.
  struct Wire {
    connection: Connection,
    peer:       UnixStream,
    _queue:     EventQueue<TestState>,
  }

  impl Wire {
    fn new() -> (Self, [TextInput; 2]) {
      let (client, peer) = UnixStream::pair().unwrap();
      peer.set_nonblocking(true).unwrap();
      let connection = Connection::from_socket(client).unwrap();
      let queue = connection.new_event_queue::<TestState>();
      let qh = queue.handle();
      let registry = connection.display().get_registry(&qh, ());
      let manager = registry.bind::<ZwpTextInputManagerV3, _, _>(1, 1, &qh, ());
      let inputs = [2, 3].map(|name| {
        let seat = registry.bind::<WlSeat, _, _>(name, 1, &qh, ());
        TextInput::new(manager.get_text_input(&seat, &qh, ()))
      });
      let mut wire = Self {
        connection,
        peer,
        _queue: queue,
      };
      // Discard object creation; each test inspects subsequent protocol
      // traffic.
      wire.requests();
      (wire, inputs)
    }

    fn requests(&mut self) -> Vec<(u32, u16, Vec<i32>)> {
      self.connection.flush().unwrap();
      let mut bytes = Vec::new();
      let error = self.peer.read_to_end(&mut bytes).unwrap_err();
      assert_eq!(error.kind(), ErrorKind::WouldBlock);
      let mut requests = Vec::new();
      let mut remaining = bytes.as_slice();
      while !remaining.is_empty() {
        let object = u32::from_ne_bytes(remaining[..4].try_into().unwrap());
        let header = u32::from_ne_bytes(remaining[4..8].try_into().unwrap());
        let opcode = u16::try_from(header & 0xFFFF).unwrap();
        let size = usize::try_from(header >> 16).unwrap();
        let args = remaining[8..size]
          .as_chunks::<4>()
          .0
          .iter()
          .map(|word| i32::from_ne_bytes(*word))
          .collect();
        requests.push((object, opcode, args));
        remaining = &remaining[size..];
      }
      requests
    }
  }

  #[test]
  fn cursor_commits_only_changed_normalized_rectangles() {
    let (mut wire, [mut input, _]) = Wire::new();
    let window = WindowId(1);
    let object = input.proxy().id().protocol_id();
    input.enter(window);
    wire.requests();

    input.set_cursor(window, (4, 8, 0, -1));
    assert_eq!(wire.requests(), [
      (object, 6, vec![4, 8, 1, 1]),
      (object, 7, vec![])
    ]);
    input.set_cursor(window, (4, 8, 1, 1));
    assert!(wire.requests().is_empty());
    input.set_cursor(window, (12, 16, 8, 20));
    assert_eq!(wire.requests(), [
      (object, 6, vec![12, 16, 8, 20]),
      (object, 7, vec![])
    ]);
  }

  #[test]
  fn cursor_is_suppressed_without_focus_and_resent_after_reentry() {
    let (mut wire, [mut input, _]) = Wire::new();
    let window = WindowId(1);
    let object = input.proxy().id().protocol_id();
    let rect = (4, 8, 8, 20);
    input.set_cursor(window, rect);
    assert!(wire.requests().is_empty());

    input.enter(window);
    input.set_cursor(window, rect);
    wire.requests();
    input.leave();
    wire.requests();
    input.set_cursor(window, rect);
    assert!(wire.requests().is_empty());

    input.enter(window);
    wire.requests();
    input.set_cursor(window, rect);
    assert_eq!(wire.requests(), [
      (object, 6, vec![4, 8, 8, 20]),
      (object, 7, vec![])
    ]);
  }

  #[test]
  fn seats_keep_independent_window_focus_and_cursor_caches() {
    let (mut wire, [mut a, mut b]) = Wire::new();
    let (first, second) = (WindowId(1), WindowId(2));
    let (a_id, b_id) =
      (a.proxy().id().protocol_id(), b.proxy().id().protocol_id());
    let rect = (4, 8, 8, 20);
    a.enter(first);
    b.enter(second);
    wire.requests();

    a.set_cursor(second, rect);
    b.set_cursor(first, rect);
    assert!(wire.requests().is_empty());
    a.set_cursor(first, rect);
    b.set_cursor(second, rect);
    assert_eq!(wire.requests(), [
      (a_id, 6, vec![4, 8, 8, 20]),
      (a_id, 7, vec![]),
      (b_id, 6, vec![4, 8, 8, 20]),
      (b_id, 7, vec![]),
    ]);

    // Moving B to A's window must resend even an identical rectangle.
    b.leave();
    b.enter(first);
    wire.requests();
    a.set_cursor(first, rect);
    b.set_cursor(first, rect);
    assert_eq!(wire.requests(), [
      (b_id, 6, vec![4, 8, 8, 20]),
      (b_id, 7, vec![])
    ]);
  }
}
