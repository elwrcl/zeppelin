//! a surface's content has three stops:
//!
//! - `Surface::current.buffer`: the client's last commit. a newer one skips the old one.
//! - `Waiting`: a buffer waiting for its gpu work to finish. a newer one does not displace it; otherwise
//!   a fast client would keep the screen open on frames that never finished.
//! - `Content`: what is shown on screen.

use crate::abi::{Buffer, Core, NO_DST, NO_SRC, Rect, Source, Surface};
use crate::asm::{zp_buffer_release, zp_rect_union};
use crate::pacing::smooth;
use crate::server::{Server, Trash};
use crate::stats::now_ns;
use crate::vk::Gpu;
use crate::vk::import::Imported;
use crate::vk::texture::Texture;
use std::collections::VecDeque;
use std::os::fd::{AsRawFd, OwnedFd};
use std::rc::Rc;
use std::sync::Arc;

/// `Surface::texture` shows this.
pub struct Content {
    pub pixels: Pixels,
    pub view: View,
    /// area changed since the last draw, in buffer pixels.
    pub damage: Rect,
}

/// how the buffer sits on the surface, as it was when the content arrived.
#[derive(Clone, Copy, Debug)]
pub struct View {
    pub scale: i32,
    /// `Surface::geometry`
    pub geometry: [i32; 4],
    /// `SurfaceState::view_src` and `view_dst`
    pub src: [i32; 4],
    pub dst: [i32; 2],
}

impl View {
    /// one to one, unscaled.
    pub const PLAIN: View = View {
        scale: 1,
        geometry: [0; 4],
        src: NO_SRC,
        dst: NO_DST,
    };

    pub fn of(s: &Surface) -> View {
        View {
            scale: s.current.scale,
            geometry: s.geometry,
            src: s.current.view_src,
            dst: s.current.view_dst,
        }
    }
}

pub enum Pixels {
    /// texture copied from SHM; the buffer was already released.
    Copied(Texture),
    /// the client's own image. not released until a new one arrives.
    Direct(*mut Buffer),
    /// the last image of a closed window; its buffer went back to the client.
    Kept(Rc<Imported>),
}

impl Content {
    /// the part shown on the surface: x, y, w, h, buffer pixels.
    pub fn source(&self) -> [f64; 4] {
        let scale = self.view.scale as f64;
        if self.view.src != NO_SRC {
            return self.view.src.map(|v| v as f64 / 256.0 * scale);
        }
        let (w, h) = self.pixels.size();
        [0.0, 0.0, w as f64, h as f64]
    }

    /// surface size, in logical pixels.
    pub fn size(&self) -> (f64, f64) {
        if self.view.dst != NO_DST {
            return (self.view.dst[0] as f64, self.view.dst[1] as f64);
        }
        let ([_, _, w, h], scale) = (self.source(), self.view.scale as f64);
        (w / scale, h / scale)
    }

    /// logical pixels: the size of all content and the window's place inside it.
    pub fn window(&self) -> ((f64, f64), [f64; 4]) {
        let (w, h) = self.size();
        let g = self.view.geometry.map(f64::from);
        let (x, y) = (g[0].clamp(0.0, w), g[1].clamp(0.0, h));
        let (gw, gh) = (g[2].min(w - x), g[3].min(h - y));
        // geometry that doesn't intersect the surface is meaningless.
        let part = if gw > 0.0 && gh > 0.0 {
            [x, y, gw, gh]
        } else {
            [0.0, 0.0, w, h]
        };
        ((w, h), part)
    }
}

impl Pixels {
    /// the gpu image of `Direct` content.
    pub fn imported(&self) -> Option<&Imported> {
        match self {
            Pixels::Copied(_) => None,
            Pixels::Direct(b) => unsafe { (**b).image.cast::<Imported>().as_ref() },
            Pixels::Kept(i) => Some(i),
        }
    }

    /// nothing underneath is visible.
    pub fn is_opaque(&self) -> bool {
        match self {
            Pixels::Copied(t) => t.opaque,
            _ => self.imported().is_some_and(|i| i.opaque),
        }
    }

    /// Piksel boyutu.
    pub fn size(&self) -> (u32, u32) {
        match self {
            Pixels::Copied(t) => (t.width, t.height),
            Pixels::Direct(b) => unsafe { ((**b).width as u32, (**b).height as u32) },
            Pixels::Kept(i) => (i.attributes.width as u32, i.attributes.height as u32),
        }
    }
}

/// the surface's content.
pub fn of(s: &Surface) -> Option<&Content> {
    unsafe { s.texture.cast::<Content>().as_ref() }
}

pub fn of_mut(s: &mut Surface) -> Option<&mut Content> {
    unsafe { s.texture.cast::<Content>().as_mut() }
}

pub fn take(s: &mut Surface) -> Option<Content> {
    let p = std::mem::replace(&mut s.texture, std::ptr::null_mut());
    (!p.is_null()).then(|| *unsafe { Box::from_raw(p.cast::<Content>()) })
}

pub fn put(s: &mut Surface, c: Content) {
    debug_assert!(s.texture.is_null());
    s.texture = Box::into_raw(Box::new(c)).cast();
}

/// drops the content. textures and images go to `trash` to be deleted when the gpu is idle.
pub fn discard(server: &mut Server, c: Content) {
    match c.pixels {
        Pixels::Copied(t) => server.trash.push(Trash::Texture(t)),
        Pixels::Direct(b) => unsafe { zp_buffer_release(b) },
        Pixels::Kept(i) => server.trash.push(Trash::Imported(i)),
    }
}

struct Waiting {
    buffer: *mut Buffer,
    view: View,
    damage: Rect,
    /// the moment it started waiting.
    since_ns: u64,
    /// the moment the gpu work finished.
    done_ns: Option<u64>,
    watch: Option<Box<Watch>>,
}

/// wakes the loop when the buffer's gpu work finishes.
#[repr(C)]
pub struct Watch {
    source: Source,
    core: *mut Core,
    /// a copy of the dmabuf: epoll does not accept the same fd for two surfaces.
    fd: OwnedFd,
    fired_ns: Option<u64>,
}

unsafe extern "C" fn ready(source: *mut Source, _events: u32) {
    unsafe {
        let watch = &mut *source.cast::<Watch>();
        watch.fired_ns = Some(now_ns());
        (*watch.core).dirty = 1;
    }
}

impl Watch {
    fn new(server: &mut Server, fd: OwnedFd) -> Option<Box<Watch>> {
        let core = &raw mut server.core;
        let mut w = Box::new(Watch {
            source: Source { handler: ready },
            core,
            fd,
            fired_ns: None,
        });
        w.arm(libc::EPOLL_CTL_ADD).then_some(w)
    }

    /// one-shot: a ready fd must not keep waking the loop.
    fn arm(&mut self, op: i32) -> bool {
        self.fired_ns = None;
        let events = (libc::EPOLLIN | libc::EPOLLONESHOT) as u32;
        let mut ev = libc::epoll_event {
            events,
            u64: &raw mut self.source as u64,
        };
        let epfd = unsafe { (*self.core).epfd };
        unsafe { libc::epoll_ctl(epfd, op, self.fd.as_raw_fd(), &mut ev) == 0 }
    }
}

/// ends the watch. memory is freed when the running batch of events ends.
fn retire(server: &mut Server, watch: Option<Box<Watch>>) {
    if let Some(w) = watch {
        let (epfd, fd) = (server.core.epfd, w.fd.as_raw_fd());
        // even when the copied fd closes, the epoll registration stays while the dmabuf is open; it is removed by hand.
        unsafe { libc::epoll_ctl(epfd, libc::EPOLL_CTL_DEL, fd, std::ptr::null_mut()) };
        server.trash.push(Trash::Watch(w));
    }
}

/// has the writer finished all planes? returns the first unfinished plane's index.
fn unfinished(b: &Buffer) -> Option<usize> {
    let image = unsafe { b.image.cast::<Imported>().as_ref() }?;
    image.attributes.planes.iter().position(|p| {
        let mut p = libc::pollfd {
            fd: p.fd.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        unsafe { libc::poll(&mut p, 1, 0) == 0 }
    })
}

/// Arabellek beklemeden okunabilir.
pub fn is_ready(b: &Buffer) -> bool {
    unfinished(b).is_none()
}

/// a surface's frames that may wait in line; with more, the newest one drops the oldest.
const MOST_WAITING: usize = 4;

fn queue(s: &mut Surface) -> Option<&mut VecDeque<Waiting>> {
    unsafe { s.waiting.cast::<VecDeque<Waiting>>().as_mut() }
}

fn release(server: &mut Server, w: Waiting) {
    retire(server, w.watch);
    unsafe { zp_buffer_release(w.buffer) };
}

/// queues committed dmabufs and drops the ones already passed. must be called before the next commit
/// arrives: assembly writes over the `current` one, and a frame that finishes sooner would never show.
pub fn collect(server: &mut Server) {
    for surface in server.surfaces().to_vec() {
        let s = unsafe { &mut *surface };
        line_up(server, s);
        prune(server, s);
    }
}

impl Waiting {
    /// has the gpu work finished? if so, gives its moment; if not, arranges a wakeup.
    fn check(&mut self, server: &mut Server) -> bool {
        if self.done_ns.is_some() {
            return true;
        }
        let buffer = unsafe { &*self.buffer };
        let Some(plane) = unfinished(buffer) else {
            let seen = self.watch.as_ref().and_then(|w| w.fired_ns);
            self.done_ns = Some(seen.unwrap_or_else(now_ns));
            return true;
        };
        match &mut self.watch {
            Some(w) if w.fired_ns.is_some() => {
                w.arm(libc::EPOLL_CTL_MOD);
            }
            Some(_) => {}
            None => {
                let image = unsafe { &*buffer.image.cast::<Imported>() };
                let fd = image.attributes.planes[plane].fd.try_clone();
                self.watch = fd.ok().and_then(|fd| Watch::new(server, fd));
            }
        }
        false
    }
}

fn line_up(server: &mut Server, s: &mut Surface) {
    if unsafe { s.current.buffer.as_ref() }.is_none_or(|b| b.image.is_null()) {
        return;
    }
    let mut new = Waiting {
        buffer: std::mem::replace(&mut s.current.buffer, std::ptr::null_mut()),
        view: View::of(s),
        damage: std::mem::take(&mut s.current.damage),
        since_ns: now_ns(),
        done_ns: None,
        watch: None,
    };
    new.check(server); // measured independently of our own drawing
    if s.waiting.is_null() {
        s.waiting = Box::into_raw(Box::new(VecDeque::<Waiting>::new())).cast();
    }
    let all = queue(s).expect("just made");
    let extra = if all.len() >= MOST_WAITING {
        all.pop_back()
    } else {
        None
    };
    if let Some(old) = &extra {
        unsafe { zp_rect_union(&mut new.damage, &new.damage, &old.damage) };
    }
    all.push_back(new);
    if let Some(old) = extra {
        release(server, old);
    }
}

/// if a newer frame has finished, the older ones will never show: they go back to the client. a surface
/// may not be drawn at all; kept, the client would be stuck with no buffer.
fn prune(server: &mut Server, s: &mut Surface) {
    let Some(all) = queue(s) else {
        return;
    };
    let Some(last) = (0..all.len()).rev().find(|&i| all[i].check(server)) else {
        return;
    };
    let passed: Vec<_> = all.drain(..last).collect();
    for old in passed {
        let new = &mut all[0].damage;
        unsafe { zp_rect_union(new, new, &old.damage) };
        release(server, old);
    }
}

/// shows the newest finished frame. if `true` is returned, `current.buffer` is an SHM
/// buffer and its turn has come.
pub fn advance(server: &mut Server, s: &mut Surface) -> bool {
    line_up(server, s);
    prune(server, s);
    let Some(all) = queue(s) else {
        return !s.current.buffer.is_null();
    };
    let done = all.pop_front_if(|w| w.done_ns.is_some());
    let empty = all.is_empty();
    if empty {
        drop(unsafe { Box::from_raw(s.waiting.cast::<VecDeque<Waiting>>()) });
        s.waiting = std::ptr::null_mut();
    }
    if let Some(done) = done {
        show(server, s, done);
    }
    empty && !s.current.buffer.is_null()
}

/// puts in the finished frame.
fn show(server: &mut Server, s: &mut Surface, mut new: Waiting) {
    let now = now_ns();
    let done = new.done_ns.unwrap_or(now);
    s.gpu_ms = smooth(s.gpu_ms, done.saturating_sub(new.since_ns) as f32 / 1e6);
    s.changed_ns = now;
    retire(server, new.watch.take());
    let mut damage = new.damage;
    if let Some(old) = take(s) {
        unsafe { zp_rect_union(&mut damage, &damage, &old.damage) };
        discard(server, old);
    }
    put(
        s,
        Content {
            pixels: Pixels::Direct(new.buffer),
            view: new.view,
            damage,
        },
    );
}

/// detaches the shown content from the surface; it can still be drawn even if the client is gone.
pub fn take_for_closing(server: &mut Server, s: &mut Surface) -> Option<Content> {
    let mut content = take(s)?;
    if let Pixels::Direct(b) = content.pixels {
        let image = unsafe {
            let raw = (*b).image.cast_const().cast::<Imported>();
            Rc::increment_strong_count(raw);
            Rc::from_raw(raw)
        };
        let view = content.view;
        discard(server, content);
        content = Content {
            pixels: Pixels::Kept(image),
            view,
            damage: Rect::default(),
        };
    }
    Some(content)
}

/// drops the shown and the pending content.
pub fn clear(server: &mut Server, s: &mut Surface) {
    if let Some(content) = take(s) {
        discard(server, content);
    }
    if !s.waiting.is_null() {
        let all = *unsafe { Box::from_raw(s.waiting.cast::<VecDeque<Waiting>>()) };
        s.waiting = std::ptr::null_mut();
        for w in all {
            release(server, w);
        }
    }
}

/// a frame we sent is still running on the gpu.
pub fn has_unfinished(s: &Surface) -> bool {
    let newest = unsafe { s.current.buffer.as_ref() };
    let all = unsafe { s.waiting.cast::<VecDeque<Waiting>>().as_ref() };
    let running = |w: &Waiting| !is_ready(unsafe { &*w.buffer });
    all.is_some_and(|q| q.iter().any(running)) || newest.is_some_and(|b| !is_ready(b))
}

/// carries the copied content to the new device. dmabufs are renewed in `dmabuf::rebuild`.
pub fn rebuild(s: &mut Surface, gpu: &Arc<Gpu>) -> Result<(), String> {
    if of(s).is_some_and(|c| matches!(c.pixels, Pixels::Kept(_))) {
        take(s); // the old device's image; its buffer had already gone back to the client
    }
    if let Some(Content {
        pixels: Pixels::Copied(t),
        ..
    }) = of_mut(s)
    {
        *t = t.rebuild(gpu)?;
    }
    Ok(())
}
