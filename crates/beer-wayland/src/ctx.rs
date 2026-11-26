//! Application requests on the Wayland backend: surface changes, selection
//! transfers, and calloop sources that call back into the app.

use std::{
  io,
  os::fd::{BorrowedFd, RawFd},
  time::Duration,
};

use beer_window::{CursorIcon, Frame, WindowCtx, WindowId, WindowOptions};
use calloop::{
  Interest,
  Mode,
  PostAction,
  generic::Generic,
  timer::{TimeoutAction, Timer},
};

use crate::{state::Platform, window::PlatformWindow};

impl Platform {
  fn window(&self, id: WindowId) -> Option<&PlatformWindow> {
    self.windows.iter().find(|window| window.id == id)
  }

  fn window_mut(&mut self, id: WindowId) -> Option<&mut PlatformWindow> {
    self.windows.iter_mut().find(|window| window.id == id)
  }

  #[expect(
    unsafe_code,
    reason = "the app lends its fd; calloop needs an owned descriptor"
  )]
  fn watch_fd(&mut self, fd: RawFd, token: u64, interest: Interest) -> bool {
    // SAFETY: the app owns `fd` during the call; the loop gets its own copy.
    let duplicated = unsafe { BorrowedFd::borrow_raw(fd) }.try_clone_to_owned();
    let owned = match duplicated {
      Ok(owned) => owned,
      Err(err) => {
        tracing::warn!("dup watched fd: {err}");
        return false;
      },
    };

    let source = Generic::new(owned, interest, Mode::Level);
    let registration =
      self.loop_handle.insert_source(source, move |_, _, state| {
        if interest.writable {
          state.app.on_writable(&mut state.plat, token);
        } else {
          state.app.on_readable(&mut state.plat, token);
        }
        Ok(PostAction::Continue)
      });

    match registration {
      Ok(registration) => {
        self.sources.insert(token, registration);
        true
      },
      Err(err) => {
        tracing::warn!("watch fd: {err}");
        false
      },
    }
  }
}

impl WindowCtx for Platform {
  fn size(&self, id: WindowId) -> Option<(u32, u32)> {
    self
      .window(id)
      .filter(|window| window.configured)
      .map(|window| (window.width, window.height))
  }

  fn scale120(&self, id: WindowId) -> u32 {
    self.window(id).map_or(120, |window| window.scale120)
  }

  fn set_title(&mut self, id: WindowId, title: &str) {
    if let Some(window) = self.window_mut(id)
      && window.title.as_deref() != Some(title)
    {
      window.toplevel.set_title(title.to_owned());
      window.title = Some(title.to_owned());
    }
  }

  fn set_fullscreen(&mut self, id: WindowId, on: bool) {
    if let Some(window) = self.window_mut(id) {
      if on {
        window.toplevel.set_fullscreen(None);
      } else {
        window.toplevel.unset_fullscreen();
      }
    }
  }

  fn request_size(&mut self, id: WindowId, width: u32, height: u32) {
    if let Some(window) = self.window_mut(id) {
      window.width = width.max(1);
      window.height = height.max(1);
    }
  }

  fn set_cursor(&mut self, id: WindowId, icon: CursorIcon) {
    self.set_pointer_cursor(id, icon);
  }

  fn set_idle_inhibit(&mut self, id: WindowId, inhibit: bool) {
    let Some(index) = self.window_index(id) else {
      return;
    };
    let window = &mut self.windows[index];

    if !inhibit {
      if let Some(inhibitor) = window.idle_inhibitor.take() {
        inhibitor.destroy();
      }
      return;
    }

    if window.idle_inhibitor.is_none()
      && let Some(manager) = &self.shell.idle_inhibit
    {
      window.idle_inhibitor =
        Some(manager.create_inhibitor(&window.surface, &self.qh, ()));
    }
  }

  fn request_attention(&mut self, id: WindowId) {
    self.request_activation(id);
  }

  fn acquire(
    &mut self,
    id: WindowId,
    phys_w: u32,
    phys_h: u32,
  ) -> io::Result<Option<Frame<'_>>> {
    self.acquire_buffer(id, phys_w, phys_h)
  }

  fn present(
    &mut self,
    id: WindowId,
    buffer: u64,
    dirty: &[u32],
    cell_h: u32,
    pad_y: u32,
    full: bool,
  ) {
    self.present_buffer(id, buffer, dirty, cell_h, pad_y, full);
  }

  fn request_redraw(&mut self, id: WindowId) {
    if let Some(window) = self.window_mut(id) {
      window.wants_draw = true;
    }
  }

  fn set_ime_cursor(&mut self, id: WindowId, x: i32, y: i32, w: i32, h: i32) {
    for input in self
      .seats
      .iter_mut()
      .filter_map(|seat| seat.text_input.as_mut())
    {
      input.set_cursor(id, (x, y, w, h));
    }
  }

  fn claim_clipboard(&mut self, text: String) {
    self.set_selection(text, false);
  }

  fn claim_primary(&mut self, text: String) {
    self.set_selection(text, true);
  }

  fn request_paste(&mut self, id: WindowId, primary: bool) {
    self.paste_selection(id, primary);
  }

  fn open_window(&mut self, opts: &WindowOptions) -> WindowId {
    self.open_toplevel(opts)
  }

  fn close_window(&mut self, id: WindowId) {
    self.clear_input_window(id);
    self.destroy_toplevel(id);
  }

  fn watch_readable(&mut self, fd: RawFd, token: u64) {
    self.watch_fd(fd, token, Interest::READ);
  }

  fn watch_writable(&mut self, fd: RawFd, token: u64) -> bool {
    self.watch_fd(fd, token, Interest::WRITE)
  }

  fn unwatch(&mut self, token: u64) {
    if let Some(registration) = self.sources.remove(&token) {
      self.loop_handle.remove(registration);
    }
  }

  fn arm_timer(&mut self, token: u64, millis: u64) {
    let timer = Timer::from_duration(Duration::from_millis(millis));
    let registration =
      self.loop_handle.insert_source(timer, move |_, (), state| {
        state.app.on_timer(&mut state.plat, token);
        TimeoutAction::Drop
      });

    match registration {
      Ok(registration) => {
        self.sources.insert(token, registration);
      },
      Err(err) => tracing::warn!("arm timer: {err}"),
    }
  }

  fn cancel_timer(&mut self, token: u64) {
    self.unwatch(token);
  }

  fn exit(&mut self, code: u8) {
    self.exit = true;
    self.exit_code = code;
  }
}
