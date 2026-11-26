use std::{num::NonZeroU32, path::PathBuf};

use pound::Parse;

/// A fast, software-rendered, Wayland-native terminal emulator.
#[derive(Debug, Parse)]
#[pound(name = "beer")]
#[expect(
  clippy::struct_excessive_bools,
  reason = "each boolean is a separate command-line switch"
)]
pub struct Cli {
  /// Run as a daemon hosting multiple windows.
  #[pound(long)]
  pub server:            bool,
  /// Always run a private window, never connect to a running server.
  #[pound(long)]
  pub no_daemon:         bool,
  /// Path to a config file (default: `$XDG_CONFIG_HOME/beer/beer.toml`).
  /// Repeatable; later files take priority over earlier ones.
  #[pound(long, value_name = "PATH")]
  pub config:            Vec<PathBuf>,
  /// Initial title for the new window.
  #[pound(long)]
  pub title:             Option<String>,
  /// Wayland `app_id` for the new window.
  #[pound(long)]
  pub app_id:            Option<String>,
  /// Start in this directory instead of the current directory.
  #[pound(long, value_name = "PATH")]
  pub working_directory: Option<PathBuf>,
  /// Keep the window open after the command exits.
  #[pound(long)]
  pub hold:              bool,
  /// Bring back a window a `restore-sessions` server kept after it closed,
  /// the newest or the Nth from `--list`, or open a new one when it kept none.
  #[pound(long, value_name = "N")]
  pub reattach:          Option<Option<NonZeroU32>>,
  /// Print the windows a `restore-sessions` server kept after they closed.
  #[pound(long)]
  pub list:              bool,
  /// backwards compatibility for xdg-terminal-exec and xterm
  #[pound(short = 'e', hidden)]
  pub execute:           bool,
  /// Command and arguments to execute instead of the login shell.
  #[pound(trailing)]
  pub command:           Vec<String>,
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn child_flags_are_not_terminal_options() {
    for args in [
      vec![
        "--title", "terminal", "sh", "--hold", "--title", "child", "--help",
      ],
      vec![
        "--title", "terminal", "--", "sh", "--hold", "--title", "child",
        "--help",
      ],
    ] {
      let cli =
        Cli::try_parse_from(args).expect("child flags must pass through");
      assert!(!cli.hold);
      assert_eq!(cli.title.as_deref(), Some("terminal"));
      assert_eq!(cli.command, ["sh", "--hold", "--title", "child", "--help"]);
    }
  }

  #[test]
  fn repeated_configs_preserve_override_order() {
    let cli =
      Cli::try_parse_from(["--config", "base.toml", "--config=override.toml"])
        .expect("repeated config paths must parse");
    assert_eq!(cli.config, [
      PathBuf::from("base.toml"),
      PathBuf::from("override.toml")
    ]);
  }
}
