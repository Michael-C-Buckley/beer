//! Saving a `restore-sessions` server's windows to disk and rebuilding them
//! when the server starts again.

use std::{
  env,
  fs::{self, DirBuilder, OpenOptions},
  io::{self, Write as _},
  os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _},
  path::{Path, PathBuf},
  time::{Duration, SystemTime, UNIX_EPOCH},
};

use beer_window::WindowCtx;
use serde::{Deserialize, Serialize};

use super::{
  App,
  SAVE_TOKEN,
  Tab,
  WindowLaunch,
  WindowOverrides,
  park::ParkedWindow,
  resume::Resume,
};

/// How long output may go unsaved, so a crash loses at most this much.
const SAVE_DELAY_MS: u64 = 30_000;
const INDEX: &str = "session.toml";

#[derive(Serialize, Deserialize)]
struct SavedSession {
  #[serde(default)]
  windows: Vec<SavedWindow>,
}

#[derive(Serialize, Deserialize)]
struct SavedWindow {
  /// Closed and waiting for `--reattach` rather than on screen.
  parked:         bool,
  /// When a parked window closed, in seconds since the Unix epoch.
  closed:         Option<u64>,
  active:         usize,
  title_override: Option<String>,
  font_size:      crate::config::FontSize,
  #[serde(default)]
  alt_colors:     bool,
  tabs:           Vec<SavedTab>,
}

#[derive(Serialize, Deserialize)]
struct SavedTab {
  /// The tab's screen and scrollback as VT bytes, relative to the index.
  file:   String,
  cwd:    Option<PathBuf>,
  title:  Option<String>,
  /// The program to start again, from its `OSC 7577` report.
  resume: Option<Resume>,
}

impl App {
  /// The snapshot directory for this server's Wayland display.
  fn session_dir(&self) -> Option<PathBuf> {
    let instance = self.ipc_instance.as_deref()?;
    let state = env::var_os("XDG_STATE_HOME")
      .filter(|dir| !dir.is_empty())
      .map(PathBuf::from)
      .or_else(|| {
        env::var_os("HOME").map(|home| Path::new(&home).join(".local/state"))
      })?;
    Some(state.join("beer").join(format!("session-{instance}")))
  }

  /// Arm the save timer after a change worth keeping, unless one is pending.
  pub(super) fn mark_unsaved(&mut self, ctx: &mut dyn WindowCtx) {
    if self.parks_on_close() && !self.save_armed {
      self.save_armed = true;
      ctx.arm_timer(SAVE_TOKEN, SAVE_DELAY_MS);
    }
  }

  /// Write every open and parked window, rewriting only the tabs whose
  /// content changed since the last save.
  pub(super) fn save_session(&mut self, ctx: &mut dyn WindowCtx) {
    if self.save_armed {
      self.save_armed = false;
      ctx.cancel_timer(SAVE_TOKEN);
    }
    if !self.parks_on_close() {
      return;
    }
    let Some(dir) = self.session_dir() else {
      return;
    };
    if let Err(err) = self.write_session(&dir) {
      tracing::warn!("save session to {}: {err}", dir.display());
    }
  }

  fn write_session(&mut self, dir: &Path) -> io::Result<()> {
    DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
    let mut windows = Vec::new();
    let mut files = Vec::new();
    let max_scrollback = self.config.main.saved_scrollback;
    let open = self.windows.iter_mut().map(|win| {
      (
        None,
        win.active,
        win.title_override.clone(),
        win.font_size,
        win.alt_colors,
        &mut win.tabs,
      )
    });
    let parked = self.parked.iter_mut().map(|parked| {
      let (active, title_override, font_size, alt_colors, closed, tabs) =
        parked.parts_mut();
      (Some(closed), active, title_override, font_size, alt_colors, tabs)
    });
    for (closed, active, title_override, font_size, alt_colors, tabs) in
      open.chain(parked)
    {
      let mut saved_tabs = Vec::new();
      for tab in tabs.iter_mut() {
        let file = format!("tab-{}.vt", tab.pty_token);
        let Some(session) = tab.session.as_ref() else {
          // Restored and not yet spawned, so its bytes are still pending.
          if let Some(bytes) = tab.restore.as_deref() {
            write_private(&dir.join(&file), bytes)?;
          }
          saved_tabs.push(SavedTab {
            file:   file.clone(),
            cwd:    tab.launch_cwd.clone(),
            title:  tab.title.clone(),
            resume: tab.pending_resume.clone(),
          });
          files.push(file);
          continue;
        };
        if tab.unsaved || !dir.join(&file).exists() {
          let mut bytes = Vec::new();
          session.term.grid().write_vt(max_scrollback, &mut bytes);
          write_private(&dir.join(&file), &bytes)?;
          tab.unsaved = false;
        }
        saved_tabs.push(SavedTab {
          file:   file.clone(),
          cwd:    session
            .term
            .cwd()
            .map(PathBuf::from)
            .or_else(|| tab.launch_cwd.clone()),
          title:  tab.title.clone(),
          resume: tab.resume_record().cloned(),
        });
        files.push(file);
      }
      windows.push(SavedWindow {
        parked: closed.is_some(),
        closed: closed.and_then(|at: SystemTime| {
          at.duration_since(UNIX_EPOCH)
            .ok()
            .map(|since| since.as_secs())
        }),
        active,
        title_override,
        font_size,
        alt_colors,
        tabs: saved_tabs,
      });
    }
    let index = toml::to_string(&SavedSession { windows })
      .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))?;
    write_private(&dir.join(INDEX), index.as_bytes())?;
    for entry in fs::read_dir(dir)? {
      let path = entry?.path();
      let stale =
        path
          .file_name()
          .and_then(|name| name.to_str())
          .is_some_and(|name| {
            name.starts_with("tab-") && !files.iter().any(|file| file == name)
          });
      if stale {
        fs::remove_file(path)?;
      }
    }
    Ok(())
  }

  /// Reopen the windows saved by the last server and park the ones that were
  /// closed. Each tab starts a new shell in its directory below its old
  /// content.
  pub(super) fn restore_session(&mut self, ctx: &mut dyn WindowCtx) {
    if !self.parks_on_close() {
      return;
    }
    let Some(dir) = self.session_dir() else {
      return;
    };
    let saved = match fs::read_to_string(dir.join(INDEX)) {
      Ok(text) => text,
      Err(err) if err.kind() == io::ErrorKind::NotFound => return,
      Err(err) => {
        tracing::warn!("read saved session: {err}");
        return;
      },
    };
    let session: SavedSession = match toml::from_str(&saved) {
      Ok(session) => session,
      Err(err) => {
        tracing::warn!("parse saved session: {err}");
        return;
      },
    };
    for window in session.windows {
      let mut tabs = Vec::new();
      for saved_tab in window.tabs {
        let pty_token = self.alloc_token();
        let mut tab = Tab::new(
          saved_tab.cwd,
          Vec::new(),
          Vec::new(),
          false,
          None,
          pty_token,
        );
        tab.restored = true;
        tab.title = saved_tab.title;
        tab.pending_resume = saved_tab.resume;
        tab.restore = fs::read(dir.join(&saved_tab.file))
          .inspect_err(|err| tracing::warn!("read {}: {err}", saved_tab.file))
          .ok();
        tabs.push(tab);
      }
      if tabs.is_empty() {
        continue;
      }
      let active = window.active.min(tabs.len() - 1);
      let parked = self.new_parked(ctx, ParkedWindow {
        tabs,
        active,
        title_override: window.title_override,
        font_size: window.font_size,
        alt_colors: window.alt_colors,
        closed: window.closed.map_or_else(SystemTime::now, |secs| {
          UNIX_EPOCH + Duration::from_secs(secs)
        }),
      });
      if window.parked {
        self.parked.push(parked);
      } else {
        let launch = WindowLaunch {
          cwd:       None,
          env:       Vec::new(),
          command:   Vec::new(),
          hold:      false,
          overrides: WindowOverrides::default(),
          client:    None,
        };
        self.open_parked(ctx, launch, parked);
      }
    }
  }
}

/// Replace `path` with `bytes` in one step, readable by the owner only.
fn write_private(path: &Path, bytes: &[u8]) -> io::Result<()> {
  let partial = path.with_extension("partial");
  let mut file = OpenOptions::new()
    .write(true)
    .create(true)
    .truncate(true)
    .mode(0o600)
    .open(&partial)?;
  file.write_all(bytes)?;
  file.sync_data()?;
  fs::rename(partial, path)
}
