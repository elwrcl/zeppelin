//! backend: where the screens and input come from.

use crate::binds::MainMod;
use crate::config::Config;
use crate::render_thread::Presenter;
use crate::server::Server;
use crate::session::Painter;
use crate::vk::{Gpu, GpuKind};
use std::ffi::OsStr;
use std::sync::Arc;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Kind {
    /// a window inside another compositor.
    Nested,
    /// drives the screens and input itself.
    Tty,
}

impl Kind {
    /// while nested, Super belongs to the outer compositor.
    pub fn main_mod(self, asked: Option<MainMod>) -> MainMod {
        asked.unwrap_or(match self {
            Kind::Nested => MainMod::Alt,
            Kind::Tty => MainMod::Super,
        })
    }

    /// whether `spawn-at-startup` runs. a second nested Noctalia would
    /// write the same files: it doesn't start unless asked.
    pub fn startup(self, asked: bool) -> bool {
        asked || self == Kind::Tty
    }
}

/// `asked`: `--backend`. `outer`: `WAYLAND_DISPLAY` ya da `WAYLAND_SOCKET`.
pub fn choose(asked: Option<&str>, outer: Option<&OsStr>) -> Result<Kind, String> {
    match asked {
        Some("nested") => Ok(Kind::Nested),
        Some("tty") => Ok(Kind::Tty),
        Some(other) => Err(format!("unknown backend \"{other}\"")),
        None if outer.is_some_and(|v| !v.is_empty()) => Ok(Kind::Nested),
        None => Ok(Kind::Tty),
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Mode {
    pub width: u32,
    pub height: u32,
    /// refresh rate in millihertz.
    pub mhz: u32,
}

/// a connected screen.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct OutputInfo {
    /// connector, e.g. `HDMI-A-1`.
    pub name: String,
    pub make: String,
    pub model: String,
    pub serial: Option<String>,
    /// physical size; zero if unknown.
    pub mm: (i32, i32),
    pub mode: Mode,
    pub modes: Vec<Mode>,
}

impl OutputInfo {
    /// the window on the outer compositor.
    pub fn window((width, height): (u32, u32)) -> OutputInfo {
        let mode = Mode {
            width,
            height,
            mhz: 60_000,
        };
        OutputInfo {
            name: "ZEPPELIN-1".into(),
            make: "Zeppelin".into(),
            model: "ZEPPELIN-1".into(),
            mode,
            modes: vec![mode],
            ..OutputInfo::default()
        }
    }
}

/// options needed again when a device is re-initialized.
#[derive(Clone, Copy)]
pub struct GpuOptions {
    pub kind: GpuKind,
    pub validate: bool,
    pub realtime: bool,
    pub lose_every: Option<u64>,
    /// this library instead of the system's driver.
    pub driver: Option<&'static std::path::Path>,
}

/// what the session wants from the backend. it waits for its own fds itself; an error there
/// is reported with `Server::fail`.
pub trait Backend {
    /// sets up the device and what draws on it. called again when the device disappears; the old draw
    /// thread has stopped by then.
    fn start(&mut self, options: GpuOptions) -> Result<(Arc<Gpu>, Box<dyn Presenter>), String>;

    /// if the screen is ready and there's no pending work, gives a frame; otherwise `dirty` stays and
    /// it is retried when the obstacle goes away.
    fn draw(&mut self, server: &mut Server, painter: &mut Painter) -> Result<(), String>;

    /// the frame in progress finished on the gpu; captures may still be running.
    fn drawn(&mut self, _: &mut Server) -> Result<(), String> {
        Ok(())
    }

    /// the given work is done. if not `shown`, it never reached the screen.
    fn finished(&mut self, server: &mut Server, shown: bool) -> Result<(), String>;

    /// the settings file changed.
    fn configure(&mut self, _: &mut Server, _: &Config) {}

    /// whether a client may lock the pointer.
    fn can_constrain(&self) -> bool;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backend_follows_the_environment() {
        assert_eq!(
            choose(None, Some(OsStr::new("wayland-1"))),
            Ok(Kind::Nested)
        );
        assert_eq!(choose(None, None), Ok(Kind::Tty));
        assert_eq!(
            choose(None, Some(OsStr::new(""))),
            Ok(Kind::Tty),
            "empty means none"
        );
    }

    #[test]
    fn asked_backend_wins() {
        let outer = Some(OsStr::new("wayland-1"));
        assert_eq!(choose(Some("tty"), outer), Ok(Kind::Tty));
        assert_eq!(choose(Some("nested"), None), Ok(Kind::Nested));
        assert!(choose(Some("x11"), outer).is_err());
    }

    #[test]
    fn startup_and_mod_defaults_per_backend() {
        assert_eq!(Kind::Nested.main_mod(None), MainMod::Alt);
        assert_eq!(Kind::Tty.main_mod(None), MainMod::Super);
        assert_eq!(Kind::Nested.main_mod(Some(MainMod::Super)), MainMod::Super);
        assert_eq!(Kind::Tty.main_mod(Some(MainMod::Alt)), MainMod::Alt);
        assert!(!Kind::Nested.startup(false) && Kind::Nested.startup(true));
        assert!(Kind::Tty.startup(false) && Kind::Tty.startup(true));
    }
}
