//! The terminal application: implements [`beer_window::App`], driven by a
//! backend. It owns the terminal sessions, rendering, selection/search/url/IME
//! state, and the daemon glue; every platform action (present a frame, set the
//! title, own the clipboard, open/close windows, watch fds, arm timers) goes
//! through the [`beer_window::WindowCtx`] each callback receives. It never
//! names a Wayland type.

use std::{
  collections::{HashMap, HashSet, VecDeque, hash_map::Entry},
  fmt,
  fs,
  num::NonZeroU16,
  os::unix::{
    net::{UnixListener, UnixStream},
    process::ExitStatusExt as _,
  },
  path::PathBuf,
  process::{Child, Command, ExitStatus, Stdio},
  time::{Duration, Instant},
};

use beer_protocols::codec;
use beer_window::{ImeEdit, Modifiers, PointerButton, WindowCtx, WindowId};

use crate::{
  bindings::Bindings,
  config::{Config, FontSize, Main, RenderStyle},
  font::{CellMetrics, FontOptions, Fonts},
  grid::{Cell, CursorShape, Flags, Grid, UrlHit},
  ipc,
  pty::{self, Pty},
  render::{BarLayout, Renderer, TabLabel},
  vt::{ClipboardOp, Notification, ResizeReport, Term},
};

mod callbacks;
mod events;
mod keyboard;
mod paint;
mod pointer;
mod session;
mod tabs;

mod lifecycle;
mod park;
mod persist;
mod resume;

use tabs::{Activity, ConfirmClose};

const MULTI_CLICK_MS: u32 = 400;
/// Blink half-period.
const BLINK_MS: u64 = 500;
/// SGR 6 rapid-blink half-period.
const RAPID_BLINK_MS: u64 = 250;
/// Visual-bell flash duration.
const FLASH_MS: u64 = 60;
/// Autoscroll step period while dragging past an edge.
const AUTOSCROLL_MS: u64 = 40;
/// Helper processes allowed to run at once.
const MAX_HELPERS: usize = 64;
/// Run the bell command at most this often.
const BELL_COMMAND_INTERVAL: Duration = Duration::from_millis(250);
/// Pause before reflowing after a live resize configure.
const RESIZE_REFLOW_MS: u64 = 150;
/// Output this soon after a resize is the shell redrawing for SIGWINCH, so it
/// does not mark a background tab unread.
const RESIZE_REDRAW_MS: u64 = 200;
const TOUCH_HOLD_MS: u64 = 500;
/// Graphics-animation beat while animating.
const ANIM_MS: u32 = 100;
/// Force synchronized output (DECSET 2026) open after this long.
const SYNC_TIMEOUT_MS: u64 = 150;
/// How often each tab's foreground job is sampled for the activity marker.
const ACTIVITY_MS: u64 = 400;
/// Bound on accepted IPC connections per wake and pending clients.
const MAX_IPC_ACCEPTS_PER_WAKE: usize = 16;
const MAX_PENDING_IPC_CLIENTS: usize = 64;

// Reserved source tokens for the global (non-window) event sources; per-window
// and per-client tokens are allocated above `TOKEN_BASE`.
const BLINK_TOKEN: u64 = 1;
const ANIM_TOKEN: u64 = 2;
const IPC_SWEEP_TOKEN: u64 = 3;
const IPC_LISTEN_TOKEN: u64 = 4;
const RAPID_BLINK_TOKEN: u64 = 5;
const ACTIVITY_TOKEN: u64 = 6;
const SAVE_TOKEN: u64 = 7;
const TOKEN_BASE: u64 = 16;

#[derive(Clone, Copy)]
struct GridSize {
  cols: u16,
  rows: u16,
  cell: (u16, u16),
}

struct SelectionPress {
  position: (f64, f64),
  link:     Option<NonZeroU16>,
}

/// The terminal behind one window: its pty, parser, and VT state.
struct Session {
  pty:             Pty,
  parser:          vte::Parser,
  term:            Term,
  cell:            (u16, u16),
  /// Input bytes waiting for the PTY; a nonempty queue owns a write watch.
  input:           VecDeque<u8>,
  /// Latest resize notification that did not fit in the input queue.
  deferred_resize: Option<ResizeReport>,
  write_token:     Option<u64>,
  /// `OSC7577_TOKEN` given to the shell, when Program Resume is on.
  resume_token:    Option<String>,
}

struct TouchState {
  id:        i32,
  x:         f64,
  start_y:   f64,
  last_y:    f64,
  acc:       f64,
  selecting: bool,
}

#[derive(Clone, Copy)]
enum WindowTimer {
  Flash(usize),
  Sync(usize),
  Resize,
  Touch,
  Autoscroll,
}

/// What determines one rendered row's pixels; equal snapshots render alike, so
/// a buffer holding an equal snapshot needs no repaint.
#[derive(Clone, PartialEq)]
struct RowSnap {
  cells:   Vec<Cell>,
  leads:   Vec<Cell>,
  cursor:  Option<(usize, CursorShape, bool)>,
  sel:     Option<(usize, usize)>,
  search:  Vec<(usize, usize, bool)>,
  overlay: Option<String>,
  preedit: Option<(usize, String)>,
  blink:   u8,
}

/// One tab of a window, a terminal session and its per-session modes.
#[expect(
  clippy::struct_excessive_bools,
  reason = "independent per-session mode flags"
)]
struct Tab {
  session:         Option<Session>,
  launch_cwd:      Option<PathBuf>,
  pending_env:     Vec<(String, String)>,
  pending_command: Vec<String>,
  hold:            bool,
  held_exit:       Option<u8>,
  client:          Option<UnixStream>,
  title:           Option<String>,
  /// Source tokens (into the backend loop) owned by this tab.
  pty_token:       u64,
  flash_token:     Option<u64>,
  sync_token:      Option<u64>,
  pending_resize:  Option<GridSize>,
  flashing:        bool,
  /// Awaiting y/n confirmation to close a tab or window with a running job.
  confirm_close:   Option<ConfirmClose>,
  searching:       bool,
  url_mode:        bool,
  url_copy:        bool,
  url_hits:        Vec<UrlHit>,
  url_labels:      Vec<String>,
  url_input:       String,
  unicode_input:   Option<String>,
  preedit:         String,
  /// Output arrived while this tab was in the background.
  unseen_output:   bool,
  resized_at:      Option<Instant>,
  activity:        Activity,
  /// Whether this tab was reconstructed from the saved session index.
  restored:        bool,
  /// A saved screen and scrollback to replay before the shell's output.
  restore:         Option<Vec<u8>>,
  /// Output arrived since the session was last saved.
  unsaved:         bool,
  /// Program Resume records from this tab's programs.
  resumes:         Vec<resume::Record>,
  /// A saved program to start in place of the shell when the tab spawns.
  pending_resume:  Option<resume::Resume>,
}

impl Tab {
  const fn new(
    cwd: Option<PathBuf>,
    env: Vec<(String, String)>,
    command: Vec<String>,
    hold: bool,
    client: Option<UnixStream>,
    pty_token: u64,
  ) -> Self {
    Self {
      session: None,
      launch_cwd: cwd,
      pending_env: env,
      pending_command: command,
      hold,
      held_exit: None,
      client,
      title: None,
      pty_token,
      flash_token: None,
      sync_token: None,
      pending_resize: None,
      flashing: false,
      confirm_close: None,
      searching: false,
      url_mode: false,
      url_copy: false,
      url_hits: Vec::new(),
      url_labels: Vec::new(),
      url_input: String::new(),
      unicode_input: None,
      preedit: String::new(),
      unseen_output: false,
      resized_at: None,
      activity: Activity::Idle,
      restored: false,
      restore: None,
      unsaved: true,
      resumes: Vec::new(),
      pending_resume: None,
    }
  }
}

/// Per-window terminal state (everything not owned by the platform backend).
#[expect(
  clippy::struct_excessive_bools,
  reason = "independent per-window input/mode flags"
)]
struct WinState {
  id:               WindowId,
  /// Never empty, since closing the last tab closes the window.
  tabs:             Vec<Tab>,
  /// Index into `tabs` of the session on screen.
  active:           usize,
  /// Title requested by a `--title` client, shown until the shell sets one.
  title_override:   Option<String>,
  window_number:    u64,
  /// Logical surface size and scale, mirrored from configure/scale so pointer
  /// mapping and the present size are computable app-side.
  width:            u32,
  height:           u32,
  scale120:         u32,
  font_size:        FontSize,
  focused:          bool,
  fullscreen:       bool,
  /// Per-buffer damage snapshots, keyed by the backend's buffer id.
  snaps:            HashMap<u64, Vec<RowSnap>>,
  /// Recent presents, oldest first, as (buffer id, damaged rows).
  presented:        VecDeque<(u64, Vec<u32>)>,
  /// The tab bar each buffer was last painted with, alongside `snaps`.
  bar_snaps:        HashMap<u64, (BarLayout, Vec<TabLabel>, usize)>,
  /// Source tokens (into the backend loop) owned by this window.
  autoscroll_token: Option<u64>,
  resize_token:     Option<u64>,
  selecting:        bool,
  /// The button whose current press landed on the tab bar.
  bar_pressed:      Option<PointerButton>,
  bar_hovered:      bool,
  /// Smooth-scroll distance over the bar not yet turned into a tab step.
  bar_scroll:       f64,
  /// Logical-pixel scroll distance not yet emitted as terminal lines.
  scroll_pending:   f64,
  /// Fractional wheel motion not yet emitted as a zoom step, in 120ths.
  zoom_pending:     i32,
  /// Whether the pointer is currently hidden because the user is typing.
  pointer_hidden:   bool,
  hovered_link:     Option<NonZeroU16>,
  selection_press:  Option<SelectionPress>,
  pressed_button:   Option<u8>,
  last_report_cell: Option<(usize, usize)>,
  autoscroll:       isize,
  pointer_pos:      (f64, f64),
  last_click:       Option<(Instant, usize, usize, u32)>,
  keys_down:        HashSet<u32>,
  touch:            Option<TouchState>,
  touch_token:      Option<u64>,
  /// Physical cell geometry from the window's renderer.
  metrics:          CellMetrics,
  /// Displayed state changed; a repaint is requested at the next trait-method
  /// boundary via `WindowCtx::request_redraw`.
  needs_draw:       bool,
  /// Whether `color-theme-toggle` switched this window to `[colors-alt]`.
  alt_colors:       bool,
}

impl WinState {
  fn new(
    id: WindowId,
    launch: WindowLaunch,
    window_number: u64,
    pty_token: u64,
    font_size: FontSize,
  ) -> Self {
    Self {
      id,
      tabs: vec![Tab::new(
        launch.cwd,
        launch.env,
        launch.command,
        launch.hold,
        launch.client,
        pty_token,
      )],
      active: 0,
      title_override: launch.overrides.title,
      window_number,
      width: 1,
      height: 1,
      scale120: 120,
      font_size,
      focused: false,
      fullscreen: false,
      snaps: HashMap::new(),
      presented: VecDeque::new(),
      bar_snaps: HashMap::new(),
      autoscroll_token: None,
      resize_token: None,
      selecting: false,
      bar_pressed: None,
      bar_hovered: false,
      bar_scroll: 0.0,
      scroll_pending: 0.0,
      zoom_pending: 0,
      pointer_hidden: false,
      hovered_link: None,
      selection_press: None,
      pressed_button: None,
      last_report_cell: None,
      autoscroll: 0,
      pointer_pos: (0.0, 0.0),
      last_click: None,
      keys_down: HashSet::new(),
      touch: None,
      touch_token: None,
      // Non-zero placeholder until the window's renderer is ensured (before any
      // geometry read); avoids a divide-by-zero if ever read early.
      metrics: CellMetrics {
        width:  1,
        height: 1,
        ascent: 0,
        stroke: 1,
      },
      needs_draw: false,
      alt_colors: false,
    }
  }

  const fn renderer_key(&self) -> RendererKey {
    RendererKey {
      font_size: self.font_size,
      scale120:  self.scale120,
    }
  }

  fn tab(&self) -> &Tab {
    &self.tabs[self.active]
  }

  fn tab_mut(&mut self) -> &mut Tab {
    &mut self.tabs[self.active]
  }

  fn session(&self) -> Option<&Session> {
    self.tab().session.as_ref()
  }

  fn session_mut(&mut self) -> Option<&mut Session> {
    self.tab_mut().session.as_mut()
  }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct RendererKey {
  font_size: FontSize,
  scale120:  u32,
}

/// The terminal application state shared across all its windows.
#[expect(
  clippy::struct_excessive_bools,
  reason = "independent event-loop lifecycle flags"
)]
pub struct App {
  /// Share rasterized fonts only among windows with matching zoom and scale.
  renderers:       HashMap<RendererKey, Renderer>,
  config:          Config,
  config_paths:    Vec<PathBuf>,
  bindings:        Bindings,
  blink_on:        bool,
  rapid_on:        bool,
  blink_armed:     bool,
  rapid_armed:     bool,
  anim_armed:      bool,
  activity_armed:  bool,
  ipc_sweep_armed: bool,
  /// A session save is scheduled under [`SAVE_TOKEN`].
  save_armed:      bool,
  modifiers:       Modifiers,
  windows:         Vec<WinState>,
  /// Tabs of closed windows awaiting `--reattach`, newest last.
  parked:          Vec<park::Parked>,
  focused:         usize,
  clipboard:       String,
  primary_clip:    String,
  exit_code:       u8,
  ipc_instance:    Option<String>,
  resident:        bool,
  /// Monotonic token allocator for per-window/per-client sources.
  next_token:      u64,
  next_window:     u64,
  initial:         ipc::OpenRequest,
  /// Daemon: the listening socket and per-client incremental readers, keyed by
  /// the source token the client is watched under.
  ipc_clients:     HashMap<u64, (UnixStream, ipc::RequestReader, Instant)>,
  ipc_listener:    Option<UnixListener>,
  /// Path of the bound daemon socket, unlinked on shutdown so a later server
  /// can bind the same path.
  ipc_socket:      Option<PathBuf>,
  /// URL opener, bell, notify and pipe commands, reaped on SIGCHLD.
  helpers:         Vec<Child>,
  last_bell_spawn: Option<Instant>,
}

impl fmt::Debug for App {
  fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    f.debug_struct("App")
      .field("windows", &self.windows.len())
      .field("renderers", &self.renderers.len())
      .field("resident", &self.resident)
      .field("helpers", &self.helpers.len())
      .finish_non_exhaustive()
  }
}

impl Drop for App {
  fn drop(&mut self) {
    if let Some(path) = self.ipc_socket.take() {
      let _ = fs::remove_file(path);
    }
  }
}

/// Round a logical value to physical pixels for a 120ths scale (120 = 1.0).
#[expect(
  clippy::cast_possible_truncation,
  reason = "the 120ths quotient of a bounded dimension fits u32"
)]
fn phys_at(v: u32, scale120: u32) -> u32 {
  ((u64::from(v) * u64::from(scale120) + 60) / 120) as u32
}

/// Inverse of [`phys_at`]: a physical value back to logical pixels at a 120ths
/// scale.
#[expect(
  clippy::cast_possible_truncation,
  reason = "the logical quotient of a bounded dimension fits u32"
)]
fn logical_at(v: u32, scale120: u32) -> u32 {
  let s = u64::from(scale120.max(1));
  ((u64::from(v) * 120 + s / 2) / s) as u32
}

/// Scale a signed pixel adjustment to the output scale, preserving its sign.
fn phys_adj(v: i32, scale120: u32) -> i32 {
  let scaled = i32::try_from(phys_at(v.unsigned_abs(), scale120)).unwrap_or(0);
  if v < 0 { -scaled } else { scaled }
}

/// Build [`FontOptions`] from configuration for a font size of `px` physical
/// pixels at `scale120`, rounded to whole pixels for the Foot render style.
/// Metric adjustments scale with the output so they keep their logical size
/// across fractional-scale outputs.
fn font_options(main: &Main, px: f64, scale120: u32) -> FontOptions<'_> {
  let size = match main.render_style {
    RenderStyle::Foot => px.round().max(1.0),
    RenderStyle::Kitty => px.max(1.0),
  };
  let mut options = FontOptions::new(&main.font, size, main.subpixel);
  options.bold_family = main.font_bold.as_deref();
  options.italic_family = main.font_italic.as_deref();
  options.bold_italic_family = main.font_bold_italic.as_deref();
  options.fallback = &main.font_fallback;
  options.variations = &main.font_variations;
  options.features = &main.font_features;
  options.ligatures = main.ligatures;
  options.hinting = main.hinting;
  options.adjust_width = phys_adj(main.adjust_cell_width, scale120);
  options.adjust_height = phys_adj(main.adjust_cell_height, scale120);
  options.adjust_baseline = phys_adj(main.adjust_baseline, scale120);
  options.thicken = main.thicken;
  options.overflow = main.glyph_overflow;
  options.render_style = main.render_style;
  options.dpi = 96.0 * f64::from(scale120) / 120.0;
  options
}

/// Per-window overrides a daemon client may request; each falls back to config
/// when unset.
#[derive(Default)]
struct WindowOverrides {
  title:  Option<String>,
  app_id: Option<String>,
}

struct WindowLaunch {
  cwd:       Option<PathBuf>,
  env:       Vec<(String, String)>,
  command:   Vec<String>,
  hold:      bool,
  overrides: WindowOverrides,
  client:    Option<UnixStream>,
}

/// A child's exit status folded to a byte: its exit code, or 128 plus the
/// terminating signal.
#[expect(
  clippy::cast_possible_truncation,
  clippy::cast_sign_loss,
  reason = "a process exit code or 128+signal fits a byte"
)]
fn status_code(status: ExitStatus) -> u8 {
  status
    .code()
    .unwrap_or_else(|| 128 + status.signal().unwrap_or(0)) as u8
}

/// Filter pasted text before it reaches the shell: normalize newlines to CR
/// (collapsing CRLF) and drop control characters (C0 except tab/newline, DEL,
/// and C1) so a paste cannot inject an escape sequence. The bytes are decoded
/// as UTF-8 first, so multibyte text survives and a stray 8-bit control byte
/// becomes a replacement character rather than reaching the parser as a C1.
fn sanitize_paste(data: &[u8]) -> Vec<u8> {
  let text = String::from_utf8_lossy(data);
  let mut clean = String::with_capacity(text.len());
  let mut prev_cr = false;
  for c in text.chars() {
    match c {
      '\n' if prev_cr => {},
      '\n' => clean.push('\r'),
      '\t' | '\r' => clean.push(c),
      c if c.is_control() => {},
      c => clean.push(c),
    }
    prev_cr = c == '\r';
  }
  clean.into_bytes()
}

/// Columns/rows for a physical size, metrics, and padding.
#[expect(
  clippy::cast_possible_truncation,
  reason = "cols/rows are clamped to u16::MAX before the cast"
)]
fn grid_size(m: CellMetrics, w: u32, h: u32, pad: (u32, u32)) -> (u16, u16) {
  let cols = (w.saturating_sub(2 * pad.0) / m.width).max(1);
  let rows = (h.saturating_sub(2 * pad.1) / m.height).max(1);
  (
    cols.min(u32::from(u16::MAX)) as u16,
    rows.min(u32::from(u16::MAX)) as u16,
  )
}

fn row_cursor(
  grid: &Grid,
  y: usize,
  focused: bool,
  blink_on: bool,
) -> Option<(usize, CursorShape, bool)> {
  if grid.view_at_bottom() && grid.cursor().1 == y {
    let visible = grid.cursor_visible() && (!grid.cursor_blink() || blink_on);
    visible.then(|| (grid.cursor().0, grid.cursor_shape(), focused))
  } else {
    None
  }
}

/// Lead cells of the text-sizing blocks that start on a row above `y` and
/// continue into it. The block's glyph lives on the lead alone, so a row of
/// identical continuation cells still repaints differently when it changes.
fn row_sized_leads(grid: &Grid, y: usize) -> impl Iterator<Item = &Cell> {
  grid
    .view_row(y)
    .iter()
    .enumerate()
    .filter(|(_, c)| c.sized.as_ref().is_some_and(|s| s.dx == 0 && s.dy > 0))
    .filter_map(move |(x, _)| grid.sized_lead(y, x).map(|(lead, _)| lead))
}

fn row_snap(
  grid: &Grid,
  y: usize,
  focused: bool,
  blink_on: bool,
  rapid_on: bool,
  overlay: Option<&str>,
  preedit: Option<(usize, &str)>,
) -> RowSnap {
  let abs = grid.view_to_abs(y);
  let cells = grid.view_row(y).to_vec();
  let blink = row_blink_state(&cells, blink_on, rapid_on);
  RowSnap {
    cells,
    leads: row_sized_leads(grid, y).cloned().collect(),
    cursor: row_cursor(grid, y, focused, blink_on),
    sel: grid.selection_span_on(abs),
    search: grid.search_spans_on(abs),
    overlay: overlay.map(str::to_owned),
    preedit: preedit.map(|(c, t)| (c, t.to_owned())),
    blink,
  }
}

fn row_matches(
  snap: Option<&RowSnap>,
  grid: &Grid,
  y: usize,
  focused: bool,
  phases: (bool, bool),
  overlay: Option<&str>,
  preedit: Option<(usize, &str)>,
) -> bool {
  let Some(snap) = snap else { return false };
  let abs = grid.view_to_abs(y);
  let (blink_on, rapid_on) = phases;
  let blink = row_blink_state(grid.view_row(y), blink_on, rapid_on);
  snap.cells == grid.view_row(y)
    && snap.leads.iter().eq(row_sized_leads(grid, y))
    && snap.cursor == row_cursor(grid, y, focused, blink_on)
    && snap.sel == grid.selection_span_on(abs)
    && snap.search == grid.search_spans_on(abs)
    && snap.overlay.as_deref() == overlay
    && snap.preedit.as_ref().map(|(c, t)| (*c, t.as_str())) == preedit
    && snap.blink == blink
}

fn row_blink_state(cells: &[Cell], blink_on: bool, rapid_on: bool) -> u8 {
  let mut state = 0;
  if blink_on && cells.iter().any(|c| c.flags.contains(Flags::BLINK)) {
    state |= 1;
  }
  if rapid_on && cells.iter().any(|c| c.flags.contains(Flags::RAPID_BLINK)) {
    state |= 2;
  }
  state
}

fn sync_timer(
  ctx: &mut dyn WindowCtx,
  armed: &mut bool,
  needed: bool,
  token: u64,
  delay_ms: u64,
) {
  if needed == *armed {
    return;
  }
  *armed = needed;
  if needed {
    ctx.arm_timer(token, delay_ms);
  } else {
    ctx.cancel_timer(token);
  }
}

fn status_bar_text(tab: &Tab, grid: &Grid, indicator: bool) -> Option<String> {
  match (tab.confirm_close, tab.unicode_input.as_ref()) {
    (Some(scope), _) => {
      Some(format!("close {} with a running job? (y/n)", scope.noun()))
    },
    (None, Some(hex)) => Some(format!("unicode: U+{}", hex.to_uppercase())),
    _ if tab.searching => {
      let (n, total) = grid.search_count();
      Some(format!(
        "search: {}  [{n}/{total}]",
        grid.search_query().unwrap_or("")
      ))
    },
    _ if indicator && !grid.view_at_bottom() => {
      let (position, total) = grid.scroll_position();
      Some(format!("scrollback: {position}/{total}"))
    },
    _ => None,
  }
}

impl App {
  #[expect(
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    reason = "cursor rect coordinates are small logical pixels"
  )]
  fn ime_set_cursor(&self, ctx: &mut dyn WindowCtx, idx: usize) {
    let w = &self.windows[idx];
    let Some(session) = w.session() else {
      return;
    };
    let (cx, cy) = session.term.grid().cursor();
    let m = w.metrics;
    let scale = f64::from(w.scale120) / 120.0;
    let (pad_x, pad_y) = self.grid_origin(idx);
    let (pad_x, pad_y) = (f64::from(pad_x), f64::from(pad_y));
    let x = ((cx as f64).mul_add(f64::from(m.width), pad_x) / scale) as i32;
    let y = ((cy as f64).mul_add(f64::from(m.height), pad_y) / scale) as i32;
    let cw = (f64::from(m.width) / scale) as i32;
    let ch = (f64::from(m.height) / scale) as i32;
    ctx.set_ime_cursor(w.id, x, y, cw, ch);
  }

  fn ime_edit(&mut self, ctx: &mut dyn WindowCtx, idx: usize, edit: ImeEdit) {
    self.windows[idx].tab_mut().preedit = edit.preedit.unwrap_or_default();
    // The protocol applies the surrounding-text deletion before the commit.
    if let Some(delete) = edit.delete {
      self.ime_delete_surrounding(ctx, idx, delete);
    }
    if let Some(commit) = edit.commit
      && !commit.is_empty()
    {
      self.send_to_shell(ctx, idx, commit.as_bytes());
    }
    self.windows[idx].needs_draw = true;
    self.ime_set_cursor(ctx, idx);
  }

  /// Honor an IME delete-surrounding request by deleting from the shell:
  /// `before` backspaces then `after` forward-deletes. The protocol counts
  /// bytes; without the shell's line buffer this is a best-effort deletion that
  /// is exact for single-byte text, and bounded so a stray request cannot flood
  /// the shell.
  fn ime_delete_surrounding(
    &mut self,
    ctx: &mut dyn WindowCtx,
    idx: usize,
    (before, after): (u32, u32),
  ) {
    if before == 0 && after == 0 {
      return;
    }
    let mut bytes = vec![0x7F; before.min(4096) as usize];
    for _ in 0..after.min(4096) {
      bytes.extend_from_slice(b"\x1b[3~");
    }
    self.send_to_shell(ctx, idx, &bytes);
  }

  fn selection_text(&self, idx: usize) -> Option<String> {
    let text = self.windows[idx].session()?.term.grid().selection_text()?;
    (!text.is_empty()).then_some(text)
  }

  fn set_clipboard(&mut self, ctx: &mut dyn WindowCtx, idx: usize) {
    if let Some(text) = self.selection_text(idx) {
      self.clipboard.clone_from(&text);
      ctx.claim_clipboard(text);
    }
  }

  fn set_primary(&mut self, ctx: &mut dyn WindowCtx, idx: usize) {
    if let Some(text) = self.selection_text(idx) {
      self.primary_clip.clone_from(&text);
      ctx.claim_primary(text);
    }
  }

  fn handle_clipboard_ops(
    &mut self,
    ctx: &mut dyn WindowCtx,
    (widx, tidx): (usize, usize),
    ops: Vec<ClipboardOp>,
  ) {
    for op in ops {
      let allowed = match &op {
        ClipboardOp::Set { .. } => self.config.security.osc52.allows_copy(),
        ClipboardOp::Query { .. } => self.config.security.osc52.allows_query(),
      };
      if !allowed {
        continue;
      }
      match op {
        ClipboardOp::Set {
          primary: true,
          text,
        } => {
          self.primary_clip.clone_from(&text);
          ctx.claim_primary(text);
        },
        ClipboardOp::Set {
          primary: false,
          text,
        } => {
          self.clipboard.clone_from(&text);
          ctx.claim_clipboard(text);
        },
        ClipboardOp::Query { primary } => {
          let text = if primary {
            &self.primary_clip
          } else {
            &self.clipboard
          };
          let kind = if primary { 'p' } else { 'c' };
          let reply = format!(
            "\x1b]52;{kind};{}\x07",
            codec::base64_encode(text.as_bytes())
          );
          if let Some(session) = self.windows[widx].tabs[tidx].session.as_mut()
          {
            session.send_input(ctx, &[reply.as_bytes()]);
          }
        },
      }
    }
  }

  fn paste_bytes(&mut self, ctx: &mut dyn WindowCtx, idx: usize, data: &[u8]) {
    let Some(session) = self.windows[idx].session_mut() else {
      return;
    };
    session.term.scroll_to_bottom();
    let bracketed = session.term.grid().bracketed_paste();
    let clean = sanitize_paste(data);
    if bracketed {
      session.send_input(ctx, &[b"\x1b[200~", &clean, b"\x1b[201~"]);
    } else {
      session.send_input(ctx, &[&clean]);
    }
    self.windows[idx].needs_draw = true;
  }

  pub(super) fn spawn_helper(
    &mut self,
    cmd: &mut Command,
    what: &str,
    stdin: Stdio,
  ) -> Option<&mut Child> {
    self.reap_helpers();
    if self.helpers.len() >= MAX_HELPERS {
      tracing::warn!("{what}: {MAX_HELPERS} helpers still running; skipped");
      return None;
    }
    cmd.stdin(stdin).stdout(Stdio::null()).stderr(Stdio::null());
    match pty::spawn_helper(cmd) {
      Ok(child) => {
        self.helpers.push(child);
        self.helpers.last_mut()
      },
      Err(err) => {
        tracing::warn!("{what}: {err}");
        None
      },
    }
  }

  pub(super) fn reap_helpers(&mut self) {
    self
      .helpers
      .retain_mut(|child| matches!(child.try_wait(), Ok(None)));
  }

  /// Ring the bell for one tab. Only the tab on screen flashes.
  #[expect(
    clippy::disallowed_methods,
    reason = "configured bell command is a user feature"
  )]
  fn ring_bell(&mut self, ctx: &mut dyn WindowCtx, widx: usize, tidx: usize) {
    if self.config.bell.visual && self.windows[widx].active == tidx {
      self.start_flash(ctx, widx);
    }
    // `yes $'\a'` must not fork a process per byte.
    let due = self
      .last_bell_spawn
      .is_none_or(|last| last.elapsed() >= BELL_COMMAND_INTERVAL);
    if due && let Some((program, args)) = self.config.bell.command.split_first()
    {
      self.last_bell_spawn = Some(Instant::now());
      let mut cmd = Command::new(program);
      cmd.args(args);
      self.spawn_helper(&mut cmd, "bell command", Stdio::null());
    }
    if self.config.bell.urgent && !self.windows[widx].focused {
      ctx.request_attention(self.windows[widx].id);
    }
  }

  fn start_flash(&mut self, ctx: &mut dyn WindowCtx, idx: usize) {
    self.windows[idx].tab_mut().flashing = true;
    self.windows[idx].snaps.clear();
    self.windows[idx].needs_draw = true;
    if self.windows[idx].tab().flash_token.is_none() {
      let tok = self.alloc_token();
      self.windows[idx].tab_mut().flash_token = Some(tok);
      ctx.arm_timer(tok, FLASH_MS);
    }
  }

  #[expect(
    clippy::disallowed_methods,
    reason = "configured notifier is a user feature"
  )]
  fn send_notification(
    &mut self,
    widx: usize,
    tidx: usize,
    note: &Notification,
  ) {
    let Some((program, args)) = self.config.notify.command.split_first() else {
      return;
    };
    let title = note
      .title
      .clone()
      .or_else(|| self.windows[widx].tabs[tidx].title.clone())
      .unwrap_or_else(|| "beer".to_string());
    let mut cmd = Command::new(program);
    cmd.args(args).arg(title).arg(&note.body);
    self.spawn_helper(&mut cmd, "notify command", Stdio::null());
  }

  fn build_renderer(
    config: &Config,
    key: RendererKey,
  ) -> misstep::Result<Renderer> {
    use misstep::ResultExt as _;
    let px = key.font_size.px() * f64::from(key.scale120) / 120.0;
    let fonts = Fonts::new(&font_options(&config.main, px, key.scale120))
      .context("load font")?;
    let mut renderer = Renderer::new(fonts);
    renderer.set_alpha_blending(config.alpha_blending(false));
    renderer.set_render_style(config.main.render_style);
    renderer.set_line_scale(key.font_size.px() / config.main.font_size.px());
    Ok(renderer)
  }

  /// Build the renderer if needed and refresh the window's cached cell metrics.
  fn ensure_renderer(&mut self, idx: usize) {
    let key = self.windows[idx].renderer_key();
    let renderer = match self.renderers.entry(key) {
      Entry::Occupied(entry) => entry.into_mut(),
      Entry::Vacant(entry) => {
        match Self::build_renderer(&self.config, key) {
          Ok(renderer) => entry.insert(renderer),
          Err(err) => {
            tracing::warn!("rasterize font: {err}");
            return;
          },
        }
      },
    };
    self.windows[idx].metrics = renderer.metrics();
  }

  /// Keep the default glyph caches warm for resets and new windows.
  fn drop_unused_font_size(&mut self, font_size: FontSize) {
    if font_size != self.config.main.font_size
      && !self.windows.iter().any(|w| w.font_size == font_size)
    {
      self.renderers.retain(|key, _| key.font_size != font_size);
    }
  }

  fn set_scale(&mut self, ctx: &mut dyn WindowCtx, idx: usize, scale120: u32) {
    let scale120 = scale120.max(1);
    if scale120 == self.windows[idx].scale120 {
      return;
    }
    self.windows[idx].scale120 = scale120;
    self.ensure_renderer(idx);
    self.windows[idx].snaps.clear();
    self.resize_grid(ctx, idx);
    self.windows[idx].needs_draw = true;
  }

  fn change_font_size(
    &mut self,
    ctx: &mut dyn WindowCtx,
    idx: usize,
    new_size: FontSize,
  ) {
    let new_size = new_size.clamp(FontSize::ZOOM_MIN, FontSize::ZOOM_MAX);
    let old_size = self.windows[idx].font_size;
    if new_size == old_size {
      return;
    }
    self.windows[idx].font_size = new_size;
    self.drop_unused_font_size(old_size);
    self.resize_grid(ctx, idx);
    self.windows[idx].snaps.clear();
    self.windows[idx].bar_snaps.clear();
    self.windows[idx].needs_draw = true;
  }
}

/// Parse a configured cursor-style name into a [`CursorShape`].
fn cursor_shape_from(style: Option<&str>) -> Option<CursorShape> {
  match style? {
    "block" => Some(CursorShape::Block),
    "beam" | "bar" => Some(CursorShape::Beam),
    "underline" => Some(CursorShape::Underline),
    other => {
      tracing::warn!("unknown cursor style {other:?}");
      None
    },
  }
}

/// Generate `n` distinct same-length keyboard hint labels.
fn hint_labels(n: usize) -> Vec<String> {
  const ALPHABET: &[u8] = b"abcdefghijklmnopqrstuvwxyz";
  if n == 0 {
    return Vec::new();
  }
  let (mut width, mut capacity) = (1usize, 26usize);
  while capacity < n {
    width += 1;
    capacity *= 26;
  }
  (0..n)
    .map(|i| {
      let mut idx = i;
      let mut chars = vec![b'a'; width];
      for slot in chars.iter_mut().rev() {
        *slot = ALPHABET[idx % 26];
        idx /= 26;
      }
      String::from_utf8(chars).unwrap_or_default()
    })
    .collect()
}

#[cfg(test)]
mod tests {
  use super::{row_matches, row_snap, sanitize_paste};
  use crate::vt::Term;

  #[test]
  fn scaled_text_change_damages_continuation_rows() {
    let mut t = Term::new(10, 4);
    let mut parser = vte::Parser::new();
    t.feed(&mut parser, b"\x1b]66;s=2;1\x1b\\", (8, 16));
    let snaps: Vec<_> = (0..4)
      .map(|y| row_snap(t.grid(), y, true, true, true, None, None))
      .collect();
    t.feed(&mut parser, b"\x1b[2J\x1b[H\x1b]66;s=2;2\x1b\\", (8, 16));
    // Row 1 holds only continuation cells, identical for either glyph, yet
    // the lower half of the glyph is painted there.
    let matches = |y: usize| {
      row_matches(snaps.get(y), t.grid(), y, true, (true, true), None, None)
    };
    assert!(!matches(0));
    assert!(!matches(1));
    assert!(matches(2));
  }

  #[test]
  fn paste_normalizes_newlines() {
    assert_eq!(sanitize_paste(b"a\nb"), b"a\rb");
    // A CRLF pair collapses to a single carriage return.
    assert_eq!(sanitize_paste(b"a\r\nb"), b"a\rb");
    assert_eq!(sanitize_paste(b"a\tb"), b"a\tb");
  }

  #[test]
  fn paste_strips_control_injection() {
    // ESC, DEL, and a C1 control (U+009B, the 8-bit CSI) are all removed, so a
    // paste cannot break out of bracketed paste or inject a control sequence.
    assert_eq!(sanitize_paste(b"a\x1b[201~b"), b"a[201~b");
    assert_eq!(sanitize_paste(b"a\x7fb"), b"ab");
    assert_eq!(sanitize_paste("a\u{009b}b".as_bytes()), b"ab");
  }

  #[test]
  fn paste_preserves_unicode() {
    // Multibyte text whose bytes fall in 0x80-0x9f must survive intact.
    let s = "héllo — wörld";
    assert_eq!(sanitize_paste(s.as_bytes()), s.as_bytes());
  }
}
