//! How fast output gets from the pty into the grid.

use std::hint::black_box;

use beer::bench::{Grid, Term};
use criterion::{Criterion, Throughput, criterion_group, criterion_main};

mod support;

use support::{COLS, ROWS};

/// Only graphics placement looks at the cell size.
const CELL_PX: (u32, u32) = (10, 21);

/// Roughly what a pty read returns under heavy output.
const READ_SIZE: usize = 64 * 1024;

fn feed(c: &mut Criterion) {
  let mut group = c.benchmark_group("feed");
  for (name, corpus) in support::corpora() {
    group.throughput(Throughput::Bytes(corpus.len() as u64));
    // Reuse the terminal so scrollback stays full, as in a long session.
    let mut term = Term::new(COLS, ROWS);
    let mut parser = vte::Parser::new();
    group.bench_function(name, |b| {
      b.iter(|| {
        for read in corpus.chunks(READ_SIZE) {
          term.feed(&mut parser, black_box(read), CELL_PX);
        }
      });
    });
  }
  group.finish();
}

fn grid(c: &mut Criterion) {
  let mut group = c.benchmark_group("grid");

  group.throughput(Throughput::Elements(100));
  group.bench_function("print", |b| {
    let mut grid = Grid::new(COLS, ROWS);
    b.iter(|| {
      grid.carriage_return();
      for _ in 0..100 {
        grid.print(black_box('x'));
      }
    });
  });

  group.throughput(Throughput::Elements(1000));
  group.bench_function("line-feed", |b| {
    let mut grid = Grid::new(COLS, ROWS);
    grid.print('x');
    b.iter(|| {
      for _ in 0..1000 {
        grid.line_feed();
      }
    });
  });

  group.finish();
}

criterion_group! {
  name = benches;
  config = support::criterion();
  targets = feed, grid
}
criterion_main!(benches);
