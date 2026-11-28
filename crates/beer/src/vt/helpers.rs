//! VT formatting, mode, and colour parsing helpers.

use std::sync::OnceLock;

use rustix::system::uname;

use crate::{
  grid::{Cell, Flags, MouseEncoding, MouseProtocol},
  theme::{Rgb, parse_color},
};

/// Which device-attributes query is being answered.
#[derive(Clone, Copy, Debug)]
pub(super) enum DaLevel {
  Primary,
  Secondary,
  Tertiary,
}

/// Which dynamic colour an OSC 10/11/17/19 escape targets.
#[derive(Clone, Copy, Debug)]
pub(super) enum Dynamic {
  Fg,
  Bg,
  SelBg,
  SelFg,
}

/// DECRQM mode-state code: 1 = set, 2 = reset.
pub(super) const fn set_reset(on: bool) -> u8 {
  if on { 1 } else { 2 }
}

pub(super) const fn set_pen_blink(pen: &mut Cell, code: u16) -> bool {
  match code {
    5 => {
      pen.flags.remove(Flags::RAPID_BLINK);
      pen.flags.insert(Flags::BLINK);
    },
    6 => {
      pen.flags.remove(Flags::BLINK);
      pen.flags.insert(Flags::RAPID_BLINK);
    },
    25 => pen.flags.remove(Flags::BLINK.union(Flags::RAPID_BLINK)),
    _ => return false,
  }
  true
}

pub(super) const fn change_rect_blink(
  code: u16,
  set: &mut Flags,
  clear: &mut Flags,
) -> bool {
  match code {
    5 => set.insert(Flags::BLINK),
    6 => set.insert(Flags::RAPID_BLINK),
    25 => clear.insert(Flags::BLINK.union(Flags::RAPID_BLINK)),
    _ => return false,
  }
  true
}

/// Parse an OSC colour spec into an [`Rgb`].
pub(super) fn parse_spec(spec: &[u8]) -> Option<Rgb> {
  str::from_utf8(spec).ok().and_then(parse_color)
}

/// Parse a decimal palette index (0-255).
pub(super) fn parse_index(b: &[u8]) -> Option<u8> {
  str::from_utf8(b).ok()?.parse().ok()
}

pub(super) const fn rgb_tuple(rgb: Rgb) -> (u8, u8, u8) {
  (rgb.0, rgb.1, rgb.2)
}

/// Select `protocol` when a mouse mode is set, else turn reporting off.
pub(super) const fn proto(on: bool, protocol: MouseProtocol) -> MouseProtocol {
  if on { protocol } else { MouseProtocol::Off }
}

/// Whether an OSC 7 URI's host names this machine: empty, `localhost`, or our
/// hostname, compared without case and, where only one side is qualified, by
/// its first label. A shell over SSH reports its remote host, whose directory
/// is no use to a tab spawned here.
pub(super) fn is_local_host(host: &[u8]) -> bool {
  static HOSTNAME: OnceLock<Vec<u8>> = OnceLock::new();
  let ours = HOSTNAME.get_or_init(|| uname().nodename().to_bytes().to_vec());
  host_matches(host, ours)
}

fn host_matches(host: &[u8], ours: &[u8]) -> bool {
  if host.is_empty() || host.eq_ignore_ascii_case(b"localhost") {
    return true;
  }
  if host.eq_ignore_ascii_case(ours) {
    return true;
  }
  let short = |h: &[u8]| -> usize {
    h.iter().position(|&b| b == b'.').unwrap_or(h.len())
  };
  let (hs, os) = (short(host), short(ours));
  (hs == host.len() || os == ours.len())
    && host[..hs].eq_ignore_ascii_case(&ours[..os])
}

#[cfg(test)]
#[test]
fn host_matches_local_names_only() {
  assert!(host_matches(b"", b"hermes"));
  assert!(host_matches(b"LocalHost", b"hermes"));
  assert!(host_matches(b"Hermes", b"hermes"));
  assert!(host_matches(b"hermes.lan", b"hermes"));
  assert!(host_matches(b"hermes", b"hermes.lan"));
  assert!(!host_matches(b"hermes.example", b"hermes.lan"));
  assert!(!host_matches(b"apollo", b"hermes"));
}

/// Select `encoding` when its mode is set, else fall back to the default form.
pub(super) const fn enc(on: bool, encoding: MouseEncoding) -> MouseEncoding {
  if on { encoding } else { MouseEncoding::X10 }
}
