//! `ext_session_lock_v1`: screen lock. the client (noctalia) draws the lock screen; here only
//! the following is ensured: while locked nothing else is visible or takes input, and only the one who
//! set the lock can open it. the screen stays locked even if the client dies.

use crate::abi::*;
use crate::asm::*;
use crate::content::{Content, Pixels, View};
use crate::permit::Cap;
use crate::proto::*;
use crate::screens::OutputId;
use crate::server::{Server, add_object, event, server_of};
use crate::surface;
use crate::ui::{self, Canvas, Theme};
use crate::vk::texture::Texture;
use crate::vk::{Gpu, Upload};
use std::ffi::CStr;
use std::ptr;
use std::sync::Arc;

mod lock_error {
    pub const INVALID_DESTROY: u32 = 0;
    pub const INVALID_UNLOCK: u32 = 1;
    pub const ROLE: u32 = 2;
    pub const DUPLICATE_OUTPUT: u32 = 3;
    pub const ALREADY_CONSTRUCTED: u32 = 4;
}

mod surface_error {
    pub const COMMIT_BEFORE_FIRST_ACK: u32 = 0;
    pub const NULL_BUFFER: u32 = 1;
    pub const DIMENSIONS_MISMATCH: u32 = 2;
    pub const INVALID_SERIAL: u32 = 3;
}

/// a screen's lock surface.
struct Cover {
    client: *mut Client,
    /// `ext_session_lock_surface_v1`
    id: u32,
    surface: *mut Surface,
    output: OutputId,
    /// Yollanan boylar, seriyle.
    offered: Vec<(u32, (i32, i32))>,
    acked: Option<(i32, i32)>,
}

#[derive(Default)]
pub struct Lock {
    locked: bool,
    /// the object that set the lock; `None` if its client died.
    holder: Option<(*mut Client, u32)>,
    /// the `locked` event was sent.
    told: bool,
    /// the image from before locking may still be on screen.
    exposed: Vec<OutputId>,
    /// their locked frame was drawn, not yet shown.
    covered: Vec<OutputId>,
    covers: Vec<Cover>,
    /// text shown when the lock program dies.
    notice: Option<Content>,
}

const NOTICE: (i32, i32) = (560, 112);

impl Lock {
    pub fn is_locked(&self) -> bool {
        self.locked
    }

    /// locked, but nobody can unlock it.
    pub fn is_abandoned(&self) -> bool {
        self.locked && self.holder.is_none()
    }

    /// the lock surface shown on screen.
    pub(crate) fn surface_on(&self, output: OutputId) -> Option<*mut Surface> {
        let on = |c: &&Cover| c.output == output && unsafe { (*c.surface).mapped } != 0;
        self.covers.iter().find(on).map(|c| c.surface)
    }

    pub(crate) fn output_of(&self, s: *mut Surface) -> Option<OutputId> {
        let cover = self.covers.iter().find(|c| c.surface == s);
        cover.map(|c| c.output)
    }

    pub(crate) fn gpu_lost(&mut self) {
        self.notice = None;
    }

    /// the screen's locked frame was drawn.
    pub(crate) fn drawn(&mut self, output: OutputId) {
        if self.exposed.contains(&output) && !self.covered.contains(&output) {
            self.covered.push(output);
        }
    }

    /// text saying what to do when there is no lock program.
    pub(crate) fn notice(
        &mut self,
        gpu: &Arc<Gpu>,
        uploads: &mut Vec<Upload>,
    ) -> Option<&mut Content> {
        if !self.is_abandoned() {
            self.notice = None;
            return None;
        }
        if self.notice.is_none() {
            let (w, h) = NOTICE;
            let t = Theme::load();
            let mut c = Canvas::new(w, h);
            c.fill([0, 0, w, h], t.bg);
            c.frame([0, 0, w, h], t.lnm);
            c.corners([0, 0, w, h], 10, t.fg);
            ui::title(&mut c, &t, "04 // LOCKED");
            c.text(
                16.0,
                50.0,
                ui::HEAD,
                t.fg,
                "THE LOCK SCREEN PROGRAM STOPPED",
            );
            let help = "CTRL+ALT+F2, LOG IN, RUN: zeppelin unlock";
            c.text(16.0, 78.0, ui::BODY, t.fgd, help);
            let mut texture = Texture::new(gpu, w as u32, h as u32, true).ok()?;
            texture.staging().copy_from_slice(&c.data);
            let whole = Rect {
                x1: 0,
                y1: 0,
                x2: w,
                y2: h,
            };
            uploads.push(texture.upload(whole));
            self.notice = Some(Content {
                pixels: Pixels::Copied(texture),
                view: View::PLAIN,
                damage: whole,
            });
        }
        self.notice.as_mut()
    }
}

impl Server {
    /// the lock begins: the desktop is not drawn again, and no input is taken.
    fn lock(&mut self, holder: (*mut Client, u32)) {
        let outputs = self.shell.iter().flat_map(|s| s.outputs()).map(|s| s.id);
        let outputs: Vec<_> = outputs.filter(|&id| !self.power.is_dark(id)).collect();
        // a lock that replaces a dead one carries on from where it left off.
        if !self.lock.locked {
            self.lock.exposed = outputs;
            self.lock.covered.clear();
        }
        self.lock.locked = true;
        self.lock.holder = Some(holder);
        self.lock.told = false;
        self.cancel_picks();
        self.with_binds(|binds, _| binds.stop_repeat());
        self.with_seat(|seat, server| {
            seat.end_grab(server, false);
            server.with_shell(|shell, _| shell.drop_map());
            seat.release_buttons(server);
            seat.dismiss_popups(server);
        });
        self.core.dirty = 1;
        self.settle_lock();
    }

    fn unlock(&mut self) {
        self.lock.locked = false;
        self.lock.holder = None;
        self.lock.exposed.clear();
        self.lock.covers.clear();
        self.lock.notice = None;
        self.with_seat(|seat, server| seat.refresh(server));
        self.core.dirty = 1;
    }

    /// the lock program died and the user unlocks from another terminal. it is not accepted
    /// from the terminal: then the requester is inside the locked session.
    pub fn rescue_lock(&mut self) -> Result<(), String> {
        if !self.lock.locked {
            return Err("the session is not locked".into());
        }
        if !self.lock.is_abandoned() {
            return Err("the lock screen is still running".into());
        }
        if !self.away {
            return Err("switch to another terminal and log in first".into());
        }
        self.unlock();
        Ok(())
    }

    /// are all screens gone? then the client is told: sleep may be waiting for this.
    pub(crate) fn settle_lock(&mut self) {
        let Some((c, id)) = self
            .lock
            .holder
            .filter(|_| self.lock.locked && !self.lock.told)
        else {
            return;
        };
        let alive: Vec<_> = self
            .shell
            .iter()
            .flat_map(|s| s.outputs())
            .map(|s| s.id)
            .collect();
        // while on another terminal our image is not on screen; on return the first frame is locked.
        let (power, away) = (&self.power, self.away);
        let still = |id: &OutputId| !away && alive.contains(id) && !power.is_dark(*id);
        self.lock.exposed.retain(still);
        if self.lock.exposed.is_empty() {
            self.lock.told = true;
            unsafe { event(c, id, ev::ext_session_lock_v1::LOCKED, &[]) };
        }
    }

    /// the screen's frame went out.
    pub(crate) fn lock_shown(&mut self, output: OutputId) {
        if let Some(i) = self.lock.covered.iter().position(|&o| o == output) {
            self.lock.covered.swap_remove(i);
            self.lock.exposed.retain(|&o| o != output);
            self.settle_lock();
        }
    }

    /// the lock surface that gets the keyboard: the active screen's, otherwise the first.
    pub(crate) fn lock_focus(&self) -> Option<*mut Surface> {
        let here = self.shell.as_ref()?.active_output();
        let own = here.and_then(|o| self.lock.surface_on(o));
        let any = || {
            self.lock
                .covers
                .iter()
                .find_map(|c| self.lock.surface_on(c.output))
        };
        own.or_else(any)
    }

    /// screens changed: sizes are reported again.
    pub(crate) fn lock_outputs(&mut self) {
        for i in 0..self.lock.covers.len() {
            self.offer_cover(i);
        }
        self.settle_lock();
    }

    fn offer_cover(&mut self, i: usize) {
        let c = &self.lock.covers[i];
        let screen = self.shell.as_ref().and_then(|s| s.screen(c.output));
        let Some(size) = screen.map(|s| s.size()) else {
            return; // screen went away
        };
        if c.offered.last().map(|o| o.1).or(c.acked) == Some(size) {
            return;
        }
        let serial = self.next_serial();
        let c = &mut self.lock.covers[i];
        c.offered.push((serial, size));
        let args = [serial, size.0 as u32, size.1 as u32].map(Arg::from);
        let ev = ev::ext_session_lock_surface_v1::CONFIGURE;
        unsafe { event(c.client, c.id, ev, &args) };
    }
}

pub(crate) fn forget_client(server: &mut Server, c: *mut Client) {
    let lock = &mut server.lock;
    lock.covers.retain(|x| x.client != c);
    if lock.holder.is_some_and(|h| h.0 == c) {
        lock.holder = None; // kilit durur
        server.core.dirty = 1;
    }
}

/// surface being destroyed.
pub(crate) fn surface_gone(server: &mut Server, s: *mut Surface) {
    let n = server.lock.covers.len();
    server.lock.covers.retain(|c| c.surface != s);
    if server.lock.covers.len() < n {
        unsafe { (*s).commit_hook = None };
        server.core.dirty = 1;
    }
}

pub(crate) fn has_role(server: &Server, s: *mut Surface) -> bool {
    server.lock.output_of(s).is_some()
}

unsafe fn error(c: *mut Client, id: u32, code: u32, msg: &CStr) -> i32 {
    unsafe { zp_post_error(c, id, code, msg.as_ptr()) }
}

unsafe extern "C" fn on_commit(s: *mut Surface) -> i32 {
    unsafe {
        let covers = &server_of((*s).client).lock.covers;
        let Some(cover) = covers.iter().find(|c| c.surface == s) else {
            return 0;
        };
        let (c, id) = (cover.client, cover.id);
        let Some(size) = cover.acked else {
            let code = surface_error::COMMIT_BEFORE_FIRST_ACK;
            return error(c, id, code, c"commit before ack_configure");
        };
        let p = &(*s).pending;
        if p.attached == 0 {
            return 0;
        }
        let Some(b) = p.buffer.as_ref() else {
            return error(
                c,
                id,
                surface_error::NULL_BUFFER,
                c"a lock surface needs a buffer",
            );
        };
        // `wp_viewport` gives the size separately.
        let plain = p.scale <= 1 && p.view_dst == NO_DST && p.view_src == NO_SRC;
        if plain && (b.width, b.height) != size {
            let code = surface_error::DIMENSIONS_MISMATCH;
            return error(c, id, code, c"buffer does not match the configured size");
        }
    }
    0
}

// ---- istekler ----

pub(crate) unsafe extern "C" fn lock(c: *mut Client, _: u32, args: *const Arg) -> i32 {
    unsafe {
        let id = (*args).v as u32;
        if let Err(e) = add_object(c, id, &EXT_SESSION_LOCK_V1, 1, 0) {
            return e;
        }
        let refuse = move |c| {
            event(c, id, ev::ext_session_lock_v1::FINISHED, &[]);
        };
        if server_of(c).lock.holder.is_some() {
            refuse(c); // zaten kilitli
            return 0;
        }
        // a fake lock screen could collect the password: it is asked of an unrecognized program.
        server_of(c).ask(c, Cap::Layer, move |server, yes| {
            let object = zp_object_get(c, id).as_ref();
            let alive = object.is_some_and(|o| ptr::eq(o.iface, &EXT_SESSION_LOCK_V1));
            if !alive {
                return;
            }
            match yes && server.lock.holder.is_none() {
                true => server.lock((c, id)),
                false => refuse(c),
            }
        });
    }
    0
}

pub(crate) unsafe extern "C" fn destroy(c: *mut Client, id: u32, _: *const Arg) -> i32 {
    unsafe {
        let server = server_of(c);
        if server.lock.holder == Some((c, id)) {
            if server.lock.told {
                let code = lock_error::INVALID_DESTROY;
                return error(c, id, code, c"the session is locked, unlock it first");
            }
            server.unlock(); // gave up before it even locked
        }
    }
    0
}

pub(crate) unsafe extern "C" fn unlock(c: *mut Client, id: u32, _: *const Arg) -> i32 {
    unsafe {
        let server = server_of(c);
        if server.lock.holder != Some((c, id)) || !server.lock.told {
            let code = lock_error::INVALID_UNLOCK;
            return error(c, id, code, c"this lock is not in effect");
        }
        server.unlock();
        zp_object_remove(c, id);
    }
    0
}

pub(crate) unsafe extern "C" fn get_surface(c: *mut Client, id: u32, args: *const Arg) -> i32 {
    unsafe {
        let args = &*args.cast::<[Arg; 3]>();
        let (new_id, s) = (args[0].v as u32, args[1].len as *mut Surface);
        let server = server_of(c);
        if surface::has_role(&*s) {
            return error(c, id, lock_error::ROLE, c"surface already has a role");
        }
        if (*s).mapped != 0 || !(*s).pending.buffer.is_null() {
            let code = lock_error::ALREADY_CONSTRUCTED;
            return error(c, id, code, c"surface already has a buffer");
        }
        let output = server.output_named_by(&args[2]);
        let taken = |x: &Cover| x.client == c && Some(x.output) == output;
        if server.lock.covers.iter().any(taken) {
            let code = lock_error::DUPLICATE_OUTPUT;
            return error(c, id, code, c"this output already has a lock surface");
        }
        if let Err(e) = add_object(c, new_id, &EXT_SESSION_LOCK_SURFACE_V1, 1, 0) {
            return e;
        }
        // the surface of a rejected lock or a leaving screen stays silent.
        let ours = server.lock.holder == Some((c, id));
        let Some(output) = output.filter(|_| ours) else {
            return 0;
        };
        (*s).commit_hook = Some(on_commit);
        server.lock.covers.push(Cover {
            client: c,
            id: new_id,
            surface: s,
            output,
            offered: Vec::new(),
            acked: None,
        });
        server.offer_cover(server.lock.covers.len() - 1);
    }
    0
}

pub(crate) unsafe extern "C" fn surface_destroy(c: *mut Client, id: u32, _: *const Arg) -> i32 {
    unsafe {
        let server = server_of(c);
        let mine = |x: &&Cover| (x.client, x.id) == (c, id);
        if let Some(s) = server.lock.covers.iter().find(mine).map(|x| x.surface) {
            surface_gone(server, s);
            server.with_seat(|seat, server| seat.refresh(server));
        }
    }
    0
}

pub(crate) unsafe extern "C" fn ack(c: *mut Client, id: u32, args: *const Arg) -> i32 {
    unsafe {
        let serial = (*args).v as u32;
        let covers = &mut server_of(c).lock.covers;
        let Some(cover) = covers.iter_mut().find(|x| (x.client, x.id) == (c, id)) else {
            return 0;
        };
        let Some(i) = cover.offered.iter().position(|o| o.0 == serial) else {
            let code = surface_error::INVALID_SERIAL;
            return error(c, id, code, c"unknown configure serial");
        };
        cover.acked = Some(cover.offered[i].1);
        cover.offered.drain(..=i);
    }
    0
}
