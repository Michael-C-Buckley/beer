//! Tab-bar geometry and drawing.

use super::{Canvas, Renderer, blend_rgb};
use crate::{
  config::{TabLayout, TabPosition, TabStyle},
  font::Style,
  theme::{Rgb, Theme},
};

/// One tab as the bar draws it.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct TabLabel {
  pub text:   String,
  /// Output arrived while the tab was in the background.
  pub unread: bool,
  /// Activity marker colour, drawn while the tab has no unread output.
  pub marker: Option<Rgb>,
}

impl TabLabel {
  /// The colour of the indicator before the label, if one is drawn.
  pub fn indicator(&self, unread: Rgb) -> Option<Rgb> {
    self.unread.then_some(unread).or(self.marker)
  }
}

/// Physical-pixel geometry of one window's tab bar, shared by drawing and hit
/// testing.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct BarLayout {
  pub pos:              TabPosition,
  pub style:            TabStyle,
  pub layout:           TabLayout,
  /// The whole strip as `(x, y, width, height)`.
  pub rect:             (i32, i32, u32, u32),
  pub tabs:             usize,
  /// Inset from the strip's edges to the tabs.
  pub margin:           u32,
  /// Gap between neighboring tabs.
  pub padding:          u32,
  /// Inset from a tab's edge to its label.
  pub label_padding:    u32,
  /// Corner rounding for [`TabStyle::Rounded`].
  pub radius:           u32,
  /// Tab length along the bar under [`TabLayout::Floating`].
  pub tab_len:          u32,
  pub unread_indicator: String,
}

impl BarLayout {
  /// Rect of tab `i`, or `None` when the strip is too small to place it.
  #[expect(
    clippy::cast_possible_wrap,
    clippy::cast_possible_truncation,
    reason = "bar geometry is bounded by the compositor surface, and a window \
              never holds anywhere near u32::MAX tabs"
  )]
  pub const fn tab_rect(&self, i: usize) -> Option<(i32, i32, u32, u32)> {
    if i >= self.tabs {
      return None;
    }
    let (rx, ry, rw, rh) = self.rect;
    let vertical = self.pos.vertical();
    let (span, breadth) = if vertical { (rh, rw) } else { (rw, rh) };
    let inset = self.margin * 2;
    if span <= inset || breadth <= inset {
      return None;
    }
    let (avail, breadth) = (span - inset, breadth - inset);
    let gaps = self.padding * (self.tabs as u32 - 1);
    let len = match self.layout {
      TabLayout::Fill => avail.saturating_sub(gaps) / self.tabs as u32,
      TabLayout::Floating => self.tab_len,
    };
    if len == 0 {
      return None;
    }
    let off = self.margin + i as u32 * (len + self.padding);
    if off + len > span - self.margin {
      return None;
    }
    Some(if vertical {
      (rx + self.margin as i32, ry + off as i32, breadth, len)
    } else {
      (rx + off as i32, ry + self.margin as i32, len, breadth)
    })
  }

  /// The tab at a physical-pixel point, if any.
  pub fn hit(&self, x: f64, y: f64) -> Option<usize> {
    (0..self.tabs).find(|&i| {
      self.tab_rect(i).is_some_and(|(tx, ty, tw, th)| {
        x >= f64::from(tx)
          && x < f64::from(tx) + f64::from(tw)
          && y >= f64::from(ty)
          && y < f64::from(ty) + f64::from(th)
      })
    })
  }
}

#[expect(
  clippy::cast_possible_wrap,
  clippy::cast_sign_loss,
  reason = "bar geometry and cell metrics are bounded by the compositor \
            surface"
)]
impl Renderer {
  /// Draw the tab bar into the strip `layout` describes, highlighting `active`.
  pub fn render_tab_bar(
    &mut self,
    pixels: &mut [u8],
    dims: (usize, usize),
    theme: &Theme,
    layout: &BarLayout,
    labels: &[TabLabel],
    active: usize,
  ) {
    let (width, height) = dims;
    let mut canvas = Canvas {
      pixels,
      width,
      height,
      blend: self.blend_for(theme),
    };
    let m = self.fonts.metrics();
    let (bx, by, bw, bh) = layout.rect;
    canvas.fill_rect(bx, by, bw, bh, theme.tab_bg);
    let style = Style {
      bold:   false,
      italic: false,
    };
    for (i, label) in labels.iter().enumerate() {
      let Some((tx, ty, tw, th)) = layout.tab_rect(i) else {
        continue;
      };
      let is_active = i == active;
      let fg = if is_active {
        theme.tab_active_fg
      } else {
        theme.tab_fg
      };
      match layout.style {
        TabStyle::Underline => {
          if is_active {
            let t = (m.stroke * 2).max(2);
            let (rx, ry, rw, rh) = match layout.pos {
              TabPosition::Top => (tx, ty + th as i32 - t as i32, tw, t),
              TabPosition::Bottom => (tx, ty, tw, t),
              TabPosition::Left => (tx + tw as i32 - t as i32, ty, t, th),
              TabPosition::Right => (tx, ty, t, th),
            };
            canvas.fill_rect(rx, ry, rw, rh, theme.tab_active_bg);
          }
        },
        style => {
          let bg = if is_active {
            theme.tab_active_bg
          } else if layout.layout == TabLayout::Floating {
            blend_rgb(theme.tab_bg, theme.tab_active_bg)
          } else {
            theme.tab_bg
          };
          if is_active || layout.layout == TabLayout::Floating {
            let r = match style {
              TabStyle::Pill => tw.min(th) / 2,
              TabStyle::Rounded => layout.radius,
              _ => 0,
            };
            canvas.fill_round_rect(tx, ty, tw, th, r, bg);
          }
        },
      }

      let pad = layout.label_padding as i32;
      let baseline = ty + (th as i32 - m.height as i32) / 2;
      let mut x = tx + pad;
      let right = tx + tw as i32 - pad;
      let mut room = ((right - x).max(0) as u32 / m.width.max(1)) as usize;
      if let Some(marker) = label.indicator(theme.tab_unread)
        && !layout.unread_indicator.is_empty()
        && room > 1
      {
        for c in layout.unread_indicator.chars() {
          if x + m.width as i32 > right {
            break;
          }
          self.draw_glyph(&mut canvas, c, style, x, baseline, marker, true);
          x += m.width as i32;
        }
        x += m.width as i32 / 2;
        room = ((right - x).max(0) as u32 / m.width.max(1)) as usize;
      }
      let len = label.text.chars().count();
      for (n, c) in label.text.chars().take(room).enumerate() {
        if x + m.width as i32 > right {
          break;
        }
        let c = if n + 1 == room && len > room {
          '…'
        } else {
          c
        };
        if c != ' ' {
          self.draw_glyph(&mut canvas, c, style, x, baseline, fg, true);
        }
        x += m.width as i32;
      }
    }
  }
}
