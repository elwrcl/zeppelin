//! shortcuts, repeats, starting programs and the cursor.

mod common;

use common::*;
use std::time::{Duration, Instant};
use zeppelin::binds::{Binds, MainMod};
use zeppelin::compose;
use zeppelin::config::{Action, Config, Trigger};
use zeppelin::seat::{Scroll, Seat};
use zeppelin::server::Server;
use zeppelin::shell::Shell;
use zeppelin::vk::{Gpu, GpuKind};

const SIZE: (u32, u32) = (640, 360);
const KEY_Q: u32 = 16;
const KEY_LEFTALT: u32 = 56;
const KEY_DOWN: u32 = 108;
const KEY_X: u32 = 45;

fn desk(text: &str, main: MainMod) -> (Box<Server>, Vec<String>) {
    let (config, w) = Config::parse(text).unwrap();
    assert_eq!(w, [""; 0]);
    let mut s = Server::new().unwrap();
    s.shell = Some(Box::new(Shell::new(&config, 0)));
    s.seat = Some(Box::new(Seat::new(&config.input).unwrap()));
    s.binds = Some(Binds::new(&mut s).unwrap());
    let warnings = s.configure(&config, main);
    s.step(0, SIZE);
    (s, warnings)
}

fn wait_for(path: &std::path::Path) -> String {
    let start = Instant::now();
    loop {
        match std::fs::read_to_string(path) {
            Ok(t) if t.ends_with('\n') => return t,
            _ if start.elapsed() > Duration::from_secs(5) => panic!("{path:?} was not written"),
            _ => std::thread::sleep(Duration::from_millis(10)),
        }
    }
}

fn temp(name: &str) -> std::path::PathBuf {
    let p = std::env::temp_dir().join(format!("zp-bind-{name}-{}", std::process::id()));
    let _ = std::fs::remove_file(&p);
    p
}

#[test]
fn every_bind_in_users_config_resolves() {
    let (config, _) = Config::parse(include_str!("data/niri-config.kdl")).unwrap();
    let mut s = Server::new().unwrap();
    s.shell = Some(Box::new(Shell::new(&config, 0)));
    s.seat = Some(Box::new(Seat::new(&config.input).unwrap()));
    s.binds = Some(Binds::new(&mut s).unwrap());
    // opened from Ly: Mod = Super; no key collides.
    assert_eq!(s.configure(&config, MainMod::Super), [""; 0]);
    let keys = config
        .binds
        .iter()
        .filter(|b| matches!(b.trigger, Trigger::Key(_)))
        .count();
    // the last ones are those not in the config: the indicator and the trail (forward, back).
    assert_eq!(s.seat.as_ref().unwrap().binds.len(), keys + 3);
    // inside, Mod = Alt: two shortcuts collide with others; the plain one typed wins.
    let w = s.configure(&config, MainMod::Alt);
    assert_eq!(
        w,
        ["Z", "Space"].map(|k| format!("{k} is bound twice, the first one wins"))
    );
}

#[test]
fn bound_action_runs_and_repeats_until_release() {
    let text = "binds {\n Mod+X { focus-workspace-down; }\n Mod+Q repeat=false { quit; }\n}\n\
                input { keyboard { repeat-delay 60; repeat-rate 50; }; }";
    let (mut s, _) = desk(text, MainMod::Alt);
    s.input_key(KEY_LEFTALT, true, 0);
    s.input_key(KEY_X, true, 0);
    let timer_turns = |s: &mut Server, ms: u64| {
        let end = Instant::now() + Duration::from_millis(ms);
        let mut n = 0;
        while let Some(left) = end.checked_duration_since(Instant::now()) {
            n += unsafe { zeppelin::asm::zp_core_turn(&mut s.core, left.as_millis() as i32 + 1) };
        }
        n
    };
    let n = timer_turns(&mut s, 260);
    assert!((6..=13).contains(&n), "{n} repeats"); // after 60 ms, 20 ms apart
    s.input_key(KEY_X, false, 0);
    assert_eq!(timer_turns(&mut s, 80), 0, "stops on release");
    // it also stops if the outer window loses focus.
    s.input_key(KEY_X, true, 0);
    s.input_lost();
    assert_eq!(timer_turns(&mut s, 120), 0);
    s.with_seat(|seat, s| seat.focus_gained(s, &[]));
    s.input_key(KEY_LEFTALT, true, 0);
    assert_eq!(s.core.quit, 0);
    s.input_key(KEY_Q, true, 0);
    assert_eq!(
        (s.core.quit, timer_turns(&mut s, 120)),
        (1, 0),
        "repeat=false"
    );
}

#[test]
fn cooldown_limits_the_wheel() {
    let path = temp("wheel");
    let text = format!(
        "binds {{ Mod+WheelScrollDown cooldown-ms=200 {{ spawn-sh \"echo x >> {}\"; }}; }}",
        path.display()
    );
    let (mut s, _) = desk(&text, MainMod::Alt);
    s.input_key(KEY_LEFTALT, true, 0);
    let step = Scroll {
        vertical: 15.0,
        steps_y: 1,
        ..Default::default()
    };
    for _ in 0..10 {
        s.input_scroll(step, 0);
    }
    wait_for(&path);
    std::thread::sleep(Duration::from_millis(210));
    s.input_scroll(step, 0);
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(wait_for(&path).lines().count(), 2);
}

#[test]
fn spawned_program_gets_clean_environment() {
    let path = temp("env");
    unsafe {
        std::env::set_var("NIRI_SOCKET", "/dis");
        std::env::set_var("ESKI", "1");
        libc::signal(libc::SIGCHLD, libc::SIG_DFL);
        let mut block: libc::sigset_t = std::mem::zeroed();
        libc::sigaddset(&mut block, libc::SIGTERM);
        libc::sigprocmask(libc::SIG_BLOCK, &block, std::ptr::null_mut());
    }
    let text = format!(
        "environment {{ YENI \"iki\"; ESKI null; DISPLAY \":0\"; }}\n\
         binds {{ Mod+X {{ spawn-sh \"(env; grep SigBlk /proc/self/status) > {0}.t; mv {0}.t {0}\"; }}; }}",
        path.display()
    );
    let (mut s, _) = desk(&text, MainMod::Alt);
    s.input_key(KEY_LEFTALT, true, 0);
    s.input_key(KEY_X, true, 0);
    let out = wait_for(&path);
    let has = |k: &str| out.lines().any(|l| l.starts_with(&format!("{k}=")));
    assert!(out.contains("YENI=iki") && out.contains("XDG_CURRENT_DESKTOP=zeppelin"));
    assert!(
        !has("NIRI_SOCKET") && !has("ESKI") && !has("DISPLAY"),
        "{out}"
    );
    let mask = out.lines().find(|l| l.starts_with("SigBlk")).unwrap();
    assert!(mask.ends_with("0000000000000000"), "{mask}");
    // a finished process doesn't stay a zombie.
    std::thread::sleep(Duration::from_millis(50));
    assert_eq!(s.children.len(), 1);
    s.reap_children();
    assert_eq!(s.children.len(), 0);
}

#[test]
fn missing_program_is_only_reported() {
    let text = "binds { Mod+X { spawn \"boyle-bir-program-yok\"; }; }";
    let (mut s, _) = desk(text, MainMod::Alt);
    s.input_key(KEY_LEFTALT, true, 0);
    s.input_key(KEY_X, true, 0);
    assert_eq!((s.children.len(), s.core.quit), (0, 0));
}

#[test]
fn reload_changes_binds_and_layout() {
    let (mut s, _) = desk("binds { Mod+X { quit; }; }", MainMod::Alt);
    let (config, _) = Config::parse("binds { Mod+Q { quit; }; }\nlayout { gaps 20; }").unwrap();
    s.configure(&config, MainMod::Alt);
    s.input_key(KEY_LEFTALT, true, 0);
    s.input_key(KEY_X, true, 0);
    assert_eq!(s.core.quit, 0);
    s.input_key(KEY_X, false, 0);
    s.input_key(KEY_Q, true, 0);
    assert_eq!(s.core.quit, 1);
}

#[test]
fn default_binds_move_between_workspaces() {
    let (mut s, _) = desk("", MainMod::Alt);
    assert!(
        Config::default()
            .binds
            .iter()
            .any(|b| b.action == Action::FocusWorkspaceDown)
    );
    const KEY_LEFTCTRL: u32 = 29;
    let mut c = connect(&mut s);
    let ids = c.bind_all();
    let surface = c.window(&mut s, &ids);
    let pool = c.pool(&ids, &Shm::new(4096));
    let b = c.buffer(pool, 0, 32, 32, XRGB);
    c.attach(surface, b);
    c.commit(surface);
    settle(&mut s);
    s.step(1, SIZE);
    for k in [KEY_LEFTALT, KEY_LEFTCTRL, KEY_DOWN] {
        s.input_key(k, true, 0);
    }
    assert_eq!(s.shell.as_ref().unwrap().workspace(), 1);
}

#[test]
fn cursor_move_damages_only_the_cursor() {
    let gpu = Gpu::new(GpuKind::Hasvk, &[], true).unwrap();
    let (mut s, _) = desk("", MainMod::Alt);
    let frame = |s: &mut Server| compose::frame(s, &gpu, SIZE);
    frame(&mut s);
    assert!(frame(&mut s).is_empty(), "cursor is not on the screen");
    s.with_seat(|seat, s| seat.motion(s, 100.0, 100.0, 0));
    let f = frame(&mut s);
    assert_eq!((f.draws.len(), f.uploads.len()), (1, 1));
    let area = |f: &compose::Frame| (f.damage.x2 - f.damage.x1) * (f.damage.y2 - f.damage.y1);
    assert!(area(&f) > 0 && area(&f) <= 64 * 64, "{:?}", f.damage);
    s.with_seat(|seat, s| seat.motion(s, 103.0, 101.0, 0));
    let f = frame(&mut s);
    assert_eq!(f.uploads.len(), 0, "the image is uploaded once");
    assert!(area(&f) > 0 && area(&f) <= 70 * 70, "{:?}", f.damage);
    assert!(frame(&mut s).is_empty());
    s.with_seat(|seat, s| seat.pointer_left(s));
    let f = frame(&mut s);
    assert!(f.draws.is_empty() && area(&f) > 0, "yeri temizlenir");
    assert_eq!(gpu.validation_errors(), 0);
}
