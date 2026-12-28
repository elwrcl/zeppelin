//! `zwp_linux_dmabuf_v1`: taking the client's gpu memory without a copy.
//!
//! every number the client sends is checked here, before it reaches the driver.

use crate::abi::*;
use crate::asm::*;
use crate::proto::*;
use crate::screens::OutputId;
use crate::server::{Server, add_object, add_server_object, event, server_of};
use crate::vk::import::Imported;
use std::ffi::{CStr, c_void};
use std::fs::File;
use std::io::{self, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::ptr;
use std::rc::Rc;

const fn fourcc(s: &[u8; 4]) -> u32 {
    u32::from_le_bytes(*s)
}

pub const XRGB8888: u32 = fourcc(b"XR24");
pub const ARGB8888: u32 = fourcc(b"AR24");
pub const XBGR8888: u32 = fourcc(b"XB24");
pub const ABGR8888: u32 = fourcc(b"AB24");
pub const NV12: u32 = fourcc(b"NV12");

mod error {
    pub const ALREADY_USED: u32 = 0;
    pub const PLANE_IDX: u32 = 1;
    pub const PLANE_SET: u32 = 2;
    pub const INCOMPLETE: u32 = 3;
    pub const INVALID_FORMAT: u32 = 4;
    pub const INVALID_DIMENSIONS: u32 = 5;
    pub const OUT_OF_BOUNDS: u32 = 6;
    pub const INVALID_WL_BUFFER: u32 = 7;
}

pub struct Plane {
    pub fd: OwnedFd,
    pub offset: u32,
    pub stride: u32,
}

/// a checked buffer definition.
pub struct Attributes {
    pub width: i32,
    pub height: i32,
    pub format: u32,
    pub modifier: u64,
    pub planes: Vec<Plane>,
}

impl Attributes {
    pub fn try_clone(&self) -> io::Result<Attributes> {
        let plane = |p: &Plane| {
            Ok(Plane {
                fd: p.fd.try_clone()?,
                ..*p
            })
        };
        let planes = self.planes.iter().map(plane).collect::<io::Result<_>>()?;
        Ok(Attributes { planes, ..*self })
    }
}

/// Arabellekleri GPU'ya alan taraf.
pub trait Importer {
    /// the (format, layout) pairs that can be imported.
    fn formats(&self) -> &[(u32, u64)];
    /// the gpu's `dev_t` value.
    fn device(&self) -> u64;
    /// the largest edge of an image.
    fn max_size(&self) -> u32;
    fn import(&self, a: Attributes) -> Result<Imported, String>;
    /// (format, layout) pairs that can be drawn to; capture asks for these.
    fn targets(&self) -> &[(u32, u64)] {
        &[]
    }
}

pub(crate) struct Dmabuf {
    importer: Box<dyn Importer>,
    /// the format table clients map.
    table: File,
    table_len: u32,
    feedbacks: Vec<Feedback>,
}

/// `zwp_linux_dmabuf_feedback_v1` nesnesi.
struct Feedback {
    client: *mut Client,
    id: u32,
    /// null in the default announcement.
    surface: *mut Surface,
    /// the screen to be scanned out of its top layer.
    hint: Option<OutputId>,
}

impl Dmabuf {
    /// the (format, layout) pairs capture can write.
    pub(crate) fn targets(&self) -> &[(u32, u64)] {
        self.importer.targets()
    }

    pub(crate) fn device(&self) -> u64 {
        self.importer.device()
    }

    pub(crate) fn new(importer: Box<dyn Importer>) -> io::Result<Dmabuf> {
        let entry = |&(format, modifier): &(u32, u64)| {
            let mut e = [0u8; 16];
            e[..4].copy_from_slice(&format.to_ne_bytes());
            e[8..].copy_from_slice(&modifier.to_ne_bytes());
            e
        };
        let bytes: Vec<u8> = importer.formats().iter().flat_map(entry).collect();
        let flags = libc::MFD_CLOEXEC | libc::MFD_ALLOW_SEALING;
        let fd = unsafe { libc::memfd_create(c"zeppelin-formats".as_ptr(), flags) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        let mut table = unsafe { File::from_raw_fd(fd) };
        table.write_all(&bytes)?;
        // a client must not break the table for the others.
        let seals =
            libc::F_SEAL_SHRINK | libc::F_SEAL_GROW | libc::F_SEAL_WRITE | libc::F_SEAL_SEAL;
        if unsafe { libc::fcntl(fd, libc::F_ADD_SEALS, seals) } < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Dmabuf {
            importer,
            table,
            table_len: bytes.len() as u32,
            feedbacks: Vec::new(),
        })
    }
}

unsafe fn dmabuf_of<'a>(c: *mut Client) -> &'a Dmabuf {
    // the interface is bound only when the support exists.
    unsafe { server_of(c).dmabuf.as_ref().expect("dmabuf support") }
}

fn bytes(data: &[u8]) -> Arg {
    Arg {
        v: data.as_ptr() as u64,
        len: data.len() as u64,
    }
}

/// clients older than version 4 learn the formats directly from the event.
pub(crate) unsafe fn bind(c: *mut Client, id: u32) {
    unsafe {
        let version = (*zp_object_get(c, id)).version;
        for &(format, modifier) in dmabuf_of(c).importer.formats() {
            let (hi, lo) = ((modifier >> 32) as u32, modifier as u32);
            match version {
                4.. => {}
                3 => {
                    let args = [format.into(), hi.into(), lo.into()];
                    event(c, id, ev::zwp_linux_dmabuf_v1::MODIFIER, &args);
                }
                _ => {
                    event(c, id, ev::zwp_linux_dmabuf_v1::FORMAT, &[format.into()]);
                }
            }
        }
    }
}

pub(crate) unsafe extern "C" fn get_feedback(c: *mut Client, id: u32, args: *const Arg) -> i32 {
    unsafe { new_feedback(c, id, args, ptr::null_mut()) }
}

pub(crate) unsafe extern "C" fn get_surface_feedback(
    c: *mut Client,
    id: u32,
    args: *const Arg,
) -> i32 {
    unsafe { new_feedback(c, id, args, (*args.add(1)).len as *mut Surface) }
}

pub(crate) unsafe extern "C" fn feedback_destroy(c: *mut Client, id: u32, _: *const Arg) -> i32 {
    if let Some(d) = unsafe { &mut server_of(c).dmabuf } {
        d.feedbacks.retain(|f| (f.client, f.id) != (c, id));
    }
    0
}

pub(crate) fn forget_client(server: &mut Server, c: *mut Client) {
    if let Some(d) = &mut server.dmabuf {
        d.feedbacks.retain(|f| f.client != c);
    }
}

pub(crate) fn forget_surface(server: &mut Server, s: *mut Surface) {
    if let Some(d) = &mut server.dmabuf {
        d.feedbacks.retain(|f| f.surface != s);
    }
}

/// a window that is fullscreen is first told the layouts the card can scan out directly; when it
/// leaves fullscreen, the old order. programs split their buffers by that.
pub(crate) fn refresh_hints(server: &mut Server) {
    let (Some(d), Some(shell)) = (&mut server.dmabuf, &server.shell) else {
        return;
    };
    for f in d.feedbacks.iter_mut().filter(|f| !f.surface.is_null()) {
        let on = shell.fullscreen_on(f.surface);
        let on = on.filter(|id| server.scanout.iter().any(|s| s.0 == *id));
        f.hint = on;
    }
    let all: Vec<_> = (d.feedbacks.iter())
        .map(|f| (f.client, f.id, f.hint))
        .collect();
    for (c, id, hint) in all {
        let told = unsafe { (*zp_object_get(c, id)).data };
        if told != hint.map_or(0, |o| o.0 as u64 + 1) {
            unsafe { send_feedback(c, id, hint) };
        }
    }
}

unsafe fn new_feedback(c: *mut Client, id: u32, args: *const Arg, surface: *mut Surface) -> i32 {
    unsafe {
        let new_id = (*args).v as u32;
        let version = (*zp_object_get(c, id)).version;
        if let Err(e) = add_object(c, new_id, &ZWP_LINUX_DMABUF_FEEDBACK_V1, version, 0) {
            return e;
        }
        let d = server_of(c).dmabuf.as_mut().expect("dmabuf support");
        d.feedbacks.push(Feedback {
            client: c,
            id: new_id,
            surface,
            hint: None,
        });
        send_feedback(c, new_id, None)
    }
}

/// sends the full announcement. the object's data holds the last screen announced.
unsafe fn send_feedback(c: *mut Client, new_id: u32, hint: Option<OutputId>) -> i32 {
    use ev::zwp_linux_dmabuf_feedback_v1 as fb;
    unsafe {
        (*zp_object_get(c, new_id)).data = hint.map_or(0, |o| o.0 as u64 + 1);
        let d = dmabuf_of(c);
        let fd = libc::fcntl(d.table.as_raw_fd(), libc::F_DUPFD_CLOEXEC, 0);
        if fd < 0 {
            return zp_post_error(c, 1, NO_MEMORY, c"out of file descriptors".as_ptr());
        }
        let device = d.importer.device().to_ne_bytes();
        let count = d.importer.formats().len() as u16;
        let indices: Vec<u8> = (0..count).flat_map(u16::to_ne_bytes).collect();
        if !event(
            c,
            new_id,
            fb::FORMAT_TABLE,
            &[fd.into(), d.table_len.into()],
        ) {
            libc::close(fd); // not queued, its owner is still us
            return -1;
        }
        event(c, new_id, fb::MAIN_DEVICE, &[bytes(&device)]);
        let wanted = server_of(c).scanout.iter().find(|s| Some(s.0) == hint);
        if let Some((_, pairs)) = wanted {
            const SCANOUT: u32 = 1;
            let all = d.importer.formats().iter().enumerate();
            let good = all.filter(|(_, pair)| pairs.contains(pair));
            let good: Vec<u8> = good.flat_map(|(i, _)| (i as u16).to_ne_bytes()).collect();
            if !good.is_empty() {
                event(c, new_id, fb::TRANCHE_TARGET_DEVICE, &[bytes(&device)]);
                event(c, new_id, fb::TRANCHE_FLAGS, &[SCANOUT.into()]);
                event(c, new_id, fb::TRANCHE_FORMATS, &[bytes(&good)]);
                event(c, new_id, fb::TRANCHE_DONE, &[]);
            }
        }
        event(c, new_id, fb::TRANCHE_TARGET_DEVICE, &[bytes(&device)]);
        event(c, new_id, fb::TRANCHE_FLAGS, &[0u32.into()]);
        event(c, new_id, fb::TRANCHE_FORMATS, &[bytes(&indices)]);
        event(c, new_id, fb::TRANCHE_DONE, &[]);
        event(c, new_id, fb::DONE, &[]);
    }
    0
}

/// `zwp_linux_buffer_params_v1` nesnesinin verisi.
#[derive(Default)]
struct Params {
    planes: [Option<Plane>; 4],
    modifier: u64,
    used: bool,
}

pub(crate) unsafe extern "C" fn create_params(c: *mut Client, id: u32, args: *const Arg) -> i32 {
    unsafe {
        let params = Box::into_raw(Box::<Params>::default()) as u64;
        let version = (*zp_object_get(c, id)).version;
        let new_id = (*args).v as u32;
        if let Err(e) = add_object(c, new_id, &ZWP_LINUX_BUFFER_PARAMS_V1, version, params) {
            free_params(params);
            return e;
        }
    }
    0
}

pub(crate) unsafe fn free_params(data: u64) {
    drop(unsafe { Box::from_raw(data as *mut Params) });
}

unsafe fn params_of<'a>(c: *mut Client, id: u32) -> &'a mut Params {
    unsafe { &mut *((*zp_object_get(c, id)).data as *mut Params) }
}

unsafe fn fail(c: *mut Client, id: u32, (code, msg): (u32, &CStr)) -> i32 {
    unsafe { zp_post_error(c, id, code, msg.as_ptr()) }
}

pub(crate) unsafe extern "C" fn params_destroy(c: *mut Client, id: u32, _: *const Arg) -> i32 {
    unsafe { free_params((*zp_object_get(c, id)).data) };
    0
}

pub(crate) unsafe extern "C" fn params_add(c: *mut Client, id: u32, args: *const Arg) -> i32 {
    unsafe {
        let args = &*args.cast::<[Arg; 6]>();
        let fd = OwnedFd::from_raw_fd(args[0].v as i32);
        let [index, offset, stride, hi, lo] = [1, 2, 3, 4, 5].map(|i| args[i].v as u32);
        let p = params_of(c, id);
        if p.used {
            return fail(c, id, (error::ALREADY_USED, c"params already used"));
        }
        let Some(slot) = p.planes.get_mut(index as usize) else {
            return fail(c, id, (error::PLANE_IDX, c"plane index too large"));
        };
        if slot.is_some() {
            return fail(c, id, (error::PLANE_SET, c"plane already set"));
        }
        let modifier = (hi as u64) << 32 | lo as u64;
        if index > 0 && p.planes[0].is_some() && p.modifier != modifier {
            return fail(
                c,
                id,
                (error::INVALID_FORMAT, c"planes have different modifiers"),
            );
        }
        p.modifier = modifier;
        p.planes[index as usize] = Some(Plane { fd, offset, stride });
    }
    0
}

/// (bytes per row, row count) per plane; `None` for an unknown format.
fn layout(format: u32, w: u64, h: u64) -> Option<Vec<(u64, u64)>> {
    match format {
        XRGB8888 | ARGB8888 | XBGR8888 | ABGR8888 => Some(vec![(w * 4, h)]),
        NV12 => Some(vec![(w, h), (w, h / 2)]),
        _ => None,
    }
}

/// checks the client's numbers and gets the planes.
fn check(
    p: &mut Params,
    importer: &dyn Importer,
    width: i32,
    height: i32,
    format: u32,
) -> Result<Attributes, (u32, &'static CStr)> {
    let max = importer.max_size() as i32;
    // the half-size color plane doesn't allow an odd edge.
    let odd = format == NV12 && (width | height) & 1 != 0;
    if odd || !(1..=max).contains(&width) || !(1..=max).contains(&height) {
        return Err((error::INVALID_DIMENSIONS, c"invalid size"));
    }
    let known = importer.formats().contains(&(format, p.modifier));
    let rows = layout(format, width as u64, height as u64).filter(|_| known);
    let rows = rows.ok_or((error::INVALID_FORMAT, c"unsupported format or modifier"))?;
    let set = p.planes.iter().filter(|p| p.is_some()).count();
    let planes: Vec<Plane> = p.planes.iter_mut().map_while(Option::take).collect();
    if set != rows.len() || planes.len() != set {
        return Err((error::INCOMPLETE, c"wrong number of planes"));
    }
    for (plane, &(row_bytes, count)) in planes.iter().zip(&rows) {
        let size = unsafe { libc::lseek(plane.fd.as_raw_fd(), 0, libc::SEEK_END) };
        let end = plane.offset as u64 + plane.stride as u64 * count;
        if (plane.stride as u64) < row_bytes || size < 0 || end > size as u64 {
            return Err((error::OUT_OF_BOUNDS, c"plane outside its buffer"));
        }
    }
    Ok(Attributes {
        width,
        height,
        format,
        modifier: p.modifier,
        planes,
    })
}

/// partner of two `create` requests: an outer error is a protocol error, an inner error is an import error.
unsafe fn make_buffer(
    c: *mut Client,
    id: u32,
    args: [Arg; 4],
) -> Result<Result<*mut Buffer, String>, i32> {
    unsafe {
        let p = params_of(c, id);
        if std::mem::replace(&mut p.used, true) {
            return Err(fail(c, id, (error::ALREADY_USED, c"params already used")));
        }
        let (width, height) = (args[0].v as i32, args[1].v as i32);
        let importer = &*dmabuf_of(c).importer;
        let attributes =
            check(p, importer, width, height, args[2].v as u32).map_err(|e| fail(c, id, e))?;
        if args[3].v != 0 {
            return Ok(Err(
                "inverted or interlaced buffers are not supported".into()
            ));
        }
        let (format, stride) = (attributes.format, attributes.planes[0].stride as i32);
        Ok(importer.import(attributes).map(|image| {
            let buffer = Box::into_raw(Box::new(Buffer {
                data: ptr::null(),
                map: ptr::null(),
                image: Rc::into_raw(Rc::new(image)) as *mut c_void,
                client: c,
                id: 0,
                refs: 1,
                uses: 0,
                width,
                height,
                stride,
                format,
            }));
            server_of(c).imported.push(buffer);
            buffer
        }))
    }
}

pub(crate) unsafe extern "C" fn params_create(c: *mut Client, id: u32, args: *const Arg) -> i32 {
    use ev::zwp_linux_buffer_params_v1 as params;
    unsafe {
        let buffer = match make_buffer(c, id, *args.cast::<[Arg; 4]>()) {
            Ok(Ok(buffer)) => buffer,
            Ok(Err(e)) => {
                eprintln!("zeppelin: cannot import dmabuf: {e}");
                event(c, id, params::FAILED, &[]);
                return 0;
            }
            Err(e) => return e,
        };
        let Some(new_id) = add_server_object(c, &WL_BUFFER, 1, buffer as u64) else {
            zp_buffer_unref(buffer);
            event(c, id, params::FAILED, &[]);
            return 0;
        };
        (*buffer).id = new_id;
        event(c, id, params::CREATED, &[new_id.into()]);
    }
    0
}

pub(crate) unsafe extern "C" fn params_create_immed(
    c: *mut Client,
    id: u32,
    args: *const Arg,
) -> i32 {
    unsafe {
        let args = &*args.cast::<[Arg; 5]>();
        let buffer = match make_buffer(c, id, [args[1], args[2], args[3], args[4]]) {
            Ok(Ok(buffer)) => buffer,
            Ok(Err(e)) => {
                eprintln!("zeppelin: cannot import dmabuf: {e}");
                return fail(c, id, (error::INVALID_WL_BUFFER, c"import failed"));
            }
            Err(e) => return e,
        };
        let new_id = args[0].v as u32;
        if let Err(e) = add_object(c, new_id, &WL_BUFFER, 1, buffer as u64) {
            zp_buffer_unref(buffer);
            return e;
        }
        (*buffer).id = new_id;
    }
    0
}

/// switch to a new device: all living buffers are taken again. the owner of any that can't be taken
/// is dropped; the format table doesn't change on the same driver.
pub(crate) fn rebuild(server: &mut crate::server::Server, importer: Box<dyn Importer>) {
    for &buffer in &server.imported {
        unsafe {
            let slot = &mut *(*buffer).image.cast::<Imported>();
            let spare = match slot.attributes.try_clone() {
                Ok(a) => a,
                Err(_) => {
                    fail((*buffer).client, 1, (NO_MEMORY, c"out of file descriptors"));
                    continue;
                }
            };
            let old = std::mem::replace(slot, Imported::placeholder(spare));
            match importer.import(old.into_attributes()) {
                Ok(new) => *slot = new,
                Err(e) => {
                    eprintln!("zeppelin: cannot re-import dmabuf: {e}");
                    fail(
                        (*buffer).client,
                        1,
                        (NO_MEMORY, c"buffer lost with the GPU"),
                    );
                }
            }
        }
    }
    if let Some(d) = &mut server.dmabuf {
        d.importer = importer;
    }
}

/// the buffer's layout; `None` if it isn't a dmabuf.
pub fn modifier_of(b: &Buffer) -> Option<u64> {
    let image = unsafe { b.image.cast::<Imported>().as_ref() }?;
    (image.attributes.planes.len() == 1).then_some(image.attributes.modifier)
}
