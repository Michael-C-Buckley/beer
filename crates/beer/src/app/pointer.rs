//! Pointer reporting, selection, and touch input.

use std::{num::NonZeroU16, time::Instant};

use beer_protocols::mouse;
use beer_window::{
  CursorIcon,
  PointerButton,
  PointerEvent,
  Scroll,
  TouchEvent,
  WindowCtx,
};

use super::{
  AUTOSCROLL_MS,
  App,
  MULTI_CLICK_MS,
  SelectionPress,
  TOUCH_HOLD_MS,
  TouchState,
};
use crate::{
  bindings::MouseButton,
  grid::{MouseEncoding, MouseProtocol},
};

const SELECTION_DRAG_PX: f64 = 3.0;

fn crossed_drag_threshold(start: (f64, f64), end: (f64, f64)) -> bool {
  let (dx, dy) = (end.0 - start.0, end.1 - start.1);
  dx.mul_add(dx, dy * dy) >= SELECTION_DRAG_PX * SELECTION_DRAG_PX
}

const fn button_code(b: PointerButton) -> Option<u8> {
  match b {
    PointerButton::Left => Some(0),
    PointerButton::Middle => Some(1),
    PointerButton::Right => Some(2),
    PointerButton::Other(_) => None,
  }
}

const fn mouse_button(b: PointerButton) -> Option<MouseButton> {
  match b {
    PointerButton::Left => Some(MouseButton::Left),
    PointerButton::Middle => Some(MouseButton::Middle),
    PointerButton::Right => Some(MouseButton::Right),
    PointerButton::Other(_) => None,
  }
}

#[expect(
  clippy::cast_possible_truncation,
  reason = "only whole scroll lines are emitted; fractional motion is retained"
)]
fn scroll_lines(
  pending: &mut f64,
  scroll: Scroll,
  cell_h: f64,
  multiplier: f64,
) -> isize {
  if multiplier <= 0.0 {
    *pending = 0.0;
    return 0;
  }
  let delta = if scroll.discrete {
    scroll.dy * 3.0 * cell_h
  } else {
    scroll.dy
  };
  *pending += delta * multiplier;
  let lines = (*pending / cell_h).trunc();
  let consumed = lines * cell_h;
  *pending -= consumed;
  lines as isize
}

#[expect(
  clippy::cast_possible_truncation,
  reason = "discrete wheel motion is rounded back to integer 120ths of a notch"
)]
fn wheel_zoom_steps(pending: &mut i32, dy: f64) -> i32 {
  const UNITS_PER_NOTCH: i32 = 120;
  // Up is negative in pointer coordinates but increases the font size.
  let units = (dy * f64::from(UNITS_PER_NOTCH)).round() as i32;
  let total = pending.saturating_sub(units);
  *pending = total % UNITS_PER_NOTCH;
  total / UNITS_PER_NOTCH
}

impl App {
  pub(super) fn on_pointer_event(
    &mut self,
    ctx: &mut dyn WindowCtx,
    idx: usize,
    event: PointerEvent,
  ) {
    self.ensure_renderer(idx);
    let win = &self.windows[idx];
    let cell_h =
      f64::from(win.metrics.height) * 120.0 / f64::from(win.scale120);
    match event {
      PointerEvent::Enter { x, y } => {
        self.windows[idx].pointer_pos = (x, y);
        self.windows[idx].pointer_hidden = false;
        self.update_hover(ctx, idx);
        self.pointer_drag(ctx, idx);
      },
      PointerEvent::Leave => {},
      PointerEvent::Motion { x, y } => {
        self.windows[idx].pointer_pos = (x, y);
        self.reveal_pointer(ctx, idx);
        let win = &self.windows[idx];
        let selecting = win.selecting || win.selection_press.is_some();
        if win.pressed_button.is_none()
          && !selecting
          && self.on_tab_bar(idx, x, y)
        {
          self.update_hover(ctx, idx);
          return;
        }
        if !selecting && self.try_report_motion(ctx, idx) {
          if self.windows[idx].bar_hovered {
            self.update_hover(ctx, idx);
          }
          return;
        }
        if !self.windows[idx].selecting {
          self.update_hover(ctx, idx);
        }
        self.pointer_drag(ctx, idx);
      },
      PointerEvent::Press { x, y, button } => {
        self.windows[idx].pointer_pos = (x, y);
        if self.on_tab_bar(idx, x, y) {
          self.windows[idx].bar_pressed = Some(button);
          self.tab_bar_press(ctx, idx, (x, y), button);
          return;
        }
        if let Some(code) = button_code(button)
          && self.try_report_button(ctx, idx, code, true)
        {
          self.windows[idx].pressed_button = Some(code);
          return;
        }
        if let Some(mb) = mouse_button(button)
          && let Some(action) = self.bindings.mouse_action(mb, self.modifiers)
        {
          self.dispatch_action(ctx, idx, action);
          return;
        }
        if button == PointerButton::Left {
          self.pointer_press(idx);
        }
      },
      PointerEvent::Release { x, y, button } => {
        self.windows[idx].pointer_pos = (x, y);
        if self.windows[idx].bar_pressed == Some(button) {
          self.windows[idx].bar_pressed = None;
          return;
        }
        if button == PointerButton::Left
          && (self.windows[idx].selecting
            || self.windows[idx].selection_press.is_some())
        {
          self.pointer_release(ctx, idx);
          return;
        }
        if let Some(code) = button_code(button)
          && self.try_report_button(ctx, idx, code, false)
          && self.windows[idx].pressed_button == Some(code)
        {
          self.windows[idx].pressed_button = None;
        }
      },
      PointerEvent::Axis { x, y, scroll } => {
        if scroll.dy == 0.0 {
          return;
        }
        let mods = self.modifiers;
        if scroll.discrete
          && mods.ctrl
          && !mods.shift
          && !mods.alt
          && !mods.logo
        {
          let win = &mut self.windows[idx];
          let steps = wheel_zoom_steps(&mut win.zoom_pending, scroll.dy);
          if steps != 0 {
            let size = if steps > 0 {
              win.font_size.saturating_add_px(steps.unsigned_abs())
            } else {
              win.font_size.saturating_sub_px(steps.unsigned_abs())
            };
            self.change_font_size(ctx, idx, size);
          }
          return;
        }
        if self.on_tab_bar(idx, x, y) {
          let win = &mut self.windows[idx];
          if !scroll.discrete {
            win.bar_scroll += scroll.dy;
            if win.bar_scroll.abs() < 3.0 * cell_h {
              return;
            }
          }
          win.bar_scroll = 0.0;
          self.step_tab(ctx, idx, if scroll.dy < 0.0 { -1 } else { 1 });
          return;
        }
        let lines = scroll_lines(
          &mut self.windows[idx].scroll_pending,
          scroll,
          cell_h,
          self.config.mouse.scroll_multiplier.max(0.0),
        );
        if lines == 0 {
          return;
        }
        let up = lines < 0;
        let lines = lines.saturating_abs();
        if self.mouse_reporting(idx) {
          let code = if up { 64 } else { 65 };
          for _ in 0..lines.clamp(1, 8) {
            self.try_report_button(ctx, idx, code, true);
          }
          return;
        }
        let alt = self.windows[idx]
          .session()
          .is_some_and(|s| s.term.grid().alt_active());
        if alt && self.config.mouse.alternate_scroll {
          self.alternate_scroll(ctx, idx, up, lines.clamp(1, 8));
          return;
        }
        self.scroll_view(idx, if up { lines } else { -lines });
      },
    }
  }

  #[expect(
    clippy::cast_possible_truncation,
    reason = "a click interval in ms is far below u32::MAX"
  )]
  fn pointer_press(&mut self, idx: usize) {
    let (px, py) = self.windows[idx].pointer_pos;
    let Some((row, col)) = self.cell_at(idx, px, py) else {
      return;
    };
    let count = match self.windows[idx].last_click {
      Some((t, r, c, n))
        if t.elapsed().as_millis() as u32 <= MULTI_CLICK_MS
          && r == row
          && c == col =>
      {
        n % 3 + 1
      },
      _ => 1,
    };
    self.windows[idx].last_click = Some((Instant::now(), row, col, count));
    let link = self.link_under_pointer(idx);
    let ctrl = self.modifiers.ctrl;
    let Some(session) = self.windows[idx].session_mut() else {
      return;
    };
    let grid = session.term.grid_mut();
    match count {
      2 => grid.select_word(row, col),
      3 => grid.select_line(row),
      _ => grid.arm_selection(row, col, ctrl),
    }
    let win = &mut self.windows[idx];
    win.selecting = count != 1;
    win.selection_press = (count == 1).then_some(SelectionPress {
      position: (px, py),
      link,
    });
    win.needs_draw = true;
  }

  fn pointer_drag(&mut self, ctx: &mut dyn WindowCtx, idx: usize) {
    let win = &self.windows[idx];
    let point = win.pointer_pos;
    let pending = win.selection_press.as_ref();
    if pending
      .is_some_and(|press| !crossed_drag_threshold(press.position, point))
      || (pending.is_none() && !win.selecting)
    {
      return;
    }
    let Some((row, col)) = self.cell_at(idx, point.0, point.1) else {
      return;
    };
    let win = &mut self.windows[idx];
    if win.selection_press.is_some() {
      win.last_click = None;
      win.selecting = win
        .session_mut()
        .is_some_and(|s| s.term.grid_mut().begin_armed_selection(row, col));
      if !win.selecting {
        return;
      }
      win.selection_press = None;
    } else if win
      .last_click
      .is_none_or(|(_, r, c, _)| (r, c) != (row, col))
    {
      win.last_click = None;
      if let Some(session) = win.session_mut() {
        session.term.grid_mut().extend_selection(row, col);
      }
    }
    win.needs_draw = true;
    // Arm/disarm edge autoscroll.
    let (py, height) =
      (self.windows[idx].pointer_pos.1, self.windows[idx].height);
    let dir = if py < 0.0 {
      1
    } else if py >= f64::from(height) {
      -1
    } else {
      0
    };
    self.windows[idx].autoscroll = dir;
    if dir != 0 && self.windows[idx].autoscroll_token.is_none() {
      let tok = self.alloc_token();
      self.windows[idx].autoscroll_token = Some(tok);
      ctx.arm_timer(tok, 0);
    }
  }

  pub(super) fn autoscroll_step(
    &mut self,
    ctx: &mut dyn WindowCtx,
    idx: usize,
  ) {
    if !self.windows[idx].selecting || self.windows[idx].autoscroll == 0 {
      if let Some(tok) = self.windows[idx].autoscroll_token.take() {
        ctx.cancel_timer(tok);
      }
      return;
    }
    let dir = self.windows[idx].autoscroll;
    if let Some(session) = self.windows[idx].session_mut() {
      session.term.scroll_view(dir);
    }
    let height = self.windows[idx].height;
    let edge_y = if dir > 0 {
      0.0
    } else {
      f64::from(height) - 1.0
    };
    let px = self.windows[idx].pointer_pos.0;
    let cell = self.cell_at(idx, px, edge_y);
    if let Some((row, col)) = cell
      && let Some(session) = self.windows[idx].session_mut()
    {
      session.term.grid_mut().extend_selection(row, col);
    }
    self.windows[idx].needs_draw = true;
    if let Some(tok) = self.windows[idx].autoscroll_token {
      ctx.arm_timer(tok, AUTOSCROLL_MS);
    }
  }

  fn pointer_release(&mut self, ctx: &mut dyn WindowCtx, idx: usize) {
    if self.windows[idx].selection_press.is_some() {
      self.pointer_drag(ctx, idx);
    }
    if let Some(press) = self.windows[idx].selection_press.take() {
      let valid = self.windows[idx]
        .session_mut()
        .is_some_and(|s| s.term.grid_mut().cancel_armed_selection());
      if valid {
        self.maybe_open_clicked_link(idx, press.link);
      } else {
        self.windows[idx].last_click = None;
      }
      return;
    }
    if !self.windows[idx].selecting {
      return;
    }
    self.windows[idx].selecting = false;
    self.windows[idx].autoscroll = 0;
    if let Some(tok) = self.windows[idx].autoscroll_token.take() {
      ctx.cancel_timer(tok);
    }
    self.set_primary(ctx, idx);
  }

  fn mouse_reporting(&self, idx: usize) -> bool {
    self.windows[idx]
      .session()
      .is_some_and(|s| s.term.grid().mouse_protocol() != MouseProtocol::Off)
      && !self.modifiers.shift
  }

  #[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "pixel→cell mapping is clamped to the grid bounds"
  )]
  fn report_screen_cell(&self, idx: usize) -> Option<(usize, usize)> {
    let w = &self.windows[idx];
    let session = w.session()?;
    let m = w.metrics;
    let (pad_x, pad_y) = self.grid_origin(idx);
    let (pad_x, pad_y) = (f64::from(pad_x), f64::from(pad_y));
    let (ppx, ppy) = (
      self.to_phys_f(w, w.pointer_pos.0),
      self.to_phys_f(w, w.pointer_pos.1),
    );
    let grid = session.term.grid();
    let col = ((ppx - pad_x).max(0.0) as usize / m.width as usize)
      .min(grid.cols().saturating_sub(1));
    let row = ((ppy - pad_y).max(0.0) as usize / m.height as usize)
      .min(grid.rows().saturating_sub(1));
    Some((col, row))
  }

  /// The pointer position in physical pixels relative to the grid origin, for
  /// SGR-pixel (1016) mouse reports.
  #[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "the pointer offset is non-negative and bounded by the surface"
  )]
  fn report_screen_pixel(&self, idx: usize) -> Option<(usize, usize)> {
    let w = &self.windows[idx];
    w.session()?;
    let (pad_x, pad_y) = self.grid_origin(idx);
    let (pad_x, pad_y) = (f64::from(pad_x), f64::from(pad_y));
    let x = (self.to_phys_f(w, w.pointer_pos.0) - pad_x).max(0.0) as usize;
    let y = (self.to_phys_f(w, w.pointer_pos.1) - pad_y).max(0.0) as usize;
    Some((x, y))
  }

  /// The coordinate a mouse report carries: pixels for the SGR-pixel encoding,
  /// otherwise the `cell` already resolved for deduplication.
  fn report_coord(
    &self,
    idx: usize,
    enc: MouseEncoding,
    cell: (usize, usize),
  ) -> (usize, usize) {
    if enc == MouseEncoding::SgrPixel {
      self.report_screen_pixel(idx).unwrap_or(cell)
    } else {
      cell
    }
  }

  fn try_report_button(
    &mut self,
    ctx: &mut dyn WindowCtx,
    idx: usize,
    code: u8,
    pressed: bool,
  ) -> bool {
    let Some((proto, enc)) = self.windows[idx].session().map(|s| {
      (
        s.term.grid().mouse_protocol(),
        s.term.grid().mouse_encoding(),
      )
    }) else {
      return false;
    };
    if proto == MouseProtocol::Off || self.modifiers.shift {
      return false;
    }
    if (pressed || proto != MouseProtocol::X10)
      && let Some((col, row)) = self.report_screen_cell(idx)
    {
      let (x, y) = self.report_coord(idx, enc, (col, row));
      let bytes =
        mouse::encode_mouse(enc, code, x, y, pressed, false, self.modifiers);
      self.write_to_pty(ctx, idx, &bytes);
      self.windows[idx].last_report_cell = Some((col, row));
    }
    true
  }

  fn try_report_motion(&mut self, ctx: &mut dyn WindowCtx, idx: usize) -> bool {
    let Some((proto, enc)) = self.windows[idx].session().map(|s| {
      (
        s.term.grid().mouse_protocol(),
        s.term.grid().mouse_encoding(),
      )
    }) else {
      return false;
    };
    if proto == MouseProtocol::Off || self.modifiers.shift {
      return false;
    }
    let wants = match proto {
      MouseProtocol::Any => true,
      MouseProtocol::Button => self.windows[idx].pressed_button.is_some(),
      _ => false,
    };
    if wants
      && let Some((col, row)) = self.report_screen_cell(idx)
      && self.windows[idx].last_report_cell != Some((col, row))
    {
      let code = self.windows[idx].pressed_button.unwrap_or(3);
      let (x, y) = self.report_coord(idx, enc, (col, row));
      let bytes =
        mouse::encode_mouse(enc, code, x, y, true, true, self.modifiers);
      self.write_to_pty(ctx, idx, &bytes);
      self.windows[idx].last_report_cell = Some((col, row));
    }
    true
  }

  pub(super) fn report_focus(
    &mut self,
    ctx: &mut dyn WindowCtx,
    idx: usize,
    focused: bool,
  ) {
    if self.windows[idx]
      .session()
      .is_some_and(|s| s.term.grid().focus_events())
    {
      self.write_to_pty(ctx, idx, if focused { b"\x1b[I" } else { b"\x1b[O" });
    }
  }

  fn link_under_pointer(&self, idx: usize) -> Option<NonZeroU16> {
    let (px, py) = self.windows[idx].pointer_pos;
    let (row, col) = self.cell_at(idx, px, py)?;
    self.windows[idx].session()?.term.grid().link_at(row, col)
  }

  /// Hide the pointer while the user types, like `foot`. Restored on the next
  /// pointer motion by [`Self::reveal_pointer`].
  pub(super) fn hide_pointer(&mut self, ctx: &mut dyn WindowCtx, idx: usize) {
    if !self.windows[idx].pointer_hidden {
      self.windows[idx].pointer_hidden = true;
      ctx.set_cursor(self.windows[idx].id, CursorIcon::Hidden);
    }
  }

  /// Reveal a pointer hidden by typing, restoring the hover-appropriate cursor.
  fn reveal_pointer(&mut self, ctx: &mut dyn WindowCtx, idx: usize) {
    if self.windows[idx].pointer_hidden {
      self.windows[idx].pointer_hidden = false;
      self.update_hover(ctx, idx);
    }
  }

  fn update_hover(&mut self, ctx: &mut dyn WindowCtx, idx: usize) {
    let id = self.windows[idx].id;
    let (hx, hy) = self.windows[idx].pointer_pos;
    self.windows[idx].bar_hovered = self.on_tab_bar(idx, hx, hy);
    if self.windows[idx].bar_hovered {
      if self.windows[idx].hovered_link.take().is_some() {
        self.windows[idx].snaps.clear();
        self.windows[idx].needs_draw = true;
      }
      ctx.set_cursor(id, CursorIcon::Default);
      return;
    }
    let link = self.link_under_pointer(idx);
    if link != self.windows[idx].hovered_link {
      self.windows[idx].hovered_link = link;
      self.windows[idx].snaps.clear();
      self.windows[idx].needs_draw = true;
    }
    // A hand over hyperlinks, the I-beam otherwise. Set it every hover update
    // so entering the window applies it even when the hovered link is
    // unchanged.
    ctx.set_cursor(
      id,
      if link.is_some() {
        CursorIcon::Pointer
      } else {
        CursorIcon::Text
      },
    );
  }

  fn maybe_open_clicked_link(
    &mut self,
    idx: usize,
    pressed_link: Option<NonZeroU16>,
  ) {
    let Some(pressed_link) = pressed_link else {
      return;
    };
    if self.link_under_pointer(idx) != Some(pressed_link) {
      return;
    }
    let uri = self.windows[idx].session().and_then(|session| {
      session
        .term
        .grid()
        .link_uri(pressed_link)
        .map(str::to_owned)
    });
    if let Some(uri) = uri {
      self.open_url(&uri);
    }
  }

  pub(super) fn on_touch_event(
    &mut self,
    ctx: &mut dyn WindowCtx,
    idx: usize,
    event: TouchEvent,
  ) {
    self.ensure_renderer(idx);
    match event {
      TouchEvent::Down { id, x, y } => self.touch_down(ctx, idx, id, x, y),
      TouchEvent::Up { id } => self.touch_up(ctx, idx, id),
      TouchEvent::Cancel => self.clear_touch(ctx, idx),
      TouchEvent::Motion { id, x, y } => {
        self.touch_motion(ctx, idx, id, x, y);
      },
    }
  }

  fn touch_down(
    &mut self,
    ctx: &mut dyn WindowCtx,
    idx: usize,
    id: i32,
    x: f64,
    y: f64,
  ) {
    if self.windows[idx].touch.is_some() {
      return;
    }
    if self.on_tab_bar(idx, x, y) {
      self.tab_bar_press(ctx, idx, (x, y), PointerButton::Left);
      return;
    }
    let token = self.alloc_token();
    self.windows[idx].touch = Some(TouchState {
      id,
      x,
      start_y: y,
      last_y: y,
      acc: 0.0,
      selecting: false,
    });
    self.windows[idx].touch_token = Some(token);
    ctx.arm_timer(token, TOUCH_HOLD_MS);
  }

  fn touch_up(&mut self, ctx: &mut dyn WindowCtx, idx: usize, id: i32) {
    let Some(touch) = self.windows[idx].touch.as_ref() else {
      return;
    };
    if touch.id != id {
      return;
    }
    if touch.selecting {
      self.set_primary(ctx, idx);
    }
    self.clear_touch(ctx, idx);
  }

  #[expect(
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    reason = "touch scroll deltas are small line counts"
  )]
  fn touch_motion(
    &mut self,
    ctx: &mut dyn WindowCtx,
    idx: usize,
    id: i32,
    x: f64,
    y: f64,
  ) {
    let cell_h = f64::from(self.windows[idx].metrics.height);
    let Some(mut touch) = self.windows[idx].touch.take() else {
      return;
    };
    if touch.id != id {
      self.windows[idx].touch = Some(touch);
      return;
    }
    touch.x = x;
    if touch.selecting {
      self.extend_touch_selection(idx, x, y);
      self.windows[idx].touch = Some(touch);
      return;
    }
    if (y - touch.start_y).abs() >= cell_h / 2.0
      && let Some(token) = self.windows[idx].touch_token.take()
    {
      ctx.cancel_timer(token);
    }
    touch.acc += y - touch.last_y;
    touch.last_y = y;
    let lines = (touch.acc / cell_h) as isize;
    if lines != 0 {
      touch.acc = (lines as f64).mul_add(-cell_h, touch.acc);
      if let Some(session) = self.windows[idx].session_mut() {
        session.term.scroll_view(lines);
        self.windows[idx].needs_draw = true;
      }
    }
    self.windows[idx].touch = Some(touch);
  }

  fn extend_touch_selection(&mut self, idx: usize, x: f64, y: f64) {
    if let Some((row, col)) = self.cell_at(idx, x, y)
      && let Some(session) = self.windows[idx].session_mut()
    {
      session.term.grid_mut().extend_selection(row, col);
      self.windows[idx].needs_draw = true;
    }
  }

  fn clear_touch(&mut self, ctx: &mut dyn WindowCtx, idx: usize) {
    if let Some(token) = self.windows[idx].touch_token.take() {
      ctx.cancel_timer(token);
    }
    self.windows[idx].touch = None;
  }
}

#[cfg(test)]
mod tests {
  use std::iter::repeat_with;

  use super::{Scroll, crossed_drag_threshold, scroll_lines, wheel_zoom_steps};

  fn smooth(dy: f64) -> Scroll {
    Scroll {
      dx: 0.0,
      dy,
      discrete: false,
    }
  }

  #[test]
  fn selection_drag_uses_distance_from_press() {
    let press_position = (25.0, 42.0);
    let below_threshold = (27.0, 44.0);
    let at_threshold = (22.0, 42.0);
    let above_threshold = (27.5, 44.0);
    assert!(!crossed_drag_threshold(press_position, below_threshold));
    assert!(crossed_drag_threshold(press_position, at_threshold));
    assert!(crossed_drag_threshold(press_position, above_threshold));
  }

  #[test]
  fn smooth_scroll_is_independent_of_event_fragmentation() {
    for direction in [-1.0, 1.0] {
      let mut pending = 0.0;
      let fragmented: isize = repeat_with(|| {
        scroll_lines(&mut pending, smooth(direction * 0.5), 21.0, 1.0)
      })
      .take(42)
      .sum();
      let whole = scroll_lines(&mut 0.0, smooth(direction * 21.0), 21.0, 1.0);
      assert_eq!(fragmented, whole);
      assert_eq!(whole, if direction < 0.0 { -1 } else { 1 });
      assert!(pending.abs() < f64::EPSILON);
    }
  }

  #[test]
  fn smooth_scroll_preserves_remainders_across_direction_changes() {
    let mut pending = 0.0;
    assert_eq!(scroll_lines(&mut pending, smooth(25.0), 21.0, 1.0), 1);
    assert_eq!(scroll_lines(&mut pending, smooth(-4.0), 21.0, 1.0), 0);
    assert_eq!(scroll_lines(&mut pending, smooth(-21.0), 21.0, 1.0), -1);
    assert!(pending.abs() < f64::EPSILON);
  }

  #[test]
  fn wheel_notches_and_disabled_scrolling_respect_multiplier() {
    let mut pending = 0.0;
    let wheel = Scroll {
      discrete: true,
      ..smooth(1.0)
    };
    assert_eq!(scroll_lines(&mut pending, wheel, 21.0, 1.0), 3);
    assert_eq!(scroll_lines(&mut pending, wheel, 21.0, 2.0), 6);
    assert_eq!(scroll_lines(&mut pending, smooth(20.0), 21.0, 1.0), 0);
    assert_eq!(scroll_lines(&mut pending, wheel, 21.0, 0.0), 0);
    assert_eq!(scroll_lines(&mut pending, smooth(1.0), 21.0, 1.0), 0);
  }

  #[test]
  fn fractional_wheel_notches_accumulate_into_zoom_steps() {
    let mut pending = 0;
    for (wheel_delta, expected_step) in [(-0.1, 1), (0.1, -1)] {
      for _ in 0..9 {
        assert_eq!(wheel_zoom_steps(&mut pending, wheel_delta), 0);
      }
      assert_eq!(wheel_zoom_steps(&mut pending, wheel_delta), expected_step);
      assert_eq!(pending, 0);
    }
    assert_eq!(wheel_zoom_steps(&mut pending, -2.5), 2);
    assert_eq!(wheel_zoom_steps(&mut pending, 0.5), 0);
    assert_eq!(pending, 0);
  }
}
