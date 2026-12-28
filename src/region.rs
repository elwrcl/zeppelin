//! `wl_region`: a list of adds and subtracts. when given to a surface, its state at that moment is copied.

use crate::abi::*;
use crate::asm::*;
use crate::proto::*;
use crate::server::add_object;
use std::ffi::c_void;
use std::rc::Rc;

/// the most operations in one region. when exceeded, the region simplifies to the box it covers; X11 window
/// shapes arrive line by line, and no error is given because every X11 app is a single client.
const MAX_OPS: usize = 16 * 1024;

#[derive(Clone, Copy, Debug)]
struct Op {
    add: bool,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
}

#[derive(Clone, Debug, Default)]
pub struct Region {
    ops: Vec<Op>,
}

impl Region {
    /// the last operation covering a point decides.
    pub fn contains(&self, x: f64, y: f64) -> bool {
        let covers = |o: &&Op| {
            let (dx, dy) = (x - o.x as f64, y - o.y as f64);
            (0.0..o.w as f64).contains(&dx) && (0.0..o.h as f64).contains(&dy)
        };
        self.ops.iter().rev().find(covers).is_some_and(|o| o.add)
    }

    /// reduces to the single rectangle wrapping what was added.
    fn simplify(&mut self) {
        let mut all = Rect::default();
        for o in self.ops.iter().filter(|o| o.add) {
            let r = Rect {
                x1: o.x,
                y1: o.y,
                x2: o.x.saturating_add(o.w),
                y2: o.y.saturating_add(o.h),
            };
            unsafe { zp_rect_union(&mut all, &all, &r) };
        }
        self.ops.clear();
        self.ops.push(Op {
            add: true,
            x: all.x1,
            y: all.y1,
            w: all.x2.saturating_sub(all.x1),
            h: all.y2.saturating_sub(all.y1),
        });
    }

    /// the covered point closest to (x, y). `None` if the region is empty.
    pub fn nearest(&self, x: f64, y: f64) -> Option<(f64, f64)> {
        if self.contains(x, y) {
            return Some((x, y));
        }
        // the last valid pixel; `contains` counts the right and bottom edges as outside.
        let clamp = |v: f64, at: i32, size: i32| {
            v.clamp(at as f64, (at as f64 + size as f64 - 1.0).max(at as f64))
        };
        let near = |o: &Op| (clamp(x, o.x, o.w), clamp(y, o.y, o.h));
        let distance = |p: &(f64, f64)| (p.0 - x).powi(2) + (p.1 - y).powi(2);
        let added = self.ops.iter().filter(|o| o.add).map(near);
        added
            .filter(|p| self.contains(p.0, p.1))
            .min_by(|a, b| distance(a).total_cmp(&distance(b)))
    }
}

/// puts a new value in `SurfaceState::input`, dropping the old one.
pub(crate) unsafe extern "C" fn assign(slot: *mut *const c_void, new: *const c_void) {
    unsafe {
        if !new.is_null() {
            Rc::increment_strong_count(new.cast::<Region>());
        }
        release(std::mem::replace(&mut *slot, new));
    }
}

pub(crate) unsafe fn release(region: *const c_void) {
    if !region.is_null() {
        unsafe { Rc::decrement_strong_count(region.cast::<Region>()) };
    }
}

pub(crate) unsafe extern "C" fn create(c: *mut Client, _: u32, args: *const Arg) -> i32 {
    unsafe {
        let data = Box::into_raw(Box::<Region>::default()) as u64;
        match add_object(c, (*args).v as u32, &WL_REGION, 1, data) {
            Ok(()) => 0,
            Err(e) => {
                free(data);
                e
            }
        }
    }
}

pub(crate) unsafe fn free(data: u64) {
    drop(unsafe { Box::from_raw(data as *mut Region) });
}

pub(crate) unsafe extern "C" fn destroy(c: *mut Client, id: u32, _: *const Arg) -> i32 {
    unsafe { free((*zp_object_get(c, id)).data) };
    0
}

unsafe fn push(c: *mut Client, id: u32, args: *const Arg, add: bool) -> i32 {
    unsafe {
        let region = &mut *((*zp_object_get(c, id)).data as *mut Region);
        let [x, y, w, h] = [0, 1, 2, 3].map(|i| (*args.add(i)).v as i32);
        if w <= 0 || h <= 0 {
            return 0;
        }
        if region.ops.len() == MAX_OPS {
            region.simplify();
        }
        region.ops.push(Op { add, x, y, w, h });
    }
    0
}

pub(crate) unsafe extern "C" fn add(c: *mut Client, id: u32, args: *const Arg) -> i32 {
    unsafe { push(c, id, args, true) }
}

pub(crate) unsafe extern "C" fn subtract(c: *mut Client, id: u32, args: *const Arg) -> i32 {
    unsafe { push(c, id, args, false) }
}

/// the current copy of the region in the object argument; a null argument is `None`.
pub(crate) unsafe fn snapshot(arg: &Arg) -> Option<Rc<Region>> {
    let region = unsafe { (arg.len as *const Region).as_ref() };
    region.map(|r| Rc::new(r.clone()))
}

/// `wl_surface.set_input_region`
pub(crate) unsafe extern "C" fn set_input(c: *mut Client, id: u32, args: *const Arg) -> i32 {
    unsafe {
        let s = &mut *((*zp_object_get(c, id)).data as *mut Surface);
        let new = snapshot(&*args).map_or(std::ptr::null(), |r| Rc::into_raw(r).cast());
        release(std::mem::replace(&mut s.pending.input, new));
    }
    0
}
