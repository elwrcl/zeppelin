//! offscreen target: draws the frame and reads the pixels back. the tests use it.

use super::shot::{Shooter, Shot};
use super::texture::COLOR_RANGE;
use super::*;

pub struct Offscreen {
    gpu: Arc<Gpu>,
    target: Target,
    memory: vk::DeviceMemory,
    readback: vk::Buffer,
    readback_memory: vk::DeviceMemory,
    pixels: *const u8,
    pool: vk::CommandPool,
    cmds: Vec<vk::CommandBuffer>,
    shooter: Shooter,
    timeline: vk::Semaphore,
    frame: u64,
}

impl Offscreen {
    pub fn new(gpu: &Arc<Gpu>, width: u32, height: u32) -> Result<Offscreen> {
        let d = &gpu.device;
        unsafe {
            let info = vk::ImageCreateInfo::default()
                .image_type(vk::ImageType::TYPE_2D)
                .format(FORMAT)
                .extent(vk::Extent3D {
                    width,
                    height,
                    depth: 1,
                })
                .mip_levels(1)
                .array_layers(1)
                .samples(vk::SampleCountFlags::TYPE_1)
                .usage(vk::ImageUsageFlags::COLOR_ATTACHMENT | vk::ImageUsageFlags::TRANSFER_SRC);
            let image = d.create_image(&info, None).map_err(err("vkCreateImage"))?;
            let req = d.get_image_memory_requirements(image);
            let memory = gpu.allocate(req, vk::MemoryPropertyFlags::DEVICE_LOCAL)?;
            d.bind_image_memory(image, memory, 0)
                .map_err(err("vkBindImageMemory"))?;
            let info = vk::ImageViewCreateInfo::default()
                .image(image)
                .view_type(vk::ImageViewType::TYPE_2D)
                .format(FORMAT)
                .subresource_range(COLOR_RANGE);
            let view = d
                .create_image_view(&info, None)
                .map_err(err("vkCreateImageView"))?;

            let info = vk::BufferCreateInfo::default()
                .size(width as u64 * height as u64 * 4)
                .usage(vk::BufferUsageFlags::TRANSFER_DST);
            let readback = d
                .create_buffer(&info, None)
                .map_err(err("vkCreateBuffer"))?;
            let req = d.get_buffer_memory_requirements(readback);
            let flags =
                vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT;
            let readback_memory = gpu.allocate(req, flags)?;
            d.bind_buffer_memory(readback, readback_memory, 0)
                .map_err(err("vkBindBufferMemory"))?;
            let pixels = d
                .map_memory(
                    readback_memory,
                    0,
                    vk::WHOLE_SIZE,
                    vk::MemoryMapFlags::empty(),
                )
                .map_err(err("vkMapMemory"))?;
            let (pool, cmds) = gpu.command_buffers(2)?;
            Ok(Offscreen {
                gpu: gpu.clone(),
                target: Target {
                    image,
                    view,
                    extent: vk::Extent2D { width, height },
                    final_layout: vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                },
                memory,
                readback,
                readback_memory,
                pixels: pixels.cast(),
                pool,
                cmds,
                shooter: Shooter::new(gpu)?,
                timeline: gpu.timeline()?,
                frame: 0,
            })
        }
    }

    /// waits until the last frame sent has finished.
    pub fn wait(&self) -> Result<()> {
        const LIMIT_NS: u64 = 30_000_000_000;
        match self
            .gpu
            .wait_timeline(self.timeline, self.frame, LIMIT_NS)?
        {
            true => Ok(()),
            false => Err("the GPU is stuck".into()),
        }
    }

    /// draws the frame but doesn't wait or read back. the previous frame must be finished.
    pub fn submit(&mut self, pass: &Pass) -> Result<()> {
        self.gpu.record(self.cmds[0], self.target, pass)?;
        self.send(1, &[])
    }

    /// sends the first `n` command buffers, then the captures.
    fn send(&mut self, n: usize, shots: &[Shot]) -> Result<()> {
        let shots = self.shooter.record(shots)?;
        self.frame += 1;
        let info = |&c| vk::CommandBufferSubmitInfo::default().command_buffer(c);
        let cmds: Vec<_> = self.cmds[..n].iter().chain(shots).map(info).collect();
        let signal = [vk::SemaphoreSubmitInfo::default()
            .semaphore(self.timeline)
            .value(self.frame)
            .stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS)];
        let submit = vk::SubmitInfo2::default()
            .command_buffer_infos(&cmds)
            .signal_semaphore_infos(&signal);
        self.gpu.submit(&submit)
    }

    /// draws the whole target, waits for it to finish, and returns packed BGRA rows.
    pub fn render(
        &mut self,
        uploads: &[Upload],
        foreign: &[vk::Image],
        draws: &[Draw],
        clear: [f32; 4],
    ) -> Result<Vec<u8>> {
        self.render_pass(&Pass {
            uploads,
            foreign,
            draws,
            clear,
            damage: None,
        })
    }

    /// like `render`, but with damage: the rest comes from the previous frame.
    pub fn render_pass(&mut self, pass: &Pass) -> Result<Vec<u8>> {
        self.render_with(pass, &[])
    }

    /// `render_pass`, yakalamalarla birlikte.
    pub fn render_with(&mut self, pass: &Pass, shots: &[Shot]) -> Result<Vec<u8>> {
        self.gpu.record(self.cmds[0], self.target, pass)?;
        let d = &self.gpu.device;
        let vk::Extent2D { width, height } = self.target.extent;
        unsafe {
            let copy = self.cmds[1];
            d.begin_command_buffer(copy, &Default::default())
                .map_err(err("vkBegin"))?;
            let region = vk::BufferImageCopy::default()
                .image_subresource(vk::ImageSubresourceLayers {
                    aspect_mask: vk::ImageAspectFlags::COLOR,
                    mip_level: 0,
                    base_array_layer: 0,
                    layer_count: 1,
                })
                .image_extent(vk::Extent3D {
                    width,
                    height,
                    depth: 1,
                });
            let layout = self.target.final_layout;
            d.cmd_copy_image_to_buffer(copy, self.target.image, layout, self.readback, &[region]);
            let barrier = [vk::MemoryBarrier2::default()
                .src_stage_mask(vk::PipelineStageFlags2::COPY)
                .src_access_mask(vk::AccessFlags2::TRANSFER_WRITE)
                .dst_stage_mask(vk::PipelineStageFlags2::HOST)
                .dst_access_mask(vk::AccessFlags2::HOST_READ)];
            let info = vk::DependencyInfo::default().memory_barriers(&barrier);
            d.cmd_pipeline_barrier2(copy, &info);
            d.end_command_buffer(copy).map_err(err("vkEnd"))?;

            self.send(2, shots)?;
            self.wait()?;
            let len = width as usize * height as usize * 4;
            Ok(std::slice::from_raw_parts(self.pixels, len).to_vec())
        }
    }
}

impl Drop for Offscreen {
    fn drop(&mut self) {
        let d = &self.gpu.device;
        unsafe {
            let _ = d.device_wait_idle();
            d.destroy_semaphore(self.timeline, None);
            d.destroy_command_pool(self.pool, None);
            d.destroy_image_view(self.target.view, None);
            d.destroy_image(self.target.image, None);
            d.free_memory(self.memory, None);
            d.destroy_buffer(self.readback, None);
            d.free_memory(self.readback_memory, None);
        }
    }
}
