use super::{Cell, Flags, Grid, Point, is_word};

impl Grid {
  /// Move selection coordinates after scrollback eviction, discarding any
  /// selection or pending drag whose anchor (or head) was evicted.
  pub(super) const fn shift_selection(&mut self, n: usize) {
    if let Some((anchor, block)) = self.armed_selection {
      self.armed_selection = if anchor.row < n {
        None
      } else {
        Some((
          Point {
            row: anchor.row - n,
            ..anchor
          },
          block,
        ))
      };
    }
    if let Some((a, b)) = self.selection {
      if a.row < n || b.row < n {
        self.selection = None;
      } else {
        self.selection = Some((
          Point {
            row: a.row - n,
            ..a
          },
          Point {
            row: b.row - n,
            ..b
          },
        ));
      }
    }
  }

  pub const fn clear_selection(&mut self) {
    self.selection = None;
    self.cancel_armed_selection();
  }

  /// Clear the current selection and remember an absolute anchor without
  /// highlighting or selecting any cells until the drag begins.
  pub const fn arm_selection(&mut self, row: usize, col: usize, block: bool) {
    self.selection = None;
    self.armed_selection = Some((Point { row, col }, block));
  }

  /// Promote a pending drag using the supplied absolute point as its head.
  /// Returns false if no pending anchor remains.
  pub const fn begin_armed_selection(
    &mut self,
    row: usize,
    col: usize,
  ) -> bool {
    let Some((anchor, block)) = self.armed_selection.take() else {
      return false;
    };
    self.selection = Some((anchor, Point { row, col }));
    self.selection_block = block;
    true
  }

  /// Discard a pending anchor, returning whether one was still armed.
  pub const fn cancel_armed_selection(&mut self) -> bool {
    self.armed_selection.take().is_some()
  }

  /// Begin a linear selection at an absolute point (drag anchor).
  pub const fn start_selection(&mut self, row: usize, col: usize) {
    self.cancel_armed_selection();
    let p = Point { row, col };
    self.selection = Some((p, p));
    self.selection_block = false;
  }

  /// Move the selection head (drag), keeping the anchor fixed.
  pub const fn extend_selection(&mut self, row: usize, col: usize) {
    if let Some((_, head)) = self.selection.as_mut() {
      *head = Point { row, col };
    }
  }

  /// Select the word at an absolute point, breaking on whitespace and the
  /// default delimiter set.
  pub fn select_word(&mut self, row: usize, col: usize) {
    self.cancel_armed_selection();
    let delims = &self.word_delimiters;
    let line = self.abs_row(row);
    if col >= line.len() || !is_word(line[col].c, delims) {
      self.start_selection(row, col);
      return;
    }
    let mut lo = col;
    while lo > 0 && is_word(line[lo - 1].c, delims) {
      lo -= 1;
    }
    let mut hi = col;
    while hi + 1 < line.len() && is_word(line[hi + 1].c, delims) {
      hi += 1;
    }
    self.selection = Some((Point { row, col: lo }, Point { row, col: hi }));
    self.selection_block = false;
  }

  /// Select the whole line at an absolute row.
  pub fn select_line(&mut self, row: usize) {
    self.cancel_armed_selection();
    let last = self.abs_row(row).len().max(self.cols).saturating_sub(1);
    self.selection = Some((Point { row, col: 0 }, Point { row, col: last }));
    self.selection_block = false;
  }

  /// The rectangle `(top_row, bottom_row, left_col, right_col)` of a block
  /// selection.
  fn block_rect(&self) -> Option<(usize, usize, usize, usize)> {
    let (a, b) = self.selection?;
    Some((
      a.row.min(b.row),
      a.row.max(b.row),
      a.col.min(b.col),
      a.col.max(b.col),
    ))
  }

  /// Normalized selection (start <= end in reading order), if any.
  fn ordered_selection(&self) -> Option<(Point, Point)> {
    self.selection.map(|(a, b)| {
      if (a.row, a.col) <= (b.row, b.col) {
        (a, b)
      } else {
        (b, a)
      }
    })
  }

  /// Whether the cell at an absolute `(row, col)` falls inside the selection.
  #[cfg(test)]
  pub fn is_selected(&self, row: usize, col: usize) -> bool {
    self
      .selection_span_on(row)
      .is_some_and(|(lo, hi)| (lo..=hi).contains(&col))
  }

  /// The inclusive `(lo, hi)` column span selected on absolute row `row`.
  /// Linear selection skips empty tails and includes whole glyphs.
  pub fn selection_span_on(&self, row: usize) -> Option<(usize, usize)> {
    if self.selection_block {
      let (r0, r1, c0, c1) = self.block_rect()?;
      return (row >= r0 && row <= r1).then_some((c0, c1));
    }
    let (start, end) = self.ordered_selection()?;
    self.linear_selection_span(row, start, end, true)
  }

  fn linear_selection_span(
    &self,
    row: usize,
    start: Point,
    end: Point,
    include_vertical: bool,
  ) -> Option<(usize, usize)> {
    if row < start.row || row > end.row || row >= self.total_lines() {
      return None;
    }
    let line = self.line_at_abs(row);
    let cells = &line.cells;
    let continuation =
      |col| self.continuation_lead(row, cells, col, include_vertical);
    let last = (0..cells.len()).rev().find(|&col| {
      let lead = continuation(col).map_or(&cells[col], |(_, cell)| cell);
      has_selection_content(lead, line.wrapped)
    })?;
    let lo = if row == start.row { start.col } else { 0 };
    let mut hi = if row == end.row {
      end.col.min(last)
    } else {
      last
    };
    if lo > hi {
      return None;
    }
    let lo = continuation(lo).map_or(lo, |(col, _)| col);
    let lead = continuation(hi).map_or(hi, |(col, _)| col);
    while hi < last && continuation(hi + 1).is_some_and(|(col, _)| col == lead)
    {
      hi += 1;
    }
    Some((lo, hi))
  }

  /// Resolve the base glyph of a continuation. Clipboard spans do not
  /// count vertical continuations: they carry ink but no text of their own.
  fn continuation_lead<'a>(
    &'a self,
    row: usize,
    cells: &'a [Cell],
    col: usize,
    include_vertical: bool,
  ) -> Option<(usize, &'a Cell)> {
    let cell = &cells[col];
    if cell.flags.contains(Flags::WIDE_CONT) {
      let col = col.checked_sub(1)?;
      let lead = &cells[col];
      return lead.is_wide_lead().then_some((col, lead));
    }
    let sized = cell.sized.as_deref()?;
    let (dx, dy) = (usize::from(sized.dx), usize::from(sized.dy));
    if (dx == 0 && dy == 0) || (dy != 0 && !include_vertical) {
      return None;
    }
    let lead_col = col.checked_sub(dx)?;
    let lead_row = if dy == 0 {
      cells
    } else {
      self.abs_row(row.checked_sub(dy)?)
    };
    let lead = lead_row.get(lead_col)?;
    let base = lead.sized.as_deref()?;
    (base.dx == 0
      && base.dy == 0
      && base.size == sized.size
      && base.cols == sized.cols
      && base.rows == sized.rows)
      .then_some((lead_col, lead))
  }

  /// Copy the selected text. A linear selection joins soft wraps and omits
  /// rows without selected text at either end, returning `None` if empty.
  pub fn selection_text(&self) -> Option<String> {
    if self.selection_block {
      let (r0, r1, c0, c1) = self.block_rect()?;
      let mut out = String::new();
      for row in r0..=r1 {
        out.push_str(self.row_slice_text(row, c0, c1 + 1).trim_end());
        if row != r1 {
          out.push('\n');
        }
      }
      return Some(out);
    }
    let (start, end) = self.ordered_selection()?;
    let mut out = String::new();
    // Keep internal hard breaks, but discard everything after the last row
    // that contributed selected text.
    let mut last_text_end = 0;
    let mut logical_line_start = 0;
    let end_row = end.row.saturating_add(1).min(self.total_lines());
    for row in start.row..end_row {
      let line = self.line_at_abs(row);
      if let Some((lo, hi)) = self.linear_selection_span(row, start, end, false)
      {
        let before = out.len();
        append_cells(&mut out, &line.cells[lo..=hi]);
        if let Some(last) = out.as_bytes()[before..]
          .iter()
          .rposition(|&byte| byte != b' ')
        {
          last_text_end = before + last + 1;
        }
      }
      if !line.wrapped {
        out.truncate(last_text_end.max(logical_line_start));
        if last_text_end != 0 {
          out.push('\n');
        }
        logical_line_start = out.len();
      }
    }
    out.truncate(last_text_end);
    (!out.is_empty()).then_some(out)
  }

  /// The characters of an absolute row in `[from, to)`, skipping wide and
  /// text-sizing continuation cells. A leading text-sizing cell that holds a
  /// packed run (`OSC 66 w>0`) contributes that whole run.
  pub(super) fn row_slice_text(
    &self,
    row: usize,
    from: usize,
    to: usize,
  ) -> String {
    let mut out = String::new();
    let cells = self.abs_row(row);
    append_cells(
      &mut out,
      cells.get(from..to.min(cells.len())).unwrap_or(&[]),
    );
    out
  }
}

fn has_selection_content(cell: &Cell, wrapped: bool) -> bool {
  if cell.flags.contains(Flags::WIDE_CONT)
    || cell.flags.contains(Flags::SIZED_CONT)
  {
    return false;
  }
  // Written spaces can be interior to a logical line across a soft wrap;
  // erased cells (including BCE and other styled blanks) never extend it.
  cell.c != ' '
    || cell.combining.is_some()
    || (wrapped && cell.flags.contains(Flags::PRINTED_SPACE))
    || cell
      .sized
      .as_ref()
      .and_then(|s| s.run.as_deref())
      .is_some_and(|run| {
        if wrapped {
          !run.is_empty()
        } else {
          run.bytes().any(|b| b != b' ')
        }
      })
}

fn append_cells(out: &mut String, cells: &[Cell]) {
  for cell in cells.iter().filter(|c| {
    !c.flags.contains(Flags::WIDE_CONT) && !c.flags.contains(Flags::SIZED_CONT)
  }) {
    if let Some(run) = cell.sized.as_ref().and_then(|s| s.run.as_ref()) {
      out.push_str(run);
      continue;
    }
    out.push(cell.c);
    if let Some(marks) = &cell.combining {
      out.push_str(marks);
    }
  }
}
