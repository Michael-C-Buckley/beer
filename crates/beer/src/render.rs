//! Software renderer: compose the grid into a BGRA buffer.

//! Render backgrounds for the whole row before drawing glyphs, so a wide
//! glyph can overflow its cell without being overwritten by the neighbouring
//! cell's background.

use std::{
  iter,
  mem,
  num::{NonZeroU16, NonZeroUsize},
  ops::Range,
};

use beer_protocols::{
  graphics::PLACEHOLDER,
  text_size::{HAlign, VAlign},
};
use lru::LruCache;

use crate::{
  config::{AlphaBlending, GlyphOverflow, RenderStyle, Subpixel},
  font::{CellMetrics, Fonts, GlyphData, Style},
  graphics::Graphics,
  grid::{Cell, CursorShape, Flags, Grid, Sized},
  theme::{Plane, Rgb, Theme},
};

mod boxdraw;
mod canvas;
mod decorations;
mod geometry;
mod glyph;
mod images;
mod tab_bar;

use boxdraw::{is_box_char, render_box_char, scaled_cell};
use canvas::Canvas;
use decorations::draw_decorations;
use geometry::{draw_braille, draw_geometric, is_braille, is_geometric};
use glyph::{Sprite, blit_glyph, blit_glyph_clipped};
use images::{draw_image_cells, draw_placeholders};
pub use tab_bar::{BarLayout, TabLabel};
/// Per-frame constants shared by every row: the colour scheme, focus, and the
/// current blink phase.
#[derive(Clone, Copy, Debug)]
pub struct Frame<'a> {
  pub theme:        &'a Theme,
  pub focused:      bool,
  pub blink_on:     bool,
  pub rapid_on:     bool,
  /// Hyperlink currently under the pointer; its cells get a hover underline.
  pub hovered_link: Option<NonZeroU16>,
  /// The graphics engine, source of image pixels and placement geometry.
  pub images:       &'a Graphics,
}

/// One glyph the shaper placed for a cell of a run: the cell it belongs to,
/// its glyph index, and its pixel offset from that cell's origin.
#[derive(Clone, Copy, Debug)]
struct ShapedGlyph {
  cell: u16,
  gid:  u32,
  x:    i32,
  y:    i32,
}

/// One shaped run of one style: the cell range it covers, the face it was
/// shaped against, and the run's style.
#[derive(Clone, Copy, Debug)]
struct ShapedRun {
  start:    u16,
  end:      u16,
  face_idx: usize,
  style:    Style,
}

/// How the draw loop treats a cell of a shaped row.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum CellState {
  /// Not part of a shaped run, or one whose cluster the shaping face does not
  /// cover; the per-cell font path draws it.
  Normal,
  /// The shaper placed glyphs for this cell.
  Shaped,
  /// Absorbed by a ligature drawn from a cell to its left; nothing to draw.
  Covered,
}

/// The shaping plan for one row, in buffers reused across rows.
#[derive(Debug, Default)]
struct ShapePlan {
  /// The shaped glyphs, sorted by cell (`HarfBuzz` order within a cell).
  glyphs:  Vec<ShapedGlyph>,
  /// The shaped runs, in ascending cell order.
  runs:    Vec<ShapedRun>,
  /// Per-cell state for the whole row; empty when shaping is disabled.
  states:  Vec<CellState>,
  /// Scratch for the run text and its cluster byte offsets.
  text:    String,
  offsets: Vec<(usize, usize)>,
}

impl ShapePlan {
  fn clear(&mut self) {
    self.glyphs.clear();
    self.runs.clear();
    self.states.clear();
    self.text.clear();
    self.offsets.clear();
  }

  /// How many cells after `col` a ligature drawn there absorbs.
  fn covered_after(&self, col: usize) -> u32 {
    let run = self
      .states
      .iter()
      .skip(col + 1)
      .take_while(|&&state| state == CellState::Covered)
      .count();
    u32::try_from(run).unwrap_or(u32::MAX)
  }
}

#[derive(Clone, Copy)]
struct RowSelection {
  span:           Option<(usize, usize)>,
  focused_search: Option<(usize, usize)>,
}

#[expect(
  clippy::cast_possible_wrap,
  clippy::cast_possible_truncation,
  reason = "glyph ink maps bounded pixel coordinates to cell columns"
)]
impl RowSelection {
  fn contains(self, x: usize) -> bool {
    in_span(self.span, x) && !in_span(self.focused_search, x)
  }

  fn visible(self, cols: usize) -> bool {
    self.span.is_some_and(|(lo, hi)| {
      lo < cols
        && !self.focused_search.is_some_and(|(focus_lo, focus_hi)| {
          focus_lo <= lo && hi.min(cols - 1) <= focus_hi
        })
    })
  }

  // Wide glyphs and sized blocks share ink across multiple physical cells,
  // but a selection or focused search hit can cut through their footprint.
  fn ink(
    self,
    theme: &Theme,
    colors: (Rgb, Rgb),
    (col, left): (usize, i32),
    width: u32,
    cols: u32,
  ) -> impl Fn(i32) -> Rgb {
    let (fg, bg) = colors;
    let selected_fg = if self.span.is_some() {
      theme.selection_colors(fg, bg).0
    } else {
      fg
    };
    let lead_fg = if self.contains(col) { selected_fg } else { fg };
    let width = width as i32;
    let extent = left..left + cols as i32 * width;
    let pixel_span = |(lo, hi): (usize, usize)| {
      let edge = |col_boundary: usize| {
        let offset = col_boundary.saturating_sub(col).min(cols as usize);
        left + offset as i32 * width
      };
      edge(lo)..edge(hi.saturating_add(1))
    };
    let selected = self
      .span
      .filter(|&(lo, hi)| {
        cols > 1 && fg != selected_fg && hi >= col && lo < col + cols as usize
      })
      .map(pixel_span);
    let focused = selected.as_ref().and(self.focused_search).map(pixel_span);
    move |px| {
      if let Some(span) = &selected
        && extent.contains(&px)
      {
        if span.contains(&px)
          && !focused.as_ref().is_some_and(|s| s.contains(&px))
        {
          selected_fg
        } else {
          fg
        }
      } else {
        lead_fg
      }
    }
  }
}

fn in_span(span: Option<(usize, usize)>, x: usize) -> bool {
  span.is_some_and(|(lo, hi)| (lo..=hi).contains(&x))
}

fn wide_lead(cells: &[Cell], x: usize) -> bool {
  cells
    .get(x + 1)
    .is_some_and(|next| next.flags.contains(Flags::WIDE_CONT))
    && cells[x].is_wide_lead()
}

/// Whether a cell takes part in run shaping. Cells drawn by
/// another path or whose text is currently invisible are excluded.
fn shapeable(
  cell: &Cell,
  blink_on: bool,
  rapid_on: bool,
  render_style: RenderStyle,
) -> bool {
  if cell.flags.contains(Flags::WIDE_CONT) || cell.sized.is_some() {
    return false;
  }
  if cell.combining.is_some() || cell.c == PLACEHOLDER {
    return false;
  }
  if cell.flags.contains(Flags::HIDDEN)
    || blink_hidden(cell, blink_on, rapid_on)
  {
    return false;
  }
  !drawn_geometrically(render_style, cell.c)
}

/// Whether `glyph` is drawn from geometry by `render_style` instead of the
/// font.
fn drawn_geometrically(render_style: RenderStyle, glyph: char) -> bool {
  match render_style {
    RenderStyle::Foot => is_braille(glyph) || is_geometric(glyph),
    RenderStyle::Kitty => is_box_char(glyph),
  }
}

const fn blink_hidden(cell: &Cell, blink_on: bool, rapid_on: bool) -> bool {
  (cell.flags.contains(Flags::BLINK) && !blink_on)
    || (cell.flags.contains(Flags::RAPID_BLINK) && !rapid_on)
}

/// Cells a glyph in a narrow cell may spread into when it is too wide for one,
/// given the `next` cell to its right, if the row has one and the cursor does
/// not cover it.
fn overflow_room(
  mode: GlyphOverflow,
  next: Option<&Cell>,
  same_bg: bool,
) -> u32 {
  let blank = |n: &Cell| {
    n.c == ' '
      && n.combining.is_none()
      && n.sized.is_none()
      && n.image().is_none()
  };
  match next {
    Some(_) if mode == GlyphOverflow::Always => 2,
    Some(n)
      if mode == GlyphOverflow::WhenFollowedBySpace && same_bg && blank(n) =>
    {
      2
    },
    _ => 1,
  }
}

/// Upper bound on cached box-drawing masks. Each is one cell of coverage, and
/// a screen rarely shows more than a few dozen distinct ones.
const BOX_CACHE_CAP: NonZeroUsize = match NonZeroUsize::new(1024) {
  Some(cap) => cap,
  None => NonZeroUsize::MIN,
};

/// Keyed by code point, cell size and the bits of the line scale.
type BoxMasks = LruCache<(char, u32, u32, u64), Option<Box<[u8]>>>;

#[derive(Debug)]
pub struct Renderer {
  fonts:      Fonts,
  /// The grid's physical-pixel origin. Renderers are shared by every window at
  /// one scale, so the painting window sets its own before it draws.
  pad:        (i32, i32),
  /// The horizontal band `(x, width)` that row repaints clear, which stops
  /// short of a tab bar on the left or right edge.
  band:       (i32, u32),
  /// Configured coverage compositing mode (downgraded to `Native` per frame
  /// when the background is translucent).
  blend:      AlphaBlending,
  /// Reused shaping-plan buffers; see [`Renderer::plan_shaping`].
  plan:       ShapePlan,
  /// Reused per-cell background colours of the row being painted; see
  /// [`Renderer::render_row`].
  bgs:        Vec<Rgb>,
  /// Whose geometry draws box, block, braille and powerline glyphs.
  style:      RenderStyle,
  /// Box-drawing line thickness multiplier, the current font size over the
  /// configured one, so lines grow with zoom as kitty's do.
  line_scale: f64,
  /// Box-drawing coverage masks by code point and cell size, `None` for code
  /// points left to the font.
  boxes:      BoxMasks,
  /// Scratch canvas for kitty's per-cell glyph sprites.
  sprite:     Sprite,
}

#[expect(
  clippy::cast_possible_truncation,
  clippy::cast_possible_wrap,
  clippy::cast_sign_loss,
  clippy::cast_precision_loss,
  reason = "renderer dimensions and cell geometry are bounded by the \
            compositor surface"
)]
impl Renderer {
  pub fn new(fonts: Fonts) -> Self {
    Self {
      fonts,
      pad: (0, 0),
      band: (0, u32::MAX),
      blend: AlphaBlending::default(),
      plan: ShapePlan::default(),
      bgs: Vec::new(),
      style: RenderStyle::default(),
      line_scale: 1.0,
      boxes: LruCache::new(BOX_CACHE_CAP),
      sprite: Sprite::default(),
    }
  }

  pub const fn metrics(&self) -> CellMetrics {
    self.fonts.metrics()
  }

  pub const fn set_insets(&mut self, x: u32, y: u32, band_x: u32, band_w: u32) {
    self.pad = (x as i32, y as i32);
    self.band = (band_x as i32, band_w);
  }

  pub const fn set_alpha_blending(&mut self, blend: AlphaBlending) {
    self.blend = blend;
  }

  pub const fn set_render_style(&mut self, style: RenderStyle) {
    self.style = style;
  }

  pub const fn set_line_scale(&mut self, line_scale: f64) {
    self.line_scale = line_scale;
  }

  /// The box-drawing mask for `glyph` in a `width`×`height` cell with line
  /// thickness multiplied by `scale`, or `None` when the font must draw it.
  fn box_mask(
    &mut self,
    glyph: char,
    width: u32,
    height: u32,
    scale: f64,
  ) -> Option<&[u8]> {
    let dpi = self.fonts.dpi();
    self
      .boxes
      .get_or_insert((glyph, width, height, scale.to_bits()), || {
        render_box_char(glyph, width, height, (dpi, dpi), scale)
          .map(Vec::into_boxed_slice)
      })
      .as_deref()
  }

  /// Whether `glyph` skips cluster shaping because geometry draws it.
  fn cluster_drawn(&self, glyph: char) -> bool {
    match self.style {
      RenderStyle::Foot => is_braille(glyph),
      RenderStyle::Kitty => is_box_char(glyph),
    }
  }

  /// Draw `glyph` from the render style's geometry, or return false when the
  /// font must draw it.
  fn draw_box_char(
    &mut self,
    canvas: &mut Canvas,
    glyph: char,
    origin: (i32, i32),
    metrics: CellMetrics,
    color: Rgb,
  ) -> bool {
    let (left, top) = origin;
    match self.style {
      // Drawn directly so the dots are crisp and fill the cell, the way tools
      // like btop expect, rather than however the fallback font happens to
      // size its braille glyphs.
      RenderStyle::Foot if is_braille(glyph) => {
        draw_braille(canvas, glyph, left, top, metrics, color);
        true
      },
      RenderStyle::Foot => {
        is_geometric(glyph)
          && draw_geometric(canvas, glyph, left, top, metrics, color)
      },
      RenderStyle::Kitty => {
        let line_scale = self.line_scale;
        let Some(mask) =
          self.box_mask(glyph, metrics.width, metrics.height, line_scale)
        else {
          return false;
        };
        let clip = MaskClip {
          cols: left..left.saturating_add(metrics.width.cast_signed()),
          rows: top..top.saturating_add(metrics.height.cast_signed()),
        };
        blit_mask(canvas, mask, metrics.width, origin, &clip, &|_| color);
        true
      },
    }
  }

  /// How many of the spaces after `cells[0]` kitty spreads its symbol over,
  /// up to four, as many as the symbol's ink needs.
  fn kitty_spaces(&mut self, cells: &[Cell], style: Style) -> usize {
    const MAX_SPACES: usize = 4;
    let spaces = cells[1..]
      .iter()
      .take_while(|cell| {
        matches!(cell.c, ' ' | '\u{2002}') && cell.combining.is_none()
      })
      .take(MAX_SPACES)
      .count();
    if spaces == 0 || cells[0].combining.is_some() || wide_lead(cells, 0) {
      return 0;
    }
    let spread = self.fonts.kitty_spread(cells[0].c, style).unwrap_or(1);
    spaces.min(usize::try_from(spread).unwrap_or(1) - 1)
  }

  /// Draw the lone character of `cells[0]` the way kitty does, spread over
  /// the spaces after it when [`Self::kitty_spaces`] says so.
  fn draw_kitty_cell(
    &mut self,
    canvas: &mut Canvas,
    cells: &[Cell],
    style: Style,
    span: u32,
    origin: (i32, i32),
    ink: &impl Fn(i32) -> Rgb,
  ) -> bool {
    let Ok((face, gid, glyph_style)) = self.fonts.glyph_id(cells[0].c, style)
    else {
      return false;
    };
    let span = match self.kitty_spaces(cells, style) {
      0 => span,
      spaces => u32::try_from(spaces + 1).unwrap_or(span),
    };
    let glyphs = iter::once((gid, 0, 0));
    self.draw_kitty_group(canvas, face, glyphs, glyph_style, span, origin, ink)
  }

  /// Draw a group of glyphs from `face_idx` the way kitty does, composited
  /// into one sprite `cells` cells wide and clipped to it. Returns false,
  /// drawing nothing, when a glyph is not a coverage mask.
  #[expect(
    clippy::too_many_arguments,
    reason = "renderer hot path keeps pixel parameters explicit"
  )]
  fn draw_kitty_group(
    &mut self,
    canvas: &mut Canvas,
    face_idx: usize,
    mut glyphs: impl ExactSizeIterator<Item = (u32, i32, i32)>,
    style: Style,
    cells: u32,
    origin: (i32, i32),
    ink: &impl Fn(i32) -> Rgb,
  ) -> bool {
    let m = self.fonts.metrics();
    self.sprite.reset(m, cells);
    if glyphs.len() == 1
      && let Some((gid, x, rise)) = glyphs.next()
    {
      let Ok((glyph, rescaled)) =
        self.fonts.kitty_glyph(face_idx, gid, style, cells)
      else {
        return true;
      };
      if matches!(glyph.data, GlyphData::Lcd(_) | GlyphData::Color(_)) {
        return false;
      }
      let shift = if rescaled {
        (-(x + glyph.left)).max(0)
      } else {
        0
      };
      let pen = (x + shift, rise);
      self
        .sprite
        .blit(canvas, glyph, pen, style.italic, origin, ink);
      return true;
    }
    self.sprite.clear();
    let mut shift = 0;
    for (num, (gid, x, rise)) in glyphs.enumerate() {
      let Ok((glyph, rescaled)) =
        self.fonts.kitty_glyph(face_idx, gid, style, cells)
      else {
        continue;
      };
      if matches!(glyph.data, GlyphData::Lcd(_) | GlyphData::Color(_)) {
        return false;
      }
      if rescaled && x + shift + glyph.left < 0 {
        shift = -(x + glyph.left);
      }
      self
        .sprite
        .place(glyph, (x + shift, rise), num, style.italic);
    }
    let width = u32::try_from(self.sprite.width).unwrap_or(u32::MAX);
    let clip = MaskClip {
      cols: origin.0..origin.0.saturating_add(width.cast_signed()),
      rows: origin.1..origin.1.saturating_add(m.height.cast_signed()),
    };
    blit_mask(canvas, &self.sprite.mask, width, origin, &clip, ink);
    true
  }

  /// Draw the row slice of an `OSC 66` block of box-drawing characters, as
  /// kitty's `render_box_cell` does. The run's box glyphs render at the
  /// scaled cell size side by side, shift by the horizontal alignment when
  /// they fit a cell, sit at the vertical alignment, and clip to the block.
  fn draw_sized_boxes(
    &mut self,
    canvas: &mut Canvas,
    run: &[char],
    sized: &Sized,
    block: (i32, i32),
    row_clip: (i32, i32),
    ink: &impl Fn(i32) -> Rgb,
  ) {
    let size = sized.size;
    let metrics = self.fonts.metrics();
    let (scaled_width, scaled_height, frac) = scaled_cell(
      metrics.width,
      metrics.height,
      size.scale,
      size.numerator,
      size.denominator,
    );
    let scale = f64::from(frac) * self.line_scale;
    let block_width = i64::from(metrics.width * u32::from(sized.cols));
    let block_height = metrics.height * u32::from(sized.rows);
    let stride =
      i64::from(scaled_width) * i64::try_from(run.len()).unwrap_or(0);
    let subscale = size.has_fraction();
    let shift = if subscale
      && size.halign != HAlign::Left
      && scaled_width <= metrics.width
    {
      let gap = block_width - stride;
      let delta = if size.halign == HAlign::Center {
        gap / 2
      } else {
        gap
      };
      delta.max(0)
    } else {
      0
    };
    let top = match size.valign {
      _ if !subscale => 0,
      VAlign::Top => 0,
      VAlign::Bottom => block_height.saturating_sub(scaled_height),
      VAlign::Middle => block_height.saturating_sub(scaled_height) / 2,
    };
    let narrow = |value: i64| i32::try_from(value).unwrap_or(i32::MAX);
    let block_bottom = narrow(i64::from(block.1) + i64::from(block_height));
    let clip = MaskClip {
      cols: block.0..narrow(i64::from(block.0) + block_width),
      rows: block.1.max(row_clip.0)..block_bottom.min(row_clip.1),
    };
    let mask_top = narrow(i64::from(block.1) + i64::from(top));
    for (index, &glyph) in (0i64..).zip(run) {
      let left = i64::from(block.0) + shift + index * i64::from(scaled_width);
      if let Some(mask) =
        self.box_mask(glyph, scaled_width, scaled_height, scale)
      {
        blit_mask(
          canvas,
          mask,
          scaled_width,
          (narrow(left), mask_top),
          &clip,
          ink,
        );
      }
    }
  }

  /// The compositing mode to use this frame: the configured mode when the
  /// background is opaque, else `Native` (linear blending needs an opaque
  /// destination to read).
  const fn blend_for(&self, theme: &Theme) -> AlphaBlending {
    if theme.alpha == 0xFF {
      self.blend
    } else {
      AlphaBlending::Native
    }
  }

  /// Fill the whole buffer (including the padding margins) with the background
  /// colour. Called once per fresh buffer; per-row repaints then leave the
  /// margins untouched.
  pub fn clear(&self, pixels: &mut [u8], dims: (usize, usize), theme: &Theme) {
    let (width, height) = dims;
    let mut canvas = Canvas::new(pixels, width, height, self.blend_for(theme));
    canvas.fill_rect_a(
      0,
      0,
      width as u32,
      height as u32,
      theme.bg,
      theme.alpha,
    );
  }

  /// Repaint a single grid row `y` into `pixels` (BGRA, `width`×`height` px):
  /// clear the row band, fill backgrounds (and selection), draw glyphs and
  /// decorations, then the cursor if it sits on this row. `blink_on` is the
  /// current blink phase; blinking cells and a blinking cursor vanish when it
  /// is `false`. Painting one row at a time is what lets the caller damage
  /// only the rows that actually changed.
  pub fn render_row(
    &mut self,
    pixels: &mut [u8],
    dims: (usize, usize),
    grid: &Grid,
    frame: &Frame,
    y: usize,
  ) {
    let (theme, focused, blink_on, rapid_on) =
      (frame.theme, frame.focused, frame.blink_on, frame.rapid_on);
    // Subpixel text needs an opaque destination; a translucent window falls
    // back to grayscale (see `sub_mode`).
    let opaque_bg = theme.alpha == 0xFF;
    let (width, height) = dims;
    let mut canvas = Canvas::new(pixels, width, height, self.blend_for(theme));
    let m = self.fonts.metrics();
    let (pad_x, pad_y) = self.pad;
    let cols = grid.cols();
    let row_top = pad_y + y as i32 * m.height as i32;
    let (band_x, band_w) = self.band;
    canvas.fill_rect_a(
      band_x,
      row_top,
      band_w.min(width as u32),
      m.height,
      theme.bg,
      theme.alpha,
    );

    // Rows come through the scrollback viewport and may be shorter or longer
    // than `cols`, so pad with blanks for highlights and clamp with `take`.
    let abs = grid.view_to_abs(y);
    let cells = grid.view_row(y);
    let search = grid.search_spans_on(abs);
    let selection = RowSelection {
      span:           grid.selection_span_on(abs),
      focused_search: search
        .iter()
        .find(|(_, _, current)| *current)
        .map(|&(lo, hi, _)| (lo, hi)),
    };
    // Focused match > selection > other match > the cell's own colors.
    let bg_at = |x: usize, cell: &Cell| {
      let (bg, selected) = if in_span(selection.focused_search, x) {
        (theme.current_match_bg, false)
      } else if in_span(selection.span, x) {
        let (fg, bg) = cell_colors(cell, theme);
        (theme.selection_colors(fg, bg).1, true)
      } else if search.iter().any(|&(lo, hi, _)| (lo..=hi).contains(&x)) {
        (theme.match_bg, false)
      } else {
        (cell_colors(cell, theme).1, false)
      };
      // A highlight stays opaque even if it happens to match the glass color.
      (bg, bg != theme.bg || (selected && !opaque_bg))
    };
    let fg_at = |x: usize| {
      let (fg, bg) = cell_colors(&cells[x], theme);
      if selection.contains(x) {
        theme.selection_colors(fg, bg).0
      } else {
        fg
      }
    };
    // Per-cell background colours for `room_at`; reused across rows.
    let mut bgs = mem::take(&mut self.bgs);
    bgs.clear();
    bgs.resize(cols, theme.bg);
    let blank = Cell::default();
    for (x, cell) in cells
      .iter()
      .chain(iter::repeat(&blank))
      .take(cols)
      .enumerate()
    {
      let (bg, fill) = bg_at(x, cell);
      bgs[x] = bg;
      if fill {
        canvas.fill_rect(
          pad_x + x as i32 * m.width as i32,
          row_top,
          m.width,
          m.height,
          bg,
        );
      }
    }

    // Graphics images stacked below the text (negative z-index).
    draw_image_cells(
      &mut canvas,
      frame.images,
      cells,
      cols,
      pad_x,
      row_top,
      m,
      |z| z < 0,
    );

    // Shape the row's runs up front so the draw loop can place ligature glyphs
    // and skip the cells they absorb.
    let mut plan = mem::take(&mut self.plan);
    plan.clear();
    if self.fonts.ligatures() {
      let tinted =
        theme.selection_can_tint() && selection.visible(cols.min(cells.len()));
      self.plan_shaping(
        &mut plan,
        cells,
        cols,
        blink_on,
        rapid_on,
        tinted.then_some(&fg_at),
      );
    }
    let overflow = self.fonts.overflow();
    let (cursor_x, cursor_y) = grid.cursor();
    let cursor_x =
      (grid.view_at_bottom() && grid.cursor_visible() && cursor_y == y)
        .then_some(cursor_x);
    let room_at = |x: usize| {
      let next = (x + 1 < cols && cursor_x != Some(x + 1))
        .then(|| cells.get(x + 1).unwrap_or(&blank));
      // Equal neighbouring backgrounds keep an overflowing glyph readable.
      let same_bg = next.is_some_and(|_| bgs.get(x + 1) == bgs.get(x));
      overflow_room(overflow, next, same_bg)
    };

    // Cursors into the plan, walked in ascending cell order.
    let mut glyph_i = 0usize;
    let mut run_i = 0usize;
    for (x, cell) in cells.iter().take(cols).enumerate() {
      if cell.flags.contains(Flags::WIDE_CONT)
        || cell.flags.contains(Flags::HIDDEN)
      {
        continue;
      }
      // Text-sizing (OSC 66) blocks are drawn from their per-row left edge,
      // clipped to this row's band; every other block cell is skipped.
      if let Some(sized) = &cell.sized {
        if sized.dx == 0
          && let Some((lead, dy)) = grid.sized_lead(y, x)
          && !lead.flags.contains(Flags::HIDDEN)
        {
          let origin_x = pad_x + x as i32 * m.width as i32;
          let ink = selection.ink(
            theme,
            cell_colors(lead, theme),
            (x, origin_x),
            m.width,
            u32::from(sized.cols),
          );
          self.draw_sized(&mut canvas, lead, dy, (origin_x, row_top), m, ink);
        }
        continue;
      }
      if blink_hidden(cell, blink_on, rapid_on) {
        continue;
      }
      // A Unicode placeholder cell shows an image slice, drawn in its own
      // pass below; never paint the placeholder code point as a glyph.
      if cell.c == PLACEHOLDER {
        continue;
      }
      let colors = cell_colors(cell, theme);
      let origin_x = pad_x + x as i32 * m.width as i32;
      let wide = wide_lead(cells, x);
      let ink = selection.ink(
        theme,
        colors,
        (x, origin_x),
        m.width,
        if wide { 2 } else { 1 },
      );
      let fg = ink(origin_x);
      let style = cell_style(cell);
      // A cell carrying combining marks is shaped as a cluster so the
      // marks land where the font's GPOS table wants them. Shaping returns
      // None for braille (drawn directly) and for clusters the face does
      // not fully cover, both of which fall through to the legacy path.
      let shaped = match &cell.combining {
        Some(marks) if !self.cluster_drawn(cell.c) => {
          self.fonts.shape_cluster(cell.c, marks, style)
        },
        _ => None,
      };
      let span = if wide { 2 } else { 1 };
      if let Some(shaped) = &shaped
        && self.style == RenderStyle::Kitty
        && self.draw_kitty_group(
          &mut canvas,
          shaped.face_idx,
          shaped
            .glyphs
            .iter()
            .map(|placed| (placed.gid, placed.x, placed.y)),
          style,
          span,
          (origin_x, row_top),
          &ink,
        )
      {
      } else if let Some(shaped) = shaped {
        let sub = self.sub_mode(opaque_bg);
        // HarfBuzz placed any marks against the base's natural advance, so
        // narrowing the base would strand them.
        let fit =
          (shaped.glyphs.len() == 1).then_some(if wide { 2 } else { 1 });
        let room = fit.map_or(1, |_| room_at(x));
        for placed in &shaped.glyphs {
          if let Ok(glyph) = self.fonts.glyph_indexed(
            shaped.face_idx,
            placed.gid,
            style,
            fit,
            room,
          ) {
            blit_glyph(
              &mut canvas,
              glyph,
              m,
              origin_x + placed.x,
              row_top,
              placed.y,
              &ink,
              sub,
            );
          }
        }
      } else if drawn_geometrically(self.style, cell.c)
        && self.draw_box_char(&mut canvas, cell.c, (origin_x, row_top), m, fg)
      {
        // Box drawing, block elements, and sextants are drawn geometrically so
        // they fill the cell exactly and tile seamlessly; fonts leave seams.
      } else {
        match plan.states.get(x).copied().unwrap_or(CellState::Normal) {
          CellState::Normal => {
            self.draw_plain_cell(
              &mut canvas,
              &cells[x..],
              x,
              style,
              span,
              &room_at,
              &ink,
              origin_x,
              row_top,
              opaque_bg,
            );
          },
          CellState::Shaped => {
            // Glyphs the run shaper placed for this cell (including
            // ligatures that spill into the covered cells to the right).
            while plan
              .runs
              .get(run_i)
              .is_some_and(|run| usize::from(run.end) <= x)
            {
              run_i += 1;
            }
            if let Some(run) = plan
              .runs
              .get(run_i)
              .filter(|run| usize::from(run.start) <= x)
            {
              let first = glyph_i;
              while plan
                .glyphs
                .get(glyph_i)
                .is_some_and(|glyph| usize::from(glyph.cell) == x)
              {
                glyph_i += 1;
              }
              let glyphs = &plan.glyphs[first..glyph_i];
              let kitty = self.style == RenderStyle::Kitty
                && self.draw_kitty_group(
                  &mut canvas,
                  run.face_idx,
                  glyphs.iter().map(|glyph| (glyph.gid, glyph.x, glyph.y)),
                  run.style,
                  span + plan.covered_after(x),
                  (origin_x, row_top),
                  &ink,
                );
              if !kitty {
                // A ligature keeps its natural width across the cells it
                // covers.
                let lone = glyphs.len() == 1
                  && plan.states.get(x + 1) != Some(&CellState::Covered);
                let fit = lone.then_some(span);
                let room = fit.map_or(1, |_| room_at(x));
                self.blit_shaped(
                  &mut canvas,
                  glyphs,
                  run.face_idx,
                  run.style,
                  fit,
                  room,
                  m,
                  origin_x,
                  row_top,
                  &ink,
                  opaque_bg,
                );
              }
            }
          },
          CellState::Covered => {},
        }
      }
      draw_decorations(&mut canvas, cell, theme, origin_x, row_top, m, fg);
      // Underline an OSC 8 hyperlink while the pointer hovers over it.
      if cell.link.is_some() && cell.link == frame.hovered_link {
        canvas.hline(origin_x, row_top + m.height as i32 - 2, m.width, fg);
      }
    }

    // Graphics images stacked above the text (z-index >= 0).
    draw_image_cells(
      &mut canvas,
      frame.images,
      cells,
      cols,
      pad_x,
      row_top,
      m,
      |z| z >= 0,
    );
    // Unicode-placeholder image cells.
    draw_placeholders(
      &mut canvas,
      frame.images,
      cells,
      cols,
      pad_x,
      row_top,
      m,
    );

    // The cursor belongs to the live screen; hide it while scrolled back.
    if grid.view_at_bottom() && grid.cursor().1 == y {
      self.draw_cursor(&mut canvas, grid, theme, m, focused, blink_on);
    }
    // Hand the buffers back for the next row.
    self.plan = plan;
    self.bgs = bgs;
  }

  /// Draw the incremental-search prompt across the bottom row, over whatever
  /// grid content was there. The caller marks the bottom row dirty so this
  /// repaints whenever the query or match count changes.
  pub fn render_search_bar(
    &mut self,
    pixels: &mut [u8],
    dims: (usize, usize),
    theme: &Theme,
    row: usize,
    text: &str,
  ) {
    let (width, height) = dims;
    let mut canvas = Canvas::new(pixels, width, height, self.blend_for(theme));
    let m = self.fonts.metrics();
    let (pad_x, pad_y) = self.pad;
    let row_top = pad_y + row as i32 * m.height as i32;
    let (band_x, band_w) = self.band;
    canvas.fill_rect(
      band_x,
      row_top,
      band_w.min(width as u32),
      m.height,
      theme.search_bar_bg,
    );
    let style = Style {
      bold:   false,
      italic: false,
    };
    let mut x = pad_x;
    for c in text.chars() {
      if x as usize + m.width as usize > width {
        break;
      }
      if c != ' ' {
        self.draw_glyph(&mut canvas, c, style, x, row_top, theme.fg, true);
      }
      x += m.width as i32;
    }
  }

  /// Draw a URL hint label (e.g. `a`, `bc`) as a highlighted tag starting at
  /// viewport cell `(row, col)`, over whatever was there.
  pub fn render_label(
    &mut self,
    pixels: &mut [u8],
    dims: (usize, usize),
    theme: &Theme,
    row: usize,
    col: usize,
    text: &str,
  ) {
    let (width, height) = dims;
    let mut canvas = Canvas::new(pixels, width, height, self.blend_for(theme));
    let m = self.fonts.metrics();
    let (pad_x, pad_y) = self.pad;
    let row_top = pad_y + row as i32 * m.height as i32;
    let style = Style {
      bold:   true,
      italic: false,
    };
    let mut x = pad_x + col as i32 * m.width as i32;
    for c in text.chars() {
      if x as usize + m.width as usize > width {
        break;
      }
      canvas.fill_rect(x, row_top, m.width, m.height, theme.current_match_bg);
      if c != ' ' {
        self.draw_glyph(&mut canvas, c, style, x, row_top, theme.bg, true);
      }
      x += m.width as i32;
    }
  }

  /// Draw the IME preedit string inline, starting at grid cell `start_col` of
  /// row `row`, over whatever was there. The preedit sits on the selection
  /// background and is underlined so it reads as uncommitted, in-flight text.
  pub fn render_preedit(
    &mut self,
    pixels: &mut [u8],
    dims: (usize, usize),
    theme: &Theme,
    row: usize,
    start_col: usize,
    text: &str,
  ) {
    let (width, height) = dims;
    let mut canvas = Canvas::new(pixels, width, height, self.blend_for(theme));
    let m = self.fonts.metrics();
    let (pad_x, pad_y) = self.pad;
    let row_top = pad_y + row as i32 * m.height as i32;
    let style = Style {
      bold:   false,
      italic: false,
    };
    let mut x = pad_x + start_col as i32 * m.width as i32;
    for c in text.chars() {
      if x < 0 || x as usize + m.width as usize > width {
        break;
      }
      canvas.fill_rect(
        x,
        row_top,
        m.width,
        m.height,
        theme.selection_color(Plane::Bg),
      );
      if c != ' ' {
        self.draw_glyph(&mut canvas, c, style, x, row_top, theme.fg, true);
      }
      // Underline the run a row above the cell bottom.
      canvas.hline(x, row_top + m.height as i32 - 2, m.width, theme.fg);
      x += m.width as i32;
    }
  }

  /// Draw the cursor: a solid block/underline/beam when focused, a hollow
  /// outline when not. A blinking cursor shape is only drawn while `blink_on`.
  fn draw_cursor(
    &mut self,
    canvas: &mut Canvas,
    grid: &Grid,
    theme: &Theme,
    m: CellMetrics,
    focused: bool,
    blink_on: bool,
  ) {
    if !grid.cursor_visible() || (grid.cursor_blink() && !blink_on) {
      return;
    }
    let (cx, cy) = grid.cursor();
    let x0 = self.pad.0 + cx as i32 * m.width as i32;
    let top = self.pad.1 + cy as i32 * m.height as i32;
    // OSC 12 cursor colour wins, then the configured cursor colour, then fg.
    let color = grid
      .cursor_color()
      .map(|(r, g, b)| Rgb(r, g, b))
      .or(theme.cursor)
      .unwrap_or(theme.fg);

    if !focused {
      let right = x0 + m.width as i32 - 1;
      let bottom = top + m.height as i32 - 1;
      canvas.hline(x0, top, m.width, color);
      canvas.hline(x0, bottom, m.width, color);
      canvas.fill_rect(x0, top, 1, m.height, color);
      canvas.fill_rect(right, top, 1, m.height, color);
      return;
    }

    match grid.cursor_shape() {
      CursorShape::Block => {
        canvas.fill_rect(x0, top, m.width, m.height, color);
        let cell = grid.cell(cx, cy);
        if cell.c != ' '
          && !cell.flags.contains(Flags::WIDE_CONT)
          && !cell.flags.contains(Flags::HIDDEN)
        {
          let (_, bg) = cell_colors(cell, theme);
          self.draw_glyph(canvas, cell.c, cell_style(cell), x0, top, bg, true);
        }
      },
      CursorShape::Underline => {
        canvas.fill_rect(x0, top + m.height as i32 - 2, m.width, 2, color);
      },
      CursorShape::Beam => canvas.fill_rect(x0, top, 2, m.height, color),
    }
  }

  /// How LCD glyphs should be composited: `Some(bgr)` renders subpixel in the
  /// panel's order, `None` renders grayscale. Subpixel coverage only composites
  /// correctly over an opaque destination, so translucent backgrounds
  /// (`opaque == false`) fall back to grayscale rather than fringe over an
  /// unknown desktop behind the window.
  const fn sub_mode(&self, opaque: bool) -> Option<bool> {
    match self.fonts.subpixel() {
      Subpixel::Rgb if opaque => Some(false),
      Subpixel::Bgr if opaque => Some(true),
      _ => None,
    }
  }

  /// Shape runs of one style, splitting by foreground when selection can tint.
  /// Cells absorbed by a ligature are marked for the draw loop to skip;
  /// `.notdef` clusters fall back to the per-cell font path.
  fn plan_shaping(
    &mut self,
    plan: &mut ShapePlan,
    cells: &[Cell],
    cols: usize,
    blink_on: bool,
    rapid_on: bool,
    fg_at: Option<&impl Fn(usize) -> Rgb>,
  ) {
    plan.states.resize(cols, CellState::Normal);
    let render_style = self.style;
    let cols = cols.min(cells.len());
    let eligible = |renderer: &mut Self, x: usize| {
      shapeable(&cells[x], blink_on, rapid_on, render_style)
        && (render_style == RenderStyle::Foot
          || renderer.kitty_spaces(&cells[x..], cell_style(&cells[x])) == 0)
    };
    let mut x = 0;
    while x < cols {
      if !eligible(self, x) {
        x += 1;
        continue;
      }
      let style = cell_style(&cells[x]);
      let fg = fg_at.map(|at| at(x));
      let start = x;
      x += 1;
      while x < cols
        && eligible(self, x)
        && cell_style(&cells[x]) == style
        && fg_at.is_none_or(|at| Some(at(x)) == fg)
      {
        x += 1;
      }
      // A lone cell cannot ligate, so leave it to the cheaper per-cell path.
      if x - start == 1 {
        continue;
      }
      plan.text.clear();
      plan.offsets.clear();
      for (offset, cell) in cells[start..x].iter().enumerate() {
        plan.offsets.push((plan.text.len(), start + offset));
        plan.text.push(cell.c);
      }
      let Some(run) = self.fonts.shape_run(&plan.text, style) else {
        continue;
      };
      // A cell the shaper output never names was merged into a ligature; a
      // `.notdef`-only cluster falls back to the per-cell path.
      for state in &mut plan.states[start..x] {
        *state = CellState::Covered;
      }
      let first_glyph = plan.glyphs.len();
      for glyph in &run.glyphs {
        let at = plan
          .offsets
          .partition_point(|&(byte, _)| byte < glyph.cluster as usize);
        let Some(&(_, cell)) = plan
          .offsets
          .get(at)
          .filter(|&&(byte, _)| byte == glyph.cluster as usize)
        else {
          continue;
        };
        if glyph.gid != 0 {
          plan.states[cell] = CellState::Shaped;
          plan.glyphs.push(ShapedGlyph {
            cell: cell as u16,
            gid:  glyph.gid,
            x:    glyph.x,
            y:    glyph.y,
          });
        } else if plan.states[cell] == CellState::Covered {
          plan.states[cell] = CellState::Normal;
        }
      }
      // Sort the run's glyphs by cell (RTL runs come out right to left);
      // HarfBuzz order within a cell is kept.
      plan.glyphs[first_glyph..].sort_by_key(|glyph| glyph.cell);
      plan.runs.push(ShapedRun {
        start: start as u16,
        end: x as u16,
        face_idx: run.face_idx,
        style,
      });
    }
  }

  #[expect(
    clippy::too_many_arguments,
    reason = "renderer hot path keeps pixel parameters explicit"
  )]
  fn draw_glyph(
    &mut self,
    canvas: &mut Canvas,
    c: char,
    style: Style,
    origin_x: i32,
    cell_top: i32,
    fg: Rgb,
    opaque: bool,
  ) {
    self.draw_glyph_within(
      canvas,
      c,
      style,
      1,
      origin_x,
      cell_top,
      |_| fg,
      opaque,
    );
  }

  /// Blit one cell's shaped glyphs (see [`Self::plan_shaping`]); `fit` and
  /// `room` follow the draw loop's ligature fitting.
  #[expect(
    clippy::too_many_arguments,
    reason = "renderer hot path keeps pixel parameters explicit"
  )]
  fn blit_shaped(
    &mut self,
    canvas: &mut Canvas,
    glyphs: &[ShapedGlyph],
    face_idx: usize,
    style: Style,
    fit: Option<u32>,
    room: u32,
    m: CellMetrics,
    origin_x: i32,
    row_top: i32,
    ink: &impl Fn(i32) -> Rgb,
    opaque: bool,
  ) {
    let sub = self.sub_mode(opaque);
    for glyph in glyphs {
      if let Ok(g) = self
        .fonts
        .glyph_indexed(face_idx, glyph.gid, style, fit, room)
      {
        blit_glyph(
          canvas,
          g,
          m,
          origin_x + glyph.x,
          row_top,
          glyph.y,
          ink,
          sub,
        );
      }
    }
  }

  /// Draw `cells[0]`, a cell left to the per-cell font path: its glyph, with
  /// any combining marks stacked over it.
  #[expect(
    clippy::too_many_arguments,
    reason = "renderer hot path keeps pixel parameters explicit"
  )]
  fn draw_plain_cell(
    &mut self,
    canvas: &mut Canvas,
    cells: &[Cell],
    x: usize,
    style: Style,
    span: u32,
    room: &impl Fn(usize) -> u32,
    ink: &impl Fn(i32) -> Rgb,
    origin_x: i32,
    row_top: i32,
    opaque: bool,
  ) {
    let cell = &cells[0];
    let drawn = cell.c == ' '
      || (self.style == RenderStyle::Kitty
        && self.draw_kitty_cell(
          canvas,
          cells,
          style,
          span,
          (origin_x, row_top),
          ink,
        ));
    if !drawn {
      self.draw_glyph_within(
        canvas,
        cell.c,
        style,
        room(x),
        origin_x,
        row_top,
        ink,
        opaque,
      );
    }
    // No shaper available for this cluster: stack the marks over the base
    // using each mark glyph's own bearings.
    if let Some(marks) = &cell.combining {
      for mark in marks.chars() {
        self.draw_glyph_within(
          canvas, mark, style, 1, origin_x, row_top, ink, opaque,
        );
      }
    }
  }

  /// [`Self::draw_glyph`] for a glyph that may widen to `room` cells.
  #[expect(
    clippy::too_many_arguments,
    reason = "renderer hot path keeps pixel parameters explicit"
  )]
  fn draw_glyph_within(
    &mut self,
    canvas: &mut Canvas,
    c: char,
    style: Style,
    room: u32,
    origin_x: i32,
    cell_top: i32,
    ink: impl Fn(i32) -> Rgb,
    opaque: bool,
  ) {
    let m = self.fonts.metrics();
    let sub = self.sub_mode(opaque);
    let glyph = match self.fonts.glyph(c, style, room) {
      Ok(glyph) => glyph,
      Err(err) => {
        tracing::debug!("glyph {c:?}: {err}");
        return;
      },
    };
    blit_glyph(canvas, glyph, m, origin_x, cell_top, 0, ink, sub);
  }

  /// Draw the slice of a text-sizing (`OSC 66`) block that falls in one row.
  ///
  /// `lead` is the block's leading cell (holding the run text); `dy` is this
  /// row's offset within the block; `pos` is this row's left edge and top in
  /// pixels. The full block is `cols * width` by `rows * height` pixels,
  /// starting `dy` rows above the row top; glyphs are rasterized at the block's
  /// font scale and clipped to this row's band, so the block paints correctly
  /// across its several per-row repaints.
  fn draw_sized(
    &mut self,
    canvas: &mut Canvas,
    lead: &Cell,
    dy: usize,
    pos: (i32, i32),
    m: CellMetrics,
    ink: impl Fn(i32) -> Rgb,
  ) {
    let (block_left_x, row_top) = pos;
    let Some(s) = lead.sized.as_deref() else {
      return;
    };
    let scale = s.size.font_scale();
    let (cols, rows) = (i32::from(s.cols), i32::from(s.rows));
    let block_top = row_top - dy as i32 * m.height as i32;
    let (block_w, block_h) = (cols * m.width as i32, rows * m.height as i32);
    let clip = (row_top, row_top + m.height as i32);

    let advance = (m.width as f32 * scale).round().max(1.0) as i32;
    let render_h = (m.height as f32 * scale).round().max(1.0) as i32;

    // The run: a packed string (w>0) or the leading grapheme (w==0).
    let run: Vec<char> = s
      .run
      .as_deref()
      .map_or_else(|| vec![lead.c], |text| text.chars().collect());
    if self.style == RenderStyle::Kitty
      && !run.is_empty()
      && run.iter().all(|&glyph| is_box_char(glyph))
    {
      let block = (block_left_x, block_top);
      self.draw_sized_boxes(canvas, &run, s, block, clip, &ink);
      return;
    }
    let render_w = advance * run.len() as i32;

    // A fractional scale renders into an area smaller than the block, placed
    // by the v/h alignment; a whole scale fills the block (offsets zero).
    let (ox, oy) = if s.size.has_fraction() {
      let ox = match s.size.halign {
        HAlign::Left => 0,
        HAlign::Right => block_w - render_w,
        HAlign::Center => (block_w - render_w) / 2,
      };
      let oy = match s.size.valign {
        VAlign::Top => 0,
        VAlign::Bottom => block_h - render_h,
        VAlign::Middle => (block_h - render_h) / 2,
      };
      (ox.max(0), oy.max(0))
    } else {
      (0, 0)
    };

    let baseline = block_top + oy + (m.ascent as f32 * scale).round() as i32;
    let style = cell_style(lead);
    let mut pen_x = block_left_x + ox;
    for c in run {
      if c != ' '
        && let Ok(glyph) = self.fonts.glyph_scaled(c, style, scale)
      {
        blit_glyph_clipped(
          canvas, &glyph, pen_x, baseline, clip, &ink, render_h,
        );
      }
      pen_x += advance;
    }
  }
}

struct MaskClip {
  cols: Range<i32>,
  rows: Range<i32>,
}

/// Composite a `mask_width`-wide coverage mask with its top left at `origin`,
/// keeping only pixels inside `clip`.
fn blit_mask(
  canvas: &mut Canvas,
  mask: &[u8],
  mask_width: u32,
  origin: (i32, i32),
  clip: &MaskClip,
  ink: &impl Fn(i32) -> Rgb,
) {
  let Ok(width) = usize::try_from(mask_width) else {
    return;
  };
  for (row_y, line) in (origin.1..).zip(mask.chunks(width)) {
    if !clip.rows.contains(&row_y) {
      continue;
    }
    for (col_x, &coverage) in (origin.0..).zip(line) {
      if !clip.cols.contains(&col_x) {
        continue;
      }
      match coverage {
        0 => {},
        255 => canvas.put(col_x, row_y, ink(col_x)),
        _ => canvas.blend(col_x, row_y, ink(col_x), coverage),
      }
    }
  }
}

const fn cell_style(cell: &Cell) -> Style {
  Style {
    bold:   cell.flags.contains(Flags::BOLD),
    italic: cell.flags.contains(Flags::ITALIC),
  }
}

/// Resolve a cell's (foreground, background) RGB, applying reverse video,
/// bold-as-bright, dim, and hidden.
fn cell_colors(cell: &Cell, theme: &Theme) -> (Rgb, Rgb) {
  let bold = cell.flags.contains(Flags::BOLD);
  let mut fg = theme.resolve(cell.fg, Plane::Fg, bold);
  let mut bg = theme.resolve(cell.bg, Plane::Bg, false);
  if cell.flags.contains(Flags::REVERSE) {
    mem::swap(&mut fg, &mut bg);
  }
  if cell.flags.contains(Flags::DIM) {
    fg = blend_rgb(fg, bg);
  }
  if cell.flags.contains(Flags::HIDDEN) {
    fg = bg;
  }
  (fg, bg)
}

/// Mix `c` two-thirds of the way from `toward`, used for the dim attribute.
#[expect(
  clippy::cast_possible_truncation,
  reason = "the channel arithmetic is bounded to the u8 range"
)]
fn blend_rgb(c: Rgb, toward: Rgb) -> Rgb {
  let mix = |a: u8, b: u8| ((u32::from(a) * 2 + u32::from(b)) / 3) as u8;
  Rgb(mix(c.0, toward.0), mix(c.1, toward.1), mix(c.2, toward.2))
}

#[cfg(test)] mod tests;
