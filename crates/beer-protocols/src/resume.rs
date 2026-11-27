//! Program Resume reports (`OSC 7577`, revision 0.5): a program tells the
//! terminal the command that brings it back after a restart, authenticated
//! by a per-pty token the terminal put in its environment.

use sha2::{Digest as _, Sha256};

use crate::codec::base64_decode;

/// Reports longer than this are ignored, so a stale record survives them.
pub const MAX_REPORT: usize = 4096;
/// Most `argv` elements a report may carry.
pub const MAX_ARGV: usize = 256;
/// How far a report's `time` may be from the terminal's clock, in seconds.
pub const TIME_WINDOW: u64 = 60;

/// What a verified report asks for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Request {
  /// Resume `pid` with `argv`, in `cwd` when the report names one.
  Set {
    argv: Vec<String>,
    cwd:  Option<String>,
  },
  /// Forget `pid`'s record.
  Clear,
}

/// A report that passed every check, from process `pid` at `time`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Report {
  pub pid:     u32,
  pub time:    u64,
  pub request: Request,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Verdict {
  /// Unauthenticated, stale or oversized, so it must change nothing.
  Ignored,
  /// Authentic but malformed, so `pid`'s records must go.
  Rejected {
    pid: Option<u32>,
  },
  Accepted(Report),
}

/// Check the body of an `OSC 7577` report against the pty's `token` at Unix
/// time `now`.
#[must_use]
pub fn verify(body: &[u8], token: &str, now: u64) -> Verdict {
  if body.len() > MAX_REPORT {
    return Verdict::Ignored;
  }
  let Some(split) = body.windows(5).rposition(|window| window == b":mac=")
  else {
    return Verdict::Ignored;
  };
  let (signed, mac) = (&body[..split], &body[split + 5..]);
  let mut hasher = Sha256::new();
  hasher.update(signed);
  hasher.update(b":");
  hasher.update(token.as_bytes());
  if mac != hex(&hasher.finalize()).as_bytes() {
    return Verdict::Ignored;
  }
  let Ok(signed) = str::from_utf8(signed) else {
    return Verdict::Ignored;
  };
  let pairs: Option<Vec<(&str, &str)>> =
    signed.split(':').map(|pair| pair.split_once('=')).collect();
  let time = pairs
    .as_deref()
    .and_then(|pairs| pairs.iter().find(|(key, _)| *key == "time"))
    .and_then(|(_, value)| number(value));
  if time.is_none_or(|time| time.abs_diff(now) > TIME_WINDOW) {
    return Verdict::Ignored;
  }
  let pid = pairs
    .as_deref()
    .and_then(|pairs| pairs.iter().find(|(key, _)| *key == "pid"))
    .and_then(|(_, value)| number(value))
    .and_then(|pid| u32::try_from(pid).ok());
  match parse(pairs.as_deref()) {
    Some(request) => {
      let (Some(pid), Some(time)) = (pid, time) else {
        return Verdict::Rejected { pid };
      };
      Verdict::Accepted(Report { pid, time, request })
    },
    None => Verdict::Rejected { pid },
  }
}

/// The request in a report's pairs, or `None` when any rule fails.
fn parse(pairs: Option<&[(&str, &str)]>) -> Option<Request> {
  let pairs = pairs?;
  let mut argv = None;
  let mut cwd = None;
  let mut clear = false;
  for (idx, &(key, value)) in pairs.iter().enumerate() {
    let valid_key =
      !key.is_empty() && key.bytes().all(|b| b.is_ascii_lowercase());
    let valid_value = value.bytes().all(|b| {
      b.is_ascii_alphanumeric()
        || matches!(b, b'_' | b'.' | b',' | b'+' | b'/' | b'=' | b'-')
    });
    if !valid_key
      || !valid_value
      || pairs[..idx].iter().any(|(seen, _)| *seen == key)
    {
      return None;
    }
    match key {
      "argv" => {
        let elements =
          value.split(',').map(text).collect::<Option<Vec<_>>>()?;
        let program = elements.first()?;
        let bare = !program.contains('/');
        if elements.len() > MAX_ARGV
          || program.is_empty()
          || (bare && program.starts_with('-'))
          || (!bare && !program.starts_with('/'))
        {
          return None;
        }
        argv = Some(elements);
      },
      "cwd" => {
        let dir = text(value)?;
        if !dir.starts_with('/') {
          return None;
        }
        cwd = Some(dir);
      },
      "clear" if value == "1" => clear = true,
      "clear" => return None,
      "need" => {
        let known = ["pid", "time", "argv", "cwd", "clear", "need"];
        if !value.split(',').all(|name| known.contains(&name)) {
          return None;
        }
      },
      _ => {},
    }
  }
  match (argv, clear) {
    (Some(argv), false) => Some(Request::Set { argv, cwd }),
    (None, true) if cwd.is_none() => Some(Request::Clear),
    _ => None,
  }
}

/// A decimal with no leading zero, as `pid` and `time` require.
fn number(value: &str) -> Option<u64> {
  if value.starts_with('0') || !value.bytes().all(|b| b.is_ascii_digit()) {
    return None;
  }
  value.parse().ok()
}

/// One base64 element decoded to text free of C0, DEL and C1 controls.
fn text(value: &str) -> Option<String> {
  let padded = value.trim_end_matches('=');
  if value.len() - padded.len() > 2
    || (padded.len() != value.len() && !value.len().is_multiple_of(4))
  {
    return None;
  }
  let decoded = String::from_utf8(base64_decode(value.as_bytes())?).ok()?;
  (!decoded.chars().any(char::is_control)).then_some(decoded)
}

fn hex(bytes: &[u8]) -> String {
  use std::fmt::Write as _;
  bytes
    .iter()
    .fold(String::with_capacity(64), |mut out, byte| {
      let _ = write!(out, "{byte:02x}");
      out
    })
}
