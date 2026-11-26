//! Seat-local text-input focus and committed cursor state.

use std::mem;

use beer_window::{ImeEdit, ImeEvent, WindowId};
use wayland_client::{Connection, Dispatch, QueueHandle};
use wayland_protocols::wp::text_input::zv3::client::{
  zwp_text_input_manager_v3 as text_input,
  zwp_text_input_v3::{ContentHint, ContentPurpose, Event, ZwpTextInputV3},
};

use crate::state::WaylandState;

pub type TextInputGlobal = text_input::ZwpTextInputManagerV3;

type CursorRect = (i32, i32, i32, i32);

wayland_client::delegate_noop!(WaylandState: ignore TextInputGlobal);

/// A seat's text-input object and the window it currently serves.
#[derive(Debug)]
pub struct TextInput {
  proxy:          ZwpTextInputV3,
  focus:          Option<WindowId>,
  cursor:         Option<CursorRect>,
  pending_cursor: Option<CursorRect>,
  commit_count:   u32,
  defer_cursor:   bool,
  pending_edit:   ImeEdit,
}

impl TextInput {
  pub(crate) fn new(proxy: ZwpTextInputV3) -> Self {
    Self {
      proxy,
      focus: None,
      cursor: None,
      pending_cursor: None,
      commit_count: 0,
      defer_cursor: false,
      pending_edit: ImeEdit::default(),
    }
  }

  pub(crate) const fn proxy(&self) -> &ZwpTextInputV3 {
    &self.proxy
  }

  pub(crate) const fn focus(&self) -> Option<WindowId> {
    self.focus
  }

  pub(crate) fn destroy(self) {
    let Self { proxy, .. } = self;
    proxy.destroy();
  }

  fn reset(&mut self) {
    self.cursor = None;
    self.pending_cursor = None;
    self.defer_cursor = false;
    self.pending_edit = ImeEdit::default();
  }

  fn commit(&mut self) {
    self.proxy.commit();
    self.commit_count = self.commit_count.wrapping_add(1);
  }

  pub(crate) fn enter(&mut self, id: WindowId) {
    self.focus = Some(id);
    // Enabling text input invalidates all previously committed state.
    self.reset();

    self.proxy.enable();
    self
      .proxy
      .set_content_type(ContentHint::None, ContentPurpose::Terminal);
    self.commit();
  }

  pub(crate) fn leave(&mut self) -> Option<WindowId> {
    self.reset();
    let id = self.focus.take()?;
    self.proxy.disable();
    self.commit();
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
    if self.defer_cursor {
      self.pending_cursor = Some(rect);
      return;
    }
    self.commit_cursor(rect);
  }

  fn commit_cursor(&mut self, rect: CursorRect) {
    if self.cursor == Some(rect) {
      return;
    }
    // A cursor commit can provoke another done (and another cursor request).
    // Do not send unchanged rectangles back to the compositor.
    let (x, y, width, height) = rect;
    self.proxy.set_cursor_rectangle(x, y, width, height);
    self.commit();
    self.cursor = Some(rect);
  }
}

impl WaylandState {
  fn finish_ime_transaction(&mut self, seat_index: usize, serial: u32) {
    let Some(input) = &mut self.plat.seats[seat_index].text_input else {
      return;
    };
    let Some(window) = input.focus() else {
      return;
    };

    // Done delivers the whole edit even if its serial acknowledges an older
    // commit. Hold cursor changes from the callback until the compositor
    // has acknowledged the latest commit for this text-input object.
    input.defer_cursor = true;
    let serial_matches = input.commit_count == serial;
    let edit = mem::take(&mut input.pending_edit);
    self
      .app
      .on_ime(&mut self.plat, window, ImeEvent::Edit(edit));

    // An app callback can close the focused window and clear text-input focus.
    let Some(input) = &mut self.plat.seats[seat_index].text_input else {
      return;
    };
    if !serial_matches || input.focus() != Some(window) {
      return;
    }
    input.defer_cursor = false;
    if let Some(rect) = input.pending_cursor.take() {
      input.commit_cursor(rect);
    }
  }
}

impl Dispatch<ZwpTextInputV3, u32> for WaylandState {
  fn event(
    state: &mut Self,
    proxy: &ZwpTextInputV3,
    event: Event,
    &seat_name: &u32,
    _: &Connection,
    _: &QueueHandle<Self>,
  ) {
    let Some(seat_index) = state.plat.seat_slot(seat_name) else {
      return;
    };
    let entered = match &event {
      Event::Enter { surface } => state.plat.window_id_for_surface(surface),
      _ => None,
    };
    let Some(input) = state.plat.seats[seat_index]
      .text_input
      .as_mut()
      .filter(|input| input.proxy() == proxy)
    else {
      return;
    };

    match event {
      Event::Enter { .. } => {
        if let Some(id) = entered {
          input.enter(id);
          state.app.on_ime(&mut state.plat, id, ImeEvent::Enable);
        }
      },
      Event::Leave { .. } => {
        if let Some(id) = input.leave() {
          state.app.on_ime(&mut state.plat, id, ImeEvent::Disable);
        }
      },
      _ if input.focus().is_none() => {},
      Event::PreeditString { text, .. } => {
        input.pending_edit.preedit = text;
      },
      Event::CommitString { text: Some(text) } => {
        match &mut input.pending_edit.commit {
          Some(commit) => commit.push_str(&text),
          pending @ None => *pending = Some(text),
        }
      },
      Event::DeleteSurroundingText {
        before_length,
        after_length,
      } => {
        input.pending_edit.delete = Some((before_length, after_length));
      },
      Event::Done { serial } => {
        state.finish_ime_transaction(seat_index, serial);
      },
      _ => {},
    }
  }
}

#[cfg(test)]
mod tests {
  use std::{
    io::{ErrorKind, Read as _},
    os::unix::net::UnixStream,
  };

  use wayland_client::{
    Connection,
    EventQueue,
    Proxy as _,
    delegate_noop,
    protocol::{wl_registry::WlRegistry, wl_seat::WlSeat},
  };

  use super::{TextInput, TextInputGlobal, WindowId, ZwpTextInputV3};

  struct TestState;
  delegate_noop!(TestState: ignore WlRegistry);
  delegate_noop!(TestState: ignore WlSeat);
  delegate_noop!(TestState: ignore TextInputGlobal);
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
      let manager = registry.bind::<TextInputGlobal, _, _>(1, 1, &qh, ());
      let inputs = [2, 3].map(|seat_name| {
        let seat = registry.bind::<WlSeat, _, _>(seat_name, 1, &qh, ());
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
    let a_id = a.proxy().id().protocol_id();
    let b_id = b.proxy().id().protocol_id();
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
