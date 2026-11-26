use beer_window::{DecorationMode, WindowId, WindowOptions};
use misstep::ResultExt as _;
use wayland_client::{
  Connection,
  Dispatch,
  Proxy,
  QueueHandle,
  delegate_noop,
  globals::GlobalList,
  protocol::{
    wl_compositor::WlCompositor,
    wl_output::{self, WlOutput},
    wl_registry::WlRegistry,
    wl_surface::{self, WlSurface},
  },
};
use wayland_protocols::{
  wp::{
    content_type::v1::client::{
      wp_content_type_manager_v1 as content_type,
      wp_content_type_v1::{self, WpContentTypeV1},
    },
    fractional_scale::v1::client::{
      wp_fractional_scale_manager_v1 as fractional_scale,
      wp_fractional_scale_v1::{self, WpFractionalScaleV1},
    },
    idle_inhibit::zv1::client::{
      zwp_idle_inhibit_manager_v1 as idle_inhibit,
      zwp_idle_inhibitor_v1::ZwpIdleInhibitorV1,
    },
    viewporter::client::{
      wp_viewport::WpViewport,
      wp_viewporter::WpViewporter,
    },
  },
  xdg::{
    activation::v1::client::{
      xdg_activation_token_v1::{self, XdgActivationTokenV1},
      xdg_activation_v1::XdgActivationV1,
    },
    decoration::zv1::client::{
      zxdg_decoration_manager_v1 as decoration,
      zxdg_toplevel_decoration_v1::{
        Mode as WireDecorationMode,
        ZxdgToplevelDecorationV1 as ToplevelDecoration,
      },
    },
    shell::client::{
      xdg_surface::{self, XdgSurface},
      xdg_toplevel::{self, XdgToplevel},
      xdg_wm_base::{self, XdgWmBase},
    },
  },
};

use crate::{
  present::FrameRing,
  run::bind_global,
  state::{Platform, WaylandState},
};

type ContentTypes = content_type::WpContentTypeManagerV1;
type FractionalScaling = fractional_scale::WpFractionalScaleManagerV1;
type IdleInhibition = idle_inhibit::ZwpIdleInhibitManagerV1;
type WindowDecorations = decoration::ZxdgDecorationManagerV1;

const BASE_SCALE: u32 = 120;

pub struct Shell {
  compositor:       WlCompositor,
  xdg:              XdgWmBase,
  decorations:      Option<WindowDecorations>,
  viewporter:       Option<WpViewporter>,
  scaling:          Option<FractionalScaling>,
  content_type:     Option<ContentTypes>,
  activation:       Option<XdgActivationV1>,
  pub idle_inhibit: Option<IdleInhibition>,
}

impl Shell {
  pub(crate) fn bind(
    globals: &GlobalList,
    qh: &QueueHandle<WaylandState>,
  ) -> misstep::Result<Self> {
    Ok(Self {
      compositor:   globals
        .bind(qh, 4..=6, ())
        .context("compositor not available")?,
      xdg:          globals
        .bind(qh, 1..=6, ())
        .context("xdg_wm_base not available")?,
      decorations:  bind_global(globals, qh),
      viewporter:   bind_global(globals, qh),
      scaling:      bind_global(globals, qh),
      content_type: bind_global(globals, qh),
      activation:   bind_global(globals, qh),
      idle_inhibit: bind_global(globals, qh),
    })
  }
}

#[derive(Debug)]
pub struct Output {
  name:          u32,
  proxy:         WlOutput,
  scale120:      u32,
  pending_scale: Option<u32>,
}

#[derive(Clone, Copy, Debug, Default)]
struct ToplevelFlags {
  activated: bool,
  resizing:  bool,
}

#[derive(Debug)]
struct ToplevelConfigure {
  size:  Option<(u32, u32)>,
  flags: ToplevelFlags,
}

impl ToplevelConfigure {
  fn new(width: i32, height: i32, states: &[u8]) -> Self {
    // Keep the current dimensions unless the compositor suggests a full size.
    let size = match (u32::try_from(width), u32::try_from(height)) {
      (Ok(width @ 1..), Ok(height @ 1..)) => Some((width, height)),
      _ => None,
    };

    let mut flags = ToplevelFlags::default();
    for &state in states.as_chunks::<4>().0 {
      match u32::from_ne_bytes(state) {
        value if value == xdg_toplevel::State::Activated as u32 => {
          flags.activated = true;
        },
        value if value == xdg_toplevel::State::Resizing as u32 => {
          flags.resizing = true;
        },
        _ => {},
      }
    }
    Self { size, flags }
  }
}

#[derive(Debug)]
pub struct PlatformWindow {
  pub id:              WindowId,
  pub surface:         WlSurface,
  xdg_surface:         XdgSurface,
  pub toplevel:        XdgToplevel,
  decoration:          Option<ToplevelDecoration>,
  pub idle_inhibitor:  Option<ZwpIdleInhibitorV1>,
  content_type:        Option<WpContentTypeV1>,
  pub viewport:        Option<WpViewport>,
  fractional_scale:    Option<WpFractionalScaleV1>,
  fractional_scale120: Option<u32>,
  preferred_scale120:  Option<u32>,
  outputs:             Vec<u32>,
  pub scale120:        u32,
  app_id:              String,
  pub title:           Option<String>,
  pub width:           u32,
  pub height:          u32,
  pub configured:      bool,
  pending_configure:   Option<ToplevelConfigure>,
  configure_flags:     ToplevelFlags,
  pub frames:          FrameRing,
  pub frame_pending:   bool,
  pub wants_draw:      bool,
}

impl PlatformWindow {
  pub fn ready_to_draw(&self) -> bool {
    self.wants_draw
      && self.configured
      && !self.frame_pending
      && self.frames.can_acquire()
  }

  fn refresh_scale(&mut self, outputs: &[Output]) -> Option<u32> {
    let scale = self
      .fractional_scale120
      .or(self.preferred_scale120)
      .unwrap_or_else(|| {
        outputs
          .iter()
          .filter(|output| self.outputs.contains(&output.name))
          .map(|output| output.scale120)
          .max()
          .unwrap_or(BASE_SCALE)
      });
    if scale == self.scale120 {
      return None;
    }
    self.scale120 = scale;
    Some(scale)
  }
}

impl Drop for PlatformWindow {
  fn drop(&mut self) {
    if let Some(inhibitor) = &self.idle_inhibitor {
      inhibitor.destroy();
    }
    if let Some(content_type) = &self.content_type {
      content_type.destroy();
    }
    if let Some(fractional_scale) = &self.fractional_scale {
      fractional_scale.destroy();
    }
    if let Some(viewport) = &self.viewport {
      viewport.destroy();
    }
    if let Some(decoration) = &self.decoration {
      decoration.destroy();
    }

    // The XDG role must be destroyed before its xdg_surface.
    self.toplevel.destroy();
    self.xdg_surface.destroy();
    self.surface.destroy();
  }
}

impl Platform {
  pub fn open_toplevel(&mut self, options: &WindowOptions) -> WindowId {
    let id = self.alloc_window_id();
    let qh = &self.qh;
    let shell = &self.shell;

    let surface = shell.compositor.create_surface(qh, id);
    let xdg_surface = shell.xdg.get_xdg_surface(&surface, qh, id);
    let toplevel = xdg_surface.get_toplevel(qh, id);

    let decoration = shell.decorations.as_ref().and_then(|manager| {
      let mode = match options.decorations {
        DecorationMode::Server => WireDecorationMode::ServerSide,
        DecorationMode::Client => WireDecorationMode::ClientSide,
        DecorationMode::None => return None,
      };
      let decoration = manager.get_toplevel_decoration(&toplevel, qh, ());
      decoration.set_mode(mode);
      Some(decoration)
    });

    toplevel.set_title(options.title.clone());
    toplevel.set_app_id(options.app_id.clone());
    toplevel.set_min_size(1, 1);
    if options.maximized {
      toplevel.set_maximized();
    }

    let viewport = shell
      .viewporter
      .as_ref()
      .map(|manager| manager.get_viewport(&surface, qh, ()));
    // A viewport maps fractionally scaled buffers to the logical surface size.
    // Without one, presentation uses integer buffer scaling.
    let fractional_scale = if viewport.is_some() {
      shell
        .scaling
        .as_ref()
        .map(|manager| manager.get_fractional_scale(&surface, qh, id))
    } else {
      None
    };

    let content_type = shell.content_type.as_ref().map(|manager| {
      let content_type = manager.get_surface_content_type(&surface, qh, ());
      content_type.set_content_type(wp_content_type_v1::Type::None);
      content_type
    });

    // The initial commit must be bufferless. Drawing waits for xdg_surface's
    // first configure.
    surface.commit();

    self.windows.push(PlatformWindow {
      id,
      surface,
      xdg_surface,
      toplevel,
      decoration,
      idle_inhibitor: None,
      content_type,
      viewport,
      fractional_scale,
      fractional_scale120: None,
      preferred_scale120: None,
      outputs: Vec::new(),
      scale120: BASE_SCALE,
      app_id: options.app_id.clone(),
      title: None,
      width: 1,
      height: 1,
      configured: false,
      pending_configure: None,
      configure_flags: ToplevelFlags::default(),
      frames: FrameRing::default(),
      frame_pending: false,
      wants_draw: false,
    });
    id
  }

  pub fn destroy_toplevel(&mut self, id: WindowId) {
    if let Some(index) = self.window_index(id) {
      self.windows.remove(index);
    }
  }

  pub fn request_activation(&self, id: WindowId) {
    let (Some(activation), Some(index)) =
      (&self.shell.activation, self.window_index(id))
    else {
      return;
    };

    let window = &self.windows[index];
    let request = activation.get_activation_token(&self.qh, id);
    request.set_app_id(window.app_id.clone());
    request.set_surface(&window.surface);
    request.commit();
  }
}

impl WaylandState {
  pub fn add_output(
    &mut self,
    registry: &WlRegistry,
    name: u32,
    version: u32,
    qh: &QueueHandle<Self>,
  ) {
    if self.plat.outputs.iter().any(|output| output.name == name) {
      return;
    }

    self.plat.outputs.push(Output {
      name,
      proxy: registry.bind(name, version.min(4), qh, name),
      scale120: BASE_SCALE,
      pending_scale: None,
    });
  }

  pub fn remove_output(&mut self, name: u32) {
    let outputs = &mut self.plat.outputs;
    let Some(index) = outputs.iter().position(|output| output.name == name)
    else {
      return;
    };

    let output = outputs.swap_remove(index);
    if output.proxy.version() >= 3 {
      output.proxy.release();
    }

    for window in &mut self.plat.windows {
      window.outputs.retain(|output_name| *output_name != name);
    }
    self.refresh_output_scales();
  }

  fn refresh_output_scales(&mut self) {
    let changes: Vec<_> = self
      .plat
      .windows
      .iter_mut()
      .filter_map(|window| {
        window
          .refresh_scale(&self.plat.outputs)
          .map(|scale| (window.id, scale))
      })
      .collect();

    // A callback may close another window before it receives its change.
    for (id, scale) in changes {
      if self.plat.window_index(id).is_some() {
        self.app.on_scale(&mut self.plat, id, scale);
      }
    }
  }
}

fn integer_scale120(factor: i32) -> u32 {
  u32::try_from(factor)
    .unwrap_or(1)
    .clamp(1, u32::MAX / BASE_SCALE)
    * BASE_SCALE
}

impl Dispatch<WlOutput, u32> for WaylandState {
  fn event(
    state: &mut Self,
    proxy: &WlOutput,
    event: wl_output::Event,
    name: &u32,
    _: &Connection,
    _: &QueueHandle<Self>,
  ) {
    let Some(output) = state
      .plat
      .outputs
      .iter_mut()
      .find(|output| output.name == *name && output.proxy == *proxy)
    else {
      return;
    };
    match event {
      wl_output::Event::Scale { factor } => {
        output.pending_scale = Some(integer_scale120(factor));
      },
      wl_output::Event::Done => {
        if let Some(scale) = output.pending_scale.take()
          && scale != output.scale120
        {
          output.scale120 = scale;
          state.refresh_output_scales();
        }
      },
      _ => {},
    }
  }
}

impl Dispatch<WlSurface, WindowId> for WaylandState {
  fn event(
    state: &mut Self,
    _: &WlSurface,
    event: wl_surface::Event,
    id: &WindowId,
    _: &Connection,
    _: &QueueHandle<Self>,
  ) {
    let Some(index) = state.plat.window_index(*id) else {
      return;
    };
    let window = &mut state.plat.windows[index];
    let outputs = &state.plat.outputs;
    match event {
      wl_surface::Event::Enter { output: proxy } => {
        if let Some(output) = outputs.iter().find(|known| known.proxy == proxy)
          && !window.outputs.contains(&output.name)
        {
          window.outputs.push(output.name);
        }
      },
      wl_surface::Event::Leave { output: proxy } => {
        if let Some(output) = outputs.iter().find(|known| known.proxy == proxy)
        {
          window.outputs.retain(|name| *name != output.name);
        }
      },
      wl_surface::Event::PreferredBufferScale { factor } => {
        window.preferred_scale120 = Some(integer_scale120(factor));
      },
      _ => return,
    }
    if let Some(scale) = window.refresh_scale(outputs) {
      state.app.on_scale(&mut state.plat, *id, scale);
    }
  }
}

impl Dispatch<WpFractionalScaleV1, WindowId> for WaylandState {
  fn event(
    state: &mut Self,
    _: &WpFractionalScaleV1,
    event: wp_fractional_scale_v1::Event,
    id: &WindowId,
    _: &Connection,
    _: &QueueHandle<Self>,
  ) {
    let wp_fractional_scale_v1::Event::PreferredScale { scale } = event else {
      return;
    };
    if scale == 0 {
      return;
    }
    let Some(index) = state.plat.window_index(*id) else {
      return;
    };

    let window = &mut state.plat.windows[index];
    window.fractional_scale120 = Some(scale);
    if let Some(scale) = window.refresh_scale(&state.plat.outputs) {
      state.app.on_scale(&mut state.plat, *id, scale);
    }
  }
}

impl Dispatch<XdgWmBase, ()> for WaylandState {
  fn event(
    _: &mut Self,
    shell: &XdgWmBase,
    event: xdg_wm_base::Event,
    (): &(),
    _: &Connection,
    _: &QueueHandle<Self>,
  ) {
    if let xdg_wm_base::Event::Ping { serial } = event {
      shell.pong(serial);
    }
  }
}

impl Dispatch<XdgToplevel, WindowId> for WaylandState {
  fn event(
    state: &mut Self,
    _: &XdgToplevel,
    event: xdg_toplevel::Event,
    id: &WindowId,
    _: &Connection,
    _: &QueueHandle<Self>,
  ) {
    let Some(index) = state.plat.window_index(*id) else {
      return;
    };
    match event {
      xdg_toplevel::Event::Configure {
        width,
        height,
        states,
      } => {
        // Keep the last role state until xdg_surface.configure ends the batch.
        state.plat.windows[index].pending_configure =
          Some(ToplevelConfigure::new(width, height, &states));
      },
      xdg_toplevel::Event::Close => state.app.on_close(&mut state.plat, *id),
      _ => {},
    }
  }
}

impl Dispatch<XdgSurface, WindowId> for WaylandState {
  fn event(
    state: &mut Self,
    surface: &XdgSurface,
    event: xdg_surface::Event,
    id: &WindowId,
    _: &Connection,
    _: &QueueHandle<Self>,
  ) {
    let xdg_surface::Event::Configure { serial } = event else {
      return;
    };
    let Some(index) = state.plat.window_index(*id) else {
      return;
    };

    // Ack before notifying the app, which may commit in response.
    surface.ack_configure(serial);

    let window = &mut state.plat.windows[index];
    if let Some(configure) = window.pending_configure.take() {
      if let Some((width, height)) = configure.size {
        window.width = width;
        window.height = height;
      }
      window.configure_flags = configure.flags;
    }
    window.configured = true;

    let ToplevelFlags {
      activated,
      resizing,
    } = window.configure_flags;
    let (width, height) = (window.width, window.height);
    state.app.on_configure(
      &mut state.plat,
      *id,
      width,
      height,
      activated,
      resizing,
    );
  }
}

impl Dispatch<XdgActivationTokenV1, WindowId> for WaylandState {
  fn event(
    state: &mut Self,
    request: &XdgActivationTokenV1,
    event: xdg_activation_token_v1::Event,
    id: &WindowId,
    _: &Connection,
    _: &QueueHandle<Self>,
  ) {
    let xdg_activation_token_v1::Event::Done { token } = event else {
      return;
    };
    request.destroy();

    let (Some(activation), Some(index)) =
      (&state.plat.shell.activation, state.plat.window_index(*id))
    else {
      return;
    };
    activation.activate(token, &state.plat.windows[index].surface);
  }
}

delegate_noop!(WaylandState: WlCompositor);
delegate_noop!(WaylandState: ContentTypes);
delegate_noop!(WaylandState: WpContentTypeV1);
delegate_noop!(WaylandState: FractionalScaling);
delegate_noop!(WaylandState: WpViewport);
delegate_noop!(WaylandState: WpViewporter);
delegate_noop!(WaylandState: XdgActivationV1);
delegate_noop!(WaylandState: IdleInhibition);
delegate_noop!(WaylandState: ZwpIdleInhibitorV1);
delegate_noop!(WaylandState: WindowDecorations);
delegate_noop!(WaylandState: ignore ToplevelDecoration);
