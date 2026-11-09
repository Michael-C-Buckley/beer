//! Frame damage tracking and presentation.

use std::{collections::VecDeque, mem};

use beer_window::WindowCtx;

use super::{App, SYNC_TIMEOUT_MS, row_matches, row_snap, status_bar_text};

/// Presents remembered for damage, above the backend's buffer count.
const PRESENT_HISTORY: usize = 4;

impl App {
  /// Repaint window `idx` if its displayed state changed: diff rows against the
  /// acquired buffer's snapshot, render the dirty ones, present.
  pub(super) fn paint(&mut self, ctx: &mut dyn WindowCtx, idx: usize) {
    let id = self.windows[idx].id;
    if self.windows[idx].session().is_none() {
      return;
    }
    self.ensure_renderer(idx);
    // Synchronized output (DECSET 2026) withholds frames; arm a timeout so a
    // stuck `2026h` cannot freeze the window.
    let sync = self.windows[idx]
      .session()
      .is_some_and(|s| s.term.grid().sync_active());
    if sync {
      if self.windows[idx].tab().sync_token.is_none() {
        let tok = self.alloc_token();
        self.windows[idx].tab_mut().sync_token = Some(tok);
        ctx.arm_timer(tok, SYNC_TIMEOUT_MS);
      }
      return;
    }
    if let Some(tok) = self.windows[idx].tab_mut().sync_token.take() {
      ctx.cancel_timer(tok);
    }

    let (w, h) = self.phys_dims(&self.windows[idx]);
    let m = self.windows[idx].metrics;
    let scale = self.windows[idx].scale120;
    let (pad_x, pad_y) = self.grid_origin(idx);
    let ((bar_left, _), (bar_x_total, _)) = self.bar_insets(idx);
    let (band_x, band_w) = (bar_left, w.saturating_sub(bar_x_total));
    let focused = self.windows[idx].focused;
    let blink_on = self.blink_on;
    let rapid_on = self.rapid_on;
    // URL labels overlay the grid but are not in the row snapshot, so force a
    // full redraw while labels show by clearing the snapshot cache.
    if self.windows[idx].tab().url_mode {
      self.windows[idx].snaps.clear();
    }
    let want_bar = self
      .bar_layout(idx)
      .map(|l| (l, self.tab_labels(idx), self.windows[idx].active));

    let Some(frame) = ctx.acquire(id, w, h) else {
      // Every buffer is still held by the compositor; keep the redraw pending
      // so a buffer release re-drives this paint.
      ctx.request_redraw(id);
      return;
    };
    let buf_id = frame.id;
    let pixels = frame.pixels;
    let dims = (w as usize, h as usize);

    let win = &self.windows[idx];
    let tab = win.tab();
    let Some(session) = tab.session.as_ref() else {
      return;
    };
    let grid = session.term.grid();
    let flashed = tab.flashing.then(|| session.term.theme().inverted());
    let theme = flashed.as_ref().unwrap_or_else(|| session.term.theme());
    let rows = grid.rows();
    let bar_text = status_bar_text(tab, grid, self.config.scrollback.indicator);
    let preedit = if !tab.preedit.is_empty() && grid.view_at_bottom() {
      let (cx, cy) = grid.cursor();
      (cy < rows).then_some((cy, cx, tab.preedit.as_str()))
    } else {
      None
    };

    let empty = Vec::new();
    let prev = win.snaps.get(&buf_id).unwrap_or(&empty);
    // Delayed reflow can turn painted rows into margins without reallocating.
    // Clear and damage the whole buffer, including the retired rows.
    let fresh = frame.fresh || prev.len() != rows;
    // A reused buffer can already contain the wanted bar while the last
    // presented buffer showed a different one. Those pixels still need damage.
    let bar_changed = want_bar.as_ref().is_some_and(|want| {
      win
        .presented
        .back()
        .and_then(|(last, _)| win.bar_snaps.get(last))
        != Some(want)
    });
    let labels =
      want_bar.filter(|want| fresh || win.bar_snaps.get(&buf_id) != Some(want));
    let dirty: Vec<usize> = (0..rows)
      .filter(|&y| {
        let overlay = (y + 1 == rows).then_some(bar_text.as_deref()).flatten();
        let pe = preedit.filter(|&(r, ..)| r == y).map(|(_, c, t)| (c, t));
        fresh
          || !row_matches(
            prev.get(y),
            grid,
            y,
            focused,
            (blink_on, rapid_on),
            overlay,
            pe,
          )
      })
      .collect();
    let damage = damage_since(&win.presented, buf_id, &dirty, rows);
    if damage.is_empty() && labels.is_none() && !bar_changed {
      return;
    }

    let rframe = crate::render::Frame {
      theme,
      focused,
      blink_on,
      rapid_on,
      hovered_link: win.hovered_link,
      images: session.term.graphics(),
    };
    // Render through this window's scale renderer (disjoint from `windows`).
    if let Some(renderer) = self.renderers.get_mut(&scale) {
      renderer.set_insets(pad_x, pad_y, band_x, band_w);
      if fresh {
        renderer.clear(pixels, dims, theme);
      }
      if let Some((layout, labels, active)) = &labels {
        renderer.render_tab_bar(pixels, dims, theme, layout, labels, *active);
      }
      for &y in &dirty {
        renderer.render_row(pixels, dims, grid, &rframe, y);
      }
      if let Some(text) = &bar_text
        && dirty.contains(&(rows - 1))
      {
        renderer.render_search_bar(pixels, dims, theme, rows - 1, text);
      }
      for &y in &dirty {
        if let Some((r, c, t)) = preedit
          && r == y
        {
          renderer.render_preedit(pixels, dims, theme, y, c, t);
        }
      }
      if tab.url_mode {
        for (hit, label) in tab.url_hits.iter().zip(&tab.url_labels) {
          if label.starts_with(&tab.url_input) {
            renderer.render_label(pixels, dims, theme, hit.row, hit.col, label);
          }
        }
      }
    }

    // Own the preedit text so the snapshot update can take a mutable borrow of
    // the window (the `&str` above borrows it).
    let preedit_owned = preedit.map(|(r, c, t)| (r, c, t.to_owned()));
    // Update this buffer's snapshot for the next diff.
    let mut snaps =
      mem::take(self.windows[idx].snaps.entry(buf_id).or_default());
    let Some(session) = self.windows[idx].session() else {
      return;
    };
    let grid = session.term.grid();
    for &y in &dirty {
      let overlay = (y + 1 == rows).then_some(bar_text.as_deref()).flatten();
      let pe = preedit_owned
        .as_ref()
        .filter(|(r, ..)| *r == y)
        .map(|(_, c, t)| (*c, t.as_str()));
      let s = row_snap(grid, y, focused, blink_on, rapid_on, overlay, pe);
      if y < snaps.len() {
        snaps[y] = s;
      } else {
        snaps.push(s);
      }
    }
    snaps.truncate(rows);
    self.windows[idx].snaps.insert(buf_id, snaps);
    // Row damage is offset from the grid origin and never covers the bar.
    let full = fresh || labels.is_some() || bar_changed;
    if let Some(painted) = labels {
      self.windows[idx].bar_snaps.insert(buf_id, painted);
    }

    ctx.present(id, buf_id, &damage, m.height, pad_y, full);
    let presented = &mut self.windows[idx].presented;
    if presented.len() == PRESENT_HISTORY {
      presented.pop_front();
    }
    presented.push_back((buf_id, damage));
  }
}

/// The `dirty` rows of `buf_id` plus every row presented since it was last
/// shown, or all rows if that is unknown.
fn damage_since(
  presented: &VecDeque<(u64, Vec<u32>)>,
  buf_id: u64,
  dirty: &[usize],
  rows: usize,
) -> Vec<u32> {
  let mut mask = vec![false; rows];
  match presented.iter().rposition(|&(b, _)| b == buf_id) {
    Some(i) => {
      for &y in presented.range(i + 1..).flat_map(|(_, d)| d) {
        if let Some(m) = mask.get_mut(y as usize) {
          *m = true;
        }
      }
    },
    None => mask.fill(true),
  }
  for &y in dirty {
    mask[y] = true;
  }
  (0..)
    .zip(mask)
    .filter_map(|(y, m)| m.then_some(y))
    .collect()
}

#[cfg(test)]
mod tests {
  use std::collections::VecDeque;

  use super::damage_since;

  #[test]
  fn damage_covers_presents_since_buffer_was_shown() {
    let presented = VecDeque::from([(1, vec![0]), (2, vec![1]), (3, vec![3])]);
    assert_eq!(damage_since(&presented, 2, &[0], 5), [0, 3]);
    assert_eq!(damage_since(&presented, 1, &[], 5), [1, 3]);
    assert_eq!(damage_since(&presented, 3, &[4], 5), [4]);
    assert_eq!(damage_since(&presented, 9, &[], 3), [0, 1, 2]);
  }
}
