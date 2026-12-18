//! Keyboard input and terminal action handling.

use std::{
  io::Write as _,
  path::Path,
  process::{Command, Stdio},
  thread,
};

use beer_protocols::key;
use beer_window::{KeyEvent, KeyKind, WindowCtx};

use super::{App, ConfirmClose, WindowLaunch, WindowOverrides, hint_labels};
use crate::{bindings::Action, theme::Theme};
impl App {
  pub(super) fn write_to_pty(
    &mut self,
    ctx: &mut dyn WindowCtx,
    idx: usize,
    bytes: &[u8],
  ) {
    if let Some(session) = self.windows[idx].session_mut() {
      session.send_input(ctx, &[bytes]);
    }
  }

  pub(super) fn send_to_shell(
    &mut self,
    ctx: &mut dyn WindowCtx,
    idx: usize,
    bytes: &[u8],
  ) {
    if let Some(session) = self.windows[idx].session_mut() {
      session.term.scroll_to_bottom();
      session.term.grid_mut().clear_selection();
      session.send_input(ctx, &[bytes]);
    }
    self.windows[idx].needs_draw = true;
  }

  pub(super) fn handle_key(
    &mut self,
    ctx: &mut dyn WindowCtx,
    idx: usize,
    event: &KeyEvent,
  ) {
    let kind = if self.windows[idx].keys_down.insert(event.raw_code) {
      KeyKind::Press
    } else {
      KeyKind::Repeat
    };
    self.hide_pointer(ctx, idx);
    let tab = self.windows[idx].tab();
    if tab.confirm_close.is_some() {
      self.confirm_key(ctx, idx, event);
      return;
    }
    if tab.unicode_input.is_some() {
      self.unicode_key(ctx, idx, event);
      return;
    }
    if tab.url_mode {
      self.url_key(ctx, idx, event);
      return;
    }
    if tab.searching {
      self.search_key(idx, event);
      return;
    }
    if let Some(action) = self.bindings.action(event, self.modifiers)
      && self.tab_action_applies(idx, action)
    {
      self.dispatch_action(ctx, idx, action);
      return;
    }
    if let Some(text) = self.bindings.text(event, self.modifiers) {
      let bytes = text.to_vec();
      self.send_to_shell(ctx, idx, &bytes);
      return;
    }
    let (app_cursor, app_keypad, kitty) =
      self.windows[idx].session().map_or((false, false, 0), |s| {
        let g = s.term.grid();
        (g.app_cursor(), g.app_keypad(), g.kitty_flags())
      });
    let bytes = if kitty != 0 {
      key::kitty_encode(event, self.modifiers, kitty, kind, app_cursor)
    } else {
      key::encode(event, self.modifiers, app_cursor, app_keypad)
    };
    if let Some(bytes) = bytes {
      self.send_to_shell(ctx, idx, &bytes);
    }
  }

  pub(super) fn handle_key_release(
    &mut self,
    ctx: &mut dyn WindowCtx,
    idx: usize,
    event: &KeyEvent,
  ) {
    // A press from before a tab switch or focus change was never seen by this
    // tab's application.
    if !self.windows[idx].keys_down.remove(&event.raw_code) {
      return;
    }
    let (app_cursor, kitty) =
      self.windows[idx].session().map_or((false, 0), |s| {
        (s.term.grid().app_cursor(), s.term.grid().kitty_flags())
      });
    if kitty == 0 {
      return;
    }
    if let Some(bytes) = key::kitty_encode(
      event,
      self.modifiers,
      kitty,
      KeyKind::Release,
      app_cursor,
    ) {
      self.send_to_shell(ctx, idx, &bytes);
    }
  }

  fn unicode_key(
    &mut self,
    ctx: &mut dyn WindowCtx,
    idx: usize,
    event: &KeyEvent,
  ) {
    use beer_window::Keysym;
    match event.keysym {
      Keysym::Escape => self.windows[idx].tab_mut().unicode_input = None,
      Keysym::BackSpace => {
        if let Some(buf) = self.windows[idx].tab_mut().unicode_input.as_mut() {
          buf.pop();
        }
      },
      Keysym::Return | Keysym::KP_Enter | Keysym::space => {
        let buf = self.windows[idx]
          .tab_mut()
          .unicode_input
          .take()
          .unwrap_or_default();
        if let Some(c) = u32::from_str_radix(buf.trim(), 16)
          .ok()
          .and_then(char::from_u32)
        {
          let mut bytes = [0u8; 4];
          let s = c.encode_utf8(&mut bytes).as_bytes().to_vec();
          self.send_to_shell(ctx, idx, &s);
        }
      },
      _ => {
        if let Some(text) = event.utf8.as_ref() {
          let hex: String =
            text.chars().filter(char::is_ascii_hexdigit).collect();
          if let Some(buf) = self.windows[idx].tab_mut().unicode_input.as_mut()
            && buf.len() + hex.len() <= 6
          {
            buf.push_str(&hex);
          }
        }
      },
    }
    self.windows[idx].needs_draw = true;
  }

  fn url_key(&mut self, ctx: &mut dyn WindowCtx, idx: usize, event: &KeyEvent) {
    use beer_window::Keysym;
    match event.keysym {
      Keysym::Escape => self.exit_url_mode(idx),
      Keysym::BackSpace => {
        self.windows[idx].tab_mut().url_input.pop();
        self.windows[idx].needs_draw = true;
      },
      _ => {
        let Some(text) = event.utf8.as_ref() else {
          return;
        };
        for c in text.chars().filter(char::is_ascii_alphabetic) {
          self.windows[idx]
            .tab_mut()
            .url_input
            .push(c.to_ascii_lowercase());
        }
        let tab = self.windows[idx].tab();
        if let Some(i) = tab.url_labels.iter().position(|l| *l == tab.url_input)
        {
          let url = tab.url_hits[i].url.clone();
          let copy = tab.url_copy;
          self.exit_url_mode(idx);
          if copy {
            self.clipboard.clone_from(&url);
            ctx.claim_clipboard(url);
          } else {
            self.open_url(&url);
          }
        } else if !tab.url_labels.iter().any(|l| l.starts_with(&tab.url_input))
        {
          self.exit_url_mode(idx);
        } else {
          self.windows[idx].needs_draw = true;
        }
      },
    }
  }

  /// Handle a key while the close-confirmation prompt is up: `y` closes, `n`
  /// or Escape cancels.
  fn confirm_key(
    &mut self,
    ctx: &mut dyn WindowCtx,
    idx: usize,
    event: &KeyEvent,
  ) {
    use beer_window::Keysym;
    let id = self.windows[idx].id;
    match event.keysym {
      Keysym::y | Keysym::Y => {
        match self.windows[idx].tab_mut().confirm_close.take() {
          Some(ConfirmClose::Tab) => {
            let tidx = self.windows[idx].active;
            self.drop_tab(ctx, idx, tidx, 0);
          },
          _ => self.close(ctx, id),
        }
      },
      Keysym::n | Keysym::N | Keysym::Escape => {
        self.windows[idx].tab_mut().confirm_close = None;
        self.windows[idx].needs_draw = true;
      },
      _ => {},
    }
  }

  fn search_key(&mut self, idx: usize, event: &KeyEvent) {
    use beer_window::Keysym;
    let tab = self.windows[idx].tab_mut();
    let Some(session) = tab.session.as_mut() else {
      return;
    };
    let grid = session.term.grid_mut();
    match event.keysym {
      Keysym::Escape => {
        grid.clear_search();
        tab.searching = false;
      },
      Keysym::Return | Keysym::KP_Enter | Keysym::Up | Keysym::Page_Up => {
        grid.search_step(false);
      },
      Keysym::Down | Keysym::Page_Down => grid.search_step(true),
      Keysym::BackSpace => {
        let mut q = grid.search_query().unwrap_or("").to_string();
        q.pop();
        grid.set_search(&q);
      },
      _ => {
        if let Some(text) = event.utf8.as_ref() {
          let printable: String =
            text.chars().filter(|c| !c.is_control()).collect();
          if !printable.is_empty() {
            let mut q = grid.search_query().unwrap_or("").to_string();
            q.push_str(&printable);
            grid.set_search(&q);
          }
        }
      },
    }
    self.windows[idx].needs_draw = true;
  }

  pub(super) fn dispatch_action(
    &mut self,
    ctx: &mut dyn WindowCtx,
    idx: usize,
    action: Action,
  ) {
    match action {
      Action::Copy => self.set_clipboard(ctx, idx),
      Action::Paste => ctx.request_paste(self.windows[idx].id, false),
      Action::PastePrimary => ctx.request_paste(self.windows[idx].id, true),
      Action::ScrollPageUp => self.scroll_page(idx, true),
      Action::ScrollPageDown => self.scroll_page(idx, false),
      Action::ScrollTop => self.scroll_view(idx, isize::MAX),
      Action::ScrollBottom => {
        if let Some(s) = self.windows[idx].session_mut() {
          s.term.scroll_to_bottom();
          self.windows[idx].needs_draw = true;
        }
      },
      Action::SearchStart => self.toggle_search(idx),
      Action::FontIncrease => {
        let size = self.windows[idx].font_size.saturating_add_px(1);
        self.change_font_size(ctx, idx, size);
      },
      Action::FontDecrease => {
        let size = self.windows[idx].font_size.saturating_sub_px(1);
        self.change_font_size(ctx, idx, size);
      },
      Action::FontReset => {
        self.change_font_size(ctx, idx, self.config.main.font_size);
      },
      Action::Fullscreen => {
        let win = &mut self.windows[idx];
        win.fullscreen = !win.fullscreen;
        ctx.set_fullscreen(win.id, win.fullscreen);
      },
      Action::NewWindow => self.spawn_new_window(ctx, idx),
      Action::NewTab => self.new_tab(ctx, idx),
      Action::CloseTab => self.close_tab(ctx, idx, self.windows[idx].active),
      Action::TabNext => self.step_tab(ctx, idx, 1),
      Action::TabPrev => self.step_tab(ctx, idx, -1),
      Action::TabMoveLeft => self.move_tab(idx, -1),
      Action::TabMoveRight => self.move_tab(idx, 1),
      Action::TabGoto(n) => {
        let to = if n == 0 {
          self.windows[idx].tabs.len() - 1
        } else {
          usize::from(n) - 1
        };
        self.activate_tab(ctx, idx, to);
      },
      Action::JumpPromptUp => self.jump_prompt(idx, true),
      Action::JumpPromptDown => self.jump_prompt(idx, false),
      Action::PipeCommandOutput => self.pipe_command_output(idx),
      Action::PipeVisible => self.pipe_visible(idx),
      Action::PipeScrollback => self.pipe_scrollback(idx),
      Action::UrlMode => self.enter_url_mode(idx, false),
      Action::UrlCopy => self.enter_url_mode(idx, true),
      Action::UnicodeInput => {
        self.windows[idx].tab_mut().unicode_input = Some(String::new());
        self.windows[idx].needs_draw = true;
      },
      Action::ColorThemeToggle => self.toggle_color_theme(ctx, idx),
    }
  }

  pub(super) fn scroll_view(&mut self, idx: usize, delta: isize) {
    if let Some(s) = self.windows[idx].session_mut() {
      s.term.scroll_view(delta);
      self.windows[idx].needs_draw = true;
    }
  }

  #[expect(
    clippy::cast_possible_wrap,
    reason = "a page height never approaches isize::MAX"
  )]
  fn scroll_page(&mut self, idx: usize, up: bool) {
    if let Some(s) = self.windows[idx].session_mut() {
      let page = s.term.page() as isize;
      s.term.scroll_view(if up { page } else { -page });
      self.windows[idx].needs_draw = true;
    }
  }

  fn toggle_search(&mut self, idx: usize) {
    let tab = self.windows[idx].tab_mut();
    tab.searching = !tab.searching;
    if let Some(s) = tab.session.as_mut() {
      if tab.searching {
        s.term.grid_mut().set_search("");
      } else {
        s.term.grid_mut().clear_search();
      }
    }
    self.windows[idx].needs_draw = true;
  }

  fn jump_prompt(&mut self, idx: usize, up: bool) {
    if let Some(s) = self.windows[idx].session_mut() {
      s.term.grid_mut().jump_prompt(up);
      self.windows[idx].needs_draw = true;
    }
  }

  fn enter_url_mode(&mut self, idx: usize, copy: bool) {
    let Some(session) = self.windows[idx].session() else {
      return;
    };
    let hits = session.term.grid().visible_urls();
    if hits.is_empty() {
      return;
    }
    let labels = hint_labels(hits.len());
    let tab = self.windows[idx].tab_mut();
    tab.url_labels = labels;
    tab.url_hits = hits;
    tab.url_input = String::new();
    tab.url_mode = true;
    tab.url_copy = copy;
    self.windows[idx].needs_draw = true;
  }

  fn exit_url_mode(&mut self, idx: usize) {
    let tab = self.windows[idx].tab_mut();
    tab.url_mode = false;
    tab.url_copy = false;
    tab.url_hits.clear();
    tab.url_labels.clear();
    tab.url_input.clear();
    let win = &mut self.windows[idx];
    win.snaps.clear();
    win.needs_draw = true;
  }

  fn spawn_new_window(&mut self, ctx: &mut dyn WindowCtx, idx: usize) {
    let tab = self.windows[idx].tab();
    let cwd = tab
      .session
      .as_ref()
      .and_then(|s| s.term.cwd())
      .map(Path::new)
      .or_else(|| tab.launch_cwd.as_deref().filter(|dir| dir.is_dir()))
      .map(Path::to_path_buf);
    self.open(ctx, WindowLaunch {
      cwd,
      env: Vec::new(),
      command: Vec::new(),
      hold: false,
      overrides: WindowOverrides::default(),
      client: None,
    });
  }

  pub(super) fn alternate_scroll(
    &mut self,
    ctx: &mut dyn WindowCtx,
    idx: usize,
    up: bool,
    count: isize,
  ) {
    let app_cursor = self.windows[idx]
      .session()
      .is_some_and(|s| s.term.grid().app_cursor());
    let seq: &[u8] = match (up, app_cursor) {
      (true, false) => b"\x1b[A",
      (true, true) => b"\x1bOA",
      (false, false) => b"\x1b[B",
      (false, true) => b"\x1bOB",
    };
    for _ in 0..count {
      self.write_to_pty(ctx, idx, seq);
    }
  }

  #[expect(
    clippy::disallowed_methods,
    reason = "configured URL opener is a user feature"
  )]
  pub(super) fn open_url(&mut self, url: &str) {
    let Some((program, args)) = self.config.url.launch.split_first() else {
      return;
    };
    let mut cmd = Command::new(program);
    cmd.args(args).arg(url);
    self.spawn_helper(&mut cmd, "open url", Stdio::null());
  }

  fn pipe_command_output(&mut self, idx: usize) {
    let text = self.windows[idx]
      .session()
      .and_then(|s| s.term.grid().last_command_output());
    if let Some(text) = text {
      self.pipe_text(idx, text);
    }
  }

  /// Switch window `idx` between `[colors]` and `[colors-alt]`. Colours that
  /// programs changed through OSC escapes are reset, as on a config reload.
  fn toggle_color_theme(&mut self, ctx: &mut dyn WindowCtx, idx: usize) {
    let win = &mut self.windows[idx];
    win.alt_colors = !win.alt_colors;
    let theme = Theme::from_config(&self.config.window_colors(win.alt_colors));
    for session in win.tabs.iter_mut().filter_map(|t| t.session.as_mut()) {
      session.term.set_theme(theme.clone());
    }
    win.snaps.clear();
    win.bar_snaps.clear();
    win.needs_draw = true;
    self.mark_unsaved(ctx);
  }

  fn pipe_visible(&mut self, idx: usize) {
    if let Some(s) = self.windows[idx].session() {
      let text = s.term.grid().visible_text();
      self.pipe_text(idx, text);
    }
  }

  fn pipe_scrollback(&mut self, idx: usize) {
    if let Some(s) = self.windows[idx].session() {
      let text = s.term.grid().scrollback_text();
      self.pipe_text(idx, text);
    }
  }

  /// Spawn the configured pipe command, feeding `text` to its stdin. Shared by
  /// the pipe-command-output, pipe-visible, and pipe-scrollback actions.
  #[expect(
    clippy::disallowed_methods,
    reason = "configured pipe command is a user feature"
  )]
  fn pipe_text(&mut self, idx: usize, text: String) {
    let argv = &self.config.shell_integration.pipe_command;
    let Some((program, args)) = argv.split_first() else {
      return;
    };
    let mut cmd = Command::new(program);
    cmd.args(args);
    if let Some(cwd) = self.windows[idx].session().and_then(|s| s.term.cwd()) {
      cmd.current_dir(cwd);
    }
    let child = self.spawn_helper(&mut cmd, "pipe command", Stdio::piped());
    // Write from a thread: a command that never reads would block the loop.
    if let Some(mut stdin) = child.and_then(|c| c.stdin.take()) {
      thread::spawn(move || stdin.write_all(text.as_bytes()));
    }
  }
}
