//! shortcuts, repeats and starting programs.

use crate::abi::Source;
use crate::config::{Action, Bind, Config, Mods, Trigger};
use crate::content;
use crate::keyboard::keysym;
use crate::seat::{BoundKey, KeyResult, Scroll, Seat};
use crate::server::{Server, Session};
use crate::session::child_env;
use crate::stats::now_ns;
use crate::timer;
use std::ffi::OsString;
use std::io;
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};

/// which key `Mod` is.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum MainMod {
    Alt,
    Super,
}

struct Repeat {
    bind: usize,
    code: u32,
}

/// `timer` is the first field: the loop carries its address.
#[repr(C)]
pub struct Binds {
    timer: Source,
    server: *mut Server,
    timer_fd: OwnedFd,
    list: Vec<Bind>,
    /// from the order of `Seat::binds` to the order of `list`.
    keys: Vec<usize>,
    /// when they last ran; for the wait time.
    fired: Vec<u64>,
    repeat: Option<Repeat>,
    environment: Vec<(String, Option<String>)>,
}

fn resolve(mods: Mods, main: MainMod) -> Mods {
    Mods {
        main: false,
        alt: mods.alt || mods.main && main == MainMod::Alt,
        super_: mods.super_ || mods.main && main == MainMod::Super,
        ..mods
    }
}

impl Binds {
    pub fn new(server: &mut Server) -> io::Result<Box<Binds>> {
        let mut binds = Box::new(Binds {
            timer: Source { handler: on_timer },
            server,
            timer_fd: timer::timerfd()?,
            list: Vec::new(),
            keys: Vec::new(),
            fired: Vec::new(),
            repeat: None,
            environment: Vec::new(),
        });
        server.watch(binds.timer_fd.as_raw_fd(), &mut binds.timer)?;
        Ok(binds)
    }

    /// turns the shortcuts in the config into keys; the returned texts are warnings.
    pub fn configure(&mut self, seat: &mut Seat, config: &Config, main: MainMod) -> Vec<String> {
        self.stop_repeat();
        let mut warnings = Vec::new();
        self.keys.clear();
        seat.main = main;
        seat.binds.clear();
        self.list.clear();
        // `Mod+Alt+X`: when Mod = Alt it collapses to `Mod+X`; then the plain one wins.
        let collapsed = |b: &&Bind| b.mods.main && b.mods.alt && main == MainMod::Alt;
        let (last, first): (Vec<_>, Vec<_>) = config.binds.iter().partition(collapsed);
        // the config may be shared with niri, which doesn't know this action: if the key is empty we always have it.
        let own = |mods: Mods, key: &str, action: Action| Bind {
            mods,
            trigger: Trigger::Key(key.into()),
            repeat: false,
            cooldown_ms: 0,
            when_locked: false,
            action,
        };
        let alt = Mods {
            alt: true,
            ..Mods::default()
        };
        let mut ours = vec![own(
            Mods {
                main: true,
                ..Mods::default()
            },
            "F12",
            Action::ToggleDebugPanel,
        )];
        if config.recent_windows {
            ours.push(own(alt, "Tab", Action::SwitchWindow { back: false }));
            let back = Mods { shift: true, ..alt };
            ours.push(own(back, "Tab", Action::SwitchWindow { back: true }));
        }
        ours.retain(|o| {
            let same =
                |b: &Bind| b.trigger == o.trigger && resolve(b.mods, main) == resolve(o.mods, main);
            !config.binds.iter().any(same)
        });
        for bind in first.into_iter().chain(last).chain(&ours) {
            // holding the key down must not open and close the map, nor continue after the trail is released.
            let once = matches!(
                bind.action,
                Action::ToggleOverview | Action::SwitchWindow { .. }
            );
            let bind = Bind {
                mods: resolve(bind.mods, main),
                repeat: bind.repeat && !once,
                ..bind.clone()
            };
            if let Trigger::Key(name) = &bind.trigger {
                let Some(sym) = keysym(name) else {
                    warnings.push(format!("unknown key {name}"));
                    continue;
                };
                let key = BoundKey {
                    when_locked: bind.when_locked,
                    mods: bind.mods,
                    sym,
                };
                if seat.binds.contains(&key) {
                    warnings.push(format!("{name} is bound twice, the first one wins"));
                    continue;
                }
                seat.binds.push(key);
                self.keys.push(self.list.len());
            }
            self.list.push(bind);
        }
        self.fired = vec![0; self.list.len()];
        self.environment = config.environment.clone();
        warnings
    }

    fn arm(&self, first_ns: u64, every_ns: u64) {
        timer::arm(&self.timer_fd, first_ns, every_ns);
    }

    pub fn stop_repeat(&mut self) {
        if self.repeat.take().is_some() {
            self.arm(0, 0);
        }
    }

    /// runs the shortcut. swallows it if the wait time has not passed.
    fn fire(&mut self, server: &mut Server, index: usize, now: u64) {
        let bind = &self.list[index];
        let wait = bind.cooldown_ms as u64 * 1_000_000;
        if self.fired[index] != 0 && now.saturating_sub(self.fired[index]) < wait {
            return;
        }
        self.fired[index] = now;
        match bind.action.clone() {
            Action::Spawn(argv) => self.spawn(server, &argv),
            Action::SpawnSh(line) => self.spawn(server, &["sh".into(), "-c".into(), line]),
            action => {
                server.act(&action);
            }
        }
    }

    /// starts the program the user asked for; no permission is asked.
    pub fn spawn(&self, server: &mut Server, argv: &[String]) {
        if let Some(pid) = self.spawn_untrusted(server, argv) {
            server.trusted.push(pid);
        }
    }

    /// starts the program in our environment; if it fails, it only reports. any program can
    /// write to the socket, so a request from there is not counted as the user's.
    pub fn spawn_untrusted(&self, server: &mut Server, argv: &[String]) -> Option<i32> {
        let argv: Vec<OsString> = argv.iter().map(OsString::from).collect();
        // the window it opens may ask for focus.
        let mut environment = self.environment.clone();
        let token = server.activation.issue();
        environment.push(("XDG_ACTIVATION_TOKEN".into(), token));
        match start_program(&argv, &server.session(), &environment) {
            Ok(pid) => {
                server.children.extend(pid);
                pid
            }
            Err(e) => {
                notify(&e);
                None
            }
        }
    }
}

/// writes the warning to stderr, and as a notification if possible.
pub fn notify(text: &str) {
    eprintln!("zeppelin: {text}");
    // there may be no notification service in test and server environments; the result is not awaited.
    let run = Command::new("notify-send")
        .args(["-a", "Zeppelin", "Zeppelin", text])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
    if let Ok(mut child) = run {
        std::thread::spawn(move || child.wait());
    }
}

/// starts the command; returns the process number, or `None` if the command is empty.
pub fn start_program(
    argv: &[OsString],
    session: &Session,
    environment: &[(String, Option<String>)],
) -> Result<Option<i32>, String> {
    start_with(argv, session, environment, &[])
}

/// `start_program`; `fds` only go to this program.
pub(crate) fn start_with(
    argv: &[OsString],
    session: &Session,
    environment: &[(String, Option<String>)],
    fds: &[i32],
) -> Result<Option<i32>, String> {
    let Some((program, args)) = argv.split_first() else {
        return Ok(None);
    };
    let mut cmd = Command::new(program);
    cmd.args(args)
        .env_clear()
        .envs(child_env(std::env::vars_os(), session, environment));
    let fds = fds.to_vec();
    unsafe {
        cmd.pre_exec(move || {
            // the signals we block must not be inherited; Ctrl+C that closes us must not kill it too.
            let mut none: libc::sigset_t = std::mem::zeroed();
            libc::sigemptyset(&mut none);
            libc::sigprocmask(libc::SIG_SETMASK, &none, std::ptr::null_mut());
            libc::setsid();
            for &fd in &fds {
                libc::fcntl(fd, libc::F_SETFD, 0); // closes on exec
            }
            Ok(())
        });
    }
    let name = program.to_string_lossy();
    let child = cmd.stdin(Stdio::null()).spawn();
    child
        .map(|c| Some(c.id() as i32))
        .map_err(|e| format!("cannot start {name}: {e}"))
}

unsafe extern "C" fn on_timer(source: *mut Source, _: u32) {
    let binds = source.cast::<Binds>();
    let server = unsafe { &mut *(*binds).server };
    server.with_binds(|binds, server| {
        let mut count = 0u64;
        let fd = binds.timer_fd.as_raw_fd();
        unsafe { libc::read(fd, (&raw mut count).cast(), 8) };
        if let Some(bind) = binds.repeat.as_ref().map(|r| r.bind) {
            binds.fire(server, bind, now_ns());
        }
    });
}

impl Server {
    pub fn with_binds<T>(&mut self, f: impl FnOnce(&mut Binds, &mut Server) -> T) -> Option<T> {
        let mut binds = self.binds.take()?;
        let out = f(&mut binds, self);
        self.binds = Some(binds);
        Some(out)
    }

    /// a key from the keyboard: either a shortcut or it goes to the focused window.
    pub fn input_key(&mut self, code: u32, pressed: bool, time: u32) {
        let seat = |seat: &mut Seat, server: &mut Server| seat.key(server, code, pressed, time);
        let result = self.with_seat(seat);
        let rate = self
            .seat
            .as_ref()
            .map(|s| (s.keyboard.repeat_delay, s.keyboard.repeat_rate));
        self.with_binds(|binds, server| {
            if !pressed && binds.repeat.as_ref().is_some_and(|r| r.code == code) {
                binds.stop_repeat();
            }
            if let Some(KeyResult::Bound(key)) = result {
                let bind = binds.keys[key];
                binds.stop_repeat();
                if let (true, Some((delay, rate @ 1..))) = (binds.list[bind].repeat, rate) {
                    binds.repeat = Some(Repeat { bind, code });
                    binds.arm(delay.max(1) as u64 * 1_000_000, 1_000_000_000 / rate as u64);
                }
                binds.fire(server, bind, now_ns());
            }
        });
    }

    /// wheel or touch scroll.
    pub fn input_scroll(&mut self, scroll: Scroll, time: u32) {
        if !self.lock.is_locked() && self.scroll_picker(scroll.steps_y) {
            return;
        }
        let held = self.seat.as_ref().map(|s| s.held()).unwrap_or_default();
        if held == Mods::default() && self.scroll_map(scroll) {
            return;
        }
        let trigger = match (scroll.steps_x, scroll.steps_y) {
            (_, 1..) => Some(Trigger::WheelDown),
            (_, ..=-1) => Some(Trigger::WheelUp),
            (1.., 0) => Some(Trigger::WheelRight),
            (..=-1, 0) => Some(Trigger::WheelLeft),
            (0, 0) => None,
        };
        let open = !self.lock.is_locked();
        let bound = self.with_binds(|binds, server| {
            let at = |b: &Bind| {
                Some(&b.trigger) == trigger.as_ref() && b.mods == held && (open || b.when_locked)
            };
            let index = binds.list.iter().position(at)?;
            binds.fire(server, index, now_ns());
            Some(())
        });
        if bound.flatten().is_none() {
            self.with_seat(|seat, server| seat.axis(server, scroll, time));
        }
    }

    /// the input source is gone: a held shortcut counts as released.
    pub fn input_lost(&mut self) {
        self.with_binds(|binds, _| binds.stop_repeat());
        self.with_shell(|shell, _| shell.cancel_trail());
        self.with_seat(|seat, server| seat.focus_lost(server));
    }

    /// hands the config to all the parts. if the keyboard layout is invalid, the old one stays.
    pub fn configure(&mut self, config: &Config, main: MainMod) -> Vec<String> {
        let mut warnings = Vec::new();
        self.with_shell(|shell, _| shell.configure(config));
        if let Some(Err(e)) = self.with_seat(|seat, server| seat.configure(server, &config.input)) {
            warnings.push(e);
        }
        if let Some(mut seat) = self.seat.take() {
            let more = self.with_binds(|binds, _| binds.configure(&mut seat, config, main));
            warnings.extend(more.into_iter().flatten());
            self.seat = Some(seat);
        }
        self.prefer_no_csd = config.prefer_no_csd;
        let cursor = &config.cursor;
        for old in self.cursors.configure(&cursor.theme, cursor.size) {
            content::discard(self, old);
        }
        self.core.dirty = 1;
        self.broadcast(&[serde_json::json!({ "ConfigLoaded": { "failed": false } })]);
        warnings
    }

    /// collects the finished programs.
    pub fn reap_children(&mut self) {
        self.children
            .retain(|&pid| unsafe { libc::waitpid(pid, std::ptr::null_mut(), libc::WNOHANG) == 0 });
        // a collected number may be passed to another process.
        let children = &self.children;
        self.trusted.retain(|pid| children.contains(pid));
        if let Some(mut x11) = self.x11.take() {
            if let Some(pid) = x11.child()
                && unsafe { libc::waitpid(pid, std::ptr::null_mut(), libc::WNOHANG) } != 0
            {
                x11.child_exited(self, pid);
            }
            self.x11 = Some(x11);
        }
    }
}
