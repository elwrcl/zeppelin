//! session independent of the backend: config, signals, sockets, startup programs, the draw
//! thread and device loss.

use crate::abi::{Core, Source};
use crate::backend::{Backend, GpuOptions, Kind};
use crate::binds::{Binds, MainMod, notify, start_program};
use crate::brightness::{self, Brightness};
use crate::compose;
use crate::config::{Config, ConfigFile};
use crate::nested::Nested;
use crate::pacing::Pacing;
use crate::permit::{self, Permits};
use crate::render_thread::{Job, Presented, RenderThread};
use crate::rt;
use crate::seat::Seat;
use crate::server::{Server, Session};
use crate::shell::Shell;
use crate::stats::{FrameTimes, Stats, now_ns};
use crate::timer;
use crate::tty::Tty;
use crate::vk::import::VkImporter;
use crate::vk::{Gpu, GpuKind};
use crate::x11::{Places, X11};
use std::ffi::{OsStr, OsString};
use std::os::fd::{AsRawFd, OwnedFd};
use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;

/// variables that give away the outer compositor. inside it, programs like noctalia would
/// manage the outer niri. our own socket is given instead of `NIRI_SOCKET`, see `ipc`.
const HIDDEN_VARS: [&str; 12] = [
    "UMBRIEL_SOCKET",
    "LABWC_PID",
    "NIRI_SOCKET",
    "HYPRLAND_INSTANCE_SIGNATURE",
    "SWAYSOCK",
    "MANGO_INSTANCE_SIGNATURE",
    "WAYLAND_SOCKET",
    "WAYLAND_DISPLAY",
    "XDG_CURRENT_DESKTOP",
    "XDG_SESSION_DESKTOP",
    "XDG_SESSION_TYPE",
    "DISPLAY",
];

/// focus tokens given to us by the compositor that started us.
const STALE_VARS: [&str; 5] = [
    "XDG_ACTIVATION_TOKEN",
    "DESKTOP_STARTUP_ID",
    // talking to systemd is only our job.
    "NOTIFY_SOCKET",
    "WATCHDOG_PID",
    "WATCHDOG_USEC",
];

/// the environment of programs started inside. `extra` comes from the config file; the outer
/// compositor's variables can't be brought back.
pub fn child_env(
    parent: impl Iterator<Item = (OsString, OsString)>,
    session: &Session,
    extra: &[(String, Option<String>)],
) -> Vec<(OsString, OsString)> {
    let hidden = |k: &OsStr| HIDDEN_VARS.iter().any(|h| k == *h);
    let replaced = |k: &OsStr| extra.iter().any(|(e, _)| k == e.as_str());
    let stale = |k: &OsStr| STALE_VARS.iter().any(|h| k == *h);
    let mut env: Vec<_> = parent
        .filter(|(k, _)| !hidden(k) && !stale(k) && !replaced(k))
        .collect();
    let extra = extra.iter().filter(|(k, _)| !hidden(k.as_ref()));
    env.extend(extra.filter_map(|(k, v)| Some((k.into(), v.as_ref()?.into()))));
    env.extend(
        [
            ("WAYLAND_DISPLAY", session.socket.as_str()),
            ("XDG_CURRENT_DESKTOP", "zeppelin"),
            ("XDG_SESSION_DESKTOP", "zeppelin"),
            // chromium and electron look at this for screen sharing.
            ("XDG_SESSION_TYPE", "wayland"),
        ]
        .map(|(k, v)| (k.into(), v.into())),
    );
    let given = |k: &str, v: &Option<OsString>| Some((k.into(), v.clone()?));
    env.extend(given("DISPLAY", &session.display.clone().map(Into::into)));
    env.extend(given("NIRI_SOCKET", &session.ipc));
    env
}

pub struct Options {
    pub backend: Kind,
    /// the card that drives the screens; found if not given.
    pub card: Option<PathBuf>,
    pub gpu: GpuKind,
    pub validate: bool,
    /// write frame times to stderr.
    pub stats: bool,
    /// the loop and draw threads ask for realtime priority.
    pub realtime: bool,
    /// also starts the config's `spawn-at-startup` programs when inside niri.
    pub startup: bool,
    /// the real session: tell the systemd and D-Bus environment about us, and report when ready.
    pub session: bool,
    /// queues heavy clients' frame requests, see `pacing`.
    pub pacing: Pacing,
    pub config: Config,
    /// config file to watch.
    pub file: Option<ConfigFile>,
    /// `Mod`; if not given, by the backend.
    pub main: Option<MainMod>,
    /// debugging: every N frames, simulate a GPU loss.
    pub lose_every: Option<u64>,
    /// command to start inside on opening.
    pub command: Vec<OsString>,
}

/// device losses in a row.
#[derive(Default)]
struct Losses(Vec<u64>);

impl Losses {
    const WINDOW_NS: u64 = 30_000_000_000;
    const LIMIT: usize = 3;

    /// counts a new loss; `false` if there's no point in continuing.
    fn add(&mut self, now_ns: u64) -> bool {
        self.0.retain(|&t| now_ns - t < Self::WINDOW_NS);
        self.0.push(now_ns);
        self.0.len() < Self::LIMIT
    }
}

/// a frame that took longer than this is late.
const FRAME_NS: u64 = 16_666_667;

/// collects frame times and writes them every 5 seconds.
struct Reporter {
    stats: Stats,
    last_ns: u64,
}

impl Reporter {
    fn new() -> Reporter {
        Reporter {
            stats: Stats::new(FRAME_NS),
            last_ns: now_ns(),
        }
    }

    fn add(&mut self, t: FrameTimes) {
        self.stats.add(t);
        if t.done_ns - self.last_ns >= 5_000_000_000 {
            self.last_ns = t.done_ns;
            if let Some(line) = self.stats.report() {
                eprintln!("zeppelin: {line}");
            }
        }
    }
}

/// if preparing the frame took this long, it is logged.
const STALL_NS: u64 = 100_000_000;

/// wakes when the config file changes.
#[repr(C)]
struct Reload {
    source: Source,
    server: *mut Server,
    file: Option<ConfigFile>,
    main: MainMod,
    driver: *mut Driver,
}

unsafe extern "C" fn on_config(source: *mut Source, _events: u32) {
    let r = unsafe { &mut *source.cast::<Reload>() };
    match r.file.as_mut().and_then(ConfigFile::reload) {
        Some(Ok((config, mut warnings))) => {
            warnings.extend(unsafe { (*r.server).configure(&config, r.main) });
            unsafe { (*r.driver).backend.configure(&mut *r.server, &config) };
            for w in warnings {
                eprintln!("zeppelin: config: {w}");
            }
        }
        Some(Err(e)) => {
            let event = serde_json::json!({ "ConfigLoaded": { "failed": true } });
            unsafe { (*r.server).broadcast(&[event]) };
            notify(&format!("config not loaded: {e}"));
        }
        None => {}
    }
}

#[repr(C)]
struct Signals {
    source: Source,
    fd: i32,
    server: *mut Server,
}

/// warns if priority can't be obtained; everything runs at normal priority.
pub fn raise_priority() {
    if let Err(e) = rt::raise_current_thread() {
        eprintln!("zeppelin: {e}");
    }
}

/// the draw thread and device. field order is the destruction order.
pub struct Painter {
    /// empty only while the device is being renewed.
    thread: Option<RenderThread>,
    pub gpu: Arc<Gpu>,
    frame: u64,
}

impl Painter {
    fn start(backend: &mut dyn Backend, options: GpuOptions) -> Result<Painter, String> {
        let (gpu, presenter) = backend.start(options)?;
        let thread = RenderThread::spawn(presenter).map_err(|e| format!("render thread: {e}"))?;
        Ok(Painter {
            thread: Some(thread),
            gpu,
            frame: 0,
        })
    }

    pub fn busy(&self) -> bool {
        self.thread.as_ref().is_none_or(RenderThread::busy)
    }

    /// called when not `busy`. gives the frame its number.
    pub fn submit(&mut self, mut job: Job) {
        self.frame += 1;
        job.frame = self.frame;
        let thread = self.thread.as_mut().expect("render thread is running");
        thread.submit(job);
    }
}

/// tells systemd "I'm alive" regularly. it is on the main loop: it goes quiet if the loop gets stuck.
#[repr(C)]
struct Watchdog {
    source: Source,
    timer: OwnedFd,
    socket: OsString,
}

impl Watchdog {
    /// systemd istemediyse `None`.
    fn start(server: &mut Server) -> Option<Box<Watchdog>> {
        let limit: u64 = std::env::var("WATCHDOG_USEC").ok()?.parse().ok()?;
        let mut dog = Box::new(Watchdog {
            source: Source {
                handler: still_alive,
            },
            timer: timer::timerfd().ok()?,
            socket: std::env::var_os("NOTIFY_SOCKET")?,
        });
        let every = (limit * 1000 / 3).max(1_000_000);
        timer::arm(&dog.timer, every, every);
        server.watch(dog.timer.as_raw_fd(), &mut dog.source).ok()?;
        Some(dog)
    }
}

unsafe extern "C" fn still_alive(source: *mut Source, _events: u32) {
    let dog = unsafe { &*source.cast::<Watchdog>() };
    let mut count = 0u64;
    unsafe { libc::read(dog.timer.as_raw_fd(), (&raw mut count).cast(), 8) };
    let _ = tell_systemd(&dog.socket, b"WATCHDOG=1");
}

/// the session's loop. `source` waits for the draw thread to finish.
#[repr(C)]
struct Driver {
    source: Source,
    server: *mut Server,
    painter: Painter,
    /// goes after the drawer: the presentation surface is its.
    backend: Box<dyn Backend>,
    options: GpuOptions,
    losses: Losses,
    lost: bool,
    stats: Option<Reporter>,
}

/// runs until the backend closes or SIGINT/SIGTERM arrives.
pub fn run(server: &mut Server, options: Options) -> Result<(), String> {
    // first of all: the threads the driver opens must inherit this block too.
    let signal_fd = signal_fd()?;
    let main = options.backend.main_mod(options.main);
    let mut backend: Box<dyn Backend> = match options.backend {
        Kind::Nested => Nested::open(server, main)?,
        Kind::Tty => Tty::open(server, &options.config, options.card.as_deref())?,
    };
    let gpu_options = GpuOptions {
        kind: options.gpu,
        validate: options.validate,
        realtime: options.realtime,
        lose_every: options.lose_every,
        driver: None,
    };
    let painter = Painter::start(&mut *backend, gpu_options)?;
    eprintln!("zeppelin: {}", painter.gpu.name);
    server.gpu_kind = match options.gpu {
        GpuKind::Hasvk => "hasvk",
        GpuKind::Llvmpipe => "llvmpipe",
    };
    match VkImporter::new(&painter.gpu) {
        Some(i) => server
            .set_importer(Box::new(i))
            .map_err(|e| format!("dmabuf: {e}"))?,
        None => eprintln!("zeppelin: this GPU cannot import dmabufs"),
    }
    let mut driver = Box::new(Driver {
        source: Source {
            handler: frame_finished,
        },
        server,
        painter,
        backend,
        options: gpu_options,
        losses: Losses::default(),
        lost: false,
        stats: options.stats.then(Reporter::new),
    });
    driver.watch()?;
    let watch = |e| format!("epoll: {e}");
    let mut signals = Signals {
        source: Source { handler: on_signal },
        fd: signal_fd,
        server,
    };
    server
        .watch(signals.fd, &mut signals.source)
        .map_err(watch)?;

    server.pacing = options.pacing;
    let mut shell = Shell::new(&options.config, now_ns());
    shell.time = now_ns;
    server.shell = Some(Box::new(shell));
    let mut seat = Box::new(Seat::new(&options.config.input)?);
    seat.can_constrain = driver.backend.can_constrain();
    server.seat = Some(seat);
    server.binds = Some(Binds::new(server).map_err(|e| format!("timer: {e}"))?);
    for w in server.configure(&options.config, main) {
        eprintln!("zeppelin: config: {w}");
    }
    let mut reload = Reload {
        source: Source { handler: on_config },
        server,
        file: options.file,
        main,
        driver: &raw mut *driver,
    };
    if let Some(file) = &reload.file {
        server.watch(file.fd(), &mut reload.source).map_err(watch)?;
    }
    server.permits = permit::default_path().map(|p| Permits::open(&p));
    if let Some(file) = brightness::default_path() {
        server.brightness = Brightness::open(file);
    }
    if let Err(e) = server.open_ipc() {
        eprintln!("zeppelin: IPC socket: {e}");
    }
    if let Some(program) = &options.config.x11 {
        match X11::open(server, program, &Places::default()) {
            Ok(x11) => server.x11 = Some(x11),
            Err(e) => notify(&e),
        }
    }
    if options.session {
        announce(&server.session());
    }
    let command = start_program(
        &options.command,
        &server.session(),
        &options.config.environment,
    );
    if let Some(pid) = command? {
        server.trust_child(pid);
    }
    let startup = options.backend.startup(options.startup);
    for argv in options.config.startup.iter().filter(|_| startup) {
        server.with_binds(|binds, server| binds.spawn(server, argv));
    }
    if options.realtime {
        raise_priority();
    }
    let _watchdog = Watchdog::start(server);
    let idle_hook = server.core.hooks.render;
    server.core.hooks.render = on_render;
    server.core.user = (&raw mut *driver).cast();
    server.core.dirty = 1;
    let result = server.run().map_err(|e| format!("event loop: {e}"));
    server.core.hooks.render = idle_hook;
    server.core.user = std::ptr::null_mut();
    server.ipc = None;
    server.x11 = None; // satellite closes with us; the sockets are removed
    driver.painter.thread = None; // the last frame ends, the presentation surface goes
    unsafe {
        let _ = driver.painter.gpu.device.device_wait_idle(); // the server may delete the textures
        libc::close(signals.fd);
    }
    match server.failure.take() {
        Some(e) => Err(e),
        None => result,
    }
}

/// gives the session's variables to the user's systemd and D-Bus, so the portals and the programs noctalia
/// starts with `systemd-run` connect to us. then reports we are ready.
fn announce(session: &Session) {
    let env = child_env(std::iter::empty(), session, &[]);
    let pairs = env.iter().map(|(k, v)| {
        let mut pair = k.clone();
        pair.push("=");
        pair.push(v);
        pair
    });
    let pairs: Vec<OsString> = pairs.collect();
    let run = |program: &str, args: &[&str]| {
        let done = std::process::Command::new(program)
            .args(args)
            .args(&pairs)
            .status();
        match done {
            Ok(s) if s.success() => {}
            Ok(s) => eprintln!("zeppelin: {program}: {s}"),
            Err(e) => eprintln!("zeppelin: {program}: {e}"),
        }
    };
    run("systemctl", &["--user", "set-environment"]);
    run("dbus-update-activation-environment", &[]);
    if let Some(socket) = std::env::var_os("NOTIFY_SOCKET")
        && let Err(e) = tell_systemd(&socket, b"READY=1")
    {
        eprintln!("zeppelin: systemd: {e}");
    }
}

/// `sd_notify`. a name starting with `@` is an abstract socket.
fn tell_systemd(socket: &OsStr, message: &[u8]) -> std::io::Result<()> {
    use std::os::linux::net::SocketAddrExt;
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::net::{SocketAddr, UnixDatagram};
    let address = match socket.as_bytes() {
        [b'@', name @ ..] => SocketAddr::from_abstract_name(name)?,
        _ => SocketAddr::from_pathname(socket)?,
    };
    UnixDatagram::unbound()?.send_to_addr(message, &address)?;
    Ok(())
}

/// turns SIGINT, SIGTERM and SIGCHLD into a readable fd instead of signals.
fn signal_fd() -> Result<i32, String> {
    unsafe {
        let mut set: libc::sigset_t = std::mem::zeroed();
        for signal in [libc::SIGINT, libc::SIGTERM, libc::SIGCHLD] {
            libc::sigaddset(&mut set, signal);
        }
        libc::sigprocmask(libc::SIG_BLOCK, &set, std::ptr::null_mut());
        let fd = libc::signalfd(-1, &set, libc::SFD_CLOEXEC | libc::SFD_NONBLOCK);
        if fd < 0 {
            return Err(format!("signalfd: {}", std::io::Error::last_os_error()));
        }
        Ok(fd)
    }
}

unsafe extern "C" fn on_signal(source: *mut Source, _events: u32) {
    unsafe {
        let s = &*source.cast::<Signals>();
        let mut info: libc::signalfd_siginfo = std::mem::zeroed();
        let size = size_of_val(&info);
        while libc::read(s.fd, (&raw mut info).cast(), size) == size as isize {
            if info.ssi_signo == libc::SIGCHLD as u32 {
                // only the ones we started: there's someone waiting on the process opened for rtkit.
                (*s.server).reap_children();
            } else {
                (*s.server).core.quit = 1;
            }
        }
    }
}

unsafe extern "C" fn frame_finished(source: *mut Source, _events: u32) {
    let driver = unsafe { &mut *source.cast::<Driver>() };
    driver.guard(Driver::frame_finished);
}

unsafe extern "C" fn on_render(core: *mut Core) {
    let driver = unsafe { &mut *(*core).user.cast::<Driver>() };
    driver.guard(Driver::render);
}

impl Driver {
    fn server(&mut self) -> &'static mut Server {
        // the server outlives the loop; it is unlinked so it can be borrowed together with the fields.
        unsafe { &mut *self.server }
    }

    fn guard(&mut self, step: fn(&mut Driver) -> Result<(), String>) {
        if let Err(e) = step(self) {
            self.server().fail(e);
        }
    }

    fn render(&mut self) -> Result<(), String> {
        if std::mem::take(&mut self.lost) {
            if !self.losses.add(now_ns()) {
                return Err("the GPU keeps failing".into());
            }
            eprintln!("zeppelin: GPU device lost, rebuilding");
            self.replace_gpu()?;
        }
        let server = self.server();
        if let Some(driver) = server.new_driver.take() {
            self.change_driver(driver)?;
        }
        crate::content::collect(server);
        self.backend.draw(server, &mut self.painter)?;
        // frames are not prepared while the screens are dark or the terminal is elsewhere.
        if !self.painter.busy() && server.composed.is_empty() {
            server.empty_trash();
        }
        Ok(())
    }

    /// ties the draw thread's ends into the loop.
    fn watch(&mut self) -> Result<(), String> {
        let fd = self.painter.thread.as_ref().map_or(-1, RenderThread::fd);
        let watched = self.server().watch(fd, &mut self.source);
        watched.map_err(|e| format!("epoll: {e}"))
    }

    /// switches to the tested driver; if that fails, keeps going with the old one.
    fn change_driver(&mut self, driver: Option<&'static Path>) -> Result<(), String> {
        let old = std::mem::replace(&mut self.options.driver, driver);
        match self.replace_gpu() {
            Ok(()) => notify(&format!("GPU driver: {}", self.painter.gpu.driver)),
            Err(e) => {
                self.options.driver = old;
                self.replace_gpu()?;
                notify(&format!("GPU driver not changed: {e}"));
            }
        }
        Ok(())
    }

    /// puts a new device in place of the old one; clients don't notice.
    fn replace_gpu(&mut self) -> Result<(), String> {
        // two presentations can't be on the same surface: the old one goes first.
        self.painter.thread = None;
        let frame = self.painter.frame;
        let painter = Painter::start(&mut *self.backend, self.options)?;
        self.server().rebuild_gpu(&painter.gpu)?;
        self.painter = Painter { frame, ..painter };
        self.watch()
    }

    fn frame_finished(&mut self) -> Result<(), String> {
        let server = self.server();
        let thread = self.painter.thread.as_mut();
        if thread.is_some_and(RenderThread::take_drawn) {
            self.backend.drawn(server)?;
        }
        let thread = self.painter.thread.as_mut();
        let Some(done) = thread.and_then(RenderThread::take_done) else {
            return Ok(());
        };
        let shown = match done.result? {
            Presented::Shown { .. } => {
                if let Some(stats) = &mut self.stats {
                    stats.add(done.times);
                }
                true
            }
            Presented::Lost => {
                // in the draw step, recovered when the running batch of events ends.
                self.lost = true;
                server.core.dirty = 1;
                return Ok(());
            }
            _ => {
                server.invalidate(); // damage was spent but did not reach the screen
                false
            }
        };
        let took_ns = done.times.done_ns - done.times.start_ns;
        server.captures.late = took_ns > FRAME_NS;
        server.debug.frame(took_ns);
        // it's not the GPU that's stuck, it's us: a long call in the kernel looks like this.
        let ours_ns = done.times.submitted_ns.saturating_sub(done.times.start_ns);
        if shown && ours_ns > STALL_NS {
            let ms = ours_ns / 1_000_000;
            eprintln!("zeppelin: preparing a frame took {ms} ms");
        }
        server.finish_captures();
        compose::release_deferred(server);
        self.backend.finished(server, shown)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render_thread::Presenter;
    use crate::screens::OutputId;
    use crate::server::Trash;
    use std::rc::Rc;
    use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

    #[test]
    fn systemd_hears_that_we_are_ready() {
        let path = std::env::temp_dir().join(format!("zp-notify-{}", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let socket = std::os::unix::net::UnixDatagram::bind(&path).unwrap();
        tell_systemd(path.as_os_str(), b"READY=1").unwrap();
        let mut buf = [0; 16];
        let n = socket.recv(&mut buf).unwrap();
        assert_eq!(&buf[..n], b"READY=1");
        std::fs::remove_file(&path).unwrap();
        assert!(tell_systemd(path.as_os_str(), b"READY=1").is_err());
    }

    #[test]
    fn third_loss_in_half_a_minute_ends_the_session() {
        const S: u64 = 1_000_000_000;
        let mut l = Losses::default();
        assert!(l.add(0) && l.add(5 * S));
        assert!(l.add(31 * S), "ilki eskidi");
        assert!(!l.add(33 * S));
    }

    /// a backend with no screen: prepares no frames.
    struct Dark(Arc<AtomicBool>);

    impl Backend for Dark {
        fn start(&mut self, o: GpuOptions) -> Result<(Arc<Gpu>, Box<dyn Presenter>), String> {
            let gpu = Gpu::new(o.kind, &[], o.validate)?;
            Ok((gpu, Box::new(Slow(self.0.clone()))))
        }

        fn draw(&mut self, server: &mut Server, _: &mut Painter) -> Result<(), String> {
            server.core.dirty = 0;
            Ok(())
        }

        fn finished(&mut self, _: &mut Server, _: bool) -> Result<(), String> {
            Ok(())
        }

        fn can_constrain(&self) -> bool {
            false
        }
    }

    /// the job, a GPU that finishes when permitted.
    struct Slow(Arc<AtomicBool>);

    impl Presenter for Slow {
        fn present(
            &mut self,
            _: &Job,
            quit: &AtomicBool,
            _: &dyn Fn(),
        ) -> Result<Presented, String> {
            while !self.0.load(Relaxed) && !quit.load(Relaxed) {
                std::thread::yield_now();
            }
            Ok(Presented::Shown { submitted_ns: 0 })
        }
    }

    /// textures of windows closed while the screens are dark are not piled up; they are not deleted while the GPU runs.
    #[test]
    fn trash_is_emptied_without_drawing() {
        let (mut server, open) = (Server::new().unwrap(), Arc::new(AtomicBool::new(false)));
        let options = GpuOptions {
            kind: GpuKind::Llvmpipe,
            validate: false,
            realtime: false,
            lose_every: None,
            driver: None,
        };
        let mut backend = Box::new(Dark(open.clone()));
        let mut driver = Driver {
            source: Source {
                handler: frame_finished,
            },
            server: &mut *server,
            painter: Painter::start(&mut *backend, options).unwrap(),
            backend,
            options,
            losses: Losses::default(),
            lost: false,
            stats: None,
        };
        let texture = Rc::new(());
        let left = || Rc::strong_count(&texture) - 1;
        server.trash.push(Trash::Held(Box::new(texture.clone())));
        driver.painter.submit(Job {
            frame: 0,
            size: (0, 0),
            uploads: Vec::new(),
            foreign: Vec::new(),
            draws: Vec::new(),
            scan: Vec::new(),
            shots: Vec::new(),
            damage: Default::default(),
            start_ns: 0,
        });
        driver.render().unwrap();
        assert_eq!(left(), 1, "GPU okuyor olabilir");
        open.store(true, Relaxed);
        while driver.painter.busy() {
            driver.frame_finished().unwrap();
        }
        server.composed.push(OutputId(1));
        driver.render().unwrap();
        assert_eq!(left(), 1, "a prepared frame may still be showing");
        server.composed.clear();
        driver.render().unwrap();
        assert_eq!(left(), 0);
    }
}
