//! Daemon-mode's IPC is a small length-prefixed protocol over a Unix socket.
//!
//! The server (`--server`) hosts terminal windows in one process; a thin client
//! forwards its working directory and environment, then blocks until its window
//! closes and exits with the same status. The framing is deliberately tiny: one
//! length-prefixed request from client to server, then a one-byte exit status
//! back when that window closes, optionally followed by an error message.

use std::{
  env,
  fs,
  io::{self, Read, Write},
  num::NonZeroU32,
  os::unix::{
    fs::{FileTypeExt, MetadataExt, PermissionsExt},
    io::{FromRawFd, RawFd},
    net::{UnixListener, UnixStream},
  },
  path::{Path, PathBuf},
  process,
};

/// Upper bound on a request frame, so a bad client cannot make us allocate
/// wildly.
const MAX_REQUEST: usize = 1 << 20;

/// A request from a client to the server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Request {
  /// Open a window, or bring back a parked one.
  Open(OpenRequest),
  /// Describe the windows kept under `restore-sessions`.
  List,
}

/// A request to open a window in the server.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct OpenRequest {
  /// Directory the child shell starts in (the client's cwd); `None` inherits.
  pub cwd:      Option<String>,
  /// Environment for the child shell (the client's environment).
  pub env:      Vec<(String, String)>,
  /// Window title override; `None` uses the server's configured title.
  pub title:    Option<String>,
  /// Window `app_id` override; `None` uses the server's configured app-id.
  pub app_id:   Option<String>,
  /// Command and arguments to execute; empty starts the login shell.
  pub command:  Vec<String>,
  /// Keep the window open after the child exits.
  pub hold:     bool,
  /// Bring back a window closed under `restore-sessions` instead of starting
  /// a shell, counting from 1 for the newest.
  pub reattach: Option<NonZeroU32>,
}

/// The daemon socket for the selected graphical session.
///
/// Daemon IPC carries a client's environment and starts a shell as the server,
/// so it must live in the user's private runtime directory rather than a
/// shared temp directory.
///
/// # Errors
///
/// Fails if `XDG_RUNTIME_DIR` is unset/empty or does not resolve to a private,
/// user-owned directory, or if `instance` is not a socket name.
#[expect(
  clippy::absolute_paths,
  reason = "daemon discovery intentionally uses the process environment and \
            runtime directory"
)]
fn socket_path(instance: &str) -> io::Result<PathBuf> {
  let dir = std::env::var_os("XDG_RUNTIME_DIR")
    .filter(|value| !value.is_empty())
    .map(PathBuf::from)
    .ok_or_else(|| {
      io::Error::new(
        io::ErrorKind::NotFound,
        "XDG_RUNTIME_DIR is required for daemon IPC",
      )
    })?;
  let metadata = fs::metadata(&dir)?;
  if !metadata.is_dir()
    || metadata.uid() != rustix::process::getuid().as_raw()
    || metadata.mode() & 0o077 != 0
  {
    return Err(io::Error::new(
      io::ErrorKind::PermissionDenied,
      "XDG_RUNTIME_DIR must be a private directory owned by this user",
    ));
  }
  socket_path_in(&dir, instance)
}

/// Bind the daemon listener with owner-only access, replacing only a stale
/// socket at its exact path.
///
/// # Errors
///
/// Fails if the runtime path cannot be resolved, a live server already owns the
/// socket, or the bind/permission calls fail.
#[expect(
  unsafe_code,
  reason = "systemd socket activation transfers ownership of fd 3"
)]
pub fn bind_listener(
  instance: &str,
) -> io::Result<(UnixListener, Option<PathBuf>)> {
  if let Some(fd) = activation_fd(
    process::id(),
    env::var("LISTEN_PID").ok().as_deref(),
    env::var("LISTEN_FDS").ok().as_deref(),
  )? {
    // SAFETY: systemd's socket-activation contract transfers fd 3 to this
    // process. We accept exactly one descriptor and take ownership once.
    let listener = unsafe { UnixListener::from_raw_fd(fd) };
    return Ok((listener, None));
  }
  let path = socket_path(instance)?;
  let listener = bind_listener_at(&path)?;
  Ok((listener, Some(path)))
}

fn activation_fd(
  pid: u32,
  listen_pid: Option<&str>,
  listen_fds: Option<&str>,
) -> io::Result<Option<RawFd>> {
  let Some(raw_pid) = listen_pid else {
    return Ok(None);
  };
  let parsed_pid = raw_pid.parse::<u32>().map_err(|_| {
    io::Error::new(io::ErrorKind::InvalidInput, "invalid LISTEN_PID")
  })?;
  if parsed_pid != pid {
    return Ok(None);
  }
  match listen_fds.unwrap_or("0").parse::<u32>() {
    Ok(0) => Ok(None),
    Ok(1) => Ok(Some(3)),
    Ok(_) => {
      Err(io::Error::new(
        io::ErrorKind::InvalidInput,
        "beer accepts exactly one activated socket",
      ))
    },
    Err(_) => {
      Err(io::Error::new(
        io::ErrorKind::InvalidInput,
        "invalid LISTEN_FDS",
      ))
    },
  }
}

fn socket_path_in(dir: &Path, instance: &str) -> io::Result<PathBuf> {
  if instance.is_empty() || instance.contains('/') {
    return Err(io::Error::new(
      io::ErrorKind::InvalidInput,
      "daemon instance must be a socket name",
    ));
  }
  Ok(dir.join(format!("beer-{instance}.sock")))
}

fn bind_listener_at(path: &Path) -> io::Result<UnixListener> {
  match UnixStream::connect(path) {
    Ok(_) => {
      return Err(io::Error::new(
        io::ErrorKind::AddrInUse,
        format!("a beer server is already running at {}", path.display()),
      ));
    },
    Err(err)
      if matches!(
        err.kind(),
        io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
      ) => {},
    Err(err) => return Err(err),
  }
  match fs::symlink_metadata(path) {
    Ok(metadata) if metadata.file_type().is_socket() => fs::remove_file(path)?,
    Ok(_) => {
      return Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        format!("refusing to replace non-socket {}", path.display()),
      ));
    },
    Err(err) if err.kind() == io::ErrorKind::NotFound => {},
    Err(err) => return Err(err),
  }
  let listener = UnixListener::bind(path)?;
  restrict_socket_permissions(path)?;
  Ok(listener)
}

fn restrict_socket_permissions(path: &Path) -> io::Result<()> {
  fs::set_permissions(path, fs::Permissions::from_mode(0o600))
}

impl Request {
  /// Encode as a length-prefixed frame: a big-endian `u32` body length, then
  /// the body. Body layout: `[u32 cwd_len][cwd utf8] [u32 env_count]` then
  /// `env_count` pairs of `[u32 klen][k][u32 vlen][v]`, then the optional
  /// `title`, `app_id`, command, hold, `[u32 reattach]` and list fields. The
  /// trailing fields are appended so an older server that stops after the env
  /// pairs simply ignores them.
  #[must_use]
  pub fn encode(&self) -> Vec<u8> {
    match self {
      Self::Open(open) => encode(open, false),
      Self::List => encode(&OpenRequest::default(), true),
    }
  }

  /// Parse a frame body (the bytes after the length prefix) into a request.
  /// Truncated or malformed input yields `None`.
  #[must_use]
  pub fn decode(buf: &[u8]) -> Option<Self> {
    let mut rest = buf;
    let cwd_bytes = take_bytes(&mut rest)?;
    // An empty cwd field means "inherit"; non-UTF-8 also degrades to inherit.
    let cwd = if cwd_bytes.is_empty() {
      None
    } else {
      Some(String::from_utf8(cwd_bytes.to_vec()).ok()?)
    };
    let count = take_u32(&mut rest)? as usize;
    // Reject an impossible pair count before reserving.
    if count > buf.len() {
      return None;
    }
    let mut env = Vec::with_capacity(count);
    for _ in 0..count {
      let k = String::from_utf8(take_bytes(&mut rest)?.to_vec()).ok()?;
      let v = String::from_utf8(take_bytes(&mut rest)?.to_vec()).ok()?;
      env.push((k, v));
    }
    // Older clients stop here; the title/app-id fields are optional trailers.
    let title = take_optional_str(&mut rest);
    let app_id = take_optional_str(&mut rest);
    let command = take_optional_strings(&mut rest)?;
    let hold = take_flag(&mut rest);
    let reattach = take_u32(&mut rest).and_then(NonZeroU32::new);
    if take_flag(&mut rest) {
      return Some(Self::List);
    }
    Some(Self::Open(OpenRequest {
      cwd,
      env,
      title,
      app_id,
      command,
      hold,
      reattach,
    }))
  }
}

#[expect(
  clippy::cast_possible_truncation,
  reason = "the IPC wire format deliberately uses u32 length fields"
)]
fn encode(open: &OpenRequest, list: bool) -> Vec<u8> {
  let mut body = Vec::new();
  put_bytes(&mut body, open.cwd.as_deref().unwrap_or("").as_bytes());
  put_u32(&mut body, open.env.len() as u32);
  for (k, v) in &open.env {
    put_bytes(&mut body, k.as_bytes());
    put_bytes(&mut body, v.as_bytes());
  }
  put_bytes(&mut body, open.title.as_deref().unwrap_or("").as_bytes());
  put_bytes(&mut body, open.app_id.as_deref().unwrap_or("").as_bytes());
  put_u32(&mut body, open.command.len() as u32);
  for arg in &open.command {
    put_bytes(&mut body, arg.as_bytes());
  }
  body.push(u8::from(open.hold));
  put_u32(&mut body, open.reattach.map_or(0, NonZeroU32::get));
  body.push(u8::from(list));
  let mut frame = Vec::with_capacity(body.len() + 4);
  put_u32(&mut frame, body.len() as u32);
  frame.extend_from_slice(&body);
  frame
}

/// Client: connect to a running server, send `req`, and block until the server
/// sends the one-byte exit status. Returns that status and any error message
/// the server sent after it.
///
/// # Errors
///
/// Returns an error if no server is listening.
pub fn run_client(
  req: &OpenRequest,
  instance: &str,
) -> io::Result<(u8, String)> {
  let mut stream = UnixStream::connect(socket_path(instance)?)?;
  stream.write_all(&encode(req, false))?;
  let mut code = [0u8; 1];
  match stream.read_exact(&mut code) {
    Ok(()) => {},
    // The server closed without a status (e.g. window killed), treat as ok.
    Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => {
      return Ok((0, String::new()));
    },
    Err(e) => return Err(e),
  }
  let mut message = String::new();
  stream.read_to_string(&mut message)?;
  Ok((code[0], message))
}

/// Client: ask a running server to describe its kept windows.
///
/// # Errors
///
/// Returns an error if no server is listening.
pub fn list(instance: &str) -> io::Result<String> {
  let mut stream = UnixStream::connect(socket_path(instance)?)?;
  stream.write_all(&Request::List.encode())?;
  let mut text = String::new();
  stream.read_to_string(&mut text)?;
  Ok(text)
}

/// Incrementally read one request frame from a non-blocking client stream.
#[derive(Debug, Default)]
pub struct RequestReader {
  len:       [u8; 4],
  len_read:  usize,
  body:      Option<Vec<u8>>,
  body_read: usize,
}

impl RequestReader {
  /// Consume available bytes. `Ok(None)` means the frame is incomplete.
  ///
  /// # Errors
  ///
  /// Fails on an I/O error from `reader` or if the announced frame length
  /// exceeds the maximum request size.
  pub fn read_from<R: Read>(
    &mut self,
    mut stream: R,
  ) -> io::Result<Option<Request>> {
    loop {
      if self.len_read < self.len.len() {
        match stream.read(&mut self.len[self.len_read..]) {
          Ok(0) => return Err(io::Error::from(io::ErrorKind::UnexpectedEof)),
          Ok(n) => self.len_read += n,
          Err(err) if err.kind() == io::ErrorKind::WouldBlock => {
            return Ok(None);
          },
          Err(err) => return Err(err),
        }
        continue;
      }

      if self.body.is_none() {
        let len = u32::from_be_bytes(self.len) as usize;
        if len > MAX_REQUEST {
          return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "request too large",
          ));
        }
        self.body = Some(vec![0; len]);
      }

      let Some(body) = self.body.as_mut() else {
        return Err(io::Error::new(
          io::ErrorKind::InvalidData,
          "request body was not initialized",
        ));
      };
      if self.body_read == body.len() {
        return Request::decode(body).map(Some).ok_or_else(|| {
          io::Error::new(io::ErrorKind::InvalidData, "malformed request")
        });
      }
      match stream.read(&mut body[self.body_read..]) {
        Ok(0) => return Err(io::Error::from(io::ErrorKind::UnexpectedEof)),
        Ok(n) => self.body_read += n,
        Err(err) if err.kind() == io::ErrorKind::WouldBlock => return Ok(None),
        Err(err) => return Err(err),
      }
    }
  }
}

/// Server: send the final exit status to a client and drop the connection.
pub fn send_exit(mut stream: UnixStream, code: u8) {
  let _ = stream.write_all(&[code]);
}

/// Server: fail a client's request with `message` for its stderr.
pub fn send_error(stream: UnixStream, message: &str) {
  send_text(stream, &[&[1], message.as_bytes()].concat());
}

/// Server: answer a [`Request::List`] and drop the connection.
pub fn send_list(stream: UnixStream, text: &str) {
  send_text(stream, text.as_bytes());
}

fn send_text(mut stream: UnixStream, bytes: &[u8]) {
  if stream.set_nonblocking(false).is_ok() {
    let _ = stream.write_all(bytes);
  }
}

fn put_u32(buf: &mut Vec<u8>, v: u32) {
  buf.extend_from_slice(&v.to_be_bytes());
}

#[expect(
  clippy::cast_possible_truncation,
  reason = "the IPC wire format deliberately uses u32 length fields"
)]
fn put_bytes(buf: &mut Vec<u8>, data: &[u8]) {
  put_u32(buf, data.len() as u32);
  buf.extend_from_slice(data);
}

/// Read a big-endian `u32` off the front of `buf`, advancing it.
fn take_u32(buf: &mut &[u8]) -> Option<u32> {
  let (head, tail) = buf.split_at_checked(4)?;
  *buf = tail;
  Some(u32::from_be_bytes([head[0], head[1], head[2], head[3]]))
}

/// Read an optional trailing flag byte, `false` when an older client omitted
/// it.
const fn take_flag(buf: &mut &[u8]) -> bool {
  let Some((&byte, tail)) = buf.split_first() else {
    return false;
  };
  *buf = tail;
  byte != 0
}

/// Read an optional trailing string field: `None` when the buffer is exhausted
/// (an older client omitted it) or the field is empty or invalid UTF-8.
fn take_optional_str(buf: &mut &[u8]) -> Option<String> {
  if buf.is_empty() {
    return None;
  }
  let bytes = take_bytes(buf)?;
  if bytes.is_empty() {
    return None;
  }
  String::from_utf8(bytes.to_vec()).ok()
}

fn take_optional_strings(buf: &mut &[u8]) -> Option<Vec<String>> {
  if buf.is_empty() {
    return Some(Vec::new());
  }
  let count = take_u32(buf)? as usize;
  if count > buf.len() {
    return None;
  }
  let mut strings = Vec::with_capacity(count);
  for _ in 0..count {
    strings.push(String::from_utf8(take_bytes(buf)?.to_vec()).ok()?);
  }
  Some(strings)
}

/// Read a length-prefixed byte slice off the front of `buf`, advancing it.
fn take_bytes<'a>(buf: &mut &'a [u8]) -> Option<&'a [u8]> {
  let n = take_u32(buf)? as usize;
  let (head, tail) = buf.split_at_checked(n)?;
  *buf = tail;
  Some(head)
}

#[cfg(test)]
mod tests {
  use super::*;

  #[derive(Default)]
  struct NonblockingReader {
    bytes: Vec<u8>,
    pos:   usize,
  }

  impl NonblockingReader {
    fn push(&mut self, bytes: &[u8]) {
      self.bytes.extend_from_slice(bytes);
    }
  }

  impl Read for NonblockingReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
      let Some(available) = self.bytes.get(self.pos..) else {
        return Err(io::Error::from(io::ErrorKind::WouldBlock));
      };
      if available.is_empty() {
        return Err(io::Error::from(io::ErrorKind::WouldBlock));
      }
      let len = buf.len().min(available.len());
      buf[..len].copy_from_slice(&available[..len]);
      self.pos += len;
      Ok(len)
    }
  }

  fn round_trip(req: &OpenRequest) {
    let request = Request::Open(req.clone());
    let frame = request.encode();
    // The frame is a u32 length prefix followed by the body.
    let len =
      u32::from_be_bytes([frame[0], frame[1], frame[2], frame[3]]) as usize;
    assert_eq!(len, frame.len() - 4);
    assert_eq!(Request::decode(&frame[4..]), Some(request));
  }

  #[test]
  fn empty_request_round_trips() {
    round_trip(&OpenRequest::default());
  }

  #[test]
  fn cwd_only_round_trips() {
    round_trip(&OpenRequest {
      cwd: Some("/home/user/project".into()),
      env: Vec::new(),
      ..Default::default()
    });
  }

  #[test]
  fn env_only_round_trips() {
    round_trip(&OpenRequest {
      cwd: None,
      env: vec![
        ("TERM".into(), "beer".into()),
        ("PATH".into(), "/bin".into()),
      ],
      ..Default::default()
    });
  }

  #[test]
  fn cwd_and_env_round_trip() {
    round_trip(&OpenRequest {
      cwd: Some("/tmp".into()),
      env: vec![("KEY".into(), "value with spaces".into())],
      ..Default::default()
    });
  }

  #[test]
  fn title_and_app_id_round_trip() {
    round_trip(&OpenRequest {
      cwd:      None,
      env:      Vec::new(),
      title:    Some("build".into()),
      app_id:   Some("dev.notashelf.beer.build".into()),
      command:  vec!["sh".into(), "-c".into(), "exit 7".into()],
      hold:     true,
      reattach: NonZeroU32::new(2),
    });
  }

  #[test]
  fn old_frame_without_trailers_decodes() {
    // A frame carrying only cwd + env (an older client) decodes with no
    // title/app-id override rather than failing.
    let mut body = Vec::new();
    put_bytes(&mut body, b"/tmp");
    put_u32(&mut body, 0);
    let Some(Request::Open(decoded)) = Request::decode(&body) else {
      panic!("an old frame must decode as an open request");
    };
    assert_eq!(decoded.cwd.as_deref(), Some("/tmp"));
    assert_eq!(decoded.title, None);
    assert_eq!(decoded.app_id, None);
    assert!(decoded.command.is_empty());
    assert!(!decoded.hold);
  }

  #[test]
  fn activation_accepts_exactly_one_matching_descriptor() {
    assert_eq!(activation_fd(42, Some("42"), Some("1")).unwrap(), Some(3));
    assert_eq!(activation_fd(42, Some("41"), Some("1")).unwrap(), None);
    assert!(activation_fd(42, Some("42"), Some("2")).is_err());
  }

  #[test]
  fn decode_rejects_truncated() {
    let frame = Request::Open(OpenRequest {
      cwd: Some("/tmp".into()),
      env: vec![("A".into(), "B".into())],
      ..Default::default()
    })
    .encode();
    // Chop into the required cwd/env region; decode must reject rather than
    // panic. (Truncating only the optional trailer instead degrades to None
    // overrides, covered by `old_frame_without_trailers_decodes`.)
    assert_eq!(Request::decode(&frame[4..frame.len() - 20]), None);
    assert_eq!(Request::decode(&[0, 0, 0]), None);
  }

  #[test]
  fn request_reader_waits_for_a_complete_nonblocking_frame() {
    let request = Request::Open(OpenRequest {
      cwd: Some("/tmp".into()),
      env: vec![("TERM".into(), "beer".into())],
      ..Default::default()
    });
    let frame = request.encode();
    let mut stream = NonblockingReader::default();
    stream.push(&frame[..2]);

    let mut reader = RequestReader::default();
    assert_eq!(reader.read_from(&mut stream).unwrap(), None);

    stream.push(&frame[2..]);
    assert_eq!(reader.read_from(&mut stream).unwrap(), Some(request));
  }

  #[test]
  fn request_reader_rejects_an_oversized_frame_before_allocating() {
    let mut stream = NonblockingReader::default();
    stream.push(
      &(u32::try_from(MAX_REQUEST).unwrap_or(u32::MAX) + 1).to_be_bytes(),
    );

    let err = RequestReader::default().read_from(&mut stream).unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::InvalidData);
  }

  #[test]
  fn socket_name_rejects_path_separators() {
    let err =
      socket_path_in(Path::new("/run/user/1000"), "../other").unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
  }

  #[test]
  #[expect(
    clippy::absolute_paths,
    reason = "the test intentionally exercises host filesystem metadata and \
              temporary paths"
  )]
  fn socket_permission_helper_is_owner_only() {
    use std::os::unix::fs::MetadataExt as _;

    let path = std::env::temp_dir().join(format!(
      "beer-ipc-test-{}-{}",
      std::process::id(),
      std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos(),
    ));
    fs::File::create(&path).unwrap();
    restrict_socket_permissions(&path).unwrap();

    assert_eq!(fs::metadata(&path).unwrap().mode() & 0o777, 0o600);

    fs::remove_file(path).unwrap();
  }
}
