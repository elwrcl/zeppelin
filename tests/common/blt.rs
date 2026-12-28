//! makes unfinished gpu work: a long job on Ivy Bridge's separate copy engine (BLT).
//! the 3D engine is idle meanwhile, so the compositor's frames can be drawn at that time.

use std::fs::File;
use std::io;
use std::os::fd::{AsRawFd, BorrowedFd, RawFd};

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct Reloc {
    target: u32,
    delta: u32,
    offset: u64,
    presumed: u64,
    read: u32,
    write: u32,
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct Object {
    handle: u32,
    n_relocs: u32,
    relocs: u64,
    alignment: u64,
    offset: u64,
    flags: u64,
    reserved: [u64; 2],
}

#[repr(C)]
#[derive(Default)]
struct Execbuffer {
    buffers: u64,
    count: u32,
    batch_start: u32,
    batch_len: u32,
    dr: [u32; 2],
    n_cliprects: u32,
    cliprects: u64,
    flags: u64,
    reserved: [u64; 2],
}

const GEM_CREATE: u64 = 0xc010_645b;
const GEM_PWRITE: u64 = 0x4020_645d;
const GEM_EXECBUFFER2: u64 = 0x4040_6469;
const PRIME_FD_TO_HANDLE: u64 = 0xc00c_642e;
const EXEC_BLT: u64 = 3;
const OBJECT_WRITE: u64 = 1 << 2;

pub struct Blt(File);

impl Blt {
    pub fn open() -> Blt {
        Blt(File::options()
            .read(true)
            .write(true)
            .open("/dev/dri/renderD128")
            .unwrap())
    }

    fn ioctl<T>(&self, request: u64, arg: &mut T) {
        loop {
            if unsafe { libc::ioctl(self.0.as_raw_fd(), request, arg as *mut T) } == 0 {
                return;
            }
            let e = io::Error::last_os_error();
            assert_eq!(
                e.raw_os_error(),
                Some(libc::EINTR),
                "ioctl {request:#x}: {e}"
            );
        }
    }

    fn create(&self, size: usize) -> u32 {
        let mut arg = [size as u64, 0];
        self.ioctl(GEM_CREATE, &mut arg);
        arg[1] as u32
    }

    /// starts a job that looks like it writes to the `dmabuf` but doesn't touch its content.
    /// each step is a 1080p copy, about 1.7 ms.
    pub fn stall(&self, dmabuf: BorrowedFd, steps: u32) {
        const PITCH: u32 = 7680;
        const SIZE: usize = 7680 * 1088;
        let (dst, src) = (self.create(SIZE), self.create(SIZE));
        let mut import: [RawFd; 3] = [0, 0, dmabuf.as_raw_fd()];
        self.ioctl(PRIME_FD_TO_HANDLE, &mut import);

        // XY_SRC_COPY_BLT, 32 bit, linear
        let copy = [
            2 << 29 | 0x53 << 22 | 3 << 20 | 6,
            3 << 24 | 0xcc << 16 | PITCH,
            0,
            1080 << 16 | 1920,
            0,
            0,
            PITCH,
            0,
        ];
        let mut batch: Vec<u32> = copy.repeat(steps as usize);
        batch.extend([0x0500_0000, 0]); // MI_BATCH_BUFFER_END
        let reloc = |step: u32, word: u64, target| Reloc {
            target,
            offset: step as u64 * 32 + word * 4,
            presumed: u64::MAX,
            read: 2,
            write: if word == 4 { 2 } else { 0 },
            ..Default::default()
        };
        let relocs: Vec<_> = (0..steps)
            .flat_map(|i| [reloc(i, 4, dst), reloc(i, 7, src)])
            .collect();
        let len = batch.len() * 4;
        let commands = self.create(len.next_multiple_of(4096));
        let mut write = [commands as u64, 0, len as u64, batch.as_ptr() as u64];
        self.ioctl(GEM_PWRITE, &mut write);
        let object = |handle, flags| Object {
            handle,
            flags,
            ..Default::default()
        };
        let objects = [
            object(dst, OBJECT_WRITE),
            object(src, 0),
            object(import[0] as u32, OBJECT_WRITE),
            Object {
                n_relocs: relocs.len() as u32,
                relocs: relocs.as_ptr() as u64,
                ..object(commands, 0)
            },
        ];
        let mut exec = Execbuffer {
            buffers: objects.as_ptr() as u64,
            count: objects.len() as u32,
            batch_len: len as u32,
            flags: EXEC_BLT,
            ..Default::default()
        };
        self.ioctl(GEM_EXECBUFFER2, &mut exec);
    }
}
