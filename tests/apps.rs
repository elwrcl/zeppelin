//! real programs, without a screen: zeppelin draws the scene to a texture, input is given directly.
//! screenshots are written as PPM to the `$ZP_SHOTS` directory (or a temp directory if not set).
//! `cargo nextest run --test apps --run-ignored all`

mod common;

use common::{answer, asking};
use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};
use zeppelin::backend::{Mode, OutputInfo};
use zeppelin::binds::{MainMod, start_program};
use zeppelin::compose::{self, BACKGROUND};
use zeppelin::config::{Action, Config, OutputConfig, Width};
use zeppelin::permit::Answer;
use zeppelin::seat::Seat;
use zeppelin::server::Server;
use zeppelin::shell::{Shell, What};
use zeppelin::stats::now_ns;
use zeppelin::vk::import::VkImporter;
use zeppelin::vk::offscreen::Offscreen;
use zeppelin::vk::{Gpu, GpuKind, Pass};
use zeppelin::x11::{Places, X11};

const SIZE: (u32, u32) = (1280, 720);
const RIGHT: u32 = 0x111;

struct Desk {
    s: Box<Server>,
    gpu: Arc<Gpu>,
    target: Offscreen,
    image: Vec<u8>,
    /// client images read without copying in the last frame.
    foreign: usize,
    /// captures made so far.
    captures: usize,
    /// programs started in their own session; closed together with their group at the end.
    pids: Vec<i32>,
    /// in a multi-screen attempt: name, target, last image.
    outputs: Vec<(OutputInfo, Offscreen, Vec<u8>)>,
}

impl Drop for Desk {
    fn drop(&mut self) {
        for &pid in &self.pids {
            unsafe { libc::kill(-pid, libc::SIGKILL) };
        }
    }
}

fn desk() -> Desk {
    let gpu = Gpu::new(GpuKind::Hasvk, &[], true).unwrap();
    let target = Offscreen::new(&gpu, SIZE.0, SIZE.1).unwrap();
    let mut config = Config::default();
    config.layout.default_width = Width::Proportion(0.5);
    let mut s = Server::new().unwrap();
    s.set_importer(Box::new(VkImporter::new(&gpu).unwrap()))
        .unwrap();
    let mut shell = Shell::new(&config, now_ns());
    shell.time = now_ns;
    s.shell = Some(Box::new(shell));
    s.seat = Some(Box::new(Seat::new(&config.input).unwrap()));
    s.configure(&config, MainMod::Alt);
    s.permits = asking();
    s.listen(None).unwrap();
    s.open_ipc().unwrap();
    let mut d = Desk {
        s,
        gpu,
        target,
        image: Vec::new(),
        foreign: 0,
        captures: 0,
        pids: Vec::new(),
        outputs: Vec::new(),
    };
    d.run(0.05);
    d
}

impl Desk {
    /// changes the connected screens; names and sizes.
    fn plug(&mut self, all: &[(&str, u32, u32)]) {
        let one = |&(name, width, height): &(&str, u32, u32)| {
            let mode = Mode {
                width,
                height,
                mhz: 60_000,
            };
            let info = OutputInfo {
                name: name.into(),
                make: "Zeppelin".into(),
                model: "Deneme".into(),
                mode,
                modes: vec![mode],
                ..OutputInfo::default()
            };
            let target = Offscreen::new(&self.gpu, width, height).unwrap();
            (info, target, Vec::new())
        };
        self.outputs = all.iter().map(one).collect();
        let infos: Vec<_> = self.outputs.iter().map(|o| o.0.clone()).collect();
        self.s.set_outputs(&infos);
    }

    fn draw_all(&mut self) {
        self.s.advance(now_ns());
        for (info, target, image) in &mut self.outputs {
            let all = self.s.shell.as_ref().unwrap().outputs();
            let id = all.iter().find(|s| s.info.name == info.name).unwrap().id;
            let f = compose::frame_on(&mut self.s, &self.gpu, id).unwrap();
            let pass = Pass {
                uploads: &f.uploads,
                foreign: &f.foreign,
                draws: &f.draws,
                clear: BACKGROUND,
                damage: None,
            };
            *image = target.render_with(&pass, &f.shots).unwrap();
            self.s.finish_captures();
            compose::frame_shown_on(&mut self.s, id, (now_ns() / 1_000_000) as u32);
        }
    }

    fn start(&mut self, argv: &[&str]) {
        self.start_with(argv, &[]);
    }

    fn start_with(&mut self, argv: &[&str], env: &[(&str, &str)]) {
        let env = env.iter().map(|&(k, v)| (k.into(), Some(v.into())));
        let env: Vec<_> = env.collect();
        let argv: Vec<OsString> = argv.iter().map(OsString::from).collect();
        let pid = start_program(&argv, &self.s.session(), &env).unwrap();
        self.pids.extend(pid);
        pid.into_iter().for_each(|p| self.s.trust_child(p)); // as if started from the config
    }

    /// turns at 60 Hz for the given time.
    fn run(&mut self, seconds: f64) {
        self.until(seconds, |_| false);
    }

    /// returns until the condition holds; `false` if the time runs out.
    fn until(&mut self, seconds: f64, done: impl Fn(&Server) -> bool) -> bool {
        let end = Instant::now() + Duration::from_secs_f64(seconds);
        while Instant::now() < end {
            self.s.turn(16).unwrap();
            self.s.reap_children();
            if !self.outputs.is_empty() {
                self.draw_all();
                if done(&self.s) {
                    return true;
                }
                continue;
            }
            self.s.step(now_ns(), SIZE);
            let f = compose::frame(&mut self.s, &self.gpu, SIZE);
            let pass = Pass {
                uploads: &f.uploads,
                foreign: &f.foreign,
                draws: &f.draws,
                clear: BACKGROUND,
                damage: None,
            };
            self.image = self.target.render_with(&pass, &f.shots).unwrap();
            self.s.finish_captures();
            self.foreign = f.foreign.len();
            self.captures += f.shots.len();
            compose::frame_shown(&mut self.s, (now_ns() / 1_000_000) as u32);
            if done(&self.s) {
                return true;
            }
        }
        false
    }

    fn with_x11(mut self) -> Desk {
        let x11 = X11::open(&mut self.s, "xwayland-satellite", &Places::default()).unwrap();
        self.s.x11 = Some(x11);
        self
    }

    fn key(&mut self, code: u32, down: bool) {
        self.s.with_seat(|seat, s| seat.key(s, code, down, 1));
    }

    fn type_keys(&mut self, codes: &[u32]) {
        for &c in codes {
            self.key(c, true);
            self.run(0.03);
            self.key(c, false);
            self.run(0.03);
        }
    }

    fn titles(&self) -> Vec<String> {
        let tops = self.s.toplevels();
        tops.iter().map(|t| t.title.clone()).collect()
    }

    fn windows(&mut self, n: usize) {
        let ok = self.until(20.0, |s| s.toplevels().len() >= n);
        assert!(ok, "pencere acilmadi");
        self.run(1.5);
    }

    fn click(&mut self, x: f64, y: f64, button: u32) {
        let time = || (now_ns() / 1_000_000) as u32;
        self.s.with_seat(|seat, s| seat.motion(s, x, y, time()));
        self.run(0.1);
        self.s
            .with_seat(|seat, s| seat.button(s, button, true, time()));
        self.run(0.1);
        self.s
            .with_seat(|seat, s| seat.button(s, button, false, time()));
        self.run(0.8);
    }

    fn popups(&self) -> usize {
        self.s.shell.as_ref().unwrap().popups.len()
    }

    fn shot(&self, name: &str) {
        let dir = std::env::var_os("ZP_SHOTS").map_or_else(std::env::temp_dir, PathBuf::from);
        let mut out = format!("P6 {} {} 255\n", SIZE.0, SIZE.1).into_bytes();
        out.extend(self.image.chunks(4).flat_map(|p| [p[2], p[1], p[0]]));
        std::fs::write(dir.join(format!("{name}.ppm")), out).unwrap();
    }
}

#[test]
#[ignore = "ghostty must be installed"]
fn ghostty_context_menu() {
    let mut d = desk();
    d.start(&[
        "ghostty",
        "--gtk-single-instance=false",
        "-e",
        "sleep",
        "60",
    ]);
    d.windows(1);
    d.click(300.0, 600.0, RIGHT);
    d.shot("ghostty-menu");
    assert_eq!(d.popups(), 1);
    // closes when clicked outside.
    d.click(1000.0, 300.0, 0x110);
    d.shot("ghostty-after");
    assert_eq!(d.popups(), 0);
    assert_eq!(d.gpu.validation_errors(), 0);
}

#[test]
#[ignore = "zeditor must be installed"]
fn zed_menu() {
    let mut d = desk();
    let data = std::env::temp_dir().join(format!("zp-zed-{}", std::process::id()));
    let dir = data.to_str().unwrap();
    d.start(&[
        "zeditor",
        "--foreground",
        "--user-data-dir",
        dir,
        "Cargo.toml",
    ]);
    d.windows(1);
    d.run(3.0);
    d.shot("zed");
    d.click(300.0, 300.0, RIGHT);
    d.shot("zed-menu");
    assert_eq!(d.gpu.validation_errors(), 0);
    drop(d);
    let _ = std::fs::remove_dir_all(data);
}

const KEY_ENTER: u32 = 28;
const KEY_LEFTCTRL: u32 = 29;
const LEFT: u32 = 0x110;

#[test]
#[ignore = "devShell: xwayland-satellite, xterm"]
fn x11_window_appears_and_menu_opens() {
    let mut d = desk().with_x11();
    d.start(&["xterm", "-T", "deneme", "-e", "sh"]);
    d.windows(1);
    assert_eq!(d.titles(), ["deneme"]);
    // "ls" and Enter: the keyboard reaches X11.
    d.type_keys(&[38, 31, KEY_ENTER]);
    d.run(0.5);
    d.shot("xterm");
    // xterm's menu stays open as long as the button is held down.
    d.key(KEY_LEFTCTRL, true);
    d.s.with_seat(|seat, s| {
        seat.motion(s, 200.0, 200.0, 1);
        seat.button(s, LEFT, true, 1);
    });
    assert!(
        d.until(5.0, |s| !s.shell.as_ref().unwrap().popups.is_empty()),
        "menu did not open"
    );
    d.run(0.5);
    d.shot("xterm-menu");
    d.s.with_seat(|seat, s| {
        seat.motion(s, 700.0, 500.0, 1);
        seat.button(s, LEFT, false, 1);
    });
    d.key(KEY_LEFTCTRL, false);
    d.run(0.5);
    assert_eq!(d.popups(), 0);
    assert_eq!(d.gpu.validation_errors(), 0);
}

/// games pick their resolution from this list; it must follow the screen's mode.
#[test]
#[ignore = "devShell: xwayland-satellite, xterm, xrandr"]
fn x11_sees_the_new_mode() {
    let mut d = desk().with_x11();
    d.plug(&[("A-1", 1366, 768)]);
    d.start(&["xterm", "-e", "sleep", "60"]);
    d.windows(1);
    let file = std::env::temp_dir().join(format!("zp-xrandr-{}", std::process::id()));
    let path = file.to_str().unwrap().to_owned();
    for (w, h) in [(1024, 768), (1280, 720), (1366, 768)] {
        d.plug(&[("A-1", w, h)]);
        d.run(1.0);
        d.start(&["sh", "-c", &format!("xrandr > {path}")]);
        d.run(1.0);
        let text = std::fs::read_to_string(&file).unwrap();
        let now = text.lines().find(|l| l.contains('*')).unwrap_or(&text);
        let size = now.split_whitespace().next().unwrap_or("");
        assert_eq!(size, format!("{w}x{h}"), "{text}");
    }
    let _ = std::fs::remove_file(file);
}

#[test]
#[ignore = "devShell: xwayland-satellite, glxgears; ghostty"]
fn killing_satellite_keeps_wayland_windows() {
    let mut d = desk().with_x11();
    d.start(&[
        "ghostty",
        "--gtk-single-instance=false",
        "-e",
        "sleep",
        "60",
    ]);
    d.windows(1);
    d.start(&["glxgears"]);
    d.windows(2);
    d.shot("glxgears");
    assert!(d.foreign >= 2, "glxgears must arrive without a copy: {}", d.foreign);
    let name = |pid: &i32| std::fs::read_to_string(format!("/proc/{pid}/comm"));
    let me = std::process::id();
    let kids = std::fs::read_to_string(format!("/proc/{me}/task/{me}/children"));
    let all: Vec<i32> = threads_children(kids.unwrap_or_default());
    let satellite = all
        .iter()
        .find(|p| name(p).is_ok_and(|n| n.contains("satel")))
        .copied()
        .expect("satellite not found");
    unsafe { libc::kill(satellite, libc::SIGKILL) };
    assert!(
        d.until(5.0, |s| s.toplevels().len() == 1),
        "X11 penceresi gitmeli"
    );
    d.start(&["glxgears"]);
    d.windows(2);
    assert_eq!(d.gpu.validation_errors(), 0);
}

/// children of all threads: the test thread is not the main thread.
fn threads_children(mut text: String) -> Vec<i32> {
    for t in std::fs::read_dir("/proc/self/task").unwrap() {
        let path = t.unwrap().path().join("children");
        text.push(' ');
        text.push_str(&std::fs::read_to_string(path).unwrap_or_default());
    }
    text.split_whitespace()
        .filter_map(|p| p.parse().ok())
        .collect()
}

/// zeppelin inside zeppelin: when the inner game locks the mouse, the outer one locks too.
#[test]
#[ignore = "hasvk"]
fn nested_lock_reaches_the_host() {
    let mut d = desk();
    let (zeppelin, client) = (
        env!("CARGO_BIN_EXE_zeppelin"),
        env!("CARGO_BIN_EXE_zp-client"),
    );
    d.start(&[zeppelin, "--", client, "--lock", "pointer"]);
    d.windows(1);
    d.run(2.0);
    let locked = |s: &Server| s.seat.as_ref().unwrap().constraint(s).is_some();
    let motion = |d: &mut Desk, x, y| {
        d.s.with_seat(|seat, s| seat.motion(s, x, y, 1));
    };
    motion(&mut d, 200.0, 200.0);
    motion(&mut d, 210.0, 200.0);
    let ok = d.until(3.0, locked);
    d.shot("nested");
    assert!(ok, "outer mouse did not lock");
    // the lock is released when the workspace changes inside.
    for down in [true, false] {
        for code in [56, 3] {
            d.key(code, down); // Alt+2
        }
    }
    assert!(d.until(3.0, |s| !locked(s)), "outer lock did not release");
}

/// clipboard both ways: from X11 to Wayland and back.
#[test]
#[ignore = "devShell: xterm, xclip; wl-clipboard"]
fn clipboard_crosses_x11() {
    let dir = std::env::temp_dir().join(format!("zp-clip-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let file = |n: &str| dir.join(n).to_str().unwrap().to_owned();
    let (out, back) = (file("wayland"), file("x11"));
    let mut d = desk().with_x11();
    // satellite doesn't forward a copy before the window takes the keyboard.
    let copy = "sleep 1; printf 'x11ğ' | xclip -selection clipboard -i; sleep 60";
    d.start(&["xterm", "-e", "sh", "-c", copy]);
    d.windows(1);
    d.start(&[
        "sh",
        "-c",
        &format!("wl-paste -n > {out}.tmp; mv {out}.tmp {out}"),
    ]);
    // `wl-paste` is a child of the shell; we didn't start it, so reading the clipboard is asked for.
    assert!(d.until(8.0, |s| s.prompt.is_open()), "soru cikmadi");
    d.run(0.2);
    d.shot("prompt-paste");
    let read = |p: &str| std::fs::read_to_string(p).unwrap_or_default();
    assert_eq!(read(&out), "");
    answer(&mut d.s, Answer::Once);
    d.until(8.0, |_| !read(&out).is_empty());
    assert_eq!(read(&out), "x11ğ");

    d.start(&["sh", "-c", "printf 'wayland ş' | wl-copy -f"]);
    d.run(2.0);
    let paste =
        format!("xclip -selection clipboard -o > {back}.tmp; mv {back}.tmp {back}; sleep 60");
    d.start(&["xterm", "-e", "sh", "-c", &paste]);
    d.until(8.0, |_| !read(&back).is_empty());
    assert_eq!(read(&back), "wayland ş");
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
#[ignore = "wine; the first start builds a temporary prefix"]
fn wine_dialog_opens() {
    let dir = std::env::temp_dir().join(format!("zp-wine-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let env = [
        ("WINEPREFIX", dir.to_str().unwrap()),
        // mono and gecko setup questions must not appear.
        ("WINEDLLOVERRIDES", "mscoree,mshtml="),
        ("WINEDEBUG", "-all"),
    ];
    let mut d = desk().with_x11();
    d.start_with(&["winecfg"], &env);
    let ok = d.until(150.0, |s| {
        let tops = s.toplevels();
        tops.iter().any(|t| t.title.contains("Wine conf"))
    });
    d.run(3.0);
    d.shot("winecfg");
    println!("{:?}", d.titles());
    assert!(ok, "winecfg did not open: {:?}", d.titles());
    let top = d.s.toplevels()[0].surface;
    let shell = d.s.shell.as_ref().unwrap();
    println!(
        "floating: {} place: {:?}",
        shell.is_floating(top),
        shell.position_of(top)
    );
    // the "Windows Version" dropdown is below the window.
    let (x, y) = shell.position_of(top).unwrap();
    let (w, h) = {
        let c = zeppelin::content::of(unsafe { &*top }).unwrap();
        c.size()
    };
    d.click(x + w * 0.75, y + h * 0.83, LEFT);
    d.shot("winecfg-list");
    println!("popup: {}", d.popups());
    let mut end = std::process::Command::new("wineserver");
    let _ = end.arg("-k").env("WINEPREFIX", &dir).status();
    let _ = std::fs::remove_dir_all(dir);
}

/// niri's own client and `valw` (which reads strictly with `niri-ipc`) can read our socket.
#[test]
#[ignore = "niri, valw, ghostty"]
fn niri_clients_read_our_socket() {
    let dir = std::env::temp_dir().join(format!("zp-niri-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let mut d = desk();
    d.start(&[
        "ghostty",
        "--gtk-single-instance=false",
        "-e",
        "sleep",
        "60",
    ]);
    d.windows(1);
    let line = "for r in version focused-output outputs windows focused-window workspaces \
        keyboard-layouts overview-state; do niri msg --json $r > $r 2>> err || echo $r >> bad; done; \
        timeout 1 niri msg --json event-stream > stream 2>> err; \
        niri msg action focus-workspace 2 2>> err || echo action >> bad; \
        valw doctor > doctor 2>&1; touch done";
    let line = format!("cd {}; {line}", dir.display());
    d.start(&["sh", "-c", &line]);
    let done = dir.join("done");
    assert!(d.until(20.0, |_| done.exists()));
    let read = |n: &str| std::fs::read_to_string(dir.join(n)).unwrap_or_default();
    println!("{}\n{}\n{}", read("doctor"), read("stream"), read("err"));
    assert_eq!(read("bad"), "", "{}", read("err"));
    assert!(read("windows").contains("ghostty"));
    assert!(read("doctor").contains("ok    niri 26.04 (Zeppelin"));
    assert!(read("stream").lines().count() >= 5);
    assert_eq!(d.s.shell.as_ref().unwrap().workspace(), 1);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
#[ignore = "wl-clipboard"]
fn clipboard_watcher_sees_copies() {
    let out = std::env::temp_dir().join(format!("zp-watch-{}", std::process::id()));
    let mut d = desk();
    let line = format!("exec wl-paste --watch sh -c 'cat >> {}'", out.display());
    d.start(&["sh", "-c", &line]);
    d.run(0.5);
    d.start(&["sh", "-c", "printf 'bir;' | wl-copy -f"]);
    let read = || std::fs::read_to_string(&out).unwrap_or_default();
    assert!(d.until(5.0, |_| read().contains("bir;")), "{}", read());
    let _ = std::fs::remove_file(&out);
}

/// the PPM's pixels; its size must be `SIZE`.
fn ppm(file: &std::path::Path) -> Vec<u8> {
    let data = std::fs::read(file).unwrap_or_default();
    let head = format!("P6\n{} {}\n255\n", SIZE.0, SIZE.1);
    assert!(
        data.starts_with(head.as_bytes()),
        "{:?}",
        &data[..data.len().min(20)]
    );
    data[head.len()..].to_vec()
}

/// the ratio of pixels that differ from the one on screen.
fn differ(d: &Desk, shot: &[u8]) -> f64 {
    let pairs = d.image.chunks(4).zip(shot.chunks(3));
    let bad = pairs.filter(|(a, b)| (0..3).any(|k| a[2 - k].abs_diff(b[k]) > 2));
    bad.count() as f64 / (SIZE.0 * SIZE.1) as f64
}

#[test]
#[ignore = "grim, ghostty"]
fn grim_takes_a_screenshot() {
    let dir = std::env::temp_dir().join(format!("zp-grim-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let mut d = desk();
    d.start(&[
        "ghostty",
        "--gtk-single-instance=false",
        "-e",
        "sleep",
        "60",
    ]);
    d.windows(1);
    // we started it: not asked.
    let out = dir.join("a.ppm");
    d.start(&["grim", "-t", "ppm", out.to_str().unwrap()]);
    assert!(d.until(5.0, |s| s.children.len() == 1 || out.exists()));
    d.run(0.5);
    assert!(!d.s.prompt.is_open());
    let bad = differ(&d, &ppm(&out));
    assert!(bad < 0.01, "{:.1}% of the pixels differ", bad * 100.0);
    // one window: its name is its number in the window list.
    let number = (1..100).find(|&n| d.s.shell.as_ref().unwrap().numbered(n).is_some());
    let one = dir.join("w.ppm");
    let number = number.unwrap().to_string();
    d.start(&["grim", "-T", &number, "-t", "ppm", one.to_str().unwrap()]);
    d.until(5.0, |_| {
        std::fs::metadata(&one).is_ok_and(|m| m.len() > 1000)
    });
    d.run(0.3);
    let head = std::fs::read(&one).unwrap();
    let head = String::from_utf8_lossy(&head[..15]).into_owned();
    assert!(head.contains(" 720\n"), "{head:?}");
    // started by someone else: asked; if permission is denied no file appears.
    let out = dir.join("b.ppm");
    let line = format!(
        "grim -t ppm {}; echo bitti > {}",
        out.display(),
        dir.join("son").display()
    );
    d.start(&["sh", "-c", &line]);
    assert!(d.until(5.0, |s| s.prompt.is_open()));
    d.run(0.2);
    d.shot("prompt-grim");
    answer(&mut d.s, Answer::Deny);
    assert!(d.until(5.0, |_| dir.join("son").exists()), "grim got stuck");
    assert!(!out.exists() || out.metadata().unwrap().len() == 0);
    let _ = std::fs::remove_dir_all(dir);
}

// ---- Noctalia ----

/// a directory for Noctalia running with a temporary copy of the user's settings and its own D-Bus.
/// it can't touch the running Noctalia, system services, the home directory or the session; it can't reach the network.
/// the system bus is off;
/// `loginctl`, `systemctl` and the like are scripts that only write down that they were called.
struct Room {
    dir: PathBuf,
}

impl Drop for Room {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn copy_dir(from: &std::path::Path, to: &std::path::Path) {
    let _ = std::process::Command::new("cp")
        .args(["-rL", "--no-preserve=mode"])
        .args([from, to])
        .status();
}

impl Room {
    fn new() -> Room {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("zp-noctalia-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        for d in [
            "config",
            "state/noctalia",
            "data",
            "cache",
            "home",
            "bin",
            "run",
        ] {
            std::fs::create_dir_all(dir.join(d)).unwrap();
        }
        let private = std::fs::Permissions::from_mode(0o700);
        std::fs::set_permissions(dir.join("run"), private).unwrap();
        let home = PathBuf::from(std::env::var_os("HOME").unwrap());
        for name in ["noctalia", "quickshell", "elars-theme", "valw"] {
            copy_dir(&home.join(".config").join(name), &dir.join("config"));
        }
        for name in ["settings.toml", "state.toml", "plugins"] {
            let from = home.join(".local/state/noctalia").join(name);
            copy_dir(&from, &dir.join("state/noctalia"));
        }
        let files = [
            "config/noctalia/config.toml",
            "config/noctalia/noctalia-full-config.toml",
            "state/noctalia/settings.toml",
        ];
        for file in files.map(|f| dir.join(f)) {
            let Ok(text) = std::fs::read_to_string(&file) else {
                continue;
            };
            let off = ["telemetry_enabled", "external_ip_enabled", "polkit_agent"];
            let quiet = off.iter().fold(text, |t, k| {
                t.replace(&format!("{k} = true"), &format!("{k} = false"))
            });
            std::fs::write(&file, quiet).unwrap();
        }
        let fake = "#!/bin/sh\necho \"$(basename $0) $*\" >> \"$ZP_ROOM/calls\"\n";
        let run = "while [ $# -gt 0 ] && [ \"$1\" != -- ]; do shift; done; shift; exec \"$@\"\n";
        for name in [
            "loginctl",
            "systemctl",
            "uwsm",
            "reboot",
            "shutdown",
            "poweroff",
        ] {
            // `uwsm check` must not count as a success.
            std::fs::write(dir.join("bin").join(name), format!("{fake}exit 1\n")).unwrap();
        }
        std::fs::write(dir.join("bin/systemd-run"), format!("{fake}{run}")).unwrap();
        for f in std::fs::read_dir(dir.join("bin")).unwrap() {
            let mode = std::fs::Permissions::from_mode(0o755);
            std::fs::set_permissions(f.unwrap().path(), mode).unwrap();
        }
        Room { dir }
    }

    fn env(&self) -> Vec<(String, String)> {
        let at = |n: &str| self.dir.join(n).to_str().unwrap().to_owned();
        let path = format!("{}:{}", at("bin"), std::env::var("PATH").unwrap());
        [
            ("ZP_ROOM", at("")),
            // theme templates write to the home directory; the network must not be reached either.
            ("HOME", at("home")),
            ("http_proxy", "http://127.0.0.1:9".into()),
            ("https_proxy", "http://127.0.0.1:9".into()),
            ("XDG_CONFIG_HOME", at("config")),
            ("XDG_STATE_HOME", at("state")),
            ("XDG_DATA_HOME", at("data")),
            ("XDG_CACHE_HOME", at("cache")),
            // one-per-user programs (valw) must not reach the open one of the user.
            ("XDG_RUNTIME_DIR", at("run")),
            ("DBUS_SYSTEM_BUS_ADDRESS", "unix:path=/nonexistent".into()),
            (
                "DBUS_SESSION_BUS_ADDRESS",
                format!("unix:path={}", at("bus")),
            ),
            ("PATH", path),
        ]
        .map(|(k, v)| (k.to_owned(), v))
        .to_vec()
    }

    fn read(&self, name: &str) -> String {
        std::fs::read_to_string(self.dir.join(name)).unwrap_or_default()
    }
}

impl Desk {
    fn start_in(&mut self, room: &Room, argv: &[&str]) {
        let name = self.s.session().socket;
        let real = PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR").unwrap()).join(&name);
        let _ = std::os::unix::fs::symlink(real, room.dir.join("run").join(&name));
        let env = room.env();
        let env: Vec<_> = env.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
        self.start_with(argv, &env);
    }

    /// a separate session bus that starts no services.
    fn bus(&mut self, room: &Room) {
        // no service directory: side services like the keyring and portals don't start by themselves.
        let conf = format!(
            "<busconfig><type>session</type><listen>unix:path={}</listen><auth>EXTERNAL</auth>\
             <policy context=\"default\"><allow send_destination=\"*\"/><allow receive_sender=\"*\"/>\
             <allow own=\"*\"/><allow user=\"*\"/></policy></busconfig>",
            room.dir.join("bus").display()
        );
        let file = room.dir.join("bus.conf");
        std::fs::write(&file, conf).unwrap();
        let conf = format!("--config-file={}", file.display());
        self.start_in(room, &["dbus-daemon", "--nofork", &conf]);
        self.run(0.5);
    }

    /// opens the separate bus and Noctalia, and waits until the wallpaper and bar are visible.
    fn noctalia(&mut self, room: &Room) {
        self.bus(room);
        let line = "exec noctalia > \"$ZP_ROOM/log\" 2>&1";
        self.start_in(room, &["sh", "-c", line]);
        let mapped = |s: &Server| {
            let all = s.shell.as_ref().unwrap().layers.iter();
            all.filter(|&&l| unsafe { (*l).mapped } != 0).count()
        };
        let ok = self.until(20.0, |s| mapped(s) >= 2);
        self.run(3.0);
        assert!(ok, "{}", room.read("log"));
    }

    fn msg(&mut self, room: &Room, args: &str) {
        let line = format!("noctalia msg {args} >> \"$ZP_ROOM/msg\" 2>&1");
        self.start_in(room, &["sh", "-c", &line]);
        self.run(1.5);
    }

    /// visible layers: name, place, keyboard.
    fn layers(&self) -> Vec<String> {
        let scene = self.s.shell.as_ref().unwrap().scene();
        let keys = self.s.seat.as_ref().unwrap().keyboard_focus();
        let all = scene.iter().filter_map(|p| match p.what {
            What::Layer(s) => Some((s, p.rect)),
            _ => None,
        });
        all.map(|(s, r)| {
            let name = self.s.shell.as_ref().unwrap().layer_name(s);
            let focused = if keys == Some(s) { " [klavye]" } else { "" };
            format!("{name} {r:?}{focused}")
        })
        .collect()
    }
}

impl Desk {
    /// the visible layer whose name starts with `name`; its place if there is one.
    fn layer(&self, name: &str) -> Option<[f64; 4]> {
        let shell = self.s.shell.as_ref().unwrap();
        let scene = shell.scene();
        let mine = |w: What| matches!(w, What::Layer(s) if shell.layer_name(s).starts_with(name));
        scene.iter().rfind(|p| mine(p.what)).map(|p| p.rect)
    }

    fn windows_open(&self) -> usize {
        self.s.toplevels().len()
    }

    fn workspace(&self) -> usize {
        self.s.shell.as_ref().unwrap().workspace()
    }
}

const PANEL: &str = "noctalia-panel";
const KEY_ESC: u32 = 1;

fn ghostty(d: &mut Desk, room: &Room) {
    let n = d.windows_open() + 1;
    let argv = [
        "ghostty",
        "--gtk-single-instance=false",
        "-e",
        "sleep",
        "90",
    ];
    d.start_in(room, &argv);
    d.windows(n);
}

#[test]
#[ignore = "noctalia, dbus, ghostty"]
fn noctalia_runs_here() {
    let room = Room::new();
    let mut d = desk();
    d.noctalia(&room);
    d.msg(&room, "panel-close"); // first-run wizard
    assert_eq!(d.layer("noctalia-bar"), Some([0.0, 0.0, 1280.0, 34.0]));
    assert_eq!(
        d.layer("noctalia-wallpaper"),
        Some([0.0, 0.0, 1280.0, 720.0])
    );
    ghostty(&mut d, &room);
    let top = d.s.toplevels()[0].surface;
    let shell = d.s.shell.as_ref().unwrap();
    assert_eq!(shell.position_of(top), Some((0.0, 34.0)), "bar reserves room");
    d.shot("noctalia-window");

    // launcher: what is typed is searched, Enter opens the program with us.
    d.msg(&room, "panel-toggle launcher");
    assert!(d.layer("noctalia-panel ").is_some() || d.layer(PANEL).is_some());
    d.type_keys(&[34, 35, 24, 31, 20]); // ghost
    d.run(1.0);
    d.shot("noctalia-launcher");
    d.type_keys(&[KEY_ENTER]);
    assert!(
        d.until(10.0, |s| s.toplevels().len() == 2),
        "{}\n{}",
        room.read("log"),
        room.read("calls")
    );
    d.run(1.0);
    assert_eq!(d.layer(PANEL), None, "launcher closed");
    // Esc closes, the keyboard returns to the window.
    d.msg(&room, "panel-toggle launcher");
    d.type_keys(&[KEY_ESC]);
    d.run(1.0);
    assert_eq!(d.layer(PANEL), None);
    let focus = d.s.seat.as_ref().unwrap().keyboard_focus();
    assert_eq!(focus, d.s.shell.as_ref().unwrap().active_window());

    for (panel, name) in [
        ("control-center", "noctalia-control"),
        ("clipboard", "noctalia-clipboard"),
        ("session", "noctalia-session"),
    ] {
        d.msg(&room, &format!("panel-toggle {panel}"));
        d.shot(name);
        assert!(d.layer(PANEL).is_some(), "{panel}: {}", room.read("msg"));
        d.msg(&room, "panel-close");
        assert_eq!(d.layer(PANEL), None, "{panel}");
    }
    d.msg(&room, "notification-show Zeppelin 'bildirim: ığüşöç'");
    d.shot("noctalia-toast");
    assert!(
        d.layer("noctalia-notification").is_some(),
        "{:#?}",
        d.layers()
    );

    // from the bar to a workspace: `ext_workspace`.
    d.msg(&room, "workspace-switch next");
    assert_eq!(d.workspace(), 1, "{}", room.read("msg"));
    d.click(22.0, 17.0, LEFT); // bardaki "1"
    d.shot("noctalia-spaces");
    assert_eq!(d.workspace(), 0);
    assert_eq!(d.gpu.validation_errors(), 0);
}

/// the user's layout: HDMI on top. each screen has its bar and wallpaper; when the cable is pulled out
/// and plugged back in, Noctalia adjusts.
#[test]
#[ignore = "noctalia, dbus, ghostty"]
fn noctalia_on_two_outputs() {
    const HDMI: (&str, u32, u32) = ("HDMI-A-1", 1920, 1080);
    const LVDS: (&str, u32, u32) = ("LVDS-1", 1366, 768);
    let room = Room::new();
    let mut d = desk();
    let mut config = Config::default();
    let place = |name: &str, position| OutputConfig {
        name: name.into(),
        position: Some(position),
        ..OutputConfig::default()
    };
    config.outputs = vec![place("HDMI-A-1", (-277, -1080)), place("LVDS-1", (0, 0))];
    d.s.configure(&config, MainMod::Alt);
    d.plug(&[HDMI, LVDS]);
    d.noctalia(&room);
    d.msg(&room, "panel-close");
    // until bars and wallpapers are drawn: Noctalia's first draw can take seconds on a loaded machine.
    let bars_up = |s: &Server| {
        let shell = s.shell.as_ref().unwrap();
        let seen = |name: &str| {
            let is = |w: What| matches!(w, What::Layer(l) if shell.layer_name(l).contains(name));
            shell.scene().iter().filter(|p| is(p.what)).count()
        };
        seen("-bar") == 2 && seen("-wallpaper") == 2
    };
    let begin = Instant::now();
    d.until(15.0, bars_up);
    println!("barlar {:.1} sn sonra", begin.elapsed().as_secs_f64());
    d.run(1.0);
    let bars = |d: &Desk, name: &str| -> Vec<[f64; 4]> {
        let shell = d.s.shell.as_ref().unwrap();
        let scene = shell.scene();
        let mine = |w: What| matches!(w, What::Layer(s) if shell.layer_name(s).starts_with(name));
        scene
            .iter()
            .filter(|p| mine(p.what))
            .map(|p| p.rect)
            .collect()
    };
    // in the user's Noctalia setting HDMI-A-1's bar is at the bottom: the screen name was read correctly.
    let bottom = [-277.0, -40.0, 1920.0];
    let (top, low) = ([-277.0, -1080.0, 1920.0], [0.0, 0.0, 1366.0]);
    let sizes = |all: Vec<[f64; 4]>| all.iter().map(|r| [r[0], r[1], r[2]]).collect::<Vec<_>>();
    assert_eq!(
        sizes(bars(&d, "noctalia-bar")),
        [bottom, low],
        "{}",
        room.read("log")
    );
    assert_eq!(sizes(bars(&d, "noctalia-wallpaper")), [top, low]);

    // the launcher opens on the screen with the mouse, and so does the program.
    d.s.with_seat(|seat, s| seat.motion(s, 500.0, -500.0, 1));
    d.msg(&room, "panel-toggle launcher");
    d.run(0.5);
    let layers = d.layers();
    let panel = layers.iter().find(|l| l.contains("[klavye]"));
    let panel = panel.expect("launcher opened");
    assert!(panel.contains("noctalia-panel [417.0, -"), "{layers:#?}");
    d.type_keys(&[KEY_ESC]);
    ghostty(&mut d, &room);
    let window = d.s.toplevels()[0].surface;
    let at = d.s.shell.as_ref().unwrap().position_of(window).unwrap();
    assert!((-1080.0..0.0).contains(&at.1), "{at:?}");
    for (info, _, image) in &d.outputs {
        let dir = std::env::var_os("ZP_SHOTS").map_or_else(std::env::temp_dir, PathBuf::from);
        let (w, h) = (info.mode.width, info.mode.height);
        let mut out = format!("P6 {w} {h} 255\n").into_bytes();
        out.extend(image.chunks(4).flat_map(|p| [p[2], p[1], p[0]]));
        std::fs::write(dir.join(format!("two-{}.ppm", info.name)), out).unwrap();
    }

    d.plug(&[LVDS]);
    d.run(2.0);
    assert_eq!(sizes(bars(&d, "noctalia-bar")), [low]);
    assert!(d.s.toplevels().len() == 1, "window is alive");
    d.plug(&[HDMI, LVDS]);
    d.run(3.0);
    assert_eq!(
        sizes(bars(&d, "noctalia-bar")),
        [bottom, low],
        "{}",
        room.read("log")
    );
    let at = d.s.shell.as_ref().unwrap().position_of(window).unwrap();
    assert!(at.1 < 0.0, "window returned to its screen: {at:?}");
    assert_eq!(d.gpu.validation_errors(), 0);
}

/// window switcher previews are taken with `ext_image_copy_capture`; Noctalia is not asked.
#[test]
#[ignore = "noctalia, dbus, ghostty"]
fn noctalia_window_previews() {
    let room = Room::new();
    let mut d = desk();
    d.noctalia(&room);
    d.msg(&room, "panel-close");
    ghostty(&mut d, &room);
    ghostty(&mut d, &room);
    d.msg(&room, "window-switcher");
    d.run(1.5);
    d.shot("noctalia-switcher");
    assert!(!d.s.prompt.is_open());
    println!("{:#?}\n{}", d.layers(), room.read("msg"));
    let served = d.captures;
    assert!(served >= 2, "preview not requested: {served}");
}

/// "Log out" only closes Zeppelin; no command that touches the user's session runs.
#[test]
#[ignore = "noctalia, dbus"]
fn noctalia_logout_only_quits_us() {
    let room = Room::new();
    let mut d = desk();
    d.noctalia(&room);
    // first safety: the fakes are really used and the socket is ours?
    d.start_in(
        &room,
        &[
            "sh",
            "-c",
            "command -v loginctl systemctl uwsm > \"$ZP_ROOM/which\"",
        ],
    );
    d.run(0.5);
    let which = room.read("which");
    assert_eq!(which.lines().count(), 3);
    assert!(
        which
            .lines()
            .all(|l| l.starts_with(room.dir.to_str().unwrap())),
        "{which}"
    );
    let ours = d.s.session().ipc.unwrap();
    let sockets = d.pids.iter().filter_map(|pid| {
        let env = std::fs::read(format!("/proc/{pid}/environ")).ok()?;
        let mut all = env.split(|&b| b == 0);
        let v = all.find_map(|v| v.strip_prefix(b"NIRI_SOCKET="))?;
        Some(String::from_utf8_lossy(v).into_owned())
    });
    let sockets: Vec<_> = sockets.collect();
    assert!(!sockets.is_empty());
    assert!(sockets.iter().all(|s| s.as_str() == ours), "{sockets:?}");

    assert_eq!(d.s.core.quit, 0);
    d.msg(&room, "session logout");
    let quit = d.until(5.0, |s| s.core.quit != 0);
    assert!(quit, "{}\n{}", room.read("msg"), room.read("log"));
    let calls = room.read("calls");
    let bad = |l: &&str| !l.starts_with("uwsm check") && !l.starts_with("systemd-run");
    let bad: Vec<_> = calls.lines().filter(bad).collect();
    assert_eq!(bad, [""; 0]);
}

/// when Noctalia dies the space comes back, and when it opens again it is taken again.
#[test]
#[ignore = "noctalia, dbus, ghostty"]
fn noctalia_restart() {
    let room = Room::new();
    let mut d = desk();
    d.noctalia(&room);
    d.msg(&room, "panel-toggle launcher"); // the keyboard dies with it
    ghostty(&mut d, &room);
    let at = |d: &Desk| {
        let shell = d.s.shell.as_ref().unwrap();
        shell.position_of(d.s.toplevels()[0].surface).unwrap()
    };
    assert_eq!(at(&d), (0.0, 34.0));
    let pid = d.pids[1];
    unsafe { libc::kill(-pid, libc::SIGKILL) };
    d.run(1.0);
    assert_eq!(at(&d), (0.0, 0.0));
    let shell = d.s.shell.as_ref().unwrap();
    assert!(shell.layers.is_empty());
    let focus = d.s.seat.as_ref().unwrap().keyboard_focus();
    assert_eq!(focus, shell.active_window());
    d.start_in(
        &room,
        &["sh", "-c", "exec noctalia > \"$ZP_ROOM/log\" 2>&1"],
    );
    d.run(6.0);
    assert_eq!(at(&d), (0.0, 34.0));
}

/// the user's quickshell panel and `valw` work unchanged.
#[test]
#[ignore = "noctalia, quickshell, valw, dbus"]
fn nier_and_valw_run_here() {
    let room = Room::new();
    let mut d = desk();
    d.noctalia(&room);
    d.msg(&room, "panel-close");
    d.start_in(
        &room,
        &[
            "sh",
            "-c",
            "exec valw backdrop > \"$ZP_ROOM/backdrop\" 2>&1",
        ],
    );
    d.start_in(
        &room,
        &["sh", "-c", "exec qs -c nier > \"$ZP_ROOM/nier\" 2>&1"],
    );
    d.run(4.0);
    println!("{:#?}", d.layers());
    d.shot("valw-backdrop"); // the wallpaper must not be covered
    let call = |d: &mut Desk, line: &str| {
        d.start_in(
            &room,
            &["sh", "-c", &format!("{line} >> \"$ZP_ROOM/call\" 2>&1")],
        );
        d.run(2.5);
    };
    call(&mut d, "qs -c nier ipc call player toggle");
    let player = d.layer("nier-player");
    d.shot("nier-player");
    call(&mut d, "qs -c nier ipc call player toggle");
    call(&mut d, "qs -c nier ipc call wallpaper toggle");
    let wallpaper = d.layer("nier-wallpaper");
    d.shot("nier-wallpaper");
    d.type_keys(&[KEY_ESC]); // no open window: keys still go to the layer
    d.run(1.5);
    println!("{:#?}", d.layers());
    d.shot("nier-after");
    for f in ["backdrop", "nier", "call"] {
        println!("== {f}\n{}", room.read(f));
    }
    assert!(player.is_some() && wallpaper.is_some());
    assert_eq!(d.layer("nier-wallpaper"), None, "Esc closes");
}

/// inside niri, `spawn-at-startup` runs only if asked.
#[test]
#[ignore = "hasvk"]
fn startup_is_opt_in_when_nested() {
    let dir = std::env::temp_dir().join(format!("zp-startup-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let (config, mark) = (dir.join("config.kdl"), dir.join("acildi"));
    let line = format!("spawn-at-startup \"touch\" \"{}\"\n", mark.display());
    std::fs::write(&config, line).unwrap();
    let config = config.to_str().unwrap();
    for (args, want) in [(&[][..], false), (&["--startup"][..], true)] {
        let mut d = desk();
        let zeppelin = env!("CARGO_BIN_EXE_zeppelin");
        d.start(&[&[zeppelin, "--config", config], args].concat());
        d.windows(1);
        assert_eq!(mark.exists(), want, "{args:?}");
    }
    let _ = std::fs::remove_dir_all(dir);
}

/// right-clicking the tray icon opens its menu: both the one on the bar and the one in the drawer.
#[test]
#[ignore = "noctalia, dbus"]
fn tray_menus_open() {
    let room = Room::new();
    let mut d = desk();
    d.noctalia(&room);
    d.msg(&room, "panel-close");
    let script = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/tray.py");
    // in the user's setting "Discord" is pinned on the bar, the others stay in the drawer.
    for name in ["Discord", "zp-deneme"] {
        let line = format!("exec python3 {script} {name} > \"$ZP_ROOM/{name}\" 2>&1");
        d.start_in(&room, &["sh", "-c", &line]);
        d.run(2.0);
    }
    d.click(1125.0, 17.0, RIGHT);
    d.run(0.5);
    d.shot("tray-menu");
    assert!(d.popups() >= 1, "bardaki simgenin menusu acilmadi");
    assert!(!room.read("tray").contains("closed"), "menu hemen kapandi");
    d.type_keys(&[KEY_ESC]);
    d.run(0.5);
    assert!(room.read("tray").contains("closed 0"), "Esc kapatir");

    let _ = std::fs::remove_file(room.dir.join("tray"));
    d.click(1097.0, 17.0, LEFT); // the drawer's arrow
    d.run(1.0);
    d.click(1097.0, 57.0, RIGHT);
    d.run(0.5);
    d.shot("tray-drawer-menu");
    assert!(!room.read("tray").contains("closed"), "menu hemen kapandi");
    d.click(1100.0, 157.0, LEFT); // "Alt"
    d.shot("tray-submenu");
    assert!(room.read("tray").contains("opened 2"), "alt menu");
    d.click(1020.0, 187.0, LEFT); // "Quit"
    let picked = room.read("tray");
    assert!(picked.contains("clicked 3"), "{picked}");
    assert_eq!(d.gpu.validation_errors(), 0);
}

/// the desktop with portals running on a separate bus; `n` windows open.
fn desk_with_portal(n: usize) -> (Room, Desk) {
    let real = PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR").unwrap());
    let root = env!("CARGO_MANIFEST_DIR");
    let room = Room::new();
    let _ = std::os::unix::fs::symlink(real.join("pipewire-0"), room.dir.join("run/pipewire-0"));
    let config = room.dir.join("config");
    copy_dir(
        &PathBuf::from(format!("{root}/data/portal/xdg-desktop-portal-wlr")),
        &config,
    );
    std::fs::create_dir_all(config.join("xdg-desktop-portal")).unwrap();
    let from = format!("{root}/data/portal/zeppelin-portals.conf");
    std::fs::copy(
        from,
        config.join("xdg-desktop-portal/zeppelin-portals.conf"),
    )
    .unwrap();
    // the picker command: `zeppelin pick`.
    let zeppelin = env!("CARGO_BIN_EXE_zeppelin");
    std::os::unix::fs::symlink(zeppelin, room.dir.join("bin/zeppelin")).unwrap();

    let mut d = desk();
    d.bus(&room);
    for _ in 0..n {
        ghostty(&mut d, &room);
    }
    // we must not count as having started the portal: its trust has to come from the picker.
    let line = "mkdir -p $XDG_DATA_HOME/xdg-desktop-portal
         ln -s $ZP_PORTAL_WLR/share/xdg-desktop-portal/portals $XDG_DATA_HOME/xdg-desktop-portal/
         (XDPW_PERSIST_MODE=transient $ZP_PORTAL_WLR/libexec/xdg-desktop-portal-wlr -l TRACE; echo CIKIS $?) > $ZP_ROOM/xdpw 2>&1 &
         sleep 1; $ZP_PORTAL -v > $ZP_ROOM/portal 2>&1 & wait";
    d.start_in(&room, &["sh", "-c", line]);
    d.run(3.0);
    (room, d)
}

/// portal, PipeWire and the picker end to end: first the screen, then a single window is shared.
#[test]
#[ignore = "xdg-desktop-portal, PipeWire, gstreamer, ghostty"]
fn portal_shares_screen_and_window() {
    let root = env!("CARGO_MANIFEST_DIR");
    for (window, share) in [(false, "Monitor"), (true, "Window")] {
        let (room, mut d) = desk_with_portal(2);
        let line = format!("exec python3 {root}/tests/data/cast.py 1000 > $ZP_ROOM/py 2>&1");
        d.start_in(&room, &["sh", "-c", &line]);
        let logs = || {
            let of = |n: &str| format!("== {n}\n{}", room.read(n));
            ["cast", "py", "gst", "portal", "xdpw"].map(of).join("\n")
        };
        assert!(d.until(15.0, |s| s.picker.is_open()), "{}", logs());
        d.run(0.6);
        d.shot(&format!("share-{share}"));
        if window {
            d.type_keys(&[15]); // the other tab: the most recent window
        }
        d.type_keys(&[KEY_ENTER]);
        // the portal opened the right source and took our frames. gst-launch pauses and resumes the stream
        // while starting; a race between the portal and PipeWire means frames sometimes don't reach it.
        // what reaches the receiver is checked by `chromium_shares_the_screen` as a continuous stream.
        let (w, h) = if window { (637, 720) } else { SIZE };
        let size = format!("size: ({w}, {h})");
        let ready = || room.read("xdpw").matches("ext: ready event").count();
        // the stream sends a frame only when something changes: ghostty's cursor blinks.
        let done = || ready() >= 3 && room.read("xdpw").contains(&size);
        assert!(d.until(20.0, |_| done()), "{}", logs());
        assert!(!d.s.prompt.is_open(), "the portal is not asked separately");
        drop(d);
    }
}

/// `valw`'s screen, window and region modes. adapted version: `$ZP_VALW`.
#[test]
#[ignore = "ZP_VALW, dbus, ghostty"]
fn valw_captures() {
    let Ok(valw) = std::env::var("ZP_VALW") else {
        println!("ZP_VALW not set, skipped");
        return;
    };
    let room = Room::new();
    let mut d = desk();
    d.bus(&room);
    ghostty(&mut d, &room);
    ghostty(&mut d, &room);
    let size = |name: &str| {
        let data = std::fs::read(room.dir.join(name)).ok()?;
        let at = |i: usize| Some(u32::from_be_bytes(data.get(i..i + 4)?.try_into().ok()?));
        Some((at(16)?, at(20)?))
    };
    let run = |d: &mut Desk, args: &str| {
        let line = format!("exec {valw} {args} > $ZP_ROOM/valw 2>&1");
        d.start_in(&room, &["sh", "-c", &line]);
    };
    run(&mut d, "screen --output $ZP_ROOM/ekran.png --no-preview");
    d.until(8.0, |_| size("ekran.png").is_some());
    assert_eq!(size("ekran.png"), Some(SIZE), "{}", room.read("valw"));
    d.run(1.0);
    // our picker asks for the window.
    run(
        &mut d,
        "window --pick --output $ZP_ROOM/pencere.png --no-preview",
    );
    assert!(
        d.until(8.0, |s| s.picker.is_open()),
        "{}",
        room.read("valw")
    );
    d.run(0.6);
    d.type_keys(&[KEY_ENTER]);
    d.until(8.0, |_| size("pencere.png").is_some());
    let (w, h) = size("pencere.png").unwrap_or_else(|| panic!("{}", room.read("valw")));
    assert!(w >= 637 && h >= 720, "{w}x{h}");
    d.run(1.0);
    run(&mut d, "region");
    d.run(2.0);
    d.shot("valw-region");
    let open = |d: &Desk| d.layer("valw").is_some();
    assert!(open(&d), "{:?}\n{}", d.layers(), room.read("valw"));
    d.type_keys(&[KEY_ESC]);
    d.run(1.0);
    assert!(!open(&d), "region selection did not close");
    assert!(!d.s.prompt.is_open());
}

/// the engine Discord uses too (Chromium): the page shares the screen and writes the incoming frames to its title.
/// the stream must flow without stopping.
#[test]
#[ignore = "helium, xdg-desktop-portal, PipeWire"]
fn chromium_shares_the_screen() {
    let (room, mut d) = desk_with_portal(0);
    let page = "<body style='background:#345'><script>
        let n = 0;
        document.title = 'hazir';
        document.onclick = async () => {
          try {
            const s = await navigator.mediaDevices.getDisplayMedia({video: {frameRate: 60}});
            const v = document.createElement('video');
            v.srcObject = s; v.muted = true; v.style.width = '300px';
            document.body.append(v); await v.play();
            const count = () => { document.title = 'kare ' + ++n; v.requestVideoFrameCallback(count); };
            v.requestVideoFrameCallback(count);
          } catch (e) { document.title = 'hata ' + e; }
        };
        let x = 0;
        setInterval(() => document.body.style.background = `rgb(${x = (x + 3) % 200},60,90)`, 16);
        </script>";
    let file = room.dir.join("sayfa.html");
    std::fs::write(&file, page).unwrap();
    let line = format!(
        "exec helium --no-first-run --ozone-platform=wayland --enable-features=WebRTCPipeWireCapturer \
         --app=file://{} > $ZP_ROOM/helium 2>&1",
        file.display()
    );
    d.start_in(&room, &["sh", "-c", &line]);
    let title = |s: &Server| {
        let all = s.toplevels();
        let all: Vec<_> = all.iter().map(|t| t.title.as_str()).collect();
        all.join(" | ")
    };
    assert!(
        d.until(40.0, |s| title(s).contains("hazir")),
        "{}",
        room.read("helium")
    );
    d.run(1.0);
    d.click(300.0, 500.0, LEFT);
    let logs = || {
        let of = |n: &str| format!("== {n}\n{}", room.read(n));
        ["helium", "portal", "xdpw"].map(of).join("\n")
    };
    // first the browser's own window appears; the "Entire Screen" tab calls the portal.
    d.run(1.5);
    d.click(490.0, 100.0, LEFT);
    d.run(1.0);
    d.shot("chromium-click");
    assert!(
        d.until(15.0, |s| s.picker.is_open()),
        "{}\n{}",
        title(&d.s),
        logs()
    );
    d.run(0.6);
    d.type_keys(&[KEY_ENTER]);
    d.run(2.0);
    d.click(558.0, 539.0, LEFT); // the browser's "Share" button
    let frames = |s: &Server| -> u32 {
        let t = title(s);
        let n = t.split("kare ").nth(1).and_then(|n| n.split(' ').next());
        n.and_then(|n| n.parse().ok()).unwrap_or(0)
    };
    assert!(
        d.until(20.0, |s| frames(s) > 10),
        "{}\n{}",
        title(&d.s),
        logs()
    );
    let before = frames(&d.s);
    d.run(5.0);
    let got = frames(&d.s) - before;
    d.shot("chromium-share");
    println!("5 saniyede {got} kare");
    assert!(
        got > 100,
        "stream stalled: {got} frames in 5 seconds\n{}",
        logs()
    );
    assert!(!d.s.prompt.is_open());
}

const LVDS: (&str, u32, u32) = ("LVDS-1", 1366, 768);
const HDMI: (&str, u32, u32) = ("HDMI-A-1", 1920, 1080);

/// writes the screen images so they can be looked at.
fn shots(d: &Desk, name: &str) {
    let dir = std::env::var_os("ZP_SHOTS").map_or_else(std::env::temp_dir, PathBuf::from);
    for (info, _, image) in &d.outputs {
        let mut out = format!("P6 {} {} 255\n", info.mode.width, info.mode.height).into_bytes();
        out.extend(image.chunks(4).flat_map(|p| [p[2], p[1], p[0]]));
        std::fs::write(dir.join(format!("{name}-{}.ppm", info.name)), out).unwrap();
    }
}

/// Noctalia's own lock screen opens on both screens, keys go to it; the lock holds even if Noctalia dies.
/// no password is typed: it would count as a wrong login on the real account.
#[test]
#[ignore = "noctalia, dbus, ghostty"]
fn noctalia_locks_the_screen() {
    let room = Room::new();
    let mut d = desk();
    d.plug(&[LVDS, HDMI]);
    d.noctalia(&room);
    d.msg(&room, "panel-close");
    ghostty(&mut d, &room);
    let window = d.s.toplevels()[0].surface;
    d.msg(&room, "session lock");
    let said = |room: &Room| room.read("log").contains("session is locked");
    for _ in 0..20 {
        if said(&room) {
            break;
        }
        d.run(0.5);
    }
    assert!(said(&room), "{}{}", room.read("msg"), room.read("log"));
    assert!(d.s.lock.is_locked());
    d.run(2.0);
    shots(&d, "noctalia-lock");
    let focus = d.s.seat.as_ref().unwrap().keyboard_focus();
    assert!(focus.is_some_and(|f| f != window), "the lock must take the keyboard");
    assert_eq!(d.gpu.validation_errors(), 0);

    unsafe { libc::kill(-d.pids[1], libc::SIGKILL) };
    d.run(1.0);
    assert!(d.s.lock.is_abandoned());
    assert_eq!(d.s.seat.as_ref().unwrap().keyboard_focus(), None);
    shots(&d, "noctalia-lock-dead");
}

/// the user's "lock on idle" setting; only its time is shortened.
#[test]
#[ignore = "noctalia, dbus"]
fn noctalia_locks_when_idle() {
    let room = Room::new();
    let mut changed = 0;
    for file in [
        "config/noctalia/config.toml",
        "config/noctalia/noctalia-full-config.toml",
        "state/noctalia/settings.toml",
    ] {
        let text = room.read(file);
        changed += text.matches("timeout = 600").count();
        let text = text.replace("timeout = 600", "timeout = 8");
        std::fs::write(room.dir.join(file), text).unwrap();
    }
    assert!(changed > 0, "no lock time in the setting");
    let mut d = desk();
    d.plug(&[LVDS]);
    d.noctalia(&room);
    assert!(!d.s.lock.is_locked());
    assert!(
        d.until(20.0, |s| s.lock.is_locked()),
        "{}",
        room.read("log")
    );
}

/// the editor that opens when clicking `valw`'s thumbnail: `noctalia msg annotate FILE`.
#[test]
#[ignore = "noctalia, dbus, ghostty, grim"]
fn noctalia_annotates_a_file() {
    let room = Room::new();
    let mut d = desk();
    d.plug(&[LVDS, HDMI]);
    d.noctalia(&room);
    d.msg(&room, "panel-close");
    ghostty(&mut d, &room);
    let png = room.dir.join("a b.png");
    d.start_in(&room, &["grim", "-g", "0,0 640x360", png.to_str().unwrap()]);
    d.run(1.5);
    assert!(png.exists());
    d.msg(&room, "annotate \"$ZP_ROOM/a b.png\"");
    d.run(2.0);
    shots(&d, "noctalia-annotate");
    let open = d.layers();
    let editor = open.iter().find(|l| l.starts_with("noctalia-annotate"));
    assert!(editor.is_some_and(|l| l.contains("[klavye]")), "{open:#?}");
}

/// the map and trail above real windows, the bar and the wallpaper.
#[test]
#[ignore = "noctalia, dbus, ghostty"]
fn map_over_real_windows() {
    let room = Room::new();
    let mut d = desk();
    d.plug(&[HDMI, LVDS]);
    d.noctalia(&room);
    d.msg(&room, "panel-close");
    let move_to = |d: &mut Desk, x: f64, y: f64| {
        d.s.with_seat(|seat, s| seat.motion(s, x, y, 1));
        d.run(0.1);
    };
    move_to(&mut d, 500.0, 500.0);
    let text = "seq 200 | xargs -n 12 echo; sleep 90";
    let open = |d: &mut Desk| {
        let n = d.windows_open() + 1;
        let argv = [
            "ghostty",
            "--gtk-single-instance=false",
            "-e",
            "sh",
            "-c",
            text,
        ];
        d.start_in(&room, &argv);
        d.windows(n);
    };
    open(&mut d);
    open(&mut d);
    d.s.act(&Action::FocusWorkspaceDown);
    open(&mut d);
    move_to(&mut d, 2500.0, 400.0);
    open(&mut d);
    d.s.act(&Action::ToggleOverview);
    d.run(1.5);
    assert!(d.s.shell.as_ref().unwrap().is_map_open());
    shots(&d, "map");
    let begin = Instant::now();
    let mut frames = 0;
    while begin.elapsed().as_secs_f64() < 1.0 {
        d.draw_all();
        frames += 1;
    }
    println!("harita: {frames} kare/s, iki ekran, beklemeden");
    d.type_keys(&[KEY_ESC]);
    d.run(1.0);
    assert!(!d.s.shell.as_ref().unwrap().is_map_open());
    d.key(56, true);
    d.s.act(&Action::SwitchWindow { back: false });
    d.run(1.0);
    shots(&d, "trail");
    d.key(56, false);
    d.run(1.0);
    assert!(!d.s.shell.as_ref().unwrap().is_map_open());
    assert_eq!(d.gpu.validation_errors(), 0);
}

/// a full-screen game in Xwayland switches to a layout the card can scan and is shown directly;
/// it does not stay in front of Noctalia's layers.
#[test]
#[ignore = "noctalia, dbus, xwayland-satellite, glxgears"]
fn fullscreen_x11_game_can_be_shown_directly() {
    use zeppelin::dmabuf::{XRGB8888, modifier_of};
    const X_TILED: u64 = 0x100_0000_0000_0001;
    let room = Room::new();
    let mut d = desk();
    d.plug(&[LVDS]);
    d.noctalia(&room);
    d.msg(&room, "panel-close");
    let mut d = d.with_x11();
    d.start(&["glxgears"]);
    assert!(d.until(20.0, |s| s.toplevels().len() == 1));
    d.run(1.0);
    let id = d.s.shell.as_ref().unwrap().outputs()[0].id;
    d.s.with_seat(|seat, _| seat.cursor = zeppelin::seat::Cursor::Hidden);
    d.s.act(&Action::FullscreenWindow);
    let look = |d: &mut Desk| {
        let gpu = d.gpu.clone();
        let found = compose::direct(&mut d.s, &gpu, id);
        let modifier = found.and_then(|f| modifier_of(unsafe { &*f.buffer }));
        (found.map(|f| (f.src, f.dst)), modifier)
    };
    d.run(1.5);
    println!("duyuru yokken: {:x?}", look(&mut d));
    println!("{:#?}", d.layers());
    d.s.scanout = vec![(id, vec![(XRGB8888, 0), (XRGB8888, X_TILED)])];
    d.run(1.5);
    let after = look(&mut d);
    println!("duyurunca: {after:x?}");
    assert!([Some(0), Some(X_TILED)].contains(&after.1), "{after:?}");
}
