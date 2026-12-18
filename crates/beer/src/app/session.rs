//! PTY session lifecycle.

use std::{
  collections::VecDeque,
  mem,
  os::fd::AsRawFd as _,
  time::{Duration, Instant},
};

use beer_window::{WindowCtx, WindowId};

use super::{
  App,
  GridSize,
  RESIZE_REDRAW_MS,
  SYNC_TIMEOUT_MS,
  Session,
  Tab,
  WinState,
  cursor_shape_from,
  logical_at,
  phys_at,
  resume::new_token,
  status_code,
};
use crate::{
  ipc,
  pty::{Pty, SpawnOptions},
  theme::Theme,
  vt::{Progress, ResizeReport, Term},
};

pub(super) const PTY_READ_BUDGET: Duration = Duration::from_millis(4);
/// Leave room for a complete clipboard transfer and its escape markers.
const MAX_PENDING_INPUT: usize = 32 * 1024 * 1024;

impl App {
  /// Size a freshly created window to the configured `initial-cols`/
  /// `initial-rows` when the compositor left the initial size to the client,
  /// leaving the logical size at its 1x1 sentinel. A compositor-dictated size
  /// is kept as-is.
  pub(super) fn apply_initial_size(
    &mut self,
    ctx: &mut dyn WindowCtx,
    idx: usize,
  ) {
    let w = &self.windows[idx];
    if w.width > 1 && w.height > 1 {
      return;
    }
    let (m, scale120) = (w.metrics, w.scale120);
    let pad = (
      phys_at(self.config.main.pad_x, scale120),
      phys_at(self.config.main.pad_y, scale120),
    );
    let (_, (bar_x, bar_y)) = self.bar_insets(idx);
    let phys_w =
      u32::from(self.config.main.initial_cols) * m.width + 2 * pad.0 + bar_x;
    let phys_h =
      u32::from(self.config.main.initial_rows) * m.height + 2 * pad.1 + bar_y;
    let width = logical_at(phys_w, scale120).max(1);
    let height = logical_at(phys_h, scale120).max(1);
    self.windows[idx].width = width;
    self.windows[idx].height = height;
    ctx.request_size(self.windows[idx].id, width, height);
  }

  /// Spawn the shell for tab `tidx` of window `widx` at the window's current
  /// size and watch its master.
  #[expect(clippy::cast_possible_truncation, reason = "cell metrics fit u16")]
  pub(super) fn spawn_session(
    &mut self,
    ctx: &mut dyn WindowCtx,
    widx: usize,
    tidx: usize,
  ) {
    self.ensure_renderer(widx);
    let (cols, rows) = self.grid_dims(widx);
    let m = self.windows[widx].metrics;
    let cell = (m.width as u16, m.height as u16);
    let id = self.windows[widx].id;
    let window_number = self.windows[widx].window_number;
    let resumed = self.windows[widx].tabs[tidx]
      .pending_resume
      .take()
      .and_then(|saved| Some((self.resume_command(&saved)?, saved.cwd)));
    let resume_token = self.resumes_programs().then(new_token).flatten();
    let tab = &mut self.windows[widx].tabs[tidx];
    if let Some((command, dir)) = resumed {
      tab.pending_command = command;
      tab.launch_cwd = dir
        .filter(|dir| dir.is_dir())
        .or_else(|| tab.launch_cwd.take());
    }
    // A saved directory can vanish while its tab waits to be reattached.
    if tab.restored
      && tab.launch_cwd.as_deref().is_some_and(|dir| !dir.is_dir())
    {
      tab.launch_cwd = None;
    }
    let env = mem::take(&mut tab.pending_env);
    let command = mem::take(&mut tab.pending_command);
    let pty = match Pty::spawn(SpawnOptions {
      cols,
      rows,
      cell,
      term: &self.config.main.term,
      cwd: tab.launch_cwd.as_deref(),
      env: &env,
      command: &command,
      window_id: window_number,
      shell_integration: self.config.shell_integration.enabled,
      ssh_terminfo: self.config.shell_integration.ssh_terminfo,
      resume_token: resume_token.as_deref(),
    }) {
      Ok(pty) => pty,
      Err(err) => {
        tracing::error!("spawn shell: {err:#}");
        if self.windows[widx].tabs.len() == 1 {
          self.close(ctx, id);
        } else {
          self.drop_tab(ctx, widx, tidx, 0);
        }
        return;
      },
    };
    ctx.watch_readable(
      pty.master().as_raw_fd(),
      self.windows[widx].tabs[tidx].pty_token,
    );
    let mut term = Term::new(cols as usize, rows as usize);
    let mut parser = vte::Parser::new();
    term.set_theme(Theme::from_config(
      &self.config.window_colors(self.windows[widx].alt_colors),
    ));
    let grid = term.grid_mut();
    grid.set_word_delimiters(self.config.main.word_delimiters.clone());
    grid.set_scrollback_cap(self.config.scrollback.lines);
    grid.set_default_cursor_style(
      cursor_shape_from(self.config.cursor.style.as_deref())
        .unwrap_or_default(),
      self.config.cursor.blink,
    );
    if let Some(saved) = self.windows[widx].tabs[tidx].restore.take() {
      let px = (u32::from(cell.0), u32::from(cell.1));
      term.feed(&mut parser, &saved, px);
      // The new shell's prompt starts on a fresh line in default colours.
      let tail: &[u8] = if term.grid().cursor().0 == 0 {
        b"\x1b[0m"
      } else {
        b"\x1b[0m\r\n"
      };
      term.feed(&mut parser, tail, px);
      term.take_response();
    }
    let write_token = self.alloc_token();
    self.windows[widx].tabs[tidx].session = Some(Session {
      pty,
      parser,
      term,
      cell,
      input: VecDeque::new(),
      deferred_resize: None,
      write_token: Some(write_token),
      resume_token,
    });
    self.update_activity_timers(ctx);
  }

  /// Reflow each tab at a PTY output boundary, including hidden tabs.
  #[expect(clippy::cast_possible_truncation, reason = "cell metrics fit u16")]
  pub(super) fn resize_grid(&mut self, ctx: &mut dyn WindowCtx, widx: usize) {
    self.ensure_renderer(widx);
    let (cols, rows) = self.grid_dims(widx);
    let m = self.windows[widx].metrics;
    let size = GridSize {
      cols,
      rows,
      cell: (m.width as u16, m.height as u16),
    };
    let deadline = Instant::now() + PTY_READ_BUDGET;
    for tidx in 0..self.windows[widx].tabs.len() {
      let tab = &mut self.windows[widx].tabs[tidx];
      if tab.session.as_ref().is_none_or(|s| s.has_size(size)) {
        tab.pending_resize = None;
        continue;
      }
      // An open frame can finish while draining. Have the new target ready
      // so the parser can apply it at the frame end, even mid-read.
      if tab.sync_active() {
        tab.pending_resize = Some(size);
      }
      if tab.held_exit.is_none() {
        self.drain_pty(ctx, widx, tidx, deadline);
      }
      let tab = &mut self.windows[widx].tabs[tidx];
      if tab.session.as_ref().is_some_and(|s| !s.has_size(size)) {
        tab.pending_resize = Some(size);
        if !tab.sync_active() {
          tab.apply_pending_resize(ctx);
        }
      }
    }
  }

  pub(super) fn read_pty(
    &mut self,
    ctx: &mut dyn WindowCtx,
    widx: usize,
    tidx: usize,
  ) {
    if self.drain_pty(ctx, widx, tidx, Instant::now() + PTY_READ_BUDGET) {
      self.child_exited(ctx, widx, tidx);
    }
  }

  /// Feed readable output without changing the tab list. The readable event
  /// handles hangup; a resize can drain without re-entering tab teardown.
  fn drain_pty(
    &mut self,
    ctx: &mut dyn WindowCtx,
    widx: usize,
    tidx: usize,
    deadline: Instant,
  ) -> bool {
    let (fed, hung_up) = self.windows[widx].tabs[tidx].drain(ctx, deadline);
    if fed {
      self.after_feed(ctx, widx, tidx);
    }
    hung_up
  }

  /// Reap one tab's exited shell, mirror its status to any client, close the
  /// tab.
  fn child_exited(
    &mut self,
    ctx: &mut dyn WindowCtx,
    widx: usize,
    tidx: usize,
  ) {
    let mut code = 0u8;
    if let Some(session) = self.windows[widx].tabs[tidx].session.as_mut() {
      // A hangup doesn't mean the shell has exited, so don't block on it.
      // Dropping the `Pty` kills it if it's still around.
      match session.pty.try_wait() {
        Ok(Some(status)) => code = status_code(status),
        Ok(None) => {},
        Err(err) => tracing::warn!("reap shell: {err}"),
      }
    }
    self.finish_child(ctx, widx, tidx, code);
  }

  /// Propagate a reaped child's exit `code` (to the daemon client and, for the
  /// process's last terminal, the exit status) and close its tab.
  fn finish_child(
    &mut self,
    ctx: &mut dyn WindowCtx,
    widx: usize,
    tidx: usize,
    code: u8,
  ) {
    let tab = &mut self.windows[widx].tabs[tidx];
    if tab.hold {
      ctx.unwatch(tab.pty_token);
      if let Some(session) = tab.session.as_mut() {
        session.stop_input(ctx);
      }
      tab.end_sync(ctx);
      tab.held_exit = Some(code);
      self.windows[widx].needs_draw = true;
      return;
    }
    if self.exit_code == 0
      && self.windows.len() == 1
      && self.windows[widx].tabs.len() == 1
    {
      self.exit_code = code;
    }
    self.drop_tab(ctx, widx, tidx, code);
  }

  /// SIGCHLD: reap every tab whose child has exited, without blocking.
  /// Prompter than waiting for the pty to reach EOF.
  pub(super) fn reap_children(&mut self, ctx: &mut dyn WindowCtx) {
    // By token, since closing a tab shifts the indices of the rest.
    let tokens: Vec<u64> = self
      .windows
      .iter()
      .flat_map(|w| w.tabs.iter().map(|t| t.pty_token))
      .collect();
    for token in tokens {
      let Some((widx, tidx)) = self.tab_where(|t| t.pty_token == token) else {
        continue;
      };
      let tab = &mut self.windows[widx].tabs[tidx];
      if tab.held_exit.is_some() {
        continue;
      }
      let code = tab.session.as_mut().and_then(|s| {
        match s.pty.try_wait() {
          Ok(Some(status)) => Some(status_code(status)),
          Ok(None) => None,
          Err(err) => {
            tracing::warn!("reap shell: {err}");
            None
          },
        }
      });
      if let Some(code) = code {
        self.finish_child(ctx, widx, tidx, code);
      }
    }
    self.reap_parked(ctx);
    self.reap_helpers();
  }

  /// After feeding parsed output: send replies, sync title, apply OSC 52 /
  /// notifications / theme changes / bell, request a repaint. A background tab
  /// only repaints when its label on the bar changed.
  fn after_feed(&mut self, ctx: &mut dyn WindowCtx, widx: usize, tidx: usize) {
    self.mark_unsaved(ctx);
    // Start the deadline on PTY output, even if the tab is not displayed.
    let tab = &mut self.windows[widx].tabs[tidx];
    if tab.sync_active() {
      if tab.sync_token.is_none() {
        let token = self.alloc_token();
        self.windows[widx].tabs[tidx].sync_token = Some(token);
        ctx.arm_timer(token, SYNC_TIMEOUT_MS);
      }
    } else if let Some(token) = tab.sync_token.take() {
      ctx.cancel_timer(token);
    }

    let id = self.windows[widx].id;
    let active = self.windows[widx].active == tidx;
    let (rang, ops, notes, theme_changed, relabeled) = {
      let tab = &mut self.windows[widx].tabs[tidx];
      let Some(session) = tab.session.as_mut() else {
        return;
      };
      session.send_response(ctx);
      let new_title = match session.term.progress() {
        Some(Progress::Normal(percent)) => {
          format!("{percent}% - {}", session.term.title().unwrap_or("beer"))
        },
        Some(Progress::Error) => {
          format!("error - {}", session.term.title().unwrap_or("beer"))
        },
        Some(Progress::Paused) => {
          format!("paused - {}", session.term.title().unwrap_or("beer"))
        },
        Some(Progress::Indeterminate) => {
          format!("working - {}", session.term.title().unwrap_or("beer"))
        },
        None => session.term.title().unwrap_or("beer").to_owned(),
      };
      let retitled = new_title != tab.title.as_deref().unwrap_or("beer");
      if retitled {
        tab.title = Some(new_title.clone());
        if active {
          ctx.set_title(id, &new_title);
        }
      }
      let unseen = !active
        && !tab.unseen_output
        && tab.resized_at.is_none_or(|at| {
          at.elapsed() >= Duration::from_millis(RESIZE_REDRAW_MS)
        });
      if unseen {
        tab.unseen_output = true;
      }
      (
        session.term.take_bell(),
        session.term.take_clipboard_ops(),
        session.term.take_notifications(),
        session.term.take_theme_changed(),
        retitled || unseen,
      )
    };
    if theme_changed && active {
      self.windows[widx].snaps.clear();
    }
    if !ops.is_empty() {
      self.handle_clipboard_ops(ctx, (widx, tidx), ops);
    }
    for note in notes {
      self.send_notification(widx, tidx, &note);
    }
    if rang {
      self.ring_bell(ctx, widx, tidx);
    }
    self.update_activity_timers(ctx);
    if active || relabeled {
      ctx.request_redraw(id);
    }
  }

  /// Remove tab `tidx` of window `widx`, releasing its sources and telling any
  /// daemon client its held exit status, else `code`. The last tab takes the
  /// window with it.
  pub(super) fn drop_tab(
    &mut self,
    ctx: &mut dyn WindowCtx,
    widx: usize,
    tidx: usize,
    code: u8,
  ) {
    let code = self.windows[widx].tabs[tidx].held_exit.unwrap_or(code);
    if self.windows[widx].tabs.len() == 1 {
      if let Some(client) = self.windows[widx].tabs[tidx].client.take() {
        ipc::send_exit(client, code);
      }
      let id = self.windows[widx].id;
      self.close(ctx, id);
      return;
    }
    let was_active = self.windows[widx].active == tidx;
    if was_active {
      self.forget_input(ctx, widx);
    }
    let tab = self.windows[widx].tabs.remove(tidx);
    release_tab(ctx, tab, code);
    let win = &mut self.windows[widx];
    if win.active > tidx || win.active >= win.tabs.len() {
      win.active = win.active.saturating_sub(1).min(win.tabs.len() - 1);
    }
    self.after_switch(ctx, widx);
    if was_active && self.windows[widx].focused {
      self.report_focus(ctx, widx, true);
    }
  }

  /// Tear a window down: release every tab's sources and remove it; exit when
  /// the last window closes unless this is a resident server.
  pub(super) fn close(&mut self, ctx: &mut dyn WindowCtx, id: WindowId) {
    self.close_with_status(ctx, id, None);
  }

  pub(super) fn close_failed(&mut self, ctx: &mut dyn WindowCtx, id: WindowId) {
    self.close_with_status(ctx, id, Some(1));
  }

  fn close_with_status(
    &mut self,
    ctx: &mut dyn WindowCtx,
    id: WindowId,
    failure: Option<u8>,
  ) {
    let Some(idx) = self.win_index(id) else {
      return;
    };
    if let Some(code) = failure {
      if !self.resident {
        // Preserve the failure even if other windows are still open.
        self.exit_code = code;
      }
    } else if self.exit_code == 0
      && self.windows.len() == 1
      && let Some(code) =
        self.windows[idx].tabs.iter().find_map(|t| t.held_exit)
    {
      self.exit_code = code;
    }
    for tab in self.take_window(ctx, idx).tabs {
      let code = failure.or(tab.held_exit).unwrap_or(0);
      release_tab(ctx, tab, code);
    }
    self.window_gone(ctx, id);
    self.mark_unsaved(ctx);
  }

  /// Remove window `idx` from the app, cancelling its own loop sources.
  pub(super) fn take_window(
    &mut self,
    ctx: &mut dyn WindowCtx,
    idx: usize,
  ) -> WinState {
    let win = self.windows.remove(idx);
    for tok in [win.autoscroll_token, win.resize_token, win.touch_token]
      .into_iter()
      .flatten()
    {
      ctx.unwatch(tok);
      ctx.cancel_timer(tok);
    }
    self.drop_unused_font_size(win.font_size);
    win
  }

  /// Close the toplevel of a window already taken out, and exit when it was
  /// the last one unless this is a resident server.
  pub(super) fn window_gone(&mut self, ctx: &mut dyn WindowCtx, id: WindowId) {
    self.update_activity_timers(ctx);
    ctx.close_window(id);
    if self.windows.is_empty() {
      if self.resident {
        #[cfg(all(target_os = "linux", target_env = "gnu"))]
        trim_idle_heap();
      } else {
        ctx.exit(self.exit_code);
      }
    } else if self.focused >= self.windows.len() {
      self.focused = self.windows.len() - 1;
    }
  }
}

impl Session {
  fn has_size(&self, size: GridSize) -> bool {
    self.cell == size.cell
      && self.term.grid().cols() == usize::from(size.cols)
      && self.term.grid().rows() == usize::from(size.rows)
  }

  pub(super) fn send_response(&mut self, ctx: &mut dyn WindowCtx) {
    let reply = self.term.take_response();
    if !reply.is_empty() {
      self.send_input(ctx, &[&reply]);
    }
  }

  fn send_resize_report(
    &mut self,
    ctx: &mut dyn WindowCtx,
    report: ResizeReport,
  ) {
    let bytes = report.as_bytes();
    if self.deferred_resize.is_some()
      || self.input.len() + bytes.len() > MAX_PENDING_INPUT
    {
      self.deferred_resize = Some(report);
    } else {
      self.send_input(ctx, &[bytes]);
    }
  }

  /// Keep an input event intact when rejecting it under sustained backpressure.
  pub(super) fn send_input(
    &mut self,
    ctx: &mut dyn WindowCtx,
    mut chunks: &[&[u8]],
  ) {
    let Some(token) = self.write_token else {
      return;
    };
    let demand = chunks
      .iter()
      .fold(self.input.len(), |n, chunk| n.saturating_add(chunk.len()));
    if demand > MAX_PENDING_INPUT || self.deferred_resize.is_some() {
      tracing::debug!("pty input queue full; discarding new input");
      return;
    }
    let was_empty = self.input.is_empty();
    if was_empty {
      while let Some((&first, rest)) = chunks.split_first() {
        chunks = rest;
        if first.is_empty() {
          continue;
        }
        match self.pty.try_write(first) {
          Ok(n) if n == first.len() => {},
          Ok(n) => {
            self.input.extend(&first[n..]);
            break;
          },
          Err(err) => {
            tracing::debug!("write to pty: {err}");
            return;
          },
        }
      }
    }
    for chunk in chunks {
      self.input.extend(*chunk);
    }
    if was_empty
      && !self.input.is_empty()
      && !ctx.watch_writable(self.pty.master().as_raw_fd(), token)
    {
      self.input = VecDeque::new();
    }
  }

  pub(super) fn flush_input(&mut self, ctx: &mut dyn WindowCtx) {
    let Some(token) = self.write_token else {
      return;
    };
    if !self.input.is_empty() {
      match self.pty.try_write(self.input.as_slices().0) {
        Ok(n) => {
          self.input.drain(..n);
        },
        Err(err) => {
          tracing::debug!("write to pty: {err}");
          self.input.clear();
          self.deferred_resize = None;
        },
      }
    }
    if let Some(report) = self.deferred_resize.as_ref()
      && self.input.len() + report.as_bytes().len() <= MAX_PENDING_INPUT
    {
      self.input.extend(report.as_bytes());
      self.deferred_resize = None;
    }
    if self.input.is_empty() {
      ctx.unwatch(token);
      if self.input.capacity() > 64 * 1024 {
        self.input = VecDeque::new();
      }
    }
  }

  fn stop_input(&mut self, ctx: &mut dyn WindowCtx) {
    if let Some(token) = self.write_token.take() {
      ctx.unwatch(token);
    }
    self.input = VecDeque::new();
    self.deferred_resize = None;
  }
}

impl Tab {
  /// Read and feed the pty until `deadline` or until it runs dry, returning
  /// whether anything was fed and whether the pty hung up.
  #[expect(
    clippy::absolute_paths,
    reason = "the pty read uses rustix's explicit platform io type"
  )]
  pub(super) fn drain(
    &mut self,
    ctx: &mut dyn WindowCtx,
    deadline: Instant,
  ) -> (bool, bool) {
    let mut buf = [0u8; 4096];
    // Coalesce short output bursts without starving input and repainting
    // when output is continuous. The level-triggered watch will fire again
    // if bytes remain unread.
    let mut fed = false;
    while Instant::now() < deadline {
      let Some(session) = self.session.as_ref() else {
        return (fed, false);
      };
      let n = match rustix::io::read(session.pty.master(), &mut buf) {
        Ok(n) if n > 0 => n,
        Err(rustix::io::Errno::INTR) => continue,
        Err(rustix::io::Errno::AGAIN) => break,
        _ => return (fed, true),
      };
      self.feed(ctx, &buf[..n]);
      fed = true;
      self.unsaved = true;
    }
    if fed {
      self.apply_resume_reports();
    }
    (fed, false)
  }

  pub(super) fn sync_active(&self) -> bool {
    self
      .session
      .as_ref()
      .is_some_and(|s| s.term.grid().sync_active())
  }

  fn feed(&mut self, ctx: &mut dyn WindowCtx, mut bytes: &[u8]) {
    if self.pending_resize.is_some() && self.sync_active() {
      let Some(s) = self.session.as_mut() else {
        return;
      };
      let (cw, ch) = s.cell;
      let consumed = s.term.feed_until_sync_end(
        &mut s.parser,
        bytes,
        (u32::from(cw), u32::from(ch)),
      );
      bytes = &bytes[consumed..];
      if !s.term.grid().sync_active() {
        self.end_sync(ctx);
      }
    }
    if let Some(s) = self.session.as_mut()
      && !bytes.is_empty()
    {
      let (cw, ch) = s.cell;
      s.term
        .feed(&mut s.parser, bytes, (u32::from(cw), u32::from(ch)));
    }
  }

  pub(super) fn end_sync(&mut self, ctx: &mut dyn WindowCtx) {
    if let Some(token) = self.sync_token.take() {
      ctx.cancel_timer(token);
    }
    if let Some(session) = self.session.as_mut() {
      session.term.grid_mut().set_sync(false);
    }
    self.apply_pending_resize(ctx);
  }

  fn apply_pending_resize(&mut self, ctx: &mut dyn WindowCtx) {
    let (Some(size), Some(session)) =
      (self.pending_resize.take(), self.session.as_mut())
    else {
      return;
    };
    let GridSize { cols, rows, cell } = size;
    let report = session.term.resize(
      usize::from(cols),
      usize::from(rows),
      (u32::from(cell.0), u32::from(cell.1)),
    );
    if let Err(err) = session.pty.resize(cols, rows, cell) {
      tracing::warn!("resize pty: {err}");
    }
    session.cell = cell;
    // Readers can query the new PTY size as soon as the report arrives.
    session.send_response(ctx);
    if let Some(report) = report {
      session.send_resize_report(ctx, report);
    }
    self.resized_at = Some(Instant::now());
  }
}

/// Drop one tab's loop sources and answer its client, if it has one. Dropping
/// the session's [`Pty`] stops and reaps the shell.
pub(super) fn release_tab(ctx: &mut dyn WindowCtx, mut tab: Tab, code: u8) {
  for tok in [Some(tab.pty_token), tab.flash_token, tab.sync_token]
    .into_iter()
    .flatten()
  {
    ctx.unwatch(tok);
    ctx.cancel_timer(tok);
  }
  if let Some(session) = tab.session.as_mut() {
    session.stop_input(ctx);
  }
  if let Some(client) = tab.client.take() {
    ipc::send_exit(client, code);
  }
}

#[cfg(all(target_os = "linux", target_env = "gnu"))]
#[expect(unsafe_code, reason = "glibc's thread-safe allocator trim API")]
pub(super) fn trim_idle_heap() {
  use libc::malloc_trim;

  // Scrollback rows and image buffers are gone, but glibc can keep their
  // pages resident. Trim only when the server has no windows to service.
  // SAFETY: The argument is a byte count; live allocations remain valid.
  unsafe { malloc_trim(0) };
}
