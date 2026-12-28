//! niri-format socket: `tests/data/niri-ipc.json` holds real niri 26.04 replies (names
//! changed).

mod common;

use common::*;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::io::{ErrorKind, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use zeppelin::config::{Action, Config, Width};
use zeppelin::seat::Seat;
use zeppelin::server::Server;
use zeppelin::shell::Shell;

const SIZE: (u32, u32) = (640, 360);

struct Desk {
    s: Box<Server>,
    c: RawClient,
    ids: Ids,
    pool: u32,
    now: u64,
    path: PathBuf,
}

fn desk() -> Desk {
    static N: AtomicU32 = AtomicU32::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let path = std::env::temp_dir().join(format!("zp-ipc-{}-{n}", std::process::id()));
    let mut config = Config::default();
    config.layout.default_width = Width::Proportion(0.5);
    let mut s = Server::new().unwrap();
    s.shell = Some(Box::new(Shell::new(&config, 0)));
    s.seat = Some(Box::new(Seat::new(&config.input).unwrap()));
    s.listen(Some(&path)).unwrap();
    s.open_ipc().unwrap();
    let mut c = connect(&mut s);
    let ids = c.bind_all();
    let pool = c.pool(&ids, &Shm::new(4096));
    settle(&mut s);
    c.recv();
    let path = s.ipc.as_ref().unwrap().path().to_owned();
    let mut d = Desk {
        s,
        c,
        ids,
        pool,
        now: 0,
        path,
    };
    d.step();
    d
}

impl Desk {
    fn step(&mut self) {
        self.now += 3_000_000_000;
        self.s.step(self.now, SIZE);
        settle(&mut self.s);
    }

    fn open(&mut self, title: &str) -> (u32, u32, u32) {
        let surface = self.c.surface(&self.ids);
        let (xdg, top) = (self.c.id(), self.c.id());
        self.c.send(self.ids.wm_base, 2, &[xdg, surface]);
        self.c.send(xdg, 1, &[top]);
        self.c.send(top, 2, &string(title));
        self.c.send(top, 3, &string("uygulama"));
        self.c.commit(surface);
        settle(&mut self.s);
        let m = self.c.recv();
        let ack = m.iter().rfind(|m| (m.id, m.op) == (xdg, 0)).unwrap();
        self.c.send(xdg, 4, &ack.body);
        let b = self.c.buffer(self.pool, 0, 8, 8, XRGB);
        self.c.attach(surface, b);
        self.c.commit(surface);
        settle(&mut self.s);
        self.step();
        (surface, xdg, top)
    }

    fn close(&mut self, (surface, xdg, top): (u32, u32, u32)) {
        for id in [top, xdg, surface] {
            self.c.send(id, 0, &[]);
        }
        settle(&mut self.s);
        self.step();
        self.c.recv();
    }

    fn connect(&mut self) -> Peer {
        let stream = UnixStream::connect(&self.path).unwrap();
        stream.set_nonblocking(true).unwrap();
        settle(&mut self.s);
        Peer {
            stream,
            rest: Vec::new(),
            closed: false,
        }
    }

    fn ask(&mut self, request: Value) -> Value {
        let mut p = self.connect();
        p.send(&request);
        settle(&mut self.s);
        let all = p.read();
        assert_eq!(all.len(), 1, "{request}");
        all.into_iter().next().unwrap()
    }

    fn ok(&mut self, request: &str) -> Value {
        self.ask(json!(request))["Ok"][request].clone()
    }

    fn action(&mut self, action: Value) -> Value {
        let r = self.ask(json!({ "Action": action }));
        self.step();
        r
    }
}

struct Peer {
    stream: UnixStream,
    rest: Vec<u8>,
    closed: bool,
}

impl Peer {
    fn send(&mut self, v: &Value) {
        self.stream.write_all(format!("{v}\n").as_bytes()).unwrap();
    }

    /// all the lines received so far.
    fn read(&mut self) -> Vec<Value> {
        let mut buf = [0; 65536];
        loop {
            match self.stream.read(&mut buf) {
                Ok(0) => self.closed = true,
                Ok(n) => {
                    self.rest.extend(&buf[..n]);
                    continue;
                }
                Err(e) if e.kind() == ErrorKind::WouldBlock => {}
                Err(_) => self.closed = true,
            }
            break;
        }
        let end = self
            .rest
            .iter()
            .rposition(|&b| b == b'\n')
            .map_or(0, |i| i + 1);
        let lines: Vec<u8> = self.rest.drain(..end).collect();
        let lines = lines.split(|&b| b == b'\n').filter(|l| !l.is_empty());
        lines.map(|l| serde_json::from_slice(l).unwrap()).collect()
    }
}

/// `ours` carries every field of the same type as in `niri`, with no extras. `null` means unknown.
fn same_shape(ours: &Value, niri: &Value, at: &str) {
    match (ours, niri) {
        (Value::Null, _) | (_, Value::Null) => {}
        (Value::Object(a), Value::Object(b)) => {
            if at.ends_with("Outputs") {
                let first = |m: &serde_json::Map<String, Value>| m.values().next().unwrap().clone();
                return same_shape(&first(a), &first(b), "Output");
            }
            let keys = |m: &serde_json::Map<String, Value>| m.keys().cloned().collect::<Vec<_>>();
            assert_eq!(keys(a), keys(b), "{at}");
            for (k, v) in a {
                same_shape(v, &b[k], &format!("{at}.{k}"));
            }
        }
        (Value::Array(a), Value::Array(b)) => {
            if let (Some(a), Some(b)) = (a.first(), b.first()) {
                same_shape(a, b, &format!("{at}[]"));
            }
        }
        (Value::Number(a), Value::Number(b)) => {
            assert_eq!(a.is_f64(), b.is_f64(), "{at}: {a} ile {b}");
        }
        _ => {
            let kind = |v: &Value| (v.is_string(), v.is_boolean(), v.is_number());
            assert_eq!(kind(ours), kind(niri), "{at}: {ours} ile {niri}");
        }
    }
}

#[test]
fn replies_match_niris_shape() {
    let niri = std::fs::read_to_string("tests/data/niri-ipc.json").unwrap();
    let niri: Value = serde_json::from_str(&niri).unwrap();
    let mut d = desk();
    d.open("bir");
    d.open("iki");
    for (request, want) in niri.as_object().unwrap() {
        let got = d.ok(request);
        assert!(!got.is_null(), "{request}");
        same_shape(&got, want, request);
    }
    let v = d.ok("Version");
    assert!(v.as_str().unwrap().starts_with("26.04 (Zeppelin"));
    let w = d.ok("FocusedWindow");
    assert_eq!(
        (&w["title"], &w["is_focused"]),
        (&json!("iki"), &json!(true))
    );
    assert_eq!(w["layout"]["pos_in_scrolling_layout"], json!([2, 1]));
    assert_eq!(w["pid"], json!(std::process::id()));
    assert_eq!(d.ok("FocusedOutput")["logical"]["width"], json!(640));
}

/// the state a listener built from the events.
#[derive(Default)]
struct Mirror {
    windows: BTreeMap<u64, Value>,
    spaces: Vec<Value>,
}

impl Mirror {
    fn apply(&mut self, e: &Value) {
        let (name, v) = e.as_object().unwrap().iter().next().unwrap();
        let id = v["id"].as_u64();
        match name.as_str() {
            "WindowsChanged" => {
                let all = v["windows"].as_array().unwrap().iter();
                self.windows = all
                    .map(|w| (w["id"].as_u64().unwrap(), w.clone()))
                    .collect();
            }
            "WindowOpenedOrChanged" => {
                let w = v["window"].clone();
                self.windows.insert(w["id"].as_u64().unwrap(), w);
            }
            "WindowClosed" => {
                self.windows.remove(&id.unwrap());
            }
            "WindowFocusChanged" => {
                for (k, w) in &mut self.windows {
                    w["is_focused"] = json!(Some(*k) == id);
                }
            }
            "WindowFocusTimestampChanged" => {
                let w = self.windows.get_mut(&id.unwrap()).unwrap();
                w["focus_timestamp"] = v["focus_timestamp"].clone();
            }
            "WindowLayoutsChanged" => {
                for c in v["changes"].as_array().unwrap() {
                    let w = self.windows.get_mut(&c[0].as_u64().unwrap()).unwrap();
                    w["layout"] = c[1].clone();
                }
            }
            "WorkspacesChanged" => self.spaces = v["workspaces"].as_array().unwrap().clone(),
            "WorkspaceActivated" => {
                for s in &mut self.spaces {
                    let on = s["id"].as_u64() == id;
                    (s["is_active"], s["is_focused"]) = (json!(on), json!(on));
                }
            }
            "WorkspaceActiveWindowChanged" => {
                for s in &mut self.spaces {
                    if s["id"] == v["workspace_id"] {
                        s["active_window_id"] = v["active_window_id"].clone();
                    }
                }
            }
            _ => {}
        }
    }

    fn check(&self, d: &mut Desk) {
        let real = d.ok("Windows");
        let mut real = real.as_array().unwrap().clone();
        real.sort_by_key(|w| w["id"].as_u64());
        let ours: Vec<Value> = self.windows.values().cloned().collect();
        assert_eq!(ours, real);
        assert_eq!(json!(self.spaces), d.ok("Workspaces"));
    }
}

#[test]
fn event_stream_replays_the_state() {
    let mut d = desk();
    let first = d.open("bir");
    let mut p = d.connect();
    p.send(&json!("EventStream"));
    settle(&mut d.s);
    let mut m = Mirror::default();
    let hello = p.read();
    assert_eq!(hello[0], json!({ "Ok": "Handled" }));
    hello[1..].iter().for_each(|e| m.apply(e));
    m.check(&mut d);
    d.open("iki");
    d.open("üç");
    d.c.send(first.2, 2, &string("başka"));
    settle(&mut d.s);
    d.step();
    for a in [
        Action::FocusColumnLeft,
        Action::MoveColumnLeft,
        Action::MoveToWorkspaceDown,
        Action::ToggleFloating,
        Action::FocusWorkspaceUp,
        Action::MaximizeColumn,
        Action::FullscreenWindow,
    ] {
        d.s.act(&a);
        d.step();
    }
    d.close(first);
    p.read().iter().for_each(|e| m.apply(e));
    m.check(&mut d);
    // no event when idle.
    d.step();
    d.step();
    assert_eq!(p.read(), Vec::<Value>::new());
}

#[test]
fn quit_action_stops_us() {
    let mut d = desk();
    let r = d.action(json!({ "Quit": { "skip_confirmation": true } }));
    assert_eq!((r, d.s.core.quit), (json!({ "Ok": "Handled" }), 1));
}

#[test]
fn focus_window_action() {
    let mut d = desk();
    d.open("bir");
    let id = d.ok("FocusedWindow")["id"].clone();
    d.action(json!({ "FocusWorkspace": { "reference": { "Index": 2 } } }));
    assert_eq!(d.s.shell.as_ref().unwrap().workspace(), 1);
    d.open("iki");
    let r = d.action(json!({ "FocusWindow": { "id": id } }));
    assert_eq!(r["Ok"], json!("Handled"));
    assert_eq!(d.ok("FocusedWindow")["title"], json!("bir"));
    d.action(json!({ "FullscreenWindow": { "id": null } }));
    let size = d.ok("FocusedWindow")["layout"]["tile_size"].clone();
    assert_eq!(size, json!([640.0, 360.0]));
    d.action(json!({ "FullscreenWindow": {} }));
    let size = d.ok("FocusedWindow")["layout"]["tile_size"].clone();
    assert_ne!(size, json!([640.0, 360.0]));
    d.c.recv();
    d.action(json!({ "CloseWindow": { "id": null } }));
    assert!(d.c.recv().iter().any(|m| m.op == 1 && m.body.is_empty()));
    let r = d.action(json!({ "FocusWindow": { "id": 999 } }));
    assert_eq!(r, json!({ "Err": "no such window" }));
    // it's passed by area number too.
    let space = d.ok("Workspaces")[1]["id"].clone();
    d.action(json!({ "FocusWorkspace": { "reference": { "Id": space } } }));
    assert_eq!(d.s.shell.as_ref().unwrap().workspace(), 1);
}

#[test]
fn keyboard_layout_is_switched_and_reported() {
    let mut d = desk();
    let mut config = Config::default();
    config.input.layout = "tr,us".into();
    d.s.with_seat(|seat, s| seat.configure(s, &config.input))
        .unwrap()
        .unwrap();
    let mut p = d.connect();
    p.send(&json!("EventStream"));
    d.step();
    p.read();
    let all = d.ok("KeyboardLayouts");
    assert_eq!(all["names"], json!(["Turkish", "English (US)"]));
    d.action(json!({ "SwitchLayout": { "layout": "Next" } }));
    assert_eq!(
        p.read(),
        [json!({ "KeyboardLayoutSwitched": { "idx": 1 } })]
    );
    d.action(json!({ "SwitchLayout": { "layout": "Next" } }));
    assert_eq!(d.ok("KeyboardLayouts")["current_idx"], json!(0));
}

#[test]
fn unknown_request_is_an_error() {
    let mut d = desk();
    for r in [
        json!("Casts"),
        json!({ "Action": { "ScreenshotWindow": { "id": 1 } } }),
        json!({ "Action": 5 }),
        json!({ "Action": {} }),
        json!({ "Action": { "FocusWorkspace": {} } }),
        json!({ "Action": { "Spawn": { "command": [] } } }),
        json!(null),
        json!([1, 2]),
    ] {
        assert!(d.ask(r.clone())["Err"].is_string(), "{r}");
    }
    let mut p = d.connect();
    p.stream
        .write_all(b"{bozuk\n\n\"OverviewState\"\n")
        .unwrap();
    settle(&mut d.s);
    let all = p.read();
    assert!(all[0]["Err"].is_string());
    assert_eq!(all[1]["Ok"]["OverviewState"]["is_open"], json!(false));
    let r = d.ask(json!({ "Action": { "PowerOffMonitors": {} } }));
    assert_eq!(r, json!({ "Ok": "Handled" }));
}

#[test]
fn overview_is_reported() {
    let mut d = desk();
    let mut p = d.connect();
    p.send(&json!("EventStream"));
    d.step();
    p.read();
    d.action(json!({ "ToggleOverview": {} }));
    d.step();
    let open = |on: bool| json!({ "OverviewOpenedOrClosed": { "is_open": on } });
    assert!(p.read().contains(&open(true)));
    assert_eq!(d.ok("OverviewState")["is_open"], json!(true));
    d.action(json!({ "OpenOverview": {} }));
    assert_eq!(d.ok("OverviewState")["is_open"], json!(true));
    d.action(json!({ "CloseOverview": {} }));
    d.step();
    assert!(p.read().contains(&open(false)));
}

#[test]
fn half_a_request_waits() {
    let mut d = desk();
    let mut p = d.connect();
    p.stream.write_all(b"\"Over").unwrap();
    settle(&mut d.s);
    assert_eq!(p.read(), Vec::<Value>::new());
    p.stream.write_all(b"viewState\"\n").unwrap();
    settle(&mut d.s);
    assert_eq!(p.read().len(), 1);
    // a client that closes writing without a line ending also gets a reply.
    let mut p = d.connect();
    p.stream.write_all(b"\"OverviewState\"").unwrap();
    p.stream.shutdown(std::net::Shutdown::Write).unwrap();
    settle(&mut d.s);
    assert_eq!(p.read().len(), 1);
    settle(&mut d.s);
    p.read();
    assert!(p.closed);
}

#[test]
fn oversized_request_is_dropped() {
    let mut d = desk();
    let mut p = d.connect();
    let chunk = [b'x'; 16384];
    for _ in 0..6 {
        let _ = p.stream.write_all(&chunk);
        settle(&mut d.s);
    }
    p.read();
    assert!(p.closed);
    assert!(d.ok("Version").is_string());
    // the number of connections is limited too; the one that closes makes room.
    let all: Vec<_> = (0..64).map(|_| d.connect()).collect();
    let mut extra = d.connect();
    extra.read();
    assert!(extra.closed);
    drop(all);
    settle(&mut d.s);
    assert!(d.ok("Version").is_string());
}

#[test]
fn slow_reader_is_dropped_alone() {
    let mut d = desk();
    let win = d.open("bir");
    let (mut slow, mut fast) = (d.connect(), d.connect());
    for p in [&mut slow, &mut fast] {
        p.send(&json!("EventStream"));
    }
    settle(&mut d.s);
    let mut n = 0;
    let title = "x".repeat(3000);
    for i in 0..1200 {
        d.c.send(win.2, 2, &string(&format!("{title}{i}")));
        settle(&mut d.s);
        d.step();
        n += fast.read().len();
    }
    assert!(n >= 1200, "{n}");
    assert!(!fast.closed);
    slow.read();
    settle(&mut d.s);
    slow.read();
    assert!(slow.closed, "an over-limit backlog is dropped");
    assert_eq!(d.s.client_count(), 1);
}

#[test]
fn socket_is_private_and_removed() {
    let d = desk();
    let mode = std::fs::metadata(&d.path).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
    let path = d.path.clone();
    drop(d);
    assert!(!path.exists());
}

#[test]
fn child_gets_our_niri_socket() {
    let d = desk();
    let outer = [("NIRI_SOCKET".into(), "/dis/niri".into())];
    let env = zeppelin::session::child_env(outer.into_iter(), &d.s.session(), &[]);
    let ours = env.iter().filter(|(k, _)| k == "NIRI_SOCKET");
    let ours: Vec<_> = ours.map(|(_, v)| v.clone()).collect();
    assert_eq!(ours, [d.path.as_os_str()]);
    assert!(env.contains(&("XDG_CURRENT_DESKTOP".into(), "zeppelin".into())));
}

/// sending `niri msg event-stream` closes writing and keeps reading.
#[test]
fn listener_may_close_its_writing_side() {
    let mut d = desk();
    let mut p = d.connect();
    p.send(&json!("EventStream"));
    p.stream.shutdown(std::net::Shutdown::Write).unwrap();
    settle(&mut d.s);
    p.read();
    d.open("bir");
    assert!(!p.read().is_empty());
    assert!(!p.closed);
    // a half-closed connection doesn't wake the loop for nothing.
    let n = unsafe { zeppelin::asm::zp_core_turn(&mut d.s.core, 0) };
    assert_eq!(n, 0);
    drop(p);
    settle(&mut d.s);
    d.open("iki");
    assert!(d.ok("Version").is_string());
}

/// requests lined up in a row don't hold the loop: a few are answered, the rest wait for later turns.
#[test]
fn pipelined_requests_share_the_loop() {
    let mut d = desk();
    for i in 0..60 {
        d.open(&format!("pencere {i}"));
    }
    let mut p = d.connect();
    let burst = "\"Windows\"\n".repeat(200);
    p.stream.write_all(burst.as_bytes()).unwrap();
    d.s.turn(0).unwrap();
    let mut n = p.read().len();
    assert!((1..=8).contains(&n), "{n}");
    for _ in 0..200 {
        d.s.turn(0).unwrap();
        n += p.read().len();
    }
    assert_eq!(n, 200, "every one gets a reply");
}

/// all the requests of a client that writes and closes at once are done.
#[test]
fn requests_survive_a_closed_connection() {
    let mut d = desk();
    d.open("bir");
    let mut p = d.connect();
    let mut all = "\"Version\"\n".repeat(30);
    all += "{\"Action\":{\"FocusWorkspace\":{\"reference\":{\"Index\":2}}}}\n";
    p.stream.write_all(all.as_bytes()).unwrap();
    drop(p);
    for _ in 0..40 {
        d.s.turn(0).unwrap();
    }
    d.step();
    assert_eq!(d.s.shell.as_ref().unwrap().workspace(), 1);
}

/// `niri msg action ...`: plugins and shortcut programs send these.
#[test]
fn niri_actions_reach_us() {
    let mut d = desk();
    d.open("a");
    d.open("b");
    let focused = |d: &mut Desk| d.ok("FocusedWindow")["title"].as_str().unwrap().to_owned();
    assert_eq!(focused(&mut d), "b");
    let ok = json!({ "Ok": "Handled" });
    assert_eq!(d.action(json!({ "FocusColumnLeft": {} })), ok);
    assert_eq!(focused(&mut d), "a");
    assert_eq!(d.action(json!({ "MoveColumnRight": {} })), ok);
    let place = |d: &mut Desk| {
        let w = d.ok("FocusedWindow");
        w["layout"]["pos_in_scrolling_layout"][0].clone()
    };
    assert_eq!(place(&mut d), 2);
    let to = json!({ "MoveWindowToWorkspace": { "window_id": null, "reference": { "Index": 2 }, "focus": true } });
    assert_eq!(d.action(to), ok);
    assert_eq!(d.s.shell.as_ref().unwrap().workspace(), 1);
    assert_eq!(d.action(json!({ "FocusWorkspaceUp": {} })), ok);
    assert_eq!(focused(&mut d), "b");
    assert_eq!(
        d.action(json!({ "ToggleWindowFloating": { "id": null } })),
        ok
    );
    assert_eq!(d.ok("FocusedWindow")["is_floating"], true);
    // a recognized action with no counterpart returns an error.
    assert!(d.action(json!({ "CenterColumn": {} }))["Err"].is_string());
    assert!(d.action(json!({ "BoyleBirSeyYok": {} }))["Err"].is_string());
}

/// `niri msg output HDMI-A-1 off`: the backend turns the screen off; here the request is recorded.
#[test]
fn outputs_can_be_turned_off_and_on() {
    let mut d = desk();
    let ask = |name: &str, action: &str| json!({ "Output": { "output": name, "action": action } });
    assert!(
        d.ask(ask("A-1", "Off"))["Err"].is_string(),
        "inside niri the screen is not ours"
    );
    d.s.overrides.supported = true;
    d.s.overrides.connected = vec!["A-1".into()];
    let applied = json!({ "Ok": { "OutputConfigChanged": "Applied" } });
    assert_eq!(d.ask(ask("a-1", "Off")), applied);
    assert_eq!(d.s.overrides.wanted, [("a-1".to_owned(), false)]);
    assert_eq!(d.ask(ask("A-1", "On")), applied);
    assert_eq!(d.s.overrides.wanted, [("A-1".to_owned(), true)]);
    let missing = json!({ "Ok": { "OutputConfigChanged": "OutputWasMissing" } });
    assert_eq!(d.ask(ask("YOK-1", "Off")), missing);
    assert!(
        d.ask(json!({ "Output": { "output": "A-1", "action": { "Vrr": {} } } }))["Err"].is_string()
    );
}

/// when the file limit is reached, a waiting connection is closed: had it stayed in the queue, the loop would spin.
#[test]
fn out_of_files_refuses_the_connection() {
    use std::os::fd::{AsRawFd, FromRawFd};
    let mut d = desk();
    let path = d.s.ipc.as_ref().unwrap().path().to_owned();
    let raw = unsafe { libc::socket(libc::AF_UNIX, libc::SOCK_STREAM, 0) };
    let mut late = unsafe { std::os::unix::net::UnixStream::from_raw_fd(raw) };
    // the smallest free number is the limit: a new file can't be opened.
    let probe = std::fs::File::open("/dev/null").unwrap();
    let least = probe.as_raw_fd() as u64;
    let mut limit = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) };
    let old = limit;
    let mut address: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    address.sun_family = libc::AF_UNIX as u16;
    let bytes = path.as_os_str().as_encoded_bytes();
    for (to, from) in address.sun_path.iter_mut().zip(bytes) {
        *to = *from as libc::c_char;
    }
    let size = size_of_val(&address) as u32;
    let done = unsafe { libc::connect(raw, (&raw const address).cast(), size) };
    assert_eq!(done, 0);
    drop(probe);
    limit.rlim_cur = least;
    unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &limit) };
    settle(&mut d.s);
    unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &old) };
    late.set_nonblocking(true).unwrap();
    let got = std::io::Read::read(&mut late, &mut [0; 8]);
    assert_eq!(got.unwrap(), 0, "closed");
    d.ok("Outputs"); // the next ones still work
}

#[test]
fn output_mode_is_asked_for() {
    let mut d = desk();
    d.s.overrides.supported = true;
    let info = d.s.shell.as_ref().unwrap().outputs()[0].info.clone();
    d.s.overrides.connected = vec![info.name.clone()];
    let ask = |d: &mut Desk, mode: Value| {
        d.ask(json!({ "Output": { "output": info.name, "action": { "Mode": { "mode": mode } } } }))
    };
    let (w, h) = (info.mode.width, info.mode.height);
    let same = json!({ "Specific": { "width": w, "height": h, "refresh": 60.06 } });
    let done = json!({ "Ok": { "OutputConfigChanged": "Applied" } });
    assert_eq!(ask(&mut d, same), done);
    let mode = d.s.overrides.modes[0].1.unwrap();
    assert_eq!((mode.width, mode.height, mode.mhz), (w, h, 60_060));
    let missing = json!({ "Specific": { "width": 123, "height": 45, "refresh": null } });
    assert!(ask(&mut d, missing)["Err"].is_string(), "olmayan mod");
    assert_eq!(ask(&mut d, json!("Automatic")), done);
    assert_eq!(d.s.overrides.modes.len(), 1);
    assert_eq!(d.s.overrides.modes[0].1, None);
    assert!(ask(&mut d, json!({ "Specific": {} }))["Err"].is_string());
}
