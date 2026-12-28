//! an image allocated on the gpu and exported as a dmabuf.

use super::texture::COLOR_RANGE;
use super::*;
use crate::dmabuf::{Attributes, NV12, Plane};
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

pub struct Exported {
    gpu: Arc<Gpu>,
    pub image: vk::Image,
    /// as the draw target; null for NV12.
    pub view: vk::ImageView,
    memory: vk::DeviceMemory,
    pub fd: OwnedFd,
    pub width: u32,
    pub height: u32,
    pub format: u32,
    pub modifier: u64,
    /// (offset, row step) per plane.
    pub planes: Vec<(u32, u32)>,
}

const PLANES: [vk::ImageAspectFlags; 2] = [
    vk::ImageAspectFlags::MEMORY_PLANE_0_EXT,
    vk::ImageAspectFlags::MEMORY_PLANE_1_EXT,
];

impl Exported {
    pub fn new(
        gpu: &Arc<Gpu>,
        width: u32,
        height: u32,
        format: u32,
        modifier: u64,
    ) -> Result<Exported> {
        let vk_format = super::import::vk_format(format).ok_or("unknown format")?;
        let yuv = format == NV12;
        let d = &gpu.device;
        unsafe {
            let modifiers = [modifier];
            let mut list = vk::ImageDrmFormatModifierListCreateInfoEXT::default()
                .drm_format_modifiers(&modifiers);
            let mut external = vk::ExternalMemoryImageCreateInfo::default()
                .handle_types(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT);
            let mut usage = vk::ImageUsageFlags::TRANSFER_DST | vk::ImageUsageFlags::SAMPLED;
            if !yuv {
                usage |= vk::ImageUsageFlags::COLOR_ATTACHMENT;
            }
            let info = vk::ImageCreateInfo::default()
                .image_type(vk::ImageType::TYPE_2D)
                .format(vk_format)
                .extent(vk::Extent3D {
                    width,
                    height,
                    depth: 1,
                })
                .mip_levels(1)
                .array_layers(1)
                .samples(vk::SampleCountFlags::TYPE_1)
                .tiling(vk::ImageTiling::DRM_FORMAT_MODIFIER_EXT)
                .usage(usage)
                .push_next(&mut list)
                .push_next(&mut external);
            let image = d.create_image(&info, None).map_err(err("vkCreateImage"))?;
            let req = d.get_image_memory_requirements(image);
            let mut dedicated = vk::MemoryDedicatedAllocateInfo::default().image(image);
            let mut export = vk::ExportMemoryAllocateInfo::default()
                .handle_types(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT);
            let info = vk::MemoryAllocateInfo::default()
                .allocation_size(req.size)
                .memory_type_index(req.memory_type_bits.trailing_zeros())
                .push_next(&mut dedicated)
                .push_next(&mut export);
            let memory = d
                .allocate_memory(&info, None)
                .map_err(err("vkAllocateMemory"))?;
            d.bind_image_memory(image, memory, 0)
                .map_err(err("vkBindImageMemory"))?;
            let get = vk::MemoryGetFdInfoKHR::default()
                .memory(memory)
                .handle_type(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT);
            let fd = khr::external_memory_fd::Device::new(&gpu.instance, d)
                .get_memory_fd(&get)
                .map_err(err("vkGetMemoryFdKHR"))?;
            let planes = PLANES[..1 + yuv as usize].iter().map(|&aspect_mask| {
                let sub = vk::ImageSubresource {
                    aspect_mask,
                    mip_level: 0,
                    array_layer: 0,
                };
                let l = d.get_image_subresource_layout(image, sub);
                (l.offset as u32, l.row_pitch as u32)
            });
            let planes = planes.collect();
            let view = if yuv {
                vk::ImageView::null()
            } else {
                let info = vk::ImageViewCreateInfo::default()
                    .image(image)
                    .view_type(vk::ImageViewType::TYPE_2D)
                    .format(vk_format)
                    .subresource_range(COLOR_RANGE);
                d.create_image_view(&info, None)
                    .map_err(err("vkCreateImageView"))?
            };
            Ok(Exported {
                gpu: gpu.clone(),
                image,
                view,
                memory,
                fd: OwnedFd::from_raw_fd(fd),
                width,
                height,
                format,
                modifier,
                planes,
            })
        }
    }

    pub fn attributes(&self) -> Attributes {
        let plane = |&(offset, stride): &(u32, u32)| Plane {
            fd: self.fd.try_clone().expect("dup"),
            offset,
            stride,
        };
        Attributes {
            width: self.width as i32,
            height: self.height as i32,
            format: self.format,
            modifier: self.modifier,
            planes: self.planes.iter().map(plane).collect(),
        }
    }

    /// fills the image from packed rows and waits for it to finish.
    /// in NV12 the UV plane follows the Y plane.
    pub fn fill(&self, data: &[u8]) -> Result<()> {
        let g = &self.gpu;
        let d = &g.device;
        unsafe {
            let info = vk::BufferCreateInfo::default()
                .size(data.len() as u64)
                .usage(vk::BufferUsageFlags::TRANSFER_SRC);
            let staging = d
                .create_buffer(&info, None)
                .map_err(err("vkCreateBuffer"))?;
            let req = d.get_buffer_memory_requirements(staging);
            let flags =
                vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT;
            let memory = g.allocate(req, flags)?;
            d.bind_buffer_memory(staging, memory, 0)
                .map_err(err("vkBindBufferMemory"))?;
            let map = d
                .map_memory(memory, 0, vk::WHOLE_SIZE, vk::MemoryMapFlags::empty())
                .map_err(err("vkMapMemory"))?;
            std::ptr::copy_nonoverlapping(data.as_ptr(), map.cast(), data.len());

            let (w, h) = (self.width, self.height);
            let region = |aspect_mask, offset: u32, width, height| {
                vk::BufferImageCopy::default()
                    .buffer_offset(offset as u64)
                    .image_subresource(vk::ImageSubresourceLayers {
                        aspect_mask,
                        layer_count: 1,
                        ..Default::default()
                    })
                    .image_extent(vk::Extent3D {
                        width,
                        height,
                        depth: 1,
                    })
            };
            let regions = if self.format == NV12 {
                vec![
                    region(vk::ImageAspectFlags::PLANE_0, 0, w, h),
                    region(vk::ImageAspectFlags::PLANE_1, w * h, w / 2, h / 2),
                ]
            } else {
                vec![region(vk::ImageAspectFlags::COLOR, 0, w, h)]
            };
            let (pool, cmds) = g.command_buffers(1)?;
            let (cmd, dst) = (cmds[0], vk::ImageLayout::TRANSFER_DST_OPTIMAL);
            d.begin_command_buffer(cmd, &Default::default())
                .map_err(err("vkBegin"))?;
            let barrier = vk::ImageMemoryBarrier2::default()
                .image(self.image)
                .subresource_range(COLOR_RANGE)
                .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED);
            let to_dst = [barrier
                .new_layout(dst)
                .dst_stage_mask(vk::PipelineStageFlags2::COPY)
                .dst_access_mask(vk::AccessFlags2::TRANSFER_WRITE)];
            d.cmd_pipeline_barrier2(
                cmd,
                &vk::DependencyInfo::default().image_memory_barriers(&to_dst),
            );
            d.cmd_copy_buffer_to_image(cmd, staging, self.image, dst, &regions);
            let release = [barrier
                .old_layout(dst)
                .new_layout(vk::ImageLayout::GENERAL)
                .src_stage_mask(vk::PipelineStageFlags2::COPY)
                .src_access_mask(vk::AccessFlags2::TRANSFER_WRITE)
                .src_queue_family_index(g.queue_family)
                .dst_queue_family_index(g.foreign_family)];
            d.cmd_pipeline_barrier2(
                cmd,
                &vk::DependencyInfo::default().image_memory_barriers(&release),
            );
            d.end_command_buffer(cmd).map_err(err("vkEnd"))?;
            let fence = d
                .create_fence(&Default::default(), None)
                .map_err(err("vkCreateFence"))?;
            let submit = [vk::SubmitInfo::default().command_buffers(&cmds)];
            d.queue_submit(g.queue, &submit, fence)
                .map_err(err("vkQueueSubmit"))?;
            d.wait_for_fences(&[fence], true, 5_000_000_000)
                .map_err(err("vkWaitForFences"))?;
            d.destroy_fence(fence, None);
            d.destroy_command_pool(pool, None);
            d.destroy_buffer(staging, None);
            d.free_memory(memory, None);
        }
        Ok(())
    }

    /// whoever reads this buffer waits until `sync_file` is signaled.
    pub fn attach_fence(&self, sync_file: OwnedFd) -> io::Result<()> {
        // DMA_BUF_IOCTL_IMPORT_SYNC_FILE: _IOW('b', 3, struct { u32 flags; s32 fd; })
        const IMPORT_SYNC_FILE: u64 = 0x4008_6203;
        const DMA_BUF_SYNC_WRITE: i32 = 2;
        let mut arg = [DMA_BUF_SYNC_WRITE, sync_file.as_raw_fd()];
        match unsafe { libc::ioctl(self.fd.as_raw_fd(), IMPORT_SYNC_FILE, arg.as_mut_ptr()) } {
            0 => Ok(()),
            _ => Err(io::Error::last_os_error()),
        }
    }
}

impl Drop for Exported {
    fn drop(&mut self) {
        let d = &self.gpu.device;
        unsafe {
            d.destroy_image_view(self.view, None);
            d.destroy_image(self.image, None);
            d.free_memory(self.memory, None);
        }
    }
}
