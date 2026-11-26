//! Shared-memory buffer lifetime and surface commits.

use std::{
  io::{self, ErrorKind},
  os::fd::AsFd as _,
};

use beer_window::{Frame, WindowId};
use memmap2::{MmapMut, MmapOptions};
use rustix::fs::{
  MemfdFlags,
  SealFlags,
  fcntl_add_seals,
  ftruncate,
  memfd_create,
};
use wayland_client::{
  Connection,
  Dispatch,
  QueueHandle,
  delegate_noop,
  protocol::{
    wl_buffer::{self, WlBuffer},
    wl_callback::{self, WlCallback},
    wl_shm::{self, WlShm},
    wl_shm_pool::WlShmPool,
  },
};

use crate::state::{Platform, WaylandState};

const MAX_BUFFERS: usize = 3;
const ARGB_BYTES_PER_PIXEL: i32 = 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BufferState {
  Fresh,
  Available,
  Busy,
  /// In use by the compositor, but no longer the right size for this window.
  Retired,
}

impl BufferState {
  const fn available(self) -> bool {
    matches!(self, Self::Fresh | Self::Available)
  }
}

#[derive(Clone, Copy, Debug)]
struct FrameLayout {
  dims:   (i32, i32),
  stride: i32,
  bytes:  i32,
}

impl FrameLayout {
  fn new((width, height): (u32, u32)) -> io::Result<Self> {
    if width == 0 || height == 0 {
      return Err(io::Error::new(
        ErrorKind::InvalidInput,
        "frame dimensions must be nonzero",
      ));
    }
    let out_of_range = || {
      io::Error::new(
        ErrorKind::InvalidInput,
        "frame exceeds wl_shm size limits",
      )
    };
    let width = i32::try_from(width).map_err(|_| out_of_range())?;
    let height = i32::try_from(height).map_err(|_| out_of_range())?;
    let stride = width
      .checked_mul(ARGB_BYTES_PER_PIXEL)
      .ok_or_else(out_of_range)?;
    let bytes = stride.checked_mul(height).ok_or_else(out_of_range)?;
    Ok(Self {
      dims: (width, height),
      stride,
      bytes,
    })
  }

  fn matches_size(self, dimensions: (u32, u32)) -> bool {
    let (width, height) = self.dims;
    (width.cast_unsigned(), height.cast_unsigned()) == dimensions
  }
}

#[derive(Debug)]
struct FrameBuffer {
  proxy:  WlBuffer,
  pixels: MmapMut,
  id:     u64,
  state:  BufferState,
}

impl FrameBuffer {
  #[expect(unsafe_code, reason = "wl_shm buffers require file-backed mappings")]
  fn new(
    shm: &WlShm,
    qh: &QueueHandle<WaylandState>,
    window: WindowId,
    id: u64,
    layout: FrameLayout,
  ) -> io::Result<Self> {
    let FrameLayout {
      dims: (width, height),
      stride,
      bytes,
    } = layout;
    let len = usize::try_from(bytes).map_err(io::Error::other)?;
    let fd = memfd_create(
      c"beer-shm",
      MemfdFlags::CLOEXEC | MemfdFlags::ALLOW_SEALING,
    )?;
    ftruncate(&fd, u64::try_from(bytes).map_err(io::Error::other)?)?;
    fcntl_add_seals(
      &fd,
      SealFlags::SHRINK | SealFlags::GROW | SealFlags::SEAL,
    )?;

    // SAFETY: The sealed memfd cannot change size. We write only before
    // attaching the buffer or after the compositor has released it.
    let pixels = unsafe { MmapOptions::new().len(len).map_mut(&fd)? };
    let pool = shm.create_pool(fd.as_fd(), bytes, qh, ());
    let proxy = pool.create_buffer(
      0,
      width,
      height,
      stride,
      wl_shm::Format::Argb8888,
      qh,
      (window, id),
    );

    // The compositor's buffer keeps the backing pool alive.
    pool.destroy();
    Ok(Self {
      proxy,
      pixels,
      id,
      state: BufferState::Fresh,
    })
  }
}

impl Drop for FrameBuffer {
  fn drop(&mut self) {
    self.proxy.destroy();
  }
}

#[derive(Debug, Default)]
pub struct FrameRing {
  buffers: Vec<FrameBuffer>,
  layout:  Option<FrameLayout>,
  next_id: u64,
}

impl FrameRing {
  pub fn can_acquire(&self) -> bool {
    self.buffers.len() < MAX_BUFFERS
      || self.buffers.iter().any(|frame| frame.state.available())
  }

  fn acquire(
    &mut self,
    shm: &WlShm,
    qh: &QueueHandle<WaylandState>,
    id: WindowId,
    dims: (u32, u32),
    frame_pending: bool,
  ) -> io::Result<Option<Frame<'_>>> {
    let (layout, resized) = match self.layout {
      Some(layout) if layout.matches_size(dims) => (layout, false),
      _ => (FrameLayout::new(dims)?, true),
    };

    if frame_pending {
      return Ok(None);
    }

    if resized {
      self.retire_previous_size();
      self.layout = Some(layout);
    }

    let idx = if let Some(idx) = self
      .buffers
      .iter()
      .position(|frame| frame.state.available())
    {
      idx
    } else if self.buffers.len() < MAX_BUFFERS {
      let frame = FrameBuffer::new(shm, qh, id, self.next_id, layout)?;
      self.next_id += 1;
      self.buffers.push(frame);
      self.buffers.len() - 1
    } else {
      return Ok(None);
    };

    let frame = &mut self.buffers[idx];
    Ok(Some(Frame {
      pixels: &mut frame.pixels,
      id:     frame.id,
      fresh:  frame.state == BufferState::Fresh,
    }))
  }

  fn retire_previous_size(&mut self) {
    // Free writable buffers immediately. Keep outstanding buffers in the
    // budget until release, but never draw into or present them again.
    self.buffers.retain_mut(|buffer| {
      match buffer.state {
        BufferState::Fresh | BufferState::Available => false,
        BufferState::Busy | BufferState::Retired => {
          buffer.state = BufferState::Retired;
          true
        },
      }
    });
  }

  fn release(&mut self, id: u64) {
    if let Some(idx) = self.buffers.iter().position(|frame| frame.id == id) {
      match self.buffers[idx].state {
        BufferState::Busy => self.buffers[idx].state = BufferState::Available,
        BufferState::Retired => {
          self.buffers.swap_remove(idx);
        },
        BufferState::Fresh | BufferState::Available => {},
      }
    }
  }
}

impl Platform {
  pub fn acquire_buffer(
    &mut self,
    id: WindowId,
    w: u32,
    h: u32,
  ) -> io::Result<Option<Frame<'_>>> {
    let index = self
      .window_index(id)
      .ok_or_else(|| io::Error::new(ErrorKind::NotFound, "window is closed"))?;
    let window = &mut self.windows[index];
    if !window.configured {
      return Err(io::Error::new(
        ErrorKind::InvalidInput,
        "window is not configured",
      ));
    }

    window
      .frames
      .acquire(&self.shm, &self.qh, id, (w, h), window.frame_pending)
  }

  pub fn present_buffer(
    &mut self,
    id: WindowId,
    buffer_id: u64,
    dirty: &[u32],
    cell_h: u32,
    pad_y: u32,
    full: bool,
  ) {
    let Some(index) = self.window_index(id) else {
      return;
    };
    let window = &mut self.windows[index];
    if !window.configured || window.frame_pending {
      return;
    }

    let Some(layout) = window.frames.layout else {
      return;
    };
    let Some(buffer) = window
      .frames
      .buffers
      .iter_mut()
      .find(|buffer| buffer.id == buffer_id && buffer.state.available())
    else {
      return;
    };

    let surface = &window.surface;
    buffer.state = BufferState::Busy;
    surface.attach(Some(&buffer.proxy), 0, 0);

    if let Some(viewport) = &window.viewport {
      let logical_width = i32::try_from(window.width).unwrap_or(i32::MAX);
      let logical_height = i32::try_from(window.height).unwrap_or(i32::MAX);
      viewport.set_destination(logical_width, logical_height);
    } else {
      let scale = i32::try_from(window.scale120 / 120).unwrap_or(1).max(1);
      surface.set_buffer_scale(scale);
    }

    let (buffer_width, buffer_height) = layout.dims;
    if full {
      surface.damage_buffer(0, 0, buffer_width, buffer_height);
    } else {
      let row_height = i32::try_from(cell_h).unwrap_or(i32::MAX);
      for &row in dirty {
        let top = pad_y.saturating_add(row.saturating_mul(cell_h));
        if let Ok(top) = i32::try_from(top)
          && top < buffer_height
        {
          surface.damage_buffer(
            0,
            top,
            buffer_width,
            row_height.min(buffer_height - top),
          );
        }
      }
    }

    // The frame callback gates the next commit. Only buffer release makes
    // this buffer writable again.
    surface.frame(&self.qh, id);
    surface.commit();
    window.frame_pending = true;
  }
}

impl Dispatch<WlBuffer, (WindowId, u64)> for WaylandState {
  fn event(
    state: &mut Self,
    _: &WlBuffer,
    event: wl_buffer::Event,
    &(window, id): &(WindowId, u64),
    _: &Connection,
    _: &QueueHandle<Self>,
  ) {
    if matches!(event, wl_buffer::Event::Release)
      && let Some(idx) = state.plat.window_index(window)
    {
      state.plat.windows[idx].frames.release(id);
    }
  }
}

impl Dispatch<WlCallback, WindowId> for WaylandState {
  fn event(
    state: &mut Self,
    _: &WlCallback,
    event: wl_callback::Event,
    id: &WindowId,
    _: &Connection,
    _: &QueueHandle<Self>,
  ) {
    if let wl_callback::Event::Done { .. } = event
      && let Some(idx) = state.plat.window_index(*id)
    {
      state.plat.windows[idx].frame_pending = false;
    }
  }
}

delegate_noop!(WaylandState: ignore WlShm);
delegate_noop!(WaylandState: WlShmPool);

#[cfg(test)]
mod tests {
  use std::{io::ErrorKind, os::unix::net::UnixStream};

  use beer_window::WindowId;
  use wayland_client::{
    Connection,
    delegate_noop,
    protocol::{wl_registry::WlRegistry, wl_shm::WlShm},
  };

  use super::{BufferState, FrameRing, MAX_BUFFERS, WaylandState};

  delegate_noop!(WaylandState: ignore WlRegistry);

  #[test]
  fn rejects_invalid_size_when_busy() {
    let (client, _peer) = UnixStream::pair().unwrap();
    let connection = Connection::from_socket(client).unwrap();
    let queue = connection.new_event_queue::<WaylandState>();
    let qh = queue.handle();
    let registry = connection.display().get_registry(&qh, ());
    let shm: WlShm = registry.bind(1, 1, &qh, ());
    let window = WindowId(1);
    let dims = (8, 8);
    let mut ring = FrameRing::default();

    for i in 0..MAX_BUFFERS {
      ring
        .acquire(&shm, &qh, window, dims, false)
        .unwrap()
        .unwrap();
      ring.buffers[i].state = BufferState::Busy;
    }
    assert!(
      ring
        .acquire(&shm, &qh, window, dims, false)
        .unwrap()
        .is_none()
    );
    for invalid in [(0, 1), (u32::MAX, 1), (1 << 30, 1), (1 << 16, 1 << 16)] {
      assert_eq!(
        ring
          .acquire(&shm, &qh, window, invalid, false)
          .err()
          .map(|err| err.kind()),
        Some(ErrorKind::InvalidInput),
      );
    }

    let released = ring.buffers[0].id;
    ring.release(released);
    assert!(
      ring
        .acquire(&shm, &qh, window, dims, true)
        .unwrap()
        .is_none()
    );
    let frame = ring
      .acquire(&shm, &qh, window, dims, false)
      .unwrap()
      .unwrap();
    assert_eq!(frame.id, released);
    assert!(!frame.fresh);
  }
}
