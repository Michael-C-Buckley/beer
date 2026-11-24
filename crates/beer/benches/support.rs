//! Terminal output for the benchmarks to chew on.

use std::{fmt::Write as _, path::Path};

use criterion::Criterion;

pub const COLS: usize = 200;
pub const ROWS: usize = 50;

const CORPUS_BYTES: usize = 1 << 20;

/// Cargo runs benches from the package directory, which would put criterion's
/// output in `crates/beer/target`. Use the workspace target directory instead.
pub fn criterion() -> Criterion {
  let tmp = Path::new(env!("CARGO_TARGET_TMPDIR"));
  let target = tmp.parent().unwrap_or(tmp);
  Criterion::default().output_directory(&target.join("criterion"))
}

pub fn corpora() -> [(&'static str, Vec<u8>); 4] {
  [
    ("build-log", repeated(BUILD_LOG)),
    ("plain", repeated(PLAIN)),
    ("unicode", repeated(UNICODE)),
    ("fullscreen", fullscreen()),
  ]
}

/// A rustc warning, colours and all.
const BUILD_LOG: &[&str] = &[
  "\x1b[1;33mwarning\x1b[0m\x1b[1m: unused variable: `x`\x1b[0m",
  "\x1b[1;34m  -->\x1b[0m src/main.rs:12:9",
  "\x1b[1;34m   |\x1b[0m",
  "\x1b[1;34m12 |\x1b[0m     let x = 5;",
  "\x1b[1;34m   |\x1b[0m         \x1b[1;33m^ help: try `_x`\x1b[0m",
  "",
];

const PLAIN: &[&str] = &[
  "fn main() {",
  "    let (cols, rows) = (grid.cols(), grid.rows());",
  "    println!(\"{cols}x{rows}\");",
  "}",
];

const UNICODE: &[&str] = &[
  "日本語のテキスト e\u{301}te\u{301} naïve café",
  "🍺🍻 Ελληνικά кириллица ✓ ─┼─",
];

fn repeated(lines: &[&str]) -> Vec<u8> {
  let text = lines.join("\r\n") + "\r\n";
  text.repeat(CORPUS_BYTES / text.len()).into_bytes()
}

/// A full-screen program repainting every row in place, the way editors and
/// system monitors do. Nothing scrolls.
fn fullscreen() -> Vec<u8> {
  let mut out = String::new();
  let mut frame = 0;
  while out.len() < CORPUS_BYTES {
    for row in 1..=ROWS {
      let _ = write!(out, "\x1b[{row}H\x1b[38;5;{}m", (row + frame) % 256);
      for col in 0..COLS / 10 {
        let _ = write!(out, "\x1b[48;2;{};40;60m{:>9} ", col * 12, row * frame);
      }
      out.push_str("\x1b[0m");
    }
    frame += 1;
  }
  out.into_bytes()
}
