//! a narrow part of niri's json socket. noctalia learns the `valw` and `nier` windows, the areas
//! and the focused screen from here. only the requests that are used are answered.
//!
//! each line is a json. the reply is `{"Ok": ...}` or `{"Err": "text"}`; after `EventStream`
//! the connection returns to the event stream. nothing waits on reads or writes.

use crate::abi::Source as Wake;
use crate::backend::{Mode, OutputInfo};
use crate::capture::Source;
use crate::config::Action;
use crate::output;
use crate::picker::Kinds;
use crate::screens::Screen;
use crate::server::{Server, Trash};
use crate::stats::now_ns;
use crate::view::{Change, SpaceInfo, View, WindowAct, WindowInfo, diff};
use serde_json::{Value, json};
use std::fs;
use std::io::{self, ErrorKind, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::ptr;

/// `valw` looks at the leading number: the niri version whose format we speak.
const VERSION: &str = concat!("26.04 (Zeppelin ", env!("CARGO_PKG_VERSION"), ")");
const MAX_REQUEST: usize = 64 * 1024;
/// what a listener that doesn't read can keep queued.
const MAX_BACKLOG: usize = 1024 * 1024;
const MAX_CONNECTIONS: usize = 64;
/// requests a connection answers in one turn; the rest wait for later turns.
const MAX_ANSWERS: usize = 4;

#[repr(C)]
struct Door {
    source: Wake,
    server: *mut Server,
    /// so that a waiting connection can be accepted and closed when the file limit is reached.
    spare: Option<fs::File>,
}

/// one connection. its address is fixed: epoll carries it.
#[repr(C)]
struct Conn {
    source: Wake,
    server: *mut Server,
    /// closes at once when dropped; the record itself lives until the running batch of events ends.
    stream: Option<UnixStream>,
    input: Vec<u8>,
    output: Vec<u8>,
    /// waiting for the selector's reply: the `Server::pick` number. no other request is handled
    /// until the reply arrives.
    picking: Option<u64>,
    /// moved to the event stream; no more requests are read.
    streaming: bool,
    /// the other side finished writing; it may keep listening.
    deaf: bool,
    /// epoll'da istenen olaylar.
    events: i32,
}

pub struct Ipc {
    door: Box<Door>,
    listener: UnixListener,
    path: PathBuf,
    #[allow(clippy::vec_box)] // the epoll address is carried: it must not move when the list grows
    conns: Vec<Box<Conn>>,
    /// the last keyboard layout reported to the listeners.
    layout: u32,
}

impl Ipc {
    /// listens alongside the wayland socket.
    pub fn open(server: &mut Server, path: &Path) -> io::Result<Ipc> {
        let _ = fs::remove_file(path); // the Wayland socket's lock is ours: this too comes from a dead one
        let listener = UnixListener::bind(path)?;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
        listener.set_nonblocking(true)?;
        let mut door = Box::new(Door {
            source: Wake { handler: accept },
            server,
            spare: Some(fs::File::open("/dev/null")?),
        });
        server.watch(listener.as_raw_fd(), &mut door.source)?;
        Ok(Ipc {
            door,
            listener,
            path: path.into(),
            conns: Vec::new(),
            layout: 0,
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub(crate) fn is_idle(&self) -> bool {
        !self.conns.iter().any(|c| c.streaming)
    }
}

impl Drop for Ipc {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
        let _ = &self.door;
    }
}

unsafe extern "C" fn accept(source: *mut Wake, _: u32) {
    let server = unsafe { &mut *(*source.cast::<Door>()).server };
    let Some(mut ipc) = server.ipc.take() else {
        return;
    };
    loop {
        let stream = match ipc.listener.accept() {
            Ok((stream, _)) => stream,
            Err(e) if matches!(e.raw_os_error(), Some(libc::EMFILE | libc::ENFILE)) => {
                // left queued, epoll would wake up forever.
                ipc.door.spare = None;
                drop(ipc.listener.accept());
                ipc.door.spare = fs::File::open("/dev/null").ok();
                eprintln!("zeppelin: ipc connection refused: {e}");
                break;
            }
            Err(_) => break,
        };
        if ipc.conns.len() == MAX_CONNECTIONS || stream.set_nonblocking(true).is_err() {
            continue; // closes
        }
        let mut conn = Box::new(Conn {
            source: Wake { handler: ready },
            server,
            stream: Some(stream),
            input: Vec::new(),
            output: Vec::new(),
            picking: None,
            streaming: false,
            deaf: false,
            events: libc::EPOLLIN,
        });
        let fd = conn.fd();
        if server.watch(fd, &mut conn.source).is_ok() {
            ipc.conns.push(conn);
        }
    }
    server.ipc = Some(ipc);
}

unsafe extern "C" fn ready(source: *mut Wake, events: u32) {
    let me = source.cast::<Conn>();
    let server = unsafe { &mut *(*me).server };
    // requests may change the server; the connection stays in the list meanwhile.
    let alive = unsafe { serve(&mut *me, server) };
    let gone = events & (libc::EPOLLHUP | libc::EPOLLERR) as u32 != 0;
    // requests of one that writes and closes at once are also done.
    if !alive || gone && unsafe { !(*me).has_line() } {
        server.drop_conn(me);
    }
}

/// reads, answers the complete lines, writes what it can. `false` if the connection ended.
fn serve(conn: &mut Conn, server: &mut Server) -> bool {
    if conn.stream.is_none() {
        return true; // already released in this event group
    }
    let mut buf = [0u8; 16 * 1024];
    let mut open = true;
    let mut answers = 0;
    // a client that keeps writing must not hold the loop: the rest is read in the next turn.
    for _ in 0..8 {
        while let Some(line) = conn.next_line() {
            conn.answer(server, &line);
            if conn.output.len() > MAX_BACKLOG {
                return false;
            }
            answers += 1;
            if answers == MAX_ANSWERS {
                return conn.settle(true);
            }
        }
        if conn.input.len() > MAX_REQUEST {
            return false;
        }
        let Some(stream) = &mut conn.stream else {
            return true;
        };
        match stream.read(&mut buf) {
            Ok(0) => open = false,
            Ok(_) if conn.streaming => continue, // what the listener writes is read and thrown away
            Ok(n) => {
                conn.input.extend(&buf[..n]);
                continue;
            }
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(e) => open &= e.kind() == ErrorKind::WouldBlock,
        }
        break;
    }
    if !open && !conn.input.is_empty() {
        // some clients close writing without a line ending too.
        let line = std::mem::take(&mut conn.input);
        conn.answer(server, &line);
    }
    conn.settle(open)
}

impl Conn {
    fn fd(&self) -> i32 {
        self.stream.as_ref().map_or(-1, |s| s.as_raw_fd())
    }

    /// there is a full line waiting to be answered.
    fn has_line(&self) -> bool {
        self.picking.is_none() && self.input.contains(&b'\n')
    }

    fn next_line(&mut self) -> Option<Vec<u8>> {
        let end = self.input.iter().position(|&b| b == b'\n')?;
        if self.picking.is_some() {
            return None;
        }
        Some(self.input.drain(..=end).collect())
    }

    /// end of the turn: sends the replies. `true` if the connection will live on.
    fn settle(&mut self, open: bool) -> bool {
        self.deaf |= !open;
        let sent = self.flush();
        if !sent {
            self.output.clear(); // no reader
        }
        self.has_line()
            || sent && (open || self.streaming || self.picking.is_some() || !self.output.is_empty())
    }

    fn put(&mut self, v: &Value) {
        // writing to memory can't fail.
        let _ = serde_json::to_writer(&mut self.output, v);
        self.output.push(b'\n');
    }

    fn answer(&mut self, server: &mut Server, line: &[u8]) {
        if self.streaming || line.iter().all(u8::is_ascii_whitespace) {
            return;
        }
        let me: *const Conn = self;
        let request = serde_json::from_slice::<Value>(line);
        if let Some(kinds) = request.as_ref().ok().and_then(picks) {
            if server.picker.is_open() {
                self.put(&json!({ "Ok": picked(server, kinds, None) }));
            } else {
                let done = move |server: &mut Server, s| answer_pick(server, me, kinds, s);
                self.picking = Some(server.pick(kinds, done));
            }
            return;
        }
        let reply = match request {
            Ok(request) => handle(server, &request),
            Err(e) => Err(format!("bad request: {e}")),
        };
        let stream = matches!(&reply, Ok(Reply::Stream));
        self.put(&match reply {
            Ok(Reply::Value(v)) => json!({ "Ok": v }),
            Ok(Reply::Stream) => json!({ "Ok": "Handled" }),
            Err(e) => json!({ "Err": e }),
        });
        if stream {
            self.streaming = true;
            self.input.clear();
            for v in replay(server) {
                self.put(&v);
            }
        }
    }

    /// sends what can go; asks `EPOLLOUT` for the rest. `false` if the connection dropped.
    fn flush(&mut self) -> bool {
        let mut done = 0;
        while let Some(stream) = self.stream.as_mut().filter(|_| done < self.output.len()) {
            match stream.write(&self.output[done..]) {
                Ok(0) => return false,
                Ok(n) => done += n,
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                Err(_) => return false,
            }
        }
        self.output.drain(..done);
        // a read side that is closed would wake epoll forever if asked for.
        let read = if self.deaf { 0 } else { libc::EPOLLIN };
        // for a request read but not yet answered epoll doesn't wake; writability wakes it.
        let write = if self.output.is_empty() && !self.has_line() {
            0
        } else {
            libc::EPOLLOUT
        };
        if read | write != self.events {
            self.events = read | write;
            let mut ev = libc::epoll_event {
                events: self.events as u32,
                u64: &raw mut self.source as u64,
            };
            let epfd = unsafe { (*self.server).core.epfd };
            unsafe { libc::epoll_ctl(epfd, libc::EPOLL_CTL_MOD, self.fd(), &mut ev) };
        }
        self.output.len() <= MAX_BACKLOG
    }
}

impl Server {
    fn drop_conn(&mut self, conn: *mut Conn) {
        let Some(ipc) = &mut self.ipc else { return };
        let at = ipc
            .conns
            .iter()
            .position(|c| std::ptr::eq(&raw const **c, conn));
        if let Some(at) = at {
            let mut conn = ipc.conns.swap_remove(at);
            let picking = conn.picking.take();
            conn.stream = None; // the epoll registration goes with it
            // it may be in line in the running batch of events; the memory is freed later.
            self.trash.push(Trash::Held(conn));
            if let Some(serial) = picking {
                self.cancel_pick(serial);
            }
        }
    }

    /// sends the events to all listeners; drops the ones that can't keep up.
    pub(crate) fn broadcast(&mut self, events: &[Value]) {
        let Some(ipc) = self.ipc.as_mut().filter(|_| !events.is_empty()) else {
            return;
        };
        let mut lost = Vec::new();
        for c in ipc.conns.iter_mut().filter(|c| c.streaming) {
            for e in events {
                c.put(e);
            }
            if !c.flush() {
                lost.push(&raw mut **c);
            }
        }
        for c in lost {
            self.drop_conn(c);
        }
    }

    /// turns the changed part of the summary into events and sends them.
    pub(crate) fn publish_ipc(&mut self, old: &View, new: &View) {
        let mut events: Vec<Value> = diff(old, new).iter().map(event).collect();
        let layout = self.seat.as_ref().map_or(0, |s| s.keyboard.layout());
        if let Some(ipc) = &mut self.ipc
            && std::mem::replace(&mut ipc.layout, layout) != layout
        {
            events.push(json!({ "KeyboardLayoutSwitched": { "idx": layout } }));
        }
        self.broadcast(&events);
    }
}

fn picks(request: &Value) -> Option<Kinds> {
    match request.as_str()? {
        "PickWindow" => Some(Kinds::Windows),
        "PickCapture" => Some(Kinds::All),
        _ => None,
    }
}

/// the selection's form in the reply; null if cancelled.
fn picked(server: &Server, kinds: Kinds, source: Option<Source>) -> Value {
    match kinds {
        Kinds::Windows => {
            let view = View::of(server);
            let picked = source.and_then(|s| match s {
                Source::Window(id) => view.window(id).map(window),
                Source::Output(_) => None,
            });
            json!({ "PickedWindow": picked })
        }
        Kinds::All => {
            let shell = server.shell.as_ref();
            let name = source.and_then(|s| match s {
                Source::Output(id) => Some(format!("Monitor: {}", shell?.screen(id)?.info.name)),
                Source::Window(id) => Some(format!("Window: {id}")),
            });
            json!({ "PickedCapture": name })
        }
    }
}

/// the user picked or cancelled.
fn answer_pick(server: &mut Server, conn: *const Conn, kinds: Kinds, source: Option<Source>) {
    if kinds == Kinds::All {
        server.picked = source.map(|s| (s, now_ns()));
    }
    let reply = picked(server, kinds, source);
    let conns = server.ipc.iter_mut().flat_map(|i| &mut i.conns);
    if let Some(c) = conns.into_iter().find(|c| ptr::eq(&raw const ***c, conn)) {
        c.picking = None;
        c.put(&json!({ "Ok": reply }));
        c.flush(); // if it dropped, epoll reports it
    }
}

enum Reply {
    Value(Value),
    Stream,
}

fn not_supported() -> Result<Reply, String> {
    Err("not supported by Zeppelin yet".into())
}

fn handle(server: &mut Server, request: &Value) -> Result<Reply, String> {
    if let Some(action) = request.get("Action") {
        return act(server, action).map(|()| Reply::Value("Handled".into()));
    }
    // ours: `zeppelin brightness`.
    if let Some(o) = request.get("Brightness") {
        let name = o.get("output").and_then(Value::as_str);
        let percent = o.get("percent").and_then(Value::as_u64);
        let (name, percent) = name.zip(percent).ok_or("missing output or percent")?;
        let set = server.set_brightness(name, percent.min(100) as u8)?;
        return Ok(Reply::Value(json!(set)));
    }
    // ours: `zeppelin driver`. whoever asks has tested it first.
    if let Some(d) = request.get("Driver") {
        let path = d
            .as_str()
            .map(|p| &*Box::leak(PathBuf::from(p).into_boxed_path()));
        server.new_driver = Some(path);
        server.core.dirty = 1;
        return Ok(Reply::Value(json!("Handled")));
    }
    let view = || View::of(server);
    if let Some(o) = request.get("Output") {
        let name = o.get("output").and_then(Value::as_str);
        let name = name.ok_or("missing output")?;
        if !server.overrides.supported {
            return not_supported();
        }
        let action = o.get("action");
        let mode = action.and_then(|a| a.get("Mode")?.get("mode"));
        let known = match (action.and_then(Value::as_str), mode) {
            (Some("On"), _) => server.overrides.set(name, true),
            (Some("Off"), _) => server.overrides.set(name, false),
            (_, Some(m)) if m == "Automatic" => server.overrides.set_mode(name, None),
            (_, Some(m)) => {
                let m = m.get("Specific").ok_or("bad mode")?;
                let size = |key: &str| {
                    let v = m.get(key).and_then(Value::as_u64)?;
                    u32::try_from(v).ok().filter(|v| (1..=16384).contains(v))
                };
                let (width, height) = size("width").zip(size("height")).ok_or("bad mode")?;
                let hz = m.get("refresh").and_then(Value::as_f64).unwrap_or(0.0);
                let mode = Mode {
                    width,
                    height,
                    mhz: (hz.clamp(0.0, 1000.0) * 1000.0).round() as u32,
                };
                // an unknown mode must not silently turn into another one.
                let infos = server
                    .shell
                    .iter()
                    .flat_map(|s| s.outputs())
                    .map(|s| &s.info);
                let mine = infos.filter(|i| i.name.eq_ignore_ascii_case(name));
                let has = |i: &OutputInfo| {
                    let mut all = i.modes.iter();
                    all.any(|m| (m.width, m.height) == (width, height))
                };
                if mine.clone().next().is_some() && !mine.clone().any(has) {
                    return Err(format!("{name} has no {width}x{height} mode"));
                }
                server.overrides.set_mode(name, Some(mode))
            }
            _ => return not_supported(),
        };
        server.core.dirty = 1;
        let result = if known { "Applied" } else { "OutputWasMissing" };
        return Ok(Reply::Value(json!({ "OutputConfigChanged": result })));
    }
    let reply = match request.as_str().unwrap_or_default() {
        "Version" => json!({ "Version": VERSION }),
        // ours: `zeppelin unlock`.
        // ours: `zeppelin debug`.
        "BrightnessList" => server.brightness_list(),
        "GpuKind" => json!(server.gpu_kind),
        "DebugPanel" => {
            server.toggle_debug();
            json!("Handled")
        }
        // ours: `zeppelin debug --text`.
        "DebugWatch" => {
            server.watch_debug();
            json!("Handled")
        }
        "DebugText" => json!(server.debug_text()?),
        "Unlock" => {
            server.rescue_lock()?;
            json!("Handled")
        }
        "Outputs" => {
            let screens = server.shell.iter().flat_map(|s| s.outputs());
            let one = |s: &Screen| (s.info.name.clone(), output::describe(s));
            json!({ "Outputs": screens.map(one).collect::<serde_json::Map<_, _>>() })
        }
        "FocusedOutput" => {
            let shell = server.shell.as_ref();
            let screen = shell.and_then(|s| s.screen(s.active_output()?));
            json!({ "FocusedOutput": screen.map(output::describe) })
        }
        "Workspaces" => json!({ "Workspaces": spaces(&view().spaces) }),
        "Windows" => json!({ "Windows": windows(&view().windows) }),
        "FocusedWindow" => {
            let v = view();
            let w = v.focused.and_then(|id| v.window(id));
            json!({ "FocusedWindow": w.map(window) })
        }
        "KeyboardLayouts" => json!({ "KeyboardLayouts": layouts(server) }),
        "OverviewState" => json!({ "OverviewState": { "is_open": view().overview } }),
        "EventStream" => return Ok(Reply::Stream),
        _ => return not_supported(),
    };
    Ok(Reply::Value(reply))
}

fn act(server: &mut Server, action: &Value) -> Result<(), String> {
    let all = action.as_object().ok_or("bad action")?;
    let (name, args) = all.iter().next().ok_or("bad action")?;
    // no number given: the focused window.
    let window = |server: &Server| {
        let id = args.get("id").and_then(Value::as_u64);
        id.or_else(|| View::of(server).focused)
            .ok_or("no such window")
    };
    let on_window = |server: &mut Server, act: WindowAct| {
        let id = window(server)?;
        let done = server.act_on(id, act);
        done.then_some(()).ok_or("no such window".to_owned())
    };
    match name.as_str() {
        "Quit" => server.core.quit = 1,
        "FocusWindow" => on_window(server, WindowAct::Activate)?,
        "CloseWindow" => on_window(server, WindowAct::Close)?,
        "FullscreenWindow" => {
            let id = window(server)?;
            let on = View::of(server).window(id).is_some_and(|w| w.fullscreen);
            on_window(server, WindowAct::Fullscreen(!on))?;
        }
        "MaximizeColumn" => {
            server.act(&Action::MaximizeColumn);
        }
        "FocusWorkspace" => {
            let to = args.get("reference").ok_or("missing reference")?;
            if let Some(id) = to.get("Id").and_then(Value::as_u64) {
                let done = server.show_space(id);
                return done.then_some(()).ok_or("no such workspace".into());
            }
            let index = to.get("Index").and_then(Value::as_u64);
            let index = index.ok_or("no such workspace")?.max(1);
            server.act(&Action::FocusWorkspace(index as usize));
        }
        "Spawn" => {
            let all = args.get("command").and_then(Value::as_array);
            let words = all.into_iter().flatten().filter_map(Value::as_str);
            let argv: Vec<String> = words.map(str::to_owned).collect();
            if argv.is_empty() {
                return Err("empty command".into());
            }
            server.with_binds(|binds, server| binds.spawn_untrusted(server, &argv));
        }
        "SpawnSh" => {
            let line = args.get("command").and_then(Value::as_str);
            let line = line.ok_or("empty command")?;
            let argv = ["sh", "-c", line].map(str::to_owned);
            server.with_binds(|binds, server| binds.spawn_untrusted(server, &argv));
        }
        "SwitchLayout" => {
            let to = args.get("layout").ok_or("missing layout")?;
            let step = match to.as_str() {
                Some("Next") => Ok(1),
                Some("Prev") => Ok(-1),
                _ => Err(to
                    .get("Index")
                    .and_then(Value::as_u64)
                    .ok_or("bad layout")?),
            };
            server.with_seat(|seat, server| seat.switch_layout(server, step));
        }
        // inside niri the screen belongs to the outer compositor; this has no effect.
        "PowerOnMonitors" => server.set_power(true),
        "PowerOffMonitors" => server.set_power(false),
        "MoveWindowToWorkspace" | "MoveColumnToWorkspace" => {
            let to = args.get("reference").and_then(|r| r.get("Index"));
            let index = to.and_then(Value::as_u64).ok_or("missing index")?;
            server.act(&Action::MoveToWorkspace(index.max(1) as usize));
        }
        name => {
            // if it was asked for another window, it doesn't apply to the focused one.
            let other = window(server).is_ok_and(|id| View::of(server).focused != Some(id));
            let action = crate::config::named_action(name).filter(|_| !other);
            match action {
                Some(Action::Unsupported(_)) | None => return not_supported().map(|_| ()),
                Some(action) => server.act(&action),
            };
        }
    }
    Ok(())
}

// ---- JSON ----

/// empty text means not given.
fn text(s: &str) -> Value {
    if s.is_empty() { Value::Null } else { s.into() }
}

fn place(w: &WindowInfo) -> Value {
    let [x, y, width, height] = w.rect;
    json!({
        "pos_in_scrolling_layout": w.column.map(|(c, row)| [c + 1, row + 1]),
        "tile_size": [width, height],
        "window_size": [width as i32, height as i32],
        "tile_pos_in_workspace_view": w.column.is_none().then_some([x, y]),
        "window_offset_in_tile": [0.0, 0.0],
    })
}

fn stamp(at: Option<std::time::Duration>) -> Value {
    at.map_or(
        Value::Null,
        |t| json!({ "secs": t.as_secs(), "nanos": t.subsec_nanos() }),
    )
}

fn window(w: &WindowInfo) -> Value {
    json!({
        "id": w.id,
        "title": text(&w.title),
        "app_id": text(&w.app_id),
        "pid": (w.pid > 0).then_some(w.pid),
        "workspace_id": w.space,
        "is_focused": w.focused,
        "is_floating": w.column.is_none(),
        "is_urgent": false,
        "layout": place(w),
        "focus_timestamp": stamp(w.focused_at),
    })
}

fn windows(all: &[WindowInfo]) -> Value {
    all.iter().map(window).collect()
}

fn spaces(all: &[SpaceInfo]) -> Value {
    let one = |s: &SpaceInfo| {
        json!({
            "id": s.id,
            "idx": s.index,
            "name": null,
            "output": s.output.as_ref().map(|o| &o.1),
            "is_urgent": false,
            "is_active": s.active,
            "is_focused": s.focused,
            "active_window_id": s.active_window,
        })
    };
    all.iter().map(one).collect()
}

fn layouts(server: &Server) -> Value {
    let k = server.seat.as_ref().map(|s| &s.keyboard);
    json!({
        "names": k.map_or_else(Vec::new, |k| k.layout_names()),
        "current_idx": k.map_or(0, |k| k.layout()),
    })
}

/// the full state for a client that just joined the stream.
fn replay(server: &mut Server) -> Vec<Value> {
    let view = server.published();
    let layout = server.seat.as_ref().map_or(0, |s| s.keyboard.layout());
    if let Some(ipc) = server.ipc.as_mut().filter(|i| i.is_idle()) {
        ipc.layout = layout;
    }
    vec![
        json!({ "WorkspacesChanged": { "workspaces": spaces(&view.spaces) } }),
        json!({ "WindowsChanged": { "windows": windows(&view.windows) } }),
        json!({ "KeyboardLayoutsChanged": { "keyboard_layouts": layouts(server) } }),
        json!({ "OverviewOpenedOrClosed": { "is_open": view.overview } }),
        json!({ "ConfigLoaded": { "failed": false } }),
    ]
}

fn event(c: &Change) -> Value {
    match c {
        Change::Spaces(all) => json!({ "WorkspacesChanged": { "workspaces": spaces(all) } }),
        Change::Window(w) => json!({ "WindowOpenedOrChanged": { "window": window(w) } }),
        Change::Closed(id) => json!({ "WindowClosed": { "id": id } }),
        Change::Layouts(all) => {
            let all: Vec<Value> = all.iter().map(|w| json!([w.id, place(w)])).collect();
            json!({ "WindowLayoutsChanged": { "changes": all } })
        }
        Change::SpaceActivated(id, focused) => {
            json!({ "WorkspaceActivated": { "id": id, "focused": focused } })
        }
        Change::SpaceWindow(id, w) => json!({
            "WorkspaceActiveWindowChanged": { "workspace_id": id, "active_window_id": w }
        }),
        Change::Overview(open) => json!({ "OverviewOpenedOrClosed": { "is_open": open } }),
        Change::Focus(id) => json!({ "WindowFocusChanged": { "id": id } }),
        Change::FocusTime(id, at) => json!({
            "WindowFocusTimestampChanged": { "id": id, "focus_timestamp": stamp(*at) }
        }),
    }
}
