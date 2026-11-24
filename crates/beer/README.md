# beer

`beer` is a small, lightweight terminal that aims to get out of the way quickly
and stay there.

It is written in Rust, rendered on the CPU, and intentionally small in scope:
there is no GPU renderer, tab system, or async runtime. The project is pre-1.0,
but it is already comfortable as a standalone terminal or as a resident daemon
hosting multiple Wayland windows.

## Features

- A software-rendered Wayland window using `wl_shm`, frame callbacks, buffer
  reuse, selectable server/client/no decorations, fullscreen, and fractional
  compositor scaling.
- A PTY-backed login shell or arbitrary command with working-directory and hold
  controls, automatic Bash/Zsh/Fish integration, `TIOCSWINSZ` resize
  propagation, and child exit-status propagation.
- VT parsing through `vte`: cursor movement, erase and insert operations, scroll
  regions, left/right margins, rectangular-area editing, alternate screen,
  autowrap, SGR attributes, truecolor, 256-colour, dynamic palette and theme
  changes, title stacks, device reports, XTGETTCAP, DECRQSS, synchronized
  output, bracketed paste, and focus reporting.
- Kitty protocol support for keyboard progressive enhancement, graphics,
  Unicode-aware text sizing, and desktop notifications, alongside legacy
  xterm/VT keyboard and mouse encodings.
- Fontconfig and FreeType font discovery with styled variants, per-codepoint
  fallback, HarfBuzz shaping, bounded glyph caching, subpixel rendering, and
  colour emoji.
- Scrollback with wheel and key scrolling, resize reflow, prompt-aware jumps,
  last-command-output piping, and literal smart-case search across soft wraps.
- Word, line, rectangular, touch, and URL-aware selection with clipboard and
  primary selection support, policy-controlled OSC 52, OSC 8 hyperlinks, URL
  open/copy hint modes, and configurable URL launch commands.
- Configurable keyboard, text, and mouse bindings, runtime font-size controls,
  cursor shape and blink settings, visual bells, bell commands, compositor
  urgency, desktop notification commands, idle inhibition, and theme alpha
  blending.
- TOML configuration with decoration and scroll-position controls, unknown-key
  warnings, and live reload across every window on `SIGUSR1`.
- Standalone and daemon modes: a resident server can host multiple windows,
  while clients forward launch state over a private or socket-activated Unix
  listener.
- Demand-driven blink, animation, and IPC timers: an idle terminal does not keep
  periodic event-loop wakeups armed.

## Build

The repository provides a Nix dev shell with the Rust toolchain and native
Wayland/font dependencies:

```sh
# Enter the development shell.
$ nix develop

# Build an optimized local binary.
$ cargo build --release
```

The Nix package builds the binary, terminfo entry, and man pages:

```sh
# Build the Nix package.
$ nix build
```

Beer exports `TERM=beer` to the shell or command it launches. `make install`
installs the matching terminfo entry, the Nix package makes it available to
child processes, and the Nix dev shell provides it for local builds. On NixOS,
adding Beer to `environment.systemPackages` also makes the entry available
system-wide.

For a bare Cargo build, install the entry for your user from the checkout:

```sh
tic -x -o ~/.terminfo terminfo/beer.info
```

SSH passes the terminal name when allocating a PTY, so install the same entry on
the remote host if it is missing there. If you can't install it, set
`term = "xterm-256color"` under `[main]` in `beer.toml` for compatibility.

## Run

From a Wayland session:

```sh
# Start Beer from your terminal.
$ beer
```

or, after a release build:

```sh
# Run the release binary directly.
$ ./target/release/beer
```

Useful flags:

```sh
# Pass a config file to Beer.
$ beer --config /path/to/beer.toml

# Run a command in a chosen directory and keep its final screen visible.
$ beer --working-directory /tmp --hold -- sh -c 'make test'

# Check the version with -V or --version.
$ beer --version

# See the help text.
$ beer --help
```

`--server` starts a resident daemon. A plain `beer` invocation connects to that
daemon when available and opens a new window; `--no-daemon` forces a private
standalone process. The daemon socket lives under `$XDG_RUNTIME_DIR` and is
restricted to the current user.

## Configuration

By default, Beer reads `beer.toml` from `$XDG_CONFIG_HOME/beer/` (or
`~/.config/beer/` if `XDG_CONFIG_HOME` is unset or empty), then loads `*.toml`
files from its `beer.d/` subdirectory in filename order. Later files override
earlier settings. Drop-ins load even without `beer.toml`.

Before that, Beer loads the same files from `beer/` under each directory in
`$XDG_CONFIG_DIRS` (`/etc/xdg` if unset or empty), the last directory first,
so a system-wide configuration sits beneath the user's.

Paths supplied through `BEER_CONFIG` (colon-separated) or `--config`
(repeatable) bypass both default locations. Beer loads `BEER_CONFIG` paths
before `--config` paths. Settings not supplied by the loaded files use their
built-in defaults. Unknown keys are ignored.

Example:

```toml
[main]
font = "monospace"
font-size = 16
pad-x = 2
pad-y = 2

[colors]
background = "#181818"
foreground = "#c5c8c6"
alpha = 1.0

[key-bindings]
"Ctrl+Shift+C" = "copy"
"Ctrl+Shift+V" = "paste"
"Ctrl+Shift+F" = "search"

[url]
launch = ["xdg-open"]

[security]
osc52 = "copy"
```

See `doc/beer.toml.5.scd` for the full configuration reference.

## Development

The expected verification set is:

```sh
# Check Rust formatting.
$ cargo fmt --all -- --check

# Run Clippy with warnings denied.
$ cargo clippy --all-targets --all-features -- -D warnings

# Build a release-optimized binary.
$ cargo build --release

# Run the test suite.
$ cargo test

# Check dependency policy.
$ cargo deny check

# Verify the Nix package.
$ nix build
```

### Benchmarks

`benches/vt.rs` measures how fast output gets into the grid, and
`benches/render.rs` how long a full repaint and font loading take. The render
benchmarks need a `monospace` font.

```sh
# Run them all, or pick one and filter.
$ cargo bench -p beer
$ cargo bench -p beer --bench vt -- feed/

# Compare a change against a saved run.
$ cargo bench -p beer -- --save-baseline main
$ cargo bench -p beer -- --baseline main
```

Results move with CPU frequency, so only compare runs made back to back.

The application crate has internal modules for the PTY, VT model, grid, font
pipeline, renderer, configuration, and graphics; platform integration lives in
`beer-wayland`, while reusable protocol codecs and key/mouse encoders live in
`beer-protocols`. The application/backend seam is defined by `beer-window`, and
daemon framing is kept in `beer-ipc`.

## License

EUPL-1.2.
