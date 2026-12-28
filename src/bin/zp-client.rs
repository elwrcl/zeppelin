//! dmabuf test client: sends frames it drew on the gpu without copying.
//! produces two-plane frames like decoded video in NV12 mode.

use ash::{khr, vk};
use std::os::fd::{AsFd, FromRawFd, OwnedFd};
use std::sync::Arc;
use std::time::Instant;
use wayland_client::globals::{GlobalListContents, registry_queue_init};
use wayland_client::protocol::{
    wl_buffer, wl_callback, wl_compositor, wl_pointer, wl_registry, wl_seat, wl_surface,
};
use wayland_client::{Connection, Dispatch, QueueHandle, delegate_noop};
use wayland_protocols::wp::linux_dmabuf::zv1::client::{
    zwp_linux_buffer_params_v1::{self as params, ZwpLinuxBufferParamsV1},
    zwp_linux_dmabuf_v1::ZwpLinuxDmabufV1,
};
use wayland_protocols::wp::pointer_constraints::zv1::client::{
    zwp_locked_pointer_v1::ZwpLockedPointerV1,
    zwp_pointer_constraints_v1::{Lifetime, ZwpPointerConstraintsV1},
};
use wayland_protocols::xdg::shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base};
use zeppelin::dmabuf::{NV12, XRGB8888};
use zeppelin::vk::export::Exported;
use zeppelin::vk::{Draw, Gpu, GpuKind, PIPE_SOLID, Pass, Push, Target};

const SIZE: (u32, u32) = (640, 360);
const USAGE: &str = "usage: zp-client [--format xrgb|nv12] [--modifier linear|x|y] [--frames N] [--heavy LAYERS] [--lock pointer]";

struct Options {
    format: u32,
    modifier: u64,
    frames: u64,
    heavy: usize,
    /// Fareyi kilitle.
    lock: bool,
}

fn parse() -> Result<Options, String> {
    let mut o = Options {
        format: XRGB8888,
        modifier: 0x100_0000_0000_0002,
        frames: 0,
        heavy: 0,
        lock: false,
    };
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        let value = args.next().ok_or(USAGE)?;
        match (arg.as_str(), value.as_str()) {
            ("--format", "xrgb") => o.format = XRGB8888,
            ("--format", "nv12") => o.format = NV12,
            ("--modifier", "linear") => o.modifier = 0,
            ("--modifier", "x") => o.modifier = 0x100_0000_0000_0001,
            ("--modifier", "y") => o.modifier = 0x100_0000_0000_0002,
            ("--frames", n) => o.frames = n.parse().map_err(|_| USAGE)?,
            ("--lock", "pointer") => o.lock = true,
            ("--heavy", n) => o.heavy = n.parse().map_err(|_| USAGE)?,
            _ => return Err(USAGE.into()),
        }
    }
    Ok(o)
}

#[derive(Default)]
struct State {
    configured: bool,
    frame_due: bool,
    closed: bool,
    /// buffers the compositor holds.
    busy: [bool; 3],
}

/// a frame with its own command buffer and exportable semaphore.
struct Slot {
    image: Exported,
    buffer: wl_buffer::WlBuffer,
    cmd: vk::CommandBuffer,
    drawn: vk::Semaphore,
}

fn main() -> Result<(), String> {
    let o = parse()?;
    let conn = Connection::connect_to_env().map_err(|e| e.to_string())?;
    let (globals, mut queue) = registry_queue_init::<State>(&conn).map_err(|e| e.to_string())?;
    let qh = queue.handle();
    let missing = |e| format!("missing interface: {e}");
    let compositor: wl_compositor::WlCompositor = globals.bind(&qh, 1..=4, ()).map_err(missing)?;
    let wm: xdg_wm_base::XdgWmBase = globals.bind(&qh, 1..=1, ()).map_err(missing)?;
    let dmabuf: ZwpLinuxDmabufV1 = globals.bind(&qh, 3..=4, ()).map_err(missing)?;

    let gpu = Gpu::new(GpuKind::Hasvk, &[], false)?;
    let (_pool, cmds) = gpu.command_buffers(3)?;
    let mut slots = Vec::new();
    for (i, cmd) in cmds.into_iter().enumerate() {
        let image = Exported::new(&gpu, SIZE.0, SIZE.1, o.format, o.modifier)?;
        let p = dmabuf.create_params(&qh, ());
        for (n, &(offset, stride)) in image.planes.iter().enumerate() {
            let (hi, lo) = ((o.modifier >> 32) as u32, o.modifier as u32);
            p.add(image.fd.as_fd(), n as u32, offset, stride, hi, lo);
        }
        let (w, h) = (SIZE.0 as i32, SIZE.1 as i32);
        let buffer = p.create_immed(w, h, o.format, params::Flags::empty(), &qh, i);
        p.destroy();
        let mut export = vk::ExportSemaphoreCreateInfo::default()
            .handle_types(vk::ExternalSemaphoreHandleTypeFlags::SYNC_FD);
        let info = vk::SemaphoreCreateInfo::default().push_next(&mut export);
        let drawn =
            unsafe { gpu.device.create_semaphore(&info, None) }.map_err(|e| e.to_string())?;
        slots.push(Slot {
            image,
            buffer,
            cmd,
            drawn,
        });
    }

    let surface = compositor.create_surface(&qh, ());
    let xdg = wm.get_xdg_surface(&surface, &qh, ());
    let toplevel = xdg.get_toplevel(&qh, ());
    toplevel.set_title("zp-client".into());
    surface.commit();
    if o.lock {
        let seat: wl_seat::WlSeat = globals.bind(&qh, 1..=7, ()).map_err(missing)?;
        let pointer = seat.get_pointer(&qh, ());
        let locks: ZwpPointerConstraintsV1 = globals.bind(&qh, 1..=1, ()).map_err(missing)?;
        locks.lock_pointer(&surface, &pointer, None, Lifetime::Persistent, &qh, ());
    }

    let mut state = State {
        frame_due: true,
        ..Default::default()
    };
    let (mut n, mut since, mut last) = (0u64, 0u32, Instant::now());
    while !state.closed && (o.frames == 0 || n < o.frames) {
        queue
            .blocking_dispatch(&mut state)
            .map_err(|e| e.to_string())?;
        if !state.configured || !state.frame_due {
            continue;
        }
        let Some(i) = state.busy.iter().position(|b| !b) else {
            continue;
        };
        let slot = &slots[i];
        if o.format == NV12 {
            slot.image.fill(&video_frame(n))?;
        } else {
            draw(&gpu, slot, n, o.heavy)?;
        }
        state.busy[i] = true;
        state.frame_due = false;
        surface.frame(&qh, ());
        surface.attach(Some(&slot.buffer), 0, 0);
        surface.damage_buffer(0, 0, i32::MAX, i32::MAX);
        surface.commit();
        (n, since) = (n + 1, since + 1);
        let elapsed = last.elapsed().as_secs_f64();
        if elapsed >= 5.0 {
            println!("fps {:.1}", since as f64 / elapsed);
            (since, last) = (0, Instant::now());
        }
    }
    unsafe { gpu.device.device_wait_idle() }.map_err(|e| e.to_string())
}

/// color bars sliding sideways: Y plane, then UV at half size.
fn video_frame(n: u64) -> Vec<u8> {
    let (w, h) = (SIZE.0 as usize, SIZE.1 as usize);
    let shift = n as usize * 4;
    let mut px = Vec::with_capacity(w * h * 3 / 2);
    for y in 0..h {
        px.extend((0..w).map(|x| 16 + ((x + shift + y / 4) % 220) as u8));
    }
    for y in 0..h / 2 {
        for x in 0..w / 2 {
            px.extend([
                (64 + (x * 2 + shift) / 8 % 128) as u8,
                (64 + y * 128 / (h / 2)) as u8,
            ]);
        }
    }
    px
}

/// a moving frame; `heavy` adds that many full-screen translucent layers to make it heavier.
fn draw(gpu: &Arc<Gpu>, slot: &Slot, n: u64, heavy: usize) -> Result<(), String> {
    let (w, h) = (SIZE.0 as f32, SIZE.1 as f32);
    let quad = |dst, color| Draw {
        view: vk::ImageView::null(),
        push: Push {
            dst,
            src: [0.0; 4],
            color,
            target: [w, h],
            pad: [0.0; 2],
        },
        pipe: PIPE_SOLID,
    };
    // the layer count scales so that as many pixels are processed as at 1080p.
    let layers = heavy * (1920 * 1080) / (SIZE.0 * SIZE.1) as usize;
    let mut draws = vec![quad([0.0, 0.0, w, h], [0.004, 0.002, 0.0, 0.01]); layers];
    let x = (n * 4 % SIZE.0 as u64) as f32;
    draws.push(quad(
        [x, h / 2.0 - 40.0, 80.0, 80.0],
        [0.5, 0.64, 0.54, 1.0],
    ));
    let target = Target {
        image: slot.image.image,
        view: slot.image.view,
        extent: vk::Extent2D {
            width: SIZE.0,
            height: SIZE.1,
        },
        final_layout: vk::ImageLayout::GENERAL,
    };
    let clear = [0.12, 0.11, 0.1, 1.0];
    let pass = Pass {
        uploads: &[],
        foreign: &[],
        draws: &draws,
        clear,
        damage: None,
    };
    gpu.record(slot.cmd, target, &pass)?;
    let (cmds, signal) = ([slot.cmd], [slot.drawn]);
    let submit = [vk::SubmitInfo::default()
        .command_buffers(&cmds)
        .signal_semaphores(&signal)];
    let kind = vk::ExternalSemaphoreHandleTypeFlags::SYNC_FD;
    let fd = unsafe {
        gpu.device
            .queue_submit(gpu.queue, &submit, vk::Fence::null())
            .map_err(|e| e.to_string())?;
        khr::external_semaphore_fd::Device::new(&gpu.instance, &gpu.device)
            .get_semaphore_fd(
                &vk::SemaphoreGetFdInfoKHR::default()
                    .semaphore(slot.drawn)
                    .handle_type(kind),
            )
            .map_err(|e| e.to_string())?
    };
    if fd < 0 {
        return Ok(()); // already finished
    }
    let sync_file = unsafe { OwnedFd::from_raw_fd(fd) };
    slot.image
        .attach_fence(sync_file)
        .map_err(|e| format!("attach fence: {e}"))
}

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for State {
    fn event(
        _: &mut Self,
        _: &wl_registry::WlRegistry,
        _: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

delegate_noop!(State: ignore wl_compositor::WlCompositor);
delegate_noop!(State: ignore wl_surface::WlSurface);
delegate_noop!(State: ignore wl_seat::WlSeat);
delegate_noop!(State: ignore wl_pointer::WlPointer);
delegate_noop!(State: ignore ZwpPointerConstraintsV1);
delegate_noop!(State: ignore ZwpLockedPointerV1);
delegate_noop!(State: ignore ZwpLinuxDmabufV1);
delegate_noop!(State: ignore ZwpLinuxBufferParamsV1);

impl Dispatch<wl_buffer::WlBuffer, usize> for State {
    fn event(
        s: &mut Self,
        _: &wl_buffer::WlBuffer,
        _: wl_buffer::Event,
        &i: &usize,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        s.busy[i] = false;
    }
}

impl Dispatch<wl_callback::WlCallback, ()> for State {
    fn event(
        s: &mut Self,
        _: &wl_callback::WlCallback,
        _: wl_callback::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        s.frame_due = true;
    }
}

impl Dispatch<xdg_wm_base::XdgWmBase, ()> for State {
    fn event(
        _: &mut Self,
        base: &xdg_wm_base::XdgWmBase,
        event: xdg_wm_base::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_wm_base::Event::Ping { serial } = event {
            base.pong(serial);
        }
    }
}

impl Dispatch<xdg_surface::XdgSurface, ()> for State {
    fn event(
        s: &mut Self,
        x: &xdg_surface::XdgSurface,
        event: xdg_surface::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_surface::Event::Configure { serial } = event {
            x.ack_configure(serial);
            s.configured = true;
        }
    }
}

impl Dispatch<xdg_toplevel::XdgToplevel, ()> for State {
    fn event(
        s: &mut Self,
        _: &xdg_toplevel::XdgToplevel,
        event: xdg_toplevel::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        s.closed |= matches!(event, xdg_toplevel::Event::Close);
    }
}
