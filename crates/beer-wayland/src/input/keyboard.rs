//! XKB translation and client-side repeat for a Wayland keyboard.

use std::{
  collections::HashMap,
  env,
  os::fd::OwnedFd,
  time::{Duration, Instant},
};

use beer_window::{KeyEvent, Modifiers, WindowId};
use calloop::{
  LoopHandle,
  RegistrationToken,
  timer::{TimeoutAction, Timer},
};
use wayland_client::{
  Connection,
  Dispatch,
  Proxy,
  QueueHandle,
  WEnum,
  protocol::wl_keyboard::{self, Event, KeyState, WlKeyboard},
};
use xkbcommon::xkb::{self, compose};

use crate::state::WaylandState;

pub(super) struct Keyboard {
  proxy:         WlKeyboard,
  pub focus:     Option<WindowId>,
  context:       xkb::Context,
  keymap:        Option<Keymap>,
  compose:       Option<compose::State>,
  /// Repeated events must not feed the compose state again. Only presses
  /// affected by compose need saved text; normal repeats use current XKB
  /// state.
  composed:      HashMap<u32, Option<String>>,
  repeat_config: Option<RepeatConfig>,
  repeat_key:    Option<HeldKey>,
  repeat_source: Option<RegistrationToken>,
}

struct Keymap {
  map:   xkb::Keymap,
  state: xkb::State,
  mods:  Modifiers,
}

#[derive(Clone, Copy)]
struct RepeatConfig {
  delay:    Duration,
  interval: Duration,
}

#[derive(Clone, Copy)]
struct HeldKey {
  raw_code: u32,
  time:     u32,
  pressed:  Instant,
}

impl Keyboard {
  pub(super) fn new(proxy: WlKeyboard) -> Self {
    let context = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
    let locale = ["LC_ALL", "LC_CTYPE", "LANG"]
      .into_iter()
      .find_map(|name| env::var_os(name).filter(|value| !value.is_empty()))
      .unwrap_or_else(|| "C".into());
    let compose = locale
      .to_str()
      .and_then(|locale| {
        compose::Table::new_from_locale(
          &context,
          locale.as_ref(),
          compose::COMPILE_NO_FLAGS,
        )
        .ok()
      })
      .map(|table| compose::State::new(&table, compose::STATE_NO_FLAGS));
    Self {
      proxy,
      focus: None,
      context,
      keymap: None,
      compose,
      composed: HashMap::new(),
      repeat_config: None,
      repeat_key: None,
      repeat_source: None,
    }
  }

  pub(super) fn release(&mut self, loop_handle: &LoopHandle<'_, WaylandState>) {
    self.clear_focus(loop_handle);
    if self.proxy.version() >= wl_keyboard::REQ_RELEASE_SINCE {
      self.proxy.release();
    }
  }

  pub(super) fn modifiers(&self) -> Modifiers {
    self
      .keymap
      .as_ref()
      .map_or_else(Modifiers::default, |map| map.mods)
  }

  pub(super) fn clear_focus(
    &mut self,
    loop_handle: &LoopHandle<'_, WaylandState>,
  ) {
    self.focus = None;
    self.clear_held_keys(loop_handle);
  }

  fn clear_held_keys(&mut self, loop_handle: &LoopHandle<'_, WaylandState>) {
    self.repeat_key = None;
    self.cancel_repeat_source(loop_handle);
    self.composed.clear();
    if let Some(compose) = &mut self.compose {
      compose.reset();
    }
  }

  #[expect(
    unsafe_code,
    reason = "libxkbcommon imports the compositor's mmap keymap"
  )]
  fn set_keymap(
    &mut self,
    format: WEnum<wl_keyboard::KeymapFormat>,
    fd: OwnedFd,
    size: u32,
    loop_handle: &LoopHandle<'_, WaylandState>,
  ) {
    self.clear_held_keys(loop_handle);
    self.keymap = None;
    if format != WEnum::Value(wl_keyboard::KeymapFormat::XkbV1) || size == 0 {
      tracing::warn!(?format, size, "unsupported Wayland keyboard keymap");
      return;
    }

    // SAFETY: wl_keyboard.keymap provides a valid, stable keymap file of size
    // `size`, including the terminating NUL. xkbcommon maps it as MAP_PRIVATE.
    let result = unsafe {
      xkb::Keymap::new_from_fd(
        &self.context,
        fd,
        size as usize,
        xkb::KEYMAP_FORMAT_TEXT_V1,
        xkb::KEYMAP_COMPILE_NO_FLAGS,
      )
    };
    match result {
      Ok(Some(map)) => {
        self.keymap = Some(Keymap {
          state: xkb::State::new(&map),
          map,
          mods: Modifiers::default(),
        });
      },
      Ok(None) => tracing::warn!("invalid Wayland keyboard keymap"),
      Err(err) => tracing::warn!("reading Wayland keyboard keymap: {err}"),
    }
  }

  fn set_modifiers(
    &mut self,
    depressed: u32,
    latched: u32,
    locked: u32,
    group: u32,
  ) {
    let Some(map) = &mut self.keymap else {
      return;
    };
    map
      .state
      .update_mask(depressed, latched, locked, 0, 0, group);
    let active = |name| {
      map
        .state
        .mod_name_is_active(name, xkb::STATE_MODS_EFFECTIVE)
    };
    map.mods = Modifiers {
      ctrl:      active(xkb::MOD_NAME_CTRL),
      alt:       active(xkb::MOD_NAME_ALT),
      shift:     active(xkb::MOD_NAME_SHIFT),
      caps_lock: active(xkb::MOD_NAME_CAPS),
      logo:      active(xkb::MOD_NAME_LOGO),
      num_lock:  active(xkb::MOD_NAME_NUM),
    };
  }

  fn translate(
    &mut self,
    key: u32,
    time: u32,
    kind: KeyState,
    seat_name: u32,
    loop_handle: &LoopHandle<'_, WaylandState>,
  ) -> Option<KeyEvent> {
    // Wayland uses evdev codes, which XKB offsets by 8.
    let code = xkb::Keycode::new(key.checked_add(8)?);
    let map = self.keymap.as_ref()?;
    let keysym = map.state.key_get_one_sym(code);

    let utf8 = match kind {
      KeyState::Pressed => {
        // None falls back to XKB; Some(None) means compose consumed the key.
        let compose_text = self.compose.as_mut().and_then(|compose| {
          if compose.feed(keysym) == compose::FeedResult::Ignored {
            return Some(None);
          }
          match compose.status() {
            compose::Status::Nothing => None,
            compose::Status::Composing => Some(None),
            compose::Status::Composed => {
              let text = compose.utf8();
              compose.reset();
              Some(text)
            },
            compose::Status::Cancelled => {
              compose.reset();
              Some(None)
            },
          }
        });
        let utf8 = match compose_text {
          Some(text) => {
            self.composed.insert(key, text.clone());
            text
          },
          None => Some(map.state.key_get_utf8(code)),
        };

        if map.map.key_repeats(code) {
          self.repeat_key = Some(HeldKey {
            raw_code: key,
            time,
            pressed: Instant::now(),
          });
          self.arm_repeat_source(seat_name, loop_handle);
        }
        utf8
      },
      KeyState::Released => {
        self.composed.remove(&key);
        if self.repeat_key.is_some_and(|held| held.raw_code == key) {
          self.repeat_key = None;
          self.cancel_repeat_source(loop_handle);
        }
        None
      },
      KeyState::Repeated => self.repeat_text(key, code, &map.state),
      _ => return None,
    };
    Some(KeyEvent {
      time,
      raw_code: key,
      keysym,
      utf8,
    })
  }

  fn repeat_text(
    &self,
    key: u32,
    code: xkb::Keycode,
    state: &xkb::State,
  ) -> Option<String> {
    self
      .composed
      .get(&key)
      .map_or_else(|| Some(state.key_get_utf8(code)), Clone::clone)
  }

  fn cancel_repeat_source(
    &mut self,
    loop_handle: &LoopHandle<'_, WaylandState>,
  ) {
    if let Some(token) = self.repeat_source.take() {
      loop_handle.remove(token);
    }
  }

  fn arm_repeat_source(
    &mut self,
    seat_name: u32,
    loop_handle: &LoopHandle<'_, WaylandState>,
  ) {
    self.cancel_repeat_source(loop_handle);
    let (Some(config), Some(held)) = (self.repeat_config, self.repeat_key)
    else {
      return;
    };
    let deadline = held.pressed + config.delay;
    // Keep the registry name in the source: removing another seat can
    // shift this seat's index before the timer fires.
    match loop_handle
      .insert_source(Timer::from_deadline(deadline), move |_, (), state| {
        state.repeat_key(seat_name)
      }) {
      Ok(token) => self.repeat_source = Some(token),
      Err(err) => tracing::warn!("arming Wayland keyboard repeat: {err}"),
    }
  }
}

impl WaylandState {
  fn repeat_key(&mut self, seat_name: u32) -> TimeoutAction {
    let Some(seat_index) = self.plat.seat_slot(seat_name) else {
      return TimeoutAction::Drop;
    };
    let Some(keyboard) = &self.plat.seats[seat_index].keyboard else {
      return TimeoutAction::Drop;
    };
    let (Some(id), Some(held), Some(config), Some(map)) = (
      keyboard.focus,
      keyboard.repeat_key,
      keyboard.repeat_config,
      keyboard.keymap.as_ref(),
    ) else {
      return TimeoutAction::Drop;
    };

    let code = xkb::Keycode::new(held.raw_code + 8);
    #[expect(
      clippy::cast_possible_truncation,
      reason = "Wayland timestamps wrap at 2^32 ms"
    )]
    let time = held
      .time
      .wrapping_add(held.pressed.elapsed().as_millis() as u32);
    let event = KeyEvent {
      time,
      raw_code: held.raw_code,
      keysym: map.state.key_get_one_sym(code),
      utf8: keyboard.repeat_text(held.raw_code, code, &map.state),
    };
    let mods = map.mods;
    self.plat.active_seat = Some(seat_name);
    self.app.on_key(&mut self.plat, id, &event, mods);

    // The callback can close the focused window and cancel this source.
    if self.plat.seats[seat_index]
      .keyboard
      .as_ref()
      .is_some_and(|keyboard| keyboard.repeat_source.is_some())
    {
      TimeoutAction::ToDuration(config.interval)
    } else {
      TimeoutAction::Drop
    }
  }

  fn set_keyboard_focus(
    &mut self,
    seat_index: usize,
    seat_name: u32,
    id: Option<WindowId>,
  ) {
    let Some(keyboard) = &mut self.plat.seats[seat_index].keyboard else {
      return;
    };
    if keyboard.focus == id {
      return;
    }
    let old = keyboard.focus;
    keyboard.clear_focus(&self.plat.loop_handle);
    if let Some(old) = old {
      self.keyboard_focus_lost(old);
    }

    let Some(id) = id.filter(|id| self.plat.window_index(*id).is_some()) else {
      return;
    };
    let already_focused = self.keyboard_focused(id);
    if let Some(keyboard) = &mut self.plat.seats[seat_index].keyboard {
      keyboard.focus = Some(id);
    }
    self.plat.active_seat = Some(seat_name);
    if !already_focused {
      self.app.on_focus(&mut self.plat, id, true);
    }
  }
}

impl Dispatch<WlKeyboard, u32> for WaylandState {
  fn event(
    state: &mut Self,
    proxy: &WlKeyboard,
    event: Event,
    &seat_name: &u32,
    _: &Connection,
    _: &QueueHandle<Self>,
  ) {
    let Some(seat_index) = state.plat.seat_slot(seat_name) else {
      return;
    };
    let seat = &mut state.plat.seats[seat_index];
    let Some(keyboard) = seat
      .keyboard
      .as_mut()
      .filter(|keyboard| keyboard.proxy == *proxy)
    else {
      return;
    };
    let loop_handle = &state.plat.loop_handle;

    match event {
      Event::Keymap { format, fd, size } => {
        keyboard.set_keymap(format, fd, size, loop_handle);
      },
      Event::Enter {
        serial, surface, ..
      } => {
        let id = state.plat.window_id_for_surface(&surface);
        if id.is_some() {
          state.plat.seats[seat_index].serial = Some(serial);
        }
        state.set_keyboard_focus(seat_index, seat_name, id);
      },
      Event::Leave { .. } => {
        state.set_keyboard_focus(seat_index, seat_name, None);
      },
      Event::Modifiers {
        mods_depressed,
        mods_latched,
        mods_locked,
        group,
        ..
      } => {
        keyboard.set_modifiers(
          mods_depressed,
          mods_latched,
          mods_locked,
          group,
        );
      },
      Event::Key {
        serial,
        time,
        key,
        state: WEnum::Value(kind),
      } => {
        let Some(id) = keyboard.focus else {
          return;
        };
        let Some(event) =
          keyboard.translate(key, time, kind, seat_name, loop_handle)
        else {
          return;
        };

        let mods = keyboard.modifiers();
        state.plat.active_seat = Some(seat_name);
        if kind != KeyState::Repeated {
          seat.serial = Some(serial);
        }

        if kind == KeyState::Released {
          state.app.on_key_release(&mut state.plat, id, &event, mods);
        } else {
          state.app.on_key(&mut state.plat, id, &event, mods);
        }
      },
      Event::RepeatInfo { rate, delay } => {
        keyboard.repeat_config = u32::try_from(rate)
          .ok()
          .filter(|rate| *rate > 0)
          .map(|rate| {
            RepeatConfig {
              delay:    Duration::from_millis(
                u64::try_from(delay).unwrap_or_default(),
              ),
              interval: Duration::from_nanos(
                (1_000_000_000 / u64::from(rate)).max(1),
              ),
            }
          });
        keyboard.arm_repeat_source(seat_name, loop_handle);
      },
      _ => {},
    }
  }
}
