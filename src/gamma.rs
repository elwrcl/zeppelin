//! `zwlr_gamma_control_manager_v1`: the screen's color tables (the gamebar's gamma, night light).
//! only what is requested is kept here; the backend builds the table together with the next frame.

use crate::abi::*;
use crate::asm::*;
use crate::proto::*;
use crate::screens::OutputId;
use crate::server::{Server, add_object, event, server_of};
use std::fs::File;
use std::os::fd::{FromRawFd, OwnedFd};
use std::os::unix::fs::FileExt;

/// `drm_color_lut`: red, green, blue, reserved.
pub type Entry = [u16; 4];

struct Control {
    client: *mut Client,
    id: u32,
    output: OutputId,
    table: Option<Vec<Entry>>,
}

#[derive(Default)]
pub struct Gamma {
    /// the backend can build tables.
    pub supported: bool,
    /// table sizes of the screens.
    sizes: Vec<(OutputId, u32)>,
    /// at most one per screen.
    controls: Vec<Control>,
    /// increases on every change.
    pub version: u64,
}

impl Gamma {
    /// the screen's wanted table; linear if none.
    pub fn table(&self, output: OutputId) -> Option<&[Entry]> {
        let mine = self.controls.iter().find(|c| c.output == output);
        mine?.table.as_deref()
    }

    /// the screens the backend opened. the check on the ones that are gone is dropped.
    pub fn set_sizes(&mut self, sizes: Vec<(OutputId, u32)>) {
        self.sizes = sizes;
        let held: Vec<_> = self.controls.iter().map(|c| c.output).collect();
        for id in held {
            if self.size(id).is_none() {
                self.fail(id);
            }
        }
    }

    pub(crate) fn size(&self, output: OutputId) -> Option<u32> {
        let mine = self.sizes.iter().find(|s| s.0 == output);
        mine.map(|s| s.1).filter(|&n| n > 0)
    }

    /// the screen rejected the table or went away.
    pub(crate) fn fail(&mut self, output: OutputId) {
        self.controls.retain(|c| {
            if c.output == output {
                unsafe { event(c.client, c.id, ev::zwlr_gamma_control_v1::FAILED, &[]) };
            }
            c.output != output
        });
        self.version += 1;
    }

    /// a released one returns its screen to the old color; returns whether something changed.
    fn release(&mut self, gone: impl Fn(&Control) -> bool) -> bool {
        let before = self.controls.len();
        self.controls.retain(|c| !gone(c));
        let changed = self.controls.len() < before;
        self.version += changed as u64;
        changed
    }
}

pub(crate) fn forget_client(server: &mut Server, c: *mut Client) {
    if server.gamma.release(|x| x.client == c) {
        server.core.dirty = 1;
    }
}

pub(crate) unsafe extern "C" fn get(c: *mut Client, _: u32, args: *const Arg) -> i32 {
    unsafe {
        let id = (*args).v as u32;
        if let Err(e) = add_object(c, id, &ZWLR_GAMMA_CONTROL_V1, 1, 0) {
            return e;
        }
        let server = server_of(c);
        let output = server.output_named_by(&*args.add(1));
        let gamma = &mut server.gamma;
        let free = output.filter(|&o| gamma.controls.iter().all(|x| x.output != o));
        let Some((output, size)) = free.and_then(|o| Some((o, gamma.size(o)?))) else {
            event(c, id, ev::zwlr_gamma_control_v1::FAILED, &[]);
            return 0;
        };
        gamma.controls.push(Control {
            client: c,
            id,
            output,
            table: None,
        });
        event(c, id, ev::zwlr_gamma_control_v1::GAMMA_SIZE, &[size.into()]);
    }
    0
}

/// the file has red, green and blue tables one after another; if there are extra or missing ones, `None`.
fn read_table(file: &File, size: usize) -> Option<Vec<Entry>> {
    let mut bytes = vec![0; size * 6];
    // if it's something that may be waited on like a pipe, the size is 0 or it isn't read from the position.
    if file.metadata().ok()?.len() != bytes.len() as u64 {
        return None;
    }
    file.read_exact_at(&mut bytes, 0).ok()?;
    let at = |i: usize| u16::from_ne_bytes([bytes[i * 2], bytes[i * 2 + 1]]);
    let entry = |i| [at(i), at(size + i), at(2 * size + i), 0];
    Some((0..size).map(entry).collect())
}

pub(crate) unsafe extern "C" fn set(c: *mut Client, id: u32, args: *const Arg) -> i32 {
    const INVALID_GAMMA: u32 = 1;
    unsafe {
        let file = File::from(OwnedFd::from_raw_fd((*args).v as i32));
        let server = server_of(c);
        let gamma = &mut server.gamma;
        let mine = |x: &Control| (x.client, x.id) == (c, id);
        let Some(i) = gamma.controls.iter().position(mine) else {
            return 0; // it had been rejected
        };
        let size = gamma.size(gamma.controls[i].output).unwrap_or(0);
        let Some(table) = read_table(&file, size as usize) else {
            let msg = c"the gamma table has the wrong size";
            return zp_post_error(c, id, INVALID_GAMMA, msg.as_ptr());
        };
        gamma.controls[i].table = Some(table);
        gamma.version += 1;
        server.core.dirty = 1;
    }
    0
}

pub(crate) unsafe extern "C" fn destroy(c: *mut Client, id: u32, _: *const Arg) -> i32 {
    let server = unsafe { server_of(c) };
    if server.gamma.release(|x| (x.client, x.id) == (c, id)) {
        server.core.dirty = 1;
    }
    0
}
