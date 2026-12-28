//! `wl_shm`: pools, buffers, and `SIGBUS` protection against files that shrink.

use crate::abi::*;
use crate::asm::*;
use crate::proto::*;
use crate::server::{Trash, add_object, event, server_of};
use crate::vk::import::Imported;
use std::ffi::{c_int, c_void};
use std::mem::MaybeUninit;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::ptr;
use std::rc::Rc;
use std::sync::Once;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};

const INVALID_FORMAT: u32 = 0;
const INVALID_STRIDE: u32 = 1;
const INVALID_FD: u32 = 2;

/// `wl_shm.format` values.
pub const ARGB8888: u32 = 0;
pub const XRGB8888: u32 = 1;

/// a mapping of the pool file. when the pool grows a new one is made; the old one lives until the last
/// buffer is released.
pub struct Mapping {
    base: *const u8,
    len: usize,
    /// the client allows writing: a screen capture may be put here.
    writable: bool,
}

impl Mapping {
    fn new(fd: &OwnedFd, len: usize) -> Option<Rc<Mapping>> {
        let fd = fd.as_raw_fd();
        let map = |prot| unsafe {
            let base = libc::mmap(ptr::null_mut(), len, prot, libc::MAP_SHARED, fd, 0);
            (base != libc::MAP_FAILED).then_some(base)
        };
        let both = map(libc::PROT_READ | libc::PROT_WRITE);
        let base = both.or_else(|| map(libc::PROT_READ))?;
        Some(Rc::new(Mapping {
            base: base.cast(),
            len,
            writable: both.is_some(),
        }))
    }
}

impl Drop for Mapping {
    fn drop(&mut self) {
        unsafe { libc::munmap(self.base as *mut c_void, self.len) };
    }
}

struct Pool {
    fd: OwnedFd,
    map: Rc<Mapping>,
}

/// it was found that the file shrank during a read.
#[derive(Debug, PartialEq)]
pub struct ShmFault;

// the kernel is single-threaded, so only one read is guarded at a time.
static GUARD_BASE: AtomicUsize = AtomicUsize::new(0);
static GUARD_LEN: AtomicUsize = AtomicUsize::new(0);
static FAULTED: AtomicBool = AtomicBool::new(false);

extern "C" fn on_sigbus(_: c_int, info: *mut libc::siginfo_t, _: *mut c_void) {
    unsafe {
        let base = GUARD_BASE.load(Relaxed);
        let len = GUARD_LEN.load(Relaxed);
        if ((*info).si_addr() as usize).wrapping_sub(base) < len {
            // put zero pages in place of the mapping; reads or writes continue where they were.
            let prot = libc::PROT_READ | libc::PROT_WRITE;
            let flags = libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_FIXED;
            if libc::mmap(base as *mut c_void, len, prot, flags, -1, 0) != libc::MAP_FAILED {
                FAULTED.store(true, Relaxed);
                return;
            }
        }
        // not our read: let it fall again with the default behavior.
        libc::signal(libc::SIGBUS, libc::SIG_DFL);
    }
}

/// it is safe to read `b`'s memory in `f`; if the file shrank, an error is returned.
pub fn read_guarded(b: &Buffer, f: impl FnOnce()) -> Result<(), ShmFault> {
    static INSTALL: Once = Once::new();
    INSTALL.call_once(|| unsafe {
        let mut sa: libc::sigaction = MaybeUninit::zeroed().assume_init();
        let handler: extern "C" fn(c_int, *mut libc::siginfo_t, *mut c_void) = on_sigbus;
        sa.sa_sigaction = handler as usize;
        sa.sa_flags = libc::SA_SIGINFO | libc::SA_NODEFER;
        libc::sigaction(libc::SIGBUS, &sa, ptr::null_mut());
    });
    let map = unsafe { &*b.map.cast::<Mapping>() };
    FAULTED.store(false, Relaxed);
    GUARD_BASE.store(map.base as usize, Relaxed);
    GUARD_LEN.store(map.len, Relaxed);
    f();
    GUARD_LEN.store(0, Relaxed);
    if FAULTED.load(Relaxed) {
        Err(ShmFault)
    } else {
        Ok(())
    }
}

pub(crate) fn is_writable(b: &Buffer) -> bool {
    unsafe { b.map.cast::<Mapping>().as_ref() }.is_some_and(|m| m.writable)
}

/// `f` writes to `b`'s memory; if the file shrank, an error is returned. it must be writable.
pub(crate) fn write_guarded(b: &Buffer, f: impl FnOnce(*mut u8)) -> Result<(), ShmFault> {
    debug_assert!(is_writable(b));
    read_guarded(b, || f(b.data.cast_mut()))
}

/// if `read_guarded` fails, drops the buffer's owner.
pub fn report_fault(b: &Buffer) {
    let msg = c"shm file was truncated".as_ptr();
    unsafe { zp_post_error(b.client, b.id.max(1), INVALID_FD, msg) };
}

pub(crate) unsafe fn bind(c: *mut Client, id: u32) {
    for format in [ARGB8888, XRGB8888] {
        unsafe { event(c, id, ev::wl_shm::FORMAT, &[format.into()]) };
    }
}

pub(crate) unsafe extern "C" fn create_pool(c: *mut Client, id: u32, args: *const Arg) -> i32 {
    unsafe {
        let args = &*args.cast::<[Arg; 3]>();
        let fd = OwnedFd::from_raw_fd(args[1].v as i32);
        let size = args[2].v as i32;
        if size <= 0 {
            return zp_post_error(c, id, INVALID_STRIDE, c"invalid pool size".as_ptr());
        }
        let Some(map) = Mapping::new(&fd, size as usize) else {
            return zp_post_error(c, id, INVALID_FD, c"cannot map pool".as_ptr());
        };
        let pool = Box::into_raw(Box::new(Pool { fd, map }));
        if let Err(e) = add_object(c, args[0].v as u32, &WL_SHM_POOL, 1, pool as u64) {
            free_pool(pool as u64);
            return e;
        }
    }
    0
}

pub(crate) unsafe fn free_pool(data: u64) {
    drop(unsafe { Box::from_raw(data as *mut Pool) });
}

unsafe fn pool_of<'a>(c: *mut Client, id: u32) -> &'a mut Pool {
    unsafe { &mut *((*zp_object_get(c, id)).data as *mut Pool) }
}

pub(crate) unsafe extern "C" fn pool_destroy(c: *mut Client, id: u32, _: *const Arg) -> i32 {
    unsafe { free_pool((*zp_object_get(c, id)).data) };
    0
}

pub(crate) unsafe extern "C" fn pool_resize(c: *mut Client, id: u32, args: *const Arg) -> i32 {
    unsafe {
        let pool = pool_of(c, id);
        let size = (*args).v as i32;
        if size < 0 || (size as usize) < pool.map.len {
            return zp_post_error(c, id, INVALID_FD, c"a pool cannot shrink".as_ptr());
        }
        match Mapping::new(&pool.fd, size as usize) {
            Some(map) => pool.map = map,
            None => return zp_post_error(c, id, INVALID_FD, c"cannot map pool".as_ptr()),
        }
    }
    0
}

pub(crate) unsafe extern "C" fn create_buffer(c: *mut Client, id: u32, args: *const Arg) -> i32 {
    unsafe {
        let args = &*args.cast::<[Arg; 6]>();
        let [offset, width, height, stride] = [1, 2, 3, 4].map(|i| args[i].v as i32);
        let format = args[5].v as u32;
        let pool = pool_of(c, id);
        if format != ARGB8888 && format != XRGB8888 {
            return zp_post_error(c, id, INVALID_FORMAT, c"unsupported format".as_ptr());
        }
        let end = offset as i64 + stride as i64 * height as i64;
        let fits = offset >= 0
            && width > 0
            && height > 0
            && stride as i64 >= width as i64 * 4
            && end <= pool.map.len as i64;
        if !fits {
            return zp_post_error(c, id, INVALID_STRIDE, c"buffer outside pool".as_ptr());
        }
        let new_id = args[0].v as u32;
        let buffer = Box::into_raw(Box::new(Buffer {
            data: pool.map.base.add(offset as usize),
            map: Rc::into_raw(pool.map.clone()).cast(),
            image: ptr::null_mut(),
            client: c,
            id: new_id,
            refs: 1,
            uses: 0,
            width,
            height,
            stride,
            format,
        }));
        if let Err(e) = add_object(c, new_id, &WL_BUFFER, 1, buffer as u64) {
            zp_buffer_unref(buffer);
            return e;
        }
    }
    0
}

/// when the last owner lets go, calls `zp_buffer_unref`.
pub(crate) unsafe extern "C" fn buffer_free(b: *mut Buffer) {
    unsafe {
        let b = Box::from_raw(b);
        if !b.map.is_null() {
            drop(Rc::from_raw(b.map.cast::<Mapping>()));
        }
        if !b.image.is_null() {
            let at = &raw const *b;
            server_of(b.client).imported.retain(|&p| !ptr::eq(p, at));
            // the gpu may still be reading.
            server_of(b.client)
                .trash
                .push(Trash::Imported(Rc::from_raw(b.image.cast::<Imported>())));
        }
    }
}
