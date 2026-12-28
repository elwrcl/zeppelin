//! emergency keys work even when a prompt, picker, locked mouse or shortcut is open.

mod common;

use common::*;
use zeppelin::binds::{Binds, MainMod};
use zeppelin::config::Config;
use zeppelin::input::{Emergency, HostInput, Urgent, route};
use zeppelin::picker::Kinds;
use zeppelin::seat::Seat;
use zeppelin::shell::Shell;

const CTRL: u32 = 29;
const ALT: u32 = 56;
const F2: u32 = 60;
const BACKSPACE: u32 = 14;

#[test]
fn emergency_keys_beat_everything() {
    let (mut s, mut c) = pair();
    // the same keys also have a shortcut given.
    let text = "binds {\n Ctrl+Alt+F2 { close-window; }\n Ctrl+Alt+BackSpace { close-window; }\n}";
    let (config, _) = Config::parse(text).unwrap();
    s.shell = Some(Box::new(Shell::new(&config, 0)));
    s.seat = Some(Box::new(Seat::new(&config.input).unwrap()));
    s.binds = Some(Binds::new(&mut s).unwrap());
    assert_eq!(s.configure(&config, MainMod::Super), [""; 0]);
    s.permits = asking();
    s.step(0, (640, 480));
    let ids = c.bind_all();
    let window = c.window(&mut s, &ids);
    let seat = c.bind(ids.registry, 5, "wl_seat", 5);
    let (pointer, keyboard) = (c.id(), c.id());
    c.send(seat, 0, &[pointer]);
    c.send(seat, 1, &[keyboard]);
    let locks = c.bind(ids.registry, 14, "zwp_pointer_constraints_v1", 1);
    let lock = c.id();
    c.send(locks, 1, &[lock, window, pointer, 0, 2]); // lock_pointer, permanent
    settle(&mut s);
    s.step(1, (640, 480));
    s.with_seat(|seat, s| seat.motion(s, 320.0, 240.0, 1));
    let controls = c.bind(ids.registry, 22, "ext_data_control_manager_v1", 1);
    let device = c.id();
    c.send(controls, 1, &[device, seat]);
    settle(&mut s);
    s.pick(Kinds::All, |_, _| {});
    s.step(2, (640, 480));
    c.recv();

    let mut e = Emergency::default();
    let mut press = |s: &mut _, code, down| route(s, &mut e, HostInput::Key(code, down, 5));
    assert_eq!(press(&mut s, CTRL, true), None);
    assert_eq!(press(&mut s, ALT, true), None);
    for (key, want) in [(F2, Urgent::Switch(2)), (BACKSPACE, Urgent::Quit)] {
        assert_eq!(press(&mut s, key, true), Some(want));
        assert_eq!(press(&mut s, key, false), None);
    }
    settle(&mut s);
    let keys = c.recv();
    let seen = |code: u32| {
        keys.iter()
            .any(|m| (m.id, m.op) == (keyboard, 3) && m.body[2] == code)
    };
    assert!(!seen(F2) && !seen(BACKSPACE), "the client does not see it");
    assert!(s.picker.is_open(), "the picker did not swallow the key or close");
}

/// the first input that arrives while the screens are off only wakes them.
#[test]
fn first_input_only_wakes() {
    use zeppelin::seat::Relative;
    let (mut s, mut c) = pair();
    s.power.supported = true;
    let config = Config::default();
    s.shell = Some(Box::new(Shell::new(&config, 0)));
    s.seat = Some(Box::new(Seat::new(&config.input).unwrap()));
    s.step(0, (640, 480));
    let ids = c.bind_all();
    let window = c.window(&mut s, &ids);
    let shm = Shm::new(4096);
    let pool = c.pool(&ids, &shm);
    let buffer = c.buffer(pool, 0, 8, 8, XRGB);
    c.attach(window, buffer);
    c.commit(window);
    let seat = c.bind(ids.registry, 5, "wl_seat", 5);
    let keyboard = c.id();
    c.send(seat, 1, &[keyboard]);
    let output = c.bind(ids.registry, 8, "wl_output", 4);
    let powers = c.bind(ids.registry, 26, "zwlr_output_power_manager_v1", 1);
    let power = c.id();
    c.send(powers, 0, &[power, output]);
    settle(&mut s);
    s.step(1, (640, 480));
    settle(&mut s);
    assert!(c.recv().contains(&msg(power, 0, &[1])));
    c.send(power, 0, &[0]);
    settle(&mut s);
    assert!(c.recv().contains(&msg(power, 0, &[0])));
    let id = s.shell.as_ref().unwrap().outputs()[0].id;
    assert!(s.power.is_dark(id));

    let mut e = Emergency::default();
    let mut feed = |s: &mut _, i| route(s, &mut e, i);
    const A: u32 = 30;
    feed(&mut s, HostInput::Key(ALT, false, 1)); // the release does not wake it
    assert!(s.power.is_dark(id));
    feed(&mut s, HostInput::Key(A, true, 1));
    assert!(!s.power.is_dark(id));
    feed(&mut s, HostInput::Key(A, false, 1));
    settle(&mut s);
    let m = c.recv();
    assert!(m.contains(&msg(power, 0, &[1])));
    assert!(
        !m.iter().any(|m| (m.id, m.op) == (keyboard, 3)),
        "the key does not go"
    );
    feed(&mut s, HostInput::Key(A, true, 2));
    settle(&mut s);
    assert!(c.recv().iter().any(|m| (m.id, m.op) == (keyboard, 3)));
    s.set_power(false);
    feed(&mut s, HostInput::Travel(Relative::default()));
    assert!(!s.power.is_dark(id));
}
