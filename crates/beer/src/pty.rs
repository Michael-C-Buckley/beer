//! Pseudo-terminal: open a master/slave pair and run the user's shell on it.

use std::{
  env,
  ffi::{OsStr, OsString},
  fs,
  io,
  mem::zeroed,
  os::{
    fd::{AsFd, OwnedFd},
    unix::process::CommandExt,
  },
  path::Path,
  process::{Child, Command, ExitStatus, Stdio},
  ptr::null_mut,
};

use misstep::ResultExt as _;
use rustix::{
  fs::{OFlags, fcntl_getfl, fcntl_setfl},
  pty::{OpenptFlags, grantpt, ioctl_tiocgptpeer, openpt, unlockpt},
  termios::{Winsize, tcsetwinsize},
};

/// A running child process attached to a PTY master.
#[derive(Debug)]
pub struct Pty {
  master: OwnedFd,
  child:  Child,
}

#[expect(
  unsafe_code,
  reason = "killing the owned child process group during PTY teardown"
)]
impl Drop for Pty {
  fn drop(&mut self) {
    // Dropping `Child` does not stop it. The child is a session leader, so its
    // pid is also the process-group id we need to stop on window close.
    if matches!(self.child.try_wait(), Ok(None)) {
      let pid = self.child.id().cast_signed();
      // SAFETY: `pid` identifies the running child process group created by us.
      // The wait below reaps the child after the group is stopped.
      unsafe {
        libc::kill(-pid, libc::SIGKILL);
      }
    }
    let _ = self.child.wait();
  }
}

#[derive(Clone, Copy, Debug)]
pub struct SpawnOptions<'a> {
  pub cols:              u16,
  pub rows:              u16,
  pub cell:              (u16, u16),
  pub term:              &'a str,
  pub cwd:               Option<&'a Path>,
  pub env:               &'a [(String, String)],
  pub command:           &'a [String],
  pub window_id:         u64,
  pub shell_integration: bool,
  /// Ask the shell integration to wrap `ssh` so it installs beer's terminfo.
  pub ssh_terminfo:      bool,
  /// `OSC7577_TOKEN` for the child, which advertises Program Resume.
  pub resume_token:      Option<&'a str>,
}

#[expect(
  clippy::absolute_paths,
  reason = "PTY setup names platform process and filesystem types explicitly"
)]
impl Pty {
  /// Open a PTY, size it to `cols`x`rows` (with `cell` giving the cell size in
  /// pixels, so the kernel reports a pixel geometry for graphics clients), and
  /// exec the user's login shell on the slave end with `TERM=term`. When `cwd`
  /// is set the child starts there, so a new window inherits its parent's cwd.
  #[expect(
    clippy::disallowed_methods,
    unsafe_code,
    reason = "launching the configured shell and configuring its controlling \
              terminal are PTY boundaries"
  )]
  pub fn spawn(options: SpawnOptions<'_>) -> misstep::Result<Self> {
    let SpawnOptions {
      cols,
      rows,
      cell,
      term,
      cwd,
      env,
      command,
      window_id,
      shell_integration,
      ssh_terminfo,
      resume_token,
    } = options;
    let master =
      openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY | OpenptFlags::CLOEXEC)
        .context("open pty master")?;
    let flags = fcntl_getfl(&master).context("get pty master flags")?;
    fcntl_setfl(&master, flags | OFlags::NONBLOCK)
      .context("make pty master nonblocking")?;
    grantpt(&master).context("grantpt")?;
    unlockpt(&master).context("unlockpt")?;
    let slave =
      ioctl_tiocgptpeer(&master, OpenptFlags::RDWR | OpenptFlags::NOCTTY)
        .context("open pty slave")?;

    set_winsize(&master, cols, rows, cell)?;

    // Resolve the shell the way Ghostty and WezTerm do: `$SHELL` first, then
    // the passwd entry, then `/bin/sh`. A terminal launched from a display
    // manager often has no `SHELL` in its environment, so without the passwd
    // lookup the fallback would ignore the user's configured login shell.
    let shell = std::env::var_os("SHELL")
      .filter(|s| !s.is_empty())
      .or_else(passwd_shell)
      .unwrap_or_else(|| "/bin/sh".into());
    let argv0 = login_argv0(&shell);

    // Hand the slave to the child's stdio. try_clone gives O_CLOEXEC dups, so
    // the parent's copies and the controlling-tty handle vanish at exec.
    let ctty = slave.try_clone().context("dup slave")?;
    let (stdin, stdout, stderr) = (
      slave.try_clone().context("dup slave")?,
      slave.try_clone().context("dup slave")?,
      slave,
    );

    let mut cmd = command.first().map_or_else(
      || {
        let mut cmd = Command::new(&shell);
        cmd.arg0(&argv0);
        cmd
      },
      |program| {
        let mut cmd = Command::new(program);
        cmd.args(&command[1..]);
        cmd
      },
    );
    if command.is_empty() && shell_integration {
      configure_shell_integration(&shell, &mut cmd);
    }
    cmd
      .stdin(Stdio::from(stdin))
      .stdout(Stdio::from(stdout))
      .stderr(Stdio::from(stderr));
    // A directory that has gone away (or never existed here) would fail the
    // spawn outright; start in the inherited one instead.
    if let Some(dir) = cwd {
      if dir.is_dir() {
        cmd.current_dir(dir);
      } else {
        tracing::warn!("cwd {dir:?} is not a directory; ignoring it");
      }
    }
    // A daemon client forwards its environment; apply it first so the child
    // sees the client's session, then let beer's own invariants win over it.
    for (k, v) in env {
      cmd.env(k, v);
    }
    let term =
      resolve_term(term, &mut terminfo_probe(env, cmd.get_current_dir()));
    cmd.env("TERM", term)
            .env("COLORTERM", "truecolor")
            // Advertise Kitty graphics protocol compatibility. Yazi (and other
            // clients) gate `kgp` vs `kgp_old` on recognising the terminal
            // brand; KITTY_WINDOW_ID is the env check they use for Kitty.
            .env("KITTY_WINDOW_ID", window_id.to_string())
            .env("TERM_PROGRAM", "beer")
            .env("TERM_PROGRAM_VERSION", env!("CARGO_PKG_VERSION"))
            .env_remove("COLUMNS")
            .env_remove("LINES")
            .env_remove("TERMCAP")
            .env_remove("OSC7577_TOKEN")
            .env_remove("BEER_SSH_TERMINFO");
    if let Some(token) = resume_token {
      cmd.env("OSC7577_TOKEN", token);
    }
    if ssh_terminfo && command.is_empty() && shell_integration {
      cmd.env("BEER_SSH_TERMINFO", SSH_TERMINFO);
    }

    // Clear the mask so terminal-generated SIGINT and SIGQUIT reach the job.
    // SAFETY: these calls run only in the child before exec. `ctty` is a
    // valid fd captured by move.
    unsafe {
      cmd.pre_exec(move || {
        clear_signal_mask()?;
        rustix::process::setsid()?;
        rustix::process::ioctl_tiocsctty(&ctty)?;
        Ok(())
      });
    }

    let child = cmd.spawn().context("spawn shell")?;
    Ok(Self { master, child })
  }

  /// The PTY master, for reading child output and writing input.
  pub const fn master(&self) -> &OwnedFd {
    &self.master
  }

  /// Attempt one nonblocking write, returning zero on backpressure.
  pub fn try_write(&self, bytes: &[u8]) -> io::Result<usize> {
    // Bound work while the slave is actively draining input.
    let chunk = &bytes[..bytes.len().min(64 * 1024)];
    loop {
      match rustix::io::write(&self.master, chunk) {
        Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
        Ok(n) => return Ok(n),
        Err(rustix::io::Errno::INTR) => {},
        Err(rustix::io::Errno::AGAIN) => return Ok(0),
        Err(err) => return Err(err.into()),
      }
    }
  }

  /// Inform the kernel (and thus the child) of a new terminal size; `cell` is
  /// the cell size in pixels, carried into the winsize pixel fields.
  pub fn resize(
    &self,
    cols: u16,
    rows: u16,
    cell: (u16, u16),
  ) -> misstep::Result<()> {
    set_winsize(&self.master, cols, rows, cell)
  }

  /// Wait for the child to exit.
  #[cfg(test)]
  pub fn wait(&mut self) -> io::Result<ExitStatus> {
    self.child.wait()
  }

  /// The process id of the pty's first process.
  pub fn pid(&self) -> u32 {
    self.child.id()
  }

  /// Reap the child without blocking, returning its status if it has exited.
  pub fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
    self.child.try_wait()
  }

  /// Whether a foreground process other than the login shell is running, i.e.
  /// the terminal's foreground process group differs from the shell's own. A
  /// failed query reports no job so a close is never blocked spuriously.
  pub fn has_foreground_job(&self) -> bool {
    self
      .foreground_group()
      .is_some_and(|pgrp| pgrp != self.child.id())
  }

  /// The terminal's foreground process group, `None` when the query fails.
  pub fn foreground_group(&self) -> Option<u32> {
    rustix::termios::tcgetpgrp(self.master.as_fd())
      .ok()
      .and_then(|pgrp| u32::try_from(pgrp.as_raw_nonzero().get()).ok())
  }
}

const BASH_INTEGRATION: &str = include_str!("../shell/beer.bash");
const ZSH_INTEGRATION: &str = include_str!("../shell/beer.zsh");
const FISH_INTEGRATION: &str = include_str!("../shell/beer.fish");
const SSH_TERMINFO: &str = include_str!("../shell/ssh-terminfo.sh");

fn configure_shell_integration(shell: &OsStr, command: &mut Command) {
  let name = Path::new(shell)
    .file_name()
    .and_then(OsStr::to_str)
    .unwrap_or("");
  if name == "fish" {
    command.args(["--init-command", FISH_INTEGRATION]);
    return;
  }
  // Install under the runtime directory the child will see, or else this
  // process's; the child's forwarded environment is applied after this.
  let Some(runtime) = command
    .get_envs()
    .find(|(key, _)| *key == "XDG_RUNTIME_DIR")
    .and_then(|(_, value)| value)
    .map(OsStr::to_os_string)
    .or_else(|| env::var_os("XDG_RUNTIME_DIR"))
  else {
    return;
  };
  let dir = Path::new(&runtime).join("beer-shell-integration");
  if fs::create_dir_all(&dir).is_err() {
    return;
  }
  match name {
    "bash" => install_bash_integration(&dir, command),
    "zsh" => install_zsh_integration(&dir, command),
    _ => {},
  }
}

fn install_bash_integration(dir: &Path, command: &mut Command) {
  let path = dir.join("beer.bash");
  if !write_if_changed(&path, BASH_INTEGRATION) {
    return;
  }
  if let Some(env) = env::var_os("ENV") {
    command.env("BEER_BASH_ENV", env);
  }
  // A login bash ignores --rcfile, so start a plain one and let beer.bash read
  // the login files.
  command
    .arg0("bash")
    .arg("--posix")
    .env("ENV", path)
    .env("BEER_BASH_LOGIN", "1");
}

fn install_zsh_integration(dir: &Path, command: &mut Command) {
  // zsh reads these from ZDOTDIR before .zshrc, so forward them.
  for file in [".zshenv", ".zprofile"] {
    let source = format!(
      "[[ -r ${{BEER_ZDOTDIR:-$HOME}}/{file} ]] && source \
       \"${{BEER_ZDOTDIR:-$HOME}}/{file}\"\n"
    );
    if !write_if_changed(&dir.join(file), &source) {
      return;
    }
  }
  if !write_if_changed(&dir.join(".zshrc"), ZSH_INTEGRATION) {
    return;
  }
  if let Some(zdotdir) = env::var_os("ZDOTDIR") {
    command.env("BEER_ZDOTDIR", zdotdir);
  }
  command.env("ZDOTDIR", dir);
}

/// Every beer shares the directory, so skip writing files that are current.
fn write_if_changed(path: &Path, contents: &str) -> bool {
  fs::read(path).is_ok_and(|old| old == contents.as_bytes())
    || fs::write(path, contents).is_ok()
}

/// Spawn a helper: the URL opener, or the bell, notify or pipe command. The
/// caller has to reap it.
#[expect(unsafe_code, reason = "pre_exec hook")]
pub fn spawn_helper(cmd: &mut Command) -> io::Result<Child> {
  // SAFETY: clear_signal_mask only makes async-signal-safe calls.
  unsafe { cmd.pre_exec(clear_signal_mask) };
  cmd.spawn()
}

/// The backend blocks the signals it watches, and children inherit the mask
/// across exec. Called in the child, before exec.
#[expect(unsafe_code, reason = "libc signal mask calls")]
fn clear_signal_mask() -> io::Result<()> {
  // SAFETY: `mask` is initialized by sigemptyset before sigprocmask reads it.
  unsafe {
    let mut mask = zeroed();
    if libc::sigemptyset(&raw mut mask) != 0
      || libc::sigprocmask(libc::SIG_SETMASK, &raw const mask, null_mut()) != 0
    {
      return Err(io::Error::last_os_error());
    }
  }
  Ok(())
}

fn set_winsize(
  master: &OwnedFd,
  cols: u16,
  rows: u16,
  cell: (u16, u16),
) -> misstep::Result<()> {
  let ws = Winsize {
    ws_row:    rows,
    ws_col:    cols,
    // The pixel geometry lets graphics-protocol clients size images; it is
    // the grid size times the cell size.
    ws_xpixel: cols.saturating_mul(cell.0),
    ws_ypixel: rows.saturating_mul(cell.1),
  };
  tcsetwinsize(master.as_fd(), ws)
    .context("set pty winsize")
    .erase()
}

/// The current user's login shell from the passwd database via `getpwuid_r`.
///
/// This is the fallback when `$SHELL` is unset, e.g., a terminal launched from
/// a display manager, which does not export `SHELL` so the user's configured
/// login shell is honoured rather than defaulting to `/bin/sh`. NSS-aware, like
/// Ghostty and `WezTerm`.
///
/// # Returns
///
/// `None` on any lookup error or an empty shell.
#[expect(
  unsafe_code,
  reason = "getpwuid_r is a libc FFI call with no safe binding in our deps" // boo rustix
)]
fn passwd_shell() -> Option<OsString> {
  use std::{ffi::CStr, mem, os::unix::ffi::OsStrExt, ptr};

  // SAFETY: getuid takes no arguments and is always successful.
  let uid = unsafe { libc::getuid() };
  let mut buf = vec![0u8; 1024];
  loop {
    // SAFETY: a zeroed passwd is a valid initial state (null pointers);
    // getpwuid_r fully populates it on success and we never read it on failure.
    let mut pwd: libc::passwd = unsafe { mem::zeroed() };
    let mut result: *mut libc::passwd = ptr::null_mut();
    // SAFETY: `pwd` and `result` are valid out-pointers; `buf` provides
    // `buf.len()` writable bytes. getpwuid_r writes only within them and sets
    // `result` to `&pwd` on success or NULL when there is no entry.
    let rc = unsafe {
      libc::getpwuid_r(
        uid,
        &raw mut pwd,
        buf.as_mut_ptr().cast::<libc::c_char>(),
        buf.len(),
        &raw mut result,
      )
    };
    // The buffer was too small: grow it (bounded) and retry.
    if rc == libc::ERANGE && buf.len() < (1 << 20) {
      buf.resize(buf.len() * 2, 0);
      continue;
    }
    if rc != 0 || result.is_null() || pwd.pw_shell.is_null() {
      return None;
    }
    // SAFETY: on success `pw_shell` is a NUL-terminated C string within `buf`,
    // valid until `buf` is dropped; the bytes are copied into the owned result.
    let bytes = unsafe { CStr::from_ptr(pwd.pw_shell) }.to_bytes();
    return (!bytes.is_empty()).then(|| OsStr::from_bytes(bytes).to_owned());
  }
}

/// What `TERM` falls back to when beer's own terminfo entry can't be found.
const FALLBACK_TERM: &str = "xterm-256color";

/// Ask ncurses where the child will run instead of guessing its database
/// layout. Resolve the tool itself using Beer's PATH, not the forwarded PATH.
fn terminfo_probe(
  child_env: &[(String, String)],
  cwd: Option<&Path>,
) -> Command {
  let mut probe = Command::new("infocmp");
  probe
    .arg("-x")
    .env_remove("TERMCAP")
    .stdin(Stdio::null())
    .stdout(Stdio::null())
    .stderr(Stdio::null());
  if let Some(cwd) = cwd {
    probe.current_dir(cwd);
  }
  for (key, value) in child_env {
    if matches!(key.as_str(), "HOME" | "TERMINFO" | "TERMINFO_DIRS") {
      probe.env(key, value);
    }
  }
  probe
}

fn resolve_term<'a>(term: &'a str, probe: &mut Command) -> &'a str {
  if !matches!(term, "beer" | "beer-256color") {
    return term;
  }
  if probe
    .arg(term)
    .status()
    .is_ok_and(|status| status.success())
  {
    term
  } else {
    tracing::warn!(
      "no usable terminfo entry for {term}; using {FALLBACK_TERM}"
    );
    FALLBACK_TERM
  }
}

/// Login-shell `argv[0]` is the shell's basename with a leading `-`.
fn login_argv0(shell: &OsStr) -> OsString {
  let name = Path::new(shell)
    .file_name()
    .unwrap_or_else(|| OsStr::new("sh"));
  let mut argv0 = OsString::from("-");
  argv0.push(name);
  argv0
}

#[cfg(test)]
#[expect(
  unsafe_code,
  reason = "the regression test temporarily changes its thread signal mask"
)]
mod tests {
  use std::time::{Duration, Instant};

  use super::*;

  #[test]
  fn argv0_is_dash_prefixed_basename() {
    assert_eq!(login_argv0(OsStr::new("/usr/bin/bash")), "-bash");
    assert_eq!(login_argv0(OsStr::new("zsh")), "-zsh");
    assert_eq!(login_argv0(OsStr::new("")), "-sh");
  }

  #[test]
  fn term_requires_a_usable_entry_in_the_child_directory() {
    let root = std::env::temp_dir()
      .join(format!("beer-terminfo-{}", std::process::id()));
    fs::create_dir(&root).expect("create test directory");
    let db = root.join("db");
    fs::create_dir_all(db.join("b")).expect("create test database");
    let resolve = |term| {
      let mut probe = terminfo_probe(&[], Some(&root));
      // Restrict the search to the fixture even if Beer is installed globally.
      probe.args(["-A", "db"]);
      resolve_term(term, &mut probe)
    };
    assert_eq!(resolve("foot"), "foot");
    assert_eq!(resolve("beer"), FALLBACK_TERM);
    fs::write(db.join("b/beer"), b"").expect("write invalid entry");
    assert_eq!(resolve("beer"), FALLBACK_TERM);

    let source =
      concat!(env!("CARGO_MANIFEST_DIR"), "/../../terminfo/beer.info");
    assert!(
      Command::new("tic")
        .args(["-x", "-o"])
        .arg(&db)
        .arg(source)
        .status()
        .expect("run tic")
        .success()
    );
    assert_eq!(resolve("beer"), "beer");
    assert_eq!(resolve("beer-256color"), "beer-256color");
    fs::remove_dir_all(&root).expect("remove test directory");
  }

  #[test]
  fn child_clears_inherited_signal_mask() {
    use std::os::unix::process::ExitStatusExt as _;

    // Block SIGINT in this thread to model a backend watching that signal.
    // SAFETY: `previous` is initialized by the first `sigprocmask` call.
    let (mut blocked, mut previous): (libc::sigset_t, libc::sigset_t) =
      unsafe { (zeroed(), zeroed()) };
    // SAFETY: `blocked` is valid storage for these libc calls.
    unsafe {
      assert_eq!(libc::sigemptyset(&raw mut blocked), 0);
      assert_eq!(libc::sigaddset(&raw mut blocked, libc::SIGINT), 0);
      assert_eq!(
        libc::sigprocmask(
          libc::SIG_BLOCK,
          &raw const blocked,
          &raw mut previous,
        ),
        0
      );
    }

    let command = [
      String::from("/bin/sh"),
      String::from("-c"),
      String::from("kill -INT $$"),
    ];
    let spawned = Pty::spawn(SpawnOptions {
      cols:              80,
      rows:              24,
      cell:              (8, 16),
      term:              "xterm-256color",
      cwd:               None,
      env:               &[],
      command:           &command,
      window_id:         1,
      shell_integration: false,
      ssh_terminfo:      false,
      resume_token:      None,
    });

    // SAFETY: restore the mask captured before the test changed it.
    let restored = unsafe {
      libc::sigprocmask(libc::SIG_SETMASK, &raw const previous, null_mut())
    };
    assert_eq!(restored, 0);

    let mut pty = spawned.expect("spawn PTY child");
    let status = pty.wait().expect("wait for PTY child");
    assert_eq!(status.signal(), Some(libc::SIGINT));
  }

  /// Run `false` in an interactive `shell` with the integration installed
  /// and check the marks it prints. Skipped when `shell` isn't installed; the
  /// fresh home and bounded drain keep the run off this checkout and the
  /// suite (see [`drain_output`]).
  #[expect(clippy::disallowed_methods, reason = "the test runs a real shell")]
  fn check_integration(shell: &str) {
    use std::{io::Write as _, process};

    let path = env::var_os("PATH").unwrap_or_default();
    let Some(program) = env::split_paths(&path)
      .map(|dir| dir.join(shell))
      .find(|p| p.is_file())
    else {
      return;
    };
    let home = env::temp_dir()
      .join(format!("beer-integration-{shell}-{}", process::id()));
    fs::create_dir_all(&home).expect("create test home");

    let mut cmd = Command::new(&program);
    cmd
      .arg0(login_argv0(program.as_os_str()))
      .env_clear()
      .env("HOME", &home)
      .env("PATH", &path)
      .env("XDG_RUNTIME_DIR", &home)
      .current_dir(&home);
    configure_shell_integration(program.as_os_str(), &mut cmd);
    // bash prints PS0 to stderr, so read both through one pipe to keep the
    // marks in order.
    let (mut reader, writer) = io::pipe().expect("pipe");
    // Piped stdio does not stop an interactive shell from opening /dev/tty.
    // A new session detaches it and still gives the drain its own group.
    // SAFETY: setsid is async-signal-safe and runs only in the child.
    unsafe {
      cmd.pre_exec(|| {
        rustix::process::setsid()?;
        Ok(())
      });
    }
    let mut child = cmd
      .arg("-i")
      .stdin(Stdio::piped())
      .stdout(writer.try_clone().expect("dup pipe"))
      .stderr(writer)
      .spawn()
      .expect("spawn shell");
    drop(cmd);
    let mut stdin = child.stdin.take().expect("shell stdin");
    stdin.write_all(b"false\nexit\n").expect("write to shell");
    drop(stdin);
    let out = match drain_output(&mut reader, &mut child, SHELL_DEADLINE) {
      Ok(out) => out,
      Err(partial) => {
        panic!(
          "{shell} integration did not finish within {SHELL_DEADLINE:?}; \
           output so far: {partial:?}"
        )
      },
    };
    let _ = fs::remove_dir_all(&home);

    let a = out
      .find("\x1b]133;A\x1b\\")
      .unwrap_or_else(|| panic!("prompt mark: {out:?}"));
    let c = out
      .find("\x1b]133;C\x1b\\")
      .unwrap_or_else(|| panic!("output mark: {out:?}"));
    let d = out
      .find("\x1b]133;D;1\x1b\\")
      .unwrap_or_else(|| panic!("exit status mark: {out:?}"));
    assert!(a < c && c < d, "marks out of order: {out:?}");
    assert!(out.contains("\x1b]7;file://"), "no cwd report: {out:?}");
  }

  /// How long a spawned shell may take before its group is killed.
  const SHELL_DEADLINE: Duration = Duration::from_secs(30);

  /// Read the spawned shell's output until the pipe closes and reap it. The
  /// pipe only closes once every process holding it has exited, and startup
  /// files can fork holders, so poll in slices; at the deadline kill the
  /// group and return what was read in `Err`.
  fn drain_output(
    reader: &mut io::PipeReader,
    child: &mut Child,
    timeout: Duration,
  ) -> Result<String, String> {
    use std::{io::Read as _, os::unix::io::AsRawFd as _};

    let deadline = Instant::now() + timeout;

    // SAFETY: the fcntl calls only change this pipe's own flags.
    unsafe {
      let fd = reader.as_raw_fd();
      let flags = libc::fcntl(fd, libc::F_GETFL);
      assert!(flags >= 0, "get pipe flags");
      assert!(
        libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) >= 0,
        "set pipe nonblocking"
      );
    }
    let mut out = Vec::new();
    let mut buf = [0u8; 4096];
    // Set once the group is killed, bounding the read of what it left
    // buffered in case a holder escaped the group.
    let mut grace = None::<Instant>;
    loop {
      if grace.is_none() && Instant::now() >= deadline {
        // SAFETY: the caller makes the child a group leader, so the negative
        // pid addresses its group, including forked pipe-holders.
        unsafe {
          libc::kill(-child.id().cast_signed(), libc::SIGKILL);
        }
        grace = Some(Instant::now() + Duration::from_millis(500));
      }
      if grace.is_some_and(|until| Instant::now() >= until) {
        let _ = child.wait();
        return Err(String::from_utf8_lossy(&out).into_owned());
      }
      let mut fds = [libc::pollfd {
        fd:      reader.as_raw_fd(),
        events:  libc::POLLIN,
        revents: 0,
      }];
      // SAFETY: `fds` is one valid, initialized pollfd.
      let ready = unsafe { libc::poll(fds.as_mut_ptr(), 1, 100) };
      if ready <= 0 || fds[0].revents & (libc::POLLIN | libc::POLLHUP) == 0 {
        continue;
      }
      match reader.read(&mut buf) {
        Ok(0) => {
          let text = String::from_utf8_lossy(&out).into_owned();
          let _ = child.wait();
          return if grace.is_some() { Err(text) } else { Ok(text) };
        },
        Ok(n) => out.extend_from_slice(&buf[..n]),
        Err(err) if err.kind() == io::ErrorKind::WouldBlock => {},
        Err(err) => panic!("read shell output: {err}"),
      }
    }
  }

  #[test]
  fn bash_integration_marks_commands() {
    check_integration("bash");
  }

  #[test]
  fn zsh_integration_marks_commands() {
    check_integration("zsh");
  }

  #[test]
  fn fish_integration_marks_commands() {
    check_integration("fish");
  }

  #[test]
  #[expect(clippy::disallowed_methods, reason = "the test runs a real shell")]
  fn drain_bounded_by_a_forked_pipe_holder() {
    use std::{path::Path, thread};

    let path = env::var_os("PATH").unwrap_or_default();
    let Some(shell) = env::split_paths(&path)
      .map(|dir| dir.join("sh"))
      .find(|p| p.is_file())
    else {
      return;
    };
    let (mut reader, writer) = io::pipe().expect("pipe");
    let mut cmd = Command::new(&shell);
    cmd
      .arg0("sh")
      .arg("-c")
      .arg("sleep 300 & echo $$ $!; exec sleep 300")
      .process_group(0)
      .stdout(writer);
    let mut child = cmd.spawn().expect("spawn sh");
    let started = Instant::now();
    let partial =
      drain_output(&mut reader, &mut child, Duration::from_millis(500))
        .expect_err("a forked pipe-holder must stop the drain");
    assert!(
      started.elapsed() < Duration::from_secs(5),
      "drain must return within the bound"
    );
    // The group kill reached the shell and its forked sleeper.
    let (leader, holder) = partial
      .trim()
      .split_once(' ')
      .expect("shell and forked pid in output");
    for pid in [&leader, &holder] {
      for _ in 0..40 {
        if !Path::new("/proc").join(pid).exists() {
          break;
        }
        thread::sleep(Duration::from_millis(50));
      }
      assert!(
        !Path::new("/proc").join(pid).exists(),
        "pid {pid} survived the group kill"
      );
    }
  }

  #[test]
  fn passwd_shell_lookup_is_sane() {
    // The call must never panic. When the current user has a passwd entry, its
    // shell is a non-empty absolute path.
    if let Some(shell) = passwd_shell() {
      assert!(!shell.is_empty());
      assert!(Path::new(&shell).is_absolute(), "{shell:?} not absolute");
    }
  }
}
