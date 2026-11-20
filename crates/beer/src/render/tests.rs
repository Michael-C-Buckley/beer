use super::{
  BarLayout,
  Frame,
  Renderer,
  TabLabel,
  canvas::Canvas,
  geometry::{
    box_arms,
    braille_geometry,
    draw_geometric,
    is_box_draw,
    is_geometric,
    sextant_pattern,
  },
  overflow_room,
  wide_lead,
};
use crate::{
  config::{
    AlphaBlending,
    Config,
    GlyphOverflow,
    Subpixel,
    TabLayout,
    TabPosition,
    TabStyle,
  },
  font::{CellMetrics, FontOptions, Fonts, Glyph, GlyphData},
  grid::{Cell, Flags, Grid},
  theme::{Rgb, Theme},
  vt::Term,
};

#[test]
fn wide_fit_rejects_an_orphaned_continuation() {
  let row = 0;
  let (lead_col, continuation_col) = (0, 1);
  let mut grid = Grid::new(4, 1);
  grid.print('界');
  assert!(wide_lead(grid.view_row(row), lead_col));

  grid.move_to(lead_col, row);
  grid.print('x');
  assert!(
    grid
      .cell(continuation_col, row)
      .flags
      .contains(Flags::WIDE_CONT)
  );
  assert!(!wide_lead(grid.view_row(row), lead_col));
}

/// Render one box glyph into a fresh `size`x`size` buffer and return a
/// predicate for whether a given pixel received ink.
#[expect(
  clippy::cast_sign_loss,
  reason = "render tests call this helper only with positive cell sizes and \
            coordinates"
)]
fn render_glyph(c: char, size: i32) -> impl Fn(i32, i32) -> bool {
  let n = size as usize;
  let mut buf = vec![0u8; n * n * 4];
  let mut canvas = Canvas {
    pixels: &mut buf,
    width:  n,
    height: n,
    blend:  AlphaBlending::Native,
  };
  let m = CellMetrics {
    width:  size as u32,
    height: size as u32,
    ascent: (size * 3 / 4) as u32,
    stroke: (size / 8).max(1) as u32,
  };
  assert!(draw_geometric(&mut canvas, c, 0, 0, m, Rgb(255, 255, 255)));
  move |x: i32, y: i32| buf[((y * size + x) * 4) as usize] != 0
}

#[test]
fn glyph_ink_stays_inside_repainted_row() {
  let m = CellMetrics {
    width:  1,
    height: 3,
    ascent: 2,
    stroke: 1,
  };
  for (data, sub) in [
    (GlyphData::Mask(vec![255; 5]), None),
    (GlyphData::Lcd(vec![255; 15]), Some(false)),
  ] {
    let glyph = Glyph {
      left: 0,
      top: 3,
      width: 1,
      height: 5,
      data,
      narrow: false,
    };
    let mut pixels = vec![0u8; 7 * 4];
    let mut canvas = Canvas {
      pixels: &mut pixels,
      width:  1,
      height: 7,
      blend:  AlphaBlending::Native,
    };
    super::glyph::blit_glyph(
      &mut canvas,
      &glyph,
      m,
      0,
      2,
      0,
      |_| Rgb(255, 255, 255),
      sub,
    );
    for y in 0..7 {
      assert_eq!(pixels[y * 4 + 3] != 0, (2..5).contains(&y), "pixel row {y}");
    }
  }
}

// Pinned to foot box-drawing.c draw_braille output (cross-checked numerically
// identical across cell sizes 4..30 x 6..48); guards against drift.
#[test]
fn braille_geometry_matches_foot() {
  assert_eq!(braille_geometry(8, 18), (2, [1, 5], [2, 6, 10, 14]));
  assert_eq!(braille_geometry(10, 20), (2, [1, 6], [1, 6, 11, 16]));
  assert_eq!(braille_geometry(12, 27), (3, [1, 8], [1, 8, 15, 22]));
  assert_eq!(braille_geometry(7, 15), (1, [1, 4], [2, 5, 8, 11]));
}

#[test]
fn box_draw_range_membership() {
  assert!(is_box_draw('\u{2500}')); // light horizontal
  assert!(is_box_draw('\u{2588}')); // full block
  assert!(is_box_draw('\u{259F}')); // quadrant
  assert!(is_box_draw('\u{1FB00}')); // first sextant
  assert!(is_box_draw('\u{1FB3B}')); // last sextant
  assert!(!is_box_draw('\u{1FB3C}')); // wedge, not handled
  assert!(!is_box_draw('A'));
  assert!(is_geometric('\u{E0B0}'));
  assert!(is_geometric('\u{E0B7}'));
}

#[test]
fn powerline_separators_reach_cell_edges() {
  let right = render_glyph('\u{E0B0}', 16);
  assert!(right(0, 0));
  assert!(right(15, 8));
  let left = render_glyph('\u{E0B2}', 16);
  assert!(left(15, 0));
  assert!(left(0, 8));
}

#[test]
fn powerline_slants_tile_and_antialias() {
  for (width, height) in [(9, 21), (10, 20), (1, 1)] {
    let mut buffers = Vec::new();
    for c in ['\u{e0b8}', '\u{e0ba}', '\u{e0bc}', '\u{e0be}'] {
      assert!(is_geometric(c));
      let mut pixels = vec![0; width * height * 4];
      let mut canvas = Canvas {
        pixels: &mut pixels,
        width,
        height,
        blend: AlphaBlending::Native,
      };
      let metrics = CellMetrics {
        width:  u32::try_from(width).unwrap(),
        height: u32::try_from(height).unwrap(),
        ascent: 0,
        stroke: 1,
      };
      assert!(draw_geometric(
        &mut canvas,
        c,
        0,
        0,
        metrics,
        Rgb(255, 255, 255)
      ));
      let (bgra, _) = pixels.as_chunks::<4>();
      assert!(bgra.iter().any(|p| p[3] > 0 && p[3] < 255));
      // White over transparent must retain coverage in every channel.
      assert!(bgra.iter().all(|p| *p == [p[3]; 4]));
      buffers.push(pixels);
    }
    // Opposite triangles cover the entire cell without gaps or overlaps.
    for (a, b) in [(0, 3), (1, 2)] {
      for (left, right) in buffers[a].iter().zip(&buffers[b]) {
        assert!((254..=256).contains(&(u16::from(*left) + u16::from(*right))));
      }
    }
    assert_eq!(
      buffers[0],
      buffers[3].iter().rev().copied().collect::<Vec<_>>()
    );
    // The upper-left slant joins a solid segment along its top edge;
    // only the corner pixel intersects the diagonal.
    assert!(buffers[2][..(width - 1) * 4].iter().all(|&v| v == 255));
    assert!(buffers[0][4..width * 4].iter().all(|&v| v == 0));
  }
}

#[test]
fn box_arms_weights() {
  // Light cross: every arm light. Heavy cross: every arm heavy.
  assert_eq!(box_arms(0x253C), Some([1, 1, 1, 1]));
  assert_eq!(box_arms(0x254B), Some([2, 2, 2, 2]));
  // Double horizontal/vertical and the double cross.
  assert_eq!(box_arms(0x2550), Some([0, 0, 3, 3]));
  assert_eq!(box_arms(0x2551), Some([3, 3, 0, 0]));
  assert_eq!(box_arms(0x256C), Some([3, 3, 3, 3]));
  // A light down-and-right corner is down + right only.
  assert_eq!(box_arms(0x250C), Some([0, 1, 0, 1]));
  // Dashes/arcs/diagonals are handled elsewhere, not here.
  assert_eq!(box_arms(0x2504), None);
  assert_eq!(box_arms(0x256D), None);
}

#[test]
fn sextant_pattern_skips_half_blocks() {
  // The enumeration runs 1..=62 skipping the left-half (21) and right-half
  // (42) bit patterns, so the range endpoints map to 1 and 62.
  assert_eq!(sextant_pattern(0x1FB00), 1);
  assert_eq!(sextant_pattern(0x1FB3B), 62);
  // No codepoint in the range produces a skipped pattern.
  for cp in 0x1FB00..=0x1FB3B {
    let p = sextant_pattern(cp);
    assert!(p != 21 && p != 42 && p != 0 && p != 63);
  }
}

#[test]
fn double_corner_closes_and_stays_hollow() {
  // U+2554 ╔ (double down-and-right). thin = 16/8 = 2, d = 3, centre = 8.
  let ink = render_glyph('\u{2554}', 16);
  // The outer corner where the two outer rails meet is inked...
  assert!(ink(5, 5), "double corner should close at the outer rails");
  // ...while the centre of the corner box stays hollow.
  assert!(!ink(8, 8), "the double corner's interior should be hollow");
  // The arms reach their edges (right arm at the top rail, down arm's left
  // rail near the bottom).
  assert!(ink(15, 5), "top rail should reach the right edge");
  assert!(ink(5, 15), "left rail should reach the bottom edge");
}

#[test]
fn octant_table_and_geometry() {
  // The table is the full octant block, endpoints as transcribed from Kitty.
  assert_eq!(super::geometry::OCTANTS.len(), 230);
  assert_eq!(super::geometry::OCTANTS[0], 0x02);
  assert_eq!(*super::geometry::OCTANTS.last().unwrap(), 0xFE);
  // U+1CD00 → 0x02 = left column, row 1 only (rows are quarter-cells).
  let ink = render_glyph('\u{1CD00}', 16);
  assert!(ink(2, 5), "left column row 1 should be filled"); // row1 = [4,8)
  assert!(!ink(2, 1), "row 0 should be empty");
  assert!(!ink(10, 5), "right column should be empty");
}

#[test]
fn blend_endpoints_hold_in_all_modes() {
  for mode in [
    AlphaBlending::Native,
    AlphaBlending::Linear,
    AlphaBlending::LinearCorrected,
  ] {
    // Zero coverage leaves the (black) background untouched.
    let mut buf = vec![0u8; 4];
    let mut c = Canvas {
      pixels: &mut buf,
      width:  1,
      height: 1,
      blend:  mode,
    };
    c.blend(0, 0, Rgb(255, 255, 255), 0);
    assert_eq!(buf[2], 0, "{mode:?}: zero coverage keeps the background");
    // Full coverage paints the foreground.
    let mut buf = vec![0u8; 4];
    let mut c = Canvas {
      pixels: &mut buf,
      width:  1,
      height: 1,
      blend:  mode,
    };
    c.blend(0, 0, Rgb(255, 255, 255), 255);
    assert!(
      buf[2] >= 254,
      "{mode:?}: full coverage paints the foreground"
    );
  }
}

#[test]
fn native_blend_preserves_translucent_destination_alpha() {
  // The buffer stores premultiplied BGRA. Half-covered white over a
  // half-transparent background must remain translucent; forcing alpha to
  // 255 creates the dark fringe seen around antialiased text.
  let mut buf = vec![30, 40, 50, 128];
  let mut canvas = Canvas {
    pixels: &mut buf,
    width:  1,
    height: 1,
    blend:  AlphaBlending::Native,
  };
  canvas.blend(0, 0, Rgb(255, 255, 255), 128);
  assert_eq!(buf, [142, 147, 152, 191]);
}

#[test]
fn rgba_blend_uses_premultiplied_source_over() {
  let mut buf = vec![10, 20, 30, 64];
  let mut canvas = Canvas {
    pixels: &mut buf,
    width:  1,
    height: 1,
    blend:  AlphaBlending::Native,
  };
  canvas.blend_rgba(0, 0, [200, 100, 50, 128]);
  assert_eq!(buf, [29, 59, 114, 159]);
}

#[test]
fn diagonal_is_antialiased() {
  // A hard staircase would ink pixels fully or not at all; antialiasing
  // leaves edge pixels at partial coverage. Render U+2571 (╱) and confirm at
  // least one pixel is partially covered (white fg → blue byte in 1..255).
  let n = 24usize;
  let mut buf = vec![0u8; n * n * 4];
  let mut canvas = Canvas {
    pixels: &mut buf,
    width:  n,
    height: n,
    blend:  AlphaBlending::Native,
  };
  let m = CellMetrics {
    width:  u32::try_from(n).unwrap_or(u32::MAX),
    height: u32::try_from(n).unwrap_or(u32::MAX),
    ascent: 18,
    stroke: 2,
  };
  assert!(draw_geometric(
    &mut canvas,
    '\u{2571}',
    0,
    0,
    m,
    Rgb(255, 255, 255)
  ));
  let partial = buf.iter().step_by(4).any(|&b| b > 0 && b < 255);
  assert!(
    partial,
    "diagonal should have antialiased (partial) coverage"
  );
}

#[test]
fn single_cross_and_corner_geometry() {
  // A light cross inks its centre; a top-left corner leaves the top-left
  // pixel blank (arms only run down and right from the centre).
  let cross = render_glyph('\u{253C}', 16); // ┼
  assert!(cross(8, 8), "cross centre should be inked");
  let corner = render_glyph('\u{250C}', 16); // ┌
  assert!(corner(8, 8), "corner centre should be inked");
  assert!(!corner(0, 0), "corner should not ink the opposite quadrant");
}

#[test]
fn glyphs_overflow_only_into_a_free_neighbour() {
  use GlyphOverflow::{Always, Never, WhenFollowedBySpace};
  let blank = Cell::default();
  let text = Cell {
    c: 'x',
    ..Cell::default()
  };
  assert_eq!(overflow_room(WhenFollowedBySpace, Some(&blank), true), 2);
  assert_eq!(overflow_room(WhenFollowedBySpace, Some(&blank), false), 1);
  assert_eq!(overflow_room(WhenFollowedBySpace, Some(&text), true), 1);
  assert_eq!(overflow_room(WhenFollowedBySpace, None, true), 1);
  assert_eq!(overflow_room(Always, Some(&text), false), 2);
  assert_eq!(overflow_room(Always, None, true), 1);
  assert_eq!(overflow_room(Never, Some(&blank), true), 1);
}

fn layout(pos: TabPosition, lay: TabLayout, tabs: usize) -> BarLayout {
  BarLayout {
    pos,
    style: TabStyle::Rounded,
    layout: lay,
    // A 600x400 surface with a 40px strip on the given edge.
    rect: match pos {
      TabPosition::Top => (0, 0, 600, 40),
      TabPosition::Bottom => (0, 360, 600, 40),
      TabPosition::Left => (0, 0, 180, 400),
      TabPosition::Right => (420, 0, 180, 400),
    },
    tabs,
    margin: 8,
    padding: 10,
    label_padding: 15,
    radius: 20,
    tab_len: 100,
    unread_indicator: "●".to_string(),
  }
}

#[test]
fn fill_layout_divides_the_bar_between_tabs() {
  let l = layout(TabPosition::Top, TabLayout::Fill, 3);
  // 600 wide, 8px margin each end, two 10px gaps: (584 - 20) / 3 = 188.
  let (x0, y0, w0, h0) = l.tab_rect(0).unwrap();
  assert_eq!((x0, y0, w0, h0), (8, 8, 188, 24));
  assert_eq!(l.tab_rect(1).unwrap().0, 8 + 188 + 10);
  assert_eq!(l.tab_rect(2).unwrap().0, 8 + 2 * (188 + 10));
  assert_eq!(l.tab_rect(3), None);
}

#[test]
#[expect(
  clippy::many_single_char_names,
  reason = "rect destructuring reads better than long names in these checks"
)]
fn vertical_layout_runs_down_the_side() {
  let l = layout(TabPosition::Left, TabLayout::Fill, 2);
  let (x, y, w, h) = l.tab_rect(0).unwrap();
  assert_eq!((x, y, w), (8, 8, 180 - 16));
  // 400 tall, 16px of margin, one 10px gap: (384 - 10) / 2 = 187.
  assert_eq!(h, 187);
  assert_eq!(l.tab_rect(1).unwrap().1, 8 + 187 + 10);
}

#[test]
fn floating_layout_keeps_a_fixed_length_and_stops_at_the_edge() {
  let l = layout(TabPosition::Top, TabLayout::Floating, 12);
  assert_eq!(l.tab_rect(0).unwrap().2, 100);
  assert_eq!(l.tab_rect(1).unwrap(), (8 + 110, 8, 100, 24));
  // 8 + 5*110 + 100 = 658 > 600 - 8
  assert_eq!(l.tab_rect(5), None);
}

#[test]
fn a_bar_too_small_places_nothing() {
  let mut l = layout(TabPosition::Top, TabLayout::Fill, 3);
  l.rect = (0, 0, 20, 40);
  assert_eq!(l.tab_rect(0), None);
  l.rect = (0, 0, 600, 10);
  assert_eq!(l.tab_rect(0), None);
}

#[test]
#[expect(
  clippy::many_single_char_names,
  reason = "rect destructuring reads better than long names in these checks"
)]
fn every_tab_is_hit_at_its_own_centre() {
  for pos in [
    TabPosition::Top,
    TabPosition::Bottom,
    TabPosition::Left,
    TabPosition::Right,
  ] {
    for lay in [TabLayout::Fill, TabLayout::Floating] {
      let l = layout(pos, lay, 3);
      for i in 0..3 {
        let (x, y, w, h) = l.tab_rect(i).expect("tab fits");
        let (cx, cy) = (
          f64::from(x) + f64::from(w) / 2.0,
          f64::from(y) + f64::from(h) / 2.0,
        );
        assert_eq!(l.hit(cx, cy), Some(i), "{pos:?} {lay:?} tab {i}");
      }
      let (x, y, w, h) = l.tab_rect(0).unwrap();
      let (gx, gy) = if pos.vertical() {
        (f64::from(x) + 1.0, f64::from(y) + f64::from(h) + 5.0)
      } else {
        (f64::from(x) + f64::from(w) + 5.0, f64::from(y) + 1.0)
      };
      assert_eq!(l.hit(gx, gy), None, "{pos:?} {lay:?} gap");
    }
  }
}

#[test]
fn unread_outranks_the_activity_marker() {
  let (unread, ok) = (Rgb(1, 2, 3), Rgb(4, 5, 6));
  let mut label = TabLabel {
    text:   String::new(),
    unread: true,
    marker: Some(ok),
  };
  assert_eq!(label.indicator(unread), Some(unread));
  label.unread = false;
  assert_eq!(label.indicator(unread), Some(ok));
  label.marker = None;
  assert_eq!(label.indicator(unread), None);
}

fn selection_renderer() -> Renderer {
  Renderer::new(
    Fonts::new(&FontOptions::new("monospace", 16, Subpixel::None))
      .expect("system has a monospace font"),
  )
}

fn paint_row(renderer: &mut Renderer, term: &Term) -> Vec<u8> {
  let m = renderer.metrics();
  let dims = (term.grid().cols() * m.width as usize, m.height as usize);
  let mut pixels = vec![0; dims.0 * dims.1 * 4];
  renderer.render_row(
    &mut pixels,
    dims,
    term.grid(),
    &Frame {
      theme:        term.theme(),
      focused:      true,
      blink_on:     true,
      rapid_on:     true,
      hovered_link: None,
      images:       term.graphics(),
    },
    0,
  );
  pixels
}

#[test]
fn osc_selection_colors_respect_focused_search() {
  let mut renderer = selection_renderer();
  let metrics = renderer.metrics();
  let term_cols = 4;
  let mut term = Term::new(term_cols, 1);
  let config: Config = toml::from_str(
    r##"[colors]
selection-mode = "invert"
background = "#102030"
alpha = 0.5"##,
  )
  .unwrap();
  term.set_theme(Theme::from_config(&config.colors));
  let mut parser = vte::Parser::new();
  let cell_px = (metrics.width, metrics.height);
  term.feed(
    &mut parser,
    "\x1b[?25l▀\x1b[38;2;9;18;27;48;2;30;60;90;7;2m▀\x1b[0m▀".as_bytes(),
    cell_px,
  );
  let (search_col, selected_col, focused_match_col, empty_col) = (0, 1, 2, 3);
  term.grid_mut().start_selection(0, selected_col);
  term.grid_mut().extend_selection(0, focused_match_col);
  term.grid_mut().set_search("▀");

  let opaque = |Rgb(r, g, b)| [b, g, r, 255];
  let pixel = |pixels: &[u8], col: usize, pixel_row: usize| -> [u8; 4] {
    let cell_width = metrics.width as usize;
    let pixel_col = col * cell_width;
    let stride = term_cols * cell_width * 4;
    let offset = pixel_row * stride + pixel_col * 4;
    pixels[offset..offset + 4].try_into().unwrap()
  };
  let ink_row = 0;
  let background_row = metrics.height as usize - 1;
  let inverted = paint_row(&mut renderer, &term);
  // Resolve SGR reverse and dim before swapping: selected fg is the
  // reversed bg, while the selected bg is the dimmed reversed fg.
  let inverted_ink = opaque(Rgb(9, 18, 27));
  assert_eq!(pixel(&inverted, selected_col, ink_row), inverted_ink);
  assert_eq!(
    pixel(&inverted, selected_col, background_row),
    opaque(Rgb(23, 46, 69))
  );

  term.feed(&mut parser, b"\x1b]17;?\x07\x1b]19;?\x07", cell_px);
  assert_eq!(
    term.take_response(),
    b"\x1b]17;rgb:4444/4747/5a5a\x07\x1b]19;rgb:c5c5/c8c8/c6c6\x07",
  );
  term.feed(&mut parser, b"\x1b]17;#102030\x07", cell_px);
  assert!(term.take_theme_changed());
  let bg_override = paint_row(&mut renderer, &term);
  assert_eq!(pixel(&bg_override, selected_col, ink_row), inverted_ink);
  assert_eq!(
    pixel(&bg_override, selected_col, background_row),
    opaque(term.theme().bg)
  );

  term.feed(
    &mut parser,
    b"\x1b]19;#fedcba\x07\x1b]17;?\x07\x1b]19;?\x07",
    cell_px,
  );
  assert!(term.take_theme_changed());
  assert_eq!(
    term.take_response(),
    b"\x1b]17;rgb:1010/2020/3030\x07\x1b]19;rgb:fefe/dcdc/baba\x07",
  );
  let selected = paint_row(&mut renderer, &term);
  assert_eq!(
    pixel(&selected, search_col, ink_row),
    opaque(term.theme().fg)
  );
  assert_eq!(
    pixel(&selected, search_col, background_row),
    opaque(term.theme().match_bg)
  );
  assert_eq!(
    pixel(&selected, selected_col, ink_row),
    opaque(Rgb(0xFE, 0xDC, 0xBA))
  );
  assert_eq!(
    pixel(&selected, selected_col, background_row),
    opaque(term.theme().bg)
  );
  assert_eq!(
    pixel(&selected, focused_match_col, ink_row),
    opaque(term.theme().fg)
  );
  assert_eq!(
    pixel(&selected, focused_match_col, background_row),
    opaque(term.theme().current_match_bg),
  );
  let translucent_background = [24, 16, 8, 128]; // Premultiplied BGRA.
  assert_eq!(
    pixel(&selected, empty_col, background_row),
    translucent_background
  );
}

#[test]
fn overlays_do_not_reveal_concealed_glyphs() {
  let mut renderer = selection_renderer();
  let metrics = renderer.metrics();
  let term_cols = 2;
  let mut term = Term::new(term_cols, 1);
  let mut parser = vte::Parser::new();
  let cell_px = (metrics.width, metrics.height);
  term.feed(
    &mut parser,
    "\x1b[?25l\x1b]17;#102030\x07\x1b]19;#fedcba\x07\x1b[4;8mM\u{301}"
      .as_bytes(),
    cell_px,
  );
  term.grid_mut().start_selection(0, 0);
  let assert_first_cell_is_solid = |pixels: &[u8], Rgb(r, g, b)| {
    let cell_bytes = metrics.width as usize * 4;
    let row_bytes = term_cols * cell_bytes;
    assert!(pixels.chunks_exact(row_bytes).all(|row| {
      row[..cell_bytes]
        .as_chunks::<4>()
        .0
        .iter()
        .all(|pixel| *pixel == [b, g, r, 255])
    }));
  };
  assert_first_cell_is_solid(
    &paint_row(&mut renderer, &term),
    Rgb(0x10, 0x20, 0x30),
  );
  term.grid_mut().set_search("M");
  assert_first_cell_is_solid(
    &paint_row(&mut renderer, &term),
    term.theme().current_match_bg,
  );
  term.feed(&mut parser, b"\x1b[1;1H\x1b[2 q\x1b[?25h", cell_px);
  assert_first_cell_is_solid(&paint_row(&mut renderer, &term), term.theme().fg);
}
