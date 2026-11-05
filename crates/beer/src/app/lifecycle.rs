//! Application construction and window-coordinate helpers.

use std::{collections::HashMap, path::PathBuf};

use beer_window::{Modifiers, WindowId};

use super::{App, TOKEN_BASE, WinState, font_options, grid_size};
use crate::{
  bindings::Bindings,
  config::{Config, TabPosition},
  font::Fonts,
  ipc,
  render::{BarLayout, Renderer},
};
impl App {
  /// Build the terminal application from a loaded config.
  pub fn new(
    config: Config,
    config_paths: Vec<PathBuf>,
    server: bool,
    initial: ipc::OpenRequest,
  ) -> misstep::Result<Self> {
    use misstep::ResultExt as _;
    // Validate the font up front by building the scale-1.0 renderer; other
    // output scales get their own renderer lazily (never re-rasterized on a
    // window switch).
    let fonts =
      Fonts::new(&font_options(&config.main, config.main.font_size, 120))
        .context("load font")?;
    let mut renderer = Renderer::new(fonts);
    renderer.set_alpha_blending(config.colors.alpha_blending);
    let mut renderers = HashMap::new();
    renderers.insert(120, renderer);
    let bindings = Bindings::from_config(
      &config.key_bindings,
      &config.text_bindings,
      &config.mouse_bindings,
      config.tabs.enabled,
    );
    let font_size = config.main.font_size;
    let resident = server && config.main.server_resident;
    Ok(Self {
      renderers,
      config,
      config_paths,
      bindings,
      font_size,
      blink_on: true,
      rapid_on: true,
      blink_armed: false,
      rapid_armed: false,
      anim_armed: false,
      activity_armed: false,
      ipc_sweep_armed: false,
      modifiers: Modifiers::default(),
      windows: Vec::new(),
      focused: 0,
      clipboard: String::new(),
      primary_clip: String::new(),
      exit_code: 0,
      server,
      resident,
      next_token: TOKEN_BASE,
      next_window: 1,
      initial,
      ipc_clients: HashMap::new(),
      ipc_listener: None,
      ipc_socket: None,
    })
  }

  pub(super) const fn alloc_token(&mut self) -> u64 {
    let t = self.next_token;
    self.next_token += 1;
    t
  }

  pub(super) fn win_index(&self, id: WindowId) -> Option<usize> {
    self.windows.iter().position(|w| w.id == id)
  }

  #[expect(
    clippy::unused_self,
    clippy::cast_possible_truncation,
    reason = "method for call-site symmetry; the 120ths quotient fits u32"
  )]
  pub(super) fn to_phys(&self, w: &WinState, v: u32) -> u32 {
    ((u64::from(v) * u64::from(w.scale120) + 60) / 120) as u32
  }

  #[expect(clippy::unused_self, reason = "method for call-site symmetry")]
  pub(super) fn to_phys_f(&self, w: &WinState, v: f64) -> f64 {
    v * f64::from(w.scale120) / 120.0
  }

  pub(super) fn phys_dims(&self, w: &WinState) -> (u32, u32) {
    (
      self.to_phys(w, w.width).max(1),
      self.to_phys(w, w.height).max(1),
    )
  }

  /// Physical-pixel thickness of window `widx`'s tab bar, or zero while it is
  /// hidden. The configured length sizes the tab, and the strip adds `margin`
  /// on each side.
  pub(super) fn tab_bar_thickness(&self, widx: usize) -> u32 {
    let w = &self.windows[widx];
    let cfg = &self.config.tabs;
    if !cfg.enabled || (cfg.hide_when_single && w.tabs.len() < 2) {
      return 0;
    }
    let tab = if cfg.position.vertical() {
      cfg.tab_width
    } else {
      cfg.height
    };
    self.to_phys(w, tab) + 2 * self.to_phys(w, cfg.margin)
  }

  /// The bar's strip in physical pixels, `(x, y, w, h)`, or `None` when hidden.
  #[expect(
    clippy::cast_possible_wrap,
    reason = "surface dimensions are bounded compositor geometry"
  )]
  fn tab_bar_rect(&self, widx: usize) -> Option<(i32, i32, u32, u32)> {
    let t = self.tab_bar_thickness(widx);
    if t == 0 {
      return None;
    }
    let (pw, ph) = self.phys_dims(&self.windows[widx]);
    Some(match self.config.tabs.position {
      TabPosition::Top => (0, 0, pw, t.min(ph)),
      TabPosition::Bottom => (0, (ph.saturating_sub(t)) as i32, pw, t.min(ph)),
      TabPosition::Left => (0, 0, t.min(pw), ph),
      TabPosition::Right => ((pw.saturating_sub(t)) as i32, 0, t.min(pw), ph),
    })
  }

  /// Physical-pixel space the bar takes off the grid, as the `(left, top)`
  /// shift of its origin and the `(x, y)` total lost in each axis.
  pub(super) fn bar_insets(&self, widx: usize) -> ((u32, u32), (u32, u32)) {
    let t = self.tab_bar_thickness(widx);
    match self.config.tabs.position {
      TabPosition::Top => ((0, t), (0, t)),
      TabPosition::Bottom => ((0, 0), (0, t)),
      TabPosition::Left => ((t, 0), (t, 0)),
      TabPosition::Right => ((0, 0), (t, 0)),
    }
  }

  /// The grid's physical-pixel origin, past the padding and any bar on the top
  /// or left edge.
  pub(super) fn grid_origin(&self, widx: usize) -> (u32, u32) {
    let w = &self.windows[widx];
    let ((left, top), _) = self.bar_insets(widx);
    (
      self.to_phys(w, self.config.main.pad_x) + left,
      self.to_phys(w, self.config.main.pad_y) + top,
    )
  }

  pub(super) fn grid_dims(&self, widx: usize) -> (u16, u16) {
    let w = &self.windows[widx];
    let (pw, ph) = self.phys_dims(w);
    let m = w.metrics;
    let pad = (
      self.to_phys(w, self.config.main.pad_x),
      self.to_phys(w, self.config.main.pad_y),
    );
    let (_, (lost_x, lost_y)) = self.bar_insets(widx);
    grid_size(m, pw.saturating_sub(lost_x), ph.saturating_sub(lost_y), pad)
  }

  /// The bar's full drawing/hit-testing geometry, or `None` while it is hidden.
  pub(super) fn bar_layout(&self, widx: usize) -> Option<BarLayout> {
    let w = &self.windows[widx];
    let cfg = &self.config.tabs;
    let rect = self.tab_bar_rect(widx)?;
    Some(BarLayout {
      pos: cfg.position,
      style: cfg.style,
      layout: cfg.layout,
      rect,
      tabs: w.tabs.len(),
      margin: self.to_phys(w, cfg.margin),
      padding: self.to_phys(w, cfg.tab_padding),
      label_padding: self.to_phys(w, cfg.label_padding),
      radius: self.to_phys(w, cfg.corner_radius),
      tab_len: self.to_phys(
        w,
        if cfg.position.vertical() {
          cfg.height
        } else {
          cfg.tab_width
        },
      ),
      unread_indicator: cfg.unread_indicator.clone(),
    })
  }

  #[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "pixel→cell mapping is clamped to the grid bounds"
  )]
  pub(super) fn cell_at(
    &self,
    widx: usize,
    px: f64,
    py: f64,
  ) -> Option<(usize, usize)> {
    let w = &self.windows[widx];
    let session = w.session()?;
    let m = w.metrics;
    let (pad_x, pad_y) = self.grid_origin(widx);
    let (pad_x, pad_y) = (f64::from(pad_x), f64::from(pad_y));
    let (px, py) = (self.to_phys_f(w, px), self.to_phys_f(w, py));
    let grid = session.term.grid();
    let col = ((px - pad_x).max(0.0) as usize / m.width as usize)
      .min(grid.cols().saturating_sub(1));
    let vrow = ((py - pad_y).max(0.0) as usize / m.height as usize)
      .min(grid.rows().saturating_sub(1));
    Some((grid.view_to_abs(vrow), col))
  }

  /// Whether a logical pointer position falls on the tab bar.
  pub(super) fn on_tab_bar(&self, widx: usize, px: f64, py: f64) -> bool {
    let Some((bx, by, bw, bh)) = self.tab_bar_rect(widx) else {
      return false;
    };
    let w = &self.windows[widx];
    let (px, py) = (self.to_phys_f(w, px), self.to_phys_f(w, py));
    px >= f64::from(bx)
      && px < f64::from(bx) + f64::from(bw)
      && py >= f64::from(by)
      && py < f64::from(by) + f64::from(bh)
  }
}
