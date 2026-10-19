# 🍺 beer

**A terminal worth pouring time into.**

<!--markdownlint-disable MD033-->

<div align="center">
  <img src="./assets/banner.svg" alt="Banner" width="100%">
</div>

<!--markdownlint-enable MD033-->

Beer is a small, fast, Wayland-native terminal emulator written in Rust, drawn
entirely on the CPU with no GPU pipeline and no async runtime to get in your
way.

## Why another terminal?

[foot]: https://codeberg.org/dnkl/foot

There are a few reasons, actually, but we'll focus on the first two. First
reason, of course, is that I just wanted to. Secondly, and I don't find Wayland
interesting _necessarily_, I have been meaning to get a bit more acquited with
Wayland for... personal reasons. resting, That, combined with my personal
disagreements with foot's handling of fullscreen transparency, and a C codebase
I found hard to keep up to date _if_ I were to fork, I decided to look for a new
terminal. At the time of writing, no good alternative existed. Now there might
be, but this one is mine. Give it a spin, you might like it too!

### What's special about this one?

Most terminals reach for the GPU and a stack of abstractions before they draw a
single glyph. `beer` goes the other way. It instead takes its cues from [foot]
to keep the moving parts few, render with the CPU through `wl_shm`, talk to a
real PTY, and stay out of the way. Since I could not identify and settle with a
terminal that checks all the boxes, I decided to write one _for real_. It just
so happened that more people than anticipated found this one interesting, so
Beer grew _a tiny bit_ in scope. Worry not though, for no compromises were made.

The result is a terminal that starts instantly, sits quietly in the background,
and spends its cycles on your shell rather than on itself. It is the kind of
tool you forget is running which, for a terminal, is the highest compliment.
Pour one, get to work.

## Project status

`beer` is pre-1.0 but already comfortable as a daily driver on Wayland. It
renders truecolor text with styled attributes and colour emoji, searches logical
wrapped lines, handles mouse and touch selection, follows the compositor's
fractional scale, and speaks the kitty keyboard, graphics, and text-sizing
protocols. It runs a shell or command standalone, or as a daemon that hosts many
windows from one process.

Feature requests are welcome, but not everything will be implemented.

> [!TIP]
> The CLI manual page (`beer(1)`) and shell completions are generated from the
> pound command specification with caress during the build. The general manual
> (`beer(7)`), configuration manual (`beer.toml(5)`), and theme manual
> (`beer-themes(7)`) are generated from `doc/` with scdoc; a starting config
> lives at [`contrib/beer.toml`](contrib/beer.toml).

## What's in this repository

This Cargo workspace contains the application crates below and an `xtask`
build-time generator, with a separate fuzzing crate:

- **[`crates/beer`](crates/beer/README.md)** - the terminal application itself.
  Start here for the feature list, installation, configuration, and day-to-day
  use.
- **`crates/beer-cli`** - the shared pound CLI definition used by Beer and
  xtask.
- **[`crates/beer-protocols`](crates/beer-protocols/README.md)** - the reusable,
  self-documenting building blocks the terminal is made of, and a readable
  reference for the escape sequences and protocols `beer` speaks.
- **[`crates/beer-ipc`](crates/beer-ipc/README.md)** - the Unix-socket protocol
  used by daemon and client processes.
- **[`crates/beer-window`](crates/beer-window/README.md)** - the compact
  application/backend contract used by the Wayland implementation.
- **[`crates/beer-wayland`](crates/beer-wayland/README.md)** - the Wayland
  backend that drives the application contract.

`cargo-fuzz` targets for protocol parsers and decoders. If you don't care about
the structure and just want to get started, head directly to the
[application README](crates/beer/README.md).

_If_ you are curious how a terminal actually talks to the programs inside it,
the [protocols README](crates/beer-protocols/README.md) is a friendly tour and
one that you might be interested in.

## License

<!-- markdownlint-disable MD059 -->

[here]: https://interoperable-europe.ec.europa.eu/sites/default/files/custom-page/attachment/eupl_v1.2_en.pdf

This project is made available under European Union Public Licence (EUPL)
version 1.2. See [LICENSE](LICENSE) for more details on the exact conditions. An
online copy is provided [here].

<!-- markdownlint-enable MD059 -->
