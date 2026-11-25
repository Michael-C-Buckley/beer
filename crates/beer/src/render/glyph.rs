//! Rasterized glyph compositing.

use super::canvas::Canvas;
use crate::{
  font::{CellMetrics, Glyph, GlyphData, sample_bilinear},
  theme::Rgb,
};

/// Composite a rasterized glyph, clipping to the vertical band `clip = (y0,
/// y1)` so a tall text-sizing glyph paints only the part belonging to the
/// current row. `ink` supplies the mask color at a physical pixel column;
/// colour glyphs are scaled to `target_h` without tinting.
#[expect(
  clippy::cast_possible_truncation,
  clippy::cast_possible_wrap,
  clippy::cast_sign_loss,
  clippy::cast_precision_loss,
  reason = "glyph placement converts bounded font metrics into pixel \
            coordinates"
)]
pub(super) fn blit_glyph_clipped(
  canvas: &mut Canvas,
  glyph: &Glyph,
  pen_x: i32,
  baseline: i32,
  clip: (i32, i32),
  ink: impl Fn(i32) -> Rgb,
  target_h: i32,
) {
  let (gw, gh) = (glyph.width as i32, glyph.height as i32);
  match &glyph.data {
    GlyphData::Mask(mask) => {
      for gy in 0..gh {
        let py = baseline - glyph.top + gy;
        if py < clip.0 || py >= clip.1 {
          continue;
        }
        for gx in 0..gw {
          let a = mask[(gy * gw + gx) as usize];
          if a != 0 {
            let px = pen_x + glyph.left + gx;
            canvas.blend(px, py, ink(px), a);
          }
        }
      }
    },
    // Scaled (OSC 66) glyphs are rasterized grayscale, so LCD coverage does not
    // arise here; collapse the middle subpixel to a coverage value defensively.
    GlyphData::Lcd(sub) => {
      let stride = gw * 3;
      for gy in 0..gh {
        let py = baseline - glyph.top + gy;
        if py < clip.0 || py >= clip.1 {
          continue;
        }
        for gx in 0..gw {
          let a = sub[(gy * stride + gx * 3 + 1) as usize];
          if a != 0 {
            let px = pen_x + glyph.left + gx;
            canvas.blend(px, py, ink(px), a);
          }
        }
      }
    },
    GlyphData::Color(bgra) if gh > 0 => {
      let sc = target_h as f32 / gh as f32;
      let tw = (gw as f32 * sc).round() as i32;
      // Place the scaled bitmap so most of it sits above the baseline.
      let top = baseline - target_h * 4 / 5;
      for ty in 0..target_h {
        let py = top + ty;
        if py < clip.0 || py >= clip.1 {
          continue;
        }
        let sy = (ty as f32 + 0.5) / sc - 0.5;
        for tx in 0..tw {
          let sx = (tx as f32 + 0.5) / sc - 0.5;
          let px = sample_bilinear(bgra, gw, gh, sx, sy);
          canvas.over(pen_x + tx, py, &px);
        }
      }
    },
    GlyphData::Color(_) => {},
  }
}

/// Composite a rasterized glyph into the canvas. `origin_x`/`cell_top` are the
/// cell's top-left; `rise` lifts the glyph above the baseline (`HarfBuzz`'s
/// vertical offset, 0 for the unshaped path).
/// `ink` supplies the mask color at a physical pixel column.
#[expect(
  clippy::too_many_arguments,
  reason = "renderer hot path keeps pixel parameters explicit"
)]
#[expect(
  clippy::cast_possible_truncation,
  clippy::cast_possible_wrap,
  clippy::cast_sign_loss,
  clippy::cast_precision_loss,
  reason = "glyph sampling uses bounded font metrics and canvas coordinates"
)]
pub(super) fn blit_glyph(
  canvas: &mut Canvas,
  glyph: &Glyph,
  m: CellMetrics,
  origin_x: i32,
  cell_top: i32,
  rise: i32,
  ink: impl Fn(i32) -> Rgb,
  sub: Option<bool>,
) {
  let (gw, gh) = (glyph.width as i32, glyph.height as i32);
  let baseline = cell_top + m.ascent as i32 - rise;
  // Each row is cleared and damaged independently. Ink outside its cell band
  // would survive in another row (or the bottom padding) after a repaint.
  let visible = (cell_top - baseline + glyph.top).max(0)
    ..(cell_top + m.height as i32 - baseline + glyph.top).min(gh);
  match &glyph.data {
    GlyphData::Mask(mask) => {
      for gy in visible {
        for gx in 0..gw {
          let a = mask[(gy * gw + gx) as usize];
          if a != 0 {
            let px = origin_x + glyph.left + gx;
            canvas.blend(px, baseline - glyph.top + gy, ink(px), a);
          }
        }
      }
    },
    // LCD subpixel coverage: three bytes per pixel. Over an opaque background
    // it blends per channel; over a translucent one it averages to a single
    // grayscale coverage, which is all a single-alpha buffer can represent.
    GlyphData::Lcd(cov_bytes) => {
      let stride = gw * 3;
      for gy in visible {
        for gx in 0..gw {
          let o = (gy * stride + gx * 3) as usize;
          let cov = [cov_bytes[o], cov_bytes[o + 1], cov_bytes[o + 2]];
          if cov[0] | cov[1] | cov[2] == 0 {
            continue;
          }
          let (px, py) =
            (origin_x + glyph.left + gx, baseline - glyph.top + gy);
          if let Some(bgr) = sub {
            canvas.blend_lcd(px, py, ink(px), cov, bgr);
          } else {
            let a =
              ((u32::from(cov[0]) + u32::from(cov[1]) + u32::from(cov[2])) / 3)
                as u8;
            canvas.blend(px, py, ink(px), a);
          }
        }
      }
    },
    // Colour glyphs arrive pre-scaled to the cell height and composite
    // straight over; any other size still resamples.
    GlyphData::Color(bgra) if gh > 0 => {
      if gh == m.height as i32 {
        for ty in 0..gh {
          for tx in 0..gw {
            let o = ((ty * gw + tx) * 4) as usize;
            canvas.over(origin_x + tx, cell_top + ty, &bgra[o..o + 4]);
          }
        }
      } else {
        let scale = m.height as f32 / gh as f32;
        let target_w = (gw as f32 * scale) as i32;
        for ty in 0..m.height as i32 {
          let sy = (ty as f32 + 0.5) / scale - 0.5;
          for tx in 0..target_w {
            let sx = (tx as f32 + 0.5) / scale - 0.5;
            let px = sample_bilinear(bgra, gw, gh, sx, sy);
            canvas.over(origin_x + tx, cell_top + ty, &px);
          }
        }
      }
    },
    GlyphData::Color(_) => {},
  }
}

/// Kitty's coverage canvas for one cell group, `width` by `height` pixels with
/// the baseline `baseline` rows down.
#[derive(Debug, Default)]
pub(super) struct Sprite {
  pub mask:   Vec<u8>,
  pub width:  usize,
  height:     usize,
  baseline:   i32,
  cell_width: usize,
}

/// Where kitty puts a glyph's coverage in its sprite, `cols` by `rows` pixels
/// from column `start` of the glyph, landing at `(dest_x, dest_y)`.
struct Region {
  start:  usize,
  cols:   usize,
  rows:   usize,
  dest_x: usize,
  dest_y: usize,
}

impl Sprite {
  /// Size the sprite for `cells` cells, leaving its coverage to
  /// [`Self::clear`].
  pub const fn reset(&mut self, m: CellMetrics, cells: u32) {
    self.cell_width = m.width as usize;
    self.width = self.cell_width * cells as usize;
    self.height = m.height as usize;
    self.baseline = m.ascent.cast_signed();
  }

  pub fn clear(&mut self) {
    self.mask.clear();
    self.mask.resize(self.width * self.height, 0);
  }

  /// Where the `glyph_num`th glyph of the group lands with its pen at `x` and
  /// its baseline raised by `rise`, as kitty's `render_bitmap` and
  /// `place_bitmap_in_canvas` decide. An italic glyph that overhangs the
  /// sprite by under half a cell sheds blank right columns, then left ones. A
  /// glyph overflowing the right edge moves left to fit, and ink above the
  /// top moves the glyph down.
  #[expect(
    clippy::cast_sign_loss,
    reason = "both offsets are checked to be non-negative first"
  )]
  fn region(
    &self,
    glyph: &Glyph,
    mask: &[u8],
    (x, rise): (i32, i32),
    glyph_num: usize,
    italic: bool,
  ) -> Option<Region> {
    let stride = glyph.width as usize;
    let rows = glyph.height as usize;
    let (mut start, mut width) = (0, stride);
    if width > self.width && italic && width - self.width < self.cell_width / 2
    {
      let mut extra = width - self.width;
      let inked =
        |col: usize| (0..rows).any(|row| mask[row * stride + col] > 200);
      while extra > 0 && width > 0 && !inked(width - 1) {
        width -= 1;
        extra -= 1;
      }
      start = extra;
      width -= extra;
    }
    let end = start + width;
    let xoff = x + glyph.left;
    let mut dest_x = 0;
    if xoff < 0 {
      start += xoff.unsigned_abs() as usize;
    } else {
      dest_x = xoff as usize;
    }
    if glyph_num < 4 && dest_x > 0 && dest_x + width > self.width {
      let extra = dest_x + width - self.width;
      dest_x = dest_x.saturating_sub(extra);
    }
    let yoff = rise + glyph.top;
    let dest_y = if yoff > self.baseline {
      0
    } else {
      (self.baseline - yoff) as usize
    };
    let cols = end
      .saturating_sub(start)
      .min(self.width.saturating_sub(dest_x));
    let rows = rows.min(self.height.saturating_sub(dest_y));
    (cols > 0 && rows > 0).then_some(Region {
      start,
      cols,
      rows,
      dest_x,
      dest_y,
    })
  }

  /// Composite a glyph into the sprite, keeping the higher coverage where
  /// glyphs overlap.
  pub fn place(
    &mut self,
    glyph: &Glyph,
    pen: (i32, i32),
    glyph_num: usize,
    italic: bool,
  ) {
    let GlyphData::Mask(mask) = &glyph.data else {
      return;
    };
    let Some(at) = self.region(glyph, mask, pen, glyph_num, italic) else {
      return;
    };
    let stride = glyph.width as usize;
    for row in 0..at.rows {
      let src = &mask[row * stride + at.start..][..at.cols];
      let dest =
        &mut self.mask[(at.dest_y + row) * self.width + at.dest_x..][..at.cols];
      for (out, &coverage) in dest.iter_mut().zip(src) {
        *out = (*out).max(coverage);
      }
    }
  }

  /// Draw a lone glyph's sprite straight onto `canvas` at `origin`, which
  /// matches compositing it into a blank sprite first.
  #[expect(
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    reason = "sprite offsets are bounded by the cell size"
  )]
  pub fn blit(
    &self,
    canvas: &mut Canvas,
    glyph: &Glyph,
    pen: (i32, i32),
    italic: bool,
    origin: (i32, i32),
    ink: impl Fn(i32) -> Rgb,
  ) {
    let GlyphData::Mask(mask) = &glyph.data else {
      return;
    };
    let Some(at) = self.region(glyph, mask, pen, 0, italic) else {
      return;
    };
    let stride = glyph.width as usize;
    let left = origin.0 + at.dest_x as i32;
    for row in 0..at.rows {
      let y = origin.1 + (at.dest_y + row) as i32;
      let src = &mask[row * stride + at.start..][..at.cols];
      for (px, &coverage) in (left..).zip(src) {
        match coverage {
          0 => {},
          255 => canvas.put(px, y, ink(px)),
          _ => canvas.blend(px, y, ink(px), coverage),
        }
      }
    }
  }
}
