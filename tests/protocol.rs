//! event loop, socket and registry.

mod common;

use common::*;
use proptest::prelude::*;
use std::io::{ErrorKind, Write};
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::sync::atomic::{AtomicBool, Ordering};
use zeppelin::server::Server;

/// `wl_callback.done`; the serial number isn't compared.
fn is_done(m: &Msg, id: u32) -> bool {
    (m.id, m.op, m.body.len()) == (id, 0, 1)
}

/// things served without a screen, input or GPU.
const WANT: [(u32, &str, u32); 5] = [
    (1, "wl_compositor", 4),
    (2, "wl_shm", 1),
    (3, "xdg_wm_base", 3),
    (12, "wp_viewporter", 1),
    (13, "wl_subcompositor", 1),
];

#[test]
fn registry_lists_globals() {
    let (mut s, mut c) = pair();
    c.send(1, 1, &[2]);
    c.send(1, 0, &[3]);
    s.turn(0).unwrap();
    let m = c.recv();
    let globals: Vec<_> = m[..WANT.len()]
        .iter()
        .map(|m| {
            assert_eq!((m.id, m.op), (2, 0));
            (
                m.body[0],
                read_string(&m.body[1..]),
                *m.body.last().unwrap(),
            )
        })
        .collect();
    assert_eq!(globals, WANT.map(|(n, i, v)| (n, i.to_string(), v)));
    assert!(is_done(&m[WANT.len()], 3));
    assert_eq!(m[WANT.len() + 1..], [delete_id(3)]);
}

#[test]
fn message_split_across_reads() {
    let (mut s, mut c) = pair();
    let bytes = encode(1, 0, &[2]);
    c.sock.write_all(&bytes[..5]).unwrap();
    s.turn(0).unwrap();
    assert_eq!(c.recv(), []);
    c.sock.write_all(&bytes[5..]).unwrap();
    s.turn(0).unwrap();
    assert!(is_done(&c.recv()[0], 2));
}

#[test]
fn many_messages_in_one_burst() {
    let (mut s, mut c) = pair();
    let burst: Vec<u8> = (0..5000).flat_map(|_| encode(1, 0, &[2])).collect();
    let mut got = 0;
    let mut sent = 0;
    while got < 10_000 {
        match c.sock.write(&burst[sent..]) {
            Ok(n) => sent += n,
            Err(e) => assert_eq!(e.kind(), ErrorKind::WouldBlock),
        }
        s.turn(0).unwrap();
        got += c.recv().len();
        assert_eq!(s.client_count(), 1);
    }
}

#[test]
fn bad_header_does_not_hurt_others() {
    for size in [0u32, 3, 7, 10, 4100, 0xfffc] {
        let (mut s, mut bad) = pair();
        let mut good = connect(&mut s);
        let words = [1u32, size << 16];
        bad.sock
            .write_all(&words.map(u32::to_ne_bytes).concat())
            .unwrap();
        good.send(1, 0, &[2]);
        s.turn(0).unwrap();
        assert_eq!(error_of(&bad.recv()), Some((1, 1)), "boyut {size}");
        assert_eq!(s.client_count(), 1);
        assert!(is_done(&good.recv()[0], 2));
    }
}

#[test]
fn unknown_object_posts_error() {
    let (mut s, mut c) = pair();
    c.send(99, 0, &[]);
    s.turn(0).unwrap();
    assert_eq!(error_of(&c.recv()), Some((1, 0)));
    assert_eq!(s.client_count(), 0);
}

#[test]
fn unknown_opcode_posts_error() {
    let (mut s, mut c) = pair();
    c.send(1, 2, &[]);
    s.turn(0).unwrap();
    assert_eq!(error_of(&c.recv()), Some((1, 1)));
}

#[test]
fn bind_checks_name_and_version() {
    for (name, iface, version) in [
        (1, "wl_compositor", 5),
        (1, "wl_compositor", 0),
        (1, "wl_shm", 1),
        (0, "wl_compositor", 1),
        (4, "wl_compositor", 1),
    ] {
        let (mut s, mut c) = pair();
        c.send(1, 1, &[2]);
        c.next_id = 3;
        c.bind(2, name, iface, version);
        s.turn(0).unwrap();
        assert_eq!(s.client_count(), 0, "{name} {iface} {version}");
    }
}

#[test]
fn reused_new_id_is_an_error() {
    let (mut s, mut c) = pair();
    c.send(1, 1, &[2]);
    c.send(1, 1, &[2]);
    s.turn(0).unwrap();
    assert_eq!(error_of(&c.recv()), Some((1, 0)));
}

#[test]
fn dead_client_leaks_no_fds() {
    let count = || std::fs::read_dir("/proc/self/fd").unwrap().count();
    let (mut s, _keep) = pair();
    let null = std::fs::File::open("/dev/null").unwrap();
    s.turn(0).unwrap();
    let before = count();
    for _ in 0..100 {
        let c = connect(&mut s);
        send_with_fd(&c.sock, &encode(1, 0, &[2])[..6], null.as_raw_fd());
        s.turn(0).unwrap();
        drop(c);
        s.turn(0).unwrap();
        assert_eq!(s.client_count(), 1);
    }
    assert_eq!(count(), before);
}

#[test]
fn client_that_never_reads_is_dropped() {
    let (mut s, mut c) = pair();
    let burst: Vec<u8> = (0..200_000).flat_map(|_| encode(1, 0, &[2])).collect();
    let mut sent = 0;
    while s.client_count() == 1 {
        match c.sock.write(&burst[sent..]) {
            Ok(n) => sent += n,
            Err(e) => assert!(matches!(
                e.kind(),
                ErrorKind::WouldBlock | ErrorKind::BrokenPipe
            )),
        }
        assert!(sent < burst.len(), "client did not drop");
        s.turn(0).unwrap();
    }
}

#[test]
fn blocked_output_resumes() {
    // when the socket fills, the rest of the output finishes with EPOLLOUT.
    let (mut s, mut c) = pair();
    let mut asked = 0;
    let burst: Vec<u8> = (0..200).flat_map(|_| encode(1, 0, &[2])).collect();
    while unsafe { (*s.core.clients).pollout } == 0 {
        c.sock.write_all(&burst).unwrap();
        asked += 200;
        s.turn(0).unwrap();
        assert_eq!(s.client_count(), 1);
    }
    let mut got = 0;
    while got < asked * 2 {
        let n = c.recv().len();
        s.turn(0).unwrap();
        assert!(n > 0 || got == 0);
        got += n;
    }
    assert_eq!(unsafe { (*s.core.clients).pollout }, 0);
}

struct Globals(Vec<(String, u32)>);

impl wayland_client::Dispatch<wayland_client::protocol::wl_registry::WlRegistry, ()> for Globals {
    fn event(
        state: &mut Self,
        _: &wayland_client::protocol::wl_registry::WlRegistry,
        event: wayland_client::protocol::wl_registry::Event,
        _: &(),
        _: &wayland_client::Connection,
        _: &wayland_client::QueueHandle<Self>,
    ) {
        use wayland_client::protocol::wl_registry::Event;
        if let Event::Global {
            interface, version, ..
        } = event
        {
            state.0.push((interface, version));
        }
    }
}

#[test]
fn real_client_sees_globals() {
    static STOP: AtomicBool = AtomicBool::new(false);
    let path = std::env::temp_dir().join(format!("zp-test-{}", std::process::id()));
    let (tx, rx) = std::sync::mpsc::channel();
    let server = std::thread::spawn({
        let path = path.clone();
        move || {
            let mut s = Server::new().unwrap();
            s.listen(Some(&path)).unwrap();
            tx.send(()).unwrap();
            while !STOP.load(Ordering::Relaxed) {
                s.turn(10).unwrap();
            }
        }
    });
    rx.recv().unwrap();
    let stream = UnixStream::connect(&path).unwrap();
    let conn = wayland_client::Connection::from_socket(stream).unwrap();
    let mut queue = conn.new_event_queue();
    let mut globals = Globals(Vec::new());
    conn.display().get_registry(&queue.handle(), ());
    queue.roundtrip(&mut globals).unwrap();
    STOP.store(true, Ordering::Relaxed);
    server.join().unwrap();
    assert_eq!(globals.0.len(), WANT.len());
    assert!(globals.0.contains(&("wl_compositor".into(), 4)));
    assert!(!path.exists(), "socket must be removed on close");
}

#[test]
fn second_server_does_not_steal_the_socket() {
    let path = std::env::temp_dir().join(format!("zp-test-{}", std::process::id()));
    let mut a = Server::new().unwrap();
    a.listen(Some(&path)).unwrap();
    let mut b = Server::new().unwrap();
    assert!(b.listen(Some(&path)).is_err());
    drop(b);
    assert!(path.exists());
}

proptest! {
    #[test]
    fn random_bytes_never_crash(bytes in proptest::collection::vec(any::<u8>(), 0..4096)) {
        let (mut s, mut c) = pair();
        c.sock.write_all(&bytes).unwrap();
        for _ in 0..4 { s.turn(0).unwrap(); }
    }

    /// a valid header, random messages as body.
    #[test]
    fn random_messages_never_crash(
        msgs in proptest::collection::vec(
            (0..8u32, 0..12u32, proptest::collection::vec(
                prop_oneof![0..12u32, any::<u32>()], 0..8)), 0..40)
    ) {
        let (mut s, mut c) = pair();
        c.send(1, 1, &[2]);
        c.next_id = 3;
        c.bind(2, 1, "wl_compositor", 4);
        c.bind(2, 2, "wl_shm", 1);
        c.bind(2, 3, "xdg_wm_base", 1);
        for (id, op, body) in msgs {
            let _ = c.sock.write_all(&encode(id, op, &body));
            s.turn(0).unwrap();
        }
    }
}

/// a frame is needed after drawing to clean up a dead client's place; the loop must not wait for an event for it.
#[test]
fn dead_window_is_redrawn_without_another_event() {
    use zeppelin::abi::Core;
    static RENDERS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    unsafe extern "C" fn count(core: *mut Core) {
        unsafe { (*core).dirty = 0 };
        RENDERS.fetch_add(1, Ordering::Relaxed);
    }
    let (mut s, mut c) = pair();
    s.core.hooks.render = count;
    let ids = c.bind_all();
    c.surface(&ids);
    settle(&mut s);
    let before = RENDERS.load(Ordering::Relaxed);
    drop(c);
    s.turn(0).unwrap();
    let start = std::time::Instant::now();
    s.turn(2000).unwrap();
    assert!(start.elapsed().as_millis() < 1000, "loop slept");
    assert_eq!(RENDERS.load(Ordering::Relaxed), before + 1);
    // it doesn't spin afterwards.
    let start = std::time::Instant::now();
    s.turn(50).unwrap();
    assert!(start.elapsed().as_millis() >= 45, "loop is spinning idle");
}

#[test]
fn running_out_of_fds_does_not_spin() {
    let path = std::env::temp_dir().join(format!("zp-test-{}", std::process::id()));
    let mut s = Server::new().unwrap();
    s.listen(Some(&path)).unwrap();
    let waiting: Vec<_> = (0..4)
        .map(|_| UnixStream::connect(&path).unwrap())
        .collect();
    // no new fd can be opened after this.
    let used = std::fs::read_dir("/proc/self/fd").unwrap().count() as u64 - 1;
    let limit = libc::rlimit {
        rlim_cur: used,
        rlim_max: used,
    };
    assert_eq!(unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &limit) }, 0);
    for _ in 0..8 {
        s.turn(0).unwrap();
    }
    let start = std::time::Instant::now();
    s.turn(50).unwrap();
    assert!(start.elapsed().as_millis() >= 45, "loop is spinning idle");
    assert_eq!(s.client_count(), 0);
    // pending ones don't hang: their connections close.
    for mut w in waiting {
        assert_eq!(std::io::Read::read(&mut w, &mut [0u8; 8]).unwrap(), 0);
    }
}
