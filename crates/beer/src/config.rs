//! User configuration loaded from TOML files into a typed [`Config`].

use std::{
  collections::HashMap,
  env,
  fs,
  io::ErrorKind,
  path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};
use toml::{Value, de::Error as TomlError};

/// Top-level configuration. Unknown keys are ignored so a config written for a
/// newer beer still loads.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct Config {
  pub main:              Main,
  pub colors:            Colors,
  /// Alternate colours toggled per window by `color-theme-toggle`; unset
  /// entries inherit from `[colors]`.
  pub colors_alt:        Colors,
  pub cursor:            Cursor,
  pub tabs:              Tabs,
  pub scrollback:        Scrollback,
  pub bell:              Bell,
  pub mouse:             Mouse,
  pub shell_integration: ShellIntegration,
  pub url:               Url,
  pub notify:            Notify,
  pub security:          Security,
  /// Chord → action, e.g. `"Ctrl+Shift+C" = "copy"`. Merged over the defaults;
  /// a value of `"none"` unbinds.
  pub key_bindings:      HashMap<String, String>,
  /// Chord → literal text to send (supports `\e \n \r \t \\ \xNN`).
  pub text_bindings:     HashMap<String, String>,
  /// Mouse chord (e.g. `"Middle"`, `"Shift+Right"`) → action. Merged over the
  /// defaults; `"none"` unbinds. Left-button select/drag stays built in.
  pub mouse_bindings:    HashMap<String, String>,
}

/// `[cursor]`: the default cursor presentation (DECSCUSR may override at
/// runtime).
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct Cursor {
  /// `block`, `beam`/`bar`, or `underline`.
  pub style: Option<String>,
  /// Whether the cursor blinks by default.
  pub blink: bool,
}

/// Which edge of the window the tab bar occupies.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum TabPosition {
  Top,
  #[default]
  Bottom,
  Left,
  Right,
}

impl TabPosition {
  pub const fn vertical(self) -> bool {
    matches!(self, Self::Left | Self::Right)
  }
}

/// How each tab is drawn on the bar.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum TabStyle {
  /// Plain rectangles.
  Square,
  /// Rectangles with `corner-radius` rounded corners.
  Rounded,
  /// Fully rounded ends, ignoring `corner-radius`.
  #[default]
  Pill,
  /// No fill at all. The active tab is marked by a rule along the grid edge.
  Underline,
}

/// How tabs are placed along the bar.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum TabLayout {
  /// Divide the bar equally between the tabs, so they always fill it.
  #[default]
  Fill,
  /// Give each tab a fixed `tab-width`, leaving the rest of the bar bare.
  Floating,
}

/// `[tabs]`: several terminals in one window, switched by binding or by
/// clicking the tab bar. Lengths are logical pixels, scaled with the output.
#[derive(Debug, Clone, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
#[expect(
  clippy::struct_excessive_bools,
  reason = "independent tab-behavior toggles"
)]
pub struct Tabs {
  /// Off hides the bar and leaves out the default tab bindings.
  pub enabled:          bool,
  /// Keep the bar hidden while a window holds one tab.
  pub hide_when_single: bool,
  /// Which edge the bar occupies.
  pub position:         TabPosition,
  /// How each tab is drawn.
  pub style:            TabStyle,
  /// How tabs are distributed along the bar.
  pub layout:           TabLayout,
  /// Each tab's height on a top/bottom bar, which is this plus `margin` on
  /// each side. On a left/right bar, a tab's length under floating layout.
  pub height:           u32,
  /// Tab length along a top/bottom bar under `floating` layout. A left/right
  /// bar is this plus `margin` on each side.
  pub tab_width:        u32,
  /// Gap between neighboring tabs.
  pub tab_padding:      u32,
  /// Gap between a tab's edge and its label.
  pub label_padding:    u32,
  /// Gap between the bar's edges and the tabs inside it.
  pub margin:           u32,
  /// Corner rounding for the `rounded` style.
  pub corner_radius:    u32,
  /// Marker shown on a background tab that has produced output since it was
  /// last on screen. Empty disables it.
  pub unread_indicator: String,
  /// Mark each label with whether its tab is running, finished, or failed.
  pub status:           bool,
  /// Open new tabs in the active tab's working directory (needs OSC 7).
  pub inherit_cwd:      bool,
  /// Label shown for a tab whose terminal has set no title.
  pub default_title:    String,
  /// Prefix each label with its 1-based index, so the `tab-N` bindings read
  /// off the bar.
  pub number_labels:    bool,
  /// Wrap around at the ends when stepping to the next/previous tab.
  pub cycle:            bool,
  /// Confirm before closing a tab whose shell has a foreground job, the way
  /// `main.confirm-close` guards a window.
  pub confirm_close:    bool,
}

impl Default for Tabs {
  fn default() -> Self {
    Self {
      enabled:          false,
      hide_when_single: true,
      position:         TabPosition::default(),
      style:            TabStyle::default(),
      layout:           TabLayout::default(),
      height:           26,
      tab_width:        180,
      tab_padding:      10,
      label_padding:    15,
      margin:           8,
      corner_radius:    20,
      unread_indicator: "●".to_string(),
      status:           true,
      inherit_cwd:      true,
      default_title:    "beer".to_string(),
      number_labels:    true,
      cycle:            true,
      confirm_close:    true,
    }
  }
}

/// `[bell]`: what happens on `BEL` (0x07).
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct Bell {
  /// Briefly flash the screen.
  pub visual:  bool,
  /// Command (argv) to run on the bell, e.g. `["paplay",
  /// "/usr/share/.../bell.oga"]`.
  pub command: Vec<String>,
  /// Request the compositor's attention (xdg-activation) when the bell rings
  /// while the window is unfocused.
  pub urgent:  bool,
}

/// `[notify]`: how desktop notifications (OSC 9/777/99) are delivered.
#[derive(Debug, Clone, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct Notify {
  /// Notifier argv; the title and body are appended as the last two arguments.
  pub command: Vec<String>,
}

impl Default for Notify {
  fn default() -> Self {
    Self {
      command: vec!["notify-send".to_string()],
    }
  }
}

/// `[mouse]`: pointer and wheel behaviour.
#[derive(Debug, Clone, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct Mouse {
  /// Multiplier applied to the lines scrolled per wheel notch.
  pub scroll_multiplier: f64,
  /// On the alternate screen, translate the wheel into arrow-key presses so
  /// full-screen apps that did not request mouse reporting (less, man, …)
  /// still scroll.
  pub alternate_scroll:  bool,
}

impl Default for Mouse {
  fn default() -> Self {
    Self {
      scroll_multiplier: 1.0,
      alternate_scroll:  true,
    }
  }
}

/// `[shell-integration]`: behaviour driven by OSC 7 / OSC 133 marks.
#[derive(Debug, Clone, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct ShellIntegration {
  /// Automatically install prompt and cwd reporting in supported shells.
  pub enabled:      bool,
  /// Wrap `ssh` in the shell so hosts you connect to get beer's terminfo
  /// entry installed (falling back to `xterm-256color` when that fails).
  /// Needs `enabled`, and a bash, zsh or fish shell. Off by default.
  pub ssh_terminfo: bool,
  /// Command the `pipe-command-output` binding feeds the last command's
  /// output to on stdin (argv form, e.g. `["less"]`). Empty disables it.
  pub pipe_command: Vec<String>,
}

impl Default for ShellIntegration {
  fn default() -> Self {
    Self {
      enabled:      true,
      ssh_terminfo: false,
      pipe_command: Vec::new(),
    }
  }
}

/// `[url]`: opening OSC 8 hyperlinks and detected URLs.
#[derive(Debug, Clone, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct Url {
  /// Launcher argv the URL is appended to (e.g. `["xdg-open"]`).
  pub launch: Vec<String>,
}

impl Default for Url {
  fn default() -> Self {
    Self {
      launch: vec!["xdg-open".to_string()],
    }
  }
}

/// How glyph coverage is composited over the background.
///
/// `Native` blends in the stored sRGB space (fast, matches Foot's default).
/// `Linear` blends in linear light, as Kitty has on Linux since 0.28, which
/// brightens light-on-dark text and thins dark-on-light text. `LinearCorrected`
/// blends in linear light but remaps coverage to keep the perceived weight of
/// `Native` without its colour fringing, as Ghostty does on Linux. Subpixel
/// (LCD) glyphs always composite in `Native`. Unset follows [`RenderStyle`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AlphaBlending {
  Native,
  Linear,
  #[default]
  LinearCorrected,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SelectionMode {
  #[default]
  Highlight,
  Invert,
}

/// Whose text rendering beer follows. `Foot` rounds the ascender and descender
/// outward separately, blends `linear-corrected`, and draws box, block, braille
/// and powerline glyphs from its own geometry. `Kitty` rounds the ascender and
/// line height up once each, blends `linear`, and draws those glyphs, sized
/// `OSC 66` text included, with kitty's supersampled renderer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RenderStyle {
  #[default]
  Foot,
  Kitty,
}

/// `[colors]`: foreground/background, the 16 base palette entries, and accents.
/// Colour entries are X11 colour specs (`#rrggbb` or `rgb:rr/gg/bb`).
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct Colors {
  pub foreground:               Option<String>,
  pub background:               Option<String>,
  pub cursor:                   Option<String>,
  pub selection_mode:           Option<SelectionMode>,
  pub selection_foreground:     Option<String>,
  pub selection_background:     Option<String>,
  /// The eight regular palette entries (indices 0-7).
  pub regular:                  Option<Vec<String>>,
  /// The eight bright palette entries (indices 8-15).
  pub bright:                   Option<Vec<String>>,
  pub match_background:         Option<String>,
  pub match_current_background: Option<String>,
  /// Tab-bar strip, its labels, and the accents that mark the active tab.
  pub tab_background:           Option<String>,
  pub tab_foreground:           Option<String>,
  pub tab_active_background:    Option<String>,
  pub tab_active_foreground:    Option<String>,
  /// Color of the unread-output marker on a background tab.
  pub tab_unread:               Option<String>,
  /// Background opacity, 0.0 (transparent) - 1.0 (opaque).
  pub alpha:                    Option<f32>,
  /// Render bold text with the bright palette variant.
  pub bold_as_bright:           Option<bool>,
  /// How glyph coverage is composited over the background. Unset follows
  /// `[main] render-style`.
  pub alpha_blending:           Option<AlphaBlending>,
}

impl Colors {
  /// These colours with every entry `over` sets replacing this one's.
  #[must_use]
  pub fn overlaid(&self, over: &Self) -> Self {
    fn pick<T: Clone>(over: Option<&T>, base: Option<&T>) -> Option<T> {
      over.or(base).cloned()
    }
    Self {
      foreground:               pick(
        over.foreground.as_ref(),
        self.foreground.as_ref(),
      ),
      background:               pick(
        over.background.as_ref(),
        self.background.as_ref(),
      ),
      cursor:                   pick(
        over.cursor.as_ref(),
        self.cursor.as_ref(),
      ),
      selection_mode:           over.selection_mode.or(self.selection_mode),
      selection_foreground:     pick(
        over.selection_foreground.as_ref(),
        self.selection_foreground.as_ref(),
      ),
      selection_background:     pick(
        over.selection_background.as_ref(),
        self.selection_background.as_ref(),
      ),
      regular:                  pick(
        over.regular.as_ref(),
        self.regular.as_ref(),
      ),
      bright:                   pick(
        over.bright.as_ref(),
        self.bright.as_ref(),
      ),
      match_background:         pick(
        over.match_background.as_ref(),
        self.match_background.as_ref(),
      ),
      match_current_background: pick(
        over.match_current_background.as_ref(),
        self.match_current_background.as_ref(),
      ),
      tab_background:           pick(
        over.tab_background.as_ref(),
        self.tab_background.as_ref(),
      ),
      tab_foreground:           pick(
        over.tab_foreground.as_ref(),
        self.tab_foreground.as_ref(),
      ),
      tab_active_background:    pick(
        over.tab_active_background.as_ref(),
        self.tab_active_background.as_ref(),
      ),
      tab_active_foreground:    pick(
        over.tab_active_foreground.as_ref(),
        self.tab_active_foreground.as_ref(),
      ),
      tab_unread:               pick(
        over.tab_unread.as_ref(),
        self.tab_unread.as_ref(),
      ),
      alpha:                    over.alpha.or(self.alpha),
      bold_as_bright:           over.bold_as_bright.or(self.bold_as_bright),
      alpha_blending:           over.alpha_blending.or(self.alpha_blending),
    }
  }
}

/// A font size in logical pixels, kept in 1/1000 px so it can key a renderer
/// cache. Finer steps than `FreeType`'s 1/64 keep a scaled point size such as
/// 11pt at 120 dpi on the same 26.6 value kitty computes.
#[derive(
  Debug,
  Clone,
  Copy,
  PartialEq,
  Eq,
  PartialOrd,
  Ord,
  Hash,
  Deserialize,
  Serialize,
)]
#[serde(try_from = "f64", into = "f64")]
pub struct FontSize(u32);

impl FontSize {
  /// The sizes zoom stays between.
  pub const ZOOM_MIN: Self = Self(6 * Self::UNIT);
  pub const ZOOM_MAX: Self = Self(200 * Self::UNIT);
  const UNIT: u32 = 1000;

  pub fn px(self) -> f64 {
    f64::from(self.0) / f64::from(Self::UNIT)
  }

  #[must_use]
  pub const fn saturating_add_px(self, px: u32) -> Self {
    Self(self.0.saturating_add(px.saturating_mul(Self::UNIT)))
  }

  #[must_use]
  pub const fn saturating_sub_px(self, px: u32) -> Self {
    Self(self.0.saturating_sub(px.saturating_mul(Self::UNIT)))
  }
}

impl From<FontSize> for f64 {
  fn from(size: FontSize) -> Self {
    size.px()
  }
}

impl TryFrom<f64> for FontSize {
  type Error = &'static str;

  #[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "the size is checked to lie within 1 to 1000 pixels first"
  )]
  fn try_from(px: f64) -> Result<Self, Self::Error> {
    if (1.0..=1000.0).contains(&px) {
      Ok(Self((px * f64::from(Self::UNIT)).round() as u32))
    } else {
      Err("font-size must be between 1 and 1000 pixels")
    }
  }
}

/// Subpixel (LCD) antialiasing order. `None` renders grayscale coverage, which
/// is the safe default: the physical subpixel order is a property of the panel,
/// so the wrong choice produces colour fringing. `Rgb`/`Bgr` select horizontal
/// LCD rendering for displays with that subpixel layout.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Subpixel {
  #[default]
  None,
  Rgb,
  Bgr,
}

/// Outline grid-fitting strength passed to `FreeType`. Grid-fitting snaps
/// stems to the pixel grid for crisper text at small sizes at the cost of some
/// fidelity to the outline; the levels trade the two off.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Hinting {
  /// No grid-fitting; outlines render at their natural sub-pixel positions.
  None,
  /// Light autohinter: vertical grid-fitting only, leaving horizontal metrics
  /// untouched so glyph shapes and spacing stay closer to the design.
  Slight,
  /// Full grid-fitting, the `FreeType` default.
  #[default]
  Normal,
}

/// Whether a glyph too wide for its cell may spread into the next cell instead
/// of being narrowed to fit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum GlyphOverflow {
  /// Narrow fallback glyphs to their own cell and leave the configured fonts
  /// to overflow freely.
  Never,
  /// Spread into the next cell whatever it holds.
  Always,
  /// Spread only into a blank next cell with the same background.
  #[default]
  WhenFollowedBySpace,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Decorations {
  #[default]
  Server,
  Client,
  None,
}

/// `[main]`: fonts, window geometry, padding, and the terminal name.
#[derive(Debug, Clone, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
#[expect(
  clippy::struct_excessive_bools,
  reason = "each field maps to one TOML key"
)]
pub struct Main {
  /// Primary font family, resolved via fontconfig.
  pub font:               String,
  /// Font family for bold text. Unset resolves the primary family's bold
  /// style.
  pub font_bold:          Option<String>,
  /// Font family for italic text. Unset resolves the primary family's italic
  /// style.
  pub font_italic:        Option<String>,
  /// Font family for bold-italic text. Unset resolves the primary family's
  /// bold-italic style.
  pub font_bold_italic:   Option<String>,
  /// Fallback families, tried in order before fontconfig coverage matching for
  /// code points the primary family lacks.
  pub font_fallback:      Vec<String>,
  /// OpenType feature settings applied while shaping. Each entry is a tag with
  /// an optional value: `"ss01"` or `"+ss01"` enables a feature, `"-liga"`
  /// disables it, and `"cv01=2"` sets an explicit value.
  pub font_features:      Vec<String>,
  /// Variation-axis settings for variable fonts, each `"tag=value"`, e.g.
  /// `"wght=550"`. Applied to the primary family and its style variants.
  pub font_variations:    Vec<String>,
  /// Contextual shaping and ligatures. When off, cells render in isolation.
  pub ligatures:          bool,
  /// Font size in logical pixels. The `kitty` render style keeps fractions, so
  /// `14.67` matches 11pt at 96 dpi. The `foot` style rounds the size on the
  /// output to whole pixels.
  pub font_size:          FontSize,
  /// Outline grid-fitting strength, following fontconfig when unset.
  pub hinting:            Option<Hinting>,
  /// Pixels added to each cell's advance width; negative tightens the grid.
  pub adjust_cell_width:  i32,
  /// Pixels added to each cell's height; negative tightens line spacing.
  pub adjust_cell_height: i32,
  /// Pixels the text baseline is shifted down within the cell.
  pub adjust_baseline:    i32,
  /// Thicken every glyph by one coverage pixel, a light synthetic weight.
  pub thicken:            bool,
  /// When a glyph too wide for its cell may spread into the next one.
  pub glyph_overflow:     GlyphOverflow,
  /// Subpixel (LCD) antialiasing order; `None` keeps grayscale coverage.
  pub subpixel:           Subpixel,
  /// Whether blending, cell height and box drawing follow Foot or Kitty.
  pub render_style:       RenderStyle,
  /// `TERM` value exported to the child shell.
  pub term:               String,
  /// Application identifier used for window grouping, icons, and rules.
  pub app_id:             String,
  /// Initial window title, before any OSC 0/2 title escape overrides it.
  pub title:              String,
  /// Open the window maximized.
  pub maximized:          bool,
  /// `server`, `client`, or `none`.
  pub decorations:        Decorations,
  /// Initial size in character cells.
  pub initial_cols:       u16,
  pub initial_rows:       u16,
  /// Inner padding in pixels between the window edge and the cell grid.
  pub pad_x:              u32,
  pub pad_y:              u32,
  /// Characters that break a word for double-click selection. Empty/unset
  /// keeps the built-in default.
  pub word_delimiters:    Option<String>,
  /// Hold an idle inhibitor while the window is focused, so the compositor
  /// does not blank the screen or start the screensaver. Default off.
  pub idle_inhibit:       bool,
  /// Keep a `--server` process alive after its last window closes. Off makes
  /// the server exit with its last window, like a standalone process.
  pub server_resident:    bool,
  /// Prompt for confirmation before closing a window that still has a
  /// foreground job running.
  pub confirm_close:      bool,
  /// In a resident server, keep a closed window's tabs running for the next
  /// window opened, and carry them across server restarts.
  pub restore_sessions:   bool,
  /// Seconds a closed window's tabs wait for `--reattach` before their shells
  /// are killed, 0 for no limit.
  pub detached_lifetime:  u64,
  /// Scrollback lines a saved session keeps per tab, on top of its screen.
  pub saved_scrollback:   usize,
  /// Programs, by executable name, that a restored tab may start again from
  /// their `OSC 7577` report. Empty turns Program Resume off.
  pub resume_programs:    Vec<String>,
}

impl Default for Main {
  fn default() -> Self {
    Self {
      font:               "monospace".to_string(),
      font_bold:          None,
      font_italic:        None,
      font_bold_italic:   None,
      font_fallback:      Vec::new(),
      font_features:      Vec::new(),
      font_variations:    Vec::new(),
      ligatures:          true,
      font_size:          FontSize(16 * FontSize::UNIT),
      hinting:            None,
      adjust_cell_width:  0,
      adjust_cell_height: 0,
      adjust_baseline:    0,
      thicken:            false,
      glyph_overflow:     GlyphOverflow::default(),
      subpixel:           Subpixel::None,
      render_style:       RenderStyle::Foot,
      term:               "beer".to_string(),
      app_id:             "dev.notashelf.beer".to_string(),
      title:              "beer".to_string(),
      maximized:          false,
      decorations:        Decorations::Server,
      initial_cols:       80,
      initial_rows:       24,
      pad_x:              2,
      pad_y:              2,
      word_delimiters:    None,
      idle_inhibit:       false,
      server_resident:    true,
      confirm_close:      false,
      restore_sessions:   false,
      detached_lifetime:  86_400,
      saved_scrollback:   10_000,
      resume_programs:    Vec::new(),
    }
  }
}

/// `[scrollback]`: history retention.
#[derive(Debug, Clone, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct Scrollback {
  /// Lines of history retained for the main screen.
  pub lines:     usize,
  /// Show the current history position while scrolled away from the bottom.
  pub indicator: bool,
}

impl Default for Scrollback {
  fn default() -> Self {
    Self {
      lines:     10_000,
      indicator: true,
    }
  }
}

/// Which directions of OSC 52 clipboard access are accepted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Osc52Policy {
  Disabled,
  #[default]
  Copy,
  Query,
  Enabled,
}

impl Osc52Policy {
  pub const fn allows_copy(self) -> bool {
    matches!(self, Self::Copy | Self::Enabled)
  }

  pub const fn allows_query(self) -> bool {
    matches!(self, Self::Query | Self::Enabled)
  }
}

/// `[security]`: host integration exposed to terminal applications.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct Security {
  /// `disabled`, `copy`, `query`, or `enabled`.
  pub osc52: Osc52Policy,
}

impl Config {
  /// The colours a window uses: `[colors]`, or with `alt` the `[colors-alt]`
  /// entries layered over them.
  #[must_use]
  pub fn window_colors(&self, alt: bool) -> Colors {
    if alt {
      self.colors.overlaid(&self.colors_alt)
    } else {
      self.colors.clone()
    }
  }

  /// The configured blending for a window, or the render style's when unset.
  pub fn alpha_blending(&self, alt: bool) -> AlphaBlending {
    let blend = if alt {
      self.colors_alt.alpha_blending.or(self.colors.alpha_blending)
    } else {
      self.colors.alpha_blending
    };
    blend.unwrap_or(match self.main.render_style {
      RenderStyle::Foot => AlphaBlending::LinearCorrected,
      RenderStyle::Kitty => AlphaBlending::Linear,
    })
  }

  /// Load configuration from `paths`, merging later files over earlier ones.
  /// An empty list discovers `beer.toml` and its `beer.d` drop-ins in every
  /// config directory, the user's last.
  /// Files that cannot be read or deserialized log a warning and are skipped.
  pub fn load(paths: &[PathBuf]) -> Self {
    let defaults;
    let resolved = if paths.is_empty() {
      defaults = default_dirs()
        .iter()
        .flat_map(|dir| default_paths(dir))
        .collect::<Vec<_>>();
      defaults.as_slice()
    } else {
      paths
    };
    if resolved.is_empty() {
      return Self::default();
    }

    let mut merged = toml::Value::Table(toml::Table::new());
    for path in resolved {
      let text = match fs::read_to_string(path) {
        Ok(t) => t,
        Err(err) => {
          tracing::warn!("read config {}: {err}; skipping", path.display());
          continue;
        },
      };
      let value = match parse_layer(&text, path) {
        Ok(v) => v,
        Err(err) => {
          tracing::warn!("config {}: {err}; skipping", path.display());
          continue;
        },
      };
      deep_merge(&mut merged, &value);
    }

    let config = match merged.try_into() {
      Ok(c) => c,
      Err(err) => {
        tracing::warn!("config deserialize: {err}; using defaults");
        return Self::default();
      },
    };
    tracing::info!("loaded config from {} file(s)", resolved.len());
    config
  }
}

/// Deep-merge `overlay` into `base`. Tables are merged recursively; every
/// other value type is replaced outright (last write wins).
fn deep_merge(base: &mut toml::Value, overlay: &toml::Value) {
  match (base, overlay) {
    (toml::Value::Table(base), toml::Value::Table(overlay)) => {
      for (k, v) in overlay {
        match base.get_mut(k) {
          Some(existing) => deep_merge(existing, v),
          None => {
            base.insert(k.clone(), v.clone());
          },
        }
      }
    },
    (base, overlay) => *base = overlay.clone(),
  }
}

/// Validate the layer and report unknown keys before merging its raw values.
/// Only values present in the file should override earlier layers.
fn parse_layer(text: &str, path: &Path) -> Result<Value, TomlError> {
  let de = toml::Deserializer::parse(text)?;
  let _: Config = serde_ignored::deserialize(de, |key| {
    tracing::warn!("config {}: unknown key `{key}` ignored", path.display());
  })?;
  toml::from_str(text)
}

/// The `beer` directory under each `$XDG_CONFIG_DIRS` entry (`/etc/xdg` when
/// unset) and then `$XDG_CONFIG_HOME` (`~/.config`), lowest precedence first.
fn default_dirs() -> Vec<PathBuf> {
  let system = env::var_os("XDG_CONFIG_DIRS")
    .filter(|s| !s.is_empty())
    .unwrap_or_else(|| "/etc/xdg".into());
  let mut dirs: Vec<PathBuf> = env::split_paths(&system)
    .filter(|dir| dir.is_absolute())
    .collect();
  dirs.reverse();

  let user = env::var_os("XDG_CONFIG_HOME")
    .filter(|s| !s.is_empty())
    .map(PathBuf::from)
    .or_else(|| {
      env::var_os("HOME").map(|home| PathBuf::from(home).join(".config"))
    });
  dirs.extend(user);

  dirs.into_iter().map(|dir| dir.join("beer")).collect()
}

fn default_paths(dir: &Path) -> Vec<PathBuf> {
  let main = dir.join("beer.toml");
  let drop_ins = dir.join("beer.d");
  let mut paths = Vec::new();
  if main.exists() {
    paths.push(main);
  }
  let first_drop_in = paths.len();
  match fs::read_dir(&drop_ins) {
    Ok(entries) => {
      for entry in entries {
        match entry {
          Ok(entry) => {
            let path = entry.path();
            if path.extension().is_some_and(|ext| ext == "toml")
              && path.is_file()
            {
              paths.push(path);
            }
          },
          Err(err) => {
            tracing::warn!(
              "read config entry in {}: {err}",
              drop_ins.display()
            );
          },
        }
      }
      paths[first_drop_in..].sort_unstable();
    },
    Err(err) if err.kind() == ErrorKind::NotFound => {},
    Err(err) => {
      tracing::warn!("read config directory {}: {err}", drop_ins.display());
    },
  }
  paths
}

#[cfg(test)]
mod tests {
  use std::{
    process,
    time::{SystemTime, UNIX_EPOCH},
  };

  use super::*;

  #[test]
  fn defaults_are_sane() {
    let c = Config::default();
    assert_eq!(c.main.font, "monospace");
    assert_eq!(c.main.font_size, FontSize(16 * FontSize::UNIT));
    assert_eq!(c.scrollback.lines, 10_000);
    assert_eq!(c.tabs.position, TabPosition::Bottom);
    assert_eq!(c.tabs.style, TabStyle::Pill);
    assert!(!c.tabs.enabled);
    assert!(c.tabs.hide_when_single);
  }

  #[test]
  fn colors_alt_overlays_colors() {
    let toml = r##"
            [colors]
            foreground = "#fcfcfc"
            background = "#161723"
            alpha = 0.92
            selection-mode = "invert"
            alpha-blending = "native"

            [colors-alt]
            background = "#000000"
            alpha = 1.0
            selection-mode = "highlight"
            alpha-blending = "linear"
        "##;
    let c: Config = toml::from_str(toml).unwrap();
    let base = c.window_colors(false);
    assert_eq!(base.background.as_deref(), Some("#161723"));
    assert_eq!(base.alpha, Some(0.92));
    assert_eq!(base.selection_mode, Some(SelectionMode::Invert));
    assert_eq!(c.alpha_blending(false), AlphaBlending::Native);
    let alt = c.window_colors(true);
    assert_eq!(alt.background.as_deref(), Some("#000000"));
    assert_eq!(alt.alpha, Some(1.0));
    assert_eq!(alt.foreground.as_deref(), Some("#fcfcfc"));
    assert_eq!(alt.selection_mode, Some(SelectionMode::Highlight));
    assert_eq!(c.alpha_blending(true), AlphaBlending::Linear);
  }

  #[test]
  fn parses_partial_config_and_ignores_unknown() {
    let toml = r##"
            [main]
            font = "JetBrains Mono"
            font-size = 14
            unknown-key = "tolerated"

            [colors]
            background = "#000000"
        "##;
    let c: Config = toml::from_str(toml).unwrap();
    assert_eq!(c.main.font, "JetBrains Mono");
    assert_eq!(c.main.font_size, FontSize(14 * FontSize::UNIT));
    // Unset keys keep defaults; unknown tables/keys are ignored.
    assert_eq!(c.main.term, "beer");
    assert_eq!(c.scrollback.lines, 10_000);
  }

  #[test]
  fn selection_mode_merge_preserves_color_overrides() {
    let mut layers: toml::Value = toml::from_str(
      r##"[colors]
selection-mode = "invert"
selection-background = "#123456""##,
    )
    .unwrap();
    let foreground_layer = toml::from_str(
      r##"[colors]
selection-foreground = "#abcdef""##,
    )
    .unwrap();
    deep_merge(&mut layers, &foreground_layer);
    let inverted: Config = layers.clone().try_into().unwrap();
    assert_eq!(inverted.colors.selection_mode, Some(SelectionMode::Invert));
    assert_eq!(
      inverted.colors.selection_background.as_deref(),
      Some("#123456")
    );
    assert_eq!(
      inverted.colors.selection_foreground.as_deref(),
      Some("#abcdef")
    );

    let mode_layer =
      toml::from_str("[colors]\nselection-mode = 'highlight'").unwrap();
    deep_merge(&mut layers, &mode_layer);
    let highlighted: Config = layers.try_into().unwrap();
    assert_eq!(
      highlighted.colors.selection_mode,
      Some(SelectionMode::Highlight)
    );
    assert_eq!(
      highlighted.colors.selection_background.as_deref(),
      Some("#123456")
    );
    assert_eq!(
      highlighted.colors.selection_foreground.as_deref(),
      Some("#abcdef")
    );
  }

  #[test]
  fn unknown_keys_are_reported_but_still_load() {
    let toml = r#"
            [main]
            font-sze = 14
            font = "JetBrains Mono"

            [made-up]
            x = 1
        "#;
    let mut unknown = Vec::new();
    let de = toml::Deserializer::parse(toml).unwrap();
    let c: Config =
      serde_ignored::deserialize(de, |key| unknown.push(key.to_string()))
        .unwrap();
    // The typo and the bogus table are both surfaced...
    assert!(unknown.iter().any(|k| k == "main.font-sze"), "{unknown:?}");
    assert!(unknown.iter().any(|k| k == "made-up"), "{unknown:?}");
    // ...yet the valid key still loaded.
    assert_eq!(c.main.font, "JetBrains Mono");
  }

  #[test]
  fn loads_drop_ins_in_filename_order() {
    let config_dir = env::temp_dir().join(format!(
      "beer-drop-ins-{}-{}",
      process::id(),
      SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos(),
    ));
    let base_config = config_dir.join("beer.toml");
    let drop_in_dir = config_dir.join("beer.d");
    fs::create_dir_all(drop_in_dir.join("nested.toml")).unwrap();
    fs::write(&base_config, "[main]\nfont-size = 12\nterm = 'base'\n").unwrap();
    let earlier_fragment = drop_in_dir.join("10-font.toml");
    let later_fragment = drop_in_dir.join("90-font.toml");
    fs::write(&later_fragment, "[main]\nfont-size = 24\n").unwrap();
    fs::write(&earlier_fragment, "[main]\nfont-size = 18\n").unwrap();
    fs::write(
      drop_in_dir.join("95-invalid.toml"),
      "[main]\nfont-size = '24'\nterm = 'rejected'\n",
    )
    .unwrap();
    fs::write(drop_in_dir.join("99-font.bak"), "[main]\nfont-size = 30\n")
      .unwrap();
    fs::write(
      drop_in_dir.join("nested.toml/99-font.toml"),
      "[main]\nfont-size = 32\n",
    )
    .unwrap();

    let with_base = Config::load(&default_paths(&config_dir));
    fs::remove_file(&base_config).unwrap();
    fs::remove_file(&later_fragment).unwrap();
    fs::rename(&earlier_fragment, drop_in_dir.join("20-font.toml")).unwrap();
    let drop_ins_only = Config::load(&default_paths(&config_dir));
    fs::remove_dir_all(&config_dir).unwrap();

    assert_eq!(with_base.main.font_size, FontSize(24 * FontSize::UNIT));
    assert_eq!(with_base.main.term, "base");
    assert_eq!(drop_ins_only.main.font_size, FontSize(18 * FontSize::UNIT));
  }

  #[test]
  fn load_skips_invalid_layers_without_losing_valid_settings() {
    let base_layer =
      env::temp_dir().join(format!("beer-config-{}.toml", process::id()));
    let invalid_layer = base_layer.with_extension("invalid.toml");
    fs::write(
      &base_layer,
      "[main]\nfont = \"JetBrains Mono\"\nfont-size = \
       20\n\n[colors]\nbackground = \"#171717\"\nalpha = 0.8\n",
    )
    .unwrap();
    fs::write(
      &invalid_layer,
      "[main]\nfont-size = '24'\nfont = 'rejected'\n",
    )
    .unwrap();
    let layers = [base_layer, invalid_layer];
    let config = Config::load(&layers);
    for layer in layers {
      fs::remove_file(layer).unwrap();
    }
    assert_eq!(config.main.font, "JetBrains Mono");
    assert_eq!(config.main.font_size, FontSize(20 * FontSize::UNIT));
  }
}
