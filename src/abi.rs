//! structures shared by assembly and rust.

use crate::asm::zp_object_add;
use crate::proto::WL_DISPLAY;
use crate::region::Region;
use std::ffi::{c_char, c_void};
use std::{io, ptr};

/// half-open rectangle: empty when `x1 >= x2` or `y1 >= y2`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Rect {
    pub x1: i32,
    pub y1: i32,
    pub x2: i32,
    pub y2: i32,
}

/// request handler. 0: ok, -1: the client is dropped.
pub type Handler = unsafe extern "C" fn(client: *mut Client, id: u32, args: *const Arg) -> i32;

/// a resolved argument. `len` is filled only for strings (including NUL) and arrays.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Arg {
    pub v: u64,
    pub len: u64,
}

/// definition of a request.
#[repr(C)]
pub struct MsgDesc {
    pub handler: Option<Handler>,
    /// NUL-terminated signature: `i u f s S a h o O n`; `S` and `O` may be null.
    pub sig: *const u8,
    /// interface per argument; null if unknown.
    pub types: *const *const IfaceDesc,
    pub since: u32,
    pub destructor: u32,
}

#[repr(C)]
pub struct IfaceDesc {
    pub name: *const c_char,
    pub requests: *const MsgDesc,
    pub version: u32,
    pub n_requests: u32,
}

// generated at build time only: these tables never change.
unsafe impl Sync for MsgDesc {}
unsafe impl Sync for IfaceDesc {}

/// `epoll` event source. the owning struct's first field; the `epoll` data holds its address.
#[repr(C)]
pub struct Source {
    pub handler: unsafe extern "C" fn(source: *mut Source, events: u32),
}

/// compositor core state.
#[repr(C)]
pub struct Core {
    pub hooks: Hooks,
    /// owner of the `render` hook.
    pub user: *mut c_void,
    /// connected clients, chained through `Client::next`.
    pub clients: *mut Client,
    pub epfd: i32,
    /// non-zero: the loop ends at the end of the turn.
    pub quit: u32,
    /// non-zero: something to draw; `render` clears it.
    pub dirty: u32,
    /// non-zero: dead clients to collect.
    pub dead: u32,
    /// non-zero: the next turn doesn't wait for events. separate from `dirty`: that one may stay open
    /// until the outer window is ready, and must not wake the loop alone.
    pub again: u32,
}

/// points where the core returns to rust after an event batch.
#[repr(C)]
pub struct Hooks {
    pub render: unsafe extern "C" fn(core: *mut Core),
    pub reap: unsafe extern "C" fn(core: *mut Core),
}

/// a slot in the object table. `iface` null means empty.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Object {
    pub iface: *const IfaceDesc,
    pub data: u64,
    pub version: u32,
    pub flags: u32,
}

pub const MAX_OBJECTS: usize = 65536;
/// size of incoming and outgoing buffers.
pub const BUF_SIZE: usize = 65536;
pub const MAX_FDS_IN: usize = 64;
pub const MAX_FDS_OUT: usize = 28;
/// largest message the protocol allows.
pub const MAX_MSG: usize = 4096;

/// a connected client.
#[repr(C)]
pub struct Client {
    pub source: Source,
    pub objects: *mut Object,
    pub in_buf: *mut u8,
    pub out_buf: *mut u8,
    pub core: *mut Core,
    pub next: *mut Client,
    pub fd: i32,
    /// pid of the connecting process; 0 if unknown.
    pub pid: i32,
    /// 0 alive, 1 dead. dead clients are collected by `reap`.
    pub state: u32,
    pub in_len: u32,
    pub out_len: u32,
    pub fds_in_len: u32,
    pub fds_out_len: u32,
    pub fds_in: [i32; MAX_FDS_IN],
    pub fds_out: [i32; MAX_FDS_OUT],
    pub max_id: u32,
    /// number of server slots used so far.
    pub server_slots: u32,
    /// first protocol error sent to the client.
    pub error_code: u32,
    /// `EPOLLOUT` bekleniyor mu.
    pub pollout: u32,
}

/// shm buffer. counted by its owners: the `wl_buffer` object and the surface states holding it.
#[repr(C)]
pub struct Buffer {
    pub data: *const u8,
    /// `Rc<shm::Mapping>`; the memory stays mapped while the buffer lives. null for dmabuf.
    pub map: *const c_void,
    /// `Rc<Imported>`: the dmabuf's gpu image. null for shm.
    pub image: *mut c_void,
    pub client: *mut Client,
    /// `wl_buffer` id; 0 if the client destroyed it.
    pub id: u32,
    pub refs: u32,
    /// our uses: one per commit and the content made from it. when it reaches zero
    /// `wl_buffer.release` is sent.
    pub uses: u32,
    pub width: i32,
    pub height: i32,
    pub stride: i32,
    pub format: u32,
}

/// frame callback count that can be held while waiting to commit or to be drawn on one surface.
pub const MAX_FRAMES: usize = 16;

#[repr(C)]
pub struct SurfaceState {
    /// in `current`: buffer not yet uploaded to the texture.
    pub buffer: *mut Buffer,
    /// damage in buffer coordinates.
    pub damage: Rect,
    /// damage from `wl_surface.damage`, in surface coordinates.
    pub surface_damage: Rect,
    pub scale: i32,
    pub transform: i32,
    pub attached: u32,
    pub n_frames: u32,
    pub frames: [u32; MAX_FRAMES],
    /// `wp_viewport` source (x, y, w, h), 24.8 fixed point; w -1 means none.
    pub view_src: [i32; 4],
    /// `wp_viewport` destination size; w -1 means none.
    pub view_dst: [i32; 2],
    /// `Rc<Region>`: input region. null: unlimited.
    pub input: *const c_void,
}

impl SurfaceState {
    pub fn input(&self) -> Option<&Region> {
        unsafe { self.input.cast::<Region>().as_ref() }
    }
}

pub const NO_SRC: [i32; 4] = [-1; 4];
pub const NO_DST: [i32; 2] = [-1; 2];

#[repr(C)]
pub struct Surface {
    pub pending: SurfaceState,
    pub current: SurfaceState,
    /// commits of a synchronized subsurface wait here for the parent's commit.
    pub cached: SurfaceState,
    /// `Box<tree::Links>`: its place in the tree; null if none.
    pub links: *mut c_void,
    /// Commit'ler `cached`'e gider.
    pub sync: u32,
    pub has_cached: u32,
    pub client: *mut Client,
    pub role: *mut c_void,
    /// `Box<LayerSurface>`; the owner is the protocol object. null if not a layer.
    pub layer: *mut c_void,
    /// called before a commit is applied; if non-zero the commit is not done.
    pub commit_hook: Option<unsafe extern "C" fn(*mut Surface) -> i32>,
    /// the main window's place inside the surface (x, y, w, h); shadows are left out.
    /// w 0 means the whole surface.
    pub geometry: [i32; 4],
    /// `Box<Content>`: the content shown on screen.
    pub texture: *mut c_void,
    /// `Box<VecDeque<Waiting>>`: frames to show once gpu work finishes; null if none.
    pub waiting: *mut c_void,
    /// gpu time of its frames, see `pacing`.
    pub gpu_ms: f32,
    /// the moment the content last changed.
    pub changed_ns: u64,
    /// frame permission was postponed, see `compose::release_deferred`.
    pub deferred: bool,
    pub id: u32,
    /// connected `wp_viewport` object; 0 if none.
    pub viewport: u32,
    /// number of the screen `wl_surface.enter` was sent for; 0 if none.
    pub output: u32,
    /// the last commit had a filled buffer.
    pub mapped: u32,
    /// size and format of the last buffer.
    pub width: i32,
    pub height: i32,
    pub format: u32,
    pub last_time: u32,
    /// number of commits with a buffer; wraps to zero.
    pub frames: u32,
}

/// most columns in one workspace.
pub const MAX_COLUMNS: usize = 64;

pub const WIDTH_PROPORTION: u32 = 0;
pub const WIDTH_FIXED: u32 = 1;

pub const MODE_NORMAL: u32 = 0;
/// the whole workspace; its own width is remembered.
pub const MODE_MAXIMIZED: u32 = 1;
/// the whole screen, no gaps.
pub const MODE_FULLSCREEN: u32 = 2;

/// a column with one window.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Column {
    /// the tag given by the caller; layout does not interpret it.
    pub window: u64,
    /// a ratio or pixels, depending on `kind`.
    pub value: f64,
    /// width the client allows; 0 is unlimited.
    pub min_w: f64,
    pub max_w: f64,
    pub kind: u32,
    pub mode: u32,
}

/// a workspace of floating columns. positions are logical pixels, all target values;
/// animation sits on top of them.
/// values; animation sits on top of them.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct Workspace {
    pub columns: [Column; MAX_COLUMNS],
    /// view's left edge = the active column's x + `offset`.
    pub offset: f64,
    /// active window: if it was opened from the left, the `offset` from before it opened.
    pub prev_offset: f64,
    /// `offset` from before fullscreen.
    pub restore_offset: f64,
    pub n: u32,
    pub active: u32,
    pub has_prev: u32,
    pub has_restore: u32,
}

/// critically damped spring: reaches the target fast without overshooting. time is in seconds.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Spring {
    pub from: f64,
    pub to: f64,
    /// speed at the `start` moment.
    pub velocity: f64,
    /// √hardness
    pub omega: f64,
    pub start: f64,
}

/// layout measurements.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Area {
    /// area after the edge gaps are removed.
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
    pub gaps: f64,
    /// the whole screen.
    pub out_w: f64,
    pub out_h: f64,
}

/// `xdg_positioner`: the rules for where a popup sits relative to its parent.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct Positioner {
    pub size: [i32; 2],
    /// x, y, w, h; relative to the parent's window geometry.
    pub anchor_rect: [i32; 4],
    pub offset: [i32; 2],
    /// protocol values, 0..=8.
    pub anchor: u32,
    pub gravity: u32,
    /// `xdg_positioner.constraint_adjustment` bitleri.
    pub adjust: u32,
    pub reactive: u32,
    /// `anchor_rect` verildi.
    pub has_rect: u32,
}

/// requests that place a layer surface.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct LayerRules {
    /// 0: fills the space between opposite edges.
    pub size: [i32; 2],
    /// 1 top, 2 bottom, 4 left, 8 right.
    pub anchor: u32,
    /// plus: reserves this much room from the edge. 0: fits the remaining area. minus: the whole screen.
    pub zone: i32,
    /// top, right, bottom, left.
    pub margin: [i32; 4],
}

/// start of the ids the server hands out.
pub const SERVER_IDS: u32 = 0xff00_0000;

/// client ids; server ids come after them.
const TABLE_BYTES: usize = 2 * MAX_OBJECTS * size_of::<Object>();
const MAP_BYTES: usize = TABLE_BYTES + 2 * BUF_SIZE;

/// the process at the other end of the socket.
fn peer_pid(fd: i32) -> i32 {
    unsafe {
        let mut cred: libc::ucred = std::mem::zeroed();
        let mut len = size_of::<libc::ucred>() as u32;
        let (level, name) = (libc::SOL_SOCKET, libc::SO_PEERCRED);
        libc::getsockopt(fd, level, name, (&raw mut cred).cast(), &mut len);
        cred.pid
    }
}

impl Client {
    /// owns `fd`. the table and buffers share one mapping; pages nobody touches use no memory.
    pub fn new(
        fd: i32,
        core: *mut Core,
        handler: unsafe extern "C" fn(*mut Source, u32),
    ) -> io::Result<Box<Client>> {
        let map = unsafe {
            libc::mmap(
                ptr::null_mut(),
                MAP_BYTES,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_NORESERVE,
                -1,
                0,
            )
        };
        if map == libc::MAP_FAILED {
            let err = io::Error::last_os_error();
            unsafe { libc::close(fd) };
            return Err(err);
        }
        let base = map.cast::<u8>();
        let mut client = Box::new(Client {
            source: Source { handler },
            objects: base.cast(),
            in_buf: unsafe { base.add(TABLE_BYTES) },
            out_buf: unsafe { base.add(TABLE_BYTES + BUF_SIZE) },
            core,
            next: ptr::null_mut(),
            fd,
            pid: peer_pid(fd),
            state: 0,
            in_len: 0,
            out_len: 0,
            fds_in_len: 0,
            fds_out_len: 0,
            fds_in: [-1; MAX_FDS_IN],
            fds_out: [-1; MAX_FDS_OUT],
            max_id: 0,
            server_slots: 0,
            error_code: 0,
            pollout: 0,
        });
        unsafe { zp_object_add(&mut *client, 1, &WL_DISPLAY, 1, 0) };
        Ok(client)
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        let fds_in = &self.fds_in[..self.fds_in_len as usize];
        let fds_out = &self.fds_out[..self.fds_out_len as usize];
        for &fd in fds_in.iter().chain(fds_out).chain([&self.fd]) {
            unsafe { libc::close(fd) };
        }
        unsafe { libc::munmap(self.objects.cast(), MAP_BYTES) };
    }
}

/// most properties in one atomic request.
pub const KMS_MAX: usize = 128;

/// value for a property of an object in the display controller.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct KmsProp {
    pub object: u32,
    pub prop: u32,
    pub value: u64,
}

/// arrays that `drm_mode_atomic` shows.
#[repr(C)]
#[derive(Clone, Debug, PartialEq)]
pub struct KmsArrays {
    pub objs: [u32; KMS_MAX],
    /// property count per object.
    pub counts: [u32; KMS_MAX],
    pub props: [u32; KMS_MAX],
    pub values: [u64; KMS_MAX],
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct KmsRequest {
    pub fd: i32,
    /// `DRM_MODE_ATOMIC_*` and `DRM_MODE_PAGE_FLIP_EVENT`.
    pub flags: u32,
    /// comes back in the flip event.
    pub user: u64,
    /// objects with the same id stay consecutive.
    pub props: *const KmsProp,
    pub n: u32,
}

/// frame went to the screen.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct FlipEvent {
    pub user: u64,
    /// the moment scanning started, on the monotonic clock.
    pub time_ns: u64,
    pub sequence: u32,
    pub crtc: u32,
}
