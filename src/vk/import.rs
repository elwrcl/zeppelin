//! a gpu image that can be sampled, from the client's dmabuf.

use super::shot::Canvas;
use super::texture::COLOR_RANGE;
use super::*;
use crate::dmabuf::{ABGR8888, ARGB8888, Attributes, Importer, NV12, XBGR8888, XRGB8888};
use std::any::Any;
use std::cell::RefCell;
use std::os::fd::{AsRawFd, IntoRawFd};
use std::rc::Rc;

pub struct Imported {
    pub attributes: Attributes,
    pub image: vk::Image,
    pub view: vk::ImageView,
    /// two-plane YUV; needs its own pipeline.
    pub yuv: bool,
    pub opaque: bool,
    /// its view as a capture target; set up the first time it is asked for.
    target: RefCell<Option<Rc<Canvas>>>,
    /// Vulkan nesnelerinin sahibi. Bununla birlikte silinirler.
    owner: Box<dyn Any>,
}

/// the Vulkan counterpart of the format.
pub fn vk_format(fourcc: u32) -> Option<vk::Format> {
    match fourcc {
        XRGB8888 | ARGB8888 => Some(vk::Format::B8G8R8A8_UNORM),
        XBGR8888 | ABGR8888 => Some(vk::Format::R8G8B8A8_UNORM),
        NV12 => Some(vk::Format::G8_B8R8_2PLANE_420_UNORM),
        _ => None,
    }
}

struct Resources {
    gpu: Arc<Gpu>,
    image: vk::Image,
    view: vk::ImageView,
    memory: vk::DeviceMemory,
}

impl Drop for Resources {
    fn drop(&mut self) {
        let d = &self.gpu.device;
        unsafe {
            d.destroy_image_view(self.view, None);
            d.destroy_image(self.image, None);
            d.free_memory(self.memory, None);
        }
    }
}

fn inode(fd: &impl AsRawFd) -> Option<u64> {
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    (unsafe { libc::fstat(fd.as_raw_fd(), &mut st) } == 0).then_some(st.st_ino)
}

impl Imported {
    /// for tests without a gpu: a buffer with no image.
    pub fn placeholder(attributes: Attributes) -> Imported {
        Imported {
            yuv: attributes.format == NV12,
            opaque: attributes.format == XRGB8888,
            attributes,
            image: vk::Image::null(),
            view: vk::ImageView::null(),
            target: RefCell::default(),
            owner: Box::new(()),
        }
    }

    pub fn new(gpu: &Arc<Gpu>, a: Attributes) -> Result<Imported> {
        let format = vk_format(a.format).ok_or("unknown format")?;
        let yuv = a.format == NV12;
        let opaque = yuv || matches!(a.format, XRGB8888 | XBGR8888);
        let first = inode(&a.planes[0].fd);
        if a.planes.iter().any(|p| inode(&p.fd) != first) {
            return Err("planes live in different buffers".into());
        }
        let d = &gpu.device;
        // if an error happens midway, Drop releases the fields filled up to then.
        let mut r = Resources {
            gpu: gpu.clone(),
            image: vk::Image::null(),
            view: vk::ImageView::null(),
            memory: vk::DeviceMemory::null(),
        };
        unsafe {
            let layout = |p: &crate::dmabuf::Plane| vk::SubresourceLayout {
                offset: p.offset as u64,
                row_pitch: p.stride as u64,
                ..Default::default()
            };
            let layouts: Vec<_> = a.planes.iter().map(layout).collect();
            let mut explicit = vk::ImageDrmFormatModifierExplicitCreateInfoEXT::default()
                .drm_format_modifier(a.modifier)
                .plane_layouts(&layouts);
            let handle = vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT;
            let mut external = vk::ExternalMemoryImageCreateInfo::default().handle_types(handle);
            let info = vk::ImageCreateInfo::default()
                .image_type(vk::ImageType::TYPE_2D)
                .format(format)
                .extent(vk::Extent3D {
                    width: a.width as u32,
                    height: a.height as u32,
                    depth: 1,
                })
                .mip_levels(1)
                .array_layers(1)
                .samples(vk::SampleCountFlags::TYPE_1)
                .tiling(vk::ImageTiling::DRM_FORMAT_MODIFIER_EXT)
                .usage(vk::ImageUsageFlags::SAMPLED)
                .push_next(&mut explicit)
                .push_next(&mut external);
            r.image = d.create_image(&info, None).map_err(err("vkCreateImage"))?;

            r.memory = bind(gpu, r.image, &a.planes[0])?;

            let mut conversion =
                vk::SamplerYcbcrConversionInfo::default().conversion(gpu.ycbcr_conversion());
            let alpha = if opaque && !yuv {
                vk::ComponentSwizzle::ONE
            } else {
                vk::ComponentSwizzle::IDENTITY
            };
            let mut info = vk::ImageViewCreateInfo::default()
                .image(r.image)
                .view_type(vk::ImageViewType::TYPE_2D)
                .format(format)
                .components(vk::ComponentMapping {
                    a: alpha,
                    ..Default::default()
                })
                .subresource_range(COLOR_RANGE);
            if yuv {
                info = info.push_next(&mut conversion);
            }
            r.view = d
                .create_image_view(&info, None)
                .map_err(err("vkCreateImageView"))?;
        }
        Ok(Imported {
            attributes: a,
            image: r.image,
            view: r.view,
            yuv,
            opaque,
            target: RefCell::default(),
            owner: Box::new(r),
        })
    }

    /// the same memory, to draw on.
    pub fn target(&self, gpu: &Arc<Gpu>) -> Result<Rc<Canvas>> {
        let mut slot = self.target.borrow_mut();
        if slot.is_none() {
            *slot = Some(Rc::new(Canvas::import(gpu, &self.attributes)?));
        }
        Ok(slot.as_ref().expect("just made").clone())
    }

    /// destroys the Vulkan objects and gives back the definition; used when the device is renewed.
    pub fn into_attributes(self) -> Attributes {
        drop((self.owner, self.target));
        self.attributes
    }
}

/// binds dmabuf memory to the image. the image's planes are in the same memory.
pub(super) unsafe fn bind(
    gpu: &Gpu,
    image: vk::Image,
    plane: &crate::dmabuf::Plane,
) -> Result<vk::DeviceMemory> {
    let d = &gpu.device;
    let handle = vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT;
    unsafe {
        let req = d.get_image_memory_requirements(image);
        let size = libc::lseek(plane.fd.as_raw_fd(), 0, libc::SEEK_END);
        if size < 0 || req.size > size as u64 {
            return Err(format!("buffer has {size} bytes, image needs {}", req.size));
        }
        let fd = plane.fd.try_clone().map_err(|e| format!("dup: {e}"))?;
        let mut props = vk::MemoryFdPropertiesKHR::default();
        khr::external_memory_fd::Device::new(&gpu.instance, d)
            .get_memory_fd_properties(handle, fd.as_raw_fd(), &mut props)
            .map_err(err("vkGetMemoryFdPropertiesKHR"))?;
        let types = req.memory_type_bits & props.memory_type_bits;
        if types == 0 {
            return Err("no memory type can hold this buffer".into());
        }
        let mut dedicated = vk::MemoryDedicatedAllocateInfo::default().image(image);
        let raw = fd.into_raw_fd(); // a successful allocation takes ownership of the fd
        let mut import = vk::ImportMemoryFdInfoKHR::default()
            .handle_type(handle)
            .fd(raw);
        let info = vk::MemoryAllocateInfo::default()
            .allocation_size(req.size)
            .memory_type_index(types.trailing_zeros())
            .push_next(&mut dedicated)
            .push_next(&mut import);
        let memory = d.allocate_memory(&info, None).map_err(|e| {
            libc::close(raw);
            err("vkAllocateMemory")(e)
        })?;
        let bound = d.bind_image_memory(image, memory, 0);
        if let Err(e) = bound {
            d.free_memory(memory, None);
            return Err(err("vkBindImageMemory")(e));
        }
        Ok(memory)
    }
}

/// tells the server the formats the gpu can take, and the import.
pub struct VkImporter {
    gpu: Arc<Gpu>,
    formats: Vec<(u32, u64)>,
    /// the ones that can be drawn on.
    targets: Vec<(u32, u64)>,
    device: u64,
}

impl VkImporter {
    /// `None` if the gpu can't take any dmabuf.
    pub fn new(gpu: &Arc<Gpu>) -> Option<VkImporter> {
        let formats: Vec<_> = [XRGB8888, ARGB8888, XBGR8888, ABGR8888, NV12]
            .into_iter()
            .flat_map(|f| pairs(gpu, f, vk::ImageUsageFlags::SAMPLED))
            .collect();
        let targets = [XRGB8888, ARGB8888]
            .into_iter()
            .flat_map(|f| pairs(gpu, f, vk::ImageUsageFlags::COLOR_ATTACHMENT))
            .collect();
        let device = gpu.render_node()?;
        (!formats.is_empty()).then(|| VkImporter {
            gpu: gpu.clone(),
            formats,
            targets,
            device,
        })
    }
}

/// layouts that can be a draw target.
pub fn targets(gpu: &Gpu, format: u32) -> Vec<u64> {
    modifiers(gpu, format, vk::ImageUsageFlags::COLOR_ATTACHMENT)
}

fn pairs(gpu: &Gpu, format: u32, usage: vk::ImageUsageFlags) -> Vec<(u32, u64)> {
    let all = modifiers(gpu, format, usage).into_iter();
    all.map(|m| (format, m)).collect()
}

/// layouts that can be taken from outside and used for this.
fn modifiers(gpu: &Gpu, fourcc: u32, usage: vk::ImageUsageFlags) -> Vec<u64> {
    let Some(format) = vk_format(fourcc) else {
        return Vec::new();
    };
    unsafe {
        let query = |props: &mut [vk::DrmFormatModifierPropertiesEXT]| {
            let mut list = vk::DrmFormatModifierPropertiesListEXT::default();
            if !props.is_empty() {
                list = list.drm_format_modifier_properties(props);
            }
            let mut p = vk::FormatProperties2::default().push_next(&mut list);
            gpu.instance
                .get_physical_device_format_properties2(gpu.physical, format, &mut p);
            list.drm_format_modifier_count
        };
        let mut props = vec![Default::default(); query(&mut []) as usize];
        if !props.is_empty() {
            query(&mut props);
        }
        let importable = |m: &u64| {
            let mut external = vk::PhysicalDeviceExternalImageFormatInfo::default()
                .handle_type(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT);
            let mut modifier =
                vk::PhysicalDeviceImageDrmFormatModifierInfoEXT::default().drm_format_modifier(*m);
            let info = vk::PhysicalDeviceImageFormatInfo2::default()
                .format(format)
                .ty(vk::ImageType::TYPE_2D)
                .tiling(vk::ImageTiling::DRM_FORMAT_MODIFIER_EXT)
                .usage(usage)
                .push_next(&mut external)
                .push_next(&mut modifier);
            let mut e = vk::ExternalImageFormatProperties::default();
            let mut out = vk::ImageFormatProperties2::default().push_next(&mut e);
            let ok = gpu
                .instance
                .get_physical_device_image_format_properties2(gpu.physical, &info, &mut out)
                .is_ok();
            let features = e.external_memory_properties.external_memory_features;
            ok && features.contains(vk::ExternalMemoryFeatureFlags::IMPORTABLE)
        };
        // translucent windows are drawn too.
        let blends = |p: &&vk::DrmFormatModifierPropertiesEXT| {
            let blend = vk::FormatFeatureFlags::COLOR_ATTACHMENT_BLEND;
            let features = p.drm_format_modifier_tiling_features;
            usage != vk::ImageUsageFlags::COLOR_ATTACHMENT || features.contains(blend)
        };
        props
            .iter()
            .filter(blends)
            .map(|p| p.drm_format_modifier)
            .filter(importable)
            .collect()
    }
}

impl Importer for VkImporter {
    fn formats(&self) -> &[(u32, u64)] {
        &self.formats
    }
    fn device(&self) -> u64 {
        self.device
    }
    fn max_size(&self) -> u32 {
        self.gpu.max_size
    }
    fn import(&self, a: Attributes) -> Result<Imported> {
        Imported::new(&self.gpu, a)
    }
    fn targets(&self) -> &[(u32, u64)] {
        &self.targets
    }
}
