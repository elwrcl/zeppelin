//! xkb: from key codes to symbols and modifiers.

use crate::config::{InputConfig, Mods};
use std::ffi::CString;
use std::fs::File;
use std::io::{self, Write};
use std::os::fd::{FromRawFd, OwnedFd};
use xkbcommon::xkb;

pub use xkbcommon::xkb::Keysym;

/// `wl_keyboard.modifiers` fields.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Modifiers {
    pub depressed: u32,
    pub latched: u32,
    pub locked: u32,
    pub group: u32,
}

/// the keyboard's lights.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Leds {
    pub caps: bool,
    pub num: bool,
    pub scroll: bool,
}

pub struct Keyboard {
    keymap: xkb::Keymap,
    state: xkb::State,
    /// the keymap text shared by all clients; read-only.
    file: File,
    size: u32,
    pub repeat_rate: i32,
    pub repeat_delay: i32,
}

/// evdev codes are 8 ahead in xkb.
fn code(evdev: u32) -> xkb::Keycode {
    xkb::Keycode::new(evdev + 8)
}

impl Keyboard {
    pub fn new(c: &InputConfig) -> Result<Keyboard, String> {
        let context = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
        let options = Some(c.options.clone()).filter(|o| !o.is_empty());
        let keymap = xkb::Keymap::new_from_names(
            &context,
            "",
            "",
            &c.layout,
            &c.variant,
            options,
            xkb::KEYMAP_COMPILE_NO_FLAGS,
        )
        .ok_or_else(|| format!("unknown keyboard layout {} {}", c.layout, c.variant))?;
        let text = keymap.get_as_string(xkb::KEYMAP_FORMAT_TEXT_V1);
        let text = CString::new(text).map_err(|e| e.to_string())?;
        let file = sealed(text.as_bytes_with_nul()).map_err(|e| format!("keymap: {e}"))?;
        Ok(Keyboard {
            state: xkb::State::new(&keymap),
            keymap,
            file,
            size: text.as_bytes_with_nul().len() as u32,
            repeat_rate: c.repeat_rate,
            repeat_delay: c.repeat_delay,
        })
    }

    /// the keymap's copy to send to the client, and its size.
    pub fn keymap_fd(&self) -> io::Result<(OwnedFd, u32)> {
        Ok((self.file.try_clone()?.into(), self.size))
    }

    /// handles a key; `true` if the modifiers changed.
    pub fn update(&mut self, evdev: u32, pressed: bool) -> bool {
        let before = self.modifiers();
        let direction = if pressed {
            xkb::KeyDirection::Down
        } else {
            xkb::KeyDirection::Up
        };
        self.state.update_key(code(evdev), direction);
        before != self.modifiers()
    }

    /// forgets everything held down; locks such as Caps Lock stay.
    pub fn release_all(&mut self) {
        let m = self.modifiers();
        self.state = xkb::State::new(&self.keymap);
        self.lock(m);
    }

    /// takes the locks and the active layout; does not take held keys.
    fn lock(&mut self, m: Modifiers) {
        self.state.update_mask(0, 0, m.locked, 0, 0, m.group);
    }

    /// config reloaded: if the keys are the same, the locks and active layout carry over.
    pub fn inherit(&mut self, old: &Keyboard) {
        let text = |k: &Keyboard| k.keymap.get_as_string(xkb::KEYMAP_FORMAT_TEXT_V1);
        if text(self) == text(old) {
            self.lock(old.modifiers());
        }
    }

    pub fn modifiers(&self) -> Modifiers {
        Modifiers {
            depressed: self.state.serialize_mods(xkb::STATE_MODS_DEPRESSED),
            latched: self.state.serialize_mods(xkb::STATE_MODS_LATCHED),
            locked: self.state.serialize_mods(xkb::STATE_MODS_LOCKED),
            group: self.state.serialize_layout(xkb::STATE_LAYOUT_EFFECTIVE),
        }
    }

    pub fn leds(&self) -> Leds {
        let on = |name: &str| self.state.led_name_is_active(name);
        Leds {
            caps: on(xkb::LED_NAME_CAPS),
            num: on(xkb::LED_NAME_NUM),
            scroll: on(xkb::LED_NAME_SCROLL),
        }
    }

    /// the index of the active layout.
    pub fn layout(&self) -> u32 {
        self.modifiers().group
    }

    pub fn layout_names(&self) -> Vec<String> {
        self.keymap.layouts().map(str::to_owned).collect()
    }

    /// changes the layout; an index that doesn't exist is ignored.
    pub fn set_layout(&mut self, index: u32) {
        if index < self.keymap.num_layouts() {
            let m = self.modifiers();
            self.state
                .update_mask(m.depressed, m.latched, m.locked, 0, 0, index);
        }
    }

    /// the modifiers the shortcuts look at.
    pub fn held(&self) -> Mods {
        let on = |name: &str| {
            self.state
                .mod_name_is_active(name, xkb::STATE_MODS_EFFECTIVE)
        };
        Mods {
            main: false,
            super_: on(xkb::MOD_NAME_LOGO),
            ctrl: on(xkb::MOD_NAME_CTRL),
            shift: on(xkb::MOD_NAME_SHIFT),
            alt: on(xkb::MOD_NAME_ALT),
        }
    }

    /// the letter the key types with the current modifiers.
    pub fn text(&self, evdev: u32) -> Option<char> {
        self.state.key_get_utf8(code(evdev)).chars().next()
    }

    /// the key's symbol without modifiers: Shift+1 is the "1" key.
    pub fn plain_sym(&self, evdev: u32) -> Keysym {
        let layout = self.state.key_get_layout(code(evdev));
        let syms = self.keymap.key_get_syms_by_level(code(evdev), layout, 0);
        syms.first().map_or(Keysym::NoSymbol, |s| lower(*s))
    }
}

fn lower(sym: Keysym) -> Keysym {
    let name = xkb::keysym_get_name(sym);
    if name.chars().count() == 1 {
        xkb::keysym_from_name(&name.to_lowercase(), xkb::KEYSYM_NO_FLAGS)
    } else {
        sym
    }
}

/// key name in the config file; case does not matter.
pub fn keysym(name: &str) -> Option<Keysym> {
    let exact = xkb::keysym_from_name(name, xkb::KEYSYM_NO_FLAGS);
    let sym = if exact == Keysym::NoSymbol {
        xkb::keysym_from_name(name, xkb::KEYSYM_CASE_INSENSITIVE)
    } else {
        exact
    };
    (sym != Keysym::NoSymbol).then(|| lower(sym))
}

/// a memory file whose content will never change again.
fn sealed(bytes: &[u8]) -> io::Result<File> {
    let flags = libc::MFD_CLOEXEC | libc::MFD_ALLOW_SEALING;
    let fd = unsafe { libc::memfd_create(c"zeppelin-keymap".as_ptr(), flags) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    let mut file = unsafe { File::from_raw_fd(fd) };
    file.write_all(bytes)?;
    let seals = libc::F_SEAL_SHRINK | libc::F_SEAL_GROW | libc::F_SEAL_WRITE | libc::F_SEAL_SEAL;
    match unsafe { libc::fcntl(fd, libc::F_ADD_SEALS, seals) } {
        0.. => Ok(file),
        _ => Err(io::Error::last_os_error()),
    }
}
