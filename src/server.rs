//! socket, client lifetime, `wl_display` and `wl_registry`.

use crate::abi::*;
use crate::activation::{self, Activation};
use crate::asm::*;
use crate::binds::Binds;
use crate::brightness::Brightness;
use crate::capture::{Captures, Source as Shared};
use crate::compose::Scene;
use crate::constraints::Pin;
use crate::content::{self, Watch};
use crate::cursor::Cursors;
use crate::data_device::{self, Board};
use crate::debug::Debug;
use crate::decoration;
use crate::dmabuf::{self, Dmabuf, Importer};
use crate::drag::{self, Drag};
use crate::gamma::Gamma;
use crate::identity::Identity;
use crate::idle::Idle;
use crate::ipc::Ipc;
use crate::label::Labels;
use crate::lock::Lock;
use crate::output::{self, Outputs};
use crate::pacing::Pacing;
use crate::permit::Permits;
use crate::picker::Picker;
use crate::power::Power;
use crate::prompt::Prompt;
use crate::proto::*;
use crate::screens::{OutputId, Overrides};
use crate::seat::{self, Seat};
use crate::shell::Shell;
use crate::toplevels::{self, Toplevels};
use crate::view::View;
use crate::vk::Gpu;
use crate::vk::import::{Imported, VkImporter};
use crate::vk::texture::Texture;
use crate::workspaces::{self, Workspaces};
use crate::x11::X11;
use crate::{layer, popup, region, shm, surface, xdg};
use std::collections::HashMap;
use std::ffi::{CStr, c_char};
use std::fs::File;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, IntoRawFd, OwnedFd};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::ptr;
use std::rc::Rc;
use std::sync::Arc;

/// the `Core::dirty` bit: only the cursor moved.
pub const POINTER: u32 = 4;

/// an interface announced in the registry. its name (number) is its place in the array + 1.
struct Global {
    iface: &'static IfaceDesc,
    version: u32,
    /// sends the first events once bound.
    on_bind: Option<unsafe fn(*mut Client, u32)>,
}

static GLOBALS: [Global; 30] = [
    Global {
        iface: &WL_COMPOSITOR,
        version: 4,
        on_bind: None,
    },
    Global {
        iface: &WL_SHM,
        version: 1,
        on_bind: Some(shm::bind),
    },
    Global {
        iface: &XDG_WM_BASE,
        version: 3,
        on_bind: None,
    },
    // only announced if the GPU can import it; see `is_offered`.
    Global {
        iface: &ZWP_LINUX_DMABUF_V1,
        version: 4,
        on_bind: Some(dmabuf::bind),
    },
    Global {
        iface: &WL_SEAT,
        version: 7,
        on_bind: Some(seat::bind),
    },
    Global {
        iface: &WP_CURSOR_SHAPE_MANAGER_V1,
        version: 1,
        on_bind: None,
    },
    Global {
        iface: &WL_DATA_DEVICE_MANAGER,
        version: 3,
        on_bind: None,
    },
    Global {
        iface: &WL_OUTPUT,
        version: 4,
        on_bind: None, // one per screen, see `output`
    },
    Global {
        iface: &ZXDG_OUTPUT_MANAGER_V1,
        version: 3,
        on_bind: None,
    },
    Global {
        iface: &ZXDG_DECORATION_MANAGER_V1,
        version: 1,
        on_bind: None,
    },
    Global {
        iface: &ORG_KDE_KWIN_SERVER_DECORATION_MANAGER,
        version: 1,
        on_bind: Some(decoration::kde_bind),
    },
    Global {
        iface: &WP_VIEWPORTER,
        version: 1,
        on_bind: None,
    },
    Global {
        iface: &WL_SUBCOMPOSITOR,
        version: 1,
        on_bind: None,
    },
    Global {
        iface: &ZWP_POINTER_CONSTRAINTS_V1,
        version: 1,
        on_bind: None,
    },
    Global {
        iface: &ZWP_RELATIVE_POINTER_MANAGER_V1,
        version: 1,
        on_bind: None,
    },
    Global {
        iface: &ZWP_PRIMARY_SELECTION_DEVICE_MANAGER_V1,
        version: 1,
        on_bind: None,
    },
    Global {
        iface: &XDG_ACTIVATION_V1,
        version: 1,
        on_bind: None,
    },
    Global {
        iface: &ZWLR_LAYER_SHELL_V1,
        version: 4,
        on_bind: None,
    },
    Global {
        iface: &EXT_FOREIGN_TOPLEVEL_LIST_V1,
        version: 1,
        on_bind: Some(toplevels::bind_ext),
    },
    Global {
        iface: &ZWLR_FOREIGN_TOPLEVEL_MANAGER_V1,
        version: 3,
        on_bind: Some(toplevels::bind_wlr),
    },
    Global {
        iface: &EXT_WORKSPACE_MANAGER_V1,
        version: 1,
        on_bind: Some(workspaces::bind),
    },
    Global {
        iface: &EXT_DATA_CONTROL_MANAGER_V1,
        version: 1,
        on_bind: None,
    },
    Global {
        iface: &EXT_OUTPUT_IMAGE_CAPTURE_SOURCE_MANAGER_V1,
        version: 1,
        on_bind: None,
    },
    Global {
        iface: &EXT_IMAGE_COPY_CAPTURE_MANAGER_V1,
        version: 1,
        on_bind: None,
    },
    Global {
        iface: &EXT_FOREIGN_TOPLEVEL_IMAGE_CAPTURE_SOURCE_MANAGER_V1,
        version: 1,
        on_bind: None,
    },
    // only if we drive the screens ourselves.
    Global {
        iface: &ZWLR_OUTPUT_POWER_MANAGER_V1,
        version: 1,
        on_bind: None,
    },
    Global {
        iface: &EXT_SESSION_LOCK_MANAGER_V1,
        version: 1,
        on_bind: None,
    },
    Global {
        iface: &EXT_IDLE_NOTIFIER_V1,
        version: 2,
        on_bind: None,
    },
    Global {
        iface: &ZWP_IDLE_INHIBIT_MANAGER_V1,
        version: 1,
        on_bind: None,
    },
    Global {
        iface: &ZWLR_GAMMA_CONTROL_MANAGER_V1,
        version: 1,
        on_bind: None,
    },
];

/// `core` is the first field: the `*mut Core` from the core is also valid as a `*mut Server`.
#[repr(C)]
pub struct Server {
    pub core: Core,
    serial: u32,
    listener: Option<Box<Listener>>,
    /// all surfaces in creation order.
    pub(crate) surfaces: Vec<*mut Surface>,
    /// textures of dead surfaces. the GPU may still be reading them; they are deleted when it is idle.
    pub(crate) trash: Vec<Trash>,
    pub(crate) dmabuf: Option<Dmabuf>,
    /// the last drawn frames of the screens.
    pub(crate) scenes: Vec<(OutputId, Scene)>,
    /// all client buffers that have an image on the GPU.
    pub(crate) imported: Vec<*mut Buffer>,
    pub pacing: Pacing,
    /// to allow the held layers, see `wake_in`.
    pub(crate) wake: Option<Box<crate::timer::Wake>>,
    /// otherwise windows stack on top of each other in the middle of the screen.
    pub shell: Option<Box<Shell>>,
    /// otherwise clients see no keyboard or mouse.
    pub seat: Option<Box<Seat>>,
    pub binds: Option<Box<Binds>>,
    pub cursors: Cursors,
    pub(crate) clipboard: Board,
    /// the middle-button clipboard.
    pub(crate) primary: Board,
    /// the clipboard managers' devices.
    pub(crate) controls: Vec<(*mut Client, u32)>,
    pub(crate) last_source: u64,
    /// the drag in progress.
    pub(crate) drag: Option<Drag>,
    /// dropped, with data still being transferred.
    pub(crate) dropped: Vec<Drag>,
    pub activation: Activation,
    pub(crate) outputs: Outputs,
    pub power: Power,
    pub gamma: Gamma,
    pub debug: Debug,
    /// screens whose cursor is drawn by the card: their frames are not drawn on.
    pub cursor_planes: Vec<OutputId>,
    /// (format, layout) pairs that can be scanned from the top layer, per screen with a layer.
    pub scanout: Vec<(OutputId, Vec<(u32, u64)>)>,
    /// screens that show the program's buffer directly at the moment.
    pub direct: Vec<OutputId>,
    /// the Vulkan driver to switch to on the next turn; `None` inside means the system's.
    /// `hasvk` ya da `llvmpipe`.
    pub gpu_kind: &'static str,
    pub new_driver: Option<Option<&'static Path>>,
    /// texts on the map.
    pub labels: Labels,
    pub brightness: Brightness,
    /// screens whose frame is ready in the same job but not yet given to the GPU.
    pub composed: Vec<OutputId>,
    pub overrides: Overrides,
    pub lock: Lock,
    pub idle: Idle,
    /// the terminal is elsewhere: we are not driving the screens or the input.
    pub away: bool,
    pub(crate) toplevels_out: Toplevels,
    pub(crate) workspaces_out: Workspaces,
    /// the summary most recently told to the listeners.
    pub(crate) view: Option<View>,
    /// niri-format socket.
    pub ipc: Option<Ipc>,
    /// Ayardaki `prefer-no-csd`.
    pub prefer_no_csd: bool,
    /// programs we started; collected when they end.
    pub children: Vec<i32>,
    /// of these, those started by the user's settings or shortcut: no permission is asked.
    pub trusted: Vec<i32>,
    /// without it, X11 programs don't open.
    pub x11: Option<X11>,
    /// without it nothing is asked, and every request is accepted (tests).
    pub permits: Option<Permits>,
    pub prompt: Prompt,
    pub picker: Picker,
    /// the source the portal may capture without asking, and the moment it was picked.
    pub(crate) picked: Option<(Shared, u64)>,
    pub captures: Captures,
    /// the connected clients' programs.
    identities: HashMap<*mut Client, Identity>,
    /// clients' mouse constraints.
    pub(crate) pins: Vec<Pin>,
    /// the error that ends the loop.
    pub failure: Option<String>,
}

/// what a program needs to connect to us.
#[derive(Clone, Debug, Default)]
pub struct Session {
    /// `WAYLAND_DISPLAY`
    pub socket: String,
    pub display: Option<String>,
    /// `NIRI_SOCKET`
    pub ipc: Option<std::ffi::OsString>,
}

/// GPU resource to be deleted at the start of the next frame.
#[allow(dead_code)] // kept for ownership only
pub(crate) enum Trash {
    Texture(Texture),
    Imported(Rc<Imported>),
    Watch(Box<Watch>),
    /// a resource unrelated to the GPU whose address must live until the event batch ends.
    Held(Box<dyn std::any::Any>),
}

#[repr(C)]
struct Listener {
    source: Source,
    server: *mut Server,
    socket: UnixListener,
    path: PathBuf,
    lock_path: PathBuf,
    /// the lock is kept while the file stays open.
    _lock: File,
    /// space reserved to accept and close a waiting connection when fds run out.
    spare: Option<File>,
}

impl Server {
    pub fn new() -> io::Result<Box<Server>> {
        let epfd = unsafe { libc::epoll_create1(libc::EPOLL_CLOEXEC) };
        if epfd < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Box::new(Server {
            core: Core {
                hooks: Hooks {
                    render: no_render,
                    reap,
                },
                user: ptr::null_mut(),
                clients: ptr::null_mut(),
                epfd,
                quit: 0,
                dirty: 0,
                dead: 0,
                again: 0,
            },
            serial: 0,
            listener: None,
            surfaces: Vec::new(),
            trash: Vec::new(),
            dmabuf: None,
            scenes: Vec::new(),
            imported: Vec::new(),
            pacing: Pacing::Off,
            permits: None,
            prompt: Prompt::default(),
            picker: Picker::default(),
            picked: None,
            captures: Captures::default(),
            identities: HashMap::new(),
            wake: None,
            shell: None,
            seat: None,
            binds: None,
            cursors: Cursors::default(),
            clipboard: Board::clipboard(),
            primary: Board::primary(),
            controls: Vec::new(),
            last_source: 0,
            drag: None,
            dropped: Vec::new(),
            activation: Activation::default(),
            outputs: Outputs::default(),
            power: Power::default(),
            gamma: Gamma::default(),
            debug: Debug::default(),
            cursor_planes: Vec::new(),
            scanout: Vec::new(),
            direct: Vec::new(),
            gpu_kind: "hasvk",
            new_driver: None,
            labels: Labels::default(),
            brightness: Brightness::default(),
            composed: Vec::new(),
            overrides: Overrides::default(),
            lock: Lock::default(),
            idle: Idle::default(),
            away: false,
            toplevels_out: Toplevels::default(),
            workspaces_out: Workspaces::default(),
            view: None,
            ipc: None,
            prefer_no_csd: true,
            children: Vec::new(),
            trusted: Vec::new(),
            x11: None,
            pins: Vec::new(),
            failure: None,
        }))
    }

    /// listens on the given path; if no path, on the first free `zeppelin-N` in `$XDG_RUNTIME_DIR`.
    pub fn listen(&mut self, path: Option<&Path>) -> io::Result<()> {
        let (socket, path, lock_path, lock) = match path {
            Some(path) => bind_socket(path)?,
            None => {
                let dir = std::env::var_os("XDG_RUNTIME_DIR")
                    .ok_or_else(|| io::Error::other("XDG_RUNTIME_DIR is not set"))?;
                (1..=32)
                    .find_map(|n| bind_socket(&Path::new(&dir).join(format!("zeppelin-{n}"))).ok())
                    .ok_or_else(|| io::Error::other("no free socket name"))?
            }
        };
        socket.set_nonblocking(true)?;
        let fd = socket.as_raw_fd();
        let mut listener = Box::new(Listener {
            source: Source { handler: accept },
            server: self,
            socket,
            path,
            lock_path,
            _lock: lock,
            spare: Some(File::open("/dev/null")?),
        });
        self.watch(fd, &mut listener.source)?;
        self.listener = Some(listener);
        Ok(())
    }

    /// unrecoverable error: the loop ends, and the first one is reported.
    pub fn fail(&mut self, error: String) {
        self.failure.get_or_insert(error);
        self.core.quit = 1;
    }

    /// the file name of the listening socket.
    pub fn socket_name(&self) -> &str {
        let path = self.listener.as_ref().map(|l| l.path.as_path());
        path.and_then(Path::file_name)
            .and_then(|n| n.to_str())
            .unwrap_or("")
    }

    /// adds `source` to the loop to be called when it is readable. its address must stay fixed.
    pub fn watch(&mut self, fd: i32, source: *mut Source) -> io::Result<()> {
        let mut ev = libc::epoll_event {
            events: libc::EPOLLIN as u32,
            u64: source as u64,
        };
        match unsafe { libc::epoll_ctl(self.core.epfd, libc::EPOLL_CTL_ADD, fd, &mut ev) } {
            0 => Ok(()),
            _ => Err(io::Error::last_os_error()),
        }
    }

    /// removes an fd added with `watch`.
    pub fn unwatch(&mut self, fd: i32) {
        unsafe { libc::epoll_ctl(self.core.epfd, libc::EPOLL_CTL_DEL, fd, ptr::null_mut()) };
    }

    /// the places where started programs will reach us.
    pub fn session(&self) -> Session {
        Session {
            socket: self.socket_name().into(),
            display: self.x11.as_ref().and_then(X11::display).map(Into::into),
            ipc: self.ipc.as_ref().map(|i| i.path().as_os_str().into()),
        }
    }

    /// a program started on the user's behalf.
    pub fn trust_child(&mut self, pid: i32) {
        self.children.push(pid);
        self.trusted.push(pid);
    }

    /// a motion is in progress: the next frame must also be drawn.
    pub fn is_animating(&self) -> bool {
        self.prompt.is_animating() || self.shell.as_ref().is_some_and(|s| s.is_animating())
    }

    /// a connecting program, as it was when it connected.
    pub fn identity(&self, c: *mut Client) -> &Identity {
        &self.identities[&c]
    }

    /// a connecting program that others count as (tests).
    pub fn identify(&mut self, c: *mut Client, who: Identity) {
        self.identities.insert(c, who);
    }

    /// opens the niri-format socket next to the Wayland socket.
    pub fn open_ipc(&mut self) -> io::Result<()> {
        let path = self.listener.as_ref().map(|l| l.path.clone());
        let mut path = path.ok_or(io::ErrorKind::NotConnected)?.into_os_string();
        path.push(".ipc.sock");
        self.ipc = Some(Ipc::open(self, Path::new(&path))?);
        Ok(())
    }

    pub fn add_client(&mut self, stream: UnixStream) -> io::Result<()> {
        let fd = stream.into_raw_fd();
        let mut client = Client::new(fd, &mut self.core, zp_client_handler)?;
        self.watch(fd, &mut client.source)?;
        client.next = self.core.clients;
        let mut who = Identity::of(client.pid);
        // our children's number is not reused by others until we collect it.
        who.trusted = self.trusted.contains(&client.pid);
        self.core.clients = Box::into_raw(client);
        self.identities.insert(self.core.clients, who);
        Ok(())
    }

    /// one turn of the loop.
    pub fn turn(&mut self, timeout_ms: i32) -> io::Result<()> {
        let turned = check(unsafe { zp_core_turn(&mut self.core, timeout_ms) });
        content::collect(self);
        turned
    }

    /// returns until `core.quit` happens.
    pub fn run(&mut self) -> io::Result<()> {
        check(unsafe { zp_core_run(&mut self.core) })
    }

    pub fn client_count(&self) -> usize {
        let first = unsafe { self.core.clients.as_ref() };
        std::iter::successors(first, |c| unsafe { c.next.as_ref() }).count()
    }

    /// all surfaces in creation order.
    pub fn surfaces(&self) -> &[*mut Surface] {
        &self.surfaces
    }

    /// windows that must be shown on screen, in creation order.
    pub fn toplevels(&self) -> Vec<&xdg::Toplevel> {
        let mapped = self
            .surfaces
            .iter()
            .map(|&s| unsafe { &*s })
            .filter(|s| s.mapped != 0);
        mapped
            .filter_map(|s| unsafe { xdg::toplevel_of(s) })
            .collect()
    }

    /// asks all windows to close.
    pub fn close_toplevels(&mut self) {
        for top in self.toplevels() {
            unsafe { event((*top.surface).client, top.id, ev::xdg_toplevel::CLOSE, &[]) };
        }
    }

    /// turns on dmabuf support. must be called before clients connect.
    pub fn set_importer(&mut self, importer: Box<dyn Importer>) -> io::Result<()> {
        self.dmabuf = Some(Dmabuf::new(importer)?);
        Ok(())
    }

    /// puts a new device in place of the lost one: window contents are carried over. the next
    /// frame draws the whole screen.
    pub fn rebuild_gpu(&mut self, gpu: &Arc<Gpu>) -> Result<(), String> {
        // a `Watch` may be next in the running batch of events: those stay.
        self.trash
            .retain(|t| matches!(t, Trash::Watch(_) | Trash::Held(_)));
        self.invalidate();
        self.with_shell(|shell, server| shell.drop_closing(server));
        self.cursors.clear();
        self.prompt.gpu_lost();
        self.picker.gpu_lost();
        self.lock.gpu_lost();
        self.debug.gpu_lost();
        self.labels.gpu_lost();
        self.captures_lost();
        self.trash
            .retain(|t| matches!(t, Trash::Watch(_) | Trash::Held(_)));
        for surface in self.surfaces.clone() {
            content::rebuild(unsafe { &mut *surface }, gpu)?;
        }
        if self.dmabuf.is_some() {
            let importer = VkImporter::new(gpu).ok_or("the new device cannot import dmabufs")?;
            dmabuf::rebuild(self, Box::new(importer));
        }
        Ok(())
    }

    /// the screen's content is unknown: the next frame draws everywhere.
    pub fn invalidate(&mut self) {
        self.scenes.clear();
    }

    /// deletes dead resources. called when the GPU has no work and no prepared, undelivered frame.
    pub fn empty_trash(&mut self) {
        self.trash.clear();
    }

    /// does a client see this global? sensitive ones are visible too: permission is asked when used.
    fn is_offered(&self, global: &Global) -> bool {
        let is = |list: &[&'static IfaceDesc]| list.iter().any(|&i| ptr::eq(global.iface, i));
        if is(&[&ZWP_LINUX_DMABUF_V1]) {
            self.dmabuf.is_some()
        } else if is(&[&ZWLR_OUTPUT_POWER_MANAGER_V1]) {
            self.power.supported
        } else if is(&[&ZWLR_GAMMA_CONTROL_MANAGER_V1]) {
            self.gamma.supported
        } else if is(&[
            &WL_SEAT,
            &WP_CURSOR_SHAPE_MANAGER_V1,
            &WL_DATA_DEVICE_MANAGER,
            &ZWP_POINTER_CONSTRAINTS_V1,
            &ZWP_RELATIVE_POINTER_MANAGER_V1,
            &ZWP_PRIMARY_SELECTION_DEVICE_MANAGER_V1,
            &XDG_ACTIVATION_V1,
            &EXT_DATA_CONTROL_MANAGER_V1,
        ]) {
            self.seat.is_some()
        } else if is(&[
            &ZXDG_OUTPUT_MANAGER_V1,
            &ZXDG_DECORATION_MANAGER_V1,
            &ORG_KDE_KWIN_SERVER_DECORATION_MANAGER,
            &ZWLR_LAYER_SHELL_V1,
            &EXT_FOREIGN_TOPLEVEL_LIST_V1,
            &ZWLR_FOREIGN_TOPLEVEL_MANAGER_V1,
            &EXT_WORKSPACE_MANAGER_V1,
            &EXT_OUTPUT_IMAGE_CAPTURE_SOURCE_MANAGER_V1,
            &EXT_IMAGE_COPY_CAPTURE_MANAGER_V1,
            &EXT_FOREIGN_TOPLEVEL_IMAGE_CAPTURE_SOURCE_MANAGER_V1,
            &EXT_SESSION_LOCK_MANAGER_V1,
            &EXT_IDLE_NOTIFIER_V1,
            &ZWP_IDLE_INHIBIT_MANAGER_V1,
        ]) {
            self.shell.is_some()
        } else {
            true
        }
    }

    pub fn next_serial(&mut self) -> u32 {
        self.serial = self.serial.wrapping_add(1);
        self.serial
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        while let Some(client) = unsafe { self.core.clients.as_mut() } {
            self.core.clients = client.next;
            unsafe { free_client(client) };
        }
        if let Some(l) = &self.listener {
            let _ = std::fs::remove_file(&l.path);
            let _ = std::fs::remove_file(&l.lock_path);
        }
        unsafe { libc::close(self.core.epfd) };
    }
}

fn check(result: i32) -> io::Result<()> {
    if result < 0 {
        Err(io::Error::from_raw_os_error(-result))
    } else {
        Ok(())
    }
}

/// if it gets the lock, removes the socket left by a dead process and binds in its place.
fn bind_socket(path: &Path) -> io::Result<(UnixListener, PathBuf, PathBuf, File)> {
    let mut lock_path = path.as_os_str().to_owned();
    lock_path.push(".lock");
    let lock = File::create(&lock_path)?;
    lock.try_lock().map_err(io::Error::other)?;
    let _ = std::fs::remove_file(path);
    Ok((
        UnixListener::bind(path)?,
        path.into(),
        lock_path.into(),
        lock,
    ))
}

unsafe extern "C" fn no_render(core: *mut Core) {
    unsafe { (*core).dirty = 0 };
}

unsafe extern "C" fn accept(source: *mut Source, _events: u32) {
    let listener = unsafe { &mut *source.cast::<Listener>() };
    let server = unsafe { &mut *listener.server };
    let socket = listener.socket.as_raw_fd();
    let accept = || unsafe {
        let flags = libc::SOCK_CLOEXEC | libc::SOCK_NONBLOCK;
        libc::accept4(socket, ptr::null_mut(), ptr::null_mut(), flags)
    };
    let fd = accept();
    if fd < 0 {
        let error = io::Error::last_os_error();
        if matches!(error.raw_os_error(), Some(libc::EMFILE | libc::ENFILE)) {
            // left queued, epoll would wake up forever.
            listener.spare = None;
            let fd = accept();
            if fd >= 0 {
                unsafe { libc::close(fd) };
            }
            listener.spare = File::open("/dev/null").ok();
            eprintln!("zeppelin: client refused: {error}");
        }
        return;
    }
    let stream = UnixStream::from(unsafe { OwnedFd::from_raw_fd(fd) });
    if let Err(e) = server.add_client(stream) {
        eprintln!("zeppelin: cannot accept client: {e}");
    }
}

/// unlinks dead clients from the chain and frees them.
unsafe extern "C" fn reap(core: *mut Core) {
    unsafe {
        let mut link = &raw mut (*core).clients;
        while !(*link).is_null() {
            let client = *link;
            if (*client).state == 0 {
                link = &raw mut (*client).next;
                continue;
            }
            *link = (*client).next;
            free_client(client);
        }
    }
}

/// drops all the client's objects, then itself. the order doesn't matter, since objects hold each other
/// alive with reference counts.
unsafe fn free_client(client: *mut Client) {
    unsafe {
        server_of(client).with_seat(|seat, _| seat.forget_client(client));
        server_of(client).pins.retain(|p| p.client != client);
        server_of(client).identities.remove(&client);
        server_of(client).captures.forget_client(client);
        if server_of(client).prompt.forget_client(client) {
            server_of(client).core.dirty = 1;
        }
        drag::forget_client(server_of(client), client);
        server_of(client).clipboard.forget_client(client);
        server_of(client).primary.forget_client(client);
        server_of(client).controls.retain(|d| d.0 != client);
        server_of(client).outputs.forget_client(client);
        dmabuf::forget_client(server_of(client), client);
        server_of(client).power.forget_client(client);
        crate::gamma::forget_client(server_of(client), client);
        server_of(client).idle.forget_client(client);
        crate::lock::forget_client(server_of(client), client);
        server_of(client).toplevels_out.forget_client(client);
        server_of(client).workspaces_out.forget_client(client);
        (*client).state = 1; // nothing more is written
        let server_ids = SERVER_IDS..SERVER_IDS + (*client).server_slots;
        for id in (1..=(*client).max_id).chain(server_ids) {
            let Some(object) = zp_object_get(client, id).as_mut() else {
                continue;
            };
            if ptr::eq(object.iface, &WL_SURFACE) {
                surface::free(object.data as *mut Surface);
            } else if ptr::eq(object.iface, &WL_BUFFER) {
                zp_buffer_destroy(client, id, ptr::null());
            } else if ptr::eq(object.iface, &WL_SHM_POOL) {
                shm::free_pool(object.data);
            } else if ptr::eq(object.iface, &WL_DATA_SOURCE)
                || ptr::eq(object.iface, &ZWP_PRIMARY_SELECTION_SOURCE_V1)
                || ptr::eq(object.iface, &EXT_DATA_CONTROL_SOURCE_V1)
            {
                data_device::free_source(object.data);
            } else if ptr::eq(object.iface, &ZWP_LINUX_BUFFER_PARAMS_V1) {
                dmabuf::free_params(object.data);
            } else if ptr::eq(object.iface, &XDG_ACTIVATION_TOKEN_V1) {
                activation::free_token(object.data);
            } else if ptr::eq(object.iface, &XDG_POSITIONER) {
                popup::free_positioner(object.data);
            } else if ptr::eq(object.iface, &ZWLR_LAYER_SURFACE_V1) {
                layer::free(server_of(client), object.data);
            } else if ptr::eq(object.iface, &WL_REGION) {
                region::free(object.data);
            } else if ptr::eq(object.iface, &XDG_SURFACE) {
                xdg::free(object.data);
            }
        }
        drop(Box::from_raw(client));
    }
}

/// the server `c` is connected to.
///
/// # Safety
/// `c` must be the client of a live `Server`.
pub unsafe fn server_of<'a>(c: *mut Client) -> &'a mut Server {
    unsafe { &mut *(*c).core.cast::<Server>() }
}

/// puts the new object in the table; if the id is not valid, reports an error to the client.
///
/// # Safety
/// `c` must be valid; `data` must be of the type `iface` expects.
pub unsafe fn add_object(
    c: *mut Client,
    id: u32,
    iface: &'static IfaceDesc,
    version: u32,
    data: u64,
) -> Result<(), i32> {
    if unsafe { zp_object_add(c, id, iface, version, data) }.is_null() {
        return Err(unsafe { zp_post_error(c, 1, INVALID_OBJECT, c"invalid new id".as_ptr()) });
    }
    Ok(())
}

/// puts an object in the table under the id the server picked. `None` if there is no room.
///
/// # Safety
/// same as `add_object`.
pub unsafe fn add_server_object(
    c: *mut Client,
    iface: &'static IfaceDesc,
    version: u32,
    data: u64,
) -> Option<u32> {
    unsafe {
        let slots = (*c).objects.add(MAX_OBJECTS);
        let used = (*c).server_slots;
        let free = (0..used).find(|&i| (*slots.add(i as usize)).iface.is_null());
        let index = free.unwrap_or(used);
        if index as usize >= MAX_OBJECTS {
            return None;
        }
        (*c).server_slots = used.max(index + 1);
        *slots.add(index as usize) = Object {
            iface,
            data,
            version,
            flags: 0,
        };
        Some(SERVER_IDS + index)
    }
}

/// sends an event. returns `false` if the client is dead or its buffer is full, and the fd in the argument
/// stays with the caller; the death is marked in the core.
///
/// # Safety
/// `args` must hold as many items as the signature has arguments, all valid pointers.
pub unsafe fn event(c: *mut Client, id: u32, ev: (u16, &CStr), args: &[Arg]) -> bool {
    debug_assert_eq!(ev.1.count_bytes(), args.len());
    unsafe { zp_event(c, id, ev.0 as u32, ev.1.as_ptr(), args.as_ptr()) == 0 }
}

impl From<u32> for Arg {
    fn from(v: u32) -> Arg {
        Arg {
            v: v as u64,
            len: 0,
        }
    }
}

impl From<i32> for Arg {
    fn from(v: i32) -> Arg {
        Arg {
            v: v as u32 as u64,
            len: 0,
        }
    }
}

impl From<&CStr> for Arg {
    fn from(s: &CStr) -> Arg {
        Arg {
            v: s.as_ptr() as u64,
            len: s.to_bytes_with_nul().len() as u64,
        }
    }
}

pub(crate) unsafe extern "C" fn display_sync(c: *mut Client, _id: u32, args: *const Arg) -> i32 {
    unsafe {
        let callback = (*args).v as u32;
        if let Err(e) = add_object(c, callback, &WL_CALLBACK, 1, 0) {
            return e;
        }
        let serial = server_of(c).next_serial();
        event(c, callback, ev::wl_callback::DONE, &[serial.into()]);
        zp_object_remove(c, callback);
    }
    0
}

pub(crate) unsafe extern "C" fn display_get_registry(
    c: *mut Client,
    _id: u32,
    args: *const Arg,
) -> i32 {
    unsafe {
        let registry = (*args).v as u32;
        if let Err(e) = add_object(c, registry, &WL_REGISTRY, 1, 0) {
            return e;
        }
        for (i, g) in GLOBALS.iter().enumerate() {
            if ptr::eq(g.iface, &WL_OUTPUT) || !server_of(c).is_offered(g) {
                continue;
            }
            let name = i as u32 + 1;
            let iface = CStr::from_ptr(g.iface.name);
            let args = [name.into(), iface.into(), g.version.into()];
            event(c, registry, ev::wl_registry::GLOBAL, &args);
        }
        // screens last: clients (noctalia) need the services they ask per screen to be seen first.
        server_of(c).outputs.announce(c, registry);
    }
    0
}

pub(crate) unsafe extern "C" fn registry_bind(c: *mut Client, id: u32, args: *const Arg) -> i32 {
    unsafe {
        let args = &*args.cast::<[Arg; 4]>();
        let iface = CStr::from_ptr(args[1].v as *const c_char);
        let version = args[2].v as u32;
        let output = output::named(args[0].v as u32);
        if let Some(output) = output.filter(|&o| server_of(c).outputs.existed(o)) {
            if iface != CStr::from_ptr(WL_OUTPUT.name) || !(1..=4).contains(&version) {
                return zp_post_error(c, id, INVALID_OBJECT, c"invalid global".as_ptr());
            }
            let new_id = args[3].v as u32;
            if let Err(e) = add_object(c, new_id, &WL_OUTPUT, version, 0) {
                return e;
            }
            output::bind(c, new_id, output);
            return 0;
        }
        let global = GLOBALS
            .get((args[0].v as usize).wrapping_sub(1))
            .filter(|g| {
                CStr::from_ptr(g.iface.name) == iface
                    && !ptr::eq(g.iface, &WL_OUTPUT)
                    && (1..=g.version).contains(&version)
                    && server_of(c).is_offered(g)
            });
        let Some(global) = global else {
            return zp_post_error(c, id, INVALID_OBJECT, c"invalid global".as_ptr());
        };
        let new_id = args[3].v as u32;
        if let Err(e) = add_object(c, new_id, global.iface, version, 0) {
            return e;
        }
        if let Some(on_bind) = global.on_bind {
            on_bind(c, new_id);
        }
    }
    0
}
