//! `ext_image_copy_capture`: draws the image of a screen or a window into the client's buffer.
//! drawing runs after the frame on screen, and only happens when something changed.
//!
//! sessions and frame objects are kept here by number; the data of the protocol object is that number.

use crate::abi::*;
use crate::asm::*;
use crate::compose::{BACKGROUND, window_pieces, window_size};
use crate::pacing;
use crate::permit::Cap;
use crate::proto::*;
use crate::screens::OutputId;
use crate::server::{Server, add_object, event, server_of};
use crate::shm::{self, ARGB8888, XRGB8888};
use crate::stats::now_ns;
use crate::vk::import::Imported;
use crate::vk::shot::{Canvas, Shot};
use crate::vk::{Draw, Gpu, Upload};
use ash::vk;
use std::ffi::CStr;
use std::ptr;
use std::rc::Rc;
use std::sync::Arc;

/// `ext_image_copy_capture_frame_v1.failure_reason`
#[derive(Clone, Copy, PartialEq)]
enum Reason {
    Unknown,
    Constraints,
    Stopped,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    Output(OutputId),
    /// `Shell`'s window number.
    Window(u64),
}

impl Source {
    /// the bit in the source object's data that tells screens from windows.
    const OUTPUT: u64 = 1 << 63;

    fn from(data: u64) -> Source {
        match data & Source::OUTPUT {
            0 => Source::Window(data),
            _ => Source::Output(OutputId(data as u32)),
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum State {
    /// waiting for the user's permission.
    Asking,
    Live,
    Stopped,
}

struct Session {
    serial: u64,
    client: *mut Client,
    id: u32,
    source: Source,
    cursors: bool,
    /// opened by the selection in the picker, without asking.
    picked: bool,
    state: State,
    /// reported size; zero if not reported yet.
    size: (u32, u32),
    /// the area that changed since the last frame given.
    changed: Rect,
    /// at least one frame was given.
    seen: bool,
    served_ns: u64,
    /// last seen draws for window capture: its place and the content version.
    last: Vec<(Rect, (u64, u64))>,
    /// a client's image for SHM is first drawn here.
    readback: Option<Rc<Canvas>>,
}

#[derive(Clone, Copy, PartialEq)]
enum Stage {
    New,
    /// waiting for the content to change.
    Waiting,
    /// GPU'da.
    Flying,
    Done,
}

struct Frame {
    serial: u64,
    session: u64,
    client: *mut Client,
    id: u32,
    /// Sahibiyiz; verilmediyse null.
    buffer: *mut Buffer,
    /// the area the client asked to be updated.
    damage: Rect,
    stage: Stage,
}

/// the capture in progress being drawn.
struct Flight {
    frame: u64,
    session: u64,
    client: *mut Client,
    /// we own it; null if the client died.
    buffer: *mut Buffer,
    canvas: Rc<Canvas>,
    area: Rect,
    /// damage to report to the client.
    damage: Rect,
}

#[derive(Default)]
pub struct Captures {
    last: u64,
    sessions: Vec<Session>,
    frames: Vec<Frame>,
    flights: Vec<Flight>,
    /// our last frame reached the screen late: captures get sparser.
    pub late: bool,
}

/// the frame's draw list and changed area; with and without the cursor.
pub(crate) struct Picture<'a> {
    pub draws: &'a [(Draw, Option<vk::Image>)],
    pub damage: Rect,
    /// how many draws at the end are the cursor.
    pub cursors: usize,
    pub damage_without_cursor: Rect,
}

/// the area of changed, added and removed parts.
fn window_damage(old: &[(Rect, (u64, u64))], new: &[(Rect, (u64, u64))]) -> Rect {
    let only = |a: &[(Rect, (u64, u64))], b: &[(Rect, (u64, u64))]| {
        let gone = a.iter().filter(|x| !b.contains(x));
        gone.fold(Rect::default(), |all, x| union(&all, &x.0))
    };
    union(&only(old, new), &only(new, old))
}

fn is_empty(r: &Rect) -> bool {
    r.x1 >= r.x2 || r.y1 >= r.y2
}

fn whole((w, h): (u32, u32)) -> Rect {
    Rect {
        x1: 0,
        y1: 0,
        x2: w as i32,
        y2: h as i32,
    }
}

fn union(a: &Rect, b: &Rect) -> Rect {
    let mut out = Rect::default();
    unsafe { zp_rect_union(&mut out, a, b) };
    out
}

fn retain(b: *mut Buffer) -> *mut Buffer {
    if let Some(b) = unsafe { b.as_mut() } {
        b.refs += 1;
    }
    b
}

fn release(b: *mut Buffer) {
    if !b.is_null() {
        unsafe { zp_buffer_unref(b) };
    }
}

impl Captures {
    fn next(&mut self) -> u64 {
        self.last += 1;
        self.last
    }

    /// a capture is running; moving content is expected.
    pub(crate) fn is_active(&self) -> bool {
        !self.sessions.is_empty()
    }

    pub fn sessions(&self) -> usize {
        self.sessions.len()
    }

    /// numbers of the windows being captured.
    pub(crate) fn windows(&self) -> impl Iterator<Item = u64> {
        let live = self.sessions.iter().filter(|s| s.state == State::Live);
        live.filter_map(|s| match s.source {
            Source::Window(n) => Some(n),
            Source::Output(_) => None,
        })
    }

    fn session(&mut self, serial: u64) -> Option<&mut Session> {
        self.sessions.iter_mut().find(|s| s.serial == serial)
    }

    fn frame(&mut self, serial: u64) -> Option<&mut Frame> {
        self.frames.iter_mut().find(|f| f.serial == serial)
    }

    /// ends the session's pending frames with `reason`; if `only` is given, only for that one.
    /// uymayan arabellekleri.
    fn fail_waiting(&mut self, session: u64, reason: Reason, keep: impl Fn(&Buffer) -> bool) {
        for f in &mut self.frames {
            let waiting = f.session == session && f.stage == Stage::Waiting;
            if waiting && !unsafe { f.buffer.as_ref() }.is_some_and(&keep) {
                fail(f, reason);
            }
        }
    }

    pub(crate) fn forget_client(&mut self, c: *mut Client) {
        self.sessions.retain(|s| s.client != c);
        self.frames.retain(|f| {
            if f.client == c {
                release(f.buffer);
            }
            f.client != c
        });
        // the gpu may still be writing the target: `canvas` stays until the work is done.
        for f in self.flights.iter_mut().filter(|f| f.client == c) {
            release(std::mem::replace(&mut f.buffer, ptr::null_mut()));
        }
    }
}

fn fail(f: &mut Frame, reason: Reason) {
    f.stage = Stage::Done;
    let ev = ev::ext_image_copy_capture_frame_v1::FAILED;
    unsafe { event(f.client, f.id, ev, &[(reason as u32).into()]) };
}

/// the target's format: SHM or a dmabuf that can be drawn to.
fn accepts(server: &Server, b: &Buffer, (w, h): (u32, u32)) -> bool {
    if (b.width as u32, b.height as u32) != (w, h) {
        return false;
    }
    let Some(image) = (unsafe { b.image.cast::<Imported>().as_ref() }) else {
        return shm::is_writable(b);
    };
    let a = &image.attributes;
    let targets = server.dmabuf.as_ref().map_or(&[][..], |d| d.targets());
    targets.contains(&(a.format, a.modifier))
}

fn size_of(server: &Server, source: Source) -> Option<(u32, u32)> {
    let shell = server.shell.as_ref()?;
    match source {
        Source::Output(id) => {
            let (w, h) = shell.screen(id)?.size();
            Some((w as u32, h as u32))
        }
        // if there's no content yet or any more, the size is unknown but the window is alive.
        Source::Window(n) => Some(window_size(shell.numbered(n)?).unwrap_or((0, 0))),
    }
}

unsafe fn announce(server: &Server, c: *mut Client, id: u32, (w, h): (u32, u32)) {
    use ev::ext_image_copy_capture_session_v1 as session;
    unsafe {
        event(c, id, session::BUFFER_SIZE, &[w.into(), h.into()]);
        for format in [XRGB8888, ARGB8888] {
            event(c, id, session::SHM_FORMAT, &[format.into()]);
        }
        if let Some(d) = server.dmabuf.as_ref().filter(|d| !d.targets().is_empty()) {
            let device = d.device().to_ne_bytes();
            event(c, id, session::DMABUF_DEVICE, &[bytes(&device)]);
            let mut formats: Vec<u32> = d.targets().iter().map(|t| t.0).collect();
            formats.dedup();
            for format in formats {
                let mine = d.targets().iter().filter(|t| t.0 == format);
                let modifiers: Vec<u8> = mine.flat_map(|t| t.1.to_ne_bytes()).collect();
                let args = [format.into(), bytes(&modifiers)];
                event(c, id, session::DMABUF_FORMAT, &args);
            }
        }
        event(c, id, session::DONE, &[]);
    }
}

fn bytes(data: &[u8]) -> Arg {
    Arg {
        v: data.as_ptr() as u64,
        len: data.len() as u64,
    }
}

impl Server {
    fn stop_session(&mut self, serial: u64) {
        let Some(s) = self.captures.session(serial) else {
            return;
        };
        if s.state != State::Stopped {
            s.state = State::Stopped;
            s.readback = None;
            let ev = ev::ext_image_copy_capture_session_v1::STOPPED;
            unsafe { event(s.client, s.id, ev, &[]) };
        }
        self.captures
            .fail_waiting(serial, Reason::Stopped, |_| false);
    }

    /// per frame: tells sessions whose size changed or whose source is gone.
    pub(crate) fn step_captures(&mut self) {
        let live = |s: &&Session| s.state == State::Live;
        let all = self.captures.sessions.iter().filter(live);
        let all: Vec<_> = all.map(|s| (s.serial, s.source, s.size)).collect();
        for (serial, source, old) in all {
            let Some(size) = size_of(self, source) else {
                self.stop_session(serial);
                continue;
            };
            if size == old || size.0 == 0 || size.1 == 0 {
                continue;
            }
            let Some(s) = self.captures.session(serial) else {
                continue;
            };
            (s.size, s.seen, s.readback) = (size, false, None);
            let (c, id) = (s.client, s.id);
            unsafe { announce(self, c, id, size) };
            let mut captures = std::mem::take(&mut self.captures);
            captures.fail_waiting(serial, Reason::Constraints, |b| accepts(self, b, size));
            self.captures = captures;
        }
    }

    /// prepares the draws of the pending frames. the gpu must be idle. windows are captured in
    /// their own screen's frame; hidden ones in the first screen's.
    pub(crate) fn plan_captures(
        &mut self,
        output: OutputId,
        gpu: &Arc<Gpu>,
        p: &Picture,
        uploads: &mut Vec<Upload>,
    ) -> Vec<Shot> {
        let mut captures = std::mem::take(&mut self.captures);
        let mut shots = Vec::new();
        let mut wake: Option<u64> = None;
        let now = now_ns();
        let (late, serials) = (
            captures.late,
            captures
                .sessions
                .iter()
                .map(|s| s.serial)
                .collect::<Vec<_>>(),
        );
        for serial in serials {
            let waiting = |f: &&mut Frame| f.session == serial && f.stage == Stage::Waiting;
            let Some(s) = captures.sessions.iter_mut().find(|s| s.serial == serial) else {
                continue;
            };
            if s.state != State::Live || s.size.0 == 0 {
                continue;
            }
            let mine = match s.source {
                Source::Output(id) => id,
                Source::Window(n) => self.capture_output(n).unwrap_or(output),
            };
            if mine != output {
                continue;
            }
            let pieces: Vec<(Draw, Option<vk::Image>)>;
            let (draws, news) = match s.source {
                Source::Output(_) if s.cursors => (p.draws, p.damage),
                Source::Output(_) => {
                    let n = p.draws.len() - p.cursors;
                    (&p.draws[..n], p.damage_without_cursor)
                }
                // a window behind the lock screen must not leak out; the screen capture sees the lock.
                Source::Window(_) if self.lock.is_locked() => continue,
                Source::Window(n) => {
                    let Some(w) = self.shell.as_ref().and_then(|s| s.numbered(n)) else {
                        continue; // becomes `stopped` at the next step
                    };
                    let all = window_pieces(self, gpu, w, s.size, s.cursors, uploads);
                    if window_size(w) != Some(s.size) {
                        self.core.dirty = 1; // the new size is reported at the next step
                        continue;
                    }
                    let now: Vec<_> = all.iter().map(|p| (p.draw.bounds(), p.version)).collect();
                    let news = window_damage(&s.last, &now);
                    s.last = now;
                    pieces = all.into_iter().map(|p| (p.draw, p.image)).collect();
                    (&pieces[..], news)
                }
            };
            let all = whole(s.size);
            // the parts of columns overflowing the screen may also change in places that aren't visible.
            let mut seen_news = Rect::default();
            unsafe { zp_rect_intersect(&mut seen_news, &news, &all) };
            s.changed = union(&s.changed, &seen_news);
            let changed = if s.seen { s.changed } else { all };
            let Some(f) = captures.frames.iter_mut().find(waiting) else {
                continue;
            };
            if is_empty(&changed) {
                continue;
            }
            if s.seen
                && let Some(left) = pacing::capture_rest(now.saturating_sub(s.served_ns), late)
            {
                wake = Some(wake.map_or(left, |w| w.min(left)));
                continue;
            }
            let buffer = unsafe { &*f.buffer };
            if !accepts(self, buffer, s.size) {
                fail(f, Reason::Constraints);
                continue;
            }
            let mut area = union(&changed, &f.damage);
            unsafe { zp_rect_intersect(&mut area, &area.clone(), &all) };
            let canvas = match unsafe { buffer.image.cast::<Imported>().as_ref() } {
                Some(image) => image.target(gpu),
                None => match &s.readback {
                    Some(c) => Ok(c.clone()),
                    None => {
                        area = all;
                        let new = Canvas::readback(gpu, s.size.0, s.size.1).map(Rc::new);
                        s.readback = new.as_ref().ok().cloned();
                        new
                    }
                },
            };
            let canvas = match canvas {
                Ok(c) => c,
                Err(e) => {
                    eprintln!("zeppelin: cannot capture: {e}");
                    fail(f, Reason::Unknown);
                    continue;
                }
            };
            let mut shot = Shot::new(&canvas, area, area == all);
            if matches!(s.source, Source::Output(_)) {
                shot.clear = BACKGROUND;
            }
            for (draw, image) in draws {
                shot.draws.push(*draw);
                if let Some(i) = image
                    && !shot.foreign.contains(i)
                {
                    shot.foreign.push(*i);
                }
            }
            shots.push(shot);
            f.stage = Stage::Flying;
            (s.changed, s.seen, s.served_ns) = (Rect::default(), true, now);
            captures.flights.push(Flight {
                frame: f.serial,
                session: serial,
                client: s.client,
                buffer: retain(f.buffer),
                canvas,
                area,
                damage: changed,
            });
        }
        self.captures = captures;
        if let Some(ns) = wake {
            self.wake_in(ns);
        }
        shots
    }

    /// which screen's frame carries the window's capture?
    fn capture_output(&self, window: u64) -> Option<OutputId> {
        let shell = self.shell.as_ref()?;
        let own = shell.numbered(window).and_then(|w| shell.output_of(w));
        own.or_else(|| shell.outputs().first().map(|s| s.id))
    }

    /// the captures' gpu work is done: clients may read.
    pub fn finish_captures(&mut self) {
        for flight in std::mem::take(&mut self.captures.flights) {
            let written = self.deliver(&flight);
            if let Some(f) = self.captures.frame(flight.frame).filter(|_| written) {
                ready(f, &flight.damage);
            }
            release(flight.buffer);
        }
    }

    /// the final copy of the pixels for an SHM target; `false` if the client was dropped.
    fn deliver(&mut self, flight: &Flight) -> bool {
        let Some(b) = (unsafe { flight.buffer.as_ref() }) else {
            return false;
        };
        let Some(pixels) = flight.canvas.pixels() else {
            return true;
        };
        let (a, stride) = (&flight.area, flight.canvas.width as usize * 4);
        let row = (a.x2 - a.x1) as usize * 4;
        let copied = shm::write_guarded(b, |out| {
            for y in a.y1 as usize..a.y2 as usize {
                let (from, to) = (y * stride, y * b.stride as usize);
                let x = a.x1 as usize * 4;
                let line = &pixels[from + x..][..row];
                unsafe { ptr::copy_nonoverlapping(line.as_ptr(), out.add(to + x), row) };
            }
        });
        if copied.is_err() {
            shm::report_fault(b);
        }
        copied.is_ok()
    }

    /// the gpu device is lost: running captures are drawn again from scratch on the new device.
    pub(crate) fn captures_lost(&mut self) {
        for flight in std::mem::take(&mut self.captures.flights) {
            release(flight.buffer);
            if let Some(f) = self.captures.frame(flight.frame) {
                f.stage = Stage::Waiting;
            }
            if let Some(s) = self.captures.session(flight.session) {
                s.seen = false;
            }
        }
        for s in &mut self.captures.sessions {
            s.readback = None;
        }
    }
}

fn ready(f: &mut Frame, d: &Rect) {
    use ev::ext_image_copy_capture_frame_v1 as frame;
    f.stage = Stage::Done;
    let now = now_ns();
    let (s, ns) = (now / 1_000_000_000, now % 1_000_000_000);
    let time = [(s >> 32) as u32, s as u32, ns as u32].map(Arg::from);
    let damage = [d.x1, d.y1, d.x2 - d.x1, d.y2 - d.y1].map(Arg::from);
    unsafe {
        event(f.client, f.id, frame::TRANSFORM, &[0u32.into()]);
        event(f.client, f.id, frame::DAMAGE, &damage);
        event(f.client, f.id, frame::PRESENTATION_TIME, &time);
        event(f.client, f.id, frame::READY, &[]);
    }
}

// ---- istekler ----

unsafe fn error(c: *mut Client, id: u32, code: u32, msg: &CStr) -> i32 {
    unsafe { zp_post_error(c, id, code, msg.as_ptr()) }
}

unsafe fn data(c: *mut Client, id: u32) -> u64 {
    unsafe { (*zp_object_get(c, id)).data }
}

pub(crate) unsafe extern "C" fn output_source(c: *mut Client, _: u32, args: *const Arg) -> i32 {
    unsafe {
        let output = (*args.add(1)).len | Source::OUTPUT;
        match add_object(c, (*args).v as u32, &EXT_IMAGE_CAPTURE_SOURCE_V1, 1, output) {
            Ok(()) => 0,
            Err(e) => e,
        }
    }
}

/// the portal captures the source the user just picked in the picker, without asking. browsers
/// open a separate session for preview and streaming: the time restarts when the session closes.
fn portal_may(server: &Server, c: *mut Client, source: Source) -> bool {
    const PORTAL: &str = "xdg-desktop-portal-wlr/xdg-desktop-portal-wlr";
    const VALID_NS: u64 = 60_000_000_000;
    let fresh = |&(s, at): &(Source, u64)| s == source && now_ns().saturating_sub(at) < VALID_NS;
    server.identity(c).program == PORTAL && server.picked.as_ref().is_some_and(fresh)
}

/// from an item in the window list; the session ends at once if the window closed.
pub(crate) unsafe extern "C" fn window_source(c: *mut Client, _: u32, args: *const Arg) -> i32 {
    unsafe {
        let window = data(c, (*args.add(1)).v as u32);
        match add_object(c, (*args).v as u32, &EXT_IMAGE_CAPTURE_SOURCE_V1, 1, window) {
            Ok(()) => 0,
            Err(e) => e,
        }
    }
}

pub(crate) unsafe extern "C" fn create_session(c: *mut Client, id: u32, args: *const Arg) -> i32 {
    const INVALID_OPTION: u32 = 1;
    const PAINT_CURSORS: u32 = 1;
    unsafe {
        let args = &*args.cast::<[Arg; 3]>();
        let (new_id, options) = (args[0].v as u32, args[2].v as u32);
        if options & !PAINT_CURSORS != 0 {
            return error(c, id, INVALID_OPTION, c"unknown option");
        }
        let source = Source::from(data(c, args[1].v as u32));
        let server = server_of(c);
        let serial = server.captures.next();
        let iface = &EXT_IMAGE_COPY_CAPTURE_SESSION_V1;
        if let Err(e) = add_object(c, new_id, iface, 1, serial) {
            return e;
        }
        server.captures.sessions.push(Session {
            serial,
            client: c,
            id: new_id,
            source,
            cursors: options & PAINT_CURSORS != 0,
            picked: false,
            state: State::Asking,
            size: (0, 0),
            changed: Rect::default(),
            seen: false,
            served_ns: 0,
            last: Vec::new(),
            readback: None,
        });
        if portal_may(server, c, source) {
            if let Some(s) = server.captures.session(serial) {
                (s.state, s.picked) = (State::Live, true);
            }
            server.step_captures();
            server.core.dirty = 1;
            return 0;
        }
        server.ask(c, Cap::Capture, move |server, yes| {
            match server.captures.session(serial) {
                Some(s) if yes => s.state = State::Live,
                Some(s) => {
                    // clients like `grim` don't listen to `stopped` and wait for the size: they take it too,
                    // and quit on an error in the frame.
                    let (c, id, source) = (s.client, s.id, s.source);
                    let size = size_of(server, source).unwrap_or((1, 1));
                    announce(server, c, id, size);
                    server.stop_session(serial);
                }
                None => {}
            }
            server.step_captures();
            server.core.dirty = 1;
        });
    }
    0
}

pub(crate) unsafe extern "C" fn session_destroy(c: *mut Client, id: u32, _: *const Arg) -> i32 {
    unsafe {
        let (serial, server) = (data(c, id), server_of(c));
        let ended = server.captures.session(serial).filter(|s| s.picked);
        if let Some(source) = ended.map(|s| s.source)
            && let Some(p) = server.picked.as_mut().filter(|p| p.0 == source)
        {
            p.1 = now_ns(); // if no other choice was made
        }
        let captures = &mut server.captures;
        captures.sessions.retain(|s| s.serial != serial);
        captures.fail_waiting(serial, Reason::Stopped, |_| false);
    }
    0
}

pub(crate) unsafe extern "C" fn create_frame(c: *mut Client, id: u32, args: *const Arg) -> i32 {
    const DUPLICATE_FRAME: u32 = 1;
    unsafe {
        let (session, captures) = (data(c, id), &mut server_of(c).captures);
        if session != 0 && captures.frames.iter().any(|f| f.session == session) {
            return error(c, id, DUPLICATE_FRAME, c"previous frame still exists");
        }
        let new_id = (*args).v as u32;
        let serial = captures.next();
        let iface = &EXT_IMAGE_COPY_CAPTURE_FRAME_V1;
        if let Err(e) = add_object(c, new_id, iface, 1, serial) {
            return e;
        }
        captures.frames.push(Frame {
            serial,
            session,
            client: c,
            id: new_id,
            buffer: ptr::null_mut(),
            damage: Rect::default(),
            stage: Stage::New,
        });
    }
    0
}

unsafe fn frame_of<'a>(c: *mut Client, id: u32) -> &'a mut Frame {
    unsafe {
        let serial = data(c, id);
        let f = server_of(c).captures.frame(serial);
        f.expect("the frame lives as long as its object")
    }
}

const NO_BUFFER: u32 = 1;
const INVALID_DAMAGE: u32 = 2;
const ALREADY_CAPTURED: u32 = 3;

pub(crate) unsafe extern "C" fn frame_destroy(c: *mut Client, id: u32, _: *const Arg) -> i32 {
    unsafe {
        let (serial, captures) = (data(c, id), &mut server_of(c).captures);
        captures.frames.retain(|f| {
            if f.serial == serial {
                release(f.buffer);
            }
            f.serial != serial
        });
    }
    0
}

pub(crate) unsafe extern "C" fn attach_buffer(c: *mut Client, id: u32, args: *const Arg) -> i32 {
    unsafe {
        let f = frame_of(c, id);
        if f.stage != Stage::New {
            return error(c, id, ALREADY_CAPTURED, c"already captured");
        }
        let new = retain((*args).len as *mut Buffer);
        release(std::mem::replace(&mut f.buffer, new));
    }
    0
}

pub(crate) unsafe extern "C" fn damage_buffer(c: *mut Client, id: u32, args: *const Arg) -> i32 {
    unsafe {
        let f = frame_of(c, id);
        if f.stage != Stage::New {
            return error(c, id, ALREADY_CAPTURED, c"already captured");
        }
        let [x, y, w, h] = [0, 1, 2, 3].map(|i| (*args.add(i)).v as i32);
        if x < 0 || y < 0 || w <= 0 || h <= 0 {
            return error(c, id, INVALID_DAMAGE, c"invalid buffer damage");
        }
        let r = Rect {
            x1: x,
            y1: y,
            x2: x.saturating_add(w),
            y2: y.saturating_add(h),
        };
        f.damage = union(&f.damage, &r);
    }
    0
}

pub(crate) unsafe extern "C" fn capture(c: *mut Client, id: u32, _: *const Arg) -> i32 {
    unsafe {
        let f = frame_of(c, id);
        if f.stage != Stage::New {
            return error(c, id, ALREADY_CAPTURED, c"already captured");
        }
        if f.buffer.is_null() {
            return error(c, id, NO_BUFFER, c"no buffer attached");
        }
        f.stage = Stage::Waiting;
        let (session, buffer) = (f.session, &*f.buffer);
        let server = server_of(c);
        let s = server.captures.session(session);
        match s.map(|s| (s.state, s.size)) {
            None | Some((State::Stopped, _)) => fail(f, Reason::Stopped),
            Some((_, size)) if size.0 != 0 && !accepts(server, buffer, size) => {
                fail(f, Reason::Constraints);
            }
            Some(_) => server.core.dirty = 1,
        }
    }
    0
}

/// the cursor isn't given separately: the portal asks for it inside the image. the object is valid but the cursor
/// acts as if it never entered the captured area.
pub(crate) unsafe extern "C" fn cursor_session(c: *mut Client, _: u32, args: *const Arg) -> i32 {
    let iface = &EXT_IMAGE_COPY_CAPTURE_CURSOR_SESSION_V1;
    unsafe {
        match add_object(c, (*args).v as u32, iface, 1, 0) {
            Ok(()) => 0,
            Err(e) => e,
        }
    }
}

pub(crate) unsafe extern "C" fn cursor_capture(c: *mut Client, id: u32, args: *const Arg) -> i32 {
    const DUPLICATE_SESSION: u32 = 1;
    unsafe {
        let used = &mut (*zp_object_get(c, id)).data;
        if std::mem::replace(used, 1) != 0 {
            return error(c, id, DUPLICATE_SESSION, c"session already created");
        }
        let new_id = (*args).v as u32;
        if let Err(e) = add_object(c, new_id, &EXT_IMAGE_COPY_CAPTURE_SESSION_V1, 1, 0) {
            return e;
        }
        let ev = ev::ext_image_copy_capture_session_v1::STOPPED;
        event(c, new_id, ev, &[]);
    }
    0
}
