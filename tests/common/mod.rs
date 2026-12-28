//! test client that speaks raw bytes.
#![allow(dead_code)]

pub mod blt;

use std::io::{ErrorKind, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::net::UnixStream;
use zeppelin::server::Server;

#[derive(Clone, Debug, PartialEq)]
pub struct Msg {
    pub id: u32,
    pub op: u32,
    pub body: Vec<u32>,
}

pub fn msg(id: u32, op: u32, body: &[u32]) -> Msg {
    Msg {
        id,
        op,
        body: body.to_vec(),
    }
}

pub fn delete_id(id: u32) -> Msg {
    msg(1, 1, &[id])
}

/// a string argument with a length prefix, NUL and padding.
pub fn string(s: &str) -> Vec<u32> {
    let mut bytes = s.as_bytes().to_vec();
    bytes.push(0);
    let len = bytes.len() as u32;
    bytes.resize(bytes.len().next_multiple_of(4), 0);
    let words = bytes
        .chunks(4)
        .map(|c| u32::from_ne_bytes(c.try_into().unwrap()));
    [len].into_iter().chain(words).collect()
}

/// the string argument at the start of the body.
pub fn read_string(body: &[u32]) -> String {
    let bytes: Vec<u8> = body[1..].iter().flat_map(|w| w.to_ne_bytes()).collect();
    String::from_utf8(bytes[..body[0] as usize - 1].to_vec()).unwrap()
}

pub fn encode(id: u32, op: u32, body: &[u32]) -> Vec<u8> {
    let size = 8 + body.len() as u32 * 4;
    let words = [id, size << 16 | op]
        .into_iter()
        .chain(body.iter().copied());
    words.flat_map(u32::to_ne_bytes).collect()
}

pub struct RawClient {
    pub sock: UnixStream,
    pending: Vec<u8>,
    /// the next free object id.
    pub next_id: u32,
}

impl RawClient {
    pub fn new(sock: UnixStream) -> RawClient {
        sock.set_nonblocking(true).unwrap();
        RawClient {
            sock,
            pending: Vec::new(),
            next_id: 2,
        }
    }

    pub fn id(&mut self) -> u32 {
        self.next_id += 1;
        self.next_id - 1
    }

    pub fn send(&mut self, id: u32, op: u32, body: &[u32]) {
        self.sock.write_all(&encode(id, op, body)).unwrap();
    }

    pub fn send_fd(&mut self, id: u32, op: u32, body: &[u32], fd: RawFd) {
        send_with_fd(&self.sock, &encode(id, op, body), fd);
    }

    /// adds bytes that were read another way.
    pub fn feed(&mut self, bytes: &[u8]) {
        self.pending.extend(bytes);
    }

    /// all complete messages received so far.
    pub fn recv(&mut self) -> Vec<Msg> {
        let mut buf = [0u8; 65536];
        loop {
            match self.sock.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => self.pending.extend(&buf[..n]),
                Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                Err(e) if e.kind() == ErrorKind::ConnectionReset => break,
                Err(e) => panic!("{e}"),
            }
        }
        let (words, _) = self.pending.as_chunks::<4>();
        let words: Vec<u32> = words.iter().map(|w| u32::from_ne_bytes(*w)).collect();
        let (mut at, mut out) = (0, Vec::new());
        while let Some(&[id, head]) = words.get(at..at + 2) {
            let Some(body) = words.get(at + 2..at + (head >> 18) as usize) else {
                break;
            };
            out.push(msg(id, head & 0xffff, body));
            at += (head >> 18) as usize;
        }
        self.pending.drain(..at * 4);
        out
    }

    /// binds a global through the registry and returns its id.
    pub fn bind(&mut self, registry: u32, name: u32, iface: &str, version: u32) -> u32 {
        let id = self.id();
        let mut body = vec![name];
        body.extend(string(iface));
        body.extend([version, id]);
        self.send(registry, 0, &body);
        id
    }
}

pub fn send_with_fd(sock: &UnixStream, bytes: &[u8], fd: RawFd) {
    unsafe {
        let mut iov = libc::iovec {
            iov_base: bytes.as_ptr() as *mut _,
            iov_len: bytes.len(),
        };
        let mut control = [0u64; 4];
        let mut hdr: libc::msghdr = std::mem::zeroed();
        hdr.msg_iov = &mut iov;
        hdr.msg_iovlen = 1;
        hdr.msg_control = control.as_mut_ptr().cast();
        hdr.msg_controllen = libc::CMSG_SPACE(4) as usize;
        let cmsg = libc::CMSG_FIRSTHDR(&hdr);
        (*cmsg).cmsg_level = libc::SOL_SOCKET;
        (*cmsg).cmsg_type = libc::SCM_RIGHTS;
        (*cmsg).cmsg_len = libc::CMSG_LEN(4) as usize;
        libc::CMSG_DATA(cmsg).cast::<i32>().write_unaligned(fd);
        assert_eq!(
            libc::sendmsg(sock.as_raw_fd(), &hdr, 0),
            bytes.len() as isize
        );
    }
}

pub fn connect(server: &mut Server) -> RawClient {
    let (ours, theirs) = UnixStream::pair().unwrap();
    server.add_client(theirs).unwrap();
    RawClient::new(ours)
}

/// returns after everything pending is handled. the kernel splits `recvmsg` on messages carrying fds,
/// so one turn may not be enough.
pub fn settle(server: &mut Server) {
    while unsafe { zeppelin::asm::zp_core_turn(&mut server.core, 0) } > 0 {
        zeppelin::content::collect(server);
    }
}

pub fn pair() -> (Box<Server>, RawClient) {
    let mut server = Server::new().unwrap();
    let client = connect(&mut server);
    (server, client)
}

/// a SHM pool on `memfd`.
pub struct Shm {
    pub file: std::fs::File,
    pub size: usize,
}

impl Shm {
    pub fn new(size: usize) -> Shm {
        let fd = unsafe { libc::memfd_create(c"zp-test".as_ptr(), libc::MFD_CLOEXEC) };
        assert!(fd >= 0);
        let file = unsafe { std::fs::File::from_raw_fd(fd) };
        file.set_len(size as u64).unwrap();
        Shm { file, size }
    }

    pub fn write(&self, offset: u64, bytes: &[u8]) {
        std::os::unix::fs::FileExt::write_all_at(&self.file, bytes, offset).unwrap();
    }

    #[allow(dead_code)]
    pub fn read(&self, offset: u64, bytes: &mut [u8]) {
        std::os::unix::fs::FileExt::read_exact_at(&self.file, bytes, offset).unwrap();
    }
}

pub const ARGB: u32 = 0;
pub const XRGB: u32 = 1;

/// the client's ids for its registry and all bound globals.
pub struct Ids {
    pub registry: u32,
    pub compositor: u32,
    pub shm: u32,
    pub wm_base: u32,
}

impl RawClient {
    pub fn bind_all(&mut self) -> Ids {
        let registry = self.id();
        self.send(1, 1, &[registry]);
        Ids {
            registry,
            compositor: self.bind(registry, 1, "wl_compositor", 4),
            shm: self.bind(registry, 2, "wl_shm", 1),
            wm_base: self.bind(registry, 3, "xdg_wm_base", 1),
        }
    }

    pub fn surface(&mut self, ids: &Ids) -> u32 {
        let id = self.id();
        self.send(ids.compositor, 0, &[id]);
        id
    }

    pub fn pool(&mut self, ids: &Ids, shm: &Shm) -> u32 {
        let id = self.id();
        self.send_fd(ids.shm, 0, &[id, shm.size as u32], shm.file.as_raw_fd());
        id
    }

    pub fn buffer(&mut self, pool: u32, offset: i32, w: i32, h: i32, format: u32) -> u32 {
        let id = self.id();
        let dims = [offset, w, h, w * 4].map(|v| v as u32);
        self.send(pool, 0, &[id, dims[0], dims[1], dims[2], dims[3], format]);
        id
    }

    pub fn attach(&mut self, surface: u32, buffer: u32) {
        self.send(surface, 1, &[buffer, 0, 0]);
    }

    pub fn damage_buffer(&mut self, surface: u32, x: i32, y: i32, w: i32, h: i32) {
        self.send(surface, 9, &[x, y, w, h].map(|v| v as u32));
    }

    pub fn commit(&mut self, surface: u32) {
        self.send(surface, 6, &[]);
    }
}

/// `wl_display.error`: (nesne, kod).
pub fn error_of(msgs: &[Msg]) -> Option<(u32, u32)> {
    let m = msgs.iter().find(|m| (m.id, m.op) == (1, 0))?;
    Some((m.body[0], m.body[1]))
}

impl RawClient {
    /// the surface of a window whose configure is acknowledged, with no content.
    pub fn window(&mut self, server: &mut Server, ids: &Ids) -> u32 {
        let surface = self.surface(ids);
        let (xdg, top) = (self.id(), self.id());
        self.send(ids.wm_base, 2, &[xdg, surface]);
        self.send(xdg, 1, &[top]);
        self.commit(surface);
        settle(server);
        let configure = self.recv().into_iter().rfind(|m| (m.id, m.op) == (xdg, 0));
        self.send(xdg, 4, &configure.unwrap().body);
        surface
    }
}

impl RawClient {
    /// receives the messages and the fds that come with them.
    pub fn recv_with_fds(&mut self) -> (Vec<Msg>, Vec<OwnedFd>) {
        let mut fds = Vec::new();
        loop {
            let mut buf = [0u8; 65536];
            let mut control = [0u64; 32];
            unsafe {
                let mut iov = libc::iovec {
                    iov_base: buf.as_mut_ptr().cast(),
                    iov_len: buf.len(),
                };
                let mut h: libc::msghdr = std::mem::zeroed();
                h.msg_iov = &mut iov;
                h.msg_iovlen = 1;
                h.msg_control = control.as_mut_ptr().cast();
                h.msg_controllen = size_of_val(&control);
                let n = libc::recvmsg(self.sock.as_raw_fd(), &mut h, libc::MSG_CMSG_CLOEXEC);
                if n <= 0 {
                    break;
                }
                self.feed(&buf[..n as usize]);
                let mut m = libc::CMSG_FIRSTHDR(&h);
                while !m.is_null() {
                    let n = ((*m).cmsg_len - libc::CMSG_LEN(0) as usize) / 4;
                    let data = libc::CMSG_DATA(m).cast::<i32>();
                    fds.extend((0..n).map(|i| OwnedFd::from_raw_fd(data.add(i).read_unaligned())));
                    m = libc::CMSG_NXTHDR(&h, m);
                }
            }
        }
        (self.recv(), fds)
    }
}

/// the whole shared memory file.
pub fn read_all(fd: &OwnedFd) -> Vec<u8> {
    let file = std::fs::File::from(fd.try_clone().unwrap());
    let mut out = vec![0; file.metadata().unwrap().len() as usize];
    std::os::unix::fs::FileExt::read_exact_at(&file, &mut out, 0).unwrap();
    out
}

/// an id representing a program; it is a live process (the test itself).
#[allow(dead_code)]
pub fn program(name: &str) -> zeppelin::identity::Identity {
    zeppelin::identity::Identity {
        program: name.into(),
        ..zeppelin::identity::Identity::of(std::process::id() as i32)
    }
}

/// an empty permission record; if its file is never written, no trace is left.
#[allow(dead_code)]
pub fn asking() -> Option<zeppelin::permit::Permits> {
    let name = format!("zp-permits-{}/none/p.json", std::process::id());
    Some(zeppelin::permit::Permits::open(
        &std::env::temp_dir().join(name),
    ))
}

/// answers the prompt on screen by mouse after waiting for its protection time. a step follows.
#[allow(dead_code)]
pub fn answer(s: &mut Server, answer: zeppelin::permit::Answer) {
    std::thread::sleep(std::time::Duration::from_millis(420));
    let at = s.prompt.button_at(answer).expect("soru yok");
    s.with_seat(|seat, s| {
        seat.motion(s, at.0, at.1, 1);
        seat.button(s, 0x110, true, 1);
        seat.button(s, 0x110, false, 1);
    });
}
