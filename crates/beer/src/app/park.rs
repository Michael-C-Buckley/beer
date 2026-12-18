//! Tabs of closed windows, kept running by a resident server with
//! `restore-sessions` until `--reattach` brings them back or they expire.

use std::{
  env,
  fmt::Write as _,
  fs,
  path::Path,
  time::{Duration, Instant, SystemTime},
};

use beer_window::{WindowCtx, WindowId};

use super::{
  App,
  SYNC_TIMEOUT_MS,
  Tab,
  WindowLaunch,
  session::{PTY_READ_BUDGET, release_tab},
};
use crate::{config::FontSize, ipc};

/// Metadata of a closed window being parked.
pub(super) struct ParkedWindow {
  pub(super) tabs:           Vec<Tab>,
  pub(super) active:         usize,
  pub(super) title_override: Option<String>,
  pub(super) font_size:      FontSize,
  pub(super) alt_colors:     bool,
  pub(super) closed:         SystemTime,
}

/// A closed window's tabs, waiting for `--reattach`.
pub(super) struct Parked {
  tabs:           Vec<Tab>,
  active:         usize,
  title_override: Option<String>,
  font_size:      FontSize,
  alt_colors:     bool,
  /// Timer that ends the wait after `detached-lifetime`.
  expiry:         u64,
  closed:         SystemTime,
}

impl Parked {
  pub(super) fn parts_mut(
    &mut self,
  ) -> (usize, Option<String>, FontSize, bool, SystemTime, &mut Vec<Tab>) {
    (
      self.active,
      self.title_override.clone(),
      self.font_size,
      self.alt_colors,
      self.closed,
      &mut self.tabs,
    )
  }
}

impl App {
  pub(super) const fn parks_on_close(&self) -> bool {
    self.resident && self.config.main.restore_sessions
  }

  /// Close window `id` but keep its tabs and their shells in [`Self::parked`].
  pub(super) fn park(&mut self, ctx: &mut dyn WindowCtx, id: WindowId) {
    let Some(idx) = self.win_index(id) else {
      return;
    };
    let mut win = self.take_window(ctx, idx);
    for tab in &mut win.tabs {
      for token in [tab.flash_token.take(), tab.sync_token.take()]
        .into_iter()
        .flatten()
      {
        ctx.cancel_timer(token);
      }
      if let Some(client) = tab.client.take() {
        ipc::send_exit(client, 0);
      }
      tab.confirm_close = None;
      tab.flashing = false;
      tab.preedit.clear();
    }
    let parked = self.new_parked(ctx, ParkedWindow {
      tabs:           win.tabs,
      active:         win.active,
      title_override: win.title_override,
      font_size:      win.font_size,
      alt_colors:     win.alt_colors,
      closed:         SystemTime::now(),
    });
    self.parked.push(parked);
    self.window_gone(ctx, id);
    self.mark_unsaved(ctx);
  }

  /// Wrap the tabs of a closed window for parking, running out their
  /// `detached-lifetime` from `window.closed`.
  pub(super) fn new_parked(
    &mut self,
    ctx: &mut dyn WindowCtx,
    window: ParkedWindow,
  ) -> Parked {
    let expiry = self.alloc_token();
    let lifetime = Duration::from_secs(self.config.main.detached_lifetime);
    if !lifetime.is_zero() {
      let left =
        lifetime.saturating_sub(window.closed.elapsed().unwrap_or_default());
      let millis = u64::try_from(left.as_millis()).unwrap_or(u64::MAX);
      ctx.arm_timer(expiry, millis.max(1));
    }
    Parked {
      tabs: window.tabs,
      active: window.active,
      title_override: window.title_override,
      font_size: window.font_size,
      alt_colors: window.alt_colors,
      expiry,
      closed: window.closed,
    }
  }

  /// Open a window for `launch` holding `parked`'s tabs in place of a new
  /// shell.
  pub(super) fn open_parked(
    &mut self,
    ctx: &mut dyn WindowCtx,
    mut launch: WindowLaunch,
    parked: Parked,
  ) -> WindowId {
    ctx.cancel_timer(parked.expiry);
    let client = launch.client.take();
    let mut tabs = parked.tabs;
    for tab in tabs.iter_mut().filter(|tab| tab.sync_active()) {
      let token = self.alloc_token();
      tab.sync_token = Some(token);
      ctx.arm_timer(token, SYNC_TIMEOUT_MS);
    }
    let id = self.open(ctx, launch);
    let idx = self.windows.len() - 1;
    let win = &mut self.windows[idx];
    win.tabs = tabs;
    win.active = parked.active;
    win.title_override =
      parked.title_override.or_else(|| win.title_override.take());
    win.font_size = parked.font_size;
    win.alt_colors = parked.alt_colors;
    win.tab_mut().client = client;
    let title = win
      .tab()
      .title
      .as_deref()
      .or(win.title_override.as_deref())
      .unwrap_or(&self.config.main.title);
    ctx.set_title(id, title);
    self.mark_unsaved(ctx);
    id
  }

  /// The parked windows for `beer --list`, newest first and numbered the way
  /// `--reattach=N` counts them.
  pub(super) fn list_parked(&self) -> String {
    let home = env::var_os("HOME");
    let lifetime = Duration::from_secs(self.config.main.detached_lifetime);
    let mut text = String::new();
    for (nth, parked) in self.parked.iter().rev().enumerate() {
      let age = parked.closed.elapsed().unwrap_or_default();
      let _ = write!(text, "{}  closed {} ago", nth + 1, short_duration(age));
      if !lifetime.is_zero() {
        let left = lifetime.saturating_sub(age);
        let _ = write!(text, ", expires in {}", short_duration(left));
      }
      text.push('\n');
      for tab in &parked.tabs {
        let (program, cwd) = tab.session.as_ref().map_or_else(
          || {
            let program = tab
              .pending_resume
              .as_ref()
              .and_then(|resume| resume.argv.first())
              .map_or("shell", String::as_str);
            (format!("{program}, not started"), tab.launch_cwd.as_deref())
          },
          |session| {
            let pid = session
              .pty
              .foreground_group()
              .unwrap_or_else(|| session.pty.pid());
            let program = fs::read_to_string(format!("/proc/{pid}/comm"))
              .map_or_else(
                |_| "?".to_owned(),
                |comm| comm.trim_end().to_owned(),
              );
            let cwd = session.term.cwd().map(Path::new);
            (program, cwd.or(tab.launch_cwd.as_deref()))
          },
        );
        let cwd = cwd.map_or_else(String::new, |cwd| {
          match home.as_deref().and_then(|home| cwd.strip_prefix(home).ok()) {
            Some(rest) if rest.as_os_str().is_empty() => "~".to_owned(),
            Some(rest) => format!("~/{}", rest.display()),
            None => cwd.display().to_string(),
          }
        });
        let _ = writeln!(text, "   {program}  {cwd}");
      }
    }
    text
  }

  /// Kill the shells of the parked window whose expiry timer is `token`.
  pub(super) fn expire_parked(
    &mut self,
    ctx: &mut dyn WindowCtx,
    token: u64,
  ) -> bool {
    let Some(pidx) = self.parked.iter().position(|p| p.expiry == token) else {
      return false;
    };
    for tab in self.parked.remove(pidx).tabs {
      release_tab(ctx, tab, 0);
    }
    self.mark_unsaved(ctx);
    true
  }

  /// The parked window and tab whose pty is watched under `token`.
  pub(super) fn parked_tab(&self, token: u64) -> Option<(usize, usize)> {
    self.parked.iter().enumerate().find_map(|(pidx, parked)| {
      parked
        .tabs
        .iter()
        .position(|tab| tab.pty_token == token)
        .map(|tidx| (pidx, tidx))
    })
  }

  /// Feed a parked tab's output, answer the queries in it, and drop the tab
  /// once its shell hangs up. Bells, clipboard writes and notifications from a
  /// window nobody can see are discarded.
  pub(super) fn read_parked(
    &mut self,
    ctx: &mut dyn WindowCtx,
    pidx: usize,
    tidx: usize,
  ) {
    let tab = &mut self.parked[pidx].tabs[tidx];
    let (fed, hung_up) = tab.drain(ctx, Instant::now() + PTY_READ_BUDGET);
    if fed && let Some(session) = tab.session.as_mut() {
      session.send_response(ctx);
      session.term.take_bell();
      session.term.take_clipboard_ops();
      session.term.take_notifications();
      session.term.take_theme_changed();
      tab.title = session.term.title().map(str::to_owned);
    }
    if fed {
      self.mark_unsaved(ctx);
    }
    if hung_up {
      self.drop_parked(ctx, pidx, tidx);
    }
  }

  pub(super) fn flush_parked(&mut self, ctx: &mut dyn WindowCtx, token: u64) {
    let session = self
      .parked
      .iter_mut()
      .flat_map(|parked| parked.tabs.iter_mut())
      .find_map(|tab| {
        tab
          .session
          .as_mut()
          .filter(|session| session.write_token == Some(token))
      });
    if let Some(session) = session {
      session.flush_input(ctx);
    }
  }

  /// Drop every parked tab whose shell has exited.
  pub(super) fn reap_parked(&mut self, ctx: &mut dyn WindowCtx) {
    let mut pidx = 0;
    while pidx < self.parked.len() {
      let exited = self.parked[pidx].tabs.iter_mut().position(|tab| {
        tab
          .session
          .as_mut()
          .is_some_and(|session| matches!(session.pty.try_wait(), Ok(Some(_))))
      });
      match exited {
        Some(tidx) => self.drop_parked(ctx, pidx, tidx),
        None => pidx += 1,
      }
    }
  }

  fn drop_parked(&mut self, ctx: &mut dyn WindowCtx, pidx: usize, tidx: usize) {
    let parked = &mut self.parked[pidx];
    release_tab(ctx, parked.tabs.remove(tidx), 0);
    if parked.tabs.is_empty() {
      ctx.cancel_timer(parked.expiry);
      self.parked.remove(pidx);
    } else if parked.active >= parked.tabs.len() || parked.active > tidx {
      parked.active = parked.active.saturating_sub(1);
    }
    self.mark_unsaved(ctx);
  }
}

/// `span` rounded down to its largest whole unit, such as `45s`, `12m` or `3h`.
fn short_duration(span: Duration) -> String {
  let secs = span.as_secs();
  match secs {
    0..60 => format!("{secs}s"),
    60..3600 => format!("{}m", secs / 60),
    3600..86_400 => format!("{}h", secs / 3600),
    _ => format!("{}d", secs / 86_400),
  }
}
