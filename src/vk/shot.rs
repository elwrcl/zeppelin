//! capture drawing: the scene is drawn into the client's buffer or into an intermediate image that will be read
//! back. it runs in the same submission as the screen's frame, after it.

use super::texture::COLOR_RANGE;
use super::*;
use crate::dmabuf::Attributes;

const LAYERS: vk::ImageSubresourceLayers = vk::ImageSubresourceLayers {
    aspect_mask: vk::ImageAspectFlags::COLOR,
    mip_level: 0,
    base_array_layer: 0,
    layer_count: 1,
};

/// the image to write and its resources.
pub struct Canvas {
    gpu: Arc<Gpu>,
    pub width: u32,
    pub height: u32,
    image: vk::Image,
    view: vk::ImageView,
    memory: vk::DeviceMemory,
    /// only for the intermediate image: packed BGRA rows the cpu reads.
    buffer: vk::Buffer,
    buffer_memory: vk::DeviceMemory,
    pixels: *const u8,
}

impl Canvas {
    fn empty(gpu: &Arc<Gpu>, width: u32, height: u32) -> Canvas {
        // if an error happens midway, Drop releases the fields filled up to then.
        Canvas {
            gpu: gpu.clone(),
            width,
            height,
            image: vk::Image::null(),
            view: vk::ImageView::null(),
            memory: vk::DeviceMemory::null(),
            buffer: vk::Buffer::null(),
            buffer_memory: vk::DeviceMemory::null(),
            pixels: std::ptr::null(),
        }
    }

    fn info(width: u32, height: u32, format: vk::Format) -> vk::ImageCreateInfo<'static> {
        vk::ImageCreateInfo::default()
            .image_type(vk::ImageType::TYPE_2D)
            .format(format)
            .extent(vk::Extent3D {
                width,
                height,
                depth: 1,
            })
            .mip_levels(1)
            .array_layers(1)
            .samples(vk::SampleCountFlags::TYPE_1)
    }

    fn make_view(&mut self, format: vk::Format) -> Result<()> {
        let info = vk::ImageViewCreateInfo::default()
            .image(self.image)
            .view_type(vk::ImageViewType::TYPE_2D)
            .format(format)
            .subresource_range(COLOR_RANGE);
        self.view = unsafe { self.gpu.device.create_image_view(&info, None) }
            .map_err(err("vkCreateImageView"))?;
        Ok(())
    }

    /// the client's dmabuf, as the draw target.
    pub fn import(gpu: &Arc<Gpu>, a: &Attributes) -> Result<Canvas> {
        let format = import::vk_format(a.format).ok_or("unknown format")?;
        let [plane] = a.planes.as_slice() else {
            return Err("only single plane buffers can be drawn to".into());
        };
        let d = &gpu.device;
        let mut c = Canvas::empty(gpu, a.width as u32, a.height as u32);
        unsafe {
            let layouts = [vk::SubresourceLayout {
                offset: plane.offset as u64,
                row_pitch: plane.stride as u64,
                ..Default::default()
            }];
            let mut explicit = vk::ImageDrmFormatModifierExplicitCreateInfoEXT::default()
                .drm_format_modifier(a.modifier)
                .plane_layouts(&layouts);
            let handle = vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT;
            let mut external = vk::ExternalMemoryImageCreateInfo::default().handle_types(handle);
            let info = Canvas::info(c.width, c.height, format)
                .tiling(vk::ImageTiling::DRM_FORMAT_MODIFIER_EXT)
                .usage(vk::ImageUsageFlags::COLOR_ATTACHMENT)
                .push_next(&mut explicit)
                .push_next(&mut external);
            c.image = d.create_image(&info, None).map_err(err("vkCreateImage"))?;
            c.memory = import::bind(gpu, c.image, plane)?;
        }
        c.make_view(format)?;
        Ok(c)
    }

    /// the intermediate image the cpu will read.
    pub fn readback(gpu: &Arc<Gpu>, width: u32, height: u32) -> Result<Canvas> {
        let d = &gpu.device;
        let mut c = Canvas::empty(gpu, width, height);
        unsafe {
            let usage = vk::ImageUsageFlags::COLOR_ATTACHMENT | vk::ImageUsageFlags::TRANSFER_SRC;
            let info = Canvas::info(width, height, FORMAT).usage(usage);
            c.image = d.create_image(&info, None).map_err(err("vkCreateImage"))?;
            let req = d.get_image_memory_requirements(c.image);
            c.memory = gpu.allocate(req, vk::MemoryPropertyFlags::DEVICE_LOCAL)?;
            d.bind_image_memory(c.image, c.memory, 0)
                .map_err(err("vkBindImageMemory"))?;
            let info = vk::BufferCreateInfo::default()
                .size(width as u64 * height as u64 * 4)
                .usage(vk::BufferUsageFlags::TRANSFER_DST);
            c.buffer = d
                .create_buffer(&info, None)
                .map_err(err("vkCreateBuffer"))?;
            let req = d.get_buffer_memory_requirements(c.buffer);
            // reading from uncached memory is dozens of times slower.
            let plain =
                vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT;
            let cached = plain | vk::MemoryPropertyFlags::HOST_CACHED;
            let memory = gpu.allocate(req, cached);
            c.buffer_memory = memory.or_else(|_| gpu.allocate(req, plain))?;
            d.bind_buffer_memory(c.buffer, c.buffer_memory, 0)
                .map_err(err("vkBindBufferMemory"))?;
            let flags = vk::MemoryMapFlags::empty();
            c.pixels = d
                .map_memory(c.buffer_memory, 0, vk::WHOLE_SIZE, flags)
                .map_err(err("vkMapMemory"))?
                .cast();
        }
        c.make_view(FORMAT)?;
        Ok(c)
    }

    /// readable rows; `None` on the client's image. the gpu work must be finished.
    pub fn pixels(&self) -> Option<&[u8]> {
        let len = self.width as usize * self.height as usize * 4;
        (!self.pixels.is_null()).then(|| unsafe { std::slice::from_raw_parts(self.pixels, len) })
    }

    fn is_foreign(&self) -> bool {
        self.pixels.is_null()
    }
}

impl Drop for Canvas {
    fn drop(&mut self) {
        let d = &self.gpu.device;
        unsafe {
            d.destroy_image_view(self.view, None);
            d.destroy_image(self.image, None);
            d.free_memory(self.memory, None);
            d.destroy_buffer(self.buffer, None);
            d.free_memory(self.buffer_memory, None);
        }
    }
}

/// a single capture. the main loop keeps the target alive until it finishes.
pub struct Shot {
    image: vk::Image,
    view: vk::ImageView,
    buffer: vk::Buffer,
    extent: vk::Extent2D,
    foreign_target: bool,
    /// there is no old content: everything is drawn.
    pub fresh: bool,
    /// the region to update.
    pub area: Rect,
    /// what to upload to the textures before drawing.
    pub uploads: Vec<Upload>,
    pub draws: Vec<Draw>,
    /// the client images `draws` read.
    pub foreign: Vec<vk::Image>,
    pub clear: [f32; 4],
}

impl Shot {
    pub fn new(to: &Canvas, area: Rect, fresh: bool) -> Shot {
        Shot {
            image: to.image,
            view: to.view,
            buffer: to.buffer,
            extent: vk::Extent2D {
                width: to.width,
                height: to.height,
            },
            foreign_target: to.is_foreign(),
            fresh,
            area,
            uploads: Vec::new(),
            draws: Vec::new(),
            foreign: Vec::new(),
            clear: [0.0, 0.0, 0.0, 1.0],
        }
    }
}

/// the capture's command buffers. not reused until the previous submission finishes.
pub struct Shooter {
    gpu: Arc<Gpu>,
    pool: vk::CommandPool,
    cmds: Vec<vk::CommandBuffer>,
}

impl Shooter {
    pub fn new(gpu: &Arc<Gpu>) -> Result<Shooter> {
        let (pool, cmds) = gpu.command_buffers(2)?;
        Ok(Shooter {
            gpu: gpu.clone(),
            pool,
            cmds,
        })
    }

    /// what is sent after the frame's commands; empty if there's no capture.
    pub fn record(&mut self, shots: &[Shot]) -> Result<&[vk::CommandBuffer]> {
        if shots.is_empty() {
            return Ok(&[]);
        }
        let d = &self.gpu.device;
        let n = shots.len() + 2;
        if self.cmds.len() < n {
            let info = vk::CommandBufferAllocateInfo::default()
                .command_pool(self.pool)
                .command_buffer_count((n - self.cmds.len()) as u32);
            let more = unsafe { d.allocate_command_buffers(&info) };
            self.cmds
                .extend(more.map_err(err("vkAllocateCommandBuffers"))?);
        }
        let (first, last) = (self.cmds[0], self.cmds[n - 1]);
        self.hand_over(first, shots, true)?;
        for (shot, &cmd) in shots.iter().zip(&self.cmds[1..]) {
            let target = Target {
                image: shot.image,
                view: shot.view,
                extent: shot.extent,
                final_layout: match shot.foreign_target {
                    true => vk::ImageLayout::GENERAL,
                    false => vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                },
            };
            let pass = Pass {
                uploads: &shot.uploads,
                foreign: &shot.foreign,
                draws: &shot.draws,
                clear: shot.clear,
                damage: (!shot.fresh).then_some(shot.area),
            };
            self.gpu.record(cmd, target, &pass)?;
        }
        self.hand_over(last, shots, false)?;
        Ok(&self.cmds[..n])
    }

    /// takes the clients' images (`take`) or gives them back; when giving them back, copies the intermediate
    /// images into the buffer to be read.
    fn hand_over(&self, cmd: vk::CommandBuffer, shots: &[Shot], take: bool) -> Result<()> {
        let d = &self.gpu.device;
        let (ours, theirs) = (self.gpu.queue_family, self.gpu.foreign_family);
        let begin = vk::CommandBufferBeginInfo::default()
            .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT);
        let color = vk::PipelineStageFlags2::COLOR_ATTACHMENT_OUTPUT;
        let barriers: Vec<_> = shots
            .iter()
            .filter(|s| s.foreign_target)
            .map(|s| {
                let b = vk::ImageMemoryBarrier2::default()
                    .image(s.image)
                    .old_layout(vk::ImageLayout::GENERAL)
                    .new_layout(vk::ImageLayout::GENERAL)
                    .subresource_range(COLOR_RANGE);
                if take {
                    b.dst_stage_mask(color)
                        .dst_access_mask(vk::AccessFlags2::COLOR_ATTACHMENT_WRITE)
                        .src_queue_family_index(theirs)
                        .dst_queue_family_index(ours)
                } else {
                    b.src_stage_mask(color)
                        .src_access_mask(vk::AccessFlags2::COLOR_ATTACHMENT_WRITE)
                        .src_queue_family_index(ours)
                        .dst_queue_family_index(theirs)
                }
            })
            .collect();
        unsafe {
            d.begin_command_buffer(cmd, &begin)
                .map_err(err("vkBeginCommandBuffer"))?;
            if !barriers.is_empty() {
                let info = vk::DependencyInfo::default().image_memory_barriers(&barriers);
                d.cmd_pipeline_barrier2(cmd, &info);
            }
            let read = shots.iter().filter(|s| !take && !s.foreign_target);
            let mut any = false;
            for s in read {
                any = true;
                let (x, y) = (s.area.x1, s.area.y1);
                let region = vk::BufferImageCopy::default()
                    .buffer_offset((y as u64 * s.extent.width as u64 + x as u64) * 4)
                    .buffer_row_length(s.extent.width)
                    .image_subresource(LAYERS)
                    .image_offset(vk::Offset3D { x, y, z: 0 })
                    .image_extent(vk::Extent3D {
                        width: (s.area.x2 - x) as u32,
                        height: (s.area.y2 - y) as u32,
                        depth: 1,
                    });
                let layout = vk::ImageLayout::TRANSFER_SRC_OPTIMAL;
                d.cmd_copy_image_to_buffer(cmd, s.image, layout, s.buffer, &[region]);
            }
            if any {
                let host = [vk::MemoryBarrier2::default()
                    .src_stage_mask(vk::PipelineStageFlags2::COPY)
                    .src_access_mask(vk::AccessFlags2::TRANSFER_WRITE)
                    .dst_stage_mask(vk::PipelineStageFlags2::HOST)
                    .dst_access_mask(vk::AccessFlags2::HOST_READ)];
                let info = vk::DependencyInfo::default().memory_barriers(&host);
                d.cmd_pipeline_barrier2(cmd, &info);
            }
            d.end_command_buffer(cmd).map_err(err("vkEndCommandBuffer"))
        }
    }
}

impl Drop for Shooter {
    fn drop(&mut self) {
        unsafe {
            let _ = self.gpu.device.device_wait_idle();
            self.gpu.device.destroy_command_pool(self.pool, None);
        }
    }
}
