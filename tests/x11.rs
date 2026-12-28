//! X11 socket and satellite's lifetime. a script that writes what it was given runs in place of satellite.

mod common;

use common::*;
use std::fs;
use std::os::linux::net::SocketAddrExt;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{SocketAddr, UnixStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};
use zeppelin::binds::start_program;
use zeppelin::config::Config;
use zeppelin::server::Server;
use zeppelin::x11::{Places, X11};

struct Room {
    dir: PathBuf,
    places: Places,
    s: Box<Server>,
}

impl Drop for Room {
    fn drop(&mut self) {
        self.s.x11 = None;
        let _ = fs::remove_dir_all(&self.dir);
    }
}

/// `body`: the body of the script that stands in for satellite; `$D` is the test directory.
fn room(body: &str) -> Room {
    static N: AtomicU32 = AtomicU32::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("zp-x11-{}-{n}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let script = format!(
        "#!/bin/sh\nD='{}'\n[ \"$1\" = --test-listenfd-support ] && exit 0\necho \"$@\" >> $D/args\n{body}\n",
        dir.display()
    );
    let program = dir.join("satellite");
    fs::write(&program, script).unwrap();
    fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
    let places = Places {
        locks: dir.clone(),
        sockets: dir.join("sockets"),
    };
    Room {
        dir,
        places,
        s: Server::new().unwrap(),
    }
}

impl Room {
    fn program(&self) -> String {
        self.dir.join("satellite").to_str().unwrap().into()
    }

    fn open(&mut self) {
        let program = self.program();
        let x11 = X11::open(&mut self.s, &program, &self.places.clone()).unwrap();
        self.s.x11 = Some(x11);
    }

    fn connect(&self, n: u32) -> std::io::Result<UnixStream> {
        UnixStream::connect(self.places.sockets.join(format!("X{n}")))
    }

    /// the arguments the script ran with, line by line.
    fn runs(&self) -> Vec<String> {
        let text = fs::read_to_string(self.dir.join("args")).unwrap_or_default();
        text.lines().map(str::to_owned).collect()
    }

    /// returns when the condition holds.
    fn until(&mut self, what: &str, done: impl Fn(&Room) -> bool) {
        let end = Instant::now() + Duration::from_secs(5);
        while !done(self) {
            assert!(Instant::now() < end, "failed: {what}");
            self.s.turn(5).unwrap();
            self.s.reap_children();
        }
    }

    fn running(&self) -> bool {
        self.s.x11.as_ref().unwrap().is_running()
    }
}

#[test]
fn lowest_free_display_is_chosen() {
    let mut a = room("sleep 5");
    a.open();
    assert_eq!(a.s.session().display.as_deref(), Some(":1"));
    let lock = fs::read_to_string(a.dir.join(".X1-lock")).unwrap();
    assert_eq!(lock, format!("{:>10}\n", std::process::id()));
    let program = a.program();
    let mut other = Server::new().unwrap();
    let b = X11::open(&mut other, &program, &a.places.clone()).unwrap();
    assert_eq!(b.display(), Some(":2"));
    drop(b);
    // if another holds the abstract socket, that number is skipped and the lock is released.
    let name = a.places.sockets.join("X2");
    let address = SocketAddr::from_abstract_name(name.to_str().unwrap()).unwrap();
    let taken = std::os::unix::net::UnixListener::bind_addr(&address).unwrap();
    let c = X11::open(&mut other, &program, &a.places.clone()).unwrap();
    assert_eq!(c.display(), Some(":3"));
    assert!(!a.dir.join(".X2-lock").exists());
    drop(taken);
}

#[test]
fn stale_lock_is_taken_over() {
    let mut r = room("sleep 5");
    // a process that has already finished.
    let mut child = std::process::Command::new("true").spawn().unwrap();
    child.wait().unwrap();
    fs::write(r.dir.join(".X1-lock"), format!("{:>10}\n", child.id())).unwrap();
    fs::create_dir(&r.places.sockets).unwrap();
    fs::write(r.places.sockets.join("X1"), "").unwrap();
    r.open();
    assert_eq!(r.s.session().display.as_deref(), Some(":1"));
    r.connect(1).unwrap();
}

#[test]
fn live_lock_is_respected() {
    let mut r = room("sleep 5");
    fs::write(
        r.dir.join(".X1-lock"),
        format!("{:>10}\n", std::process::id()),
    )
    .unwrap();
    fs::write(r.dir.join(".X2-lock"), "").unwrap(); // half-written
    r.open();
    assert_eq!(r.s.session().display.as_deref(), Some(":3"));
}

#[test]
fn starts_on_first_connection_only() {
    let mut r = room("ls -l /proc/$$/fd | grep -c socket > $D/fds; exec sleep 5");
    r.open();
    for _ in 0..10 {
        r.s.turn(5).unwrap();
    }
    assert_eq!(r.runs(), [""; 0]);
    let _a = r.connect(1).unwrap();
    r.until("first connection", |r| r.runs().len() == 1);
    let _b = r.connect(1).unwrap();
    for _ in 0..20 {
        r.s.turn(5).unwrap();
    }
    assert!(r.running());
    let runs = r.runs();
    assert_eq!(runs.len(), 1);
    let words: Vec<_> = runs[0].split(' ').collect();
    assert_eq!(
        (words[0], words[1], words[3]),
        (":1", "-listenfd", "-listenfd")
    );
    assert_ne!(words[2], words[4]);
    r.until("fd count", |r| {
        fs::read_to_string(r.dir.join("fds")).is_ok_and(|t| t.trim() == "2")
    });
}

#[test]
fn listen_fds_do_not_leak_to_other_children() {
    let mut r = room("sleep 5");
    r.open();
    let out = r.dir.join("other");
    let line = format!("ls -l /proc/$$/fd > {0}.tmp; mv {0}.tmp {0}", out.display());
    let argv = ["sh", "-c", &line].map(Into::into);
    let pid = start_program(&argv, &r.s.session(), &[]).unwrap().unwrap();
    r.s.children.push(pid);
    r.until("child exits", |r| r.s.children.is_empty());
    assert!(!fs::read_to_string(out).unwrap().contains("socket"));
}

#[test]
fn restarts_after_exit_and_gives_up_after_three() {
    let mut r = room("exit 1");
    r.open();
    let _a = r.connect(1).unwrap();
    // each pending connection restarts it again; on the third it's given up.
    r.until("gives up", |r| r.connect(1).is_err());
    assert_eq!(r.runs().len(), 3);
    assert!(!r.running());
    assert!(!r.dir.join(".X1-lock").exists());
    assert_eq!(r.s.session().display, None, "a dead address is not given");
}

#[test]
fn restarts_for_the_next_program() {
    let mut r = room("echo $$ > $D/pid; exec sleep 5");
    r.open();
    let a = r.connect(1).unwrap();
    r.until("start", Room::running);
    drop(a);
    // the real satellite would accept the connection left in the queue.
    let x11 = r.s.x11.as_ref().unwrap();
    assert_eq!(x11.display(), Some(":1"));
    let pid = |r: &Room| {
        fs::read_to_string(r.dir.join("pid"))
            .ok()?
            .trim()
            .parse()
            .ok()
    };
    r.until("pid", |r| pid(r).is_some());
    let pid: i32 = pid(&r).unwrap();
    unsafe { libc::kill(pid, libc::SIGKILL) };
    r.until("restarts", |r| r.runs().len() == 2);
    assert!(r.running());
}

#[test]
fn missing_satellite_leaves_display_unset() {
    let mut s = Server::new().unwrap();
    let error = X11::open(&mut s, "/yok/satellite", &Places::default()).err();
    assert_eq!(
        error.unwrap(),
        "/yok/satellite not found, X11 apps will not work"
    );
    assert_eq!(s.session().display, None);
    let env = zeppelin::session::child_env([].into_iter(), &s.session(), &[]);
    assert!(!env.iter().any(|(k, _)| k == "DISPLAY"));
    let session = zeppelin::server::Session {
        display: Some(":4".into()),
        ..Default::default()
    };
    let env = zeppelin::session::child_env([].into_iter(), &session, &[]);
    assert!(env.contains(&("DISPLAY".into(), ":4".into())));
}

#[test]
fn sockets_are_removed_on_exit() {
    let mut r = room("trap 'touch $D/bitti; exit' TERM; sleep 5 & wait");
    r.open();
    let _a = r.connect(1).unwrap();
    r.until("start", |r| r.runs().len() == 1);
    std::thread::sleep(Duration::from_millis(100)); // betik `trap`'i kursun
    r.s.x11 = None;
    assert!(!r.dir.join(".X1-lock").exists());
    assert!(!r.places.sockets.join("X1").exists());
    r.until("SIGTERM", |r| r.dir.join("bitti").exists());
}

#[test]
fn x11_settings_are_read() {
    let parse = |t: &str| Config::parse(t).unwrap().0.x11;
    assert_eq!(parse("").as_deref(), Some("xwayland-satellite"));
    assert_eq!(parse("xwayland-satellite { off; }"), None);
    let path = parse("xwayland-satellite { path \"/x/y\"; }");
    assert_eq!(path.as_deref(), Some("/x/y"));
}

#[test]
fn wayland_clients_are_unaffected() {
    let mut r = room("exit 1");
    r.open();
    let mut c = connect(&mut r.s);
    c.bind_all();
    let _a = r.connect(1).unwrap();
    r.until("gives up", |r| r.connect(1).is_err());
    settle(&mut r.s);
    assert_eq!((r.s.client_count(), error_of(&c.recv())), (1, None));
}
