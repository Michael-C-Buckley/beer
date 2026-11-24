use std::{
  fs::File,
  io::{self, ErrorKind, Read as _, Write},
  os::fd::{AsFd, BorrowedFd, OwnedFd},
  sync::Arc,
};

use beer_window::WindowId;
use calloop::{Interest, LoopHandle, Mode, PostAction, generic::Generic};
use rustix::{
  fs::{OFlags, fcntl_getfl, fcntl_setfl},
  io::Errno,
  pipe::{PipeFlags, pipe_with},
};

use crate::state::WaylandState;

const MAX_SELECTION_BYTES: usize = 16 * 1024 * 1024;

pub(super) fn receive_paste(
  loop_handle: &LoopHandle<'static, WaylandState>,
  id: WindowId,
  primary: bool,
  receive: impl FnOnce(BorrowedFd<'_>),
) {
  let (read_end, write_end) = match open_paste_pipe() {
    Ok(pipe) => pipe,
    Err(err) => {
      tracing::warn!("create paste pipe: {err}");
      return;
    },
  };

  let source = Generic::new(File::from(read_end), Interest::READ, Mode::Level);
  let mut data = Vec::new();
  let registration =
    loop_handle.insert_source(source, move |_, file, state| {
      let mut chunk = [0u8; 4096];
      let action = match file.as_ref().read(&mut chunk) {
        Ok(0) => {
          state.app.on_paste(&mut state.plat, id, &data, primary);
          PostAction::Remove
        },
        Ok(bytes_read) => {
          if append_selection(&mut data, &chunk[..bytes_read]) {
            PostAction::Continue
          } else {
            tracing::warn!("selection exceeds {MAX_SELECTION_BYTES} bytes");
            PostAction::Remove
          }
        },
        Err(err) if retryable(&err) => PostAction::Continue,
        Err(err) => {
          tracing::warn!("read paste pipe: {err}");
          PostAction::Remove
        },
      };
      Ok(action)
    });
  if let Err(err) = registration {
    tracing::warn!("register paste pipe: {err}");
    return;
  }

  // Register the reader before requesting data. Drop our copy of the write
  // end after the request so the reader can observe the sender closing it.
  receive(write_end.as_fd());
}

#[expect(
  clippy::rc_buffer,
  reason = "share the owned selection without reallocating or copying its text"
)]
pub(super) fn send_selection(
  loop_handle: &LoopHandle<'static, WaylandState>,
  text: Arc<String>,
  fd: OwnedFd,
) {
  if let Err(err) = make_nonblocking(&fd) {
    tracing::warn!("make selection pipe nonblocking: {err}");
    return;
  }

  let source = Generic::new(File::from(fd), Interest::WRITE, Mode::Level);
  let mut offset = 0;
  let registration = loop_handle.insert_source(source, move |_, file, _| {
    let mut writer = file.as_ref();
    match write_selection(&mut writer, text.as_bytes(), &mut offset) {
      Ok(action) => Ok(action),
      Err(err) => {
        tracing::warn!("write selection pipe: {err}");
        Ok(PostAction::Remove)
      },
    }
  });
  if let Err(err) = registration {
    tracing::warn!("register selection pipe: {err}");
  }
}

fn open_paste_pipe() -> Result<(OwnedFd, OwnedFd), Errno> {
  let (read_end, write_end) = pipe_with(PipeFlags::CLOEXEC)?;
  // Keep the write end blocking for the selection owner.
  make_nonblocking(&read_end)?;
  Ok((read_end, write_end))
}

fn make_nonblocking(fd: &OwnedFd) -> Result<(), Errno> {
  fcntl_setfl(fd, fcntl_getfl(fd)? | OFlags::NONBLOCK)
}

fn retryable(err: &io::Error) -> bool {
  matches!(err.kind(), ErrorKind::Interrupted | ErrorKind::WouldBlock)
}

fn append_selection(data: &mut Vec<u8>, chunk: &[u8]) -> bool {
  if data.len().saturating_add(chunk.len()) > MAX_SELECTION_BYTES {
    return false;
  }
  data.extend_from_slice(chunk);
  true
}

fn write_selection(
  writer: &mut impl Write,
  text: &[u8],
  offset: &mut usize,
) -> io::Result<PostAction> {
  if text.is_empty() {
    return Ok(PostAction::Remove);
  }

  let written = match writer.write(&text[*offset..]) {
    Ok(0) => return Err(ErrorKind::WriteZero.into()),
    Ok(written) => written,
    Err(err) if retryable(&err) => return Ok(PostAction::Continue),
    Err(err) => return Err(err),
  };
  *offset += written;

  Ok(if *offset == text.len() {
    PostAction::Remove
  } else {
    PostAction::Continue
  })
}

#[cfg(test)]
mod tests {
  use std::io::{self, ErrorKind, Write};

  use calloop::PostAction;

  use super::{MAX_SELECTION_BYTES, append_selection, write_selection};

  #[derive(Default)]
  struct PartialWriter {
    bytes: Vec<u8>,
    error: Option<ErrorKind>,
  }

  impl Write for PartialWriter {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
      if let Some(error) = self.error.take() {
        return Err(error.into());
      }
      let len = bytes.len().min(2);
      self.bytes.extend_from_slice(&bytes[..len]);
      Ok(len)
    }

    fn flush(&mut self) -> io::Result<()> {
      Ok(())
    }
  }

  #[test]
  fn selection_limit_is_inclusive() {
    let mut data = Vec::with_capacity(MAX_SELECTION_BYTES);
    data.resize(MAX_SELECTION_BYTES - 1, 0);
    assert!(!append_selection(&mut data, &[1, 2]));
    assert!(append_selection(&mut data, &[3]));
    assert!(!append_selection(&mut data, &[4]));
    assert_eq!(data.len(), MAX_SELECTION_BYTES);
    assert_eq!(data.last(), Some(&3));
  }

  #[test]
  fn writer_resumes_partial_transfers() -> io::Result<()> {
    let mut writer = PartialWriter::default();
    let mut offset = 0;
    assert_eq!(
      write_selection(&mut writer, b"hello", &mut offset)?,
      PostAction::Continue
    );
    for error in [ErrorKind::WouldBlock, ErrorKind::Interrupted] {
      writer.error = Some(error);
      assert_eq!(
        write_selection(&mut writer, b"hello", &mut offset)?,
        PostAction::Continue
      );
      assert_eq!(writer.bytes, b"he");
    }
    assert_eq!(
      write_selection(&mut writer, b"hello", &mut offset)?,
      PostAction::Continue
    );
    assert_eq!(
      write_selection(&mut writer, b"hello", &mut offset)?,
      PostAction::Remove
    );
    assert_eq!(writer.bytes, b"hello");
    Ok(())
  }

  #[test]
  fn writer_stops_on_empty_or_failure() {
    let mut buffer = &mut [][..];
    let mut offset = 0;
    assert_eq!(
      write_selection(&mut buffer, b"", &mut offset).map_err(|err| err.kind()),
      Ok(PostAction::Remove)
    );
    assert_eq!(
      write_selection(&mut buffer, b"text", &mut offset)
        .map_err(|err| err.kind()),
      Err(ErrorKind::WriteZero)
    );
    let mut writer = PartialWriter {
      error: Some(ErrorKind::BrokenPipe),
      ..Default::default()
    };
    assert_eq!(
      write_selection(&mut writer, b"text", &mut offset)
        .map_err(|err| err.kind()),
      Err(ErrorKind::BrokenPipe)
    );
    assert_eq!(offset, 0);
  }
}
