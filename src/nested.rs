//! running as a window inside another compositor (niri).

use crate::abi::Source;
use crate::backend::{Backend, GpuOptions};
use crate::binds::MainMod;
use crate::compose::{self, BACKGROUND};
use crate::input::{HostInput, deliver};
use crate::render_thread::{Job, Presented, Presenter};
use crate::seat::{Relative, Scroll};
use crate::server::Server;
use crate::session::{Painter, raise_priority};
use crate::stats::now_ns;
use crate::vk::swapchain::Swapchain;
use crate::vk::{Fault, Gpu, Pass};
use ash::{khr, vk};
use std::os::fd::AsRawFd;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use wayland_client::globals::{GlobalListContents, registry_queue_init};
use wayland_client::protocol::{
    wl_callback, wl_compositor, wl_keyboard, wl_pointer, wl_registry, wl_seat, wl_surface,
};
use wayland_client::{Connection, Dispatch, EventQueue, Proxy, QueueHandle, WEnum, delegate_noop};
use wayland_protocols::wp::keyboard_shortcuts_inhibit::zv1::client::{
    zwp_keyboard_shortcuts_inhibit_manager_v1::ZwpKeyboardShortcutsInhibitManagerV1,
    zwp_keyboard_shortcuts_inhibitor_v1::ZwpKeyboardShortcutsInhibitorV1,
};
use wayland_protocols::wp::pointer_constraints::zv1::client::{
    zwp_locked_pointer_v1::ZwpLockedPointerV1,
    zwp_pointer_constraints_v1::{Lifetime, ZwpPointerConstraintsV1},
};
use wayland_protocols::wp::relative_pointer::zv1::client::{
    zwp_relative_pointer_manager_v1::ZwpRelativePointerManagerV1,
    zwp_relative_pointer_v1::{self, ZwpRelativePointerV1},
};
use wayland_protocols::xdg::shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base};

const DEFAULT_SIZE: (u32, u32) = (1280, 720);

/// the outer window's state.
struct Window {
    size: (u32, u32),
    /// the size that takes effect with the next `xdg_surface.configure`.
    next_size: (u32, u32),
    configured: bool,
    /// the outer compositor wants a new frame. wrong while the window is hidden.
    ready: bool,
    /// time of the last frame shown on screen; not yet reported to the clients.
    shown: Option<u32>,
    closed: bool,
    /// a new reason to draw arose (size changed, presentation failed).
    redraw: bool,
    /// input waiting to be processed.
    input: Vec<HostInput>,
    pointer: Option<wl_pointer::WlPointer>,
    keyboard: Option<wl_keyboard::WlKeyboard>,
    relative: Option<ZwpRelativePointerManagerV1>,
    /// the scroll group not yet ended, and its time.
    scroll: (Scroll, u32),
}

impl Window {
    fn new() -> Window {
        Window {
            size: DEFAULT_SIZE,
            next_size: DEFAULT_SIZE,
            configured: false,
            ready: true,
            shown: None,
            closed: false,
            redraw: false,
            input: Vec::new(),
            pointer: None,
            keyboard: None,
            relative: None,
            scroll: (Scroll::default(), 0),
        }
    }

    fn can_draw(&self) -> bool {
        self.configured && self.ready
    }

    fn configure(&mut self) {
        self.redraw |= !self.configured || self.size != self.next_size;
        self.configured = true;
        self.size = self.next_size;
    }

    /// a frame was tried for presentation. if it failed, there is no commit: no callback ever comes,
    /// and it is retried at once.
    fn presented(&mut self, ok: bool) {
        self.ready = !ok;
        self.redraw |= !ok;
    }

    fn frame_done(&mut self, time: u32) {
        self.ready = true;
        self.shown = Some(time);
    }
}

/// lives on the draw thread. field order: the swapchain goes before the surface it is bound to.
struct WindowPresenter {
    swapchain: Swapchain,
    surface: wl_surface::WlSurface,
    qh: QueueHandle<Window>,
    gpu: Arc<Gpu>,
    realtime: bool,
    lose_every: Option<u64>,
}

impl WindowPresenter {
    fn draw(&mut self, job: &Job, quit: &AtomicBool) -> Result<Presented, String> {
        let (width, height) = job.size;
        let Some(index) = self.swapchain.acquire(width, height)? else {
            return Ok(Presented::NoImage);
        };
        // takes effect with the commit the presentation makes.
        self.surface.frame(&self.qh, ());
        let pass = Pass {
            uploads: &job.uploads,
            foreign: &job.foreign,
            draws: &job.draws,
            clear: BACKGROUND,
            damage: Some(job.damage),
        };
        let shown = self.swapchain.draw(index, &pass, &job.shots)?;
        let submitted_ns = now_ns();
        // can take a long time: another app may be locking the gpu.
        while !self.swapchain.wait_done()? {
            if quit.load(Relaxed) {
                return Ok(Presented::Retry);
            }
        }
        Ok(if shown {
            Presented::Shown { submitted_ns }
        } else {
            Presented::Retry
        })
    }
}

impl Presenter for WindowPresenter {
    fn started(&mut self) {
        if self.realtime {
            raise_priority();
        }
    }

    fn present(&mut self, job: &Job, quit: &AtomicBool, _: &dyn Fn()) -> Result<Presented, String> {
        if let Some(n) = self.lose_every
            && job.frame.is_multiple_of(n)
        {
            // the loss may come from any call; all of them are tried in order.
            let sites = [Fault::Submit, Fault::Present, Fault::Acquire];
            self.gpu
                .simulate_loss(sites[(job.frame / n - 1) as usize % sites.len()]);
        }
        match self.draw(job, quit) {
            Err(_) if self.gpu.is_lost() => Ok(Presented::Lost),
            result => result,
        }
    }
}

#[repr(C)]
pub struct Nested {
    source: Source,
    server: *mut Server,
    /// used only while the draw thread is idle.
    surface: wl_surface::WlSurface,
    /// the draw thread has open work.
    drawing: bool,
    window: Window,
    /// `None` if the outer compositor can't lock the pointer.
    constraints: Option<ZwpPointerConstraintsV1>,
    lock: Option<ZwpLockedPointerV1>,
    queue: EventQueue<Window>,
    conn: Connection,
}

unsafe extern "C" fn host_readable(source: *mut Source, _events: u32) {
    let nested = unsafe { &mut *source.cast::<Nested>() };
    if let Err(e) = nested.read_host() {
        nested.server().fail(e);
    }
}

impl Nested {
    /// opens the window on the outer compositor.
    pub fn open(server: &mut Server, main: MainMod) -> Result<Box<Nested>, String> {
        let conn = Connection::connect_to_env().map_err(|e| format!("host compositor: {e}"))?;
        let (globals, queue) =
            registry_queue_init::<Window>(&conn).map_err(|e| format!("host registry: {e}"))?;
        let qh = queue.handle();
        let bind = |e| format!("host compositor lacks an interface: {e}");
        let compositor: wl_compositor::WlCompositor = globals.bind(&qh, 1..=4, ()).map_err(bind)?;
        let wm_base: xdg_wm_base::XdgWmBase = globals.bind(&qh, 1..=1, ()).map_err(bind)?;
        let surface = compositor.create_surface(&qh, ());
        let xdg = wm_base.get_xdg_surface(&surface, &qh, ());
        let toplevel = xdg.get_toplevel(&qh, ());
        toplevel.set_title("Zeppelin".into());
        toplevel.set_app_id("zeppelin".into());
        let seat: wl_seat::WlSeat = globals.bind(&qh, 5..=7, ()).map_err(bind)?;
        if main == MainMod::Super {
            // ask the outer compositor for the Super shortcuts; if it can't give them, going back to Alt is up to the user.
            match globals.bind::<ZwpKeyboardShortcutsInhibitManagerV1, _, _>(&qh, 1..=1, ()) {
                Ok(m) => {
                    m.inhibit_shortcuts(&surface, &seat, &qh, ());
                }
                Err(_) => eprintln!("zeppelin: the host compositor keeps Super for itself"),
            }
        }
        // if neither is available the mouse can't be kept inside: the game locking the cursor would lose it.
        let constraints = globals.bind::<ZwpPointerConstraintsV1, _, _>(&qh, 1..=1, ());
        let relative = globals.bind::<ZwpRelativePointerManagerV1, _, _>(&qh, 1..=1, ());
        let holder = constraints.ok().zip(relative.ok());
        if holder.is_none() {
            eprintln!("zeppelin: the host compositor cannot lock the pointer");
        }
        surface.commit();
        conn.flush().map_err(|e| e.to_string())?;

        let mut nested = Box::new(Nested {
            source: Source {
                handler: host_readable,
            },
            server,
            surface,
            drawing: false,
            window: Window {
                relative: holder.as_ref().map(|h| h.1.clone()),
                ..Window::new()
            },
            constraints: holder.map(|h| h.0),
            lock: None,
            queue,
            conn,
        });
        let fd = nested.conn.backend().poll_fd().as_raw_fd();
        let watched = server.watch(fd, &mut nested.source);
        watched.map_err(|e| format!("epoll: {e}"))?;
        Ok(nested)
    }

    fn server(&mut self) -> &mut Server {
        unsafe { &mut *self.server }
    }

    fn read_host(&mut self) -> Result<(), String> {
        self.dispatch()?;
        if let Some(guard) = self.queue.prepare_read()
            && let Err(e) = guard.read()
        {
            use wayland_client::backend::WaylandError;
            match e {
                WaylandError::Io(e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
                e => return Err(format!("host connection: {e}")),
            }
        }
        self.dispatch()
    }

    /// processes the outer events in the queue. the events may land in the queue without the fd
    /// waking up, since Vulkan reads the same connection; it is also called after every presentation.
    fn dispatch(&mut self) -> Result<(), String> {
        let sent = self.queue.dispatch_pending(&mut self.window);
        sent.map_err(|e| format!("host events: {e}"))?;
        if let Some(time) = self.window.shown.take() {
            compose::frame_shown(self.server(), time);
        }
        for input in std::mem::take(&mut self.window.input) {
            deliver(self.server(), input);
        }
        self.hold_pointer();
        if std::mem::take(&mut self.window.redraw) {
            // a draw step may have passed in this turn.
            let core = &mut self.server().core;
            core.dirty = 1;
            core.again = 1;
        }
        if self.window.closed {
            self.server().core.quit = 1;
        }
        match self.conn.flush() {
            Err(wayland_client::backend::WaylandError::Io(e))
                if e.kind() == std::io::ErrorKind::WouldBlock =>
            {
                Ok(())
            }
            other => other.map_err(|e| format!("host connection: {e}")),
        }
    }

    /// locks the outer mouse while a constraint is active inside: we move the cursor from relative motion ourselves.
    fn hold_pointer(&mut self) {
        let server = unsafe { &*self.server };
        let seat = server.seat.as_ref();
        let held =
            |seat: &crate::seat::Seat| seat.constraint(server).is_some() || seat.is_panning();
        let wanted = seat.is_some_and(|seat| held(seat));
        let at = seat.and_then(|seat| seat.position());
        match (&self.lock, wanted) {
            (None, true) => {
                if let (Some(c), Some(p)) = (&self.constraints, &self.window.pointer) {
                    let (qh, life) = (self.queue.handle(), Lifetime::Persistent);
                    self.lock = Some(c.lock_pointer(&self.surface, p, None, life, &qh, ()));
                }
            }
            // the surface is committed only while the draw thread is idle; we come back here when the frame ends.
            (Some(_), false) if self.drawing => return,
            (Some(lock), false) => {
                if let Some((x, y)) = at {
                    lock.set_cursor_position_hint(x, y);
                    self.surface.commit();
                }
                lock.destroy();
                self.lock = None;
            }
            _ => return,
        }
        let _ = self.conn.flush(); // an error shows on the next read
    }
}

impl Backend for Nested {
    fn start(&mut self, options: GpuOptions) -> Result<(Arc<Gpu>, Box<dyn Presenter>), String> {
        let exts = [khr::surface::NAME, khr::wayland_surface::NAME];
        let gpu = Gpu::with_driver(options.kind, &exts, options.validate, options.driver)?;
        let info = vk::WaylandSurfaceCreateInfoKHR::default()
            .display(self.conn.backend().display_ptr().cast())
            .surface(self.surface.id().as_ptr().cast());
        let vk_surface = unsafe {
            khr::wayland_surface::Instance::new(&gpu.entry, &gpu.instance)
                .create_wayland_surface(&info, None)
                .map_err(|e| format!("vkCreateWaylandSurfaceKHR: {e}"))?
        };
        let presenter = WindowPresenter {
            swapchain: Swapchain::new(&gpu, vk_surface)?,
            surface: self.surface.clone(),
            qh: self.queue.handle(),
            gpu: gpu.clone(),
            realtime: options.realtime,
            lose_every: options.lose_every,
        };
        self.drawing = false;
        self.window.presented(false);
        Ok((gpu, Box::new(presenter)))
    }

    fn draw(&mut self, server: &mut Server, painter: &mut Painter) -> Result<(), String> {
        self.hold_pointer();
        if !self.window.can_draw() || painter.busy() {
            return Ok(());
        }
        let start_ns = now_ns();
        let size = self.window.size;
        server.core.dirty = 0;
        server.step(start_ns, size);
        let frame = compose::frame(server, &painter.gpu, size);
        // while a motion is running, the next frame continues on time.
        server.core.dirty |= server.is_animating() as u32;
        self.window.presented(true); // the callback is requested before presentation
        if frame.is_empty() {
            // ask only for the next frame's time: clients stay at the outer screen's rate.
            self.surface.frame(&self.queue.handle(), ());
            self.surface.commit();
            compose::release_deferred(server);
            return self.dispatch();
        }
        self.drawing = true;
        painter.submit(Job {
            frame: 0,
            size,
            uploads: frame.uploads,
            foreign: frame.foreign,
            draws: frame.draws,
            scan: Vec::new(),
            shots: frame.shots,
            damage: frame.damage,
            start_ns,
        });
        Ok(())
    }

    fn finished(&mut self, _: &mut Server, shown: bool) -> Result<(), String> {
        self.drawing = false;
        if !shown {
            self.window.presented(false);
        }
        self.dispatch()
    }

    fn can_constrain(&self) -> bool {
        self.constraints.is_some()
    }
}

impl Dispatch<wl_seat::WlSeat, ()> for Window {
    fn event(
        w: &mut Self,
        seat: &wl_seat::WlSeat,
        event: wl_seat::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_seat::Event::Capabilities {
            capabilities: WEnum::Value(c),
        } = event
        {
            if c.contains(wl_seat::Capability::Pointer) && w.pointer.is_none() {
                let pointer = seat.get_pointer(qh, ());
                if let Some(m) = &w.relative {
                    m.get_relative_pointer(&pointer, qh, ());
                }
                w.pointer = Some(pointer);
            }
            if c.contains(wl_seat::Capability::Keyboard) && w.keyboard.is_none() {
                w.keyboard = Some(seat.get_keyboard(qh, ()));
            }
        }
    }
}

impl Dispatch<wl_keyboard::WlKeyboard, ()> for Window {
    fn event(
        w: &mut Self,
        _: &wl_keyboard::WlKeyboard,
        event: wl_keyboard::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        use wl_keyboard::Event;
        // the outer keymap is not used: key codes are read with our layout.
        w.input.push(match event {
            Event::Enter { keys, .. } => {
                let keys = keys
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .map(|k| u32::from_ne_bytes(*k));
                HostInput::KeysEnter(keys.collect())
            }
            Event::Leave { .. } => HostInput::KeysLeave,
            Event::Key {
                time, key, state, ..
            } => HostInput::Key(
                key,
                state == WEnum::Value(wl_keyboard::KeyState::Pressed),
                time,
            ),
            _ => return,
        });
    }
}

impl Dispatch<wl_pointer::WlPointer, ()> for Window {
    fn event(
        w: &mut Self,
        pointer: &wl_pointer::WlPointer,
        event: wl_pointer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        use wl_pointer::{Axis, Event};
        let (scroll, at) = &mut w.scroll;
        w.input.push(match event {
            Event::Enter {
                serial,
                surface_x,
                surface_y,
                ..
            } => {
                pointer.set_cursor(serial, None, 0, 0); // we draw the cursor ourselves
                HostInput::Motion(surface_x, surface_y, *at)
            }
            Event::Leave { .. } => HostInput::PointerLeave,
            Event::Motion {
                time,
                surface_x,
                surface_y,
            } => {
                *at = time;
                HostInput::Motion(surface_x, surface_y, time)
            }
            Event::Button {
                time,
                button,
                state,
                ..
            } => {
                let pressed = state == WEnum::Value(wl_pointer::ButtonState::Pressed);
                HostInput::Button(button, pressed, time)
            }
            Event::Axis { time, axis, value } => {
                *at = time;
                match axis {
                    WEnum::Value(Axis::HorizontalScroll) => scroll.horizontal += value,
                    _ => scroll.vertical += value,
                }
                return;
            }
            Event::AxisDiscrete { axis, discrete } => {
                match axis {
                    WEnum::Value(Axis::HorizontalScroll) => scroll.steps_x += discrete,
                    _ => scroll.steps_y += discrete,
                }
                return;
            }
            Event::AxisStop { time, axis } => {
                *at = time;
                match axis {
                    WEnum::Value(Axis::HorizontalScroll) => scroll.stop_x = true,
                    _ => scroll.stop_y = true,
                }
                return;
            }
            Event::Frame if *scroll != Scroll::default() => {
                HostInput::Scroll(std::mem::take(scroll), *at)
            }
            _ => return,
        });
    }
}

impl Dispatch<ZwpRelativePointerV1, ()> for Window {
    fn event(
        w: &mut Self,
        _: &ZwpRelativePointerV1,
        event: zwp_relative_pointer_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let zwp_relative_pointer_v1::Event::RelativeMotion {
            utime_hi,
            utime_lo,
            dx,
            dy,
            dx_unaccel,
            dy_unaccel,
        } = event
        {
            w.input.push(HostInput::Relative(Relative {
                dx,
                dy,
                raw_dx: dx_unaccel,
                raw_dy: dy_unaccel,
                time_us: (utime_hi as u64) << 32 | utime_lo as u64,
            }));
        }
    }
}

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for Window {
    fn event(
        _: &mut Self,
        _: &wl_registry::WlRegistry,
        _: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

delegate_noop!(Window: ignore wl_compositor::WlCompositor);
delegate_noop!(Window: ignore wl_surface::WlSurface);
delegate_noop!(Window: ignore ZwpPointerConstraintsV1);
delegate_noop!(Window: ignore ZwpLockedPointerV1);
delegate_noop!(Window: ignore ZwpRelativePointerManagerV1);
delegate_noop!(Window: ignore ZwpKeyboardShortcutsInhibitManagerV1);
delegate_noop!(Window: ignore ZwpKeyboardShortcutsInhibitorV1);

impl Dispatch<wl_callback::WlCallback, ()> for Window {
    fn event(
        w: &mut Self,
        _: &wl_callback::WlCallback,
        event: wl_callback::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_callback::Event::Done { callback_data } = event {
            w.frame_done(callback_data);
        }
    }
}

impl Dispatch<xdg_wm_base::XdgWmBase, ()> for Window {
    fn event(
        _: &mut Self,
        base: &xdg_wm_base::XdgWmBase,
        event: xdg_wm_base::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_wm_base::Event::Ping { serial } = event {
            base.pong(serial);
        }
    }
}

impl Dispatch<xdg_surface::XdgSurface, ()> for Window {
    fn event(
        w: &mut Self,
        surface: &xdg_surface::XdgSurface,
        event: xdg_surface::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_surface::Event::Configure { serial } = event {
            surface.ack_configure(serial);
            w.configure();
        }
    }
}

impl Dispatch<xdg_toplevel::XdgToplevel, ()> for Window {
    fn event(
        w: &mut Self,
        _: &xdg_toplevel::XdgToplevel,
        event: xdg_toplevel::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            xdg_toplevel::Event::Configure { width, height, .. } => {
                w.next_size = match (width, height) {
                    (1.., 1..) => (width as u32, height as u32),
                    _ => DEFAULT_SIZE,
                };
            }
            xdg_toplevel::Event::Close => w.closed = true,
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn window() -> Window {
        Window::new()
    }

    #[test]
    fn nothing_is_drawn_before_configure_or_while_hidden() {
        let mut w = window();
        assert!(!w.can_draw());
        w.configure();
        assert!(w.can_draw());
        w.presented(true);
        assert!(!w.can_draw(), "callback gelene dek beklenir");
        w.frame_done(5);
        assert!(w.can_draw());
        assert_eq!(w.shown, Some(5));
    }

    #[test]
    fn resize_asks_for_a_redraw() {
        let mut w = window();
        w.configure();
        assert!(std::mem::take(&mut w.redraw), "ilk configure");
        w.configure();
        assert!(!w.redraw, "same size");
        w.next_size = (700, 500);
        w.configure();
        assert!(w.redraw);
        assert_eq!(w.size, (700, 500));
    }

    #[test]
    fn failed_present_is_retried_at_once() {
        let mut w = window();
        w.configure();
        w.redraw = false;
        w.presented(false);
        assert!(w.can_draw() && w.redraw);
    }
}
