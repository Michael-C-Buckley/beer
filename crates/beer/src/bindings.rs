//! Configurable key bindings: chord strings (e.g. `Ctrl+Shift+C`) mapped to
//! editor actions, plus text bindings that send a literal string.

use std::collections::HashMap;

use beer_protocols::key::{KeyEvent, Keysym, Modifiers};

/// An action a key binding can trigger.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Action {
  Copy,
  Paste,
  PastePrimary,
  ScrollPageUp,
  ScrollPageDown,
  ScrollTop,
  ScrollBottom,
  SearchStart,
  FontIncrease,
  FontDecrease,
  FontReset,
  Fullscreen,
  NewWindow,
  NewTab,
  CloseTab,
  TabNext,
  TabPrev,
  TabMoveLeft,
  TabMoveRight,
  /// Activate the nth tab, counting from 1, or the last one for `0`.
  TabGoto(u8),
  JumpPromptUp,
  JumpPromptDown,
  PipeCommandOutput,
  PipeVisible,
  PipeScrollback,
  UrlMode,
  UrlCopy,
  UnicodeInput,
  ColorThemeToggle,
}

impl Action {
  fn parse(name: &str) -> Option<Self> {
    Some(match name {
      "copy" => Self::Copy,
      "paste" => Self::Paste,
      "paste-primary" => Self::PastePrimary,
      "scrollback-up" => Self::ScrollPageUp,
      "scrollback-down" => Self::ScrollPageDown,
      "scrollback-top" => Self::ScrollTop,
      "scrollback-bottom" => Self::ScrollBottom,
      "search" => Self::SearchStart,
      "font-increase" => Self::FontIncrease,
      "font-decrease" => Self::FontDecrease,
      "font-reset" => Self::FontReset,
      "fullscreen" => Self::Fullscreen,
      "new-window" => Self::NewWindow,
      "new-tab" => Self::NewTab,
      "close-tab" => Self::CloseTab,
      "tab-next" => Self::TabNext,
      "tab-prev" | "tab-previous" => Self::TabPrev,
      "tab-move-left" => Self::TabMoveLeft,
      "tab-move-right" => Self::TabMoveRight,
      "tab-last" => Self::TabGoto(0),
      "jump-prompt-up" => Self::JumpPromptUp,
      "jump-prompt-down" => Self::JumpPromptDown,
      "pipe-command-output" => Self::PipeCommandOutput,
      "pipe-visible" => Self::PipeVisible,
      "pipe-scrollback" => Self::PipeScrollback,
      "url-mode" => Self::UrlMode,
      "url-copy" => Self::UrlCopy,
      "unicode-input" => Self::UnicodeInput,
      "color-theme-toggle" => Self::ColorThemeToggle,
      other => {
        return other
          .strip_prefix("tab-")
          .and_then(|n| n.parse::<u8>().ok())
          .filter(|&n| (1..=9).contains(&n))
          .map(Self::TabGoto);
      },
    })
  }
}

/// A parsed chord: a key plus the modifiers that must be held exactly.
#[derive(Clone, Copy, Debug)]
struct Chord {
  key:  Keysym,
  mods: Modifiers,
}

impl Chord {
  /// Parse a chord like `Ctrl+Shift+C`. Modifier order is irrelevant; the
  /// final token is the key. Returns `None` if no key is recognized.
  fn parse(spec: &str) -> Option<Self> {
    let (mut ctrl, mut shift, mut alt, mut logo) = (false, false, false, false);
    let mut key = None;
    for token in spec.split('+').map(str::trim).filter(|t| !t.is_empty()) {
      match token.to_ascii_lowercase().as_str() {
        "ctrl" | "control" => ctrl = true,
        "shift" => shift = true,
        "alt" | "mod1" | "meta" => alt = true,
        "super" | "logo" | "cmd" | "mod4" => logo = true,
        _ => key = keysym_from_token(token),
      }
    }
    Some(Self {
      key:  key?,
      mods: Modifiers {
        ctrl,
        shift,
        alt,
        logo,
        caps_lock: false,
        num_lock: false,
      },
    })
  }

  /// Whether `event`/`mods` match this chord. Letters compare
  /// case-insensitively (Shift is matched via the modifier, not the keysym
  /// case).
  fn matches(self, event: &KeyEvent, mods: Modifiers) -> bool {
    if mods.ctrl != self.mods.ctrl
      || mods.shift != self.mods.shift
      || mods.alt != self.mods.alt
      || mods.logo != self.mods.logo
    {
      return false;
    }
    if self.key == event.keysym {
      return true;
    }
    if self.key.is_keypad_key() {
      return false;
    }
    let keypad = matches!(
      (self.key, event.keysym),
      (Keysym::Page_Up, Keysym::KP_Prior)
        | (Keysym::Page_Down, Keysym::KP_Next)
        | (Keysym::Home, Keysym::KP_Home)
        | (Keysym::End, Keysym::KP_End)
        | (Keysym::Insert, Keysym::KP_Insert)
        | (Keysym::Delete, Keysym::KP_Delete)
        | (Keysym::Up, Keysym::KP_Up)
        | (Keysym::Down, Keysym::KP_Down)
        | (Keysym::Left, Keysym::KP_Left)
        | (Keysym::Right, Keysym::KP_Right)
        | (Keysym::Return, Keysym::KP_Enter)
    );
    // xkb turns Shift+Tab into `ISO_Left_Tab`.
    let tabbed = self.key == Keysym::Tab
      && matches!(event.keysym, Keysym::Tab | Keysym::ISO_Left_Tab);
    keypad
      || tabbed
      || matches!(
          (self.key.key_char(), event.keysym.key_char()),
          (Some(a), Some(b)) if a.eq_ignore_ascii_case(&b)
      )
  }
}

/// A mouse button that a `[mouse-bindings]` chord can name.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum MouseButton {
  Left,
  Middle,
  Right,
}

/// A parsed mouse chord: a button plus the modifiers that must be held exactly.
#[derive(Clone, Copy, Debug)]
struct MouseChord {
  button: MouseButton,
  mods:   Modifiers,
}

impl MouseChord {
  /// Parse a chord like `Shift+Middle`; the final non-modifier token is the
  /// button. Returns `None` if no button is recognized.
  fn parse(spec: &str) -> Option<Self> {
    let (mut ctrl, mut shift, mut alt, mut logo) = (false, false, false, false);
    let mut button = None;
    for token in spec.split('+').map(str::trim).filter(|t| !t.is_empty()) {
      match token.to_ascii_lowercase().as_str() {
        "ctrl" | "control" => ctrl = true,
        "shift" => shift = true,
        "alt" | "mod1" | "meta" => alt = true,
        "super" | "logo" | "cmd" | "mod4" => logo = true,
        "left" | "button1" => button = Some(MouseButton::Left),
        "middle" | "button2" => button = Some(MouseButton::Middle),
        "right" | "button3" => button = Some(MouseButton::Right),
        other => {
          tracing::warn!("unknown mouse button {other:?} in binding");
          return None;
        },
      }
    }
    Some(Self {
      button: button?,
      mods:   Modifiers {
        ctrl,
        shift,
        alt,
        logo,
        caps_lock: false,
        num_lock: false,
      },
    })
  }

  fn matches(self, button: MouseButton, mods: Modifiers) -> bool {
    self.button == button
      && mods.ctrl == self.mods.ctrl
      && mods.shift == self.mods.shift
      && mods.alt == self.mods.alt
      && mods.logo == self.mods.logo
  }
}

/// The resolved binding tables for a session.
#[derive(Clone, Debug, Default)]
pub struct Bindings {
  keys:  Vec<(Chord, Action)>,
  text:  Vec<(Chord, Vec<u8>)>,
  mouse: Vec<(MouseChord, Action)>,
}

impl Bindings {
  /// Build the tables from config, starting from the built-in defaults and
  /// applying user overrides (a value of `none` unbinds a default chord).
  pub fn from_config(
    key_bindings: &HashMap<String, String>,
    text_bindings: &HashMap<String, String>,
    mouse_bindings: &HashMap<String, String>,
    tabs: bool,
  ) -> Self {
    let mut keys: Vec<(Chord, Action)> = Vec::new();
    let mut add = |chord: &str, action: Action| {
      if let Some(c) = Chord::parse(chord) {
        keys.retain(|(existing, _)| {
          existing.key != c.key
            || existing.mods.ctrl != c.mods.ctrl
            || existing.mods.shift != c.mods.shift
            || existing.mods.alt != c.mods.alt
            || existing.mods.logo != c.mods.logo
        });
        keys.push((c, action));
      }
    };
    let tab_defaults = if tabs { DEFAULT_TAB_BINDINGS } else { &[] };
    for (chord, action) in DEFAULT_BINDINGS.iter().chain(tab_defaults) {
      if let Some(a) = Action::parse(action) {
        add(chord, a);
      }
    }
    for (chord, action) in key_bindings {
      if let Some(c) = Chord::parse(chord) {
        keys.retain(|(existing, _)| {
          existing.key != c.key
            || existing.mods.ctrl != c.mods.ctrl
            || existing.mods.shift != c.mods.shift
            || existing.mods.alt != c.mods.alt
            || existing.mods.logo != c.mods.logo
        });
        if let Some(a) = Action::parse(action) {
          keys.push((c, a));
        } else if action != "none" {
          tracing::warn!("unknown key-binding action {action:?}");
        }
      }
    }

    let mut text = Vec::new();
    for (chord, value) in text_bindings {
      if let Some(c) = Chord::parse(chord) {
        text.push((c, unescape(value)));
      }
    }

    let mut mouse: Vec<(MouseChord, Action)> = Vec::new();
    let mut add_mouse = |chord: &str, action: Option<Action>| {
      if let Some(c) = MouseChord::parse(chord) {
        mouse.retain(|(existing, _)| {
          existing.button != c.button
            || existing.mods.ctrl != c.mods.ctrl
            || existing.mods.shift != c.mods.shift
            || existing.mods.alt != c.mods.alt
            || existing.mods.logo != c.mods.logo
        });
        if let Some(a) = action {
          mouse.push((c, a));
        }
      }
    };
    for (chord, action) in DEFAULT_MOUSE_BINDINGS {
      add_mouse(chord, Action::parse(action));
    }
    for (chord, action) in mouse_bindings {
      if action == "none" {
        add_mouse(chord, None);
      } else if let Some(a) = Action::parse(action) {
        add_mouse(chord, Some(a));
      } else {
        tracing::warn!("unknown mouse-binding action {action:?}");
      }
    }

    Self { keys, text, mouse }
  }

  /// The action bound to this key event, if any.
  pub fn action(&self, event: &KeyEvent, mods: Modifiers) -> Option<Action> {
    key_binding(&self.keys, event, mods).copied()
  }

  /// The literal bytes bound to this key event, if any.
  pub fn text(&self, event: &KeyEvent, mods: Modifiers) -> Option<&[u8]> {
    key_binding(&self.text, event, mods).map(Vec::as_slice)
  }

  /// The action bound to this mouse button + modifiers, if any.
  pub fn mouse_action(
    &self,
    button: MouseButton,
    mods: Modifiers,
  ) -> Option<Action> {
    self
      .mouse
      .iter()
      .find(|(c, _)| c.matches(button, mods))
      .map(|(_, a)| *a)
  }
}

fn key_binding<'a, T>(
  bindings: &'a [(Chord, T)],
  event: &KeyEvent,
  mods: Modifiers,
) -> Option<&'a T> {
  let mut fallback = None;
  for (chord, value) in bindings {
    if chord.matches(event, mods) {
      // An explicitly named keypad key takes precedence over an alias.
      if !event.keysym.is_keypad_key() || chord.key == event.keysym {
        return Some(value);
      }
      fallback = fallback.or(Some(value));
    }
  }
  fallback
}

/// Built-in default key bindings (chord, action name).
const DEFAULT_BINDINGS: &[(&str, &str)] = &[
  ("Ctrl+Shift+C", "copy"),
  ("Ctrl+Shift+V", "paste"),
  ("Ctrl+Shift+F", "search"),
  ("Shift+Page_Up", "scrollback-up"),
  ("Shift+Page_Down", "scrollback-down"),
  ("Ctrl+Shift+Home", "scrollback-top"),
  ("Ctrl+Shift+End", "scrollback-bottom"),
  ("Ctrl+plus", "font-increase"),
  ("Ctrl+equal", "font-increase"),
  ("Ctrl+minus", "font-decrease"),
  ("Ctrl+0", "font-reset"),
  ("F11", "fullscreen"),
  ("Ctrl+Shift+N", "new-window"),
  ("Ctrl+Shift+Up", "jump-prompt-up"),
  ("Ctrl+Shift+Down", "jump-prompt-down"),
  ("Ctrl+Shift+O", "url-mode"),
  ("Ctrl+Shift+Y", "url-copy"),
  ("Ctrl+Shift+U", "unicode-input"),
];

/// Built-in tab bindings, installed only while `tabs.enabled` is set.
const DEFAULT_TAB_BINDINGS: &[(&str, &str)] = &[
  ("Ctrl+Shift+T", "new-tab"),
  ("Ctrl+Shift+W", "close-tab"),
  ("Ctrl+Page_Down", "tab-next"),
  ("Ctrl+Page_Up", "tab-prev"),
  ("Ctrl+Tab", "tab-next"),
  ("Ctrl+Shift+Tab", "tab-prev"),
  ("Ctrl+Shift+Page_Down", "tab-move-right"),
  ("Ctrl+Shift+Page_Up", "tab-move-left"),
  ("Alt+1", "tab-1"),
  ("Alt+2", "tab-2"),
  ("Alt+3", "tab-3"),
  ("Alt+4", "tab-4"),
  ("Alt+5", "tab-5"),
  ("Alt+6", "tab-6"),
  ("Alt+7", "tab-7"),
  ("Alt+8", "tab-8"),
  ("Alt+9", "tab-last"),
];

/// Built-in default mouse bindings (chord, action name). Left-button select and
/// drag are built-in gestures, not bindings, so only the other buttons appear.
const DEFAULT_MOUSE_BINDINGS: &[(&str, &str)] = &[("Middle", "paste-primary")];

/// Map a key token to a keysym: a single character, or a named special key.
fn keysym_from_token(token: &str) -> Option<Keysym> {
  let mut chars = token.chars();
  if let (Some(c), None) = (chars.next(), chars.clone().next()) {
    // A single character; bind case-insensitively via the lowercase keysym.
    return Some(Keysym::from_char(c.to_ascii_lowercase()));
  }
  Some(match token {
    "Return" | "Enter" => Keysym::Return,
    "Tab" => Keysym::Tab,
    "Escape" | "Esc" => Keysym::Escape,
    "Space" => Keysym::space,
    "BackSpace" => Keysym::BackSpace,
    "Delete" => Keysym::Delete,
    "Insert" => Keysym::Insert,
    "Home" => Keysym::Home,
    "End" => Keysym::End,
    "Page_Up" | "PageUp" | "Prior" => Keysym::Page_Up,
    "Page_Down" | "PageDown" | "Next" => Keysym::Page_Down,
    "Up" => Keysym::Up,
    "Down" => Keysym::Down,
    "Left" => Keysym::Left,
    "Right" => Keysym::Right,
    "plus" => Keysym::plus,
    "minus" => Keysym::minus,
    "equal" => Keysym::equal,
    "F1" => Keysym::F1,
    "F2" => Keysym::F2,
    "F3" => Keysym::F3,
    "F4" => Keysym::F4,
    "F5" => Keysym::F5,
    "F6" => Keysym::F6,
    "F7" => Keysym::F7,
    "F8" => Keysym::F8,
    "F9" => Keysym::F9,
    "F10" => Keysym::F10,
    "F11" => Keysym::F11,
    "F12" => Keysym::F12,

    // Keypad digits.
    "KP_0" => Keysym::KP_0,
    "KP_1" => Keysym::KP_1,
    "KP_2" => Keysym::KP_2,
    "KP_3" => Keysym::KP_3,
    "KP_4" => Keysym::KP_4,
    "KP_5" => Keysym::KP_5,
    "KP_6" => Keysym::KP_6,
    "KP_7" => Keysym::KP_7,
    "KP_8" => Keysym::KP_8,
    "KP_9" => Keysym::KP_9,

    // Keypad operators, punctuation and Enter.
    "KP_Add" => Keysym::KP_Add,
    "KP_Subtract" => Keysym::KP_Subtract,
    "KP_Multiply" => Keysym::KP_Multiply,
    "KP_Divide" => Keysym::KP_Divide,
    "KP_Decimal" => Keysym::KP_Decimal,
    "KP_Equal" => Keysym::KP_Equal,
    "KP_Separator" => Keysym::KP_Separator,
    "KP_Enter" => Keysym::KP_Enter,

    // Keypad arrows.
    "KP_Left" => Keysym::KP_Left,
    "KP_Right" => Keysym::KP_Right,
    "KP_Up" => Keysym::KP_Up,
    "KP_Down" => Keysym::KP_Down,

    // Keypad navigation and editing.
    "KP_Home" => Keysym::KP_Home,
    "KP_End" => Keysym::KP_End,
    "KP_Begin" => Keysym::KP_Begin,
    "KP_Insert" => Keysym::KP_Insert,
    "KP_Delete" => Keysym::KP_Delete,
    "KP_Page_Up" | "KP_Prior" => Keysym::KP_Prior,
    "KP_Page_Down" | "KP_Next" => Keysym::KP_Next,

    // Other keypad keys.
    "KP_Space" => Keysym::KP_Space,
    "KP_Tab" => Keysym::KP_Tab,
    "KP_F1" => Keysym::KP_F1,
    "KP_F2" => Keysym::KP_F2,
    "KP_F3" => Keysym::KP_F3,
    "KP_F4" => Keysym::KP_F4,
    other => {
      tracing::warn!("unknown key name {other:?} in binding");
      return None;
    },
  })
}

/// Decode the escapes a text binding may contain: `\e \n \r \t \\` and `\xNN`.
fn unescape(s: &str) -> Vec<u8> {
  let mut out = Vec::with_capacity(s.len());
  let mut chars = s.chars();
  while let Some(c) = chars.next() {
    if c != '\\' {
      let mut buf = [0u8; 4];
      out.extend_from_slice(c.encode_utf8(&mut buf).as_bytes());
      continue;
    }
    match chars.next() {
      Some('e') => out.push(0x1B),
      Some('n') => out.push(b'\n'),
      Some('r') => out.push(b'\r'),
      Some('t') => out.push(b'\t'),
      Some('\\') | None => out.push(b'\\'),
      Some('x') => {
        let hex: String = (0..2).filter_map(|_| chars.next()).collect();
        if let Ok(byte) = u8::from_str_radix(&hex, 16) {
          out.push(byte);
        }
      },
      Some(other) => {
        out.push(b'\\');
        let mut buf = [0u8; 4];
        out.extend_from_slice(other.encode_utf8(&mut buf).as_bytes());
      },
    }
  }
  out
}

#[cfg(test)]
mod tests {
  use super::*;

  const NONE: Modifiers = Modifiers {
    ctrl:      false,
    alt:       false,
    shift:     false,
    caps_lock: false,
    logo:      false,
    num_lock:  false,
  };

  fn key(keysym: Keysym) -> KeyEvent {
    KeyEvent {
      time: 0,
      raw_code: 0,
      keysym,
      utf8: None,
    }
  }

  #[test]
  fn default_copy_binding_matches_case_insensitively() {
    let b = Bindings::from_config(
      &HashMap::new(),
      &HashMap::new(),
      &HashMap::new(),
      false,
    );
    let mods = Modifiers {
      ctrl: true,
      shift: true,
      ..NONE
    };
    // Shift yields the uppercase keysym; the binding still matches.
    assert_eq!(b.action(&key(Keysym::C), mods), Some(Action::Copy));
    // Without the right modifiers, no match.
    assert_eq!(b.action(&key(Keysym::C), NONE), None);
  }

  #[test]
  fn keypad_page_up_matches_page_up_chord() {
    let b = Bindings::from_config(
      &HashMap::new(),
      &HashMap::new(),
      &HashMap::new(),
      false,
    );
    let shift = Modifiers {
      shift: true,
      ..NONE
    };
    assert_eq!(
      b.action(&key(Keysym::KP_Prior), shift),
      Some(Action::ScrollPageUp)
    );
    assert_eq!(
      b.action(&key(Keysym::KP_Next), shift),
      Some(Action::ScrollPageDown)
    );
  }

  #[test]
  fn keypad_bindings_override_aliases() {
    let bindings = Bindings::from_config(
      &HashMap::from([("Shift+KP_Page_Up".into(), "scrollback-top".into())]),
      &HashMap::from([("KP_1".into(), "keypad".into())]),
      &HashMap::new(),
      false,
    );
    let shift = Modifiers {
      shift: true,
      ..NONE
    };
    assert_eq!(
      bindings.action(&key(Keysym::KP_Prior), shift),
      Some(Action::ScrollTop)
    );
    assert_eq!(
      bindings.action(&key(Keysym::Page_Up), shift),
      Some(Action::ScrollPageUp)
    );
    assert_eq!(
      bindings.text(&key(Keysym::KP_1), NONE),
      Some(b"keypad".as_slice())
    );
    assert_eq!(bindings.text(&key(Keysym::_1), NONE), None);
  }

  #[test]
  fn tab_actions_parse() {
    assert_eq!(Action::parse("tab-1"), Some(Action::TabGoto(1)));
    assert_eq!(Action::parse("tab-9"), Some(Action::TabGoto(9)));
    assert_eq!(Action::parse("tab-last"), Some(Action::TabGoto(0)));
    assert_eq!(Action::parse("tab-0"), None);
    assert_eq!(Action::parse("tab-10"), None);
    assert_eq!(Action::parse("tab-nope"), None);
    assert_eq!(Action::parse("tab-next"), Some(Action::TabNext));
  }

  #[test]
  fn shift_tab_matches_a_chord_written_with_tab() {
    let b = Bindings::from_config(
      &HashMap::new(),
      &HashMap::new(),
      &HashMap::new(),
      true,
    );
    let ctrl_shift = Modifiers {
      ctrl: true,
      shift: true,
      ..NONE
    };
    assert_eq!(
      b.action(&key(Keysym::ISO_Left_Tab), ctrl_shift),
      Some(Action::TabPrev)
    );
    assert_eq!(b.action(&key(Keysym::Tab), NONE), None);
  }

  #[test]
  fn tab_defaults_follow_tabs_enabled() {
    let alt = Modifiers { alt: true, ..NONE };
    let on = Bindings::from_config(
      &HashMap::new(),
      &HashMap::new(),
      &HashMap::new(),
      true,
    );
    assert_eq!(on.action(&key(Keysym::_2), alt), Some(Action::TabGoto(2)));
    let off = Bindings::from_config(
      &HashMap::new(),
      &HashMap::new(),
      &HashMap::new(),
      false,
    );
    assert_eq!(off.action(&key(Keysym::_2), alt), None);
  }

  #[test]
  fn config_overrides_and_unbinds() {
    let mut kb = HashMap::new();
    kb.insert("Ctrl+Shift+C".to_string(), "none".to_string());
    kb.insert("Ctrl+y".to_string(), "copy".to_string());
    let b = Bindings::from_config(&kb, &HashMap::new(), &HashMap::new(), false);
    let cs = Modifiers {
      ctrl: true,
      shift: true,
      ..NONE
    };
    assert_eq!(b.action(&key(Keysym::C), cs), None); // unbound
    let c = Modifiers { ctrl: true, ..NONE };
    assert_eq!(b.action(&key(Keysym::y), c), Some(Action::Copy));
  }

  #[test]
  fn text_binding_unescapes() {
    let mut tb = HashMap::new();
    tb.insert("Ctrl+Shift+Return".to_string(), "\\x1b\\r".to_string());
    let b = Bindings::from_config(&HashMap::new(), &tb, &HashMap::new(), false);
    let mods = Modifiers {
      ctrl: true,
      shift: true,
      ..NONE
    };
    assert_eq!(b.text(&key(Keysym::Return), mods), Some(&[0x1B, b'\r'][..]));
  }

  #[test]
  fn mouse_bindings_default_override_and_unbind() {
    // Default: middle button pastes the primary selection.
    let b = Bindings::from_config(
      &HashMap::new(),
      &HashMap::new(),
      &HashMap::new(),
      false,
    );
    assert_eq!(
      b.mouse_action(MouseButton::Middle, NONE),
      Some(Action::PastePrimary)
    );
    assert_eq!(b.mouse_action(MouseButton::Right, NONE), None);

    // Config rebinds right to paste and unbinds the middle default.
    let mut mb = HashMap::new();
    mb.insert("Right".to_string(), "paste".to_string());
    mb.insert("Middle".to_string(), "none".to_string());
    let b = Bindings::from_config(&HashMap::new(), &HashMap::new(), &mb, false);
    assert_eq!(
      b.mouse_action(MouseButton::Right, NONE),
      Some(Action::Paste)
    );
    assert_eq!(b.mouse_action(MouseButton::Middle, NONE), None);
    // Modifiers must match exactly.
    let shift = Modifiers {
      shift: true,
      ..NONE
    };
    assert_eq!(b.mouse_action(MouseButton::Right, shift), None);
  }
}
