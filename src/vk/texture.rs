//! the image where a window's content sits, and the staging buffer that fills it.

use super::*;
use crate::abi::Rect;

pub struct Texture {
    gpu: Arc<Gpu>,
    pub width: u32,
    pub height: u32,
    /// the alpha byte is ignored (XRGB).
    pub opaque: bool,
    pub view: vk::ImageView,
    image: vk::Image,
    memory: vk::DeviceMemory,
    staging: vk::Buffer,
    staging_memory: vk::DeviceMemory,
    mapped: *mut u8,
    used: bool,
}

impl Texture {
    pub fn new(gpu: &Arc<Gpu>, width: u32, height: u32, opaque: bool) -> Result<Texture> {
        let d = &gpu.device;
        if width.max(height) > gpu.max_size {
            return Err(format!("GPU limit is {}", gpu.max_size));
        }
        // if an error happens midway, Drop releases the fields filled up to then (null is freed).
        let mut t = Texture {
            gpu: gpu.clone(),
            width,
            height,
            opaque,
            view: vk::ImageView::null(),
            image: vk::Image::null(),
            memory: vk::DeviceMemory::null(),
            staging: vk::Buffer::null(),
            staging_memory: vk::DeviceMemory::null(),
            mapped: std::ptr::null_mut(),
            used: false,
        };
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
                .usage(vk::ImageUsageFlags::SAMPLED | vk::ImageUsageFlags::TRANSFER_DST);
            t.image = d.create_image(&info, None).map_err(err("vkCreateImage"))?;
            let req = d.get_image_memory_requirements(t.image);
            t.memory = gpu.allocate(req, vk::MemoryPropertyFlags::DEVICE_LOCAL)?;
            d.bind_image_memory(t.image, t.memory, 0)
                .map_err(err("vkBindImageMemory"))?;

            let alpha = if opaque {
                vk::ComponentSwizzle::ONE
            } else {
                vk::ComponentSwizzle::IDENTITY
            };
            let info = vk::ImageViewCreateInfo::default()
                .image(t.image)
                .view_type(vk::ImageViewType::TYPE_2D)
                .format(FORMAT)
                .components(vk::ComponentMapping {
                    a: alpha,
                    ..Default::default()
                })
                .subresource_range(COLOR_RANGE);
            t.view = d
                .create_image_view(&info, None)
                .map_err(err("vkCreateImageView"))?;

            let info = vk::BufferCreateInfo::default()
                .size(t.staging_len() as u64)
                .usage(vk::BufferUsageFlags::TRANSFER_SRC);
            t.staging = d
                .create_buffer(&info, None)
                .map_err(err("vkCreateBuffer"))?;
            let req = d.get_buffer_memory_requirements(t.staging);
            t.staging_memory = gpu.allocate(
                req,
                vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT,
            )?;
            d.bind_buffer_memory(t.staging, t.staging_memory, 0)
                .map_err(err("vkBindBufferMemory"))?;
            t.mapped = d
                .map_memory(
                    t.staging_memory,
                    0,
                    vk::WHOLE_SIZE,
                    vk::MemoryMapFlags::empty(),
                )
                .map_err(err("vkMapMemory"))?
                .cast();
        }
        Ok(t)
    }

    /// the image has never been loaded yet.
    pub fn is_fresh(&self) -> bool {
        !self.used
    }

    /// a prepared upload won't be used: the next one loads the whole image.
    pub fn skip_upload(&mut self) {
        self.used = false;
    }

    /// with the same content, on another device. the staging buffer always holds all of the content
    /// and stays readable even when the old device is lost.
    pub fn rebuild(&mut self, gpu: &Arc<Gpu>) -> Result<Texture> {
        let mut new = Texture::new(gpu, self.width, self.height, self.opaque)?;
        new.staging().copy_from_slice(self.staging());
        Ok(new)
    }

    fn staging_len(&self) -> usize {
        self.width as usize * self.height as usize * 4
    }

    /// staging buffer: packed BGRA rows.
    pub fn staging(&mut self) -> &mut [u8] {
        unsafe { std::slice::from_raw_parts_mut(self.mapped, self.staging_len()) }
    }

    /// loads `area` in the next frame; the first time, all of it. the returned value must be used: the first call
    /// marks the image as started.
    #[must_use]
    pub fn upload(&mut self, area: Rect) -> Upload {
        // an image never loaded has the rest empty (on a renewed device): the first time, everything goes.
        let area = match self.used {
            true => area,
            false => Rect {
                x1: 0,
                y1: 0,
                x2: self.width as i32,
                y2: self.height as i32,
            },
        };
        let first_use = !std::mem::replace(&mut self.used, true) as u32;
        let (x, y) = (area.x1 as u32, area.y1 as u32);
        let region = vk::BufferImageCopy2::default()
            .buffer_offset((y as u64 * self.width as u64 + x as u64) * 4)
            .buffer_row_length(self.width)
            .image_subresource(vk::ImageSubresourceLayers {
                aspect_mask: vk::ImageAspectFlags::COLOR,
                mip_level: 0,
                base_array_layer: 0,
                layer_count: 1,
            })
            .image_offset(vk::Offset3D {
                x: area.x1,
                y: area.y1,
                z: 0,
            })
            .image_extent(vk::Extent3D {
                width: area.x2 as u32 - x,
                height: area.y2 as u32 - y,
                depth: 1,
            });
        Upload {
            staging: self.staging,
            image: self.image,
            region,
            first_use,
        }
    }
}

impl Drop for Texture {
    fn drop(&mut self) {
        let d = &self.gpu.device;
        unsafe {
            d.destroy_image_view(self.view, None);
            d.destroy_image(self.image, None);
            d.free_memory(self.memory, None);
            d.destroy_buffer(self.staging, None);
            d.free_memory(self.staging_memory, None);
        }
    }
}

pub const COLOR_RANGE: vk::ImageSubresourceRange = vk::ImageSubresourceRange {
    aspect_mask: vk::ImageAspectFlags::COLOR,
    base_mip_level: 0,
    level_count: 1,
    base_array_layer: 0,
    layer_count: 1,
};
