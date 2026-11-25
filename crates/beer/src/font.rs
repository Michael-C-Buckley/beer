//! Font discovery, rasterization, and glyph caching.
//!
//! fontconfig resolves family names and performs per-codepoint fallback;
//! `FreeType` rasterizes each glyph to an 8-bit coverage mask or, for colour
//! fonts, a pre-multiplied BGRA bitmap. Layout is fixed-cell, so a glyph's own
//! advance only matters when a glyph is too wide for its cells and is narrowed
//! to fit the [`CellMetrics`] taken from the primary face. C interop
//! goes through the `freetype`/`fontconfig` safe wrappers, except a few spots
//! that reach the raw APIs: reading a face's fixed-strike array
//! (`nearest_strike`), setting variable-font axes (`apply_variations`),
//! emboldening outlines (`embolden_outline`), and reading fontconfig's hinting
//! switch (`fontconfig_hinting`).
use std::{
  collections::{HashMap, HashSet},
  ffi::{c_int, c_void},
  fmt,
  fs,
  num::NonZeroUsize,
  path::{Path, PathBuf},
};

use flub::Error;
use fontconfig::{CharSet, Fontconfig, Pattern};
use freetype::{Face, LcdFilter, Library, face::LoadFlag};
use harfbuzz_rs_now as harfbuzz;
use lru::LruCache;
use unicode_width::UnicodeWidthChar;

mod raster;
mod select;

pub use raster::sample_bilinear;
use raster::{
  Embolden,
  Span,
  adjust_metrics,
  cell_metrics,
  face_has_glyph,
  fixed_px,
  fontconfig_hinting,
  is_join_control,
  load_flags,
  open_face,
  parse_features,
  parse_variations,
  rasterize,
  rasterize_index,
  rasterize_scaled,
  resolve_face,
  scale_color,
  size_face,
  synth_flags,
  whole_px,
};
use select::{Choice, choose_faces};

use crate::config::{GlyphOverflow, Hinting, RenderStyle, Subpixel};

/// Upper bound on cached glyphs; the working set of a terminal is far smaller,
/// but this caps memory under adversarial all-of-Unicode output.
const GLYPH_CACHE_CAP: usize = 4096;

/// Upper bound on cached shaped clusters (base char + combining marks).
const SHAPE_CACHE_CAP: usize = 1024;

#[derive(Debug, Error)]
pub enum FontError {
  #[error("FreeType: {0}")]
  FreeType(#[from] freetype::Error),
  #[error("could not initialize fontconfig")]
  FontconfigInit,
  #[error("fontconfig: {0}")]
  Fontconfig(#[from] fontconfig::FontconfigError),
  #[error("no font matched family {0:?}")]
  NoFamily(String),
  #[error("font {0:?} reports no size metrics")]
  NoMetrics(String),
  #[error("glyph cache insertion failed")]
  CacheInvariant,
}

/// Everything the font subsystem needs from configuration, borrowed for the
/// duration of [`Fonts::new`]. [`FontOptions::new`] fills in the defaults so a
/// caller sets only the fields it cares about.
#[derive(Clone, Copy, Debug)]
pub struct FontOptions<'a> {
  /// Primary family, resolved via fontconfig.
  pub family:             &'a str,
  /// Per-style family overrides; `None` resolves the primary family's style.
  pub bold_family:        Option<&'a str>,
  pub italic_family:      Option<&'a str>,
  pub bold_italic_family: Option<&'a str>,
  /// Fallback families tried in order before fontconfig coverage matching.
  pub fallback:           &'a [String],
  /// Variation-axis settings, each `tag=value`, applied to the primary family
  /// and its style and fallback variants.
  pub variations:         &'a [String],
  /// OpenType feature settings, each a tag with an optional `+`/`-`/`=value`.
  pub features:           &'a [String],
  /// Whether to shape runs (ligatures, contextual alternates).
  pub ligatures:          bool,
  pub size_px:            f64,
  /// Output resolution, 96 at scale 1.
  pub dpi:                f64,
  /// Grid-fitting strength. `None` follows fontconfig for the primary family.
  pub hinting:            Option<Hinting>,
  /// Pixels added to the cell advance width, height, and baseline offset.
  pub adjust_width:       i32,
  pub adjust_height:      i32,
  pub adjust_baseline:    i32,
  /// Thicken every glyph by one coverage pixel, a light synthetic weight.
  pub thicken:            bool,
  /// When a glyph too wide for its cell may spread into the next one.
  pub overflow:           GlyphOverflow,
  pub subpixel:           Subpixel,
  /// Which terminal's face selection, fallback, metrics and glyph fitting to
  /// follow.
  pub render_style:       RenderStyle,
}

impl<'a> FontOptions<'a> {
  /// Options for `family` at `size_px` with `subpixel` order and every other
  /// knob left at its default.
  pub const fn new(family: &'a str, size_px: f64, subpixel: Subpixel) -> Self {
    Self {
      family,
      bold_family: None,
      italic_family: None,
      bold_italic_family: None,
      fallback: &[],
      variations: &[],
      features: &[],
      ligatures: true,
      size_px,
      dpi: 96.0,
      hinting: None,
      adjust_width: 0,
      adjust_height: 0,
      adjust_baseline: 0,
      thicken: false,
      overflow: GlyphOverflow::WhenFollowedBySpace,
      subpixel,
      render_style: RenderStyle::Foot,
    }
  }
}

/// Bold/italic selection, used both to pick a face and to key the glyph cache.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
pub struct Style {
  pub bold:   bool,
  pub italic: bool,
}

impl Style {
  /// Dense index in `0..4` for array storage.
  fn index(self) -> usize {
    usize::from(self.bold) | (usize::from(self.italic) << 1)
  }

  const fn fontconfig_style(self) -> &'static str {
    match (self.bold, self.italic) {
      (false, false) => "Regular",
      (true, false) => "Bold",
      (false, true) => "Italic",
      (true, true) => "Bold Italic",
    }
  }
}

/// Fixed cell geometry in pixels, derived from the primary face.
#[derive(Clone, Copy, Debug)]
pub struct CellMetrics {
  pub width:  u32,
  pub height: u32,
  /// Baseline offset from the top of the cell.
  pub ascent: u32,
  /// Light stroke thickness in pixels, from the face's underline thickness.
  /// Box-drawing lines use this so they match the font's visual weight.
  pub stroke: u32,
}

/// A rasterized glyph: its bitmap plus the offsets to place it on the baseline.
#[derive(Clone, Debug)]
pub struct Glyph {
  /// Horizontal offset from the pen position to the bitmap's left edge.
  pub left:   i32,
  /// Vertical offset from the baseline up to the bitmap's top edge.
  pub top:    i32,
  pub width:  u32,
  pub height: u32,
  pub data:   GlyphData,
  /// Whether the glyph was too wide for its cells and was narrowed or cropped
  /// to fit.
  pub narrow: bool,
}

/// Glyph pixel data. A `Mask` is tinted with the cell's foreground colour; a
/// `Color` bitmap (emoji) is composited directly.
#[derive(Clone, Debug)]
pub enum GlyphData {
  /// One coverage byte per pixel.
  Mask(Vec<u8>),
  /// LCD subpixel coverage: three bytes per pixel in `FreeType`'s horizontal
  /// order (physically leftmost, middle, rightmost subpixel). The renderer maps
  /// these onto R/G/B according to the panel's configured [`Subpixel`] order.
  Lcd(Vec<u8>),
  /// Pre-multiplied BGRA, four bytes per pixel.
  Color(Vec<u8>),
}

/// One shaped glyph in a cluster: a glyph index into a specific face plus the
/// pixel offset, relative to the cell origin and baseline, that `HarfBuzz`
/// placed it at. `x` grows rightward, `y` upward (away from the baseline).
#[derive(Clone, Copy, Debug)]
pub struct Placed {
  pub gid: u32,
  pub x:   i32,
  pub y:   i32,
}

/// The result of shaping a base char plus its combining marks: the face the
/// cluster was shaped against and the positioned glyphs to draw, in order.
#[derive(Clone, Debug)]
pub struct ShapedCluster {
  pub face_idx: usize,
  pub glyphs:   Vec<Placed>,
}

/// One shaped glyph of a text run: its glyph index, the byte offset in the run
/// of the cluster it belongs to, and its pixel offset from that cluster's cell
/// origin. `gid == 0` marks a code point the shaping face does not cover.
#[derive(Clone, Copy, Debug)]
pub struct RunGlyph {
  pub gid:     u32,
  pub cluster: u32,
  pub x:       i32,
  pub y:       i32,
}

/// The result of shaping a run of cells against one face: the face used and the
/// positioned glyphs, whose `cluster` maps each back to the originating cell.
#[derive(Clone, Debug)]
pub struct ShapedRun {
  pub face_idx: usize,
  pub glyphs:   Vec<RunGlyph>,
}

/// A loaded face plus where it came from, so `HarfBuzz` can be handed the same
/// font bytes that `FreeType` rasterizes from.
struct FaceEntry {
  face:  Face,
  path:  PathBuf,
  index: u32,
  /// `HarfBuzz` font for this face, built on first shape against it.
  hb:    Option<harfbuzz::Owned<harfbuzz::Font<'static>>>,
}

/// The font set for one terminal: a primary family with lazily-loaded
/// bold/italic variants and per-codepoint fallback faces, plus glyph caches.
pub struct Fonts {
  library:           Library,
  fontconfig:        Fontconfig,
  family:            String,
  size_px:           f64,
  /// Output resolution, 96 at scale 1.
  dpi:               f64,
  /// Subpixel order for LCD rendering; `None` keeps grayscale coverage.
  subpixel:          Subpixel,
  /// Outline grid-fitting strength for every rasterization.
  hinting:           Hinting,
  /// Which terminal's face selection, metrics and glyph fitting to follow.
  render_style:      RenderStyle,
  /// Thicken every glyph by one coverage pixel.
  thicken:           bool,
  /// When a glyph too wide for its cell may spread into the next one.
  overflow:          GlyphOverflow,
  metrics:           CellMetrics,
  /// Advance in pixels that each configured face's ordinary glyphs reach, the
  /// wider of its own and the cell's, by [`Style::index`].
  natural_width:     [u32; 4],
  /// Per-style family override; slot 0 (regular) is unused. `None` resolves
  /// the primary family's style variant instead.
  style_family:      [Option<String>; 4],
  /// Kitty's face for each style, by [`Style::index`], under the Kitty render
  /// style; `None` resolves styles through fontconfig's style names.
  chosen:            Option<[Choice; 4]>,
  /// Parsed variation-axis settings `(tag, value)` applied to named faces.
  variations:        Vec<(u32, f32)>,
  /// Parsed OpenType feature settings passed to every shaping call.
  features:          Vec<harfbuzz::Feature>,
  /// Whether run shaping (ligatures) is enabled.
  ligatures:         bool,
  /// Configured fallback families, tried in order before coverage matching.
  fallback_families: Vec<String>,
  /// Face indices for the configured fallback families, resolved on first use.
  fallback_chain:    Vec<usize>,
  /// Whether [`Self::fallback_chain`] has been populated.
  fallback_ready:    bool,
  /// All loaded faces; indices into this vector are stable.
  faces:             Vec<FaceEntry>,
  /// Index of each style variant, by [`Style::index`]; filled on demand.
  styled:            [Option<usize>; 4],
  /// Foot's fallback faces resolved by coverage, deduplicated by file path.
  fallbacks:         HashMap<PathBuf, usize>,
  /// Kitty's fallback faces, deduplicated by file and face index, which
  /// also selects a variable font's named instance.
  kitty_fallbacks:   HashMap<(PathBuf, u32), usize>,
  /// Fontconfig's choice for each code point and [`Style::index`],
  /// independent of loaded faces. Only kitty's matching varies by style.
  fallback_matches:  LruCache<(char, usize), usize>,
  /// Fallback faces whose italic match carries fontconfig's synthetic slant.
  slanted:           HashSet<usize>,
  /// Glyphs keyed by `(char, style, cells)` (the common, unshaped path).
  cache:             LruCache<(char, usize, u32), Glyph>,
  /// Glyphs keyed by `(glyph index, face, style, span)` (the shaped path).
  gcache:            LruCache<(u32, usize, usize, Option<u32>), Glyph>,
  /// [`Self::glyph_id`]'s answers keyed by `(char, style)`.
  glyph_ids:         LruCache<(char, usize), (usize, u32, Style)>,
  /// [`Self::kitty_spread`]'s answers keyed by `(char, style)`.
  spreads:           LruCache<(char, usize), u32>,
  /// Kitty's rescaled glyphs keyed by `(glyph index, face, style, cells)`.
  rescaled:          LruCache<(u32, usize, usize, u32), Glyph>,
  /// Shaped clusters keyed by `(cluster string, style)`.
  shape_cache:       LruCache<(Box<str>, usize), Option<ShapedCluster>>,
  /// Shaped runs keyed by `(run string, style)`.
  run_cache:         LruCache<(Box<str>, usize), Option<ShapedRun>>,
}

impl fmt::Debug for Fonts {
  fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    f.debug_struct("Fonts")
      .field("family", &self.family)
      .field("size_px", &self.size_px)
      .field("metrics", &self.metrics)
      .field("faces", &self.faces.len())
      .field("cached", &self.cache.len())
      .finish_non_exhaustive()
  }
}

impl Fonts {
  /// Resolve the primary family at `options.size_px` and compute the cell
  /// metrics. `options.subpixel` selects LCD rendering; it is downgraded to
  /// grayscale if the `FreeType` build lacks LCD-filter support.
  pub fn new(options: &FontOptions) -> Result<Self, FontError> {
    let library = Library::init()?;
    let fontconfig = Fontconfig::new().ok_or(FontError::FontconfigInit)?;

    // The LCD filter is a library-global FreeType setting; enable it once here
    // so LCD-rendered glyphs are filtered to suppress colour fringing.
    let subpixel = if options.subpixel != Subpixel::None
      && library.set_lcd_filter(LcdFilter::LcdFilterDefault).is_err()
    {
      tracing::warn!("FreeType lacks LCD filter support; using grayscale");
      Subpixel::None
    } else {
      options.subpixel
    };

    let size_px = options.size_px;
    let hinting = options
      .hinting
      .or_else(|| fontconfig_hinting(&fontconfig, options.family, size_px))
      .unwrap_or_default();
    let variations = parse_variations(options.variations);
    let chosen = (options.render_style == RenderStyle::Kitty)
      .then(|| {
        choose_faces(&fontconfig, options.family, [
          options.bold_family,
          options.italic_family,
          options.bold_italic_family,
        ])
      })
      .flatten();
    let regular = match &chosen {
      Some([medium, ..]) => {
        open_face(
          &library,
          medium.path.clone(),
          medium.index,
          size_px,
          &variations,
        )?
      },
      None => {
        resolve_face(
          &library,
          &fontconfig,
          options.family,
          Style::default(),
          size_px,
          &variations,
        )?
      },
    };
    let natural = cell_metrics(
      &regular.face,
      options.family,
      subpixel != Subpixel::None,
      hinting,
      options.render_style,
    )?;
    let metrics = adjust_metrics(
      natural,
      options.adjust_width,
      options.adjust_height,
      options.adjust_baseline,
    );

    let style_family = [
      None,
      options.bold_family.map(str::to_owned),
      options.italic_family.map(str::to_owned),
      options.bold_italic_family.map(str::to_owned),
    ];

    let cap = |n| NonZeroUsize::new(n).ok_or(FontError::CacheInvariant);
    Ok(Self {
      library,
      fontconfig,
      family: options.family.to_owned(),
      size_px,
      dpi: options.dpi,
      subpixel,
      hinting,
      render_style: options.render_style,
      thicken: options.thicken,
      overflow: options.overflow,
      metrics,
      natural_width: [natural.width.max(metrics.width); 4],
      style_family,
      chosen,
      variations,
      features: parse_features(options.features),
      ligatures: options.ligatures,
      fallback_families: options.fallback.to_vec(),
      fallback_chain: Vec::new(),
      fallback_ready: false,
      faces: vec![regular],
      styled: [Some(0), None, None, None],
      fallbacks: HashMap::new(),
      kitty_fallbacks: HashMap::new(),
      fallback_matches: LruCache::new(cap(GLYPH_CACHE_CAP)?),
      slanted: HashSet::new(),
      cache: LruCache::new(cap(GLYPH_CACHE_CAP)?),
      gcache: LruCache::new(cap(GLYPH_CACHE_CAP)?),
      glyph_ids: LruCache::new(cap(GLYPH_CACHE_CAP)?),
      spreads: LruCache::new(cap(GLYPH_CACHE_CAP)?),
      rescaled: LruCache::new(cap(SHAPE_CACHE_CAP)?),
      shape_cache: LruCache::new(cap(SHAPE_CACHE_CAP)?),
      run_cache: LruCache::new(cap(SHAPE_CACHE_CAP)?),
    })
  }

  pub const fn metrics(&self) -> CellMetrics {
    self.metrics
  }

  pub const fn dpi(&self) -> f64 {
    self.dpi
  }

  /// Whether run shaping (ligatures, contextual alternates) is enabled.
  pub const fn ligatures(&self) -> bool {
    self.ligatures
  }

  /// The active subpixel order; `None` when rendering grayscale coverage.
  pub const fn subpixel(&self) -> Subpixel {
    self.subpixel
  }

  /// When a glyph too wide for its cell may spread into the next one.
  pub const fn overflow(&self) -> GlyphOverflow {
    self.overflow
  }

  /// Return the rasterized glyph for `c` in `style`, rasterizing and caching
  /// it on first use. A glyph too wide for its own cells widens to `room`
  /// cells rather than being narrowed into them.
  pub fn glyph(
    &mut self,
    c: char,
    style: Style,
    room: u32,
  ) -> Result<&Glyph, FontError> {
    let cells = if c.width() == Some(2) { 2 } else { 1 };
    let cells = if room > cells && self.char_glyph(c, style, cells)?.narrow {
      room
    } else {
      cells
    };
    self.char_glyph(c, style, cells)
  }

  fn char_glyph(
    &mut self,
    c: char,
    style: Style,
    cells: u32,
  ) -> Result<&Glyph, FontError> {
    let key = (c, style.index(), cells);
    if !self.cache.contains(&key) {
      let lcd = self.subpixel != Subpixel::None;
      let idx = self.face_for(c, style)?;
      let (synth_bold, synth_italic) = self.synthesis(idx, style);
      let face = &self.faces[idx].face;
      let bold = embolden(synth_bold, self.thicken);
      let span = self.span(idx, cells);
      let glyph =
        rasterize(face, c, bold, synth_italic, lcd, self.hinting, span)?;
      // Colour glyphs arrive at their font's native strike; scale them to
      // the cell once here.
      let glyph = scale_color(glyph, self.metrics.height);
      self.cache.put(key, glyph);
    }
    self.cache.get(&key).ok_or(FontError::CacheInvariant)
  }

  /// Return the rasterized glyph for glyph index `gid` in `face_idx`,
  /// rasterizing and caching on first use. Used by the shaped path, where
  /// `HarfBuzz` has already chosen the face and glyph. `cells` is how many
  /// cells the glyph must fit, or `None` to keep its natural width, and a
  /// glyph too wide for them widens to `room` cells instead.
  pub fn glyph_indexed(
    &mut self,
    face_idx: usize,
    gid: u32,
    style: Style,
    cells: Option<u32>,
    room: u32,
  ) -> Result<&Glyph, FontError> {
    let cells = match cells {
      Some(n)
        if room > n && self.indexed(face_idx, gid, style, cells)?.narrow =>
      {
        Some(room)
      },
      cells => cells,
    };
    self.indexed(face_idx, gid, style, cells)
  }

  fn indexed(
    &mut self,
    face_idx: usize,
    gid: u32,
    style: Style,
    cells: Option<u32>,
  ) -> Result<&Glyph, FontError> {
    let span = cells.and_then(|n| self.span(face_idx, n));
    let key = (gid, face_idx, style.index(), span.map(|s| s.width));
    let (synth_bold, synth_italic) = self.synthesis(face_idx, style);
    let face = &self.faces[face_idx].face;
    let lcd = self.subpixel != Subpixel::None;
    let (hinting, thicken) = (self.hinting, self.thicken);
    let height = self.metrics.height;
    self.gcache.try_get_or_insert(key, || {
      let bold = embolden(synth_bold, thicken);
      let glyph =
        rasterize_index(face, gid, bold, synth_italic, lcd, hinting, span)?;
      Ok(scale_color(glyph, height))
    })
  }

  /// The face and glyph index drawing `c` in `style`, and the style kitty
  /// renders it in. A Nerd Font icon from a coverage fallback renders plain,
  /// like the fallback match that found it.
  pub fn glyph_id(
    &mut self,
    c: char,
    style: Style,
  ) -> Result<(usize, u32, Style), FontError> {
    if let Some(&found) = self.glyph_ids.get(&(c, style.index())) {
      return Ok(found);
    }
    let idx = self.face_for(c, style)?;
    let code = usize::try_from(u32::from(c)).unwrap_or(usize::MAX);
    let gid = self.faces[idx].face.get_char_index(code).unwrap_or(0);
    let fallback = self.styled[style.index()] != Some(idx)
      && !self.fallback_chain.contains(&idx);
    let glyph_style = if fallback && is_nerd_font_codepoint(c) {
      Style::default()
    } else {
      style
    };
    self
      .glyph_ids
      .put((c, style.index()), (idx, gid, glyph_style));
    Ok((idx, gid, glyph_style))
  }

  /// How many cells `c` in `style` may spread over, taking the spaces after
  /// it. Kitty sizes private use characters, non-emoji dingbats and symbols
  /// from fallback faces by their ink, and keeps everything else to one cell.
  pub fn kitty_spread(
    &mut self,
    c: char,
    style: Style,
  ) -> Result<u32, FontError> {
    if let Some(&spread) = self.spreads.get(&(c, style.index())) {
      return Ok(spread);
    }
    let idx = self.face_for(c, style)?;
    let main = self.styled[style.index()] == Some(idx);
    if !((!main && is_symbol(c)) || is_private_use(c) || is_text_dingbat(c)) {
      self.spreads.put((c, style.index()), 1);
      return Ok(1);
    }
    let face = &self.faces[idx].face;
    let code = usize::try_from(u32::from(c)).unwrap_or(usize::MAX);
    let gid = face.get_char_index(code).unwrap_or(0);
    let flags =
      load_flags(false, self.hinting) - LoadFlag::RENDER - LoadFlag::COLOR;
    face.load_glyph(gid, flags)?;
    let slot = face.glyph();
    let width = match slot.bitmap().width() {
      0 => slot.metrics().width / 64,
      bitmap => i64::from(bitmap),
    };
    let cells = u32::try_from(width)
      .unwrap_or(0)
      .div_ceil(self.metrics.width)
      .max(1);
    self.spreads.put((c, style.index()), cells);
    Ok(cells)
  }

  /// Kitty's bitmap for glyph `gid` of `face_idx` in a `cells`-wide sprite,
  /// and whether it was rescaled. As in kitty's `render_bitmap`, a glyph too
  /// wide for the sprite re-renders proportionally smaller, unless the
  /// overhang is small enough to trim from an italic or crop from one cell.
  #[expect(
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    reason = "kitty computes the rescaled size in f32"
  )]
  pub fn kitty_glyph(
    &mut self,
    face_idx: usize,
    gid: u32,
    style: Style,
    cells: u32,
  ) -> Result<(&Glyph, bool), FontError> {
    let cell = self.metrics.width;
    let limit = cell * cells;
    let width = self.indexed(face_idx, gid, style, None)?.width;
    let extra = width.saturating_sub(limit);
    let keep = extra <= 1
      || (style.italic && extra < cell / 2)
      || (cells == 1 && (extra <= 2 || extra * 10 <= cell * 2))
      || !self.faces[face_idx].face.is_scalable();
    if keep {
      return Ok((self.indexed(face_idx, gid, style, None)?, false));
    }
    let key = (gid, face_idx, style.index(), cells);
    if !self.rescaled.contains(&key) {
      let (synth_bold, synth_italic) = self.synthesis(face_idx, style);
      let thickening = embolden(synth_bold, self.thicken);
      let face = &self.faces[face_idx].face;
      let lcd = self.subpixel != Subpixel::None;
      // Kitty scales the size in 26.6 points and truncates it before
      // FreeType converts it to pixels at the integral DPI.
      let dpi = self.dpi.trunc();
      let points = (self.size_px * 72.0 / dpi * 64.0).round() as f32;
      let scaled = f64::from((points * (limit as f32 / width as f32)).trunc());
      size_face(face, ((scaled * dpi + 36.0) / 72.0).trunc() / 64.0)?;
      let glyph = rasterize_index(
        face,
        gid,
        thickening,
        synth_italic,
        lcd,
        self.hinting,
        None,
      );
      size_face(face, self.size_px)?;
      self.rescaled.put(key, glyph?);
    }
    let glyph = self.rescaled.get(&key).ok_or(FontError::CacheInvariant)?;
    Ok((glyph, true))
  }

  /// The cells a glyph from `face_idx` is fitted into. The configured faces
  /// define the grid, so only their glyphs wider than an ordinary one are
  /// refitted, and none under [`GlyphOverflow::Never`].
  fn span(&self, face_idx: usize, cells: u32) -> Option<Span> {
    let slot = self.styled.iter().position(|&s| s == Some(face_idx));
    let natural = if let Some(slot) = slot {
      if self.overflow == GlyphOverflow::Never {
        return None;
      }
      Some(self.natural_width[slot])
    } else {
      None
    };
    Some(Span {
      width: self.metrics.width * cells,
      cells,
      natural,
      ascent: self.metrics.ascent,
      height: self.metrics.height,
    })
  }

  /// Rasterize `c` in `style` at `scale` times the base size, uncached.
  ///
  /// Scaled glyphs come from the text-sizing protocol (`OSC 66`); they are
  /// rare and transient, so they bypass the glyph cache. The scale is applied
  /// as an outline transform, which leaves the face's configured pixel size,
  /// and therefore the cell metrics every other glyph depends on, untouched.
  /// Embedded-bitmap (colour) glyphs ignore the transform; the caller scales
  /// those at blit time instead.
  pub fn glyph_scaled(
    &mut self,
    c: char,
    style: Style,
    scale: f32,
  ) -> Result<Glyph, FontError> {
    let idx = self.face_for(c, style)?;
    let (synth_bold, synth_italic) = self.synthesis(idx, style);
    let face = &self.faces[idx].face;
    let bold = synth_bold || self.thicken;
    rasterize_scaled(face, c, scale.max(0.01), bold, synth_italic)
  }

  /// Shape `base` plus its combining `marks` into positioned glyphs using
  /// `HarfBuzz`, so marks land where the font's GPOS table wants them rather
  /// than stacked at the origin. Returns `None` when shaping is unavailable or
  /// the cluster has glyphs the face does not cover (`.notdef`), so the caller
  /// can fall back to drawing the marks stacked. Results are cached.
  pub fn shape_cluster(
    &mut self,
    base: char,
    marks: &str,
    style: Style,
  ) -> Option<ShapedCluster> {
    let mut cluster = String::with_capacity(base.len_utf8() + marks.len());
    cluster.push(base);
    cluster.push_str(marks);
    let key = (cluster.clone().into_boxed_str(), style.index());
    if let Some(cached) = self.shape_cache.get(&key) {
      return cached.clone();
    }
    let shaped = self.shape_uncached(base, &cluster, style);
    self.shape_cache.put(key, shaped.clone());
    shaped
  }

  fn shape_uncached(
    &mut self,
    base: char,
    cluster: &str,
    style: Style,
  ) -> Option<ShapedCluster> {
    let mut candidates = vec![self.face_for(base, style).ok()?];
    for character in cluster.chars().filter(|&c| !is_join_control(c)) {
      if let Ok(face_idx) = self.face_for(character, style)
        && !candidates.contains(&face_idx)
      {
        candidates.push(face_idx);
      }
    }
    for face_idx in candidates {
      if let Some(shaped) = self.shape_cluster_with_face(face_idx, cluster) {
        return Some(shaped);
      }
    }
    None
  }

  fn shape_cluster_with_face(
    &mut self,
    face_idx: usize,
    cluster: &str,
  ) -> Option<ShapedCluster> {
    let features = self.features.clone();
    let font = self.hb_font(face_idx)?;
    let buffer = harfbuzz::UnicodeBuffer::new().add_str(cluster);
    let output = harfbuzz::shape(font, buffer, &features);
    let infos = output.get_glyph_infos();
    let positions = output.get_glyph_positions();
    let mut glyphs = Vec::with_capacity(infos.len());
    let mut pen = 0i32;
    for (info, pos) in infos.iter().zip(positions) {
      // A .notdef means this face does not cover part of the cluster; bail
      // so the caller stacks the marks via per-char fallback instead.
      if info.codepoint == 0 {
        return None;
      }
      glyphs.push(Placed {
        gid: info.codepoint,
        // HarfBuzz positions are 26.6 fixed point at our pixel scale.
        x:   (pen + pos.x_offset) >> 6,
        y:   pos.y_offset >> 6,
      });
      pen += pos.x_advance;
    }
    Some(ShapedCluster { face_idx, glyphs })
  }

  /// Shape a run of text against the styled face using `HarfBuzz`, producing
  /// ligatures and contextual alternates. Every glyph carries the byte offset
  /// of its cluster so the renderer can map it back to a cell; `.notdef`
  /// glyphs are kept so the caller can fall back per code point. Returns `None`
  /// only when shaping is unavailable for the face. Results are cached.
  pub fn shape_run(&mut self, text: &str, style: Style) -> Option<ShapedRun> {
    if text.is_empty() {
      return None;
    }
    let key = (Box::from(text), style.index());
    if let Some(cached) = self.run_cache.get(&key) {
      return cached.clone();
    }
    let shaped = self.shape_run_uncached(text, style);
    self.run_cache.put(key, shaped.clone());
    shaped
  }

  fn shape_run_uncached(
    &mut self,
    text: &str,
    style: Style,
  ) -> Option<ShapedRun> {
    let face_idx = self.styled_face(style).ok()?;
    let features = self.features.clone();
    let font = self.hb_font(face_idx)?;
    let buffer = harfbuzz::UnicodeBuffer::new().add_str(text);
    let output = harfbuzz::shape(font, buffer, &features);
    let infos = output.get_glyph_infos();
    let positions = output.get_glyph_positions();
    let mut glyphs = Vec::with_capacity(infos.len());
    let mut pen = 0i32;
    let mut cluster = u32::MAX;
    let mut cluster_pen = 0i32;
    for (info, pos) in infos.iter().zip(positions) {
      // Each glyph is placed relative to the origin of its own cluster's cell;
      // advances accumulate only within a cluster (for stacked marks).
      if info.cluster != cluster {
        cluster = info.cluster;
        cluster_pen = pen;
      }
      glyphs.push(RunGlyph {
        gid:     info.codepoint,
        cluster: info.cluster,
        x:       (pen - cluster_pen + pos.x_offset) >> 6,
        y:       pos.y_offset >> 6,
      });
      pen += pos.x_advance;
    }
    Some(ShapedRun { face_idx, glyphs })
  }

  /// Lazily build the `HarfBuzz` font for `face_idx` from the same file
  /// `FreeType` loaded. The blob owns a mapping of the file, so it goes away
  /// with this `Fonts`.
  fn hb_font(
    &mut self,
    face_idx: usize,
  ) -> Option<&harfbuzz::Owned<harfbuzz::Font<'static>>> {
    if self.faces[face_idx].hb.is_none() {
      let entry = &self.faces[face_idx];
      let face = harfbuzz::Face::new(map_font(&entry.path)?, entry.index);
      let mut font = harfbuzz::Font::new(face);
      let scale = i32::try_from(fixed_px(self.size_px)).unwrap_or(i32::MAX);
      font.set_scale(scale, scale);
      let ppem = whole_px(self.size_px);
      font.set_ppem(ppem, ppem);
      if !self.variations.is_empty() {
        let vars: Vec<harfbuzz::Variation> = self
          .variations
          .iter()
          .map(|&(tag, value)| {
            harfbuzz::Variation::new(harfbuzz::Tag(tag), value)
          })
          .collect();
        font.set_variations(&vars);
      }
      self.faces[face_idx].hb = Some(font);
    }
    self.faces[face_idx].hb.as_ref()
  }

  /// Pick the face that should render `c`: the requested style if it has the
  /// glyph, then regular, then configured fallbacks, then a fontconfig
  /// coverage match. Falls back to the styled face (rendering `.notdef`).
  fn face_for(&mut self, c: char, style: Style) -> Result<usize, FontError> {
    let styled = self.styled_face(style)?;
    if face_has_glyph(&self.faces[styled].face, c) {
      return Ok(styled);
    }
    if self.chosen.is_none()
      && let Some(regular) = self.styled[0]
      && regular != styled
      && face_has_glyph(&self.faces[regular].face, c)
    {
      return Ok(regular);
    }
    self.ensure_fallback_chain();
    for i in 0..self.fallback_chain.len() {
      let idx = self.fallback_chain[i];
      if face_has_glyph(&self.faces[idx].face, c) {
        return Ok(idx);
      }
    }
    let fallback = if self.chosen.is_some() {
      self.load_kitty_fallback(c, style)
    } else {
      self.load_fallback(c)?
    };
    Ok(fallback.unwrap_or(styled))
  }

  /// Resolve the configured fallback families to faces once, in order. A
  /// family that fontconfig cannot resolve is logged and skipped so one bad
  /// entry does not disable the rest of the chain.
  fn ensure_fallback_chain(&mut self) {
    if self.fallback_ready {
      return;
    }
    self.fallback_ready = true;
    for i in 0..self.fallback_families.len() {
      let family = self.fallback_families[i].clone();
      match resolve_face(
        &self.library,
        &self.fontconfig,
        &family,
        Style::default(),
        self.size_px,
        &self.variations,
      ) {
        Ok(entry) => {
          self.faces.push(entry);
          self.fallback_chain.push(self.faces.len() - 1);
        },
        Err(err) => tracing::warn!("fallback font {family:?}: {err}"),
      }
    }
  }

  /// Whether `face_idx` must synthesize bold and italic for `style`. Kitty
  /// never emboldens, and slants only the faces fontconfig marks for a
  /// synthetic slant. Foot synthesizes whatever the face's style flags lack.
  fn synthesis(&self, face_idx: usize, style: Style) -> (bool, bool) {
    let face = &self.faces[face_idx].face;
    let Some(chosen) = &self.chosen else {
      return synth_flags(face, style);
    };
    if self.styled[style.index()] == Some(face_idx) {
      return (false, chosen[style.index()].synthetic_italic);
    }
    if self.slanted.contains(&face_idx) {
      return (false, style.italic);
    }
    (false, synth_flags(face, style).1)
  }

  /// Lazily load the face for `style`, caching regular's index if the variant
  /// cannot be resolved so the lookup is not retried per glyph.
  fn styled_face(&mut self, style: Style) -> Result<usize, FontError> {
    if let Some(idx) = self.styled[style.index()] {
      return Ok(idx);
    }
    let regular = self.styled[0].ok_or(FontError::CacheInvariant)?;
    let family = self.style_family[style.index()]
      .as_deref()
      .unwrap_or(&self.family);
    let entry = match &self.chosen {
      Some(chosen) => {
        let choice = &chosen[style.index()];
        open_face(
          &self.library,
          choice.path.clone(),
          choice.index,
          self.size_px,
          &self.variations,
        )
      },
      None => {
        resolve_face(
          &self.library,
          &self.fontconfig,
          family,
          style,
          self.size_px,
          &self.variations,
        )
      },
    };
    let idx = match entry {
      Ok(entry) => {
        let lcd = self.subpixel != Subpixel::None;
        let style_metrics = cell_metrics(
          &entry.face,
          family,
          lcd,
          self.hinting,
          self.render_style,
        );
        if let Ok(m) = style_metrics {
          self.natural_width[style.index()] = m.width.max(self.metrics.width);
        }
        self.faces.push(entry);
        self.faces.len() - 1
      },
      Err(_) => regular,
    };
    self.styled[style.index()] = Some(idx);
    Ok(idx)
  }

  /// Ask fontconfig for a font covering `c`, load it, and remember it.
  fn load_fallback(&mut self, c: char) -> Result<Option<usize>, FontError> {
    if let Some(&idx) = self.fallback_matches.get(&(c, 0)) {
      return Ok(Some(idx));
    }
    let mut charset = CharSet::new(&self.fontconfig)?;
    charset.add_char(c)?;
    let mut pattern = Pattern::new(&self.fontconfig)?;
    pattern.add_string(c"family", c"monospace")?;
    pattern.add_charset(charset)?;
    let matched = pattern.font_match()?;

    let path = PathBuf::from(matched.filename()?);
    if let Some(&idx) = self.fallbacks.get(&path) {
      self.fallback_matches.put((c, 0), idx);
      return Ok(Some(idx));
    }
    let index = matched.face_index().unwrap_or(0);
    let face = self
      .library
      .new_face(&path, isize::try_from(index).unwrap_or(isize::MAX))?;
    if size_face(&face, self.size_px).is_err() {
      return Ok(None);
    }
    self.faces.push(FaceEntry {
      face,
      path: path.clone(),
      index: u32::try_from(index).unwrap_or(u32::MAX),
      hb: None,
    });
    let idx = self.faces.len() - 1;
    self.fallbacks.insert(path, idx);
    self.fallback_matches.put((c, 0), idx);
    Ok(Some(idx))
  }

  /// Kitty's fallback for `c` in `style`, cached per code point and style.
  /// Nerd Font icons ignore the style, since their glyphs do not vary with it
  /// and a styled match finds unrelated text fonts that happen to cover them.
  fn load_kitty_fallback(&mut self, c: char, style: Style) -> Option<usize> {
    let match_style = if is_nerd_font_codepoint(c) {
      Style::default()
    } else {
      style
    };
    let cell = (c, match_style.index());
    if let Some(&idx) = self.fallback_matches.get(&cell) {
      return Some(idx);
    }
    let matched = select::fallback(
      &self.fontconfig,
      c,
      match_style.bold,
      match_style.italic,
    )?;
    let file = (matched.path, matched.index);
    let idx = if let Some(&idx) = self.kitty_fallbacks.get(&file) {
      idx
    } else {
      let entry =
        open_face(&self.library, file.0.clone(), file.1, self.size_px, &[])
          .ok()?;
      self.faces.push(entry);
      let idx = self.faces.len() - 1;
      self.kitty_fallbacks.insert(file, idx);
      idx
    };
    if matched.synthetic_italic {
      self.slanted.insert(idx);
    }
    self.fallback_matches.put(cell, idx);
    Some(idx)
  }
}

/// Whether `c` is in a Unicode symbol category, which kitty spreads over the
/// spaces after it when a fallback face draws it.
#[expect(
  unsafe_code,
  reason = "harfbuzz_rs_now does not export HarfBuzz's Unicode functions"
)]
fn is_symbol(c: char) -> bool {
  const CURRENCY_SYMBOL: c_int = 23;
  const OTHER_SYMBOL: c_int = 26;
  unsafe extern "C" {
    fn hb_unicode_funcs_get_default() -> *mut c_void;
    fn hb_unicode_general_category(funcs: *mut c_void, unicode: u32) -> c_int;
  }
  // SAFETY: the default Unicode functions are a static HarfBuzz object that
  // lives for the whole process.
  let category = unsafe {
    hb_unicode_general_category(hb_unicode_funcs_get_default(), u32::from(c))
  };
  (CURRENCY_SYMBOL..=OTHER_SYMBOL).contains(&category)
}

const fn is_private_use(c: char) -> bool {
  matches!(
    c as u32,
    0xe000..=0xf8ff | 0xf_0000..=0xf_fffd | 0x10_0000..=0x10_fffd
  )
}

/// Whether `c` is a dingbat or enclosed alphanumeric without an emoji form,
/// from the Unicode emoji sequences kitty builds its tables from.
const fn is_text_dingbat(c: char) -> bool {
  match c as u32 {
    0x2702
    | 0x2705
    | 0x2708..=0x270D
    | 0x270F
    | 0x2712
    | 0x2714
    | 0x2716
    | 0x271D
    | 0x2721
    | 0x2728
    | 0x2733
    | 0x2734
    | 0x2744
    | 0x2747
    | 0x274C
    | 0x274E
    | 0x2753..=0x2755
    | 0x2757
    | 0x2763
    | 0x2764
    | 0x2795..=0x2797
    | 0x27A1
    | 0x27B0
    | 0x27BF
    | 0x1F170
    | 0x1F171
    | 0x1F17E
    | 0x1F17F
    | 0x1F18E
    | 0x1F191..=0x1F19A
    | 0x1F1E6..=0x1F1FF => false,
    code => matches!(code, 0x2700..=0x27bf | 0x1f100..=0x1f1ff),
  }
}

/// The Private Use Area ranges of the Nerd Fonts glyph sets, as kitty lists
/// them.
const fn is_nerd_font_codepoint(c: char) -> bool {
  matches!(
    c as u32,
    0xe000..=0xe00a
      | 0xe0a0..=0xe0d7
      | 0xe200..=0xe2a9
      | 0xe300..=0xe3e3
      | 0xe5fa..=0xe6b7
      | 0xe700..=0xe8ef
      | 0xea60..=0xec1e
      | 0xed00..=0xf2ff
      | 0xf300..=0xf381
      | 0xf400..=0xf533
      | 0xf0001..=0xf1af0
  )
}

#[expect(unsafe_code, reason = "memory-mapping a font file")]
fn map_font(path: &Path) -> Option<memmap2::Mmap> {
  let file = fs::File::open(path).ok()?;
  // SAFETY: font files are replaced on update, not rewritten in place, so the
  // mapping stays valid. FreeType maps them the same way.
  unsafe { memmap2::Mmap::map(&file) }.ok()
}

const fn embolden(synth_bold: bool, thicken: bool) -> Embolden {
  if synth_bold && thicken {
    Embolden::OutlineSmear
  } else if synth_bold {
    Embolden::Outline
  } else if thicken {
    Embolden::Smear
  } else {
    Embolden::None
  }
}

#[cfg(test)] mod tests;
