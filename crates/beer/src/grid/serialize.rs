use std::num::NonZeroU16;

use beer_protocols::graphics::PLACEHOLDER;

use crate::grid::{Cell, Color, Flags, Grid, Line, PromptKind, Underline};

/// Flags that record cell layout rather than a pen attribute.
const LAYOUT_FLAGS: Flags = Flags::WIDE_CONT
  .union(Flags::SIZED_CONT)
  .union(Flags::PRINTED_SPACE);

impl Grid {
  /// Write the main screen's rows and its newest `max_scrollback` scrollback
  /// lines as VT bytes that rebuild them in a fresh terminal of any width.
  /// Soft-wrapped rows reflow there. The stream ends with the default pen and
  /// the cursor at the start of a row.
  pub fn write_vt(&self, max_scrollback: usize, out: &mut Vec<u8>) {
    let screen = self.alt_saved.as_deref().unwrap_or(&self.lines);
    let used = screen
      .iter()
      .rposition(|line| {
        line.wrapped || line.prompt.is_some() || line.content_len() > 0
      })
      .map_or(0, |last| last + 1);

    let mut pen = Cell::default();
    let mut link = None;
    out.extend_from_slice(b"\x1b[0m");
    let skipped = self.scrollback.len().saturating_sub(max_scrollback);
    let mut rows = self
      .scrollback
      .iter()
      .skip(skipped)
      .chain(&screen[..used])
      .peekable();
    let mut last_wrapped = false;
    while let Some(line) = rows.next() {
      let wide_next = rows
        .peek()
        .and_then(|next| next.cells.first())
        .is_some_and(Cell::is_wide_lead);
      let padded = line.cells.last().is_some_and(|cell| {
        cell.is_default_padding() && !cell.flags.contains(Flags::PRINTED_SPACE)
      });
      // A wide char that did not fit left this blank behind, and the
      // destination pads again only where its own width needs it.
      let len = if !line.wrapped {
        line.content_len()
      } else if wide_next && padded {
        line.cells.len() - 1
      } else {
        line.cells.len()
      };
      self.write_line(line, len, &mut pen, &mut link, out);
      last_wrapped = line.wrapped;
    }

    if link.is_some() {
      out.extend_from_slice(b"\x1b]8;;\x1b\\");
    }
    out.extend_from_slice(b"\x1b[0m");
    if last_wrapped {
      out.extend_from_slice(b"\r\n");
    }
  }

  fn write_line(
    &self,
    line: &Line,
    len: usize,
    pen: &mut Cell,
    link: &mut Option<NonZeroU16>,
    out: &mut Vec<u8>,
  ) {
    let mut mark = line.prompt;
    let cells = line.cells[..len].iter().filter(|cell| {
      !cell.flags.contains(Flags::WIDE_CONT)
        && !cell.flags.contains(Flags::SIZED_CONT)
    });
    for cell in cells {
      if !same_pen(cell, pen) {
        out
          .extend_from_slice(format!("\x1b[{}m", cell.sgr_report()).as_bytes());
        pen.fg = cell.fg;
        pen.bg = cell.bg;
        pen.flags = cell.flags;
        pen.underline_color = cell.underline_color;
      }

      if cell.link != *link {
        let uri = cell.link.and_then(|id| self.link_uri(id));
        out.extend_from_slice(b"\x1b]8;;");
        out.extend_from_slice(uri.unwrap_or_default().as_bytes());
        out.extend_from_slice(b"\x1b\\");
        *link = cell.link;
      }

      if let Some(run) =
        cell.sized.as_ref().and_then(|sized| sized.run.as_deref())
      {
        out.extend_from_slice(run.as_bytes());
      } else if cell.c == PLACEHOLDER {
        out.push(b' ');
      } else {
        let mut buf = [0; 4];
        out.extend_from_slice(cell.c.encode_utf8(&mut buf).as_bytes());
        if let Some(marks) = &cell.combining {
          out.extend_from_slice(marks.as_bytes());
        }
      }

      // `set_prompt_mark` marks the cursor's row, and after a soft wrap the
      // cursor stays on the previous row until the next cell prints.
      if let Some(kind) = mark.take() {
        write_prompt_mark(kind, out);
      }
    }

    if let Some(kind) = mark {
      write_prompt_mark(kind, out);
    }
    if !line.wrapped {
      if !same_pen(&Cell::default(), pen) {
        out.extend_from_slice(b"\x1b[0m");
        *pen = Cell::default();
      }
      out.extend_from_slice(b"\r\n");
    }
  }
}

fn write_prompt_mark(kind: PromptKind, out: &mut Vec<u8>) {
  let letter = match kind {
    PromptKind::PromptStart => b'A',
    PromptKind::CmdStart => b'B',
    PromptKind::OutputStart => b'C',
    PromptKind::CmdEnd => b'D',
  };
  out.extend_from_slice(b"\x1b]133;");
  out.push(letter);
  out.extend_from_slice(b"\x1b\\");
}

fn same_pen(cell: &Cell, pen: &Cell) -> bool {
  let mut flags = cell.flags;
  flags.remove(LAYOUT_FLAGS);
  let mut pen_flags = pen.flags;
  pen_flags.remove(LAYOUT_FLAGS);
  cell.fg == pen.fg
    && cell.bg == pen.bg
    && flags == pen_flags
    && cell.underline_color == pen.underline_color
}

impl Cell {
  /// Serialize a pen into the SGR parameter list that would recreate it, for a
  /// DECRQSS `m` reply. Begins with `0` (reset) so the set attributes follow a
  /// known baseline.
  pub(crate) fn sgr_report(&self) -> String {
    let mut p: Vec<String> = vec!["0".to_string()];
    let f = self.flags;
    if f.contains(Flags::BOLD) {
      p.push("1".into());
    }
    if f.contains(Flags::DIM) {
      p.push("2".into());
    }
    if f.contains(Flags::ITALIC) {
      p.push("3".into());
    }
    match self.underline() {
      Underline::None => {},
      Underline::Single => p.push("4".into()),
      Underline::Double => p.push("21".into()),
      Underline::Curly => p.push("4:3".into()),
      Underline::Dotted => p.push("4:4".into()),
      Underline::Dashed => p.push("4:5".into()),
    }
    push_blink_report(&mut p, f);
    if f.contains(Flags::REVERSE) {
      p.push("7".into());
    }
    if f.contains(Flags::HIDDEN) {
      p.push("8".into());
    }
    if f.contains(Flags::STRIKE) {
      p.push("9".into());
    }
    if f.contains(Flags::OVERLINE) {
      p.push("53".into());
    }
    push_color(&mut p, self.fg, 30, 38);
    push_color(&mut p, self.bg, 40, 48);
    if let Color::Indexed(i) = self.underline_color {
      p.push(format!("58;5;{i}"));
    } else if let Color::Rgb(r, g, b) = self.underline_color {
      p.push(format!("58;2;{r};{g};{b}"));
    }
    p.join(";")
  }
}

fn push_blink_report(params: &mut Vec<String>, flags: Flags) {
  if flags.contains(Flags::BLINK) {
    params.push("5".into());
  }
  if flags.contains(Flags::RAPID_BLINK) {
    params.push("6".into());
  }
}

/// Append the SGR parameter for `color` to `p`. `base` is the 8-colour set
/// code (30 fg / 40 bg); `ext` is the extended-colour code (38 / 48).
fn push_color(p: &mut Vec<String>, color: Color, base: u16, ext: u16) {
  match color {
    Color::Default => {},
    Color::Indexed(i) if i < 8 => p.push((base + u16::from(i)).to_string()),
    Color::Indexed(i) if i < 16 => {
      p.push((base + 60 + u16::from(i - 8)).to_string());
    },
    Color::Indexed(i) => p.push(format!("{ext};5;{i}")),
    Color::Rgb(r, g, b) => p.push(format!("{ext};2;{r};{g};{b}")),
  }
}
