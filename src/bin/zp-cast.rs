//! capture benchmark client: takes the screen into a dmabuf with `ext_image_copy_capture`, up to 60 fps.
//! does the same requests as `xdg-desktop-portal-wlr`; prints the fps once a second.

use std::os::fd::AsFd;
use std::time::{Duration, Instant};
use wayland_client::globals::{GlobalListContents, registry_queue_init};
use wayland_client::protocol::{wl_buffer::WlBuffer, wl_output::WlOutput, wl_registry};
use wayland_client::{Connection, Dispatch, QueueHandle, delegate_noop};
use wayland_protocols::ext::image_capture_source::v1::client::{
    ext_image_capture_source_v1::ExtImageCaptureSourceV1,
    ext_output_image_capture_source_manager_v1::ExtOutputImageCaptureSourceManagerV1,
};
use wayland_protocols::ext::image_copy_capture::v1::client::{
    ext_image_copy_capture_frame_v1::{self as frame, ExtImageCopyCaptureFrameV1},
    ext_image_copy_capture_manager_v1::{ExtImageCopyCaptureManagerV1, Options},
    ext_image_copy_capture_session_v1::{self as session, ExtImageCopyCaptureSessionV1},
};
use wayland_protocols::wp::linux_dmabuf::zv1::client::{
    zwp_linux_buffer_params_v1::{self as params, ZwpLinuxBufferParamsV1},
    zwp_linux_dmabuf_v1::ZwpLinuxDmabufV1,
};
use zeppelin::dmabuf::XRGB8888;
use zeppelin::vk::export::Exported;
use zeppelin::vk::{Gpu, GpuKind};

const Y_TILED: u64 = 0x100_0000_0000_0002;
const BUFFERS: usize = 3;
const FRAME: Duration = Duration::from_micros(16_667);

#[derive(Default)]
struct State {
    size: (u32, u32),
    ready: bool,
    ended: bool,
    /// damage accumulated since last use, per buffer.
    damage: [Vec<[i32; 4]>; BUFFERS],
}

fn run() -> Result<(), String> {
    let conn = Connection::connect_to_env().map_err(|e| e.to_string())?;
    let (globals, mut queue) = registry_queue_init::<State>(&conn).map_err(|e| e.to_string())?;
    let qh = queue.handle();
    let bind = |e| format!("missing interface: {e}");
    let output: WlOutput = globals.bind(&qh, 1..=1, ()).map_err(bind)?;
    let sources: ExtOutputImageCaptureSourceManagerV1 =
        globals.bind(&qh, 1..=1, ()).map_err(bind)?;
    let manager: ExtImageCopyCaptureManagerV1 = globals.bind(&qh, 1..=1, ()).map_err(bind)?;
    let dmabuf: ZwpLinuxDmabufV1 = globals.bind(&qh, 3..=3, ()).map_err(bind)?;
    let source = sources.create_source(&output, &qh, ());
    let session = manager.create_session(&source, Options::PaintCursors, &qh, ());
    let mut state = State::default();
    let mut wait = |state: &mut State, done: fn(&State) -> bool| {
        while !done(state) {
            queue.blocking_dispatch(state).map_err(|e| e.to_string())?;
        }
        Ok::<_, String>(())
    };
    wait(&mut state, |s| s.ready || s.ended)?;
    let gpu = Gpu::new(GpuKind::Hasvk, &[], false)?;
    let (w, h) = state.size;
    let mut buffers = Vec::new();
    for d in &mut state.damage {
        let image = Exported::new(&gpu, w, h, XRGB8888, Y_TILED)?;
        let p = dmabuf.create_params(&qh, ());
        let (offset, stride) = image.planes[0];
        let (hi, lo) = ((Y_TILED >> 32) as u32, Y_TILED as u32);
        p.add(image.fd.as_fd(), 0, offset, stride, hi, lo);
        let none = params::Flags::empty();
        let b = p.create_immed(w as i32, h as i32, XRGB8888, none, &qh, ());
        buffers.push((b, image));
        d.push([0, 0, w as i32, h as i32]);
    }
    let (mut count, mut since) = (0, Instant::now());
    for i in (0..BUFFERS).cycle() {
        let start = Instant::now();
        let frame = session.create_frame(&qh, ());
        frame.attach_buffer(&buffers[i].0);
        for [x, y, w, h] in state.damage[i].drain(..) {
            frame.damage_buffer(x, y, w, h);
        }
        state.ready = false;
        frame.capture();
        wait(&mut state, |s| s.ready || s.ended)?;
        frame.destroy();
        if state.ended {
            return Err("the capture ended".into());
        }
        count += 1;
        if since.elapsed() >= Duration::from_secs(1) {
            println!(
                "cast {:.1} fps",
                count as f64 / since.elapsed().as_secs_f64()
            );
            (count, since) = (0, Instant::now());
        }
        std::thread::sleep(FRAME.saturating_sub(start.elapsed()));
    }
    Ok(())
}

fn main() {
    if let Err(e) = run() {
        eprintln!("zp-cast: {e}");
        std::process::exit(1);
    }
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

impl Dispatch<ExtImageCopyCaptureSessionV1, ()> for State {
    fn event(
        s: &mut Self,
        _: &ExtImageCopyCaptureSessionV1,
        event: session::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            session::Event::BufferSize { width, height } => s.size = (width, height),
            session::Event::Done => s.ready = true,
            session::Event::Stopped => s.ended = true,
            _ => {}
        }
    }
}

impl Dispatch<ExtImageCopyCaptureFrameV1, ()> for State {
    fn event(
        s: &mut Self,
        _: &ExtImageCopyCaptureFrameV1,
        event: frame::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            frame::Event::Damage {
                x,
                y,
                width,
                height,
            } => {
                for d in &mut s.damage {
                    d.push([x, y, width, height]);
                }
            }
            frame::Event::Ready => s.ready = true,
            frame::Event::Failed { .. } => s.ended = true,
            _ => {}
        }
    }
}

delegate_noop!(State: ignore WlOutput);
delegate_noop!(State: ignore WlBuffer);
delegate_noop!(State: ignore ZwpLinuxDmabufV1);
delegate_noop!(State: ignore ZwpLinuxBufferParamsV1);
delegate_noop!(State: ExtImageCaptureSourceV1);
delegate_noop!(State: ExtOutputImageCaptureSourceManagerV1);
delegate_noop!(State: ExtImageCopyCaptureManagerV1);
