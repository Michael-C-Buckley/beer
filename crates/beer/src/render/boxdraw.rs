//! Procedural box drawing, block elements, braille, Powerline and legacy
//! computing glyphs, translated from kitty 0.51's `decorations.c` so each one
//! renders into the same coverage mask kitty produces for a cell of the same
//! size, DPI and line scale.

use std::{f64::consts::PI, mem};

const SUPERSAMPLE: u32 = 4;
const HOLE_FACTOR: u32 = 8;

const LEFT: u32 = 1;
const TOP: u32 = 2;
const RIGHT: u32 = 4;
const BOTTOM: u32 = 8;
const TOP_LEFT: u32 = LEFT | TOP;
const TOP_RIGHT: u32 = TOP | RIGHT;
const BOTTOM_LEFT: u32 = BOTTOM | LEFT;
const BOTTOM_RIGHT: u32 = BOTTOM | RIGHT;

const THIN: u32 = 1;
const FAT: u32 = 3;

/// Whether kitty draws `glyph` itself instead of taking it from a font.
pub(super) fn is_box_char(glyph: char) -> bool {
  matches!(
    u32::from(glyph),
    0x2500..=0x259F
      | 0x25D6..=0x25D7
      | 0x25CB
      | 0x25C9
      | 0x25CF
      | 0x25DC..=0x25E5
      | 0x2800..=0x28FF
      | 0xE0B0..=0xE0BF
      | 0xE0D6..=0xE0D7
      | 0xEE00..=0xEE0B
      | 0x1FB00..=0x1FBAE
      | 0x1FBCE..=0x1FBEF
      | 0x1CD00..=0x1CDE5
      | 0x1CC1B..=0x1CC3F
      | 0x1CE16..=0x1CE19
      | 0x1CE51..=0x1CEAF
      | 0xF5D0..=0xF60D
  )
}

/// Render `glyph` into a `width`×`height` coverage mask the way kitty does at
/// `dpi` with line thickness multiplied by `scale`, or `None` when kitty has
/// no drawing for it.
pub(super) fn render_box_char(
  glyph: char,
  width: u32,
  height: u32,
  dpi: (f64, f64),
  scale: f64,
) -> Option<Vec<u8>> {
  if width == 0 || height == 0 {
    return None;
  }
  let mut sheet = Sheet::new(width, height, 1, dpi, scale)?;
  let code = u32::from(glyph);
  match code {
    0x2500..=0x257F => draw_box_lines(&mut sheet, code)?,
    0x2580..=0x259F => draw_blocks(&mut sheet, code)?,
    0x2800..=0x28FF => sheet.braille(code - 0x2800),
    0xE0B0..=0xE0BF | 0xE0D6..=0xE0D7 | 0x25D6..=0x25D7 | 0x25E2..=0x25E5 => {
      draw_powerline(&mut sheet, code)?;
    },
    0x25C9 | 0x25CB | 0x25CF | 0x25DC..=0x25E1 | 0xEE00..=0xEE0B => {
      draw_circles(&mut sheet, code)?;
    },
    0xF5D0..=0xF60D => draw_branches(&mut sheet, code)?,
    0x1FB00..=0x1FB3B => draw_sextants(&mut sheet, code),
    0x1FB3C..=0x1FB6F | 0x1FB9A..=0x1FB9B => draw_mosaics(&mut sheet, code)?,
    0x1FB70..=0x1FB8B => draw_eighths(&mut sheet, code)?,
    0x1FB8C..=0x1FB99 | 0x1FB9C..=0x1FB9F => draw_shades(&mut sheet, code)?,
    0x1FBA0..=0x1FBAE => draw_mid_lines(&mut sheet, code)?,
    0x1FBCE..=0x1FBEF => draw_legacy_extras(&mut sheet, code)?,
    0x1CD00..=0x1CDE5 => sheet.octant(usize::try_from(code - 0x1CD00).ok()?),
    0x1CC1B..=0x1CC3F | 0x1CE16..=0x1CE19 | 0x1CE51..=0x1CEAF => {
      draw_supplement(&mut sheet, code)?;
    },
    _ => return None,
  }
  Some(sheet.mask)
}

/// Kitty's `scaled_cell_dimensions` for an `OSC 66` block of integer scale
/// `scale` and fraction `numerator`/`denominator`. Returns the cell size box
/// glyphs render at and the factor their line thickness scales by. Kitty
/// computes it in `f32` and never lets the scaled cell drop below 4 pixels
/// wide.
pub(super) fn scaled_cell(
  width: u32,
  height: u32,
  scale: u8,
  numerator: u8,
  denominator: u8,
) -> (u32, u32, f32) {
  let narrow = |value: u32| u16::try_from(value).map_or(f32::MAX, f32::from);
  let mut effective = f32::from(scale.max(1));
  if numerator > 0 && denominator > 0 && numerator < denominator {
    effective *= f32::from(numerator) / f32::from(denominator);
  }
  let floor = narrow(width).min(4.0) / narrow(width);
  let frac = if effective > floor { effective } else { floor };
  let grow = |value: u32| trunc_u32(f64::from((frac * narrow(value)).ceil()));
  (grow(width), grow(height), frac)
}

fn draw_box_lines(sheet: &mut Sheet, code: u32) -> Option<()> {
  match code {
    0x2500 => sheet.hline(THIN),
    0x2501 => sheet.hline(FAT),
    0x2502 => sheet.vline(THIN),
    0x2503 => sheet.vline(FAT),
    0x2504 => sheet.hholes(THIN, 2),
    0x2505 => sheet.hholes(FAT, 2),
    0x2506 => sheet.vholes(THIN, 2),
    0x2507 => sheet.vholes(FAT, 2),
    0x2508 => sheet.hholes(THIN, 3),
    0x2509 => sheet.hholes(FAT, 3),
    0x250A => sheet.vholes(THIN, 3),
    0x250B => sheet.vholes(FAT, 3),
    0x250C..=0x251B => {
      let offset = code - 0x250C;
      let corner = [BOTTOM_RIGHT, BOTTOM_LEFT, TOP_RIGHT, TOP_LEFT];
      let levels = [(THIN, THIN), (FAT, THIN), (THIN, FAT), (FAT, FAT)];
      let (hlevel, vlevel) = levels[usize::try_from(offset % 4).ok()?];
      sheet.corner(hlevel, vlevel, corner[usize::try_from(offset / 4).ok()?]);
    },
    0x251C..=0x2523 => {
      sheet.vert_t(0x251C, usize::try_from(code - 0x251C).ok()?);
    },
    0x2524..=0x252B => {
      sheet.vert_t(0x2524, usize::try_from(code - 0x2524).ok()?);
    },
    0x252C..=0x2533 => {
      sheet.horz_t(0x252C, usize::try_from(code - 0x252C).ok()?);
    },
    0x2534..=0x253B => {
      sheet.horz_t(0x2534, usize::try_from(code - 0x2534).ok()?);
    },
    0x253C..=0x254B => sheet.cross(usize::try_from(code - 0x253C).ok()?),
    0x254C => sheet.hholes(THIN, 1),
    0x254D => sheet.hholes(FAT, 1),
    0x254E => sheet.vholes(THIN, 1),
    0x254F => sheet.vholes(FAT, 1),
    0x2550..=0x256C => draw_double_lines(sheet, code),
    0x256D => sheet.rounded_corner(THIN, TOP_LEFT),
    0x256E => sheet.rounded_corner(THIN, TOP_RIGHT),
    0x256F => sheet.rounded_corner(THIN, BOTTOM_RIGHT),
    0x2570 => sheet.rounded_corner(THIN, BOTTOM_LEFT),
    0x2571 => sheet.supersampled(|fine| fine.cross_line(THIN, false)),
    0x2572 => sheet.supersampled(|fine| fine.cross_line(THIN, true)),
    0x2573 => {
      sheet.supersampled(|fine| {
        fine.cross_line(THIN, false);
        fine.cross_line(THIN, true);
      });
    },
    0x2574 => sheet.half_hline(THIN, false, 0),
    0x2575 => sheet.half_vline(THIN, false, 0),
    0x2576 => sheet.half_hline(THIN, true, 0),
    0x2577 => sheet.half_vline(THIN, true, 0),
    0x2578 => sheet.half_hline(FAT, false, 0),
    0x2579 => sheet.half_vline(FAT, false, 0),
    0x257A => sheet.half_hline(FAT, true, 0),
    0x257B => sheet.half_vline(FAT, true, 0),
    0x257C => {
      sheet.half_hline(THIN, false, 0);
      sheet.half_hline(FAT, true, 0);
    },
    0x257D => {
      sheet.half_vline(THIN, false, 0);
      sheet.half_vline(FAT, true, 0);
    },
    0x257E => {
      sheet.half_hline(FAT, false, 0);
      sheet.half_hline(THIN, true, 0);
    },
    0x257F => {
      sheet.half_vline(FAT, false, 0);
      sheet.half_vline(THIN, true, 0);
    },
    _ => return None,
  }
  Some(())
}

fn draw_double_lines(sheet: &mut Sheet, code: u32) {
  match code {
    0x2550 => {
      sheet.dhline(THIN, TOP | BOTTOM);
    },
    0x2551 => {
      sheet.dvline(THIN, LEFT | RIGHT);
    },
    0x2552 => sheet.dvcorner(THIN, TOP_LEFT),
    0x2553 => sheet.dhcorner(THIN, TOP_LEFT),
    0x2554 => sheet.dcorner(THIN, TOP_LEFT),
    0x2555 => sheet.dvcorner(THIN, TOP_RIGHT),
    0x2556 => sheet.dhcorner(THIN, TOP_RIGHT),
    0x2557 => sheet.dcorner(THIN, TOP_RIGHT),
    0x2558 => sheet.dvcorner(THIN, BOTTOM_LEFT),
    0x2559 => sheet.dhcorner(THIN, BOTTOM_LEFT),
    0x255A => sheet.dcorner(THIN, BOTTOM_LEFT),
    0x255B => sheet.dvcorner(THIN, BOTTOM_RIGHT),
    0x255C => sheet.dhcorner(THIN, BOTTOM_RIGHT),
    0x255D => sheet.dcorner(THIN, BOTTOM_RIGHT),
    0x255E => {
      sheet.vline(THIN);
      sheet.half_dhline(THIN, true, TOP | BOTTOM);
    },
    0x255F => sheet.dpip(THIN, RIGHT),
    0x2560 => {
      sheet.inner_corner(THIN, TOP_RIGHT);
      sheet.inner_corner(THIN, BOTTOM_RIGHT);
      sheet.dvline(THIN, LEFT);
    },
    0x2561 => {
      sheet.vline(THIN);
      sheet.half_dhline(THIN, false, TOP | BOTTOM);
    },
    0x2562 => sheet.dpip(THIN, LEFT),
    0x2563 => {
      sheet.inner_corner(THIN, TOP_LEFT);
      sheet.inner_corner(THIN, BOTTOM_LEFT);
      sheet.dvline(THIN, RIGHT);
    },
    0x2564 => sheet.dpip(THIN, BOTTOM),
    0x2565 => {
      sheet.hline(THIN);
      sheet.half_dvline(THIN, true, LEFT | RIGHT);
    },
    0x2566 => {
      sheet.inner_corner(THIN, BOTTOM_LEFT);
      sheet.inner_corner(THIN, BOTTOM_RIGHT);
      sheet.dhline(THIN, TOP);
    },
    0x2567 => sheet.dpip(THIN, TOP),
    0x2568 => {
      sheet.hline(THIN);
      sheet.half_dvline(THIN, false, LEFT | RIGHT);
    },
    0x2569 => {
      sheet.inner_corner(THIN, TOP_LEFT);
      sheet.inner_corner(THIN, TOP_RIGHT);
      sheet.dhline(THIN, BOTTOM);
    },
    0x256A => {
      sheet.vline(THIN);
      sheet.dhline(THIN, TOP | BOTTOM);
    },
    0x256B => {
      sheet.hline(THIN);
      sheet.dvline(THIN, LEFT | RIGHT);
    },
    _ => {
      for corner in [TOP_LEFT, TOP_RIGHT, BOTTOM_LEFT, BOTTOM_RIGHT] {
        sheet.inner_corner(THIN, corner);
      }
    },
  }
}

fn draw_blocks(sheet: &mut Sheet, code: u32) -> Option<()> {
  match code {
    0x2580 => sheet.eight_block(true, &[0, 1, 2, 3]),
    0x2581..=0x2587 => {
      let count = code - 0x2580;
      for bar in 8 - count..8 {
        sheet.eight_bar(bar, true);
      }
    },
    0x2588 => sheet.mask.fill(255),
    0x2589..=0x258F => {
      let count = 0x2590 - code;
      for bar in 0..count {
        sheet.eight_bar(bar, false);
      }
    },
    0x2590 => sheet.eight_block(false, &[4, 5, 6, 7]),
    0x2591 => {
      sheet.shade(Shade {
        light: true,
        ..Shade::default()
      });
    },
    0x2592 => sheet.shade(Shade::default()),
    0x2593 => {
      sheet.shade(Shade {
        light: true,
        invert: true,
        ..Shade::default()
      });
    },
    0x2594 => sheet.eight_bar(0, true),
    0x2595 => sheet.eight_bar(7, false),
    0x2596 => sheet.quad(BOTTOM_LEFT),
    0x2597 => sheet.quad(BOTTOM_RIGHT),
    0x2598 => sheet.quad(TOP_LEFT),
    0x2599 => sheet.quads(&[TOP_LEFT, BOTTOM_LEFT, BOTTOM_RIGHT]),
    0x259A => sheet.quads(&[TOP_LEFT, BOTTOM_RIGHT]),
    0x259B => sheet.quads(&[TOP_LEFT, TOP_RIGHT, BOTTOM_LEFT]),
    0x259C => sheet.quads(&[TOP_LEFT, TOP_RIGHT, BOTTOM_RIGHT]),
    0x259D => sheet.quad(TOP_RIGHT),
    0x259E => sheet.quads(&[TOP_RIGHT, BOTTOM_LEFT]),
    0x259F => sheet.quads(&[TOP_RIGHT, BOTTOM_LEFT, BOTTOM_RIGHT]),
    _ => return None,
  }
  Some(())
}

fn draw_powerline(sheet: &mut Sheet, code: u32) -> Option<()> {
  match code {
    0xE0B0 => sheet.supersampled(|fine| fine.triangle(true, false)),
    0xE0B1 => {
      sheet.supersampled(|fine| {
        fine.half_cross_line(THIN, TOP_LEFT);
        fine.half_cross_line(THIN, BOTTOM_LEFT);
      });
    },
    0xE0B2 => sheet.supersampled(|fine| fine.triangle(false, false)),
    0xE0B3 => {
      sheet.supersampled(|fine| {
        fine.half_cross_line(THIN, TOP_RIGHT);
        fine.half_cross_line(THIN, BOTTOM_RIGHT);
      });
    },
    0xE0B4 | 0x25D7 => sheet.supersampled(|fine| fine.filled_d(true)),
    0xE0B5 => sheet.rounded_separator(THIN, true),
    0xE0B6 | 0x25D6 => sheet.supersampled(|fine| fine.filled_d(false)),
    0xE0B7 => sheet.rounded_separator(THIN, false),
    0xE0B9 | 0xE0BF => sheet.supersampled(|fine| fine.cross_line(THIN, true)),
    0xE0BB | 0xE0BD => sheet.supersampled(|fine| fine.cross_line(THIN, false)),
    0xE0B8 | 0x25E3 => {
      sheet.supersampled(|fine| fine.corner_triangle(BOTTOM_LEFT));
    },
    0xE0BA | 0x25E2 => {
      sheet.supersampled(|fine| fine.corner_triangle(BOTTOM_RIGHT));
    },
    0xE0BC | 0x25E4 => {
      sheet.supersampled(|fine| fine.corner_triangle(TOP_LEFT));
    },
    0xE0BE | 0x25E5 => {
      sheet.supersampled(|fine| fine.corner_triangle(TOP_RIGHT));
    },
    0xE0D6 => sheet.supersampled(|fine| fine.triangle(false, true)),
    0xE0D7 => sheet.supersampled(|fine| fine.triangle(true, true)),
    _ => return None,
  }
  Some(())
}

fn draw_circles(sheet: &mut Sheet, code: u32) -> Option<()> {
  match code {
    0xEE00 => sheet.progress_bar(LEFT, false),
    0xEE01 => sheet.progress_bar(0, false),
    0xEE02 => sheet.progress_bar(RIGHT, false),
    0xEE03 => sheet.progress_bar(LEFT, true),
    0xEE04 => sheet.progress_bar(0, true),
    0xEE05 => sheet.progress_bar(RIGHT, true),
    0xEE06 => sheet.spinner(THIN, 235.0, 305.0),
    0xEE07 => sheet.spinner(THIN, 270.0, 390.0),
    0xEE08 => sheet.spinner(THIN, 315.0, 470.0),
    0xEE09 => sheet.spinner(THIN, 360.0, 540.0),
    0xEE0A => sheet.spinner(THIN, 80.0, 220.0),
    0xEE0B => sheet.spinner(THIN, 170.0, 270.0),
    0x25CB => sheet.spinner(0, 0.0, 360.0),
    0x25DC => sheet.spinner(THIN, 180.0, 270.0),
    0x25DD => sheet.spinner(THIN, 270.0, 360.0),
    0x25DE => sheet.spinner(THIN, 360.0, 450.0),
    0x25DF => sheet.spinner(THIN, 450.0, 540.0),
    0x25E0 => sheet.spinner(THIN, 180.0, 360.0),
    0x25E1 => sheet.spinner(THIN, 0.0, 180.0),
    0x25CF => sheet.supersampled(|fine| fine.fill_circle(1.0, 0.0, false)),
    0x25C9 => sheet.supersampled(Sheet::draw_fish_eye),
    _ => return None,
  }
  Some(())
}

fn draw_branches(sheet: &mut Sheet, code: u32) -> Option<()> {
  const STRAIGHT_V: u8 = 1;
  const STRAIGHT_H: u8 = 2;
  const ROUNDED: [(u8, &[u32]); 20] = [
    (STRAIGHT_V, &[BOTTOM_LEFT]),
    (STRAIGHT_V, &[TOP_LEFT]),
    (0, &[BOTTOM_LEFT, TOP_LEFT]),
    (STRAIGHT_V, &[BOTTOM_RIGHT]),
    (STRAIGHT_V, &[TOP_RIGHT]),
    (0, &[TOP_RIGHT, BOTTOM_RIGHT]),
    (STRAIGHT_H, &[TOP_RIGHT]),
    (STRAIGHT_H, &[TOP_LEFT]),
    (0, &[TOP_LEFT, TOP_RIGHT]),
    (STRAIGHT_H, &[BOTTOM_RIGHT]),
    (STRAIGHT_H, &[BOTTOM_LEFT]),
    (0, &[BOTTOM_LEFT, BOTTOM_RIGHT]),
    (STRAIGHT_V, &[BOTTOM_LEFT, BOTTOM_RIGHT]),
    (STRAIGHT_V, &[TOP_LEFT, TOP_RIGHT]),
    (STRAIGHT_H, &[TOP_RIGHT, BOTTOM_RIGHT]),
    (STRAIGHT_H, &[BOTTOM_LEFT, TOP_LEFT]),
    (STRAIGHT_V, &[TOP_LEFT, BOTTOM_RIGHT]),
    (STRAIGHT_V, &[TOP_RIGHT, BOTTOM_LEFT]),
    (STRAIGHT_H, &[TOP_LEFT, BOTTOM_RIGHT]),
    (STRAIGHT_H, &[TOP_RIGHT, BOTTOM_LEFT]),
  ];
  const COMMITS: [u32; 16] = [
    0,
    RIGHT,
    LEFT,
    LEFT | RIGHT,
    BOTTOM,
    TOP,
    BOTTOM | TOP,
    RIGHT | BOTTOM,
    LEFT | BOTTOM,
    RIGHT | TOP,
    LEFT | TOP,
    TOP | BOTTOM | RIGHT,
    TOP | BOTTOM | LEFT,
    LEFT | RIGHT | BOTTOM,
    LEFT | RIGHT | TOP,
    LEFT | RIGHT | TOP | BOTTOM,
  ];
  match code {
    0xF5D0 => sheet.hline(THIN),
    0xF5D1 => sheet.vline(THIN),
    0xF5D2 => sheet.fading_hline(THIN, 4, RIGHT),
    0xF5D3 => sheet.fading_hline(THIN, 4, LEFT),
    0xF5D4 => sheet.fading_vline(THIN, 5, BOTTOM),
    0xF5D5 => sheet.fading_vline(THIN, 5, TOP),
    0xF5D6 => sheet.rounded_corner(THIN, TOP_LEFT),
    0xF5D7 => sheet.rounded_corner(THIN, TOP_RIGHT),
    0xF5D8 => sheet.rounded_corner(THIN, BOTTOM_LEFT),
    0xF5D9 => sheet.rounded_corner(THIN, BOTTOM_RIGHT),
    0xF5DA..=0xF5ED => {
      let (straight, corners) = ROUNDED[usize::try_from(code - 0xF5DA).ok()?];
      match straight {
        STRAIGHT_V => sheet.vline(THIN),
        STRAIGHT_H => sheet.hline(THIN),
        _ => {},
      }
      for &corner in corners {
        sheet.rounded_corner(THIN, corner);
      }
    },
    0xF5EE..=0xF60D => {
      let offset = code - 0xF5EE;
      let lines = COMMITS[usize::try_from(offset / 2).ok()?];
      let solid = offset.is_multiple_of(2);
      sheet.supersampled(|fine| fine.commit(lines, solid));
    },
    _ => return None,
  }
  Some(())
}

fn draw_sextants(sheet: &mut Sheet, code: u32) {
  let skipped = match code {
    0x1FB00..=0x1FB13 => 1,
    0x1FB14..=0x1FB27 => 2,
    _ => 3,
  };
  sheet.sextant(code - 0x1FB00 + skipped);
}

fn draw_mosaics(sheet: &mut Sheet, code: u32) -> Option<()> {
  const THIRD: f64 = 1.0 / 3.0;
  const TWO_THIRDS: f64 = 2.0 / 3.0;
  const WEDGES: [(f64, f64, f64, f64); 22] = [
    (0.0, TWO_THIRDS, 0.5, 1.0),
    (0.0, TWO_THIRDS, 1.0, 1.0),
    (0.0, THIRD, 0.5, 1.0),
    (0.0, THIRD, 1.0, 1.0),
    (0.0, 0.0, 0.5, 1.0),
    (0.0, THIRD, 0.5, 0.0),
    (0.0, THIRD, 1.0, 0.0),
    (0.0, TWO_THIRDS, 0.5, 0.0),
    (0.0, TWO_THIRDS, 1.0, 0.0),
    (0.0, 1.0, 0.5, 0.0),
    (0.0, TWO_THIRDS, 1.0, THIRD),
    (0.5, 1.0, 1.0, TWO_THIRDS),
    (0.0, 1.0, 1.0, TWO_THIRDS),
    (0.5, 1.0, 1.0, THIRD),
    (0.0, 1.0, 1.0, THIRD),
    (0.5, 1.0, 1.0, 0.0),
    (0.5, 0.0, 1.0, THIRD),
    (0.0, 0.0, 1.0, THIRD),
    (0.5, 0.0, 1.0, TWO_THIRDS),
    (0.0, 0.0, 1.0, TWO_THIRDS),
    (0.5, 0.0, 1.0, 1.0),
    (0.0, THIRD, 1.0, TWO_THIRDS),
  ];
  match code {
    0x1FB3C..=0x1FB67 => {
      let index = usize::try_from(code - 0x1FB3C).ok()?;
      let lower = index < WEDGES.len();
      let (start_x, start_y, end_x, end_y) = WEDGES[index % WEDGES.len()];
      sheet.supersampled(|fine| {
        fine.smooth_mosaic(lower, (start_x, start_y), (end_x, end_y));
      });
    },
    0x1FB68 => sheet.supersampled(|fine| fine.half_triangle(LEFT, true)),
    0x1FB69 => sheet.supersampled(|fine| fine.half_triangle(TOP, true)),
    0x1FB6A => sheet.supersampled(|fine| fine.half_triangle(RIGHT, true)),
    0x1FB6B => sheet.supersampled(|fine| fine.half_triangle(BOTTOM, true)),
    0x1FB6C => sheet.supersampled(|fine| fine.half_triangle(LEFT, false)),
    0x1FB6D => sheet.supersampled(|fine| fine.half_triangle(TOP, false)),
    0x1FB6E => sheet.supersampled(|fine| fine.half_triangle(RIGHT, false)),
    0x1FB6F => sheet.supersampled(|fine| fine.half_triangle(BOTTOM, false)),
    0x1FB9A => {
      sheet.supersampled(|fine| {
        fine.half_triangle(BOTTOM, false);
        fine.half_triangle(TOP, false);
      });
    },
    0x1FB9B => {
      sheet.supersampled(|fine| {
        fine.half_triangle(LEFT, false);
        fine.half_triangle(RIGHT, false);
      });
    },
    _ => return None,
  }
  Some(())
}

fn draw_eighths(sheet: &mut Sheet, code: u32) -> Option<()> {
  match code {
    0x1FB70..=0x1FB75 => sheet.eight_bar(code - 0x1FB6F, false),
    0x1FB76..=0x1FB7B => sheet.eight_bar(code - 0x1FB75, true),
    0x1FB7C => {
      sheet.eight_bar(0, false);
      sheet.eight_bar(7, true);
    },
    0x1FB7D => {
      sheet.eight_bar(0, false);
      sheet.eight_bar(0, true);
    },
    0x1FB7E => {
      sheet.eight_bar(7, false);
      sheet.eight_bar(0, true);
    },
    0x1FB7F => {
      sheet.eight_bar(7, false);
      sheet.eight_bar(7, true);
    },
    0x1FB80 => sheet.eight_block(true, &[0, 7]),
    0x1FB81 => sheet.eight_block(true, &[0, 2, 4, 7]),
    0x1FB82 => sheet.eight_block(true, &[0, 1]),
    0x1FB83 => sheet.eight_block(true, &[0, 1, 2]),
    0x1FB84 => sheet.eight_block(true, &[0, 1, 2, 3, 4]),
    0x1FB85 => sheet.eight_block(true, &[0, 1, 2, 3, 4, 5]),
    0x1FB86 => sheet.eight_block(true, &[0, 1, 2, 3, 4, 5, 6]),
    0x1FB87 => sheet.eight_block(false, &[6, 7]),
    0x1FB88 => sheet.eight_block(false, &[5, 6, 7]),
    0x1FB89 => sheet.eight_block(false, &[3, 4, 5, 6, 7]),
    0x1FB8A => sheet.eight_block(false, &[2, 3, 4, 5, 6, 7]),
    0x1FB8B => sheet.eight_block(false, &[1, 2, 3, 4, 5, 6, 7]),
    _ => return None,
  }
  Some(())
}

fn draw_shades(sheet: &mut Sheet, code: u32) -> Option<()> {
  match code {
    0x1FB8C..=0x1FB8F => {
      let half =
        [LEFT, RIGHT, TOP, BOTTOM][usize::try_from(code - 0x1FB8C).ok()?];
      sheet.shade(Shade {
        half,
        ..Shade::default()
      });
    },
    0x1FB90 => {
      sheet.shade(Shade {
        invert: true,
        ..Shade::default()
      });
    },
    0x1FB91..=0x1FB94 => {
      let half =
        [BOTTOM, TOP, RIGHT, LEFT][usize::try_from(code - 0x1FB91).ok()?];
      sheet.shade(Shade {
        invert: true,
        fill_blank: true,
        half,
        ..Shade::default()
      });
    },
    0x1FB95 => {
      sheet.shade(Shade {
        columns: 4,
        rows: 4,
        ..Shade::default()
      });
    },
    0x1FB96 => {
      sheet.shade(Shade {
        columns: 4,
        rows: 4,
        invert: true,
        ..Shade::default()
      });
    },
    0x1FB97 => {
      sheet.shade(Shade {
        columns: 1,
        rows: 4,
        invert: true,
        ..Shade::default()
      });
    },
    0x1FB98 => sheet.supersampled(|fine| fine.cross_shade(false)),
    0x1FB99 => sheet.supersampled(|fine| fine.cross_shade(true)),
    0x1FB9C..=0x1FB9F => {
      let corner = [TOP_LEFT, TOP_RIGHT, BOTTOM_RIGHT, BOTTOM_LEFT]
        [usize::try_from(code - 0x1FB9C).ok()?];
      sheet.supersampled(|fine| fine.corner_triangle(corner));
      let blank = vec![0; sheet.mask.len()];
      let triangle = mem::replace(&mut sheet.mask, blank);
      sheet.shade(Shade::default());
      sheet.apply_mask(&triangle);
    },
    _ => return None,
  }
  Some(())
}

fn draw_mid_lines(sheet: &mut Sheet, code: u32) -> Option<()> {
  const LINES: [&[u32]; 15] = [
    &[TOP_LEFT],
    &[TOP_RIGHT],
    &[BOTTOM_LEFT],
    &[BOTTOM_RIGHT],
    &[TOP_LEFT, BOTTOM_LEFT],
    &[TOP_RIGHT, BOTTOM_RIGHT],
    &[BOTTOM_RIGHT, BOTTOM_LEFT],
    &[TOP_RIGHT, TOP_LEFT],
    &[BOTTOM_RIGHT, TOP_LEFT],
    &[BOTTOM_LEFT, TOP_RIGHT],
    &[BOTTOM_LEFT, TOP_RIGHT, BOTTOM_RIGHT],
    &[BOTTOM_LEFT, TOP_LEFT, BOTTOM_RIGHT],
    &[TOP_RIGHT, TOP_LEFT, BOTTOM_RIGHT],
    &[TOP_RIGHT, TOP_LEFT, BOTTOM_LEFT],
    &[TOP_RIGHT, BOTTOM_RIGHT, TOP_LEFT, BOTTOM_LEFT],
  ];
  let corners = LINES.get(usize::try_from(code - 0x1FBA0).ok()?)?;
  sheet.supersampled(|fine| fine.mid_lines(THIN, corners));
  Some(())
}

fn draw_legacy_extras(sheet: &mut Sheet, code: u32) -> Option<()> {
  let (width, height) = (sheet.width, sheet.height);
  match code {
    0x1FBCE => sheet.fill_rect((0, 0), (2 * width / 3, height)),
    0x1FBCF => sheet.fill_rect((0, 0), (width / 3, height)),
    0x1FBD0..=0x1FBDF => sheet.supersampled(|fine| fine.diagonals(code)),
    0x1FBE0 => sheet.supersampled(|fine| fine.half_circle_outline(THIN, TOP)),
    0x1FBE1 => sheet.supersampled(|fine| fine.half_circle_outline(THIN, RIGHT)),
    0x1FBE2 => {
      sheet.supersampled(|fine| fine.half_circle_outline(THIN, BOTTOM));
    },
    0x1FBE3 => sheet.supersampled(|fine| fine.half_circle_outline(THIN, LEFT)),
    0x1FBE4 => sheet.fill_rect((width / 4, 0), (3 * width / 4, height / 2)),
    0x1FBE5 => {
      sheet.fill_rect((width / 4, height / 2), (3 * width / 4, height));
    },
    0x1FBE6 => sheet.octant(0xE6),
    0x1FBE7 => sheet.octant(0xE7),
    0x1FBE8 => sheet.supersampled(|fine| fine.half_circle(TOP)),
    0x1FBE9 => sheet.supersampled(|fine| fine.half_circle(RIGHT)),
    0x1FBEA => sheet.supersampled(|fine| fine.half_circle(BOTTOM)),
    0x1FBEB => sheet.supersampled(|fine| fine.half_circle(LEFT)),
    0x1FBEC => sheet.supersampled(|fine| fine.quarter_circle(TOP_RIGHT)),
    0x1FBED => sheet.supersampled(|fine| fine.quarter_circle(BOTTOM_LEFT)),
    0x1FBEE => sheet.supersampled(|fine| fine.quarter_circle(BOTTOM_RIGHT)),
    0x1FBEF => sheet.supersampled(|fine| fine.quarter_circle(TOP_LEFT)),
    _ => return None,
  }
  Some(())
}

fn draw_supplement(sheet: &mut Sheet, code: u32) -> Option<()> {
  const QUARTER_PARTS: [((u32, u32), (u32, u32)); 16] = [
    ((2, 12), (4, 16)),
    ((1, 12), (4, 16)),
    ((0, 12), (3, 16)),
    ((0, 12), (2, 16)),
    ((0, 8), (1, 16)),
    ((0, 4), (1, 16)),
    ((0, 0), (1, 12)),
    ((0, 0), (1, 8)),
    ((0, 0), (2, 4)),
    ((0, 0), (3, 4)),
    ((1, 0), (4, 4)),
    ((2, 0), (4, 4)),
    ((3, 0), (4, 8)),
    ((3, 0), (4, 12)),
    ((3, 4), (4, 16)),
    ((3, 8), (4, 16)),
  ];
  let (width, height) = (sheet.width, sheet.height);
  match code {
    0x1CC1B => {
      sheet.hline(THIN);
      sheet.draw_vline(0, height / 2, 3 * width / 4, THIN);
    },
    0x1CC1C => {
      sheet.hline(THIN);
      sheet.draw_vline(height / 2, height, 3 * width / 4, THIN);
    },
    0x1CC1D => {
      sheet.draw_vline(0, height / 4, width / 2, THIN);
      sheet.draw_hline(0, width / 2, height / 4, THIN);
    },
    0x1CC1E => {
      sheet.draw_vline(3 * height / 4, height, width / 2, THIN);
      sheet.draw_hline(0, width / 2, 3 * height / 4, THIN);
    },
    0x1CC1F => sheet.supersampled(|fine| fine.double_cross_line(THIN, false)),
    0x1CC20 => sheet.supersampled(|fine| fine.double_cross_line(THIN, true)),
    0x1CC21..=0x1CC2F => sheet.separated_block(2, 2, code - 0x1CC21 + 1),
    0x1CC30..=0x1CC3F => sheet.twelfth_circle(THIN, code - 0x1CC30),
    0x1CE16..=0x1CE19 => {
      sheet.vline(THIN);
      let (from, to) = if code <= 0x1CE17 {
        (width / 2, width)
      } else {
        (0, width / 2)
      };
      let row = if code.is_multiple_of(2) {
        height / 4
      } else {
        3 * height / 4
      };
      sheet.draw_hline(from, to, row, THIN);
    },
    0x1CE51..=0x1CE8F => sheet.separated_block(2, 3, code - 0x1CE51 + 1),
    0x1CE90..=0x1CE9F => sheet.sixteenth_block(code - 0x1CE90),
    0x1CEA0..=0x1CEAF => {
      let ((left, top), (right, bottom)) =
        QUARTER_PARTS[usize::try_from(code - 0x1CEA0).ok()?];
      sheet.fill_rect(
        (left * width / 4, top * height / 16),
        (right * width / 4, bottom * height / 16),
      );
    },
    _ => return None,
  }
  Some(())
}

/// Truncate toward zero the way a C cast does. Every caller's operand stays
/// within a few cell sizes, far inside `i64`.
#[expect(
  clippy::cast_possible_truncation,
  reason = "float-to-int `as` is the only conversion std offers, and kitty's \
            C casts truncate the same way"
)]
const fn float_to_int(value: f64) -> i64 {
  value as i64
}

fn trunc_i32(value: f64) -> i32 {
  let wide = float_to_int(value);
  i32::try_from(wide).unwrap_or(if wide < 0 { i32::MIN } else { i32::MAX })
}

fn trunc_u32(value: f64) -> u32 {
  u32::try_from(float_to_int(value).max(0)).unwrap_or(u32::MAX)
}

fn trunc_u8(value: f64) -> u8 {
  u8::try_from(float_to_int(value).clamp(0, 255)).unwrap_or(u8::MAX)
}

#[derive(Clone, Copy, Default)]
struct Span {
  start: u32,
  end:   u32,
}

#[derive(Clone, Copy, Default)]
struct Limit {
  upper: f64,
  lower: f64,
}

#[derive(Clone, Copy, Default)]
struct Point {
  col: i32,
  row: i32,
}

const fn point(col: i32, row: i32) -> Point {
  Point { col, row }
}

#[derive(Clone, Copy)]
struct Line {
  slope:     f64,
  intercept: f64,
}

impl Line {
  fn through(from: (f64, f64), to: (f64, f64)) -> Self {
    let slope = (to.1 - from.1) / (to.0 - from.0);
    let rise = slope * from.0;
    Self {
      slope,
      intercept: from.1 - rise,
    }
  }

  fn at(self, col: f64) -> f64 {
    let rise = self.slope * col;
    rise + self.intercept
  }
}

#[derive(Clone, Copy)]
struct Bezier {
  start:    Point,
  control1: Point,
  control2: Point,
  end:      Point,
}

impl Bezier {
  fn coords(self, pick: fn(Point) -> i32) -> (f64, f64, f64, f64) {
    (
      f64::from(pick(self.start)),
      f64::from(pick(self.control1)),
      f64::from(pick(self.control2)),
      f64::from(pick(self.end)),
    )
  }

  fn axis(self, param: f64, pick: fn(Point) -> i32) -> f64 {
    let inverse = 1.0 - param;
    let (start, control1, control2, end) = self.coords(pick);
    let inverse_cubed = inverse * inverse * inverse;
    let param_cubed = param * param * param;
    let head = inverse_cubed * start;
    let pull1 = inverse * control1;
    let pull2 = param * control2;
    let pulls = pull1 + pull2;
    let middle = 3.0 * param * inverse * pulls;
    let tail = param_cubed * end;
    head + middle + tail
  }

  fn axis_derivative(self, param: f64, pick: fn(Point) -> i32) -> f64 {
    let inverse = 1.0 - param;
    let (start, control1, control2, end) = self.coords(pick);
    let inverse_squared = inverse * inverse;
    let param_squared = param * param;
    let head = 3.0 * inverse_squared * (control1 - start);
    let middle = 6.0 * param * inverse * (control2 - control1);
    let tail = 3.0 * param_squared * (end - control2);
    head + middle + tail
  }

  fn col(self, param: f64) -> f64 {
    self.axis(param, |pt| pt.col)
  }

  fn row(self, param: f64) -> f64 {
    self.axis(param, |pt| pt.row)
  }
}

#[derive(Clone, Copy)]
struct Ellipse {
  center_col: f64,
  center_row: f64,
  radius_col: f64,
  radius_row: f64,
  start:      f64,
  sweep:      f64,
}

impl Ellipse {
  fn new(center: (f64, f64), radii: (f64, f64), degrees: (f64, f64)) -> Self {
    let to_radians = PI / 180.0;
    let start = degrees.0 * to_radians;
    let end = degrees.1 * to_radians;
    Self {
      center_col: center.0,
      center_row: center.1,
      radius_col: radii.0,
      radius_row: radii.1,
      start,
      sweep: end - start,
    }
  }

  fn angle(self, param: f64) -> f64 {
    let travelled = self.sweep * param;
    self.start + travelled
  }
}

#[derive(Clone, Copy)]
enum Curve {
  Bezier(Bezier),
  Ellipse(Ellipse),
}

impl Curve {
  fn position(self, param: f64) -> (f64, f64) {
    match self {
      Self::Bezier(bezier) => (bezier.col(param), bezier.row(param)),
      Self::Ellipse(ellipse) => {
        let angle = ellipse.angle(param);
        let across = ellipse.radius_col * angle.cos();
        let down = ellipse.radius_row * angle.sin();
        (ellipse.center_col + across, ellipse.center_row + down)
      },
    }
  }

  fn derivative(self, param: f64) -> (f64, f64) {
    match self {
      Self::Bezier(bezier) => {
        (
          bezier.axis_derivative(param, |pt| pt.col),
          bezier.axis_derivative(param, |pt| pt.row),
        )
      },
      Self::Ellipse(ellipse) => {
        let angle = ellipse.angle(param);
        (
          -ellipse.radius_col * angle.sin(),
          ellipse.radius_row * angle.cos(),
        )
      },
    }
  }
}

#[derive(Clone, Copy)]
struct Clip {
  top:    u32,
  bottom: u32,
}

#[derive(Clone, Copy)]
struct Shade {
  light:      bool,
  invert:     bool,
  fill_blank: bool,
  half:       u32,
  columns:    u32,
  rows:       u32,
}

impl Default for Shade {
  fn default() -> Self {
    Self {
      light:      false,
      invert:     false,
      fill_blank: false,
      half:       0,
      columns:    12,
      rows:       0,
    }
  }
}

fn smoothstep(edge0: f64, edge1: f64, value: f64) -> f64 {
  if (edge0 - edge1).abs() < f64::EPSILON {
    return if value < edge0 { 0.0 } else { 1.0 };
  }
  let ratio = ((value - edge0) / (edge1 - edge0)).clamp(0.0, 1.0);
  let doubled = 2.0 * ratio;
  ratio * ratio * (3.0 - doubled)
}

fn diagonal_thickness(base: u32, from: Point, to: Point) -> u32 {
  let run = to.col - from.col;
  if run == 0 {
    return base;
  }
  let slope = f64::from(to.row - from.row) / f64::from(run);
  let slope_squared = slope * slope;
  let stretch = (1.0 + slope_squared).sqrt();
  trunc_u32((f64::from(base) * stretch).round()).max(1)
}

fn get_holes(size: u32, hole_size: u32, count: u32) -> Vec<Span> {
  let all_holes = (count + 1) * hole_size;
  let block = (size.saturating_sub(all_holes) / (count + 1)).max(1);
  let mut holes = Vec::new();
  let mut pos = -(hole_size / 2).cast_signed();
  while pos < size.cast_signed() {
    let left = pos.max(0).cast_unsigned();
    let right = size.min(pos.cast_unsigned().wrapping_add(hole_size));
    if right > left {
      holes.push(Span {
        start: left,
        end:   right,
      });
    }
    pos = right.wrapping_add(block).cast_signed();
  }
  holes
}

fn find_bezier_for_d(width: i32, height: i32) -> i32 {
  let mut control_col = width - 1;
  let mut last_col = control_col;
  let mut bezier = Bezier {
    start:    point(0, 0),
    control1: point(0, 0),
    control2: point(0, height - 1),
    end:      point(0, height - 1),
  };
  loop {
    bezier.control1.col = control_col;
    bezier.control2.col = control_col;
    if bezier.col(0.5) > f64::from(width - 1) {
      return last_col;
    }
    last_col = control_col;
    control_col += 1;
  }
}

fn find_param_for_col(bezier: Bezier, col: i32, from: f64) -> f64 {
  const PARAM_LIMIT: f64 = 0.5;
  let target = f64::from(col);
  let mut start = from;
  if (bezier.col(start) - target).abs() < 0.1 {
    return start;
  }
  let mut increment = PARAM_LIMIT - start;
  if increment <= 0.0 {
    return start;
  }
  loop {
    let reached = bezier.col(start + increment);
    if (reached - target).abs() < 0.1 {
      return start + increment;
    }
    if reached > target {
      increment /= 2.0;
      if increment < 1e-6 {
        return start;
      }
    } else {
      start += increment;
      increment = PARAM_LIMIT - start;
      if increment <= 0.0 {
        return start;
      }
    }
  }
}

/// One of `N` bands splitting `size`, handing leftover pixels to the bands in
/// `order` so the outer bands are the last to grow.
fn part_range<const N: usize>(
  size: u32,
  which: u32,
  order: [usize; N],
) -> Span {
  let parts = u32::try_from(N).unwrap_or(1);
  let thickness = (size / parts).max(1);
  let block = thickness * parts;
  if block == size {
    return Span {
      start: thickness * which,
      end:   thickness * (which + 1),
    };
  }
  if block > size {
    let start = (which * thickness).min(size.saturating_sub(thickness));
    return Span {
      start,
      end: start + thickness,
    };
  }
  let mut extra = size - block;
  let mut thicknesses = [thickness; N];
  for band in order {
    if extra == 0 {
      break;
    }
    thicknesses[band] += 1;
    extra -= 1;
  }
  let index = usize::try_from(which).unwrap_or(usize::MAX);
  let start: u32 = thicknesses.iter().take(index).sum();
  Span {
    start,
    end: start + thicknesses.get(index).copied().unwrap_or(0),
  }
}

/// Kitty's `distribute_dots`, returning the dot size and each dot's
/// starting offset.
fn distribute_dots<const N: usize>(space: u32) -> (u32, [u32; N]) {
  let dots = u32::try_from(N).unwrap_or(1);
  let dot = (space / (2 * dots)).max(1);
  let extra = space.saturating_sub(2 * dots * dot);
  let mut gaps = [dot; N];
  for slot in (0..N).cycle().take(usize::try_from(extra).unwrap_or(0)) {
    gaps[slot] += 1;
  }
  gaps[0] /= 2;
  let mut total = 0;
  for gap in &mut gaps {
    total += *gap;
    *gap = total;
  }
  (dot, gaps)
}

fn fading_lines(
  total: u32,
  count: u32,
  fade: u32,
) -> impl Iterator<Item = (u32, u32)> {
  let step = total / count;
  let (origin, direction) = if fade == LEFT || fade == TOP {
    (i64::from(total), -1)
  } else {
    (0, 1)
  };
  let narrow = |value: i64| u32::try_from(value).unwrap_or(0);
  (0..count).map(move |index| {
    let mut size = step * (count - index) / (count + 1);
    if step > 2 && size >= step - 1 {
      size = step - 2;
    }
    let near = origin + i64::from(step) * i64::from(index) * direction;
    let far = (near + direction * i64::from(size)).max(0);
    (narrow(near.min(far)), narrow(near.max(far)))
  })
}

/// Octant layouts for U+1CD00 onward, as kitty encodes them. `L0`-`L3` are
/// the left column top to bottom, `R0`-`R3` the right column.
const OCTANTS: [u8; 232] = {
  const L0: u8 = 1;
  const L1: u8 = 2;
  const L2: u8 = 4;
  const L3: u8 = 8;
  const R0: u8 = 16;
  const R1: u8 = 32;
  const R2: u8 = 64;
  const R3: u8 = 128;
  [
    L1,
    L1 | R0,
    L0 | L1 | R0,
    R1,
    L0 | R1,
    L0 | R0 | R1,
    L1 | R1,
    L0 | L1 | R1,
    L1 | R0 | R1,
    L2,
    L0 | L2,
    L2 | R0,
    L0 | L2 | R0,
    L0 | L1 | L2,
    L1 | L2 | R0,
    L0 | L1 | L2 | R0,
    L2 | R1,
    L0 | L2 | R1,
    L2 | R0 | R1,
    L0 | L2 | R0 | R1,
    L1 | L2 | R1,
    L0 | L1 | L2 | R1,
    L1 | L2 | R0 | R1,
    L0 | L1 | L2 | R0 | R1,
    R2,
    L0 | R2,
    R0 | R2,
    L0 | R0 | R2,
    L1 | R2,
    L0 | L1 | R2,
    L1 | R0 | R2,
    L0 | L1 | R0 | R2,
    L0 | R1 | R2,
    R0 | R1 | R2,
    L0 | R0 | R1 | R2,
    L1 | R1 | R2,
    L0 | L1 | R1 | R2,
    L1 | R0 | R1 | R2,
    L0 | L1 | R0 | R1 | R2,
    L2 | R2,
    L0 | L2 | R2,
    L2 | R0 | R2,
    L0 | L2 | R0 | R2,
    L1 | L2 | R2,
    L0 | L1 | L2 | R2,
    L1 | L2 | R0 | R2,
    L0 | L1 | L2 | R0 | R2,
    L2 | R1 | R2,
    L0 | L2 | R1 | R2,
    L2 | R0 | R1 | R2,
    L0 | L2 | R0 | R1 | R2,
    L1 | L2 | R1 | R2,
    L0 | L1 | L2 | R1 | R2,
    L1 | L2 | R0 | R1 | R2,
    L0 | L3,
    L3 | R0,
    L0 | L3 | R0,
    L1 | L3,
    L0 | L1 | L3,
    L1 | L3 | R0,
    L0 | L1 | L3 | R0,
    L3 | R1,
    L0 | L3 | R1,
    L3 | R0 | R1,
    L0 | L3 | R0 | R1,
    L1 | L3 | R1,
    L0 | L1 | L3 | R1,
    L1 | L3 | R0 | R1,
    L0 | L1 | L3 | R0 | R1,
    L0 | L2 | L3,
    L2 | L3 | R0,
    L0 | L2 | L3 | R0,
    L1 | L2 | L3,
    L1 | L2 | L3 | R0,
    L0 | L1 | L2 | L3 | R0,
    L2 | L3 | R1,
    L0 | L2 | L3 | R1,
    L0 | L2 | L3 | R0 | R1,
    L1 | L2 | L3 | R1,
    L0 | L1 | L2 | L3 | R1,
    L1 | L2 | L3 | R0 | R1,
    L3 | R2,
    L0 | L3 | R2,
    L3 | R0 | R2,
    L0 | L3 | R0 | R2,
    L1 | L3 | R2,
    L0 | L1 | L3 | R2,
    L1 | L3 | R0 | R2,
    L0 | L1 | L3 | R0 | R2,
    L3 | R1 | R2,
    L0 | L3 | R1 | R2,
    L3 | R0 | R1 | R2,
    L0 | L3 | R0 | R1 | R2,
    L1 | L3 | R1 | R2,
    L0 | L1 | L3 | R1 | R2,
    L1 | L3 | R0 | R1 | R2,
    !(L2 | R3),
    L2 | L3 | R2,
    L0 | L2 | L3 | R2,
    L2 | L3 | R0 | R2,
    L0 | L2 | L3 | R0 | R2,
    L1 | L2 | L3 | R2,
    !(R0 | R1 | R3),
    L1 | L2 | L3 | R0 | R2,
    !(R1 | R3),
    L2 | L3 | R1 | R2,
    L0 | L2 | L3 | R1 | R2,
    L2 | L3 | R0 | R1 | R2,
    !(L1 | R3),
    L1 | L2 | L3 | R1 | R2,
    !(R0 | R3),
    !(L0 | R3),
    !R3,
    L0 | R3,
    R0 | R3,
    L0 | R0 | R3,
    L1 | R3,
    L0 | L1 | R3,
    L1 | R0 | R3,
    L0 | L1 | R0 | R3,
    R1 | R3,
    L0 | R1 | R3,
    R0 | R1 | R3,
    L0 | R0 | R1 | R3,
    L1 | R1 | R3,
    L0 | L1 | R1 | R3,
    L1 | R0 | R1 | R3,
    !(L2 | L3 | R2),
    L2 | R3,
    L0 | L2 | R3,
    L2 | R0 | R3,
    L0 | L2 | R0 | R3,
    L1 | L2 | R3,
    L0 | L1 | L2 | R3,
    L1 | L2 | R0 | R3,
    !(L3 | R1 | R2),
    L2 | R1 | R3,
    L0 | L2 | R1 | R3,
    L2 | R0 | R1 | R3,
    !(L1 | L3 | R2),
    L1 | L2 | R1 | R3,
    !(L3 | R0 | R2),
    !(L0 | L3 | R2),
    !(L3 | R2),
    L0 | R2 | R3,
    R0 | R2 | R3,
    L0 | R0 | R2 | R3,
    L1 | R2 | R3,
    L1 | R0 | R2 | R3,
    L0 | L1 | R0 | R2 | R3,
    R1 | R2 | R3,
    L0 | R1 | R2 | R3,
    L0 | R0 | R1 | R2 | R3,
    L1 | R1 | R2 | R3,
    L0 | L1 | R1 | R2 | R3,
    L1 | R0 | R1 | R2 | R3,
    L2 | R2 | R3,
    L0 | L2 | R2 | R3,
    L2 | R0 | R2 | R3,
    L0 | L2 | R0 | R2 | R3,
    L1 | L2 | R2 | R3,
    L0 | L1 | L2 | R2 | R3,
    L1 | L2 | R0 | R2 | R3,
    !(R1 | L3),
    L2 | R1 | R2 | R3,
    L0 | L2 | R1 | R2 | R3,
    L2 | R0 | R1 | R2 | R3,
    !(L1 | L3),
    L1 | L2 | R1 | R2 | R3,
    !(L3 | R0),
    !(L0 | L3),
    !L3,
    L0 | L3 | R3,
    L3 | R0 | R3,
    L0 | L3 | R0 | R3,
    L1 | L3 | R3,
    L0 | L1 | L3 | R3,
    L1 | L3 | R0 | R3,
    L0 | L1 | L3 | R0 | R3,
    L3 | R1 | R3,
    L0 | L3 | R1 | R3,
    L3 | R0 | R1 | R3,
    L0 | L3 | R0 | R1 | R3,
    L1 | L3 | R1 | R3,
    L0 | L1 | L3 | R1 | R3,
    L1 | L3 | R0 | R1 | R3,
    !(L2 | R2),
    L2 | L3 | R3,
    L0 | L2 | L3 | R3,
    L2 | L3 | R0 | R3,
    L0 | L2 | L3 | R0 | R3,
    L1 | L2 | L3 | R3,
    L0 | L1 | L2 | L3 | R3,
    L1 | L2 | L3 | R0 | R3,
    !(R1 | R2),
    L2 | L3 | R1 | R3,
    L0 | L2 | L3 | R1 | R3,
    L2 | L3 | R0 | R1 | R3,
    !(L1 | R2),
    L1 | L2 | L3 | R1 | R3,
    !(R0 | R2),
    !(L0 | R2),
    !R2,
    L3 | R2 | R3,
    L0 | L3 | R2 | R3,
    L3 | R0 | R2 | R3,
    L0 | L3 | R0 | R2 | R3,
    L1 | L3 | R2 | R3,
    L0 | L1 | L3 | R2 | R3,
    L1 | L3 | R0 | R2 | R3,
    !(L2 | R1),
    L3 | R1 | R2 | R3,
    L0 | L3 | R1 | R2 | R3,
    L3 | R0 | R1 | R2 | R3,
    !(L1 | L2),
    L1 | L3 | R1 | R2 | R3,
    !(L2 | R0),
    !(L0 | L2),
    !L2,
    L0 | L2 | L3 | R2 | R3,
    L2 | L3 | R0 | R2 | R3,
    !(L1 | R1),
    L1 | L2 | L3 | R2 | R3,
    !(L0 | R1),
    !R1,
    L2 | L3 | R1 | R2 | R3,
    !(L1 | R0),
    !L1,
    !R0,
    !L0,
    L1 | L2,
    R1 | R2,
  ]
};

/// A coverage mask being drawn, at one or [`SUPERSAMPLE`] samples per pixel.
/// Coordinates are `u32` and wrap where kitty's unsigned C arithmetic wraps.
struct Sheet {
  mask:   Vec<u8>,
  width:  u32,
  height: u32,
  factor: u32,
  dpi:    (f64, f64),
  scale:  f64,
  limits: Vec<Limit>,
}

impl Sheet {
  fn new(
    width: u32,
    height: u32,
    factor: u32,
    dpi: (f64, f64),
    scale: f64,
  ) -> Option<Self> {
    let (sheet_width, sheet_height) = (width * factor, height * factor);
    let len = u64::from(sheet_width) * u64::from(sheet_height);
    Some(Self {
      mask: vec![0; usize::try_from(len).ok()?],
      width: sheet_width,
      height: sheet_height,
      factor,
      dpi,
      scale,
      limits: Vec::new(),
    })
  }

  /// Draw on a [`SUPERSAMPLE`]-times finer sheet and add its averaged coverage
  /// into this one.
  fn supersampled(&mut self, draw: impl FnOnce(&mut Self)) {
    let Some(mut fine) =
      Self::new(self.width, self.height, SUPERSAMPLE, self.dpi, self.scale)
    else {
      return;
    };
    draw(&mut fine);
    let samples = SUPERSAMPLE * SUPERSAMPLE;
    for row in 0..self.height {
      for col in 0..self.width {
        let mut total = 0u32;
        for fine_row in row * SUPERSAMPLE..(row + 1) * SUPERSAMPLE {
          for fine_col in col * SUPERSAMPLE..(col + 1) * SUPERSAMPLE {
            total += u32::from(fine.value(fine.offset(fine_col, fine_row)));
          }
        }
        let average = (total / samples).to_le_bytes()[0];
        let at = self.offset(col, row);
        self.put(at, self.value(at).saturating_add(average));
      }
    }
  }

  fn offset(&self, col: u32, row: u32) -> u64 {
    u64::from(row) * u64::from(self.width) + u64::from(col)
  }

  fn value(&self, at: u64) -> u8 {
    usize::try_from(at)
      .ok()
      .and_then(|index| self.mask.get(index))
      .copied()
      .unwrap_or(0)
  }

  /// Kitty writes without bounds checks, so a write past a row's end lands in
  /// the next row. Only writes past the whole mask are dropped.
  fn put(&mut self, at: u64, coverage: u8) {
    if let Some(slot) = usize::try_from(at)
      .ok()
      .and_then(|index| self.mask.get_mut(index))
    {
      *slot = coverage;
    }
  }

  fn fill_run(&mut self, start: u64, len: u64, coverage: u8) {
    let total = self.mask.len();
    let Ok(first) = usize::try_from(start) else {
      return;
    };
    if first >= total {
      return;
    }
    let end = usize::try_from(start.saturating_add(len))
      .map_or(total, |end| end.min(total));
    self.mask[first..end].fill(coverage);
  }

  fn fill_span_rows(&mut self, cols: Span, rows: Span) {
    let len = u64::from(cols.end.saturating_sub(cols.start));
    for row in rows.start..rows.end {
      self.fill_run(self.offset(cols.start, row), len, 255);
    }
  }

  fn thickness_as_float(&self, level: u32, horizontal: bool) -> f64 {
    let points = match level {
      0 => 0.001,
      1 => 1.0,
      2 => 1.5,
      _ => 2.0,
    };
    let dpi = if horizontal { self.dpi.0 } else { self.dpi.1 };
    f64::from(self.factor) * self.scale * points * dpi / 72.0
  }

  fn thickness(&self, level: u32, horizontal: bool) -> u32 {
    trunc_u32(self.thickness_as_float(level, horizontal).ceil())
  }

  fn hholes(&mut self, level: u32, count: u32) {
    self.hline(level);
    let line = self.thickness(level, true);
    let hole_size = self.width / HOLE_FACTOR;
    let start = (self.height / 2).saturating_sub(line / 2);
    let holes = get_holes(self.width, hole_size, count);
    for row in 0..start + line {
      for hole in &holes {
        let at = self.offset(hole.start, row);
        self.fill_run(at, u64::from(hole.end - hole.start), 0);
      }
    }
  }

  fn vholes(&mut self, level: u32, count: u32) {
    self.vline(level);
    let line = self.thickness(level, false);
    let hole_size = self.height / HOLE_FACTOR;
    let start = (self.width / 2).saturating_sub(line / 2);
    for hole in get_holes(self.height, hole_size, count) {
      for row in hole.start..hole.end {
        self.fill_run(self.offset(start, row), u64::from(line), 0);
      }
    }
  }

  fn hline_limits(&self, row: u32, level: u32) -> Span {
    let size = self.thickness(level, false);
    let start = row.saturating_sub(size / 2);
    Span {
      start,
      end: start.wrapping_add(size).min(self.height),
    }
  }

  fn draw_hline(&mut self, from: u32, to: u32, row: u32, level: u32) {
    let rows = self.hline_limits(row, level);
    let len = u64::from(to.min(self.width).saturating_sub(from));
    for line_row in rows.start..rows.end {
      self.fill_run(self.offset(from, line_row), len, 255);
    }
  }

  fn vline_limits(&self, col: u32, level: u32) -> Span {
    let size = self.thickness(level, true);
    let start = col.saturating_sub(size / 2);
    Span {
      start,
      end: start.wrapping_add(size).min(self.width),
    }
  }

  fn draw_vline(&mut self, from: u32, to: u32, col: u32, level: u32) {
    let cols = self.vline_limits(col, level);
    let len = u64::from(cols.end.saturating_sub(cols.start));
    for row in from..to.min(self.height) {
      self.fill_run(self.offset(cols.start, row), len, 255);
    }
  }

  const fn half_width(&self) -> u32 {
    self.factor * (self.width / 2 / self.factor)
  }

  const fn half_height(&self) -> u32 {
    self.factor * (self.height / 2 / self.factor)
  }

  fn half_hline(&mut self, level: u32, right_half: bool, extend_by: u32) {
    let (from, to) = if right_half {
      (self.half_width().saturating_sub(extend_by), self.width)
    } else {
      (0, self.half_width() + extend_by)
    };
    self.draw_hline(from, to, self.half_height(), level);
  }

  fn half_vline(&mut self, level: u32, bottom_half: bool, extend_by: u32) {
    let (from, to) = if bottom_half {
      (self.half_height().saturating_sub(extend_by), self.height)
    } else {
      (0, self.half_height() + extend_by)
    };
    self.draw_vline(from, to, self.half_width(), level);
  }

  /// Returns the rows of the upper and lower line.
  fn half_dhline(
    &mut self,
    level: u32,
    right_half: bool,
    which: u32,
  ) -> (u32, u32) {
    let (from, to) = if right_half {
      (self.width / 2, self.width)
    } else {
      (0, self.width / 2)
    };
    let gap = self.thickness(level + 1, false);
    let rows = ((self.height / 2).wrapping_sub(gap), self.height / 2 + gap);
    if which & TOP != 0 {
      self.draw_hline(from, to, rows.0, level);
    }
    if which & BOTTOM != 0 {
      self.draw_hline(from, to, rows.1, level);
    }
    rows
  }

  /// Returns the columns of the left and right line.
  fn half_dvline(
    &mut self,
    level: u32,
    bottom_half: bool,
    which: u32,
  ) -> (u32, u32) {
    let (from, to) = if bottom_half {
      (self.height / 2, self.height)
    } else {
      (0, self.height / 2)
    };
    let gap = self.thickness(level + 1, true);
    let cols = ((self.width / 2).wrapping_sub(gap), self.width / 2 + gap);
    if which & LEFT != 0 {
      self.draw_vline(from, to, cols.0, level);
    }
    if which & RIGHT != 0 {
      self.draw_vline(from, to, cols.1, level);
    }
    cols
  }

  fn dhline(&mut self, level: u32, which: u32) -> (u32, u32) {
    self.half_dhline(level, false, which);
    self.half_dhline(level, true, which)
  }

  fn dvline(&mut self, level: u32, which: u32) -> (u32, u32) {
    self.half_dvline(level, false, which);
    self.half_dvline(level, true, which)
  }

  fn hline(&mut self, level: u32) {
    self.half_hline(level, false, 0);
    self.half_hline(level, true, 0);
  }

  fn vline(&mut self, level: u32) {
    self.half_vline(level, false, 0);
    self.half_vline(level, true, 0);
  }

  fn fill_region(&mut self, inverted: bool) {
    let (full, empty) = if inverted { (0, 255) } else { (255, 0) };
    for row in 0..self.height {
      let row_f = f64::from(row);
      for (col, index) in (0..self.width).zip(0..self.limits.len()) {
        let limit = self.limits[index];
        let inside = limit.lower <= row_f && row_f <= limit.upper;
        self.put(self.offset(col, row), if inside { full } else { empty });
      }
    }
  }

  fn set_limits(
    &mut self,
    lower: impl Fn(f64) -> f64,
    upper: impl Fn(f64) -> f64,
  ) {
    self.limits = (0..self.width)
      .map(|col| {
        let col_f = f64::from(col);
        Limit {
          upper: upper(col_f),
          lower: lower(col_f),
        }
      })
      .collect();
  }

  fn last_col(&self) -> f64 {
    f64::from(self.width.cast_signed() - 1)
  }

  fn last_row(&self) -> f64 {
    f64::from(self.height.cast_signed() - 1)
  }

  fn triangle(&mut self, left: bool, inverted: bool) {
    let mid = f64::from(self.height / 2);
    let (near, far) = if left {
      (0.0, self.last_col())
    } else {
      (self.last_col(), 0.0)
    };
    let upper = Line::through((near, 0.0), (far, mid));
    let lower = Line::through((near, self.last_row()), (far, mid));
    self.set_limits(|col| upper.at(col), |col| lower.at(col));
    self.fill_region(inverted);
  }

  fn thick_line(&mut self, thickness: u32, from: Point, to: Point) {
    let (left, right) = if from.col > to.col {
      (to, from)
    } else {
      (from, to)
    };
    let line = Line::through(
      (f64::from(left.col), f64::from(left.row)),
      (f64::from(right.col), f64::from(right.row)),
    );
    let signed = thickness.cast_signed();
    let (delta, extra) = (signed / 2, signed % 2);
    let height = self.height.cast_signed();
    let mut col = left.col.max(0);
    while col < self.width.cast_signed() && col < right.col + 1 {
      let center = trunc_i32(line.at(f64::from(col)));
      for row in (center - delta).max(0)..(center + delta + extra).min(height) {
        self.put(self.offset(col.cast_unsigned(), row.cast_unsigned()), 255);
      }
      col += 1;
    }
  }

  fn frame(&mut self, level: u32, edges: u32) {
    let horizontal = self.thickness(level, true);
    let vertical = self.thickness(level, false);
    let (width, height) = (self.width, self.height);
    let mut band = |cols: (u32, u32), rows: (u32, u32)| {
      let len = u64::from(cols.1.min(width).saturating_sub(cols.0));
      for row in rows.0..rows.1.min(height) {
        self.fill_run(self.offset(cols.0, row), len, 255);
      }
    };
    if edges & TOP != 0 {
      band((0, width), (0, horizontal + 1));
    }
    if edges & BOTTOM != 0 {
      band(
        (0, width),
        (height.wrapping_sub(horizontal).wrapping_sub(1), height),
      );
    }
    if edges & LEFT != 0 {
      band((0, vertical + 1), (0, height));
    }
    if edges & RIGHT != 0 {
      band(
        (width.wrapping_sub(vertical).wrapping_sub(1), width),
        (0, height),
      );
    }
  }

  fn progress_bar(&mut self, segment: u32, filled: bool) {
    self.frame(1, segment | TOP | BOTTOM);
    if !filled {
      return;
    }
    let horizontal = self.thickness(1, true);
    let vertical = self.thickness(1, false);
    let rows = Span {
      start: 3 * horizontal,
      end:   self.height.saturating_sub(3 * horizontal),
    };
    let (start, end) = match segment {
      LEFT => (3 * vertical, self.width),
      RIGHT => (0, self.width.saturating_sub(3 * vertical)),
      _ => (0, self.width),
    };
    let cols = Span {
      start,
      end: end.min(self.width),
    };
    self.fill_span_rows(cols, rows);
  }

  fn half_cross_line(&mut self, level: u32, corner: u32) {
    let mid = (self.height.saturating_sub(1) / 2).cast_signed();
    let right = self.width.saturating_sub(1).cast_signed();
    let bottom = self.height.saturating_sub(1).cast_signed();
    let (from, to) = match corner {
      TOP_LEFT => (point(0, 0), point(right, mid)),
      BOTTOM_LEFT => (point(right, mid), point(0, bottom)),
      TOP_RIGHT => (point(right, 0), point(0, mid)),
      _ => (point(0, mid), point(right, bottom)),
    };
    let thickness = diagonal_thickness(self.thickness(level, true), from, to);
    self.thick_line(thickness, from, to);
  }

  fn cross_line(&mut self, level: u32, left: bool) {
    let right = self.width.saturating_sub(1).cast_signed();
    let bottom = self.height.saturating_sub(1).cast_signed();
    let (from, to) = if left {
      (point(0, 0), point(right, bottom))
    } else {
      (point(right, 0), point(0, bottom))
    };
    let thickness = diagonal_thickness(self.thickness(level, true), from, to);
    self.thick_line(thickness, from, to);
  }

  fn get_bezier_limits(&mut self, bezier: Bezier) {
    let start_col = trunc_i32(bezier.col(0.0));
    let max_col = trunc_i32(bezier.col(0.5));
    let mut last_param = 0.0;
    for col in start_col..=max_col {
      if col > start_col {
        last_param = find_param_for_col(bezier, col, last_param);
      }
      let upper = bezier.row(last_param);
      let lower = bezier.row(1.0 - last_param);
      if (upper - lower).abs() <= 2.0 {
        break;
      }
      self.limits.push(Limit {
        upper: lower,
        lower: upper,
      });
    }
  }

  fn mirror_horizontally(&mut self, draw: impl FnOnce(&mut Self)) {
    let blank = vec![0; self.mask.len()];
    let saved = mem::replace(&mut self.mask, blank);
    draw(self);
    let drawn = mem::replace(&mut self.mask, saved);
    let width = usize::try_from(self.width).unwrap_or(usize::MAX);
    for (dest, src) in self.mask.chunks_mut(width).zip(drawn.chunks(width)) {
      for (dest_px, &src_px) in dest.iter_mut().rev().zip(src) {
        *dest_px = src_px;
      }
    }
  }

  fn filled_d(&mut self, left: bool) {
    let control =
      find_bezier_for_d(self.width.cast_signed(), self.height.cast_signed());
    let bottom = self.height.cast_signed() - 1;
    self.get_bezier_limits(Bezier {
      start:    point(0, 0),
      control1: point(control, 0),
      control2: point(control, bottom),
      end:      point(0, bottom),
    });
    if left {
      self.fill_region(false);
    } else {
      self.mirror_horizontally(|sheet| sheet.fill_region(false));
    }
  }

  fn draw_curve(
    &mut self,
    curve: Curve,
    line_width: f64,
    row_offset: f64,
    clip: Option<Clip>,
  ) {
    let half_thickness = line_width.max(1.0) / 2.0;
    let larger = self.height.max(self.width);
    let max_step = 1.0 / f64::from(larger);
    let min_step = max_step / 1000.0;
    let mut samples = Vec::new();
    let mut param = 0.0f64;
    loop {
      let (col, row) = curve.position(param);
      samples.push((col, row + row_offset));
      if param >= 1.0 {
        break;
      }
      let (dcol, drow) = curve.derivative(param);
      let dcol_squared = dcol * dcol;
      let drow_squared = drow * drow;
      let speed = (dcol_squared + drow_squared).sqrt();
      let step = (1.0 / speed.max(1e-6)).clamp(min_step, max_step);
      param = (param + step).min(1.0);
    }
    samples.pop();
    let rows = clip.unwrap_or(Clip {
      top:    0,
      bottom: self.height,
    });
    for row in rows.top..rows.bottom {
      for col in 0..self.width {
        let center = (f64::from(col) + 0.5, f64::from(row) + 0.5);
        let mut nearest = -1.0f64;
        for &(sample_col, sample_row) in &samples {
          let across = sample_col - center.0;
          let down = sample_row - center.1;
          let across_squared = across * across;
          let down_squared = down * down;
          let dist_squared = across_squared + down_squared;
          if nearest < 0.0 || dist_squared < nearest {
            nearest = dist_squared;
          }
        }
        let alpha = (half_thickness - nearest.sqrt() + 0.5).clamp(0.0, 1.0);
        let at = self.offset(col, row);
        let ink = alpha * 255.0;
        let kept = (1.0 - alpha) * f64::from(self.value(at));
        self.put(at, trunc_u8(ink + kept));
      }
    }
  }

  fn rounded_separator(&mut self, level: u32, left: bool) {
    let gap = self.thickness(level, true);
    let control = find_bezier_for_d(
      self.width.saturating_sub(gap).cast_signed(),
      self.height.saturating_sub(gap).cast_signed(),
    );
    let half_gap = gap / 2;
    let bottom = self.height.saturating_sub(1 + half_gap).cast_signed();
    let bezier = Bezier {
      start:    point(0, 0),
      control1: point(control, 0),
      control2: point(control, bottom),
      end:      point(0, bottom),
    };
    let line_width = self.thickness_as_float(level, true);
    let draw = move |sheet: &mut Self| {
      sheet.draw_curve(
        Curve::Bezier(bezier),
        line_width,
        f64::from(half_gap),
        None,
      );
    };
    if left {
      draw(self);
    } else {
      self.mirror_horizontally(draw);
    }
  }

  fn corner_triangle(&mut self, corner: u32) {
    let right = self.last_col();
    let bottom = self.last_row();
    let top = corner == TOP_RIGHT || corner == TOP_LEFT;
    let diagonal = if corner == TOP_RIGHT || corner == BOTTOM_LEFT {
      Line::through((0.0, 0.0), (right, bottom))
    } else {
      Line::through((right, 0.0), (0.0, bottom))
    };
    for col in 0..self.width {
      let edge = diagonal.at(f64::from(col));
      self.limits.push(if top {
        Limit {
          upper: edge,
          lower: 0.0,
        }
      } else {
        Limit {
          upper: bottom,
          lower: edge,
        }
      });
    }
    self.fill_region(false);
  }

  fn spinner(&mut self, level: u32, start: f64, end: f64) {
    let center = (f64::from(self.width) / 2.0, f64::from(self.height) / 2.0);
    let line_width = self.thickness_as_float(level, true);
    let half = (line_width / 2.0).max(0.5);
    let radius = (center.0.min(center.1) - half).max(0.0);
    let circle = Ellipse::new(center, (radius, radius), (start, end));
    let leftover = self
      .height
      .saturating_sub(2 * trunc_u32(radius.ceil() + half) + 1)
      / 2;
    let clip = Clip {
      top:    leftover,
      bottom: self.height - leftover,
    };
    self.draw_curve(Curve::Ellipse(circle), line_width, 0.0, Some(clip));
  }

  fn fill_circle_of_radius(
    &mut self,
    center: (f64, f64),
    radius: f64,
    coverage: u8,
  ) {
    let limit = radius * radius;
    for row in 0..self.height {
      for col in 0..self.width {
        let across = f64::from(col) - center.0;
        let down = f64::from(row) - center.1;
        let across_squared = across * across;
        let down_squared = down * down;
        if across_squared + down_squared <= limit {
          self.put(self.offset(col, row), coverage);
        }
      }
    }
  }

  fn fill_circle(&mut self, scale: f64, gap: f64, invert: bool) {
    let (half_width, half_height) = (self.width / 2, self.height / 2);
    let scaled = scale * f64::from(half_width.min(half_height));
    let radius = f64::from(trunc_i32(scaled - gap / 2.0));
    let coverage = if invert { 0 } else { 255 };
    let center = (f64::from(half_width), f64::from(half_height));
    self.fill_circle_of_radius(center, radius, coverage);
  }

  fn draw_fish_eye(&mut self) {
    let center = (f64::from(self.width) / 2.0, f64::from(self.height) / 2.0);
    let outer = center.0.min(center.1);
    let leftover =
      self.height.saturating_sub(2 * trunc_u32(outer.ceil()) + 1) / 2;
    let central = (2.0 / 3.0) * outer;
    self.fill_circle_of_radius(center, central, 255);
    let line_width = f64::from(self.factor).max((outer - central) / 2.5);
    let radius = (center.0.min(center.1) - line_width / 2.0).max(0.0);
    let circle = Ellipse::new(center, (radius, radius), (0.0, 360.0));
    let clip = Clip {
      top:    leftover,
      bottom: self.height - leftover,
    };
    self.draw_curve(Curve::Ellipse(circle), line_width, 0.0, Some(clip));
  }

  fn inner_corner(&mut self, level: u32, corner: u32) {
    let hgap = self.thickness(level + 1, true);
    let vgap = self.thickness(level + 1, false);
    let vthick = self.thickness(level, true) / 2;
    let (mut left, mut right, mut top, mut bottom) =
      (0, self.width, 0, self.height);
    let col = if corner & LEFT == 0 {
      left = (self.width / 2 + hgap).saturating_sub(vthick);
      self.width / 2 + hgap
    } else {
      let near_col = (self.width / 2).wrapping_sub(hgap);
      right = self.vline_limits(near_col, level).end;
      near_col
    };
    let row = if corner & TOP == 0 {
      top = self.height / 2 + vgap;
      self.height / 2 + vgap
    } else {
      bottom = (self.height / 2).saturating_sub(vgap);
      (self.height / 2).wrapping_sub(vgap)
    };
    self.draw_hline(left, right, row, level);
    self.draw_vline(top, bottom, col, level);
  }

  fn eight_bar(&mut self, which: u32, horizontal: bool) {
    const EIGHTHS_ORDER: [usize; 8] = [3, 4, 2, 5, 6, 1, 7, 0];
    let full = |end| Span { start: 0, end };
    let (cols, rows) = if horizontal {
      (
        full(self.width),
        part_range(self.height, which, EIGHTHS_ORDER),
      )
    } else {
      (
        part_range(self.width, which, EIGHTHS_ORDER),
        full(self.height),
      )
    };
    self.fill_span_rows(cols, rows);
  }

  fn eight_block(&mut self, horizontal: bool, bars: &[u32]) {
    for &which in bars {
      self.eight_bar(which, horizontal);
    }
  }

  fn octant(&mut self, index: usize) {
    let Some(&bits) = OCTANTS.get(index) else {
      return;
    };
    for bit in 0..8u32 {
      if bits & (1 << bit) == 0 {
        continue;
      }
      let cols = if bit < 4 {
        Span {
          start: 0,
          end:   self.width / 2,
        }
      } else {
        Span {
          start: self.width / 2,
          end:   self.width,
        }
      };
      let rows = part_range(self.height, bit % 4, [1, 2, 3, 0]);
      self.fill_span_rows(cols, rows);
    }
  }

  fn shade(&mut self, shade: Shade) {
    let is_odd = |value: u32| value & 1 == 1;
    let square_width = (self.width / shade.columns).max(1);
    let square_height = self
      .height
      .checked_div(shade.rows)
      .unwrap_or(square_width)
      .max(1);
    let mut row_count = self.height / square_height;
    let mut col_count = self.width / square_width;
    if col_count > 1 && is_odd(col_count) != is_odd(shade.columns) {
      col_count -= 1;
    }
    if row_count > 1 && is_odd(row_count) != is_odd(shade.rows) {
      row_count -= 1;
    }
    let excess_cols = self.width.saturating_sub(square_width * col_count);
    let mut width_extension = f64::from(excess_cols) / f64::from(col_count);
    let excess_rows = self.height.saturating_sub(square_height * row_count);
    let mut height_extension = f64::from(excess_rows) / f64::from(row_count);

    let (mut rows, mut cols) = (0..row_count, 0..col_count);
    match shade.half {
      TOP => {
        rows.end /= 2;
        height_extension *= 2.0;
      },
      BOTTOM => {
        rows.start = row_count / 2;
        height_extension *= 2.0;
      },
      LEFT => {
        cols.end /= 2;
        width_extension *= 2.0;
      },
      RIGHT => {
        cols.start = col_count / 2;
        width_extension *= 2.0;
      },
      _ => {},
    }

    let pattern = |odd: bool| {
      if shade.light {
        match (shade.invert, odd) {
          (true, true) => 255,
          (false, true) => 0,
          (_, false) => 70,
        }
      } else if odd == shade.invert {
        120
      } else {
        30
      }
    };
    let mut extra_down = 0u32;
    for (drawn_rows, square_row) in (0u32..).zip(rows) {
      let old_down = extra_down;
      extra_down = trunc_u32((f64::from(drawn_rows) * height_extension).ceil());
      let extra_row = extra_down != old_down;
      let mut extra_across = 0u32;
      for (drawn_cols, square_col) in (0u32..).zip(cols.clone()) {
        let old_across = extra_across;
        extra_across =
          trunc_u32((f64::from(drawn_cols) * width_extension).ceil());
        let extra_col = extra_across != old_across;
        let left = square_col * square_width;
        let top = square_row * square_height;
        if extra_row {
          let coverage = pattern(is_odd(square_col));
          for inner in 0..square_width {
            self.put(
              self.offset(left + inner + extra_across, top + old_down),
              coverage,
            );
          }
        }
        if extra_col {
          let coverage = pattern(is_odd(square_row));
          for inner in 0..square_height {
            self.put(
              self.offset(left + old_across, top + inner + extra_down),
              coverage,
            );
          }
        }
        if extra_row && extra_col {
          self.put(self.offset(left + old_across, top + old_down), 50);
        }
        let blank = shade.invert
          ^ (is_odd(square_row) != is_odd(square_col)
            || (shade.light && is_odd(square_row)));
        if !blank {
          for inner_row in 0..square_height {
            for inner_col in 0..square_width {
              self.put(
                self.offset(
                  left + inner_col + extra_across,
                  top + inner_row + extra_down,
                ),
                255,
              );
            }
          }
        }
      }
    }
    if !shade.fill_blank {
      return;
    }
    let (mut fill_cols, mut fill_rows) = (
      Span {
        start: 0,
        end:   self.width,
      },
      Span {
        start: 0,
        end:   self.height,
      },
    );
    match shade.half {
      BOTTOM => fill_rows.end = self.height / 2,
      TOP => fill_rows.start = (self.height / 2).saturating_sub(1),
      RIGHT => fill_cols.end = self.width / 2,
      LEFT => fill_cols.start = (self.width / 2).saturating_sub(1),
      _ => {},
    }
    self.fill_span_rows(fill_cols, fill_rows);
  }

  fn apply_mask(&mut self, weights: &[u8]) {
    for (coverage, &weight) in self.mask.iter_mut().zip(weights) {
      *coverage =
        trunc_u8(((f64::from(weight) / 255.0) * f64::from(*coverage)).round());
    }
  }

  fn cross_shade(&mut self, rotate: bool) {
    let line = self.factor.max(self.width / 7);
    let (mut top, mut bottom) = (0, self.height.cast_signed());
    if rotate {
      mem::swap(&mut top, &mut bottom);
    }
    let width = self.width.cast_signed();
    let mut offset = 0u32;
    while offset < self.width {
      let shift = offset.cast_signed();
      self.thick_line(line, point(shift, top), point(width + shift, bottom));
      self.thick_line(line, point(-shift, top), point(width - shift, bottom));
      offset += 2 * line;
    }
  }

  fn quad(&mut self, which: u32) {
    let (half_cols, half_rows) = (self.width / 2, self.height / 2);
    let (left, right) = if which & LEFT == 0 {
      (half_cols, self.width)
    } else {
      (0, half_cols)
    };
    let (top, bottom) = if which & TOP == 0 {
      (half_rows, self.height)
    } else {
      (0, half_rows)
    };
    self.fill_rect((left, top), (right, bottom));
  }

  fn quads(&mut self, corners: &[u32]) {
    for &corner in corners {
      self.quad(corner);
    }
  }

  fn smooth_mosaic(&mut self, lower: bool, from: (f64, f64), to: (f64, f64)) {
    let right = self.last_col();
    let bottom = self.last_row();
    let edge_line = Line::through(
      (from.0 * right, from.1 * bottom),
      (to.0 * right, to.1 * bottom),
    );
    for row in 0..self.height {
      let row_f = f64::from(row);
      for col in 0..self.width {
        let edge = edge_line.at(f64::from(col));
        if (lower && row_f >= edge) || (!lower && row_f <= edge) {
          self.put(self.offset(col, row), 255);
        }
      }
    }
  }

  fn half_triangle(&mut self, which: u32, inverted: bool) {
    let mid = (f64::from(self.width / 2), f64::from(self.height / 2));
    let right = self.last_col();
    let bottom = self.last_row();
    let split = self.width / 2;
    let all = self.width;
    self
      .limits
      .resize(usize::try_from(self.width).unwrap_or(0), Limit::default());
    let set = |sheet: &mut Self,
               cols: (u32, u32),
               lower: &dyn Fn(f64) -> f64,
               upper: &dyn Fn(f64) -> f64| {
      for (col, limit) in (cols.0..cols.1).zip(
        sheet
          .limits
          .iter_mut()
          .skip(usize::try_from(cols.0).unwrap_or(usize::MAX)),
      ) {
        let col_f = f64::from(col);
        *limit = Limit {
          upper: upper(col_f),
          lower: lower(col_f),
        };
      }
    };
    match which {
      LEFT => {
        let upper = Line::through((0.0, 0.0), mid);
        let lower = Line::through((0.0, bottom), mid);
        set(self, (0, all), &|col| upper.at(col), &|col| lower.at(col));
      },
      TOP => {
        let first = Line::through((0.0, 0.0), mid);
        set(self, (0, split), &|_| 0.0, &|col| first.at(col));
        let second = Line::through(mid, (right, 0.0));
        set(self, (split, all), &|_| 0.0, &|col| second.at(col));
      },
      RIGHT => {
        let upper = Line::through(mid, (right, 0.0));
        let lower = Line::through(mid, (right, bottom));
        set(self, (0, all), &|col| upper.at(col), &|col| lower.at(col));
      },
      _ => {
        let first = Line::through((0.0, bottom), mid);
        set(self, (0, split), &|col| first.at(col), &|_| bottom);
        let second = Line::through(mid, (right, bottom));
        set(self, (split, all), &|col| second.at(col), &|_| bottom);
      },
    }
    self.fill_region(inverted);
  }

  fn mid_lines(&mut self, level: u32, corners: &[u32]) {
    let (mid_col, mid_row) = (
      (self.width / 2).cast_signed(),
      (self.height / 2).cast_signed(),
    );
    let thickness = self.thickness(level, true);
    let left = point(0, mid_row);
    let top = point(mid_col, 0);
    let right = point(self.width.saturating_sub(1).cast_signed(), mid_row);
    let bottom = point(mid_col, self.height.saturating_sub(1).cast_signed());
    for &corner in corners {
      let (from, to) = match corner {
        TOP_LEFT => (left, top),
        TOP_RIGHT => (right, top),
        BOTTOM_LEFT => (left, bottom),
        _ => (right, bottom),
      };
      self.thick_line(diagonal_thickness(thickness, from, to), from, to);
    }
  }

  fn fading_hline(&mut self, level: u32, count: u32, fade: u32) {
    let row = self.height / 2;
    for (from, to) in fading_lines(self.width, count, fade) {
      self.draw_hline(from, to, row, level);
    }
  }

  fn fading_vline(&mut self, level: u32, count: u32, fade: u32) {
    let col = self.width / 2;
    for (from, to) in fading_lines(self.height, count, fade) {
      self.draw_vline(from, to, col, level);
    }
  }

  fn rounded_corner(&mut self, level: u32, which: u32) {
    let hori = self.hline_limits(self.half_height(), level);
    let vert = self.vline_limits(self.half_width(), level);
    let hori_height = hori.end - hori.start;
    let vert_width = vert.end - vert.start;
    let center_col = f64::from(vert.start) + f64::from(vert_width) / 2.0;
    let center_row = f64::from(hori.start) + f64::from(hori_height) / 2.0;
    let stroke = f64::from(hori_height.max(vert_width));
    let corner_radius = center_col.min(center_row);
    let box_col = center_col - corner_radius;
    let box_row = center_row - corner_radius;
    let aa_corner = f64::from(self.factor) * 0.5;
    let half_stroke = 0.5 * stroke;
    let col_shift = if which & RIGHT == 0 {
      -center_col
    } else {
      center_col
    };
    let row_shift = if which & TOP == 0 {
      center_row
    } else {
      -center_row
    };

    for row in 0..self.height {
      let pos_row = f64::from(row) + row_shift + 0.5 - center_row;
      for col in 0..self.width {
        let pos_col = f64::from(col) + col_shift + 0.5 - center_col;
        let past_col = pos_col.abs() - box_col;
        let past_row = pos_row.abs() - box_row;
        let outside = past_col.max(0.0).hypot(past_row.max(0.0));
        let dist = outside + past_col.max(past_row).min(0.0) - corner_radius;
        let aa = if past_col > 1e-7 && past_row > 1e-7 {
          aa_corner
        } else {
          0.0
        };
        let alpha = smoothstep(-aa, aa, half_stroke - dist)
          - smoothstep(-aa, aa, -half_stroke - dist);
        if alpha <= 0.0 {
          continue;
        }
        let coverage =
          trunc_u8((alpha.clamp(0.0, 1.0) * 255.0).round_ties_even());
        let at = self.offset(col, row);
        if coverage > self.value(at) {
          self.put(at, coverage);
        }
      }
    }
  }

  fn commit(&mut self, lines: u32, solid: bool) {
    const SCALE: f64 = 0.9;
    let (half_width, half_height) = (self.half_width(), self.half_height());
    if lines & RIGHT != 0 {
      self.draw_hline(half_width, self.width, half_height, THIN);
    }
    if lines & LEFT != 0 {
      self.draw_hline(0, half_width, half_height, THIN);
    }
    if lines & TOP != 0 {
      self.draw_vline(0, half_height, half_width, THIN);
    }
    if lines & BOTTOM != 0 {
      self.draw_vline(half_height, self.height, half_width, THIN);
    }
    self.fill_circle(SCALE, 0.0, false);
    if !solid {
      self.fill_circle(SCALE, f64::from(self.thickness(THIN, true)), true);
    }
  }

  fn corner(&mut self, hlevel: u32, vlevel: u32, which: u32) {
    let v_thickness = self.thickness(vlevel, true);
    let v_half = if which & LEFT != 0 && !v_thickness.is_multiple_of(2) {
      v_thickness / 2 + 1
    } else {
      v_thickness / 2
    };
    self.half_hline(hlevel, which & RIGHT != 0, v_half);
    self.half_vline(vlevel, which & BOTTOM != 0, 0);
  }

  fn cross(&mut self, which: usize) {
    const LEVELS: [[u32; 4]; 16] = [
      [THIN, THIN, THIN, THIN],
      [FAT, THIN, THIN, THIN],
      [THIN, FAT, THIN, THIN],
      [FAT, FAT, THIN, THIN],
      [THIN, THIN, FAT, THIN],
      [THIN, THIN, THIN, FAT],
      [THIN, THIN, FAT, FAT],
      [FAT, THIN, FAT, THIN],
      [THIN, FAT, FAT, THIN],
      [FAT, THIN, THIN, FAT],
      [THIN, FAT, THIN, FAT],
      [FAT, FAT, FAT, THIN],
      [FAT, FAT, THIN, FAT],
      [FAT, THIN, FAT, FAT],
      [THIN, FAT, FAT, FAT],
      [FAT, FAT, FAT, FAT],
    ];
    let [left, right, up, down] = LEVELS[which];
    self.half_hline(left, false, 0);
    self.half_hline(right, true, 0);
    self.half_vline(up, false, 0);
    self.half_vline(down, true, 0);
  }

  fn vert_t(&mut self, base: u32, variation: usize) {
    const LEVELS: [[u32; 3]; 8] = [
      [THIN, THIN, THIN],
      [THIN, FAT, THIN],
      [FAT, THIN, THIN],
      [THIN, THIN, FAT],
      [FAT, THIN, FAT],
      [FAT, FAT, THIN],
      [THIN, FAT, FAT],
      [FAT, FAT, FAT],
    ];
    let [up, side, down] = LEVELS[variation];
    self.half_vline(up, false, 0);
    self.half_hline(side, base != 0x2524, 0);
    self.half_vline(down, true, 0);
  }

  fn horz_t(&mut self, base: u32, variation: usize) {
    const LEVELS: [[u32; 3]; 8] = [
      [THIN, THIN, THIN],
      [FAT, THIN, THIN],
      [THIN, FAT, THIN],
      [FAT, FAT, THIN],
      [THIN, THIN, FAT],
      [FAT, THIN, FAT],
      [THIN, FAT, FAT],
      [FAT, FAT, FAT],
    ];
    let [left, right, stem] = LEVELS[variation];
    self.half_hline(left, false, 0);
    self.half_hline(right, true, 0);
    self.half_vline(stem, base != 0x2534, 0);
  }

  fn dvcorner(&mut self, level: u32, which: u32) {
    let (upper, lower) =
      self.half_dhline(level, which & LEFT != 0, TOP | BOTTOM);
    let half_width = self.half_width();
    if which & BOTTOM == 0 {
      let rows = self.hline_limits(upper, level);
      self.draw_vline(rows.start, self.height, half_width, level);
    } else {
      let rows = self.hline_limits(lower, level);
      self.draw_vline(0, rows.end, half_width, level);
    }
  }

  fn dhcorner(&mut self, level: u32, which: u32) {
    let (left, right) = self.half_dvline(level, which & TOP != 0, LEFT | RIGHT);
    let half_height = self.half_height();
    if which & RIGHT == 0 {
      let cols = self.vline_limits(left, level);
      self.draw_hline(cols.start, self.width, half_height, level);
    } else {
      let cols = self.vline_limits(right, level);
      self.draw_hline(0, cols.end, half_height, level);
    }
  }

  fn dcorner(&mut self, level: u32, which: u32) {
    let hgap = self.thickness(level + 1, false);
    let vgap = self.thickness(level + 1, true);
    let (mut from, mut to) = (self.width / 2, self.width / 2);
    if which & RIGHT == 0 {
      to = self.width;
      from = from.saturating_sub(vgap);
    } else {
      from = 0;
      to += vgap;
    }
    let mid_row = self.height / 2;
    let row_delta = if which & BOTTOM == 0 {
      hgap.wrapping_neg()
    } else {
      hgap
    };
    let outer_row = mid_row.wrapping_add(row_delta);
    let inner_row = mid_row.wrapping_sub(row_delta);
    self.draw_hline(from, to, outer_row, level);
    if which & RIGHT == 0 {
      from += 2 * vgap;
    } else {
      to = to.saturating_sub(2 * vgap);
    }
    self.draw_hline(from, to, inner_row, level);

    let mid_col = self.width / 2;
    let col_delta = if which & LEFT == 0 {
      vgap.wrapping_neg()
    } else {
      vgap
    };
    let outer = self.hline_limits(outer_row, level);
    let inner = self.hline_limits(inner_row, level);
    let (outer_col, inner_col) = (
      mid_col.wrapping_sub(col_delta),
      mid_col.wrapping_add(col_delta),
    );
    if which & TOP == 0 {
      self.draw_vline(0, inner.end, inner_col, level);
      self.draw_vline(0, outer.end, outer_col, level);
    } else {
      self.draw_vline(outer.start, self.height, outer_col, level);
      self.draw_vline(inner.start, self.height, inner_col, level);
    }
  }

  fn dpip(&mut self, level: u32, which: u32) {
    if which & (LEFT | RIGHT) == 0 {
      let (upper, lower) = self.dhline(level, TOP | BOTTOM);
      let (from, to) = if which & TOP == 0 {
        (lower, self.height)
      } else {
        (0, upper)
      };
      self.draw_vline(from, to, self.width / 2, level);
    } else {
      let (left, right) = self.dvline(level, LEFT | RIGHT);
      let (from, to) = if which & LEFT == 0 {
        (right, self.width)
      } else {
        (0, left)
      };
      self.draw_hline(from, to, self.height / 2, level);
    }
  }

  fn braille(&mut self, which: u32) {
    let (dot_width, col_gaps) = distribute_dots::<2>(self.width);
    let (dot_height, row_gaps) = distribute_dots::<4>(self.height);
    for bit in 0..8u8 {
      if which & (1 << bit) == 0 {
        continue;
      }
      let right_col = !matches!(bit, 0..=2 | 6);
      let row: u8 = match bit {
        0 | 3 => 0,
        1 | 4 => 1,
        2 | 5 => 2,
        _ => 3,
      };
      let left =
        col_gaps[usize::from(right_col)] + u32::from(right_col) * dot_width;
      let top = row_gaps[usize::from(row)] + u32::from(row) * dot_height;
      if top < self.height && left < self.width {
        let cols = Span {
          start: left,
          end:   self.width.min(left + dot_width),
        };
        let rows = Span {
          start: top,
          end:   self.height.min(top + dot_height),
        };
        self.fill_span_rows(cols, rows);
      }
    }
  }

  fn fill_rect(&mut self, start: (u32, u32), end: (u32, u32)) {
    self.fill_span_rows(
      Span {
        start: start.0,
        end:   end.0.min(self.width),
      },
      Span {
        start: start.1,
        end:   end.1.min(self.height),
      },
    );
  }

  fn separated_block(&mut self, col_count: u32, row_count: u32, which: u32) {
    let gap_col = (self.width / 8).max(1);
    let gap_row = (self.height / 8).max(1);
    let total_cols = (col_count + 1) * gap_col;
    let total_rows = (row_count + 1) * gap_row;
    let block_width = self.width.saturating_sub(total_cols) / col_count;
    let block_height = self.height.saturating_sub(total_rows) / row_count;
    for row in 0..row_count {
      for col in 0..col_count {
        if which & (1 << (row * col_count + col)) != 0 {
          let left = gap_col + col * (block_width + gap_col);
          let top = gap_row + row * (block_height + gap_row);
          self.fill_rect((left, top), (left + block_width, top + block_height));
        }
      }
    }
  }

  fn sixteenth_block(&mut self, position: u32) {
    let (row, col) = (position / 4, position % 4);
    let (block_width, block_height) = (self.width / 4, self.height / 4);
    let (left, top) = (col * block_width, row * block_height);
    let right = if col == 3 {
      self.width
    } else {
      left + block_width
    };
    let bottom = if row == 3 {
      self.height
    } else {
      top + block_height
    };
    self.fill_rect((left, top), (right, bottom));
  }

  fn sextant(&mut self, which: u32) {
    let (third, two_thirds) = (self.height / 3, 2 * self.height / 3);
    let bands = [(0, third), (third, two_thirds), (two_thirds, self.height)];
    let halves = [(0, self.width / 2), (self.width / 2, self.width)];
    for (row, bits) in
      [which % 4, which / 4, which / 16].into_iter().enumerate()
    {
      for (col, half) in halves.iter().enumerate() {
        if bits & (1 << col) != 0 {
          let (top, bottom) = bands[row];
          self.fill_rect((half.0, top), (half.1, bottom));
        }
      }
    }
  }

  fn double_cross_line(&mut self, level: u32, left: bool) {
    let right = self.width.saturating_sub(1);
    let bottom = self.height.saturating_sub(1);
    let gap = self.thickness(level + 1, true);
    let signed = |value: u32| value.cast_signed();
    let lines = if left {
      [
        (
          point(0, signed(gap)),
          point(signed(right.saturating_sub(gap)), signed(bottom)),
        ),
        (
          point(signed(gap), 0),
          point(signed(right), signed(bottom.saturating_sub(gap))),
        ),
      ]
    } else {
      [
        (
          point(signed(right), signed(gap)),
          point(signed(gap), signed(bottom)),
        ),
        (
          point(signed(right.saturating_sub(gap)), 0),
          point(0, signed(bottom.saturating_sub(gap))),
        ),
      ]
    };
    let thickness = self.thickness(level, true);
    for (from, to) in lines {
      self.thick_line(diagonal_thickness(thickness, from, to), from, to);
    }
  }

  fn diagonals(&mut self, code: u32) {
    let right = self.width.saturating_sub(1).cast_signed();
    let bottom = self.height.saturating_sub(1).cast_signed();
    let mid_col = (self.width / 2).cast_signed();
    let mid_row = (self.height / 2).cast_signed();
    let center = point(mid_col, mid_row);
    let segments: &[(Point, Point)] = match code {
      0x1FBD0 => &[(point(right, mid_row), point(0, bottom))],
      0x1FBD1 => &[(point(right, 0), point(0, mid_row))],
      0x1FBD2 => &[(point(0, 0), point(right, mid_row))],
      0x1FBD3 => &[(point(0, mid_row), point(right, bottom))],
      0x1FBD4 => &[(point(0, 0), point(mid_col, bottom))],
      0x1FBD5 => &[(point(mid_col, 0), point(right, bottom))],
      0x1FBD6 => &[(point(right, 0), point(mid_col, bottom))],
      0x1FBD7 => &[(point(mid_col, 0), point(0, bottom))],
      0x1FBD8 => &[(point(0, 0), center), (center, point(right, 0))],
      0x1FBD9 => &[(point(right, 0), center), (center, point(right, bottom))],
      0x1FBDA => &[(point(0, bottom), center), (center, point(right, bottom))],
      0x1FBDB => &[(point(0, 0), center), (center, point(0, bottom))],
      0x1FBDC => {
        &[
          (point(0, 0), point(mid_col, bottom)),
          (point(mid_col, bottom), point(right, 0)),
        ]
      },
      0x1FBDD => {
        &[
          (point(right, 0), point(0, mid_row)),
          (point(0, mid_row), point(right, bottom)),
        ]
      },
      0x1FBDE => {
        &[
          (point(0, bottom), point(mid_col, 0)),
          (point(mid_col, 0), point(right, bottom)),
        ]
      },
      _ => {
        &[
          (point(0, 0), point(right, mid_row)),
          (point(right, mid_row), point(0, bottom)),
        ]
      },
    };
    let thickness = self.thickness(THIN, true);
    for &(from, to) in segments {
      self.thick_line(diagonal_thickness(thickness, from, to), from, to);
    }
  }

  fn half_circle(&mut self, edge: u32) {
    let (width, height) = (f64::from(self.width), f64::from(self.height));
    let center = match edge {
      TOP => (width / 2.0, 0.0),
      BOTTOM => (width / 2.0, height),
      LEFT => (0.0, height / 2.0),
      _ => (width, height / 2.0),
    };
    self.fill_circle_of_radius(center, width / 2.0, 255);
  }

  fn quarter_circle(&mut self, corner: u32) {
    let (width, height) = (f64::from(self.width), f64::from(self.height));
    let center = match corner {
      TOP_RIGHT => (width, 0.0),
      BOTTOM_LEFT => (0.0, height),
      BOTTOM_RIGHT => (width, height),
      _ => (0.0, 0.0),
    };
    self.fill_circle_of_radius(center, width / 2.0, 255);
  }

  fn half_circle_outline(&mut self, level: u32, edge: u32) {
    let line_width = self.thickness_as_float(level, true);
    let half = (line_width / 2.0).max(0.5);
    let (width, height) = (f64::from(self.width), f64::from(self.height));
    let (center, degrees) = match edge {
      TOP => ((width / 2.0, half), (0.0, 180.0)),
      BOTTOM => ((width / 2.0, height - half), (180.0, 360.0)),
      LEFT => ((0.0, height / 2.0), (270.0, 450.0)),
      _ => ((width, height / 2.0), (90.0, 270.0)),
    };
    let radius = (width / 2.0 - half).max(1.0);
    let circle = Ellipse::new(center, (radius, radius), degrees);
    self.draw_curve(Curve::Ellipse(circle), line_width, 0.0, None);
  }

  fn twelfth_circle(&mut self, level: u32, position: u32) {
    let line_width = self.thickness_as_float(level, true);
    let half = (line_width / 2.0).max(0.5);
    let (width, height) = (f64::from(self.width), f64::from(self.height));
    let (double_width, double_height) = (2.0 * width, 2.0 * height);
    let big = (double_width - half, double_height - half);
    let small = (width - half, height - half);
    let (center, radii, degrees) = match position {
      0 => ((double_width, double_height), big, (210.0, 240.0)),
      1 => ((width, double_height), big, (240.0, 270.0)),
      2 => ((0.0, double_height), big, (270.0, 300.0)),
      3 => ((-width, double_height), big, (300.0, 330.0)),
      4 => ((double_width, height), big, (180.0, 210.0)),
      5 => ((width, height), small, (180.0, 270.0)),
      6 => ((0.0, height), small, (270.0, 360.0)),
      7 => ((-width, height), big, (330.0, 360.0)),
      8 => ((double_width, 0.0), big, (150.0, 180.0)),
      9 => ((width, 0.0), small, (90.0, 180.0)),
      10 => ((0.0, 0.0), small, (0.0, 90.0)),
      11 => ((-width, 0.0), big, (0.0, 30.0)),
      12 => ((double_width, -height), big, (120.0, 150.0)),
      13 => ((width, -height), big, (90.0, 120.0)),
      14 => ((0.0, -height), big, (60.0, 90.0)),
      _ => ((-width, -height), big, (30.0, 60.0)),
    };
    let arc =
      Ellipse::new(center, (radii.0.max(1.0), radii.1.max(1.0)), degrees);
    self.draw_curve(Curve::Ellipse(arc), line_width, 0.0, None);
  }
}
