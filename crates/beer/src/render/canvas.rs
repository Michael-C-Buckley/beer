//! Pixel-buffer compositing primitives for the software renderer.

use std::sync::LazyLock;

use crate::{config::AlphaBlending, theme::Rgb};

/// Table resolution. 4096 steps keep 8-bit results within one level of the
/// exact curves.
const STEPS: usize = 4096;

/// The sRGB transfer curves as lookup tables, since linear blending runs them
/// for every edge pixel of every glyph and `powf` is far too slow for that.
struct Transfer {
  /// sRGB byte to linear.
  decode8: Box<[f32]>,
  /// sRGB to linear, over `[0, 1]`.
  decode:  Box<[f32]>,
  /// Linear to sRGB, over `[0, 1]`.
  encode:  Box<[f32]>,
}

// Plain arithmetic over mul_add here and in the blend below: without FMA in
// the target features, mul_add measured about 15% slower per frame.
#[expect(
  clippy::cast_precision_loss,
  clippy::cast_possible_truncation,
  clippy::cast_sign_loss,
  clippy::suboptimal_flops,
  reason = "bounded table indices; mul_add is slower here"
)]
impl Transfer {
  fn new() -> Self {
    let sample = |n: usize, f: fn(f32) -> f32| -> Box<[f32]> {
      (0..=n).map(|i| f(i as f32 / n as f32)).collect()
    };
    Self {
      decode8: sample(255, srgb_to_linear_f),
      decode:  sample(STEPS, srgb_to_linear_f),
      encode:  sample(STEPS, linear_to_srgb_f),
    }
  }

  /// Nearest table index for `c`. NaN maps to 0.
  fn step(c: f32) -> usize {
    (c.clamp(0.0, 1.0) * STEPS as f32 + 0.5) as usize
  }

  fn decode(&self, c: f32) -> f32 {
    self.decode[Self::step(c)]
  }

  fn encode(&self, c: f32) -> f32 {
    self.encode[Self::step(c)]
  }

  fn encode8(&self, c: f32) -> u8 {
    (self.encode(c) * 255.0 + 0.5) as u8
  }
}

static TRANSFER: LazyLock<Transfer> = LazyLock::new(Transfer::new);

/// sRGB transfer decode of a normalized `[0, 1]` channel to linear light.
fn srgb_to_linear_f(c: f32) -> f32 {
  if c <= 0.04045 {
    c / 12.92
  } else {
    ((c + 0.055) / 1.055).powf(2.4)
  }
}

/// sRGB transfer encode of a linear `[0, 1]` channel back to a normalized
/// float.
fn linear_to_srgb_f(c: f32) -> f32 {
  let c = c.clamp(0.0, 1.0);
  if c <= 0.003_130_8 {
    c * 12.92
  } else {
    1.055f32.mul_add(c.powf(1.0 / 2.4), -0.055)
  }
}

/// Rec. 709 relative luminance of a linear RGB triple.
#[expect(clippy::suboptimal_flops, reason = "mul_add is slower here")]
fn luminance(rgb: [f32; 3]) -> f32 {
  0.2126 * rgb[0] + 0.7152 * rgb[1] + 0.0722 * rgb[2]
}

/// Blend `fg` at `coverage` over `dst` in linear light. With `corrected`, the
/// coverage is remapped so the blended luminance matches what gamma-space
/// (native) blending would give, preserving perceived stroke weight while
/// keeping colour edges clean.
#[expect(clippy::suboptimal_flops, reason = "mul_add is slower here")]
fn linear_blend(fg: Rgb, dst: Rgb, coverage: u8, corrected: bool) -> Rgb {
  let t = &*TRANSFER;
  let lut = &t.decode8;
  let lin = |c: Rgb| [lut[c.0 as usize], lut[c.1 as usize], lut[c.2 as usize]];
  let (foreground, destination) = (lin(fg), lin(dst));
  let cov = f32::from(coverage) / 255.0;
  let alpha = if corrected {
    let foreground_luminance = luminance(foreground);
    let background_luminance = luminance(destination);
    if (foreground_luminance - background_luminance).abs() < 1e-6 {
      cov
    } else {
      let target = t.decode(
        t.encode(background_luminance) * (1.0 - cov)
          + t.encode(foreground_luminance) * cov,
      );
      ((target - background_luminance)
        / (foreground_luminance - background_luminance))
        .clamp(0.0, 1.0)
    }
  } else {
    cov
  };
  let out = |c: usize| {
    t.encode8(destination[c] * (1.0 - alpha) + foreground[c] * alpha)
  };
  Rgb(out(0), out(1), out(2))
}

/// Linear blends already computed for one foreground over one destination
/// colour, by coverage. Glyph edges repeat the same few pairs across a row.
struct BlendMemo {
  pair:   Option<(Rgb, Rgb)>,
  stamp:  u32,
  stamps: [u32; 256],
  blends: [Rgb; 256],
}

impl BlendMemo {
  const fn new() -> Self {
    Self {
      pair:   None,
      stamp:  0,
      stamps: [0; 256],
      blends: [Rgb(0, 0, 0); 256],
    }
  }

  fn get(
    &mut self,
    fg: Rgb,
    dst: Rgb,
    coverage: u8,
    blend: impl FnOnce() -> Rgb,
  ) -> Rgb {
    if self.pair != Some((fg, dst)) {
      self.pair = Some((fg, dst));
      if self.stamp == u32::MAX {
        self.stamps = [0; 256];
        self.stamp = 0;
      }
      self.stamp += 1;
    }
    let slot = usize::from(coverage);
    if self.stamps[slot] != self.stamp {
      self.stamps[slot] = self.stamp;
      self.blends[slot] = blend();
    }
    self.blends[slot]
  }
}

/// A mutable view over a BGRA pixel buffer.
pub(super) struct Canvas<'a> {
  pub(super) pixels: &'a mut [u8],
  pub(super) width:  usize,
  pub(super) height: usize,
  /// How coverage is composited (see [`AlphaBlending`]). Set to `Native` when
  /// the destination is translucent, since linear blending needs an opaque
  /// destination.
  pub(super) blend:  AlphaBlending,
  memo:              BlendMemo,
}

#[expect(
  clippy::cast_possible_truncation,
  clippy::cast_possible_wrap,
  clippy::cast_sign_loss,
  reason = "canvas coordinates are checked or clamped before indexing the \
            pixel buffer"
)]
impl<'a> Canvas<'a> {
  pub(super) const fn new(
    pixels: &'a mut [u8],
    width: usize,
    height: usize,
    blend: AlphaBlending,
  ) -> Self {
    Self {
      pixels,
      width,
      height,
      blend,
      memo: BlendMemo::new(),
    }
  }

  const fn index(&self, x: i32, y: i32) -> Option<usize> {
    if x < 0 || y < 0 || x as usize >= self.width || y as usize >= self.height {
      return None;
    }
    Some((y as usize * self.width + x as usize) * 4)
  }

  pub(super) fn fill_rect(&mut self, x0: i32, y0: i32, w: u32, h: u32, c: Rgb) {
    self.fill_rect_a(x0, y0, w, h, c, 0xFF);
  }

  /// Composite a premultiplied BGRA source over the pixel at `i`.
  fn over_at(&mut self, i: usize, src: [u8; 4]) {
    let inverse = u32::from(255 - src[3]);
    let over = |source: u8, destination: u8| {
      (u32::from(source) + u32::from(destination) * inverse / 255).min(255)
        as u8
    };
    self.pixels[i] = over(src[0], self.pixels[i]);
    self.pixels[i + 1] = over(src[1], self.pixels[i + 1]);
    self.pixels[i + 2] = over(src[2], self.pixels[i + 2]);
    self.pixels[i + 3] = over(src[3], self.pixels[i + 3]);
  }

  /// Fill a rectangle with colour `c` at opacity `alpha`. The shm buffer is
  /// premultiplied ARGB, so a translucent fill stores `rgb * alpha`.
  pub(super) fn fill_rect_a(
    &mut self,
    x0: i32,
    y0: i32,
    w: u32,
    h: u32,
    c: Rgb,
    alpha: u8,
  ) {
    let x_start = x0.max(0) as usize;
    let x_end = ((x0 + w as i32).max(0) as usize).min(self.width);
    let y_start = y0.max(0) as usize;
    let y_end = ((y0 + h as i32).max(0) as usize).min(self.height);
    if x_start >= x_end {
      return;
    }
    let a = u32::from(alpha);
    let pm = |v: u8| ((u32::from(v) * a) / 255) as u8;
    let bytes = [pm(c.2), pm(c.1), pm(c.0), alpha];
    for y in y_start..y_end {
      let row = &mut self.pixels
        [(y * self.width + x_start) * 4..(y * self.width + x_end) * 4];
      row.as_chunks_mut::<4>().0.fill(bytes);
    }
  }

  /// Alpha-blend `fg` over the existing pixel with coverage `a`, in the
  /// configured [`AlphaBlending`] space. The buffer is BGRA: index 0 is blue,
  /// index 2 is red.
  pub(super) fn blend(
    &mut self,
    pixel_x: i32,
    pixel_y: i32,
    fg: Rgb,
    coverage: u8,
  ) {
    let Some(i) = self.index(pixel_x, pixel_y) else {
      return;
    };
    // Every mode gives the plain foreground at full coverage.
    if coverage == 0xFF {
      self.pixels[i..i + 4].copy_from_slice(&[fg.2, fg.1, fg.0, 0xFF]);
      return;
    }
    if self.blend == AlphaBlending::Native {
      let a = u32::from(coverage);
      let premultiply = |channel: u8| (u32::from(channel) * a / 255) as u8;
      self.over_at(i, [
        premultiply(fg.2),
        premultiply(fg.1),
        premultiply(fg.0),
        coverage,
      ]);
      return;
    }
    let corrected = self.blend == AlphaBlending::LinearCorrected;
    let dst = Rgb(self.pixels[i + 2], self.pixels[i + 1], self.pixels[i]);
    let out = self.memo.get(fg, dst, coverage, || {
      linear_blend(fg, dst, coverage, corrected)
    });
    self.pixels[i..i + 4].copy_from_slice(&[out.2, out.1, out.0, 0xFF]);
  }

  /// Alpha-blend `fg` over the destination with independent per-subpixel
  /// coverage (LCD text). `cov` is in `FreeType`'s physical order (leftmost,
  /// middle, rightmost subpixel); `bgr` swaps the outer channels for panels
  /// whose subpixels run blue-green-red rather than red-green-blue.
  pub(super) fn blend_lcd(
    &mut self,
    x: i32,
    y: i32,
    fg: Rgb,
    cov: [u8; 3],
    bgr: bool,
  ) {
    let Some(i) = self.index(x, y) else { return };
    let (ar, ag, ab) = if bgr {
      (u32::from(cov[2]), u32::from(cov[1]), u32::from(cov[0]))
    } else {
      (u32::from(cov[0]), u32::from(cov[1]), u32::from(cov[2]))
    };
    let mix = |src: u8, dst: u8, a: u32| {
      ((u32::from(src) * a + u32::from(dst) * (255 - a)) / 255) as u8
    };
    // The shm buffer is BGRA: index 0 is blue, 2 is red.
    self.pixels[i] = mix(fg.2, self.pixels[i], ab);
    self.pixels[i + 1] = mix(fg.1, self.pixels[i + 1], ag);
    self.pixels[i + 2] = mix(fg.0, self.pixels[i + 2], ar);
    self.pixels[i + 3] = 0xFF;
  }

  /// Fill a rectangle with antialiased corners of radius `r`, clamped to half
  /// the shorter side.
  #[expect(
    clippy::many_single_char_names,
    reason = "matches the rect-drawing vocabulary of the other Canvas fills"
  )]
  pub(super) fn fill_round_rect(
    &mut self,
    x0: i32,
    y0: i32,
    w: u32,
    h: u32,
    r: u32,
    c: Rgb,
  ) {
    let r = r.min(w / 2).min(h / 2);
    if r == 0 || w == 0 || h == 0 {
      self.fill_rect(x0, y0, w, h, c);
      return;
    }
    let (ri, wi, hi) = (r as i32, w as i32, h as i32);
    self.fill_rect(x0 + ri, y0, w - 2 * r, h, c);
    self.fill_rect(x0, y0 + ri, r, h - 2 * r, c);
    self.fill_rect(x0 + wi - ri, y0 + ri, r, h - 2 * r, c);
    let rf = f64::from(r);
    for (cx, cy, ox, oy) in [
      (x0 + ri, y0 + ri, x0, y0),
      (x0 + wi - ri, y0 + ri, x0 + wi - ri, y0),
      (x0 + ri, y0 + hi - ri, x0, y0 + hi - ri),
      (x0 + wi - ri, y0 + hi - ri, x0 + wi - ri, y0 + hi - ri),
    ] {
      for py in 0..ri {
        for px in 0..ri {
          let (x, y) = (ox + px, oy + py);
          let (dx, dy) = (
            f64::from(x) + 0.5 - f64::from(cx),
            f64::from(y) + 0.5 - f64::from(cy),
          );
          let cov = (rf - dx.hypot(dy) + 0.5).clamp(0.0, 1.0);
          if cov >= 1.0 {
            self.put(x, y, c);
          } else if cov > 0.0 {
            self.blend(x, y, c, (cov * 255.0) as u8);
          }
        }
      }
    }
  }

  /// Set a single opaque pixel.
  pub(super) const fn put(&mut self, x: i32, y: i32, c: Rgb) {
    if let Some(i) = self.index(x, y) {
      self.pixels[i] = c.2;
      self.pixels[i + 1] = c.1;
      self.pixels[i + 2] = c.0;
      self.pixels[i + 3] = 0xFF;
    }
  }

  pub(super) fn hline(&mut self, x0: i32, y: i32, w: u32, c: Rgb) {
    self.fill_rect(x0, y, w, 1, c);
  }

  /// Composite one straight-alpha RGBA source pixel over the destination.
  pub(super) fn blend_rgba(&mut self, x: i32, y: i32, rgba: [u8; 4]) {
    let Some(i) = self.index(x, y) else { return };
    let a = u32::from(rgba[3]);
    let premultiply = |channel: u8| (u32::from(channel) * a / 255) as u8;
    self.over_at(i, [
      premultiply(rgba[2]),
      premultiply(rgba[1]),
      premultiply(rgba[0]),
      rgba[3],
    ]);
  }

  /// Composite one pre-multiplied BGRA source pixel over the destination.
  pub(super) fn over(&mut self, x: i32, y: i32, src: &[u8]) {
    let Some(i) = self.index(x, y) else { return };
    self.over_at(i, [src[0], src[1], src[2], src[3]]);
  }
}

#[cfg(test)]
#[expect(
  clippy::cast_possible_truncation,
  clippy::cast_sign_loss,
  clippy::cast_precision_loss,
  reason = "sampling bounded test points across [0, 1]"
)]
mod tests {
  use super::{TRANSFER, linear_to_srgb_f, srgb_to_linear_f};

  #[test]
  fn transfer_tables_match_the_curves() {
    let t = &*TRANSFER;
    for i in 0..=100_000 {
      let x = i as f32 / 100_000.0;
      let exact = (linear_to_srgb_f(x) * 255.0).round() as u8;
      assert!(
        t.encode8(x).abs_diff(exact) <= 1,
        "encode {x}: {} vs {exact}",
        t.encode8(x)
      );
      assert!((t.decode(x) - srgb_to_linear_f(x)).abs() < 1.0 / 1024.0);
    }
    assert_eq!(t.encode8(f32::NAN), 0);
    assert_eq!(t.encode8(2.0), 255);
  }
}
