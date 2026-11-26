//! Tabs of closed windows, kept running by a resident server with
//! `restore-sessions` until `--reattach` brings them back or they expire.

use std::time::Instant;

use beer_window::{WindowCtx, WindowId};

use super::{
  App,
  SYNC_TIMEOUT_MS,
  Tab,
  WindowLaunch,
  session::{PTY_READ_BUDGET, release_tab},
};
use crate::ipc;

/// A closed window's tabs, waiting for `--reattach`.
pub(super) struct Parked {
  tabs:           Vec<Tab>,
  active:         usize,
  title_override: Option<String>,
  font_size:      u32,
  /// Timer that ends the wait after `detached-lifetime`.
  expiry:         u64,
}

impl Parked {
  pub(super) fn parts_mut(
    &mut self,
  ) -> (usize, Option<String>, u32, &mut Vec<Tab>) {
    (
      self.active,
      self.title_override.clone(),
      self.font_size,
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
    let parked = self.new_parked(
      ctx,
      win.tabs,
      win.active,
      win.title_override,
      win.font_size,
    );
    self.parked.push(parked);
    self.window_gone(ctx, id);
    self.mark_unsaved(ctx);
  }

  /// Wrap a window's tabs for parking, starting their `detached-lifetime`.
  pub(super) fn new_parked(
    &mut self,
    ctx: &mut dyn WindowCtx,
    tabs: Vec<Tab>,
    active: usize,
    title_override: Option<String>,
    font_size: u32,
  ) -> Parked {
    let expiry = self.alloc_token();
    let lifetime = self.config.main.detached_lifetime;
    if lifetime > 0 {
      ctx.arm_timer(expiry, lifetime.saturating_mul(1000));
    }
    Parked {
      tabs,
      active,
      title_override,
      font_size,
      expiry,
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
