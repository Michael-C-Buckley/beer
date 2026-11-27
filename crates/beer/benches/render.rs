//! Painting a full window, and loading fonts. Needs a `monospace` font.
#![expect(clippy::expect_used, reason = "no font, no benchmark")]

use std::hint::black_box;

use beer::bench::{FontOptions, Fonts, Frame, Renderer, Subpixel, Term};
use criterion::{Criterion, Throughput, criterion_group, criterion_main};

mod support;

use support::{COLS, ROWS};

fn fonts() -> Fonts {
  Fonts::new(&FontOptions::new("monospace", 16.0, Subpixel::None))
    .expect("load monospace font")
}

/// Repaint every row, as after a scroll or in a full-screen program.
fn frame(c: &mut Criterion) {
  let mut group = c.benchmark_group("frame");
  group.throughput(Throughput::Elements((COLS * ROWS) as u64));
  for (name, corpus) in support::corpora() {
    let mut renderer = Renderer::new(fonts());
    let m = renderer.metrics();
    let mut term = Term::new(COLS, ROWS);
    term.feed(&mut vte::Parser::new(), &corpus, (m.width, m.height));

    let dims = (COLS * m.width as usize, ROWS * m.height as usize);
    let mut pixels = vec![0; dims.0 * dims.1 * 4];
    let frame = Frame {
      theme:        term.theme(),
      focused:      true,
      blink_on:     true,
      rapid_on:     true,
      hovered_link: None,
      images:       term.graphics(),
    };
    let mut paint = |pixels: &mut [u8]| {
      for y in 0..ROWS {
        renderer.render_row(pixels, dims, term.grid(), &frame, y);
      }
    };
    // Rasterize the glyphs first; the cache is warm in normal use.
    paint(&mut pixels);
    group.bench_function(name, |b| b.iter(|| paint(black_box(&mut pixels))));
  }
  group.finish();
}

fn startup(c: &mut Criterion) {
  let mut group = c.benchmark_group("startup");
  group.sample_size(20);
  group.bench_function("load-fonts", |b| b.iter(|| black_box(fonts())));
  group.finish();
}

criterion_group! {
  name = benches;
  config = support::criterion();
  targets = frame, startup
}
criterion_main!(benches);
