//! Screen resizing and soft-wrap reflow.

use std::{collections::VecDeque, mem};

use super::{Cell, Grid, Line, default_tabs};

impl Grid {
  /// Resize the screen. On the main screen this reflows: soft-wrapped runs are
  /// rejoined into logical lines and rewrapped to the new width, across both
  /// scrollback and the live screen, keeping the cursor on its content. The
  /// alternate screen just clips, since its apps repaint on resize.
  pub fn resize(&mut self, cols: usize, rows: usize) {
    let cols = cols.max(1);
    let rows = rows.max(1);
    if (cols, rows) == (self.cols, self.rows) {
      return;
    }
    self.clear_sized_runs();
    if self.alt_saved.is_some() {
      self.clip_resize(cols, rows);
    } else if cols == self.cols && !self.reflow_pending {
      self.resize_rows(rows);
    } else {
      self.reflow_resize(cols, rows);
    }
    self.clear_selection();
    self.clear_search();
    self.rows = rows;
    self.top = 0;
    self.bottom = rows - 1;
    self.left = 0;
    self.right = cols - 1;
    if cols != self.cols {
      self.tabs = default_tabs(cols);
    }
    self.cols = cols;
    self.cursor.x = self.cursor.x.min(cols - 1);
    self.cursor.y = self.cursor.y.min(rows - 1);
    self.wrap_pending = false;
    self.view_offset = 0;
  }

  /// Clip-resize the live screen and the saved primary (alternate screen).
  fn clip_resize(&mut self, cols: usize, rows: usize) {
    self.reflow_pending |= cols != self.cols && !self.scrollback.is_empty();
    for line in &mut self.lines {
      line.cells.resize(cols, Cell::default());
    }
    self.lines.resize_with(rows, || Line::blank(cols));
    if let Some(saved) = self.alt_saved.as_mut() {
      for line in saved.iter_mut() {
        line.cells.resize(cols, Cell::default());
      }
      saved.resize_with(rows, || Line::blank(cols));
    }
  }

  fn resize_rows(&mut self, rows: usize) {
    let last_content = self
      .lines
      .iter()
      .rposition(|line| line.cells.iter().any(|c| !c.is_default_padding()))
      .unwrap_or(0);
    self.lines.truncate(last_content.max(self.cursor.y) + 1);

    let pushed = self.lines.len().saturating_sub(rows);
    self
      .scrollback
      .extend(self.lines.drain(..pushed).map(Line::trimmed));
    self.cursor.y = self.cursor.y.saturating_sub(pushed);

    let pulled = (rows - self.lines.len()).min(self.scrollback.len());
    if pulled > 0 {
      let mut live = Vec::with_capacity(rows);
      for _ in 0..pulled {
        if let Some(line) = self.scrollback.pop_back() {
          live.push(line);
        }
      }
      live.reverse();
      live.append(&mut self.lines);
      self.lines = live;
      self.cursor.y += pulled;
    }
    for line in &mut self.lines {
      line.cells.resize(self.cols, Cell::default());
    }
    self.lines.resize_with(rows, || Line::blank(self.cols));
    while self.scrollback.len() > self.scrollback_cap {
      self.scrollback.pop_front();
    }
  }

  /// Reflow scrollback + live content to a new width, rewrapping soft-wrapped
  /// paragraphs and repositioning the cursor onto its character.
  fn reflow_resize(&mut self, cols: usize, rows: usize) {
    let cursor_abs = self.scrollback.len() + self.cursor.y;
    let mut new_lines =
      Vec::with_capacity(self.scrollback.len() + self.lines.len());
    let mut old = mem::take(&mut self.scrollback)
      .into_iter()
      .chain(mem::take(&mut self.lines))
      .enumerate();
    let mut retained = 0;
    let mut new_cursor_abs = 0;
    let mut new_cursor_col = 0;

    while let Some((abs, mut line)) = old.next() {
      let mut cursor_off = (abs == cursor_abs).then_some(self.cursor.x);
      while line.wrapped {
        let Some((abs, next)) = old.next() else {
          break;
        };
        if abs == cursor_abs {
          cursor_off = Some(line.cells.len() + self.cursor.x);
        }
        line.cells.extend(next.cells);
        line.wrapped = next.wrapped;
      }
      let trim = line
        .cells
        .iter()
        .rposition(|c| !c.is_default_padding())
        .map_or(0, |p| p + 1);
      line.cells.truncate(trim);
      let first = new_lines.len();
      let chunks = line.cells.len().div_ceil(cols).max(1);
      if let Some(off) = cursor_off {
        let off = off.min(line.cells.len());
        let chunk = (off / cols).min(chunks - 1);
        new_cursor_abs = first + chunk;
        new_cursor_col = (off - chunk * cols).min(cols - 1);
      }
      if trim > 0 || cursor_off.is_some() {
        retained = first + chunks;
      }
      for ci in (1..chunks).rev() {
        new_lines.push(Line {
          cells:   line.cells.split_off(ci * cols),
          wrapped: ci + 1 < chunks,
          prompt:  None,
        });
      }
      line.wrapped = chunks > 1;
      if chunks > 1 && line.cells.capacity() > cols.saturating_mul(2) {
        line.cells.shrink_to(cols);
      }
      new_lines.push(line);
      new_lines[first..].reverse();
    }
    new_lines.truncate(retained);

    let live_start = new_lines.len().saturating_sub(rows);
    let mut live = new_lines.split_off(live_start);
    for line in &mut live {
      line.cells.resize(cols, Cell::default());
    }
    live.resize_with(rows, || Line::blank(cols));
    let mut scrollback = VecDeque::from(new_lines);
    while scrollback.len() > self.scrollback_cap {
      scrollback.pop_front();
    }

    self.cursor.y = new_cursor_abs.saturating_sub(live_start).min(rows - 1);
    self.cursor.x = new_cursor_col;
    self.lines = live;
    self.scrollback = scrollback;
    self.reflow_pending = false;
  }
}
