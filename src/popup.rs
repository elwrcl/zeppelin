//! `xdg_positioner` and `xdg_popup`: menus, dropdowns, tooltips.

use crate::abi::*;
use crate::asm::*;
use crate::proto::*;
use crate::screens::OutputId;
use crate::server::{Server, add_object, event, server_of};
use crate::shell::Shell;
use crate::xdg;
use std::ffi::CStr;
use std::ptr;

/// `xdg_wm_base` errors.
const INVALID_POPUP_PARENT: u32 = 3;
const INVALID_POSITIONER: u32 = 5;

/// the `xdg_popup` role.
pub struct Popup {
    /// the `xdg_popup` id.
    pub id: u32,
    /// a window or another popup; null if dead.
    pub parent: *mut Surface,
    rules: Positioner,
    /// x, y, w, h relative to the parent's window geometry.
    pub place: [i32; 4],
    /// Son yollanan yer.
    sent: [i32; 4],
    /// Onay bekleyen yerler, configure serisiyle.
    offered: Vec<(u32, [i32; 4])>,
    /// acknowledged, waiting for the commit.
    acked: Option<[i32; 4]>,
    /// the screen it was placed on.
    output: Option<OutputId>,
    /// asks for the keyboard; closes when clicked outside.
    grabbed: bool,
}

impl Popup {
    pub(crate) fn ack(&mut self, serial: u32) {
        if let Some(at) = self.offered.iter().position(|o| o.0 == serial) {
            self.acked = Some(self.offered[at].1);
            self.offered.drain(..=at);
        }
    }

    pub(crate) fn commit(&mut self) {
        if let Some(place) = self.acked.take() {
            self.place = place;
        }
    }

    pub(crate) fn reset(&mut self) {
        self.offered.clear();
        self.acked = None;
    }
}

/// gives a parent to a popup that has none.
pub(crate) unsafe fn adopt(c: *mut Client, popup: u32, parent: *mut Surface) {
    let s = unsafe { xdg::surface_of_role(c, popup) };
    if let Some(p) = of(s).filter(|p| p.parent.is_null()) {
        p.parent = parent;
    }
}

/// still no parent at its first commit?
pub(crate) fn is_orphan(s: *mut Surface) -> bool {
    of(s).is_some_and(|p| p.parent.is_null() && p.sent == [0; 4])
}

/// returns the surface's popup role, if it has one.
pub(crate) fn of<'a>(s: *mut Surface) -> Option<&'a mut Popup> {
    unsafe { xdg::popup_of(s) }
}

/// the window the popup chain stands on. `None` if the chain is broken.
pub(crate) fn window_of(mut s: *mut Surface) -> Option<*mut Surface> {
    while let Some(p) = of(s) {
        s = p.parent;
        if s.is_null() {
            return None;
        }
    }
    Some(s).filter(|s| !s.is_null())
}

/// the popup's place relative to the window it stands on, in window geometry.
pub(crate) fn offset_of(mut s: *mut Surface) -> (f64, f64) {
    let (mut x, mut y) = (0.0, 0.0);
    while let Some(p) = of(s) {
        (x, y) = (x + p.place[0] as f64, y + p.place[1] as f64);
        s = p.parent;
        if s.is_null() {
            break;
        }
    }
    (x, y)
}

/// place by the rules. `parent_at`: the parent's geometry's place on screen.
fn solve(rules: &Positioner, parent_at: (f64, f64), (w, h): (f64, f64)) -> [i32; 4] {
    let (x, y) = (parent_at.0.round() as i32, parent_at.1.round() as i32);
    let bounds = Rect {
        x1: -x,
        y1: -y,
        x2: w as i32 - x,
        y2: h as i32 - y,
    };
    let mut out = [0; 4];
    unsafe { zp_popup_place(rules, &bounds, &mut out) };
    out
}

/// computes and reports the popup's place. closes it if it doesn't stand on a window on screen.
/// `force`: sent even if the place stays the same.
pub(crate) fn configure(server: &mut Server, s: *mut Surface, token: Option<u32>, force: bool) {
    let Some(p) = of(s) else { return };
    // if its window was shown this turn, the layout doesn't know it yet.
    if let Some(w) = window_of(p.parent).filter(|&w| unsafe { (*w).mapped } != 0) {
        server.with_shell(|shell, server| shell.adopt(server, w));
    }
    let at = window_of(p.parent).and_then(|w| {
        let shell = server.shell.as_ref()?;
        let ((x, y), output) = shell.target_of(w)?;
        let (dx, dy) = offset_of(p.parent);
        Some(((x + dx, y + dy), output))
    });
    let Some((at, output)) = at else {
        return dismiss(server, s);
    };
    let place = solve(&p.rules, at, output);
    if !force && place == p.sent {
        return;
    }
    p.sent = place;
    p.output = server.shell.as_ref().and_then(|sh| sh.output_of(s));
    unsafe {
        let c = (*s).client;
        if let Some(token) = token {
            event(c, p.id, ev::xdg_popup::REPOSITIONED, &[token.into()]);
        }
        event(c, p.id, ev::xdg_popup::CONFIGURE, &place.map(Arg::from));
        let serial = xdg::send_serial(s);
        p.offered.push((serial, place));
    }
}

/// its window moved to another screen, or its screen is gone.
pub(crate) fn changed_output(shell: &Shell, s: *mut Surface) -> bool {
    let placed = of(s).and_then(|p| p.output);
    placed.is_some() && placed != shell.output_of(s)
}

/// the parent's place may have changed.
pub(crate) fn reconstrain(server: &mut Server, s: *mut Surface) {
    if of(s).is_some_and(|p| p.rules.reactive != 0 && p.sent != [0; 4]) {
        configure(server, s, None, false);
    }
}

/// closes the popup and the ones standing on it, from the top one down. they vanish at once.
pub(crate) fn dismiss(server: &mut Server, s: *mut Surface) {
    for child in children(server, s).into_iter().rev() {
        dismiss(server, child);
    }
    let known = server
        .with_shell(|shell, _| shell.drop_popup(s))
        .unwrap_or(true);
    if let (Some(p), true) = (of(s), known) {
        unsafe { event((*s).client, p.id, ev::xdg_popup::POPUP_DONE, &[]) };
        server.core.dirty = 1;
    }
}

fn grabs(server: &Server) -> impl DoubleEndedIterator<Item = *mut Surface> {
    let all = server.shell.as_ref().map_or(&[][..], |shell| &shell.popups);
    all.iter()
        .copied()
        .filter(|&s| of(s).is_some_and(|p| p.grabbed))
}

/// the popup that must take the keyboard: the top visible one among the grabbing ones.
pub(crate) fn top_grab(server: &Server) -> Option<*mut Surface> {
    grabs(server).rfind(|&s| unsafe { (*s).mapped } != 0)
}

/// the owner of the grab chain and the window it stands on.
pub(crate) fn grab_owner(server: &Server) -> Option<(*mut Client, Option<*mut Surface>)> {
    let first = grabs(server).next()?;
    Some((unsafe { (*first).client }, window_of(first)))
}

/// closes the grab chain, starting from the top one.
pub(crate) fn dismiss_grabs(server: &mut Server) {
    let chain: Vec<_> = grabs(server).collect();
    for s in chain.into_iter().rev() {
        dismiss(server, s); // no effect if already closed
    }
}

/// `xdg_popup.grab`
pub(crate) unsafe extern "C" fn grab(c: *mut Client, id: u32, args: *const Arg) -> i32 {
    const INVALID_GRAB: u32 = 0;
    unsafe {
        let serial = (*args.add(1)).v as u32;
        let s = xdg::surface_of_role(c, id);
        let Some(p) = of(s) else { return 0 };
        if (*s).mapped != 0 {
            return error(c, id, INVALID_GRAB, c"popup is already mapped");
        }
        let parent = of(p.parent);
        if parent.as_ref().is_some_and(|parent| !parent.grabbed) {
            return error(c, id, INVALID_GRAB, c"parent popup has no grab");
        }
        let server = server_of(c);
        let chained = parent.is_some() && grabs(server).any(|g| g == p.parent);
        let fresh = parent.is_none()
            && server
                .seat
                .as_ref()
                .is_some_and(|seat| seat.acted_with(c, serial));
        if fresh {
            dismiss_grabs(server);
        }
        if chained || fresh {
            p.grabbed = true;
        } else {
            dismiss(server, s);
        }
    }
    0
}

/// popups standing directly on this surface, in opening order.
fn children(server: &Server, s: *mut Surface) -> Vec<*mut Surface> {
    let all = server.shell.as_ref().map_or(&[][..], |shell| &shell.popups);
    let mine = |&&p: &&*mut Surface| p != s && of(p).is_some_and(|p| p.parent == s);
    all.iter().filter(mine).copied().collect()
}

/// the surface is dying or dropping its role: popups standing on it close.
pub(crate) fn forget(server: &mut Server, s: *mut Surface) {
    for child in children(server, s).into_iter().rev() {
        dismiss(server, child);
    }
    // popups already closed but whose object lives must not look at it any more.
    for &p in server.surfaces() {
        if let Some(p) = of(p)
            && p.parent == s
        {
            p.parent = ptr::null_mut();
        }
    }
    server.with_shell(|shell, _| shell.drop_popup(s));
}

unsafe fn error(c: *mut Client, id: u32, code: u32, msg: &CStr) -> i32 {
    unsafe { zp_post_error(c, id, code, msg.as_ptr()) }
}

pub(crate) unsafe extern "C" fn create_positioner(c: *mut Client, id: u32, a: *const Arg) -> i32 {
    unsafe {
        let version = (*zp_object_get(c, id)).version;
        let data = Box::into_raw(Box::<Positioner>::default()) as u64;
        match add_object(c, (*a).v as u32, &XDG_POSITIONER, version, data) {
            Ok(()) => 0,
            Err(e) => {
                free_positioner(data);
                e
            }
        }
    }
}

pub(crate) unsafe fn free_positioner(data: u64) {
    drop(unsafe { Box::from_raw(data as *mut Positioner) });
}

unsafe fn rules<'a>(c: *mut Client, id: u32) -> &'a mut Positioner {
    unsafe { &mut *((*zp_object_get(c, id)).data as *mut Positioner) }
}

pub(crate) unsafe extern "C" fn positioner_destroy(c: *mut Client, id: u32, _: *const Arg) -> i32 {
    unsafe { free_positioner((*zp_object_get(c, id)).data) };
    0
}

unsafe fn ints<const N: usize>(args: *const Arg) -> [i32; N] {
    std::array::from_fn(|i| unsafe { (*args.add(i)).v as i32 })
}

unsafe fn invalid_input(c: *mut Client, id: u32) -> i32 {
    const INVALID_INPUT: u32 = 0;
    unsafe { error(c, id, INVALID_INPUT, c"invalid positioner value") }
}

pub(crate) unsafe extern "C" fn set_size(c: *mut Client, id: u32, args: *const Arg) -> i32 {
    unsafe {
        let v = ints::<2>(args);
        if v[0] <= 0 || v[1] <= 0 {
            return invalid_input(c, id);
        }
        rules(c, id).size = v;
    }
    0
}

pub(crate) unsafe extern "C" fn set_anchor_rect(c: *mut Client, id: u32, args: *const Arg) -> i32 {
    unsafe {
        let v = ints::<4>(args);
        if v[2] < 0 || v[3] < 0 {
            return invalid_input(c, id);
        }
        let r = rules(c, id);
        (r.anchor_rect, r.has_rect) = (v, 1);
    }
    0
}

unsafe fn set_direction(
    c: *mut Client,
    id: u32,
    args: *const Arg,
    field: fn(&mut Positioner) -> &mut u32,
) -> i32 {
    const LAST: u32 = 8; // bottom right
    unsafe {
        let v = (*args).v as u32;
        if v > LAST {
            return invalid_input(c, id);
        }
        *field(rules(c, id)) = v;
    }
    0
}

pub(crate) unsafe extern "C" fn set_anchor(c: *mut Client, id: u32, args: *const Arg) -> i32 {
    unsafe { set_direction(c, id, args, |r| &mut r.anchor) }
}

pub(crate) unsafe extern "C" fn set_gravity(c: *mut Client, id: u32, args: *const Arg) -> i32 {
    unsafe { set_direction(c, id, args, |r| &mut r.gravity) }
}

pub(crate) unsafe extern "C" fn set_adjustment(c: *mut Client, id: u32, args: *const Arg) -> i32 {
    unsafe { rules(c, id).adjust = (*args).v as u32 };
    0
}

pub(crate) unsafe extern "C" fn set_offset(c: *mut Client, id: u32, args: *const Arg) -> i32 {
    unsafe { rules(c, id).offset = ints(args) };
    0
}

pub(crate) unsafe extern "C" fn set_reactive(c: *mut Client, id: u32, _: *const Arg) -> i32 {
    unsafe { rules(c, id).reactive = 1 };
    0
}

/// a copy of the rules; `None` if missing.
unsafe fn complete(arg: &Arg) -> Option<Positioner> {
    let r = unsafe { *(arg.len as *const Positioner) };
    (r.size[0] > 0 && r.has_rect != 0).then_some(r)
}

/// `xdg_surface.get_popup`
pub(crate) unsafe extern "C" fn get(c: *mut Client, id: u32, args: *const Arg) -> i32 {
    unsafe {
        let args = &*args.cast::<[Arg; 3]>();
        let new_id = args[0].v as u32;
        let base = xdg::wm_base(c);
        // a null parent may be given later by the layer surface; it is searched for at the first commit.
        let parent = xdg::surface_of_object(&args[1]).unwrap_or(ptr::null_mut());
        if parent.is_null() && args[1].v != 0 {
            return error(c, base, INVALID_POPUP_PARENT, c"popup parent has no role");
        }
        let Some(rules) = complete(&args[2]) else {
            return error(c, base, INVALID_POSITIONER, c"positioner is incomplete");
        };
        let popup = Popup {
            id: new_id,
            parent,
            rules,
            place: [0; 4],
            sent: [0; 4],
            offered: Vec::new(),
            acked: None,
            output: None,
            grabbed: false,
        };
        let s = match xdg::add_popup(c, id, new_id, popup) {
            Ok(s) => s,
            Err(e) => return e,
        };
        let depth = std::iter::successors(Some(s), |&s| {
            of(s).map(|p| p.parent).filter(|p| !p.is_null())
        });
        const MAX_DEPTH: usize = 32;
        if depth.take(MAX_DEPTH + 2).count() > MAX_DEPTH + 1 {
            return error(
                c,
                base,
                INVALID_POPUP_PARENT,
                c"popups are nested too deeply",
            );
        }
        server_of(c).with_shell(|shell, _| shell.popups.push(s));
    }
    0
}

pub(crate) unsafe extern "C" fn reposition(c: *mut Client, id: u32, args: *const Arg) -> i32 {
    unsafe {
        let args = &*args.cast::<[Arg; 2]>();
        let Some(rules) = complete(&args[0]) else {
            let base = xdg::wm_base(c);
            return error(c, base, INVALID_POSITIONER, c"positioner is incomplete");
        };
        let s = xdg::surface_of_role(c, id);
        if let Some(p) = of(s) {
            p.rules = rules;
            let server = server_of(c);
            let open = server.shell.as_ref();
            // if the bar hasn't claimed it yet, the new rules apply at the first commit.
            if !is_orphan(s) && open.is_some_and(|shell| shell.popups.contains(&s)) {
                configure(server, s, Some(args[1].v as u32), true);
            }
        }
    }
    0
}
