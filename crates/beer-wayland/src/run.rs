//! Drive the Wayland queue and application callbacks with calloop.

use std::collections::HashMap;

use beer_window::{App, WindowId};
use calloop::{
  EventLoop,
  signals::{Signal, Signals},
};
use calloop_wayland_source::WaylandSource;
use misstep::ResultExt as _;
use wayland_client::{
  Connection,
  Dispatch,
  Proxy,
  QueueHandle,
  globals::{GlobalList, GlobalListContents, registry_queue_init},
  protocol::{
    wl_output::WlOutput,
    wl_registry::{self, WlRegistry},
    wl_seat::WlSeat,
    wl_shm::WlShm,
  },
};

use crate::{
  input::InputProtocols,
  selection::SelectionProtocols,
  state::{Platform, WaylandState},
  window::Shell,
};

/// Bind an optional version-1 protocol without failing backend startup.
pub fn bind_global<I>(
  globals: &GlobalList,
  queue: &QueueHandle<WaylandState>,
) -> Option<I>
where
  I: Proxy + 'static,
  WaylandState: Dispatch<I, ()>,
{
  match globals.bind(queue, 1..=1, ()) {
    Ok(global) => Some(global),
    Err(err) => {
      tracing::debug!("bind {}: {err}", I::interface().name);
      None
    },
  }
}

const MAX_SEAT_VERSION: u32 = 10;

impl WaylandState {
  fn add_global(
    &mut self,
    registry: &WlRegistry,
    queue: &QueueHandle<Self>,
    name: u32,
    interface: &str,
    version: u32,
  ) {
    if interface == WlSeat::interface().name {
      let seat =
        registry.bind(name, version.min(MAX_SEAT_VERSION), queue, name);
      self.plat.add_seat(name, seat);
    } else if interface == WlOutput::interface().name {
      self.add_output(registry, name, version, queue);
    }
  }
}

impl Dispatch<WlRegistry, GlobalListContents> for WaylandState {
  fn event(
    state: &mut Self,
    registry: &WlRegistry,
    event: wl_registry::Event,
    _: &GlobalListContents,
    _: &Connection,
    queue: &QueueHandle<Self>,
  ) {
    match event {
      wl_registry::Event::Global {
        name,
        interface,
        version,
      } => {
        state.add_global(registry, queue, name, &interface, version);
      },
      wl_registry::Event::GlobalRemove { name } => {
        state.remove_seat(name);
        state.remove_output(name);
      },
      _ => {},
    }
  }
}

/// Run the Wayland backend, driving `app` until it exits; returns the process
/// exit status the app requested via [`beer_window::WindowCtx::exit`].
///
/// # Errors
///
/// Fails if the compositor connection, registry, required globals, or the event
/// loop cannot be initialised.
pub fn run(app: Box<dyn App>) -> misstep::Result<u8> {
  let connection =
    Connection::connect_to_env().context("connect to Wayland compositor")?;
  let (globals, event_queue) =
    registry_queue_init(&connection).context("initialize Wayland registry")?;
  let queue = event_queue.handle();

  let mut event_loop: EventLoop<WaylandState> =
    EventLoop::try_new().context("create calloop event loop")?;
  WaylandSource::new(connection, event_queue)
    .insert(event_loop.handle())
    .map_err(|e| misstep::report!("insert Wayland source: {e}"))?;

  let shm: WlShm = globals
    .bind(&queue, 1..=1, ())
    .context("wl_shm not available")?;

  let mut state = WaylandState {
    app,
    plat: Platform {
      loop_handle: event_loop.handle(),
      qh: queue.clone(),
      shm,
      shell: Shell::bind(&globals, &queue)?,
      selections: SelectionProtocols::bind(&globals, &queue)?,
      input: InputProtocols::bind(&globals, &queue),
      seats: Vec::new(),
      active_seat: None,
      outputs: Vec::new(),
      windows: Vec::new(),
      next_window_id: 1,
      sources: HashMap::new(),
      exit: false,
      exit_code: 0,
    },
  };

  // Registry dispatch only sees changes after the initial round trip.
  globals.contents().with_list(|list| {
    for global in list {
      state.add_global(
        globals.registry(),
        &queue,
        global.name,
        &global.interface,
        global.version,
      );
    }
  });

  state.app.start(&mut state.plat);
  watch_process_signals(&event_loop);

  let mut redraws = Vec::new();
  while !state.plat.exit {
    event_loop
      .dispatch(None, &mut state)
      .context("dispatch event loop")?;
    draw_ready_windows(&mut state, &mut redraws);
  }

  Ok(state.plat.exit_code)
}

fn watch_process_signals(event_loop: &EventLoop<'_, WaylandState>) {
  let signals = match Signals::new(&[
    Signal::SIGUSR1,
    Signal::SIGCHLD,
    Signal::SIGTERM,
    Signal::SIGINT,
    Signal::SIGHUP,
  ]) {
    Ok(signals) => signals,
    Err(err) => {
      tracing::warn!("install signal handlers: {err}");
      return;
    },
  };

  let result =
    event_loop
      .handle()
      .insert_source(signals, |event, (), state| {
        let WaylandState { app, plat } = state;
        match event.signal() {
          Signal::SIGUSR1 => app.on_reload(plat),
          Signal::SIGCHLD => app.on_sigchld(plat),
          // Unwind normally so the app can remove its daemon socket.
          _ => {
            app.on_terminate(plat);
            plat.exit = true;
          },
        }
      });
  if let Err(err) = result {
    tracing::warn!("register signal source: {err}");
  }
}

fn draw_ready_windows(state: &mut WaylandState, redraws: &mut Vec<WindowId>) {
  let WaylandState { app, plat } = state;

  // Draw after dispatch has applied the current batch of Wayland and PTY
  // events. Keep IDs rather than references: rendering can close windows.
  redraws.extend(
    plat
      .windows
      .iter()
      .filter(|window| window.ready_to_draw())
      .map(|window| window.id),
  );

  for id in redraws.drain(..) {
    let Some(index) = plat.window_index(id) else {
      continue;
    };
    let window = &mut plat.windows[index];
    if !window.ready_to_draw() {
      continue;
    }

    window.wants_draw = false;
    app.render(plat, id);
  }
}
