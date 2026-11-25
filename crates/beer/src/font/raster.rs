//! Face resolution, metric calculation, and glyph rasterization.

use std::{ffi::CString, path::PathBuf, ptr};

use fontconfig::{
  FC_FAMILY,
  FC_HINT_NONE,
  FC_HINT_SLIGHT,
  FC_HINT_STYLE,
  FC_HINTING,
  FC_PIXEL_SIZE,
  Fontconfig,
  Pattern,
};
use fontconfig_sys as fc_sys;
use freetype::{
  Face,
  Library,
  Matrix,
  RenderMode,
  Vector,
  bitmap::PixelMode,
  face::{LoadFlag, StyleFlag},
  ffi,
};
use harfbuzz_rs_now as harfbuzz;

use super::{CellMetrics, FaceEntry, FontError, Glyph, GlyphData, Style};
use crate::config::{Hinting, RenderStyle};
pub(super) const fn is_join_control(c: char) -> bool {
  matches!(c as u32, 0x200C | 0x200D | 0xFE0E | 0xFE0F)
}

pub(super) fn face_has_glyph(face: &Face, c: char) -> bool {
  face
    .get_char_index(usize::try_from(u32::from(c)).unwrap_or(usize::MAX))
    .is_some_and(|g| g != 0)
}

/// Whether bold/italic must be synthesized: only when the requested style is
/// set but the resolved face lacks the real variant.
pub(super) fn synth_flags(face: &Face, style: Style) -> (bool, bool) {
  let flags = face.style_flags();
  let synth_bold = style.bold && !flags.contains(StyleFlag::BOLD);
  let synth_italic = style.italic && !flags.contains(StyleFlag::ITALIC);
  (synth_bold, synth_italic)
}

/// How a glyph is thickened. `Smear` widens coverage by a pixel, which is what
/// `thicken` asks for, and `Outline` falls back to it on faces without
/// outlines. `OutlineSmear` is `Outline` with the `thicken` smear on top.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Embolden {
  None,
  Smear,
  Outline,
  OutlineSmear,
}

/// The cells a glyph is fitted into.
#[derive(Clone, Copy)]
pub(super) struct Span {
  /// Width of the cells in pixels.
  pub width:   u32,
  pub cells:   u32,
  /// For a configured face, the advance in pixels per cell that its ordinary
  /// glyphs reach. Only glyphs wider than that are refitted.
  pub natural: Option<u32>,
  /// The row band the ink must stay inside, as the baseline offset from the
  /// row top and the row height in pixels.
  pub ascent:  u32,
  pub height:  u32,
}

/// A transform fitting an outline into its cells: horizontal and vertical
/// scales in 16.16 and a shift in 26.6.
#[derive(Clone, Copy)]
pub(super) struct Fit {
  pub sx: i64,
  pub sy: i64,
  pub dx: i64,
  pub dy: i64,
}

/// Fit ink spanning `ink` (bottom, top) above the baseline into `width` and,
/// when given, the row `band` (bottom, top), all in 26.6. A glyph whose
/// `advance` passes `limit` is narrowed, one taller than the band is scaled
/// uniformly and centred, and one merely sitting outside the band is shifted
/// into it. `None` means it fits as drawn.
pub(super) fn fit_outline(
  advance: i64,
  ink: (i64, i64),
  limit: i64,
  width: i64,
  band: Option<(i64, i64)>,
) -> Option<Fit> {
  const ONE: i64 = 1 << 16;
  let wide = advance > limit;
  let sx = if wide { (width << 16) / advance } else { ONE };
  let (bottom, top) = ink;
  let Some((low, high)) = band.filter(|_| top > bottom) else {
    return wide.then_some(Fit {
      sx,
      sy: ONE,
      dx: 0,
      dy: 0,
    });
  };
  if top - bottom > high - low {
    let s = sx.min(((high - low) << 16) / (top - bottom));
    let dx = (advance.min(width) - ((advance * s) >> 16)) / 2;
    let dy = (low + high - (((bottom + top) * s) >> 16)) / 2;
    return Some(Fit {
      sx: s,
      sy: s,
      dx,
      dy,
    });
  }
  let dy = if top > high {
    high - top
  } else if bottom < low {
    low - bottom
  } else {
    0
  };
  (wide || dy != 0).then_some(Fit {
    sx,
    sy: ONE,
    dx: 0,
    dy,
  })
}

/// Pack a four-character axis tag into the big-endian `u32` OpenType uses.
pub(super) fn pack_tag(tag: &str) -> Option<u32> {
  let b = tag.as_bytes();
  if b.len() != 4 || !tag.is_ascii() {
    return None;
  }
  Some(
    (u32::from(b[0]) << 24)
      | (u32::from(b[1]) << 16)
      | (u32::from(b[2]) << 8)
      | u32::from(b[3]),
  )
}

/// Parse `tag=value` variation specs, skipping and logging malformed entries.
pub(super) fn parse_variations(specs: &[String]) -> Vec<(u32, f32)> {
  let mut out = Vec::new();
  for spec in specs {
    let parsed = spec
      .split_once('=')
      .and_then(|(t, v)| Some((pack_tag(t.trim())?, v.trim().parse().ok()?)));
    if let Some(pair) = parsed {
      out.push(pair);
    } else {
      tracing::warn!("ignoring malformed font variation {spec:?}");
    }
  }
  out
}

/// Parse OpenType feature settings into `HarfBuzz` features applied over the
/// whole buffer. A leading `-` disables a feature (value 0), a leading `+` or a
/// bare tag enables it (value 1), and `tag=value` sets an explicit value.
/// Malformed entries are skipped and logged.
pub(super) fn parse_features(specs: &[String]) -> Vec<harfbuzz::Feature> {
  let mut out = Vec::new();
  for spec in specs {
    let trimmed = spec.trim();
    // Default to enabling the bare tag; `tag=value` sets an explicit value and
    // a leading `-`/`+` disables/enables it.
    let mut tag = trimmed;
    let mut value = Some(1u32);
    if let Some((name, raw)) = trimmed.split_once('=') {
      tag = name.trim();
      value = raw.trim().parse().ok();
    } else if let Some(name) = trimmed.strip_prefix('-') {
      tag = name.trim();
      value = Some(0);
    } else if let Some(name) = trimmed.strip_prefix('+') {
      tag = name.trim();
    }
    if let (Some(tag), Some(value)) = (pack_tag(tag), value) {
      out.push(harfbuzz::Feature::new(harfbuzz::Tag(tag), value, ..));
    } else {
      tracing::warn!("ignoring malformed font feature {spec:?}");
    }
  }
  out
}

/// Set the design coordinates of a variable font. Each axis keeps its default
/// unless `variations` names it; a non-variable face is left untouched. Values
/// are clamped to the axis range.
#[expect(
  unsafe_code,
  reason = "variation axes are reachable only through FreeType's Multiple \
            Master C API, which freetype-rs does not wrap"
)]
#[expect(
  clippy::cast_possible_truncation,
  reason = "an axis value in 16.16 fixed point fits the FT_Fixed target"
)]
pub(super) fn apply_variations(
  library: &Library,
  face: &mut Face,
  variations: &[(u32, f32)],
) {
  if variations.is_empty() {
    return;
  }
  let face_ptr = ptr::from_mut(face.raw_mut());
  let mut mm: *mut ffi::FT_MM_Var = ptr::null_mut();
  // SAFETY: `face_ptr` is the live FT_Face backing `face`. On success
  // FT_Get_MM_Var stores a heap-allocated FT_MM_Var, released below; a
  // non-variable face returns an error and leaves `mm` null.
  if unsafe { ffi::FT_Get_MM_Var(face_ptr, &raw mut mm) } != 0 || mm.is_null() {
    return;
  }
  // SAFETY: FT_Get_MM_Var succeeded, so `*mm` is initialized and `axis` points
  // to `num_axis` valid entries.
  let (num_axis, axes) = unsafe { ((*mm).num_axis, (*mm).axis) };
  let count = num_axis as usize;
  let mut coords: Vec<ffi::FT_Fixed> = Vec::with_capacity(count);
  for i in 0..count {
    // SAFETY: `i < num_axis` indexes the axis array FreeType allocated.
    let axis = unsafe { *axes.add(i) };
    let mut value = axis.def;
    for &(tag, requested) in variations {
      if axis.tag == ffi::FT_ULong::from(tag) {
        let fixed = (f64::from(requested) * 65536.0).round() as ffi::FT_Fixed;
        value = fixed.clamp(axis.minimum, axis.maximum);
      }
    }
    coords.push(value);
  }
  // SAFETY: `coords` holds exactly `num_axis` entries for this face, and
  // `library` owns `mm`.
  unsafe {
    ffi::FT_Set_Var_Design_Coordinates(face_ptr, num_axis, coords.as_ptr());
    ffi::FT_Done_MM_Var(library.raw(), mm);
  }
}

pub(super) fn resolve_face(
  library: &Library,
  fontconfig: &Fontconfig,
  family: &str,
  style: Style,
  size_px: f64,
  variations: &[(u32, f32)],
) -> Result<FaceEntry, FontError> {
  let font = fontconfig
    .find(family, Some(style.fontconfig_style()))
    .map_err(|_| FontError::NoFamily(family.to_owned()))?;
  let index = font
    .index
    .map_or(0, |index| u32::try_from(index).unwrap_or(u32::MAX));
  open_face(library, font.path, index, size_px, variations)
}

/// Load face `index` of the font file at `path`, sized and with `variations`.
pub(super) fn open_face(
  library: &Library,
  path: PathBuf,
  index: u32,
  size_px: f64,
  variations: &[(u32, f32)],
) -> Result<FaceEntry, FontError> {
  let mut face =
    library.new_face(&path, isize::try_from(index).unwrap_or(isize::MAX))?;
  size_face(&face, size_px)?;
  apply_variations(library, &mut face, variations);
  Ok(FaceEntry {
    face,
    path,
    index,
    hb: None,
  })
}

/// Grid-fitting fontconfig selects for `family` at `size_px`, honouring
/// `hinting` and `hintstyle` the way fcft-based terminals do.
#[expect(
  unsafe_code,
  reason = "the fontconfig crate wraps no boolean pattern getter for \
            FC_HINTING"
)]
pub(super) fn fontconfig_hinting(
  fontconfig: &Fontconfig,
  family: &str,
  size_px: f64,
) -> Option<Hinting> {
  let name = CString::new(family).ok()?;
  let mut pattern = Pattern::new(fontconfig).ok()?;
  pattern.add_string(FC_FAMILY, &name).ok()?;
  pattern
    .add_integer(FC_PIXEL_SIZE, i32::try_from(whole_px(size_px)).ok()?)
    .ok()?;
  let matched = pattern.font_match().ok()?;
  let mut enabled: fc_sys::FcBool = 1;
  // SAFETY: `matched` is a live pattern for this call, FC_HINTING is a
  // NUL-terminated object name, and `enabled` outlives the call.
  let found = unsafe {
    fc_sys::FcPatternGetBool(
      matched.as_ptr().cast_mut(),
      FC_HINTING.as_ptr(),
      0,
      &raw mut enabled,
    )
  };
  if found == fc_sys::FcResultMatch && enabled == 0 {
    return Some(Hinting::None);
  }
  match matched.get_int(FC_HINT_STYLE).ok()? {
    FC_HINT_NONE => Some(Hinting::None),
    FC_HINT_SLIGHT => Some(Hinting::Slight),
    _ => Some(Hinting::Normal),
  }
}

/// `px` in 26.6 fixed point.
#[expect(
  clippy::cast_possible_truncation,
  reason = "font sizes are validated to at most 1000 pixels before scaling"
)]
pub(super) fn fixed_px(px: f64) -> i64 {
  (px * 64.0).round() as i64
}

/// `px` rounded to whole pixels, for APIs that take an integer size.
#[expect(
  clippy::cast_possible_truncation,
  clippy::cast_sign_loss,
  reason = "font sizes are validated positive and at most 1000 pixels"
)]
pub(super) const fn whole_px(px: f64) -> u32 {
  px.round().max(1.0) as u32
}

/// Set a face to `size_px`. Scalable faces size directly, keeping a fractional
/// size; bitmap-strike faces (e.g. colour-emoji fonts) cannot, so select the
/// nearest available strike and let the renderer scale its glyphs into the
/// cell.
pub(super) fn size_face(face: &Face, size_px: f64) -> Result<(), FontError> {
  let size = isize::try_from(fixed_px(size_px)).unwrap_or(isize::MAX);
  match face.set_char_size(0, size, 72, 72) {
    Ok(()) => Ok(()),
    Err(_) if face.has_fixed_sizes() => {
      face.select_size(nearest_strike(face, whole_px(size_px)))?;
      Ok(())
    },
    Err(err) => Err(err.into()),
  }
}

/// Index of the fixed strike whose pixel height is closest to `target`.
#[expect(
  unsafe_code,
  reason = "FreeType exposes fixed strikes only through its validated raw \
            face record"
)]
pub(super) fn nearest_strike(face: &Face, target: u32) -> i32 {
  let rec = face.raw();
  let target = i32::try_from(target).unwrap_or(i32::MAX);
  let mut best = 0;
  let mut best_delta = i32::MAX;
  for i in 0..rec.num_fixed_sizes {
    // SAFETY: `available_sizes` points to `num_fixed_sizes` valid
    // `FT_Bitmap_Size` entries for the face's lifetime; `i` is in range.
    let height = i32::from(unsafe {
      (*rec
        .available_sizes
        .offset(isize::try_from(i).unwrap_or(isize::MAX)))
      .height
    });
    let delta = (height - target).abs();
    if delta < best_delta {
      best = i;
      best_delta = delta;
    }
  }
  best
}

/// Apply the configured pixel adjustments to the measured cell geometry.
/// Width, height, and baseline stay at least one pixel; the baseline is kept
/// within the cell.
#[expect(
  clippy::cast_possible_wrap,
  clippy::cast_sign_loss,
  reason = "cell geometry is small and clamped to positive before casting back"
)]
pub(super) fn adjust_metrics(
  m: CellMetrics,
  dw: i32,
  dh: i32,
  db: i32,
) -> CellMetrics {
  let width = (m.width as i32 + dw).max(1) as u32;
  let height = (m.height as i32 + dh).max(1) as u32;
  let ascent = (m.ascent as i32 + db).clamp(1, height as i32) as u32;
  CellMetrics {
    width,
    height,
    ascent,
    stroke: m.stroke,
  }
}

pub(super) fn cell_metrics(
  face: &Face,
  family: &str,
  lcd: bool,
  hinting: Hinting,
  style: RenderStyle,
) -> Result<CellMetrics, FontError> {
  let metrics = face
    .size_metrics()
    .ok_or_else(|| FontError::NoMetrics(family.to_owned()))?;
  // FreeType reports these in 26.6 fixed point, and the TrueType driver rounds
  // the size's values to nearest, which can clip ink that reaches them. Scale
  // the face's own values instead. Foot rounds the ascender and descender
  // outward separately. Kitty rounds the ascender and the line height up once
  // each, which drops the pixel of leading the separate rounding can add.
  let (ascender, descender, line) = if face.is_scalable() {
    let scale = |v: i16| (i64::from(v) * metrics.y_scale + 0x8000) >> 16;
    (
      scale(face.ascender()),
      scale(face.descender()),
      scale(face.height()),
    )
  } else {
    (metrics.ascender, metrics.descender, metrics.height)
  };
  let ascender = (ascender + 63) >> 6;
  let flags = load_flags(lcd, hinting) - LoadFlag::RENDER;
  let advance_of = |c: u8| -> Result<i64, FontError> {
    let gid = face.get_char_index(usize::from(c)).unwrap_or(0);
    face.load_glyph(gid, flags)?;
    Ok((face.glyph().advance().x + 63) >> 6)
  };
  let (extent, advance) = match style {
    // For a monospace face every advance is equal; measure one ASCII glyph.
    // Unhinted advances stay fractional, so round up to keep glyphs inside.
    RenderStyle::Foot => {
      (
        (ascender - (descender >> 6)).max(metrics.height >> 6),
        advance_of(b'M')?,
      )
    },
    // Kitty takes the widest printable ASCII advance, and grows the cell to
    // hold an underscore that a buggy font draws below its descender, using
    // the bitmap box FreeType presets when it loads an outline.
    RenderStyle::Kitty => {
      let widest = (32..127)
        .filter_map(|c| advance_of(c).ok())
        .max()
        .unwrap_or(0);
      advance_of(b'_')?;
      let slot = face.glyph();
      let top = i64::from(slot.bitmap_top());
      let underscore = if top <= 0 || top < ascender {
        ascender - top + i64::from(slot.bitmap().rows())
      } else {
        0
      };
      (((line + 63) >> 6).max(ascender).max(underscore), widest)
    },
  };
  let ascent = u32::try_from(ascender.max(1)).unwrap_or(u32::MAX);
  let height = u32::try_from(extent.max(1)).unwrap_or(u32::MAX);
  let width = u32::try_from(advance.max(1)).unwrap_or(u32::MAX);

  // Scale the face's underline thickness (font units) to pixels via the size's
  // y-scale: `FT_MulFix` gives 26.6 pixels, then `>> 6`. Bitmap/colour faces
  // may report zero, so fall back to a small fraction of the cell height.
  let raw = i64::from(face.underline_thickness());
  let scaled = (raw * metrics.y_scale + 0x8000) >> 16;
  let underline_px = u32::try_from((scaled >> 6).max(0)).unwrap_or(u32::MAX);
  let stroke = if underline_px > 0 {
    underline_px
  } else {
    (height / 12).max(1)
  };

  Ok(CellMetrics {
    width,
    height,
    ascent,
    stroke,
  })
}

pub(super) fn rasterize(
  face: &Face,
  c: char,
  bold: Embolden,
  synth_italic: bool,
  lcd: bool,
  hinting: Hinting,
  span: Option<Span>,
) -> Result<Glyph, FontError> {
  let code = usize::try_from(u32::from(c)).unwrap_or(usize::MAX);
  let flags = load_flags(lcd, hinting);
  rasterize_fit(face, bold, synth_italic, flags, span, |face, flags| {
    face.load_char(code, flags)
  })
}

/// Rasterize by glyph index rather than character (the shaped path).
pub(super) fn rasterize_index(
  face: &Face,
  gid: u32,
  bold: Embolden,
  synth_italic: bool,
  lcd: bool,
  hinting: Hinting,
  span: Option<Span>,
) -> Result<Glyph, FontError> {
  let flags = load_flags(lcd, hinting);
  rasterize_fit(face, bold, synth_italic, flags, span, |face, flags| {
    face.load_glyph(gid, flags)
  })
}

/// Rasterize, narrowing the outline when its advance overflows `span`. A
/// fallback face's glyph can be wider than the cells it occupies (a
/// proportional em dash is a full em). Ink past the ascent or descent is also
/// fitted into the row, since each row repaints alone and clips what spills
/// out of it. The glyph is rendered as loaded first, so one that fits costs a
/// single load. An embedded bitmap strike ignores the transform, so a refitted
/// glyph takes the outline instead, or keeps the bitmap when it has none.
fn rasterize_fit(
  face: &Face,
  bold: Embolden,
  synth_italic: bool,
  flags: LoadFlag,
  span: Option<Span>,
  load: impl Fn(&Face, LoadFlag) -> Result<(), freetype::Error>,
) -> Result<Glyph, FontError> {
  let matrix = synth_italic.then(shear_matrix);
  let shear = matrix.map(|m| (m, Vector::default()));
  let glyph = rasterize_with(face, bold, shear, flags, &load)?;
  let Some(span) = span.filter(|_| face.is_scalable()) else {
    return Ok(glyph);
  };
  let slot = face.glyph();
  let advance = slot.advance().x;
  let ink = slot.metrics();
  let fit = (i64::from(span.width) << 6)
    - match bold {
      Embolden::None => 0,
      Embolden::Smear => 64,
      Embolden::Outline => embolden_strength(face),
      Embolden::OutlineSmear => embolden_strength(face) + 64,
    };
  let limit = span.natural.map_or(fit, |n| i64::from(n * span.cells) << 6);
  let crop = |glyph| {
    match span.natural {
      None => crop_ink(glyph, span.width),
      Some(_) => glyph,
    }
  };
  // Colour glyphs are scaled to the row height when drawn, so only the
  // horizontal fit applies to them.
  let vertical = !matches!(glyph.data, GlyphData::Color(_))
    && span.natural.is_none_or(|_| advance > limit);
  let band = vertical.then(|| {
    let ascent = i64::from(span.ascent) << 6;
    (ascent - (i64::from(span.height) << 6), ascent)
  });
  let Some(to) = fit_outline(
    advance,
    (ink.horiBearingY - ink.height, ink.horiBearingY),
    limit,
    fit,
    band,
  ) else {
    return Ok(crop(glyph));
  };
  let base = matrix.unwrap_or_else(identity_matrix);
  let fitted = Matrix {
    xx: (base.xx * to.sx) >> 16,
    xy: (base.xy * to.sx) >> 16,
    yx: (base.yx * to.sy) >> 16,
    yy: (base.yy * to.sy) >> 16,
  };
  let delta = Vector { x: to.dx, y: to.dy };
  let flags = flags | LoadFlag::NO_BITMAP;
  let refit = rasterize_with(face, bold, Some((fitted, delta)), flags, load)?;
  let glyph = if refit.width == 0 { glyph } else { refit };
  Ok(crop(Glyph {
    narrow: advance > limit,
    ..glyph
  }))
}

/// Crop a fallback glyph's ink at `width` pixels from the pen, marking it
/// narrow so that a free neighbour can take the uncropped ink instead.
pub(super) fn crop_ink(glyph: Glyph, width: u32) -> Glyph {
  let w = usize::try_from(glyph.width).unwrap_or(usize::MAX);
  let keep = usize::try_from(i64::from(width) - i64::from(glyph.left))
    .unwrap_or(0)
    .min(w);
  if keep == w {
    return glyph;
  }
  let crop = |px: &[u8], n: usize| -> Vec<u8> {
    px.chunks(w * n)
      .flat_map(|row| &row[..keep * n])
      .copied()
      .collect()
  };
  let data = match &glyph.data {
    GlyphData::Mask(px) => GlyphData::Mask(crop(px, 1)),
    GlyphData::Lcd(px) => GlyphData::Lcd(crop(px, 3)),
    GlyphData::Color(_) => return glyph,
  };
  Glyph {
    width: u32::try_from(keep).unwrap_or(u32::MAX),
    data,
    narrow: true,
    ..glyph
  }
}

/// Load flags for a normal render: `TARGET_LCD` requests horizontal subpixel
/// coverage; otherwise `FreeType` renders 8-bit grayscale. `COLOR` still yields
/// a BGRA bitmap for colour glyphs regardless of the target. Hinting refines
/// grid-fitting: `None` disables it outright, `Slight` uses the light
/// autohinter (grayscale only, since LCD needs its own render target), and
/// `Normal` keeps `FreeType`'s default.
pub(super) fn load_flags(lcd: bool, hinting: Hinting) -> LoadFlag {
  let mut flags = LoadFlag::RENDER | LoadFlag::COLOR;
  match hinting {
    Hinting::None => flags |= LoadFlag::NO_HINTING,
    Hinting::Slight if !lcd => flags |= LoadFlag::TARGET_LIGHT,
    Hinting::Slight | Hinting::Normal => {},
  }
  if lcd {
    flags |= LoadFlag::TARGET_LCD;
  }
  flags
}

/// Rasterize `c` with the outline scaled by `scale` (and sheared if italic is
/// synthesized). The transform is reset before returning so the face is left as
/// it was found.
#[expect(
  clippy::cast_possible_truncation,
  reason = "FreeType requires a bounded 16.16 fixed-point transform"
)]
pub(super) fn rasterize_scaled(
  face: &Face,
  c: char,
  scale: f32,
  synth_bold: bool,
  synth_italic: bool,
) -> Result<Glyph, FontError> {
  // A scale matrix on the diagonal, in 16.16 fixed point; the off-diagonal
  // `xy` term shears for a synthetic italic (~0.2 of the glyph height). `as _`
  // takes the field's `FT_Fixed` type, as the identity/shear matrices do.
  let mut matrix = Matrix {
    xx: (scale * 65536.0).round() as _,
    xy: if synth_italic {
      (scale * 0.2 * 65536.0).round() as _
    } else {
      0
    },
    yx: 0,
    yy: (scale * 65536.0).round() as _,
  };
  face.set_transform(&mut matrix, &mut Vector { x: 0, y: 0 });
  let result = face.load_char(
    usize::try_from(u32::from(c)).unwrap_or(usize::MAX),
    LoadFlag::RENDER | LoadFlag::COLOR,
  );
  face.set_transform(&mut identity_matrix(), &mut Vector { x: 0, y: 0 });
  result?;

  let slot = face.glyph();
  let bitmap = slot.bitmap();
  let width = usize::try_from(bitmap.width().max(0)).unwrap_or(usize::MAX);
  let height = usize::try_from(bitmap.rows().max(0)).unwrap_or(usize::MAX);
  let pitch = bitmap.pitch();
  let src = bitmap.buffer();
  let mut data = match bitmap.pixel_mode()? {
    PixelMode::Gray => GlyphData::Mask(pack_rows(src, width, pitch, height)),
    PixelMode::Bgra => {
      GlyphData::Color(pack_rows(src, width * 4, pitch, height))
    },
    PixelMode::Mono => GlyphData::Mask(expand_mono(src, width, pitch, height)),
    _ => GlyphData::Mask(vec![0; width * height]),
  };
  if synth_bold && let GlyphData::Mask(mask) = &mut data {
    embolden(mask, width, height);
  }
  Ok(Glyph {
    left: slot.bitmap_left(),
    top: slot.bitmap_top(),
    width: u32::try_from(width).unwrap_or(u32::MAX),
    height: u32::try_from(height).unwrap_or(u32::MAX),
    data,
    narrow: false,
  })
}

pub(super) fn rasterize_with(
  face: &Face,
  bold: Embolden,
  transform: Option<(Matrix, Vector)>,
  flags: LoadFlag,
  load: impl FnOnce(&Face, LoadFlag) -> Result<(), freetype::Error>,
) -> Result<Glyph, FontError> {
  let outline = matches!(bold, Embolden::Outline | Embolden::OutlineSmear);
  let flags = if outline {
    flags - LoadFlag::RENDER
  } else {
    flags
  };
  // A shear transform fakes italics on a face that has no real oblique. It is
  // applied to the outline at load time, so reset it immediately after.
  if let Some((mut matrix, mut delta)) = transform {
    face.set_transform(&mut matrix, &mut delta);
  }
  let result = load(face, flags);
  if transform.is_some() {
    face.set_transform(&mut identity_matrix(), &mut Vector { x: 0, y: 0 });
  }
  result?;
  let outline_bold = outline && embolden_outline(face);
  if outline {
    face
      .glyph()
      .render_glyph(if flags.contains(LoadFlag::TARGET_LCD) {
        RenderMode::Lcd
      } else {
        RenderMode::Normal
      })?;
  }

  let slot = face.glyph();
  let bitmap = slot.bitmap();
  // For an LCD bitmap this is the subpixel column count (three per pixel); for
  // every other mode it is the pixel width.
  let cols = usize::try_from(bitmap.width().max(0)).unwrap_or(usize::MAX);
  let height = usize::try_from(bitmap.rows().max(0)).unwrap_or(usize::MAX);
  let pitch = bitmap.pitch();
  let src = bitmap.buffer();

  // `width` is the logical (whole-pixel) glyph width used by both the pixel
  // buffer sizing and the placed `Glyph`.
  let (mut data, width) = match bitmap.pixel_mode()? {
    PixelMode::Gray => {
      (GlyphData::Mask(pack_rows(src, cols, pitch, height)), cols)
    },
    PixelMode::Lcd => {
      let logical = cols / 3;
      (
        GlyphData::Lcd(pack_rows(src, logical * 3, pitch, height)),
        logical,
      )
    },
    PixelMode::Bgra => {
      (
        GlyphData::Color(pack_rows(src, cols * 4, pitch, height)),
        cols,
      )
    },
    PixelMode::Mono => {
      (GlyphData::Mask(expand_mono(src, cols, pitch, height)), cols)
    },
    _ => (GlyphData::Mask(vec![0; cols * height]), cols),
  };
  // Fake bold by widening coverage one pixel to the right (colour glyphs are
  // left alone; there is no such thing as a bold emoji).
  if bold != Embolden::None && !(outline_bold && bold == Embolden::Outline) {
    match &mut data {
      GlyphData::Mask(mask) => embolden(mask, width, height),
      GlyphData::Lcd(sub) => embolden_lcd(sub, width, height),
      GlyphData::Color(_) => {},
    }
  }

  Ok(Glyph {
    left: slot.bitmap_left(),
    top: slot.bitmap_top(),
    width: u32::try_from(width).unwrap_or(u32::MAX),
    height: u32::try_from(height).unwrap_or(u32::MAX),
    data,
    narrow: false,
  })
}

pub(super) const fn shear_matrix() -> Matrix {
  // ~0.2 horizontal shear in 16.16 fixed point.
  Matrix {
    xx: 0x1_0000,
    xy: 0x3333,
    yx: 0,
    yy: 0x1_0000,
  }
}

pub(super) const fn identity_matrix() -> Matrix {
  Matrix {
    xx: 0x1_0000,
    xy: 0,
    yx: 0,
    yy: 0x1_0000,
  }
}

/// Widen the loaded outline before it is rendered, so synthetic bold thickens
/// strokes evenly instead of smearing antialiased coverage. It is applied
/// horizontally only so the ink stays inside the cell's rows. Returns whether
/// the slot held an outline.
#[expect(
  unsafe_code,
  reason = "freetype-rs does not wrap FT_Outline_EmboldenXY"
)]
fn embolden_outline(face: &Face) -> bool {
  if face.glyph().raw().format != ffi::FT_GLYPH_FORMAT_OUTLINE {
    return false;
  }
  let strength = embolden_strength(face);
  let slot = face.raw().glyph;
  // SAFETY: the slot holds a loaded, unrendered outline owned by `face`, and
  // nothing else borrows it until the render that follows.
  unsafe {
    ffi::FT_Outline_EmboldenXY(&raw mut (*slot).outline, strength, 0);
  }
  true
}

/// `FT_GlyphSlot_Embolden`'s strength of ppem/24, in 26.6 pixels.
fn embolden_strength(face: &Face) -> ffi::FT_Pos {
  face
    .size_metrics()
    .map_or(64, |m| ffi::FT_Pos::from(m.y_ppem) * 64 / 24)
}

/// Widen each row's coverage by one pixel (synthetic bold).
pub(super) fn embolden(mask: &mut [u8], width: usize, height: usize) {
  for y in 0..height {
    let row = &mut mask[y * width..y * width + width];
    for x in (1..width).rev() {
      row[x] = row[x].max(row[x - 1]);
    }
  }
}

/// Synthetic bold for LCD coverage: widen by one whole pixel, comparing each
/// subpixel with the same channel of the pixel to its left so channels do not
/// bleed into one another.
pub(super) fn embolden_lcd(sub: &mut [u8], width: usize, height: usize) {
  let stride = width * 3;
  for y in 0..height {
    let row = &mut sub[y * stride..y * stride + stride];
    for x in (1..width).rev() {
      for c in 0..3 {
        row[x * 3 + c] = row[x * 3 + c].max(row[(x - 1) * 3 + c]);
      }
    }
  }
}

/// Copy `height` rows of `row_bytes` each out of `FreeType`'s padded buffer,
/// honouring pitch sign (positive = top-down).
pub(super) fn pack_rows(
  src: &[u8],
  row_bytes: usize,
  pitch: i32,
  height: usize,
) -> Vec<u8> {
  let stride = usize::try_from(pitch.unsigned_abs()).unwrap_or(usize::MAX);
  let take = row_bytes.min(stride);
  let mut out = vec![0u8; row_bytes * height];
  for row in 0..height {
    let src_row = if pitch >= 0 { row } else { height - 1 - row };
    let start = src_row * stride;
    if start + take <= src.len() {
      out[row * row_bytes..row * row_bytes + take]
        .copy_from_slice(&src[start..start + take]);
    }
  }
  out
}

/// Expand a 1-bit-per-pixel mono bitmap to one coverage byte per pixel.
pub(super) fn expand_mono(
  src: &[u8],
  width: usize,
  pitch: i32,
  height: usize,
) -> Vec<u8> {
  let stride = usize::try_from(pitch.unsigned_abs()).unwrap_or(usize::MAX);
  let mut out = vec![0u8; width * height];
  for row in 0..height {
    let src_row = if pitch >= 0 { row } else { height - 1 - row };
    let base = src_row * stride;
    for x in 0..width {
      let byte = base + x / 8;
      if byte < src.len() && src[byte] & (0x80 >> (x % 8)) != 0 {
        out[row * width + x] = 0xFF;
      }
    }
  }
  out
}

/// Bilinearly sample a premultiplied BGRA image at fractional `(fx, fy)`.
/// Premultiplied colour interpolates linearly, so this is correct to blend.
#[expect(
  clippy::cast_possible_truncation,
  clippy::cast_sign_loss,
  reason = "sampling clamps coordinates and channels to bounded ranges"
)]
pub fn sample_bilinear(
  bgra: &[u8],
  w: i32,
  h: i32,
  fx: f32,
  fy: f32,
) -> [u8; 4] {
  let x0f = fx.floor();
  let y0f = fy.floor();
  let (dx, dy) = (fx - x0f, fy - y0f);
  let x0 = (x0f as i32).clamp(0, w - 1);
  let y0 = (y0f as i32).clamp(0, h - 1);
  let x1 = (x0 + 1).min(w - 1);
  let y1 = (y0 + 1).min(h - 1);
  let at =
    |x: i32, y: i32, c: usize| f32::from(bgra[((y * w + x) * 4) as usize + c]);
  let mut out = [0u8; 4];
  for (c, o) in out.iter_mut().enumerate() {
    let top = at(x0, y0, c) * (1.0 - dx) + at(x1, y0, c) * dx;
    let bot = at(x0, y1, c) * (1.0 - dx) + at(x1, y1, c) * dx;
    *o = (top * (1.0 - dy) + bot * dy).round().clamp(0.0, 255.0) as u8;
  }
  out
}

/// Scale a colour glyph's fixed strike to `target_h` pixels tall and
/// proportionally wide, so the cached glyph blits without resampling.
/// Non-colour glyphs and empty bitmaps pass through unchanged; the scaled
/// glyph fills its cell (`left = 0`, `top = target_h`).
#[expect(
  clippy::cast_possible_truncation,
  clippy::cast_possible_wrap,
  clippy::cast_precision_loss,
  clippy::cast_sign_loss,
  reason = "sampling converts bounded glyph dimensions into pixel \
            coordinates; dimensions are far below f32's exact range"
)]
pub(super) fn scale_color(glyph: Glyph, target_h: u32) -> Glyph {
  let GlyphData::Color(bgra) = &glyph.data else {
    return glyph;
  };
  let (gw, gh) = (glyph.width, glyph.height);
  let src_len = usize::try_from(gw)
    .unwrap_or(usize::MAX)
    .saturating_mul(usize::try_from(gh).unwrap_or(usize::MAX))
    .saturating_mul(4);
  if gh == 0 || gh == target_h || bgra.len() != src_len {
    return glyph;
  }
  let scale = target_h as f32 / gh as f32;
  let target_w = ((gw as f32 * scale) as u32).max(1);
  let mut out = vec![0u8; target_w as usize * target_h as usize * 4];
  for ty in 0..target_h {
    let sy = (ty as f32 + 0.5) / scale - 0.5;
    for tx in 0..target_w {
      let sx = (tx as f32 + 0.5) / scale - 0.5;
      let px = sample_bilinear(bgra, gw as i32, gh as i32, sx, sy);
      let o = (ty * target_w + tx) as usize * 4;
      out[o..o + 4].copy_from_slice(&px);
    }
  }
  Glyph {
    left:   0,
    top:    target_h as i32,
    width:  target_w,
    height: target_h,
    data:   GlyphData::Color(out),
    narrow: glyph.narrow,
  }
}
