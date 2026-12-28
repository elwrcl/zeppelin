//! X11 apps: we open the socket and start `xwayland-satellite` on the first connection.
//! it translates X11 to Wayland; for Zeppelin it is an ordinary client.

use crate::abi::Source;
use crate::binds::{notify, start_with};
use crate::server::{Server, Session};
use std::ffi::OsString;
use std::fs::{self, OpenOptions};
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::linux::net::SocketAddrExt;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::net::{SocketAddr, UnixListener};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const DISPLAYS: std::ops::RangeInclusive<u32> = 1..=32;
/// given up if it closes this many times in this period.
const GIVE_UP: (usize, Duration) = (3, Duration::from_secs(30));

/// the well-known X11 places; tests change them.
#[derive(Clone, Debug)]
pub struct Places {
    /// directory of the `.XN-lock` files.
    pub locks: PathBuf,
    /// `XN` soketlerinin dizini.
    pub sockets: PathBuf,
}

impl Default for Places {
    fn default() -> Places {
        Places {
            locks: "/tmp".into(),
            sockets: "/tmp/.X11-unix".into(),
        }
    }
}

#[repr(C)]
struct Doorbell {
    source: Source,
    server: *mut Server,
}

pub struct X11 {
    /// the address must stay fixed: epoll carries it.
    bell: Box<Doorbell>,
    display: String,
    program: String,
    lock: PathBuf,
    /// the socket in the file system; `None` if it couldn't be opened.
    path: Option<PathBuf>,
    /// the abstract socket and the file socket if any.
    sockets: Vec<OwnedFd>,
    child: Option<i32>,
    exits: Vec<Instant>,
}

/// takes the lock. takes over a lock left by a dead process.
fn take_lock(path: &Path) -> io::Result<()> {
    for _ in 0..2 {
        let new = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o444)
            .open(path);
        match new {
            Ok(mut f) => return writeln!(f, "{:>10}", std::process::id()),
            Err(e) if e.kind() != io::ErrorKind::AlreadyExists => return Err(e),
            Err(_) => {}
        }
        let mut text = String::new();
        // one that can't be read or is half-written belongs to someone.
        fs::File::open(path)?.take(32).read_to_string(&mut text)?;
        let pid: i32 = text.trim().parse().map_err(io::Error::other)?;
        let alive = pid <= 0 || unsafe { libc::kill(pid, 0) } == 0;
        if alive || io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH) {
            break;
        }
        fs::remove_file(path)?;
    }
    Err(io::ErrorKind::AddrInUse.into())
}

/// can the socket directory be trusted? if not, opens it.
fn safe_dir(dir: &Path) -> bool {
    if fs::DirBuilder::new().mode(0o1777).create(dir).is_ok() {
        // the umask may have clipped the bits.
        let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o1777));
    }
    let me = unsafe { libc::geteuid() };
    fs::symlink_metadata(dir).is_ok_and(|m| m.is_dir() && [0, me].contains(&m.uid()))
}

struct Seats {
    n: u32,
    lock: PathBuf,
    path: Option<PathBuf>,
    sockets: Vec<OwnedFd>,
}

/// reserves screen number `n`.
fn claim(places: &Places, n: u32) -> io::Result<Seats> {
    let lock = places.locks.join(format!(".X{n}-lock"));
    take_lock(&lock)?;
    let path = places.sockets.join(format!("X{n}"));
    let name = path.to_string_lossy().into_owned();
    let address = SocketAddr::from_abstract_name(name)?;
    let bound = UnixListener::bind_addr(&address).inspect_err(|_| {
        let _ = fs::remove_file(&lock);
    })?;
    let mut sockets = vec![OwnedFd::from(bound)];
    let mut file = None;
    if safe_dir(&places.sockets) {
        let _ = fs::remove_file(&path); // the lock is ours: the socket was left by a dead one
        if let Ok(l) = UnixListener::bind(&path) {
            sockets.push(l.into());
            file = Some(path);
        }
    }
    Ok(Seats {
        n,
        lock,
        path: file,
        sockets,
    })
}

/// is the program installed and can it take the sockets from outside?
fn supported(program: &str) -> bool {
    let run = Command::new(program)
        .arg("--test-listenfd-support")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    run.is_ok_and(|s| s.success())
}

impl X11 {
    /// starts listening on the first free screen number.
    pub fn open(server: &mut Server, program: &str, places: &Places) -> Result<X11, String> {
        if !supported(program) {
            return Err(format!("{program} not found, X11 apps will not work"));
        }
        let seats = DISPLAYS
            .into_iter()
            .find_map(|n| claim(places, n).ok())
            .ok_or("no free X11 display, X11 apps will not work")?;
        let mut x11 = X11 {
            bell: Box::new(Doorbell {
                source: Source { handler: ring },
                server,
            }),
            display: format!(":{}", seats.n),
            program: program.into(),
            lock: seats.lock,
            path: seats.path,
            sockets: seats.sockets,
            child: None,
            exits: Vec::new(),
        };
        x11.listen(server).map_err(|e| format!("X11 socket: {e}"))?;
        Ok(x11)
    }

    /// the `DISPLAY` value.
    /// `None` if given up.
    pub fn display(&self) -> Option<&str> {
        (!self.sockets.is_empty()).then_some(&self.display)
    }

    pub fn is_running(&self) -> bool {
        self.child.is_some()
    }

    fn listen(&mut self, server: &mut Server) -> io::Result<()> {
        for s in &self.sockets {
            server.watch(s.as_raw_fd(), &mut self.bell.source)?;
        }
        Ok(())
    }

    /// an X11 program wants to connect. satellite accepts the connection.
    fn start(&mut self, server: &mut Server) {
        for s in &self.sockets {
            server.unwatch(s.as_raw_fd());
        }
        if self.child.is_some() {
            return;
        }
        let fds: Vec<i32> = self.sockets.iter().map(|s| s.as_raw_fd()).collect();
        let mut argv: Vec<OsString> =
            vec![self.program.clone().into(), self.display.clone().into()];
        for fd in &fds {
            argv.extend(["-listenfd".into(), fd.to_string().into()]);
        }
        let session = Session {
            display: None,
            ..server.session()
        };
        match start_with(&argv, &session, &[], &fds) {
            Ok(pid) => self.child = pid,
            Err(e) => self.stop(&e),
        }
    }

    /// closes the sockets: waiting X11 programs must not hang.
    fn stop(&mut self, why: &str) {
        self.sockets.clear();
        self.release();
        notify(why);
    }

    fn release(&mut self) {
        let _ = fs::remove_file(&self.lock);
        if let Some(p) = self.path.take() {
            let _ = fs::remove_file(p);
        }
    }

    /// if the child that ended was satellite, `true`; it starts again on the next connection.
    pub fn child_exited(&mut self, server: &mut Server, pid: i32) -> bool {
        if self.child != Some(pid) {
            return false;
        }
        self.child = None;
        let now = Instant::now();
        let (limit, window) = GIVE_UP;
        self.exits.retain(|&t| now - t < window);
        self.exits.push(now);
        if self.exits.len() >= limit {
            self.stop("xwayland-satellite keeps crashing, X11 apps will not work");
        } else if let Err(e) = self.listen(server) {
            self.stop(&format!("X11 socket: {e}"));
        }
        true
    }

    pub(crate) fn child(&self) -> Option<i32> {
        self.child
    }
}

impl Drop for X11 {
    fn drop(&mut self) {
        if let Some(pid) = self.child {
            unsafe { libc::kill(pid, libc::SIGTERM) };
        }
        if !self.sockets.is_empty() {
            self.release();
        }
    }
}

unsafe extern "C" fn ring(source: *mut Source, _events: u32) {
    let server = unsafe { &mut *(*source.cast::<Doorbell>()).server };
    if let Some(mut x11) = server.x11.take() {
        x11.start(server);
        server.x11 = Some(x11);
    }
}
