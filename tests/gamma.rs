//! `zwlr_gamma_control_v1`: one owner, a validated table, the old state back on release.

mod common;

use common::*;
use std::os::fd::AsRawFd;
use zeppelin::backend::{Mode, OutputInfo};
use zeppelin::config::Config;
use zeppelin::screens::OutputId;
use zeppelin::server::Server;
use zeppelin::shell::Shell;

const SIZE: u32 = 4;
/// Olaylar.
const GAMMA_SIZE: u32 = 0;
const FAILED: u32 = 1;

fn info(name: &str) -> OutputInfo {
    let mode = Mode {
        width: 64,
        height: 64,
        mhz: 60_000,
    };
    OutputInfo {
        name: name.into(),
        mode,
        modes: vec![mode],
        ..OutputInfo::default()
    }
}

struct Desk {
    s: Box<Server>,
    c: RawClient,
    manager: u32,
    output: u32,
    id: OutputId,
}

fn desk() -> Desk {
    let (mut s, c) = pair();
    s.shell = Some(Box::new(Shell::new(&Config::default(), 0)));
    s.set_outputs(&[info("A-1")]);
    let id = s.shell.as_ref().unwrap().outputs()[0].id;
    s.gamma.supported = true;
    s.gamma.set_sizes(vec![(id, SIZE)]);
    let mut d = Desk {
        s,
        c,
        manager: 0,
        output: 0,
        id,
    };
    let ids = d.c.bind_all();
    d.manager =
        d.c.bind(ids.registry, 30, "zwlr_gamma_control_manager_v1", 1);
    d.output = d.c.bind(ids.registry, 8, "wl_output", 4);
    d.read();
    d
}

impl Desk {
    fn read(&mut self) -> Vec<Msg> {
        settle(&mut self.s);
        self.c.recv()
    }

    fn control(&mut self) -> (u32, Vec<(u32, Vec<u32>)>) {
        let id = self.c.id();
        self.c.send(self.manager, 0, &[id, self.output]);
        let all = self.read().into_iter().filter(|m| m.id == id);
        (id, all.map(|m| (m.op, m.body)).collect())
    }

    fn set(&mut self, id: u32, ramp: &[u16]) {
        let bytes: Vec<u8> = ramp.iter().flat_map(|v| v.to_ne_bytes()).collect();
        let shm = Shm::new(bytes.len());
        shm.write(0, &bytes);
        self.c.send_fd(id, 0, &[], shm.file.as_raw_fd());
    }
}

#[test]
fn ramp_is_applied_and_restored() {
    let mut d = desk();
    let (id, events) = d.control();
    assert_eq!(events, [(GAMMA_SIZE, vec![SIZE])]);
    assert_eq!(d.s.gamma.table(d.id), None);
    let ramp: Vec<u16> = (0..12).collect();
    d.set(id, &ramp);
    assert_eq!(error_of(&d.read()), None);
    let want = [[0, 4, 8, 0], [1, 5, 9, 0], [2, 6, 10, 0], [3, 7, 11, 0]];
    assert_eq!(d.s.gamma.table(d.id), Some(&want[..]));
    d.c.send(id, 1, &[]);
    d.read();
    assert_eq!(d.s.gamma.table(d.id), None);
}

#[test]
fn second_owner_is_refused() {
    let mut d = desk();
    let (first, _) = d.control();
    d.set(first, &[7; 12]);
    d.read();
    let (second, events) = d.control();
    assert_eq!(events, [(FAILED, vec![])]);
    // a rejected object changes nothing.
    d.set(second, &[9; 12]);
    d.c.send(second, 1, &[]);
    assert_eq!(error_of(&d.read()), None);
    assert_eq!(d.s.gamma.table(d.id), Some(&[[7, 7, 7, 0]; 4][..]));
    d.c.send(first, 1, &[]);
    d.read();
    assert_eq!(d.control().1, [(GAMMA_SIZE, vec![SIZE])], "the place is empty");
}

#[test]
fn wrong_size_is_an_error() {
    let mut d = desk();
    let (id, _) = d.control();
    d.set(id, &[1; 11]);
    assert_eq!(error_of(&d.read()), Some((id, 1)));
}

#[test]
fn dead_owner_gives_the_colours_back() {
    let mut d = desk();
    let (id, _) = d.control();
    d.set(id, &[7; 12]);
    d.read();
    let Desk {
        mut s, c, id: out, ..
    } = d;
    drop(c);
    settle(&mut s);
    assert_eq!(s.gamma.table(out), None);
}

#[test]
fn unplugged_output_fails_its_control() {
    let mut d = desk();
    let (id, _) = d.control();
    d.s.set_outputs(&[info("B-1")]);
    d.s.gamma.set_sizes(Vec::new());
    let m = d.read();
    assert!(m.iter().any(|m| (m.id, m.op) == (id, FAILED)));
}

#[test]
fn brightness_scales_whatever_table_is_set() {
    let mut d = desk();
    assert_eq!(d.s.colour_table(d.id), None);
    assert_eq!(d.s.set_brightness("A-1", 50), Ok(50));
    let white = |d: &Desk| d.s.colour_table(d.id).unwrap()[3];
    let factor = 0.5f64.powf(1.0 / 2.2);
    let near = |a: u16, b: f64| (a as f64 - b).abs() <= 1.0;
    assert!(near(white(&d)[0], 65535.0 * factor));
    // night light goes on top; when it leaves the dimming remains.
    let (id, _) = d.control();
    d.set(id, &[60000; 12]);
    d.read();
    assert!(near(white(&d)[2], 60000.0 * factor));
    d.c.send(id, 1, &[]);
    d.read();
    assert!(near(white(&d)[0], 65535.0 * factor));
    assert_eq!(d.s.set_brightness("A-1", 100), Ok(100));
    assert_eq!(d.s.colour_table(d.id), None);
    assert!(d.s.set_brightness("YOK-1", 50).is_err());
    // remembered when the tracking is removed; the laptop's panel uses its own light.
    d.s.set_brightness("A-1", 40).unwrap();
    d.s.set_outputs(&[info("LVDS-1")]);
    let panel = d.s.shell.as_ref().unwrap().outputs()[0].id;
    d.s.gamma.set_sizes(vec![(panel, SIZE)]);
    assert!(d.s.set_brightness("LVDS-1", 50).is_err());
    d.s.set_outputs(&[info("A-1")]);
    let id = d.s.shell.as_ref().unwrap().outputs()[0].id;
    d.s.gamma.set_sizes(vec![(id, SIZE)]);
    assert!(d.s.colour_table(id).is_some());
}
