//! when the gpu device is lost, windows come back.

mod common;

use common::*;
use std::os::fd::AsRawFd;
use zeppelin::compose::{self, BACKGROUND};
use zeppelin::dmabuf::XRGB8888;
use zeppelin::vk::export::Exported;
use zeppelin::vk::import::VkImporter;
use zeppelin::vk::offscreen::Offscreen;
use zeppelin::vk::{Fault, Gpu, GpuKind};

const SIZE: (u32, u32) = (300, 200);
const Y_TILED: u64 = 0x100_0000_0000_0002;

#[test]
fn windows_survive_device_loss() {
    let new_gpu = || Gpu::new(GpuKind::Hasvk, &[], true).unwrap();
    // the client's own device: ours is the one that's lost.
    let client_gpu = new_gpu();
    let gpu = new_gpu();
    let (mut s, mut c) = pair();
    s.set_importer(Box::new(VkImporter::new(&gpu).unwrap()))
        .unwrap();
    let ids = c.bind_all();
    let dmabuf = c.bind(ids.registry, 4, "zwp_linux_dmabuf_v1", 4);

    // a large dmabuf window with a small SHM window on top.
    let below = c.window(&mut s, &ids);
    let image = Exported::new(&client_gpu, 200, 150, XRGB8888, Y_TILED).unwrap();
    let px: Vec<u8> = (0..200 * 150 * 4).map(|i| (i * 7 % 251) as u8).collect();
    image.fill(&px).unwrap();
    let (params, b) = (c.id(), c.id());
    c.send(dmabuf, 1, &[params]);
    let m = [(Y_TILED >> 32) as u32, Y_TILED as u32];
    let body = [0, image.planes[0].0, image.planes[0].1, m[0], m[1]];
    c.send_fd(params, 1, &body, image.fd.as_raw_fd());
    c.send(params, 3, &[b, 200, 150, XRGB8888, 0]);
    c.attach(below, b);
    c.commit(below);
    let above = c.window(&mut s, &ids);
    let shm = Shm::new(1 << 16);
    shm.write(0, &px[..64 * 64 * 4]);
    let pool = c.pool(&ids, &shm);
    let small = c.buffer(pool, 0, 64, 64, XRGB);
    c.attach(above, small);
    c.damage_buffer(above, 0, 0, 64, 64);
    c.commit(above);
    settle(&mut s);

    let mut target = Offscreen::new(&gpu, SIZE.0, SIZE.1).unwrap();
    let f = compose::frame(&mut s, &gpu, SIZE);
    let before = target
        .render(&f.uploads, &f.foreign, &f.draws, BACKGROUND)
        .unwrap();
    // the client may now change SHM; the content that comes back must be from the copy.
    shm.write(0, &[0; 64 * 64 * 4]);

    gpu.simulate_loss(Fault::Submit);
    let f = compose::frame(&mut s, &gpu, SIZE);
    assert!(
        target
            .render(&f.uploads, &f.foreign, &f.draws, BACKGROUND)
            .is_err()
    );
    assert!(gpu.is_lost());
    drop((f, target));

    let fresh = new_gpu();
    s.rebuild_gpu(&fresh).unwrap();
    s.empty_trash();
    assert_eq!(
        std::sync::Arc::strong_count(&gpu),
        1,
        "no resource must stay on the old device"
    );
    drop(gpu);
    let mut target = Offscreen::new(&fresh, SIZE.0, SIZE.1).unwrap();
    let f = compose::frame(&mut s, &fresh, SIZE);
    assert_eq!(
        (f.damage.x2, f.damage.y2),
        (300, 200),
        "everything is drawn again"
    );
    let after = target
        .render(&f.uploads, &f.foreign, &f.draws, BACKGROUND)
        .unwrap();
    assert!(before == after, "content changed");
    settle(&mut s);
    assert_eq!(s.client_count(), 1);
    assert_eq!(fresh.validation_errors(), 0);

    // life goes on on the new device.
    shm.write(0, &[9; 64 * 64 * 4]);
    let again = c.buffer(pool, 0, 64, 64, XRGB);
    c.attach(above, again);
    c.damage_buffer(above, 0, 0, 64, 64);
    c.commit(above);
    settle(&mut s);
    let f = compose::frame(&mut s, &fresh, SIZE);
    let out = target
        .render(&f.uploads, &f.foreign, &f.draws, BACKGROUND)
        .unwrap();
    assert_eq!(out[(100 * 300 + 150) * 4..][..4], [9, 9, 9, 255]);
}

/// a window behind during the loss may refresh only part of itself before it is first drawn (ghostty and foot
/// refresh the cursor when focused): the rest must load too.
#[test]
fn small_change_after_a_loss_keeps_the_rest() {
    let new_gpu = || Gpu::new(GpuKind::Llvmpipe, &[], true).unwrap();
    let gpu = new_gpu();
    let (mut s, mut c) = pair();
    let ids = c.bind_all();
    let window = c.window(&mut s, &ids);
    let shm = Shm::new(1 << 16);
    shm.write(0, &[70; 64 * 64 * 4]);
    let pool = c.pool(&ids, &shm);
    let b = c.buffer(pool, 0, 64, 64, XRGB);
    c.attach(window, b);
    c.damage_buffer(window, 0, 0, 64, 64);
    c.commit(window);
    settle(&mut s);
    compose::frame(&mut s, &gpu, SIZE);

    let fresh = new_gpu();
    s.rebuild_gpu(&fresh).unwrap();
    shm.write(0, &[9; 8 * 4]);
    let b = c.buffer(pool, 0, 64, 64, XRGB);
    c.attach(window, b);
    c.damage_buffer(window, 0, 0, 8, 1);
    c.commit(window);
    settle(&mut s);
    let mut target = Offscreen::new(&fresh, SIZE.0, SIZE.1).unwrap();
    let f = compose::frame(&mut s, &fresh, SIZE);
    let out = target
        .render(&f.uploads, &f.foreign, &f.draws, BACKGROUND)
        .unwrap();
    let at = |x: usize, y: usize| out[((68 + y) * 300 + 118 + x) * 4];
    assert_eq!((at(2, 0), at(40, 40)), (9, 70));
    assert_eq!(fresh.validation_errors(), 0);
}

/// when the GPU is reset, both the loss and the fence completion may come in the same event group.
#[test]
fn rebuild_inside_an_event_batch_is_safe() {
    use common::blt::Blt;
    use std::os::fd::AsFd;
    use std::sync::Arc;
    use zeppelin::abi::Source;
    use zeppelin::server::Server;

    #[repr(C)]
    struct Loss {
        source: Source,
        server: *mut Server,
        fresh: Arc<Gpu>,
        ran: bool,
    }
    unsafe extern "C" fn on_loss(source: *mut Source, _: u32) {
        let l = unsafe { &mut *source.cast::<Loss>() };
        unsafe { (*l.server).rebuild_gpu(&l.fresh).unwrap() };
        l.ran = true;
    }

    let gpu = Gpu::new(GpuKind::Hasvk, &[], true).unwrap();
    let fresh = Gpu::new(GpuKind::Hasvk, &[], true).unwrap();
    let (mut s, mut c) = pair();
    s.set_importer(Box::new(VkImporter::new(&gpu).unwrap()))
        .unwrap();
    let ids = c.bind_all();
    let dmabuf = c.bind(ids.registry, 4, "zwp_linux_dmabuf_v1", 4);
    let mut waiting = Vec::new();
    for _ in 0..2 {
        let window = c.window(&mut s, &ids);
        let image = Exported::new(&gpu, 64, 64, XRGB8888, Y_TILED).unwrap();
        image.fill(&[50; 64 * 64 * 4]).unwrap();
        let (params, b) = (c.id(), c.id());
        c.send(dmabuf, 1, &[params]);
        let m = [(Y_TILED >> 32) as u32, Y_TILED as u32];
        let body = [0, image.planes[0].0, image.planes[0].1, m[0], m[1]];
        c.send_fd(params, 1, &body, image.fd.as_raw_fd());
        c.send(params, 3, &[b, 64, 64, XRGB8888, 0]);
        Blt::open().stall(image.fd.as_fd(), 60);
        c.attach(window, b);
        c.commit(window);
        settle(&mut s);
        waiting.push((window, image));
    }
    compose::frame(&mut s, &gpu, SIZE); // both start to be watched
    s.core.hooks.render = {
        unsafe extern "C" fn nothing(_: *mut zeppelin::abi::Core) {}
        nothing
    };

    // order: the first window closes, the device loss is handled, then the fences finish.
    let eventfd = unsafe { libc::eventfd(0, libc::EFD_NONBLOCK) };
    let mut loss = Loss {
        source: Source { handler: on_loss },
        server: &raw mut *s,
        fresh: fresh.clone(),
        ran: false,
    };
    s.watch(eventfd, &mut loss.source).unwrap();
    let (window, _) = waiting[0];
    c.send(window + 2, 0, &[]); // xdg_toplevel
    c.send(window + 1, 0, &[]); // xdg_surface
    c.send(window, 0, &[]);
    let one = 1u64;
    unsafe { libc::write(eventfd, (&raw const one).cast(), 8) };
    std::thread::sleep(std::time::Duration::from_millis(400));
    s.turn(0).unwrap();
    assert!(loss.ran);
    unsafe { libc::close(eventfd) };

    // the second window waiting is visible on the new device.
    let f = compose::frame(&mut s, &fresh, SIZE);
    assert_eq!(f.draws.len(), 1);
    let mut target = Offscreen::new(&fresh, SIZE.0, SIZE.1).unwrap();
    let out = target
        .render(&f.uploads, &f.foreign, &f.draws, BACKGROUND)
        .unwrap();
    assert_eq!(out[(100 * 300 + 150) * 4..][..4], [50, 50, 50, 255]);
    assert_eq!(fresh.validation_errors(), 0);
}

/// when the driver changes, the old device is intact; windows move to the new one.
#[test]
fn windows_move_to_another_driver() {
    use zeppelin::vk::trial;
    let icds = std::fs::read_dir("/run/opengl-driver/share/vulkan/icd.d").unwrap();
    let mut icds = icds.map(|f| f.unwrap().path());
    let icd = icds
        .find(|p| p.to_string_lossy().contains("hasvk"))
        .unwrap();
    let json: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(icd).unwrap()).unwrap();
    let library = std::path::PathBuf::from(json["ICD"]["library_path"].as_str().unwrap());
    let name = trial::run(GpuKind::Hasvk, Some(&library)).unwrap();
    assert!(name.contains("Mesa"), "{name}");
    trial::run(GpuKind::Llvmpipe, None).unwrap();
    assert!(trial::run(GpuKind::Llvmpipe, Some(&library)).is_err());

    let gpu = Gpu::new(GpuKind::Hasvk, &[], true).unwrap();
    let (mut s, mut c) = pair();
    s.set_importer(Box::new(VkImporter::new(&gpu).unwrap()))
        .unwrap();
    let ids = c.bind_all();
    let window = c.window(&mut s, &ids);
    let shm = Shm::new(1 << 16);
    let px: Vec<u8> = (0..64 * 64 * 4).map(|i| (i * 7 % 251) as u8).collect();
    shm.write(0, &px);
    let pool = c.pool(&ids, &shm);
    let b = c.buffer(pool, 0, 64, 64, XRGB);
    c.attach(window, b);
    c.commit(window);
    settle(&mut s);
    let draw = |s: &mut zeppelin::server::Server, gpu: &std::sync::Arc<Gpu>| {
        let mut target = Offscreen::new(gpu, SIZE.0, SIZE.1).unwrap();
        let f = compose::frame(s, gpu, SIZE);
        target
            .render(&f.uploads, &f.foreign, &f.draws, BACKGROUND)
            .unwrap()
    };
    let before = draw(&mut s, &gpu);
    let new = Gpu::with_driver(GpuKind::Hasvk, &[], true, Some(&library)).unwrap();
    s.rebuild_gpu(&new).unwrap();
    drop(gpu);
    assert_eq!(draw(&mut s, &new), before);
    assert_eq!(new.validation_errors(), 0);
}
