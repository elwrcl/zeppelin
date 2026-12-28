//! the backend where zeppelin drives the screen, keyboard and mouse itself.
//!
//! frame: draw -> when the gpu finishes, an atomic request -> on the flip event, tell the clients and the next
//! frame. at most one request per screen is waited for; all screens use the one draw thread in turn.

mod direct;
pub mod flip;
mod hotplug;
mod input;
pub mod kms;
mod seat;
mod sprite;

use crate::abi::{FlipEvent, Rect, Source};
use crate::asm::{zp_kms_events, zp_rect_intersect};
use crate::backend::{Backend, GpuOptions, Mode, OutputInfo};
use crate::binds::notify;
use crate::compose::{self, BACKGROUND, CursorImage};
use crate::config::{Config, OutputConfig};
use crate::dmabuf::{ARGB8888, XRGB8888};
use crate::input::{Emergency, HostInput, Urgent, route};
use crate::render_thread::{Job, Presented, Presenter};
use crate::screens::OutputId;
use crate::server::{POINTER, Server};
use crate::session::{Painter, raise_priority};
use crate::stats::now_ns;
use crate::vk::export::Exported;
use crate::vk::scanout::Scanout;
use crate::vk::shot::{Canvas, Shot};
use crate::vk::{DamageRing, Fault, Gpu, GpuKind};
use drm::buffer::{Buffer as _, DrmFourcc};
use drm::control::Device as _;
use drm::control::dumbbuffer::DumbBuffer;
use flip::{BUFFERS, Commit, Flips, LOST_NS, Sent};
use hotplug::{Monitor, Reads, Settle, Sleep, Unread};
use input::{Input, Seen};
use kms::{ALLOW_MODESET, Card, FLIP_EVENT, NONBLOCK, Plan, TEST_ONLY};
use libseat::SeatEvent;
use seat::Session;
use sprite::Sprite;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

/// `i915`'s x layout: the hasvk draws and the display controller scans.
const X_TILED: u64 = 0x100_0000_0000_0001;
const LINEAR: u64 = 0;

/// `Core::dirty`: content didn't change; only the screen whose turn it is gets drawn.
const KICK: u32 = 2;

/// if our frame came out of the gpu this late, someone else's work is ahead of us in the queue.
const CROWDED_NS: u64 = 5_000_000;

/// Ekrana verilebilen tek arabellek.
struct Buffer {
    card: Rc<Card>,
    fb: u32,
    canvas: Canvas,
    /// the image's memory is its own.
    _image: Option<Exported>,
    /// on the software driver, pixels are copied here.
    memory: Option<DumbBuffer>,
}

impl Buffer {
    fn new(
        card: &Rc<Card>,
        gpu: &Arc<Gpu>,
        (w, h): (u32, u32),
        modifier: Option<u64>,
    ) -> Result<Buffer, String> {
        let Some(modifier) = modifier else {
            let dumb = card
                .create_dumb_buffer((w, h), DrmFourcc::Xrgb8888, 32)
                .map_err(|e| format!("dumb buffer: {e}"))?;
            let fb = card
                .add_framebuffer(&dumb, 24, 32)
                .map_err(|e| format!("framebuffer: {e}"))?;
            return Ok(Buffer {
                card: card.clone(),
                fb: fb.into(),
                canvas: Canvas::readback(gpu, w, h)?,
                _image: None,
                memory: Some(dumb),
            });
        };
        let image = Exported::new(gpu, w, h, XRGB8888, modifier)?;
        let attributes = image.attributes();
        Ok(Buffer {
            card: card.clone(),
            fb: card.framebuffer(&attributes)?,
            canvas: Canvas::import(gpu, &attributes)?,
            _image: Some(image),
            memory: None,
        })
    }

    /// copies what the software driver drew into the scanned memory.
    fn copy(&mut self) -> Result<(), String> {
        let (Some(memory), Some(pixels)) = (&mut self.memory, self.canvas.pixels()) else {
            return Ok(());
        };
        let pitch = memory.pitch() as usize;
        let row = self.canvas.width as usize * 4;
        let map = self.card.map_dumb_buffer(memory);
        let mut map = map.map_err(|e| format!("dumb buffer: {e}"))?;
        for (to, from) in map.chunks_mut(pitch).zip(pixels.chunks(row)) {
            to[..row].copy_from_slice(from);
        }
        Ok(())
    }
}

impl Drop for Buffer {
    fn drop(&mut self) {
        self.card.free_framebuffer(self.fb);
        if let Some(m) = self.memory.take() {
            let _ = self.card.destroy_dumb_buffer(m);
        }
    }
}

/// an open screen.
struct Head {
    /// its number in `Shell`; zero before `set_outputs`.
    id: OutputId,
    plan: Plan,
    mode: u64,
    /// changes only while the draw thread is idle.
    buffers: Vec<Buffer>,
    damage: DamageRing,
    flips: Flips,
    /// its light is on.
    lit: bool,
    /// the content may have changed.
    wants: bool,
    /// this turn it needs no frame, see `go_direct`.
    served: bool,
    /// last frame; the time of frames that get no event is computed from this.
    shown_ns: u64,
    /// the frame didn't change but the clients are waiting for their next permission.
    tick_ns: Option<u64>,
    lut: Lut,
    cursor: sprite::Layer,
    direct: direct::Layer,
}

/// the screen's color table, to be added to the next request.
#[derive(Default)]
struct Lut {
    /// the applied state of `Gamma::version`.
    version: u64,
    /// the table built or to be built; 0 is linear.
    blob: u64,
    /// the screen hasn't received it yet.
    pending: bool,
}

impl Head {
    /// can draw. after a gpu loss there is no buffer until the card is read again.
    fn is_usable(&self) -> bool {
        self.lit && !self.flips.is_dead() && !self.buffers.is_empty()
    }

    fn period_ns(&self) -> u64 {
        1_000_000_000_000 / self.plan.info.mode.mhz.max(1000) as u64
    }

    /// the next scan moment.
    fn next_scan(&self, now: u64) -> u64 {
        let period = self.period_ns();
        let past = now.saturating_sub(self.shown_ns);
        self.shown_ns + (past / period + 1) * period
    }
}

/// the target place to draw and whether the old content is invalid. accumulated damage may spill off the screen
/// (an opened or dragged window); drawing and copying the overflow is undefined.
fn within(damage: Option<Rect>, (w, h): (u32, u32)) -> (Rect, bool) {
    let all = Rect {
        x1: 0,
        y1: 0,
        x2: w as i32,
        y2: h as i32,
    };
    let Some(d) = damage else {
        return (all, true);
    };
    let mut area = Rect::default();
    if unsafe { zp_rect_intersect(&mut area, &d, &all) } == 0 {
        area = Rect {
            x2: 1,
            y2: 1,
            ..Rect::default()
        };
    }
    (area, false)
}

/// Bekleyen fd'lerden biri.
#[repr(C)]
struct Watch {
    source: Source,
    tty: *mut Tty,
    step: fn(&mut Tty) -> Result<(), String>,
}

pub struct Tty {
    server: *mut Server,
    /// must not be dropped before the card and input are closed: field order is the destruction order.
    heads: Vec<Head>,
    input: Input,
    keys: Emergency,
    card: Rc<Card>,
    session: Session,
    /// Terminal bizim.
    active: bool,
    gpu: Option<Arc<Gpu>>,
    software: bool,
    /// connected screens are to be read again.
    rescan: bool,
    monitor: Monitor,
    settle: Settle,
    reads: Reads,
    sleep: Sleep,
    lid_closed: bool,
    outputs: Vec<OutputConfig>,
    /// the `Overrides::wanted` that was valid at the last read.
    asked: Vec<(String, bool)>,
    asked_modes: Vec<(String, Option<Mode>)>,
    /// connectors that don't accept the x layout.
    linear_only: Vec<String>,
    /// ones that never opened; not retried until the connected screens change.
    dead: Vec<Plan>,
    /// the screen and buffer of the frames on the draw thread.
    drawing: Vec<(OutputId, usize)>,
    drawing_ns: u64,
    /// the last job waited a long time on the gpu: another app is filling it.
    crowded: bool,
    /// the screen whose turn it is.
    turn: usize,
    sprite: Sprite,
    /// the programs' buffers; dropped after the screens.
    frames: direct::Frames,
    direct_scanout: bool,
    /// the setting wants the cursor layer.
    hardware_cursor: bool,
    /// the card can show the current image right now.
    cursor_fits: bool,
    #[allow(clippy::vec_box)] // the addresses are in the loop
    watches: Vec<Box<Watch>>,
}

unsafe extern "C" fn on_ready(source: *mut Source, _: u32) {
    let w = unsafe { &*source.cast::<Watch>() };
    let tty = unsafe { &mut *w.tty };
    if let Err(e) = (w.step)(tty) {
        tty.server().fail(e);
    }
}

/// the card that drives the screens: the one given, else the one the startup used, else the first card with a connected screen.
fn find_card(asked: Option<&Path>) -> Result<PathBuf, String> {
    if let Some(path) = asked {
        return Ok(path.into());
    }
    let fail = |e: std::io::Error| format!("udev: {e}");
    let mut all = udev::Enumerator::new().map_err(fail)?;
    all.match_subsystem("drm").map_err(fail)?;
    all.match_sysname("card[0-9]*").map_err(fail)?;
    let mut cards = Vec::new();
    for d in all.scan_devices().map_err(fail)? {
        let name = d.sysname().to_string_lossy().into_owned();
        let Some(node) = d.devnode().filter(|_| !name.contains('-')) else {
            continue; // `card1-HDMI-A-1` is a connector
        };
        let boot = d
            .parent()
            .and_then(|p| Some(p.attribute_value("boot_vga")? == "1"));
        cards.push((boot != Some(true), name, node.to_path_buf()));
    }
    cards.sort();
    let first = cards.into_iter().next();
    first.map(|c| c.2).ok_or("no display card found".into())
}

impl Tty {
    /// takes the terminal, the card and input devices. the screens are opened on the first frame.
    pub fn open(
        server: &mut Server,
        config: &Config,
        card: Option<&Path>,
    ) -> Result<Box<Tty>, String> {
        let session = Session::open()?;
        let path = find_card(card)?;
        let fd = session.open_device(&path).map_err(|e| {
            let e = std::io::Error::from_raw_os_error(e);
            format!("{}: {e}", path.display())
        })?;
        let card = Rc::new(Card::new(fd)?);
        let input = Input::open(&session, &config.input)?;
        let fail = |e: std::io::Error| format!("display events: {e}");
        let (monitor, sleep) = (Monitor::open().map_err(fail)?, Sleep::open().map_err(fail)?);
        server.power.supported = true;
        server.gamma.supported = true;
        server.overrides.supported = true;
        let fds = [
            session.fd()?,
            input.fd(),
            card.raw_fd(),
            monitor.fd(),
            sleep.fd(),
        ];
        let mut tty = Box::new(Tty {
            sprite: Sprite::new(&card),
            frames: direct::Frames::new(&card),
            direct_scanout: config.direct_scanout,
            hardware_cursor: config.hardware_cursor,
            cursor_fits: false,
            server,
            heads: Vec::new(),
            input,
            keys: Emergency::default(),
            card,
            session,
            active: true,
            gpu: None,
            software: false,
            rescan: true,
            monitor,
            settle: Settle::default(),
            reads: Reads::default(),
            sleep,
            lid_closed: false,
            outputs: config.outputs.clone(),
            asked: Vec::new(),
            asked_modes: Vec::new(),
            linear_only: Vec::new(),
            dead: Vec::new(),
            drawing: Vec::new(),
            drawing_ns: 0,
            crowded: false,
            turn: 0,
            watches: Vec::new(),
        });
        let steps: [fn(&mut Tty) -> _; 5] = [
            Tty::on_session,
            Tty::on_input,
            Tty::on_flip,
            Tty::on_hotplug,
            Tty::on_clock,
        ];
        for (fd, step) in fds.into_iter().zip(steps) {
            let mut watch = Box::new(Watch {
                source: Source { handler: on_ready },
                tty: &raw mut *tty,
                step,
            });
            let added = server.watch(fd, &mut watch.source);
            added.map_err(|e| format!("epoll: {e}"))?;
            tty.watches.push(watch);
        }
        tty.on_input()?;
        Ok(tty)
    }

    fn server(&mut self) -> &'static mut Server {
        // the server outlives the backend: it is unlinked so it can be borrowed together with the fields.
        unsafe { &mut *self.server }
    }

    // ---- oturum ----

    fn on_session(&mut self) -> Result<(), String> {
        for e in self.session.dispatch()? {
            match e {
                SeatEvent::Disable => self.pause(),
                SeatEvent::Enable => self.resume()?,
            }
        }
        Ok(())
    }

    /// the terminal is going. a running frame is not waited for: when it finishes it is not given to the screen.
    fn pause(&mut self) {
        for h in &mut self.heads {
            self.sprite.hide(h.plan.crtc, &mut h.cursor); // if authority was lost, the kernel erases it
        }
        self.active = false;
        self.keys.clear();
        let server = self.server();
        server.away = true;
        server.settle_lock();
        server.input_lost();
        server.with_seat(|seat, server| seat.release_buttons(server));
        self.input.suspend();
        self.session.release();
    }

    fn resume(&mut self) -> Result<(), String> {
        self.active = true;
        self.input.resume();
        self.rebuild();
        let server = self.server();
        server.away = false;
        server.with_seat(|seat, server| seat.focus_gained(server, &[]));
        server.core.dirty = 1;
        self.on_input()
    }

    /// the display controller's state is no longer ours: everything is set up from scratch.
    fn rebuild(&mut self) {
        for h in &mut self.heads {
            h.flips.reset();
            h.cursor.forget();
            h.direct.clear();
            h.lit = true; // one that should be off is turned off again
        }
        self.dead.clear();
        self.rescan = true;
        let server = self.server();
        server.invalidate();
        server.core.dirty = 1;
    }

    /// cable plugged in or out.
    fn on_hotplug(&mut self) -> Result<(), String> {
        if self.monitor.read() {
            let now = now_ns();
            self.settle.poke(now);
            let left = self.settle.left(now).unwrap_or(1);
            self.server().wake_in(left);
        }
        Ok(())
    }

    fn on_clock(&mut self) -> Result<(), String> {
        if self.sleep.woke() && self.active {
            self.rebuild();
        }
        Ok(())
    }

    // ---- girdi ----

    /// also called when devices open: libinput queues them and the closed lid, but
    /// its fd is not readable until the first input.
    fn on_input(&mut self) -> Result<(), String> {
        for seen in self.input.read()? {
            match seen {
                Seen::Input(i) => self.take_input(i),
                Seen::LidClosed(closed) => {
                    self.lid_closed = closed;
                    self.rescan = true;
                    self.server().core.dirty |= KICK;
                }
            }
        }
        self.show_leds();
        self.move_cursor();
        Ok(())
    }

    fn show_leds(&mut self) {
        let leds = self.server().seat.as_ref().map(|s| s.keyboard.leds());
        self.input.show_leds(leds.unwrap_or_default());
    }

    fn take_input(&mut self, input: HostInput) {
        let server = self.server();
        match route(server, &mut self.keys, input) {
            Some(Urgent::Switch(n)) => self.session.switch_vt(n),
            Some(Urgent::Quit) => server.core.quit = 1,
            None => {}
        }
    }

    // ---- ekranlar ----

    /// reads the connected screens; closes those that left, opens those that came, leaves the others alone. the draw
    /// thread must be idle.
    fn scan(&mut self) -> Result<(), String> {
        let Some(gpu) = self.gpu.clone() else {
            return Ok(());
        };
        let overrides = &mut self.server().overrides;
        self.asked_modes.clone_from(&overrides.modes);
        self.asked.clone_from(&overrides.wanted); // even if unreadable, do not retry on every frame
        let scan = match self.card.scan() {
            Ok(scan) => scan,
            Err(e) => return self.unread(e),
        };
        self.reads.worked();
        overrides.connected = scan.connected();
        let config = overrides.over(&self.outputs);
        let (plans, left) = scan.plan(&config, self.lid_closed);
        for name in left {
            notify(&format!("{name}: no display controller left for it"));
        }
        let (kept, gone): (Vec<_>, Vec<_>) = std::mem::take(&mut self.heads)
            .into_iter()
            .partition(|h| plans.contains(&h.plan) && !h.buffers.is_empty() && !h.flips.is_dead());
        self.heads = kept;
        let mut gone = gone;
        for h in &mut gone {
            self.sprite.hide(h.plan.crtc, &mut h.cursor);
            self.card.commit(&h.plan.hide(), ALLOW_MODESET, 0); // may error if it was removed
            self.card.free_blob(h.mode);
            if h.lut.blob != 0 {
                self.card.free_blob(h.lut.blob);
            }
        }
        drop(gone);
        let old = scan.cleanup(&plans);
        for part in old.chunks(crate::abi::KMS_MAX) {
            let e = self.card.commit(part, ALLOW_MODESET, 0);
            if e != 0 {
                let e = std::io::Error::from_raw_os_error(-e);
                eprintln!("zeppelin: cannot clear the previous picture: {e}");
            }
        }
        for plan in plans {
            if self.heads.iter().any(|h| h.plan == plan) {
                continue;
            }
            let name = plan.info.name.clone();
            if self.dead.contains(&plan) {
                continue; // tried, did not work
            }
            let linear = self.linear_only.contains(&name);
            match self.open_head(&gpu, plan, if linear { LINEAR } else { X_TILED }) {
                Ok(h) => {
                    let m = h.plan.info.mode;
                    let hz = m.mhz as f64 / 1000.0;
                    eprintln!("zeppelin: {name}: {}x{}@{hz:.2}", m.width, m.height);
                    self.sprite.erase(h.plan.crtc); // left over from the previous compositor
                    self.heads.push(h);
                }
                Err(e) => notify(&format!("{name}: {e}")),
            }
        }
        self.announce();
        Ok(())
    }

    /// the card couldn't be read: the screens stay as they are, it is retried soon.
    fn unread(&mut self, e: String) -> Result<(), String> {
        match self.reads.failed() {
            Unread::Fail => return Err(e),
            Unread::Again => {
                eprintln!("zeppelin: cannot read the displays: {e}; trying again");
                let now = now_ns();
                self.settle.poke(now);
                let left = self.settle.left(now).unwrap_or(1);
                self.server().wake_in(left);
            }
            Unread::GiveUp => notify(&format!("cannot read the displays: {e}")),
        }
        Ok(())
    }

    /// tells the shell about the open screens and receives their numbers.
    fn announce(&mut self) {
        // the connector order, not the order in the setting: the first screen is always the same.
        self.heads.sort_by_key(|h| h.plan.connector);
        let infos: Vec<OutputInfo> = self.heads.iter().map(|h| h.plan.info.clone()).collect();
        let server = self.server();
        server.set_outputs(&infos);
        server.with_seat(|seat, server| {
            if seat.position().is_none() {
                seat.enter_active_output(server);
            }
        });
        let all = server.shell.as_ref().map_or(&[][..], |s| s.outputs());
        for h in &mut self.heads {
            let mine = all.iter().find(|s| s.info.name == h.plan.info.name);
            h.id = mine.map_or(OutputId(0), |s| s.id);
            h.wants = true;
        }
        self.offer_scanout();
        let sizes = self.heads.iter().map(|h| (h.id, h.plan.lut_size));
        server.gamma.set_sizes(sizes.collect());
    }

    /// prepares the requested color tables; they go to the screen with the next frame.
    fn colour(&mut self) {
        let server = self.server();
        for h in &mut self.heads {
            if h.lut.version == server.gamma.version {
                continue;
            }
            h.lut.version = server.gamma.version;
            let table = server.colour_table(h.id);
            let blob = match table.map(|t| self.card.lut_blob(&t)) {
                None if h.lut.blob == 0 => continue,
                None => 0,
                // a rejected table would also drop the frame: it is asked first.
                Some(Ok(b)) => {
                    let asked: Vec<_> = h.plan.colours(b).into_iter().collect();
                    let e = self.card.commit(&asked, TEST_ONLY | ALLOW_MODESET, 0);
                    if e != 0 && e != -libc::EBUSY && e != -libc::EACCES {
                        self.card.free_blob(b);
                        server.gamma.fail(h.id);
                        server.core.dirty |= KICK;
                        continue;
                    }
                    b
                }
                Some(Err(_)) => {
                    server.gamma.fail(h.id);
                    server.core.dirty |= KICK;
                    continue;
                }
            };
            // the kernel keeps the table it uses itself.
            if h.lut.blob != 0 {
                self.card.free_blob(h.lut.blob);
            }
            (h.lut.blob, h.lut.pending) = (blob, true);
            h.wants = true;
        }
    }

    /// `best`: the preferred layout; linear if the screen or driver doesn't know.
    fn open_head(&self, gpu: &Arc<Gpu>, plan: Plan, best: u64) -> Result<Head, String> {
        let modifier = (!self.software).then(|| {
            let drawable = crate::vk::import::targets(gpu, XRGB8888);
            let ok = |m: &u64| plan.modifiers.contains(m) && drawable.contains(m);
            [best, LINEAR].into_iter().find(ok).unwrap_or(LINEAR)
        });
        let one = |_| Buffer::new(&self.card, gpu, plan.size(), modifier);
        let buffers = (0..BUFFERS).map(one).collect::<Result<Vec<_>, _>>()?;
        Ok(Head {
            id: OutputId(0),
            mode: self.card.mode_blob(&plan.mode)?,
            plan,
            buffers,
            damage: DamageRing::new(BUFFERS),
            flips: Flips::default(),
            lit: true,
            wants: true,
            served: false,
            shown_ns: now_ns(),
            tick_ns: None,
            lut: Lut::default(),
            cursor: sprite::Layer::default(),
            direct: direct::Layer::default(),
        })
    }

    fn head(&mut self, id: OutputId) -> Option<usize> {
        self.heads.iter().position(|h| h.id == id)
    }

    /// sets the light to the wanted state. the draw thread must be idle.
    fn light(&mut self) {
        let server = self.server();
        for h in &mut self.heads {
            let lit = !server.power.is_dark(h.id);
            if lit == h.lit {
                continue;
            }
            if !lit {
                self.sprite.hide(h.plan.crtc, &mut h.cursor);
            }
            if !lit && self.card.commit(&h.plan.hide(), ALLOW_MODESET, 0) == -libc::EBUSY {
                server.wake_in(5_000_000); // the last flip is still running
                continue;
            }
            h.lit = lit;
            h.flips.reset();
            h.direct.clear();
            h.tick_ns = None;
            h.wants = true;
            server.invalidate();
        }
    }

    // ---- cursor ----

    /// refreshes the cursor image; frames show what the card can't.
    fn look_at_cursor(&mut self, gpu: &Arc<Gpu>) {
        let server = self.server();
        let image = match self.hardware_cursor && self.heads.iter().any(|h| h.plan.cursor) {
            true => compose::cursor_image(server, gpu, self.sprite.most(), self.sprite.key),
            false => CursorImage::Unfit,
        };
        self.cursor_fits = match image {
            CursorImage::Hidden => self.sprite.is_ready(),
            CursorImage::Unfit => false,
            CursorImage::Same { hot } => {
                self.sprite.hot = hot;
                true
            }
            CursorImage::New {
                key,
                size,
                hot,
                data,
            } => match self.sprite.load(size, &data) {
                Ok(()) => {
                    (self.sprite.key, self.sprite.hot) = (key, hot);
                    true
                }
                Err(e) => {
                    eprintln!("zeppelin: hardware cursor: {e}");
                    self.hardware_cursor = false;
                    false
                }
            },
        };
    }

    /// puts the cursor in place. doesn't wait for the gpu or the running frame; called after every input.
    fn move_cursor(&mut self) {
        if !self.active {
            return;
        }
        let server = self.server();
        let seat = server.seat.as_ref();
        let hidden = seat.is_none_or(|s| s.cursor == crate::seat::Cursor::Hidden);
        let at = seat.and_then(|s| s.position()).filter(|_| !hidden);
        let mut planes = Vec::new();
        for h in &mut self.heads {
            // the controller opens with the first frame; no layer can be given before that.
            let ready = h.lit && !h.flips.is_full() && h.plan.cursor && !h.cursor.refused;
            if !(self.cursor_fits && ready) {
                self.sprite.hide(h.plan.crtc, &mut h.cursor);
                continue;
            }
            let shell = server.shell.as_ref();
            let Some(corner) = shell.and_then(|s| s.screen(h.id)).map(|s| s.at) else {
                continue;
            };
            let side = self.sprite.side;
            let to = sprite::place(at, self.sprite.hot, corner, h.plan.size(), side);
            match self.sprite.show(h.plan.crtc, &mut h.cursor, to) {
                Ok(()) => planes.push(h.id),
                Err(e) => {
                    eprintln!("zeppelin: {}: no hardware cursor: {e}", h.plan.info.name);
                    self.sprite.hide(h.plan.crtc, &mut h.cursor);
                    h.cursor.refused = true;
                }
            }
        }
        if planes != server.cursor_planes {
            server.cursor_planes = planes;
            server.core.dirty |= 1; // karelere girer ya da onlardan silinir
        }
    }

    // ---- kareler ----

    fn on_flip(&mut self) -> Result<(), String> {
        let mut events = [FlipEvent::default(); 32];
        let n = unsafe { zp_kms_events(self.card.raw_fd(), events.as_mut_ptr(), 32) };
        if n < 0 {
            let e = std::io::Error::from_raw_os_error(-n);
            return Err(format!("display events: {e}"));
        }
        for e in &events[..n as usize] {
            let (id, seq) = (OutputId((e.user >> 32) as u32), e.user as u32);
            if let Some(i) = self.head(id)
                && self.heads[i].flips.flipped(seq)
            {
                let period = self.heads[i].period_ns();
                self.heads[i].direct.flipped(e.time_ns, period);
                self.shown(i, e.time_ns);
            }
        }
        // a frame waiting on another screen's work can be given now.
        self.retry();
        Ok(())
    }

    /// the screen's frame went out.
    fn shown(&mut self, i: usize, time_ns: u64) {
        let h = &mut self.heads[i];
        h.shown_ns = time_ns;
        h.tick_ns = None;
        let (id, server) = (h.id, self.server());
        compose::frame_shown_on(server, id, (time_ns / 1_000_000) as u32);
        server.core.dirty |= KICK;
    }

    fn retry(&mut self) {
        for i in 0..self.heads.len() {
            if self.heads[i].flips.stuck() {
                self.present(i, None);
            }
        }
    }

    /// gives the drawn frame (or the waiting one if it couldn't be given) to the screen.
    fn present(&mut self, i: usize, drawn: Option<usize>) {
        let (card, now) = (self.card.clone(), now_ns());
        let h = &mut self.heads[i];
        let (plan, buffers, mode, id) = (&h.plan, &h.buffers, h.mode, h.id);
        let (lut, recolour) = (h.lut.blob, h.lut.pending);
        let covered = h.direct.on;
        let mut commit = |c: Commit| {
            let mut props = plan.show(buffers[c.buffer].fb, c.full.then_some(mode));
            if covered && !c.full {
                props.extend(plan.uncover()); // two layers change at once
            }
            if c.full || recolour {
                props.extend(plan.colours(lut)); // on a full setup, what someone else left is erased too
            }
            let flags = NONBLOCK | FLIP_EVENT | if c.full { ALLOW_MODESET } else { 0 };
            card.commit(&props, flags, (id.0 as u64) << 32 | c.seq as u64)
        };
        let sent = match drawn {
            Some(b) => Some(h.flips.drawn(b, now, &mut commit)),
            None => h.flips.retry(now, &mut commit),
        };
        if sent == Some(Sent::Queued) {
            h.lut.pending = false;
            (h.direct.on, h.direct.stamp) = (false, (0, 0));
        }
        let server = self.server();
        match sent {
            Some(Sent::Queued) => server.wake_in(LOST_NS),
            Some(Sent::Busy) => server.wake_in(2_000_000),
            Some(Sent::Failed(e)) => {
                let e = std::io::Error::from_raw_os_error(-e);
                let (name, plan) = (&self.heads[i].plan.info.name, &self.heads[i].plan);
                let modes = &mut server.overrides.modes;
                let before = modes.len();
                modes.retain(|m| !m.0.eq_ignore_ascii_case(name));
                if modes.len() < before {
                    // the mode picked by hand didn't work: the screen mustn't stay dark, it goes back to the old one.
                    notify(&format!("{name}: this resolution does not work: {e}"));
                } else if self.software || self.linear_only.contains(name) {
                    notify(&format!("{name}: the display refused the picture: {e}"));
                    self.dead.push(plan.clone());
                } else {
                    eprintln!("zeppelin: {name}: {e}; trying a linear buffer");
                    self.linear_only.push(name.clone());
                }
                self.rescan = true;
                server.core.dirty |= KICK;
            }
            Some(Sent::Away | Sent::Later) | None => {}
        }
    }

    /// no frame to give. the clients stay at the screen's rate: no event will come, so we keep the time
    /// ourselves. the animation's first frame may also be empty: not even one pixel has moved yet.
    fn keep_time(&mut self, i: usize, moving: bool) {
        let server = self.server();
        let h = &mut self.heads[i];
        if moving || compose::is_awaited(server, h.id) {
            let at = h.next_scan(now_ns());
            h.tick_ns = Some(at);
            server.wake_in(at.saturating_sub(now_ns()).max(1));
        }
    }

    // ---- direct to screen ----

    /// hands the layouts the top layers scan to the programs, to be announced.
    fn offer_scanout(&mut self) {
        let server = self.server();
        let on = self.direct_scanout && !self.software;
        let heads = self.heads.iter().filter(|_| on);
        let of = |h: &Head| {
            let modifiers = &h.plan.overlay.as_ref()?.modifiers;
            // Xwayland looks a window's layouts up as `ARGB8888` even when its buffers are opaque; without it
            // x11 programs get the full list and pick a layout the layer can't scan.
            let all = [XRGB8888, ARGB8888].into_iter();
            let all = all.flat_map(|f| modifiers.iter().map(move |&m| (f, m)));
            Some((h.id, all.collect()))
        };
        server.scanout = heads.filter_map(of).collect();
    }

    /// if one window alone covers the screen, gives it to the card and returns `true`: no frame is drawn for that
    /// screen. it also works while the draw thread is busy; all the gain is there.
    fn go_direct(&mut self, i: usize, gpu: &Arc<Gpu>) -> bool {
        let (server, now) = (self.server(), now_ns());
        let h = &mut self.heads[i];
        let able = self.direct_scanout && h.is_usable() && !h.flips.is_full();
        let drawing = self.drawing.iter().any(|d| d.0 == h.id);
        let Some(overlay) = h.plan.overlay.as_ref().filter(|_| able && !drawing) else {
            return false;
        };
        let known = |m: u64| overlay.modifiers.contains(&m);
        server.composed = self.drawing.iter().map(|d| d.0).collect();
        let found = compose::direct(server, gpu, h.id);
        server.composed.clear();
        let found = found.and_then(|d| {
            let b = unsafe { &*d.buffer };
            let modifier = crate::dmabuf::modifier_of(b)?;
            let kind = (b.format, modifier, (b.width, b.height), b.stride, d.dst);
            (known(modifier) && h.direct.refused != Some(kind)).then_some((d, kind))
        });
        let Some((d, kind)) = found else {
            h.wants |= h.direct.on; // we will still draw the frame ourselves
            return false;
        };
        if h.flips.waiting() || h.flips.stuck() {
            return true; // checked again when the event arrives
        }
        let stamp = (d.surface as u64, d.stamp);
        if h.direct.on && h.direct.stamp == stamp && !h.lut.pending {
            h.wants = false;
            if h.tick_ns.is_none() {
                self.keep_time(i, false);
            }
            return true;
        }
        // given at the very last moment so that the newest frame that finished until then goes out.
        let next = h.next_scan(now);
        let scan = match h.direct.deadline.wait(now, next, h.period_ns()) {
            Ok(left) => {
                server.wake_in(left);
                return true;
            }
            Err(scan) => scan,
        };
        let fb = match self.frames.of(d.buffer) {
            Ok(fb) => fb,
            Err(e) => {
                eprintln!("zeppelin: {}: not shown directly: {e}", h.plan.info.name);
                h.direct.refused = Some(kind);
                return false;
            }
        };
        let (card, plan, id) = (&self.card, &h.plan, h.id);
        let (lut, recolour) = (h.lut.blob, h.lut.pending);
        let mut commit = |c: Commit| {
            let mut props = plan.cover(fb, d.src, d.dst);
            if recolour {
                props.extend(plan.colours(lut));
            }
            let user = (id.0 as u64) << 32 | c.seq as u64;
            card.commit(&props, NONBLOCK | FLIP_EVENT, user)
        };
        match h.flips.direct(now, &mut commit) {
            Sent::Queued => {
                h.direct.queued = Some(direct::Held::new(d.buffer));
                (h.direct.on, h.direct.stamp) = (true, stamp);
                h.direct.expected = scan;
                (h.wants, h.tick_ns, h.lut.pending) = (false, None, false);
                server.wake_in(LOST_NS);
                true
            }
            Sent::Busy => {
                server.wake_in(1_000_000);
                true
            }
            Sent::Failed(e) => {
                let e = std::io::Error::from_raw_os_error(-e);
                eprintln!("zeppelin: {}: not shown directly: {e}", plan.info.name);
                h.direct.refused = Some(kind);
                h.wants = true;
                false
            }
            Sent::Away | Sent::Later => true,
        }
    }

    /// adds a screen's next frame to the `job`; `false` if there's nothing to give.
    fn compose(&mut self, i: usize, buffer: usize, gpu: &Arc<Gpu>, job: &mut Job) -> bool {
        let server = self.server();
        let start_ns = job.start_ns;
        if job.scan.is_empty() {
            server.advance(start_ns);
        }
        let id = self.heads[i].id;
        let frame = compose::frame_on(server, gpu, id);
        // while a motion is running, every screen continues at its next frame time.
        let moving = server.is_animating();
        for h in &mut self.heads {
            h.wants |= moving;
        }
        let h = &mut self.heads[i];
        h.wants = moving;
        let Some(frame) = frame else {
            return false;
        };
        if frame.is_empty() && !h.flips.is_full() && !h.lut.pending && !h.direct.on {
            self.keep_time(i, moving);
            compose::release_deferred(server);
            return false;
        }
        h.damage.add(frame.damage);
        let area = h.damage.take(buffer);
        let (w, h_) = h.plan.size();
        let canvas = &h.buffers[buffer].canvas;
        let (area, fresh) = within(area, (w, h_));
        let mut shot = Shot::new(canvas, area, fresh);
        shot.clear = BACKGROUND;
        shot.uploads = frame.uploads;
        shot.foreign = frame.foreign;
        shot.draws = frame.draws;
        job.scan.push(shot);
        job.shots.extend(frame.shots);
        self.drawing.push((id, buffer));
        true
    }

    /// gives the permissions whose time has come, and counts lost events as arrived.
    fn catch_up(&mut self) {
        let now = now_ns();
        let mut next: Option<u64> = self.settle.left(now);
        if self.settle.is_due(now) {
            (self.rescan, next) = (true, None);
            self.dead.clear();
        }
        for i in 0..self.heads.len() {
            let h = &mut self.heads[i];
            if h.flips.give_up(now) {
                eprintln!("zeppelin: {}: a flip got lost", h.plan.info.name);
                h.direct.flipped(now, u64::MAX / 4); // a miss does not count
                self.shown(i, now);
            } else if h.flips.waiting() {
                next = Some(next.map_or(LOST_NS, |n| n.min(LOST_NS)));
            }
            let h = &mut self.heads[i];
            match h.tick_ns {
                Some(at) if at <= now => self.shown(i, at),
                Some(at) => next = Some(next.map_or(at - now, |n| n.min(at - now))),
                None => {}
            }
        }
        if let Some(ns) = next {
            self.server().wake_in(ns);
        }
    }
}

impl Backend for Tty {
    fn start(&mut self, options: GpuOptions) -> Result<(Arc<Gpu>, Box<dyn Presenter>), String> {
        for h in &mut self.heads {
            h.buffers.clear(); // it belonged to the old device; the screen is opened again
            h.flips.reset(); // the frame waiting to be given went with it too
        }
        self.drawing.clear();
        self.rescan = true;
        let gpu = Gpu::with_driver(options.kind, &[], options.validate, options.driver)?;
        self.software = options.kind == GpuKind::Llvmpipe;
        self.gpu = Some(gpu.clone());
        let presenter = ScreenPresenter {
            scanout: Scanout::new(&gpu)?,
            gpu: gpu.clone(),
            realtime: options.realtime,
            lose_every: options.lose_every,
        };
        Ok((gpu, Box::new(presenter)))
    }

    fn draw(&mut self, server: &mut Server, painter: &mut Painter) -> Result<(), String> {
        // a capture being drawn may be reading the cursor's texture.
        if self.active && !(painter.busy() && server.captures.is_active()) {
            let gpu = painter.gpu.clone();
            self.look_at_cursor(&gpu);
        }
        self.move_cursor();
        let dirty = std::mem::take(&mut server.core.dirty);
        let planes = &server.cursor_planes;
        let drawn = self.heads.iter().any(|h| h.lit && !planes.contains(&h.id));
        let pointer = dirty & POINTER != 0 && (drawn || server.captures.is_active());
        let changed = dirty & !(KICK | POINTER) != 0 || pointer;
        for h in &mut self.heads {
            h.wants |= changed;
            h.served = false;
        }
        self.rescan |= self.asked != server.overrides.wanted;
        self.rescan |= self.asked_modes != server.overrides.modes;
        if self.active {
            self.catch_up();
            self.retry();
        }
        if self.active && self.direct_scanout && self.heads.iter().any(|h| h.wants) {
            if !painter.busy() {
                server.advance(now_ns()); // a frame may never be drawn
            }
            let gpu = painter.gpu.clone();
            for i in 0..self.heads.len() {
                self.heads[i].served = self.heads[i].wants && self.go_direct(i, &gpu);
            }
            let direct = self.heads.iter().filter(|h| h.direct.on);
            server.direct = direct.map(|h| h.id).collect();
            if !server.direct.is_empty() {
                compose::release_deferred(server); // we may have no frame that will finish
            }
        }
        if painter.busy() {
            return Ok(()); // it comes back here again when the job finishes
        }
        if self.active && std::mem::take(&mut self.rescan) {
            self.scan()?;
        }
        if self.active {
            self.light();
            self.colour();
        }
        let usable = self.active && self.heads.iter().any(Head::is_usable);
        if !usable {
            if changed {
                server.advance(now_ns()); // windows open and close even with no screen
            }
            return Ok(());
        }
        let gpu = painter.gpu.clone();
        let mut job = Job {
            frame: 0,
            size: (0, 0),
            uploads: Vec::new(),
            foreign: Vec::new(),
            draws: Vec::new(),
            scan: Vec::new(),
            shots: Vec::new(),
            damage: Rect::default(),
            start_ns: now_ns(),
        };
        // screens are drawn in one job. with a heavy app filling the gpu, every job waits behind it;
        // a job per screen would halve the speed of all of them.
        let order: Vec<_> = (0..self.heads.len())
            .map(|k| (self.turn + k) % self.heads.len())
            .collect();
        for early in [false, true] {
            // the starting job puts the next frame of the screen whose flip is running first; otherwise right
            // after it, it would ask for its own job and make the other wait.
            if early && (!self.crowded || job.scan.is_empty()) {
                break;
            }
            for &i in &order {
                let h = &self.heads[i];
                let buffer = match early {
                    true => h.flips.next_early(),
                    false => h.flips.next(),
                };
                let mine = self.drawing.iter().any(|d| d.0 == h.id);
                let free = !mine && !h.served;
                let Some(buffer) = buffer.filter(|_| h.wants && h.is_usable() && free) else {
                    continue;
                };
                server.composed = self.drawing.iter().map(|d| d.0).collect();
                if self.compose(i, buffer, &gpu, &mut job) && job.scan.len() == 1 {
                    self.turn = i + 1;
                }
            }
        }
        server.composed.clear();
        if !job.scan.is_empty() {
            self.drawing_ns = job.start_ns;
            painter.submit(job);
        }
        Ok(())
    }

    fn drawn(&mut self, _: &mut Server) -> Result<(), String> {
        self.crowded = now_ns() - self.drawing_ns > CROWDED_NS;
        for (id, buffer) in std::mem::take(&mut self.drawing) {
            if let Some(i) = self.head(id).filter(|_| self.active) {
                self.heads[i].buffers[buffer].copy()?;
                self.present(i, Some(buffer));
            }
        }
        Ok(())
    }

    fn finished(&mut self, server: &mut Server, shown: bool) -> Result<(), String> {
        if !shown {
            for h in &mut self.heads {
                h.wants = true;
            }
        }
        self.drawing.clear();
        server.core.dirty |= KICK; // the turn may be on the other screen
        server.core.again = 1;
        Ok(())
    }

    fn configure(&mut self, server: &mut Server, config: &Config) {
        self.input.configure(&config.input);
        self.show_leds(); // if the layout changed, the locks were opened
        self.hardware_cursor = config.hardware_cursor;
        if self.direct_scanout != config.direct_scanout {
            self.direct_scanout = config.direct_scanout;
            self.offer_scanout();
            for h in &mut self.heads {
                h.served = false;
                h.wants = true; // if on, it comes back to our frame
            }
            server.direct.clear();
            server.core.dirty |= 1;
        }
        if self.outputs != config.outputs {
            self.outputs = config.outputs.clone();
            self.rescan = true;
            server.core.dirty = 1;
        }
    }

    fn can_constrain(&self) -> bool {
        true
    }
}

/// lives on the draw thread.
struct ScreenPresenter {
    scanout: Scanout,
    gpu: Arc<Gpu>,
    realtime: bool,
    lose_every: Option<u64>,
}

impl ScreenPresenter {
    fn draw(
        &mut self,
        job: &Job,
        quit: &AtomicBool,
        drawn: &dyn Fn(),
    ) -> Result<Presented, String> {
        if job.scan.is_empty() {
            return Ok(Presented::Retry);
        }
        self.scanout.submit(&job.scan, &job.shots)?;
        let submitted_ns = now_ns();
        // can take a long time: another app may have locked the gpu.
        while !self.scanout.frame_done()? {
            if quit.load(Relaxed) {
                return Ok(Presented::Retry);
            }
        }
        drawn();
        while !self.scanout.all_done()? {
            if quit.load(Relaxed) {
                return Ok(Presented::Retry);
            }
        }
        Ok(Presented::Shown { submitted_ns })
    }
}

impl Presenter for ScreenPresenter {
    fn started(&mut self) {
        if self.realtime {
            raise_priority();
        }
    }

    fn present(
        &mut self,
        job: &Job,
        quit: &AtomicBool,
        drawn: &dyn Fn(),
    ) -> Result<Presented, String> {
        if self.lose_every.is_some_and(|n| job.frame.is_multiple_of(n)) {
            self.gpu.simulate_loss(Fault::Submit);
        }
        match self.draw(job, quit, drawn) {
            Err(_) if self.gpu.is_lost() => Ok(Presented::Lost),
            result => result,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn damage_never_leaves_the_screen() {
        let r = |x1, y1, x2, y2| Rect { x1, y1, x2, y2 };
        let on = |d| within(d, (800, 600));
        assert_eq!(on(None), (r(0, 0, 800, 600), true));
        assert_eq!(on(Some(r(-40, 10, 900, 700))), (r(0, 10, 800, 600), false));
        // even if nothing changed (only a capture), a valid region is needed.
        assert_eq!(on(Some(r(0, 0, 0, 0))), (r(0, 0, 1, 1), false));
        assert_eq!(on(Some(r(900, 0, 950, 10))), (r(0, 0, 1, 1), false));
    }
}
