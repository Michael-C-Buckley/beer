//! Runtime colours: the foreground/background, the 256-entry palette, and the
//! selection/search/cursor accents. Seeded from config and mutated at runtime
//! by OSC colour escapes (4/104, 10/11, 17/19, and their resets).

use crate::config::{Colors as ColorConfig, SelectionMode};

/// An 8-bit-per-channel RGB colour.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Rgb(pub u8, pub u8, pub u8);

/// Where a `Color::Default` resolves to.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Plane {
  Fg,
  Bg,
}

/// The active colour scheme.
#[derive(Clone, Debug)]
pub struct Theme {
  pub fg:               Rgb,
  pub bg:               Rgb,
  /// Cursor body colour; `None` follows the cell under the cursor.
  pub cursor:           Option<Rgb>,
  selection_mode:       SelectionMode,
  selection_fg:         Option<Rgb>,
  selection_bg:         Option<Rgb>,
  pub match_bg:         Rgb,
  pub current_match_bg: Rgb,
  pub search_bar_bg:    Rgb,
  /// Tab-bar strip, and the labels of the tabs running in the background.
  pub tab_bg:           Rgb,
  pub tab_fg:           Rgb,
  /// Background and text of the tab whose terminal is on screen.
  pub tab_active_bg:    Rgb,
  pub tab_active_fg:    Rgb,
  /// Marker on a background tab that has produced unseen output.
  pub tab_unread:       Rgb,
  pub palette:          [Rgb; 256],
  pub bold_as_bright:   bool,
  /// Background opacity, 0 (transparent) - 255 (opaque).
  pub alpha:            u8,
  /// Configured defaults, restored by OSC reset escapes (110/111/104).
  default_fg:           Rgb,
  default_bg:           Rgb,
  default_palette:      [Rgb; 256],
}

impl Default for Theme {
  fn default() -> Self {
    let palette = default_palette();
    Self {
      fg: DEFAULT_FG,
      bg: DEFAULT_BG,
      cursor: None,
      selection_mode: SelectionMode::default(),
      selection_fg: None,
      selection_bg: None,
      match_bg: MATCH_BG,
      current_match_bg: CURRENT_MATCH_BG,
      search_bar_bg: SEARCH_BAR_BG,
      tab_bg: TAB_BG,
      tab_fg: TAB_FG,
      tab_active_bg: TAB_ACTIVE_BG,
      tab_active_fg: TAB_ACTIVE_FG,
      tab_unread: TAB_UNREAD,
      palette,
      bold_as_bright: true,
      alpha: 255,
      default_fg: DEFAULT_FG,
      default_bg: DEFAULT_BG,
      default_palette: palette,
    }
  }
}

#[expect(
  clippy::absolute_paths,
  clippy::cast_possible_truncation,
  clippy::cast_sign_loss,
  reason = "theme parsing and palette construction use bounded colour \
            protocol values"
)]
impl Theme {
  /// Build a theme from the `[colors]` config table, falling back to the
  /// built-in defaults for any unset entry.
  pub fn from_config(c: &ColorConfig) -> Self {
    let mut theme = Self::default();
    let set = |dst: &mut Rgb, spec: &Option<String>| {
      if let Some(rgb) = spec.as_deref().and_then(parse_color) {
        *dst = rgb;
      }
    };
    set(&mut theme.fg, &c.foreground);
    set(&mut theme.bg, &c.background);
    set(&mut theme.match_bg, &c.match_background);
    set(&mut theme.current_match_bg, &c.match_current_background);
    set(&mut theme.tab_bg, &c.tab_background);
    set(&mut theme.tab_fg, &c.tab_foreground);
    set(&mut theme.tab_active_bg, &c.tab_active_background);
    set(&mut theme.tab_active_fg, &c.tab_active_foreground);
    set(&mut theme.tab_unread, &c.tab_unread);
    theme.cursor = c.cursor.as_deref().and_then(parse_color);
    theme.selection_mode = c.selection_mode.unwrap_or_default();
    theme.selection_fg =
      c.selection_foreground.as_deref().and_then(parse_color);
    theme.selection_bg =
      c.selection_background.as_deref().and_then(parse_color);
    if let Some(regular) = &c.regular {
      apply_palette(&mut theme.palette, 0, regular);
    }
    if let Some(bright) = &c.bright {
      apply_palette(&mut theme.palette, 8, bright);
    }
    if let Some(a) = c.alpha {
      theme.alpha = (a.clamp(0.0, 1.0) * 255.0).round() as u8;
    }
    if let Some(b) = c.bold_as_bright {
      theme.bold_as_bright = b;
    }
    // Remember the resolved scheme so OSC resets return here, not to the
    // compiled-in defaults.
    theme.default_fg = theme.fg;
    theme.default_bg = theme.bg;
    theme.default_palette = theme.palette;
    theme
  }

  pub(crate) const fn selection_can_tint(&self) -> bool {
    self.selection_fg.is_some()
      || matches!(self.selection_mode, SelectionMode::Invert)
  }

  /// Resolve selection colors from the cell's displayed colors; explicit
  /// colors override each channel independently in either mode.
  pub(crate) fn selection_colors(&self, fg: Rgb, bg: Rgb) -> (Rgb, Rgb) {
    let (fg, bg) = match self.selection_mode {
      SelectionMode::Highlight => (fg, SELECTION_BG),
      SelectionMode::Invert => (bg, fg),
    };
    (
      self.selection_fg.unwrap_or(fg),
      self.selection_bg.unwrap_or(bg),
    )
  }

  // OSC queries report the accent colors, not the colors of any given cell.
  // Preedit also uses the background accent independently of selection mode.
  pub(crate) fn selection_color(&self, plane: Plane) -> Rgb {
    match plane {
      Plane::Fg => self.selection_fg.unwrap_or(self.fg),
      Plane::Bg => self.selection_bg.unwrap_or(SELECTION_BG),
    }
  }

  pub(crate) const fn set_selection_color(&mut self, plane: Plane, rgb: Rgb) {
    match plane {
      Plane::Fg => self.selection_fg = Some(rgb),
      Plane::Bg => self.selection_bg = Some(rgb),
    }
  }

  /// Resolve a cell colour to RGB on the given plane, applying bold-as-bright
  /// to the low 8 palette indices.
  pub const fn resolve(
    &self,
    color: crate::grid::Color,
    plane: Plane,
    bold: bool,
  ) -> Rgb {
    use crate::grid::Color;
    match color {
      Color::Default => {
        match plane {
          Plane::Fg => self.fg,
          Plane::Bg => self.bg,
        }
      },
      Color::Indexed(i) => {
        let idx = if bold && self.bold_as_bright && i < 8 {
          i + 8
        } else {
          i
        };
        self.palette[idx as usize]
      },
      Color::Rgb(r, g, b) => Rgb(r, g, b),
    }
  }

  pub const fn set_palette(&mut self, index: u8, rgb: Rgb) {
    self.palette[index as usize] = rgb;
  }

  /// Reset palette entry `index` to its configured value.
  pub const fn reset_palette_index(&mut self, index: u8) {
    self.palette[index as usize] = self.default_palette[index as usize];
  }

  /// Reset the whole palette to its configured values.
  pub const fn reset_palette(&mut self) {
    self.palette = self.default_palette;
  }

  pub const fn reset_fg(&mut self) {
    self.fg = self.default_fg;
  }

  pub const fn reset_bg(&mut self) {
    self.bg = self.default_bg;
  }

  /// A copy with foreground and background swapped, for the visual bell flash.
  pub fn inverted(&self) -> Self {
    let mut t = self.clone();
    std::mem::swap(&mut t.fg, &mut t.bg);
    t
  }
}

/// Foreground/background used for `Color::Default`.
const DEFAULT_FG: Rgb = Rgb(0xC5, 0xC8, 0xC6);
const DEFAULT_BG: Rgb = Rgb(0x18, 0x18, 0x18);
const SELECTION_BG: Rgb = Rgb(0x44, 0x47, 0x5A);
const MATCH_BG: Rgb = Rgb(0x5A, 0x51, 0x2A);
const CURRENT_MATCH_BG: Rgb = Rgb(0xB8, 0x8A, 0x2A);
const SEARCH_BAR_BG: Rgb = Rgb(0x30, 0x30, 0x40);
const TAB_BG: Rgb = Rgb(0x1C, 0x1C, 0x1C);
const TAB_FG: Rgb = Rgb(0xB0, 0xB0, 0xB0);
const TAB_ACTIVE_BG: Rgb = Rgb(0x76, 0x82, 0x98);
const TAB_ACTIVE_FG: Rgb = Rgb(0xFF, 0xFF, 0xFF);
const TAB_UNREAD: Rgb = Rgb(0xFA, 0xBD, 0x2F);

/// Overwrite palette entries `[base, base+specs.len())` from hex specs.
fn apply_palette(palette: &mut [Rgb; 256], base: usize, specs: &[String]) {
  for (i, spec) in specs.iter().take(8).enumerate() {
    if let Some(rgb) = parse_color(spec) {
      palette[base + i] = rgb;
    }
  }
}

/// The xterm 256-colour palette: 16 base, a 6×6×6 cube, then 24 greys.
#[expect(
  clippy::absolute_paths,
  clippy::cast_possible_truncation,
  reason = "the xterm palette indices and channel values are explicitly \
            bounded"
)]
fn default_palette() -> [Rgb; 256] {
  const BASE: [Rgb; 16] = [
    Rgb(0x00, 0x00, 0x00),
    Rgb(0xCD, 0x00, 0x00),
    Rgb(0x00, 0xCD, 0x00),
    Rgb(0xCD, 0xCD, 0x00),
    Rgb(0x00, 0x00, 0xEE),
    Rgb(0xCD, 0x00, 0xCD),
    Rgb(0x00, 0xCD, 0xCD),
    Rgb(0xE5, 0xE5, 0xE5),
    Rgb(0x7F, 0x7F, 0x7F),
    Rgb(0xFF, 0x00, 0x00),
    Rgb(0x00, 0xFF, 0x00),
    Rgb(0xFF, 0xFF, 0x00),
    Rgb(0x5C, 0x5C, 0xFF),
    Rgb(0xFF, 0x00, 0xFF),
    Rgb(0x00, 0xFF, 0xFF),
    Rgb(0xFF, 0xFF, 0xFF),
  ];
  let cube = |step: u8| -> u8 { if step == 0 { 0 } else { 55 + 40 * step } };
  std::array::from_fn(|i| {
    match i {
      0..=15 => BASE[i],
      16..=231 => {
        let i = i as u8 - 16;
        Rgb(cube(i / 36), cube((i / 6) % 6), cube(i % 6))
      },
      _ => {
        let v = 8 + 10 * (i as u8 - 232);
        Rgb(v, v, v)
      },
    }
  })
}

/// Parse an X11 colour spec: `rgb:rr/gg/bb` (1-4 hex digits per channel) or
/// `#rrggbb`.
#[expect(
  clippy::cast_possible_truncation,
  reason = "parsed colour channels are normalized into the u8 range"
)]
pub fn parse_color(spec: &str) -> Option<Rgb> {
  if let Some(rest) = spec.strip_prefix("rgb:") {
    let mut it = rest.split('/');
    // More than 4 digits would overflow the scaling below.
    let chan = |s: &str| -> Option<u8> {
      if !(1..=4).contains(&s.len()) || !is_hex(s) {
        return None;
      }
      let v = u32::from_str_radix(s, 16).ok()?;
      let max = (1u32 << (4 * s.len() as u32)) - 1;
      Some((v * 255 / max) as u8)
    };
    let rgb = Rgb(chan(it.next()?)?, chan(it.next()?)?, chan(it.next()?)?);
    return it.next().is_none().then_some(rgb);
  }
  let hex = spec.strip_prefix('#')?;
  if hex.len() == 6 && is_hex(hex) {
    let byte = |i: usize| u8::from_str_radix(&hex[i..i + 2], 16).ok();
    return Some(Rgb(byte(0)?, byte(2)?, byte(4)?));
  }
  None
}

fn is_hex(s: &str) -> bool {
  s.bytes().all(|b| b.is_ascii_hexdigit())
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn parses_color_forms() {
    assert_eq!(parse_color("#ff0080"), Some(Rgb(255, 0, 128)));
    assert_eq!(parse_color("rgb:ff/00/80"), Some(Rgb(255, 0, 128)));
    assert_eq!(parse_color("rgb:ffff/0000/8080"), Some(Rgb(255, 0, 128)));
    assert_eq!(parse_color("nope"), None);
  }

  #[test]
  fn rejects_malformed_channels() {
    // Used to divide by zero.
    assert_eq!(parse_color("rgb:ffffffff/0/0"), None);
    assert_eq!(parse_color("rgb:fffffff/0/0"), None);
    assert_eq!(parse_color("rgb:/0/0"), None);
    assert_eq!(parse_color("rgb:+f/0/0"), None);
    assert_eq!(parse_color("rgb:f/0/0/0"), None);
    assert_eq!(parse_color("rgb:f/0/0"), Some(Rgb(255, 0, 0)));
    assert_eq!(parse_color("#aé123"), None);
  }

  #[test]
  fn palette_cube_and_grey() {
    let p = default_palette();
    assert_eq!(p[16], Rgb(0, 0, 0));
    assert_eq!(p[231], Rgb(255, 255, 255));
    assert_eq!(p[232], Rgb(8, 8, 8));
  }

  #[test]
  fn config_overrides_and_resets() {
    let cfg = ColorConfig {
      background: Some("#000000".to_string()),
      regular: Some(vec!["#111111".to_string()]),
      ..ColorConfig::default()
    };
    let mut theme = Theme::from_config(&cfg);
    assert_eq!(theme.bg, Rgb(0, 0, 0));
    assert_eq!(theme.palette[0], Rgb(0x11, 0x11, 0x11));
    // OSC reset returns to the configured value, not the compiled default.
    theme.set_palette(0, Rgb(9, 9, 9));
    theme.reset_palette_index(0);
    assert_eq!(theme.palette[0], Rgb(0x11, 0x11, 0x11));
  }
}
