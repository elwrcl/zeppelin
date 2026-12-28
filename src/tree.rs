//! subsurfaces: a window together with the surfaces below and above it is one piece.

use crate::abi::*;
use crate::asm::*;
use crate::content;
use crate::proto::*;
use crate::server::{add_object, server_of};
use crate::surface;
use std::ffi::CStr;
use std::ptr;

/// most surfaces in a chain.
const MAX_DEPTH: usize = 32;
/// most surfaces in a tree.
const MAX_NODES: usize = 256;

/// `Surface::links`: the surface's place in the tree. absent on a surface never added to a tree.
pub struct Links {
    /// `wl_subsurface` id; 0 if not a subsurface.
    id: u32,
    parent: *mut Surface,
    /// the mode the client asked for. the valid one is `Surface::sync`.
    own_sync: bool,
    /// position relative to the parent; `next_*` waits for the parent's commit.
    pos: (i32, i32),
    next_pos: (i32, i32),
    /// children bottom to top, with the surface itself among them. empty means no children.
    stack: Vec<*mut Surface>,
    next_stack: Vec<*mut Surface>,
}

fn links<'a>(s: *mut Surface) -> Option<&'a mut Links> {
    unsafe { (*s).links.cast::<Links>().as_mut() }
}

fn links_or_new<'a>(s: *mut Surface) -> &'a mut Links {
    unsafe {
        if (*s).links.is_null() {
            let new = Links {
                id: 0,
                parent: ptr::null_mut(),
                own_sync: true,
                pos: (0, 0),
                next_pos: (0, 0),
                stack: Vec::new(),
                next_stack: Vec::new(),
            };
            (*s).links = Box::into_raw(Box::new(new)).cast();
        }
        &mut *(*s).links.cast::<Links>()
    }
}

fn parent_of(s: *mut Surface) -> Option<*mut Surface> {
    links(s).map(|l| l.parent).filter(|p| !p.is_null())
}

/// the surface was given the subsurface role once.
pub fn is_subsurface(s: &Surface) -> bool {
    unsafe { s.links.cast::<Links>().as_ref() }.is_some_and(|l| l.id != 0)
}

/// the top of the tree: a window, a popup, or just a surface.
pub fn root_of(mut s: *mut Surface) -> *mut Surface {
    while let Some(p) = parent_of(s) {
        s = p;
    }
    s
}

/// the surface's place relative to the root. `None` on a subsurface whose link is broken.
pub fn offset_of(mut s: *mut Surface) -> Option<(f64, f64)> {
    let (mut x, mut y) = (0.0, 0.0);
    while let Some(l) = links(s).filter(|l| l.id != 0) {
        if l.parent.is_null() {
            return None;
        }
        (x, y) = (x + l.pos.0 as f64, y + l.pos.1 as f64);
        s = l.parent;
    }
    Some((x, y))
}

/// the tree's visible surfaces, bottom to top, with their places relative to the root. depth is
/// limited by `MAX_DEPTH`.
pub fn walk(root: *mut Surface, f: &mut dyn FnMut(*mut Surface, f64, f64)) {
    fn go(s: *mut Surface, (x, y): (f64, f64), f: &mut dyn FnMut(*mut Surface, f64, f64)) {
        let children = links(s).filter(|l| !l.stack.is_empty());
        let Some(l) = children else {
            return f(s, x, y);
        };
        for &n in &l.stack {
            if n == s {
                f(s, x, y);
            } else if unsafe { (*n).mapped } != 0 {
                let (dx, dy) = links(n).map_or((0, 0), |l| l.pos);
                go(n, (x + dx as f64, y + dy as f64), f);
            }
        }
    }
    go(root, (0.0, 0.0), f);
}

pub fn nodes(root: *mut Surface) -> Vec<(*mut Surface, f64, f64)> {
    let mut out = Vec::with_capacity(1);
    walk(root, &mut |s, x, y| out.push((s, x, y)));
    out
}

/// the topmost surface in the tree at (x, y) and its position inside; coordinates are relative to the root. `whole`:
/// the root's size isn't checked; a client that hasn't enlarged its window yet gets input over its whole tile.
pub fn hit(root: *mut Surface, x: f64, y: f64, whole: bool) -> Option<(*mut Surface, f64, f64)> {
    nodes(root).into_iter().rev().find_map(|(s, dx, dy)| {
        let (x, y) = (x - dx, y - dy);
        let surface = unsafe { &*s };
        let inside = (whole && s == root)
            || content::of(surface).is_some_and(|c| {
                let (w, h) = c.size();
                (0.0..w).contains(&x) && (0.0..h).contains(&y)
            });
        let accepts = || surface.current.input().is_none_or(|r| r.contains(x, y));
        (inside && accepts()).then_some((s, x, y))
    })
}

/// makes the pending state in the cache current.
unsafe fn flush(s: *mut Surface) {
    unsafe {
        if (*s).has_cached != 0 {
            (*s).has_cached = 0;
            zp_surface_apply(s, &raw mut (*s).cached);
        }
    }
}

/// the surface's state became current: its children's places, order and pending states also apply.
pub(crate) unsafe extern "C" fn applied(s: *mut Surface) {
    let Some(l) = links(s) else { return };
    if l.stack != l.next_stack {
        l.stack.clone_from(&l.next_stack);
    }
    for n in l.stack.clone() {
        if n != s {
            if let Some(child) = links(n) {
                child.pos = child.next_pos;
            }
            unsafe { flush(n) };
        }
    }
}

/// concurrency is inherited from ancestors. a pending state of a freed one is applied at once.
unsafe fn update_sync(s: *mut Surface) {
    unsafe {
        let above = parent_of(s);
        let own = links(s).is_some_and(|l| l.own_sync);
        let sync = above.is_some_and(|p| own || (*p).sync != 0) as u32;
        (*s).sync = sync;
        if sync == 0 {
            flush(s);
        }
        for n in links(s).map(|l| l.next_stack.clone()).unwrap_or_default() {
            if n != s {
                update_sync(n);
            }
        }
    }
}

/// detaches from its parent; the surface leaves the screen at once.
unsafe fn unlink(s: *mut Surface) {
    unsafe {
        if let Some(p) = parent_of(s).and_then(links) {
            p.stack.retain(|&n| n != s);
            p.next_stack.retain(|&n| n != s);
        }
        if let Some(l) = links(s) {
            l.parent = ptr::null_mut();
        }
        update_sync(s);
        server_of((*s).client).core.dirty = 1;
    }
}

/// the surface is dying.
pub(crate) unsafe fn surface_gone(s: *mut Surface) {
    unsafe {
        if (*s).links.is_null() {
            return;
        }
        unlink(s);
        let l = *Box::from_raw((*s).links.cast::<Links>());
        (*s).links = ptr::null_mut();
        for n in l.next_stack {
            if n != s {
                if let Some(child) = links(n) {
                    child.parent = ptr::null_mut();
                }
                update_sync(n);
            }
        }
        if l.id != 0
            && let Some(object) = zp_object_get((*s).client, l.id).as_mut()
        {
            object.data = 0;
        }
    }
}

/// (number of surfaces, depth); including children not yet current.
fn measure(s: *mut Surface) -> (usize, usize) {
    let (mut count, mut depth) = (1, 0);
    for &n in links(s).map_or(&[][..], |l| &l.next_stack) {
        if n != s {
            let (c, d) = measure(n);
            (count, depth) = (count + c, depth.max(d));
        }
    }
    (count, depth + 1)
}

unsafe fn error(c: *mut Client, id: u32, code: u32, msg: &CStr) -> i32 {
    unsafe { zp_post_error(c, id, code, msg.as_ptr()) }
}

pub(crate) unsafe extern "C" fn get_subsurface(c: *mut Client, id: u32, args: *const Arg) -> i32 {
    const BAD_SURFACE: u32 = 0;
    const BAD_PARENT: u32 = 1;
    unsafe {
        let args = &*args.cast::<[Arg; 3]>();
        let new_id = args[0].v as u32;
        let (s, parent) = (args[1].len as *mut Surface, args[2].len as *mut Surface);
        if surface::has_role(&*s) {
            return error(c, id, BAD_SURFACE, c"surface already has a role");
        }
        if root_of(parent) == s {
            return error(c, id, BAD_PARENT, c"surface would be its own ancestor");
        }
        let above = std::iter::successors(Some(parent), |&p| parent_of(p)).count();
        let ((n, depth), (total, _)) = (measure(s), measure(root_of(parent)));
        if above + depth > MAX_DEPTH || total + n > MAX_NODES {
            return error(c, id, BAD_PARENT, c"surface tree is too large");
        }
        if let Err(e) = add_object(c, new_id, &WL_SUBSURFACE, 1, s as u64) {
            return e;
        }
        let l = links_or_new(s);
        (l.id, l.parent, l.own_sync) = (new_id, parent, true);
        (l.pos, l.next_pos) = ((0, 0), (0, 0));
        let p = links_or_new(parent);
        if p.next_stack.is_empty() {
            p.next_stack.push(parent);
            p.stack.push(parent);
        }
        p.next_stack.push(s);
        update_sync(s);
    }
    0
}

/// the `wl_subsurface`'s surface; `None` if it died.
unsafe fn surface_of(c: *mut Client, id: u32) -> Option<*mut Surface> {
    let s = unsafe { (*zp_object_get(c, id)).data } as *mut Surface;
    (!s.is_null()).then_some(s)
}

pub(crate) unsafe extern "C" fn destroy(c: *mut Client, id: u32, _: *const Arg) -> i32 {
    unsafe {
        if let Some(s) = surface_of(c, id) {
            unlink(s);
            links_or_new(s).id = 0;
        }
    }
    0
}

pub(crate) unsafe extern "C" fn set_position(c: *mut Client, id: u32, args: *const Arg) -> i32 {
    unsafe {
        if let Some(l) = surface_of(c, id).and_then(links) {
            l.next_pos = ((*args).v as i32, (*args.add(1)).v as i32);
        }
    }
    0
}

unsafe fn place(c: *mut Client, id: u32, args: *const Arg, above: usize) -> i32 {
    const BAD_SURFACE: u32 = 0;
    unsafe {
        let Some(s) = surface_of(c, id) else { return 0 };
        let Some(p) = parent_of(s).and_then(links) else {
            return 0;
        };
        let sibling = (*args).len as *mut Surface;
        if sibling == s || !p.next_stack.contains(&sibling) {
            return error(c, id, BAD_SURFACE, c"not a sibling or the parent");
        }
        p.next_stack.retain(|&n| n != s);
        let at = p.next_stack.iter().position(|&n| n == sibling);
        p.next_stack.insert(at.unwrap_or(0) + above, s);
    }
    0
}

pub(crate) unsafe extern "C" fn place_above(c: *mut Client, id: u32, args: *const Arg) -> i32 {
    unsafe { place(c, id, args, 1) }
}

pub(crate) unsafe extern "C" fn place_below(c: *mut Client, id: u32, args: *const Arg) -> i32 {
    unsafe { place(c, id, args, 0) }
}

unsafe fn set_mode(c: *mut Client, id: u32, sync: bool) -> i32 {
    unsafe {
        if let Some(s) = surface_of(c, id) {
            links_or_new(s).own_sync = sync;
            update_sync(s);
        }
    }
    0
}

pub(crate) unsafe extern "C" fn set_sync(c: *mut Client, id: u32, _: *const Arg) -> i32 {
    unsafe { set_mode(c, id, true) }
}

pub(crate) unsafe extern "C" fn set_desync(c: *mut Client, id: u32, _: *const Arg) -> i32 {
    unsafe { set_mode(c, id, false) }
}
