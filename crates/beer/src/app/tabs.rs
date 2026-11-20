//! Several terminals behind one surface, one of them on screen.

use std::path::PathBuf;

use beer_window::{PointerButton, WindowCtx};

use super::{App, Tab};
use crate::{
  bindings::Action,
  render::TabLabel,
  theme::Rgb,
  vt::{CommandState, Progress},
};

const fn derive_activity(
  progress: Option<Progress>,
  cmd: CommandState,
  busy: bool,
) -> Activity {
  match (progress, cmd) {
    (Some(Progress::Normal(_)), _) => Activity::Running,
    (Some(Progress::Error), _) => Activity::Failed,
    // The exit mark describes the previous command, so a running job wins.
    (_, CommandState::Exited(0)) if !busy => Activity::Ok,
    (_, CommandState::Exited(_)) if !busy => Activity::Failed,
    (_, CommandState::Running) => Activity::Running,
    _ if busy => Activity::Running,
    _ => Activity::Idle,
  }
}

/// What a tab is doing, from its OSC 133 marks, its OSC 9;4 progress, and
/// whether its pty has a foreground job other than the shell.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub(super) enum Activity {
  #[default]
  Idle,
  Running,
  Ok,
  Failed,
}

/// What a pending y/n confirmation will close once answered.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum ConfirmClose {
  Tab,
  Window,
}

impl ConfirmClose {
  pub(super) const fn noun(self) -> &'static str {
    match self {
      Self::Tab => "tab",
      Self::Window => "terminal",
    }
  }
}

impl App {
  /// Locate a tab by predicate, as `(window, tab)`, searching background tabs
  /// too.
  pub(super) fn tab_where(
    &self,
    pred: impl Fn(&Tab) -> bool,
  ) -> Option<(usize, usize)> {
    self
      .windows
      .iter()
      .enumerate()
      .find_map(|(w, win)| win.tabs.iter().position(&pred).map(|t| (w, t)))
  }

  /// Whether `action` should be consumed by window `widx` rather than reach
  /// the shell. Tab navigation in a window with one tab does nothing, so its
  /// chords fall through.
  pub(super) fn tab_action_applies(&self, widx: usize, action: Action) -> bool {
    !matches!(
      action,
      Action::TabNext
        | Action::TabPrev
        | Action::TabMoveLeft
        | Action::TabMoveRight
        | Action::TabGoto(_)
    ) || self.windows[widx].tabs.len() > 1
  }

  /// Open a tab in window `widx` after the active one and switch to it.
  pub(super) fn new_tab(&mut self, ctx: &mut dyn WindowCtx, widx: usize) {
    let cwd = self
      .config
      .tabs
      .inherit_cwd
      .then(|| {
        self.windows[widx]
          .session()
          .and_then(|s| s.term.cwd())
          .map(PathBuf::from)
      })
      .flatten();
    if self.windows[widx].focused {
      self.report_focus(ctx, widx, false);
    }
    self.forget_input(ctx, widx);
    let pty_token = self.alloc_token();
    let win = &mut self.windows[widx];
    let at = win.active + 1;
    win.tabs.insert(
      at,
      Tab::new(cwd, Vec::new(), Vec::new(), false, None, pty_token),
    );
    win.active = at;
    // The bar may have just appeared, which shrinks every tab's grid.
    self.resize_grid(ctx, widx);
    if self.windows[widx].width > 1 {
      self.spawn_session(ctx, widx, at);
    }
    self.after_switch(ctx, widx);
  }

  /// Close tab `tidx` of window `widx`. With `tabs.confirm-close` set, a tab
  /// running a foreground job is brought on screen and asks first.
  pub(super) fn close_tab(
    &mut self,
    ctx: &mut dyn WindowCtx,
    widx: usize,
    tidx: usize,
  ) {
    let last = self.windows[widx].tabs.len() == 1;
    let busy = (self.config.tabs.confirm_close
      || (last && self.config.main.confirm_close))
      && self.windows[widx].tabs[tidx]
        .session
        .as_ref()
        .is_some_and(|s| s.pty.has_foreground_job());
    if !busy {
      self.drop_tab(ctx, widx, tidx, 0);
      return;
    }
    self.activate_tab(ctx, widx, tidx);
    let win = &mut self.windows[widx];
    if win.active == tidx {
      win.tab_mut().confirm_close = Some(ConfirmClose::Tab);
      win.needs_draw = true;
    }
  }

  /// Show tab `to` of window `widx`. Refused while a close prompt is pending,
  /// since the prompt belongs to the tab on screen.
  pub(super) fn activate_tab(
    &mut self,
    ctx: &mut dyn WindowCtx,
    widx: usize,
    to: usize,
  ) {
    let win = &self.windows[widx];
    if to >= win.tabs.len()
      || to == win.active
      || win.tab().confirm_close.is_some()
    {
      return;
    }
    let focused = win.focused;
    if focused {
      self.report_focus(ctx, widx, false);
    }
    self.forget_input(ctx, widx);
    let win = &mut self.windows[widx];
    win.active = to;
    self.after_switch(ctx, widx);
    if focused {
      self.report_focus(ctx, widx, true);
    }
  }

  /// Step `delta` tabs from the active one, wrapping when `tabs.cycle` is set.
  #[expect(
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss,
    reason = "a window never holds anywhere near isize::MAX tabs"
  )]
  pub(super) fn step_tab(
    &mut self,
    ctx: &mut dyn WindowCtx,
    widx: usize,
    delta: isize,
  ) {
    let (n, active) = (
      self.windows[widx].tabs.len() as isize,
      self.windows[widx].active as isize,
    );
    if n < 2 {
      return;
    }
    let to = if self.config.tabs.cycle {
      (active + delta).rem_euclid(n)
    } else {
      (active + delta).clamp(0, n - 1)
    };
    self.activate_tab(ctx, widx, to as usize);
  }

  /// Move the active tab `delta` places along the bar, without wrapping.
  pub(super) fn move_tab(&mut self, widx: usize, delta: isize) {
    let win = &mut self.windows[widx];
    let n = win.tabs.len();
    let Some(to) = win
      .active
      .checked_add_signed(delta)
      .filter(|&to| to < n && n > 1)
    else {
      return;
    };
    let tab = win.tabs.remove(win.active);
    win.tabs.insert(to, tab);
    win.active = to;
    win.needs_draw = true;
  }

  /// Settle window `widx` after its set of tabs or its active tab changed.
  pub(super) fn after_switch(&mut self, ctx: &mut dyn WindowCtx, widx: usize) {
    let win = &mut self.windows[widx];
    win.snaps.clear();
    win.hovered_link = None;
    win.needs_draw = true;
    let id = win.id;
    win.tab_mut().unseen_output = false;
    let title = win
      .tab()
      .title
      .as_deref()
      .or(win.title_override.as_deref())
      .unwrap_or(&self.config.main.title);
    ctx.set_title(id, title);
    self.resize_grid(ctx, widx);
    self.update_activity_timers(ctx);
  }

  /// Forget presses and any drag selection made in the tab window `widx` is
  /// leaving, so their releases do not reach the next one.
  pub(super) fn forget_input(&mut self, ctx: &mut dyn WindowCtx, widx: usize) {
    let win = &mut self.windows[widx];
    win.last_report_cell = None;
    win.selection_press = None;
    win.last_click = None;
    if let Some(session) = win.session_mut() {
      session.term.grid_mut().cancel_armed_selection();
    }
    win.pressed_button = None;
    win.selecting = false;
    win.autoscroll = 0;
    if let Some(token) = win.autoscroll_token.take() {
      ctx.cancel_timer(token);
    }
    win.keys_down.clear();
  }

  /// Route a click on the tab bar. Left activates the tab under the pointer
  /// and middle closes it.
  pub(super) fn tab_bar_press(
    &mut self,
    ctx: &mut dyn WindowCtx,
    widx: usize,
    (x, y): (f64, f64),
    button: PointerButton,
  ) {
    let win = &self.windows[widx];
    let (px, py) = (self.to_phys_f(win, x), self.to_phys_f(win, y));
    let Some(at) = self.bar_layout(widx).and_then(|l| l.hit(px, py)) else {
      return;
    };
    match button {
      PointerButton::Left => self.activate_tab(ctx, widx, at),
      PointerButton::Middle => self.close_tab(ctx, widx, at),
      _ => {},
    }
  }

  fn activity_colour(&self, tab: &Tab) -> Option<Rgb> {
    if !self.config.tabs.status {
      return None;
    }
    let theme = tab.session.as_ref().map(|s| s.term.theme());
    Some(match tab.activity {
      Activity::Running => {
        theme.map_or(Rgb(0xFA, 0xBD, 0x2F), |t| t.tab_unread)
      },
      Activity::Ok => theme.map_or(Rgb(0x98, 0x97, 0x1A), |t| t.palette[2]),
      Activity::Failed => theme.map_or(Rgb(0xCC, 0x24, 0x1D), |t| t.palette[1]),
      Activity::Idle => return None,
    })
  }

  /// Whether any window shows its tab bar, the only place activity is drawn.
  pub(super) fn wants_activity(&self) -> bool {
    self.config.tabs.status
      && (0..self.windows.len()).any(|i| self.tab_bar_thickness(i) > 0)
  }

  /// Recompute every tab's activity, flagging a repaint for each window whose
  /// bar changed.
  pub(super) fn sample_activity(&mut self) {
    for win in &mut self.windows {
      for tab in &mut win.tabs {
        let Some(session) = tab.session.as_ref() else {
          continue;
        };
        let next = derive_activity(
          session.term.progress(),
          session.term.command_state(),
          session.pty.has_foreground_job(),
        );
        if tab.activity != next {
          tab.activity = next;
          win.needs_draw = true;
        }
      }
    }
  }

  /// The labels the bar draws, one per tab of window `widx`.
  pub(super) fn tab_labels(&self, widx: usize) -> Vec<TabLabel> {
    self.windows[widx]
      .tabs
      .iter()
      .enumerate()
      .map(|(i, tab)| {
        let title = tab
          .title
          .as_deref()
          .unwrap_or(&self.config.tabs.default_title);
        TabLabel {
          text:   if self.config.tabs.number_labels {
            format!("{} {title}", i + 1)
          } else {
            title.to_owned()
          },
          unread: tab.unseen_output,
          marker: self.activity_colour(tab),
        }
      })
      .collect()
  }
}

#[cfg(test)]
mod tests {
  use super::{Activity, CommandState, Progress, derive_activity};

  #[test]
  fn a_shell_without_integration_still_reports_work() {
    let bare = CommandState::Unknown;
    assert_eq!(derive_activity(None, bare, true), Activity::Running);
    assert_eq!(derive_activity(None, bare, false), Activity::Idle);
  }

  #[test]
  fn shell_integration_distinguishes_success_from_failure() {
    assert_eq!(
      derive_activity(None, CommandState::Exited(0), false),
      Activity::Ok
    );
    assert_eq!(
      derive_activity(None, CommandState::Exited(1), false),
      Activity::Failed
    );
    assert_eq!(
      derive_activity(None, CommandState::Exited(-1), false),
      Activity::Failed
    );
    assert_eq!(
      derive_activity(None, CommandState::Done, false),
      Activity::Idle
    );
  }

  #[test]
  fn a_running_job_outranks_a_stale_exit_mark() {
    assert_eq!(
      derive_activity(None, CommandState::Exited(0), true),
      Activity::Running
    );
    assert_eq!(
      derive_activity(None, CommandState::Exited(3), true),
      Activity::Running
    );
  }

  #[test]
  fn progress_outranks_everything() {
    assert_eq!(
      derive_activity(Some(Progress::Normal(42)), CommandState::Prompt, false),
      Activity::Running
    );
    assert_eq!(
      derive_activity(Some(Progress::Error), CommandState::Running, true),
      Activity::Failed
    );
  }
}
