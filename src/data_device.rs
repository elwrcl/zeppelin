//! clipboards: `wl_data_device_manager` (ctrl+c) and `zwp_primary_selection` (middle button). data
//! flows between clients through a pipe; we only pass the pipe's end along and do not read or
//! wait. drag and drop uses the same sources, see `drag`.

use crate::abi::*;
use crate::asm::*;
use crate::drag;
use crate::permit::Cap;
use crate::proto::*;
use crate::server::{Server, add_object, add_server_object, event, server_of};
use std::ffi::{CStr, CString, c_char};
use std::os::fd::{AsRawFd, FromRawFd, IntoRawFd, OwnedFd};
use std::ptr;

/// the most types a source can announce.
const MAX_TYPES: usize = 256;
/// total length of the type names. they are all written to the focused client at once; it must not
/// fill its 64 KiB output buffer.
const MAX_TYPE_BYTES: usize = 16 * 1024;

type Event = (u16, &'static CStr);

/// the difference between the two clipboards: interface and event names.
pub(crate) struct Kind {
    offer: &'static IfaceDesc,
    data_offer: Event,
    offer_type: Event,
    selection: Event,
    send: Event,
    cancelled: Event,
}

static CLIPBOARD: Kind = Kind {
    offer: &WL_DATA_OFFER,
    data_offer: ev::wl_data_device::DATA_OFFER,
    offer_type: ev::wl_data_offer::OFFER,
    selection: ev::wl_data_device::SELECTION,
    send: ev::wl_data_source::SEND,
    cancelled: ev::wl_data_source::CANCELLED,
};

/// a normal clipboard from the clipboard manager's view.
static CONTROL: Kind = Kind {
    offer: &EXT_DATA_CONTROL_OFFER_V1,
    data_offer: ev::ext_data_control_device_v1::DATA_OFFER,
    offer_type: ev::ext_data_control_offer_v1::OFFER,
    selection: ev::ext_data_control_device_v1::SELECTION,
    send: ev::ext_data_control_source_v1::SEND,
    cancelled: ev::ext_data_control_source_v1::CANCELLED,
};

/// and the middle-button clipboard.
static CONTROL_PRIMARY: Kind = Kind {
    selection: ev::ext_data_control_device_v1::PRIMARY_SELECTION,
    ..CONTROL
};

static PRIMARY: Kind = Kind {
    offer: &ZWP_PRIMARY_SELECTION_OFFER_V1,
    data_offer: ev::zwp_primary_selection_device_v1::DATA_OFFER,
    offer_type: ev::zwp_primary_selection_offer_v1::OFFER,
    selection: ev::zwp_primary_selection_device_v1::SELECTION,
    send: ev::zwp_primary_selection_source_v1::SEND,
    cancelled: ev::zwp_primary_selection_source_v1::CANCELLED,
};

/// a source that can be put on the clipboard or dragged.
pub(crate) struct Source {
    pub client: *mut Client,
    pub id: u32,
    pub version: u32,
    kind: &'static Kind,
    types: Vec<CString>,
    /// a source used once cannot be used again; offers match by this. 0: idle.
    pub serial: u64,
    /// drag actions (`dnd_action` bits); `None` if not given.
    pub actions: Option<u32>,
}

impl Source {
    pub fn cancel(&self) {
        unsafe { event(self.client, self.id, self.kind.cancelled, &[]) };
    }

    /// the offer given to the target while dragging.
    pub unsafe fn introduce_drag(&self, client: *mut Client, device: u32) -> Option<u32> {
        unsafe { self.introduce(&CLIPBOARD, client, device) }
    }

    /// creates the offer object and announces the types. events come from the device interface of the
    /// receiver, not the source. `None` if there's no room.
    unsafe fn introduce(&self, to: &Kind, client: *mut Client, device: u32) -> Option<u32> {
        unsafe {
            let version = zp_object_get(client, device)
                .as_ref()
                .map_or(1, |o| o.version);
            let id = add_server_object(client, to.offer, version, self.serial)?;
            event(client, device, to.data_offer, &[id.into()]);
            for t in &self.types {
                event(client, id, to.offer_type, &[t.as_c_str().into()]);
            }
            Some(id)
        }
    }

    /// asks the owner to write the data to `fd`. `false` if no type was announced or the client died.
    fn send(&self, mime: &CStr, fd: i32) -> bool {
        let known = self.types.iter().any(|t| t.as_c_str() == mime);
        let args = [mime.into(), fd.into()];
        known && unsafe { event(self.client, self.id, self.kind.send, &args) }
    }
}

pub struct Board {
    kind: &'static Kind,
    pub(crate) devices: Vec<(*mut Client, u32)>,
    source: Option<*mut Source>,
}

impl Board {
    pub(crate) fn clipboard() -> Board {
        Board::new(&CLIPBOARD)
    }

    pub(crate) fn primary() -> Board {
        Board::new(&PRIMARY)
    }

    fn new(kind: &'static Kind) -> Board {
        Board {
            kind,
            devices: Vec::new(),
            source: None,
        }
    }

    fn current(&self) -> Option<&Source> {
        self.source.map(|s| unsafe { &*s })
    }

    /// introduces the clipboard's content to the client. called when keyboard focus moves to it.
    pub(crate) fn offer_to(&self, c: *mut Client) {
        for &(client, device) in self.devices.iter().filter(|d| d.0 == c) {
            self.offer(self.kind, client, device);
        }
    }

    fn offer(&self, to: &Kind, client: *mut Client, device: u32) {
        unsafe {
            let mut offer = 0;
            if let Some(source) = self.current() {
                let Some(id) = source.introduce(to, client, device) else {
                    return;
                };
                offer = id;
            }
            event(client, device, to.selection, &[offer.into()]);
        }
    }

    /// the clipboard content, for the clipboard managers.
    fn offer_to_controls(&self, controls: &[(*mut Client, u32)]) {
        let to = match ptr::eq(self.kind, &CLIPBOARD) {
            true => &CONTROL,
            false => &CONTROL_PRIMARY,
        };
        for &(client, device) in controls {
            self.offer(to, client, device);
        }
    }

    pub(crate) fn forget_client(&mut self, c: *mut Client) {
        self.devices.retain(|d| d.0 != c);
    }
}

/// the client with keyboard focus: only it sees and changes the clipboards.
fn focused_client(server: &Server) -> Option<*mut Client> {
    let surface = server.seat.as_ref()?.keyboard_focus()?;
    Some(unsafe { (*surface).client })
}

impl Server {
    fn board(&mut self, kind: &'static Kind) -> &mut Board {
        if ptr::eq(kind, &CLIPBOARD) {
            &mut self.clipboard
        } else {
            &mut self.primary
        }
    }

    fn announce(&mut self, kind: &'static Kind) {
        if let Some(c) = focused_client(self) {
            self.board(kind).offer_to(c);
        }
        let controls = std::mem::take(&mut self.controls);
        self.board(kind).offer_to_controls(&controls);
        self.controls = controls;
    }

    /// focus is moving to this client.
    pub(crate) fn offer_selections(&self, c: *mut Client) {
        self.clipboard.offer_to(c);
        self.primary.offer_to(c);
    }

    /// an unused number to give the source.
    pub(crate) fn next_source(&mut self) -> u64 {
        self.last_source += 1;
        self.last_source
    }
}

unsafe fn new_source(
    c: *mut Client,
    manager: u32,
    id: u32,
    iface: &'static IfaceDesc,
    kind: &'static Kind,
) -> i32 {
    unsafe {
        let version = (*zp_object_get(c, manager)).version;
        let source = Source {
            client: c,
            id,
            version,
            kind,
            types: Vec::new(),
            serial: 0,
            actions: None,
        };
        let data = Box::into_raw(Box::new(source)) as u64;
        if let Err(e) = add_object(c, id, iface, version, data) {
            drop(Box::from_raw(data as *mut Source));
            return e;
        }
    }
    0
}

pub(crate) unsafe extern "C" fn create_source(c: *mut Client, id: u32, args: *const Arg) -> i32 {
    unsafe { new_source(c, id, (*args).v as u32, &WL_DATA_SOURCE, &CLIPBOARD) }
}

pub(crate) unsafe extern "C" fn primary_source(c: *mut Client, id: u32, args: *const Arg) -> i32 {
    let iface = &ZWP_PRIMARY_SELECTION_SOURCE_V1;
    unsafe { new_source(c, id, (*args).v as u32, iface, &PRIMARY) }
}

pub(crate) unsafe fn source_of<'a>(c: *mut Client, id: u32) -> &'a mut Source {
    unsafe { &mut *((*zp_object_get(c, id)).data as *mut Source) }
}

pub(crate) unsafe extern "C" fn source_offer(c: *mut Client, id: u32, args: *const Arg) -> i32 {
    unsafe {
        let source = source_of(c, id);
        let name = CStr::from_ptr((*args).v as *const c_char);
        let used: usize = source.types.iter().map(|t| t.count_bytes()).sum();
        let fits = source.types.len() < MAX_TYPES && used + name.count_bytes() <= MAX_TYPE_BYTES;
        // types added after use began are announced to nobody.
        if source.serial == 0 && fits {
            source.types.push(name.to_owned());
        }
    }
    0
}

/// the source is being destroyed or its owner is dying.
pub(crate) unsafe fn free_source(data: u64) {
    unsafe {
        let raw = data as *mut Source;
        let server = server_of((*raw).client);
        drag::forget_source(server, raw);
        for kind in [&CLIPBOARD, &PRIMARY] {
            if server.board(kind).source == Some(raw) {
                server.board(kind).source = None;
                server.announce(kind);
            }
        }
        drop(Box::from_raw(raw));
    }
}

pub(crate) unsafe extern "C" fn source_destroy(c: *mut Client, id: u32, _: *const Arg) -> i32 {
    unsafe { free_source((*zp_object_get(c, id)).data) };
    0
}

unsafe fn new_device(
    c: *mut Client,
    manager: u32,
    id: u32,
    iface: &'static IfaceDesc,
    kind: &'static Kind,
) -> i32 {
    unsafe {
        let version = (*zp_object_get(c, manager)).version;
        if let Err(e) = add_object(c, id, iface, version, 0) {
            return e;
        }
        let server = server_of(c);
        let focused = focused_client(server) == Some(c);
        let board = server.board(kind);
        board.devices.push((c, id));
        if focused {
            board.offer_to(c);
        }
    }
    0
}

pub(crate) unsafe extern "C" fn get_device(c: *mut Client, id: u32, args: *const Arg) -> i32 {
    unsafe { new_device(c, id, (*args).v as u32, &WL_DATA_DEVICE, &CLIPBOARD) }
}

pub(crate) unsafe extern "C" fn primary_device(c: *mut Client, id: u32, args: *const Arg) -> i32 {
    let iface = &ZWP_PRIMARY_SELECTION_DEVICE_V1;
    unsafe { new_device(c, id, (*args).v as u32, iface, &PRIMARY) }
}

pub(crate) unsafe extern "C" fn device_release(c: *mut Client, id: u32, _: *const Arg) -> i32 {
    let server = unsafe { server_of(c) };
    for board in [&mut server.clipboard, &mut server.primary] {
        board.devices.retain(|d| *d != (c, id));
    }
    server.controls.retain(|d| *d != (c, id));
    0
}

unsafe fn select(c: *mut Client, id: u32, args: *const Arg, kind: &'static Kind) -> i32 {
    unsafe {
        let server = server_of(c);
        let new = ((*args).len as *mut Source).as_mut();
        if new.as_ref().is_some_and(|s| s.serial != 0) {
            const USED_SOURCE: u32 = 1;
            return zp_post_error(c, id, USED_SOURCE, c"source already used".as_ptr());
        }
        if focused_client(server) != Some(c) {
            // a clipboard that is not focused cannot be taken over.
            if let Some(s) = new {
                s.cancel();
            }
            return 0;
        }
        replace(server, new, kind);
    }
    0
}

/// changes the clipboard content and announces it to those concerned.
fn replace(server: &mut Server, new: Option<&mut Source>, kind: &'static Kind) {
    {
        if let Some(old) = server.board(kind).current() {
            old.cancel();
        }
        let serial = server.next_source();
        server.board(kind).source = new.map(|s| {
            s.serial = serial;
            &raw mut *s
        });
        server.announce(kind);
    }
}

pub(crate) unsafe extern "C" fn set_selection(c: *mut Client, id: u32, args: *const Arg) -> i32 {
    unsafe { select(c, id, args, &CLIPBOARD) }
}

pub(crate) unsafe extern "C" fn set_primary(c: *mut Client, id: u32, args: *const Arg) -> i32 {
    unsafe { select(c, id, args, &PRIMARY) }
}

/// asks the owner for the offer's data, to be written into the pipe the client gave.
pub(crate) unsafe extern "C" fn receive(c: *mut Client, id: u32, args: *const Arg) -> i32 {
    unsafe { transfer(c, id, args) }
}

/// pipes kept per client while waiting for a reply.
const MAX_READS: usize = 16;

/// the clipboard manager reads without focus; using someone else's data needs the user's permission.
/// seeing an offer is free: programs that copy use this interface too.
pub(crate) unsafe extern "C" fn control_receive(c: *mut Client, id: u32, args: *const Arg) -> i32 {
    unsafe {
        let args = &*args.cast::<[Arg; 2]>();
        // if not sent, it closes: the reader sees empty data.
        let fd = OwnedFd::from_raw_fd(args[1].v as i32);
        let mime = CStr::from_ptr(args[0].v as *const c_char).to_owned();
        let wanted = (*zp_object_get(c, id)).data;
        let server = server_of(c);
        let own = selected(server, wanted).is_some_and(|s| s.client == c);
        let send = move |server: &mut Server, yes: bool| {
            if yes
                && let Some(s) = selected(server, wanted)
                && s.send(&mime, fd.as_raw_fd())
            {
                let _ = fd.into_raw_fd(); // closes the output queue
            }
        };
        if own {
            send(server, true);
        } else if server.prompt.waiting(c, Cap::ClipboardRead) < MAX_READS {
            server.ask(c, Cap::ClipboardRead, send);
        }
    }
    0
}

/// a source that one of the clipboards holds, with a known number.
fn selected(server: &Server, serial: u64) -> Option<&Source> {
    let boards = [&server.clipboard, &server.primary];
    let mut all = boards.into_iter().filter_map(|b| b.current());
    all.find(|s| s.serial == serial)
}

unsafe fn transfer(c: *mut Client, id: u32, args: *const Arg) -> i32 {
    unsafe {
        let args = &*args.cast::<[Arg; 2]>();
        let fd = args[1].v as i32;
        let wanted = (*zp_object_get(c, id)).data;
        let server = server_of(c);
        let focused = focused_client(server) == Some(c);
        let selected = selected(server, wanted).filter(|_| focused);
        let source = selected.or_else(|| drag::source_for(server, c, wanted));
        let mime = CStr::from_ptr(args[0].v as *const c_char);
        if !source.is_some_and(|s| s.send(mime, fd)) {
            libc::close(fd); // the reader sees empty data and does not wait
        }
    }
    0
}

// ---- ext_data_control: clipboard managers ----

pub(crate) unsafe extern "C" fn control_source(c: *mut Client, id: u32, args: *const Arg) -> i32 {
    let iface = &EXT_DATA_CONTROL_SOURCE_V1;
    unsafe { new_source(c, id, (*args).v as u32, iface, &CONTROL) }
}

/// types cannot be added to a used source.
pub(crate) unsafe extern "C" fn control_offer(c: *mut Client, id: u32, args: *const Arg) -> i32 {
    const INVALID_OFFER: u32 = 1;
    unsafe {
        if source_of(c, id).serial != 0 {
            return zp_post_error(c, id, INVALID_OFFER, c"source already used".as_ptr());
        }
        source_offer(c, id, args)
    }
}

pub(crate) unsafe extern "C" fn control_device(c: *mut Client, _: u32, args: *const Arg) -> i32 {
    unsafe {
        let id = (*args).v as u32;
        if let Err(e) = add_object(c, id, &EXT_DATA_CONTROL_DEVICE_V1, 1, 0) {
            return e;
        }
        let server = server_of(c);
        server.controls.push((c, id));
        for board in [&server.clipboard, &server.primary] {
            board.offer_to_controls(&[(c, id)]);
        }
    }
    0
}

unsafe fn control(c: *mut Client, id: u32, args: *const Arg, kind: &'static Kind) -> i32 {
    const USED_SOURCE: u32 = 1;
    unsafe {
        let new = ((*args).len as *mut Source).as_mut();
        if new.as_ref().is_some_and(|s| s.serial != 0) {
            return zp_post_error(c, id, USED_SOURCE, c"source already used".as_ptr());
        }
        replace(server_of(c), new, kind);
    }
    0
}

pub(crate) unsafe extern "C" fn control_set(c: *mut Client, id: u32, args: *const Arg) -> i32 {
    unsafe { control(c, id, args, &CLIPBOARD) }
}

pub(crate) unsafe extern "C" fn control_set_primary(
    c: *mut Client,
    id: u32,
    args: *const Arg,
) -> i32 {
    unsafe { control(c, id, args, &PRIMARY) }
}
