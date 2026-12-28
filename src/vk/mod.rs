//! vulkan setup. the command recording of the frames is in assembly (`record.s`).

pub mod export;
pub mod import;
pub mod offscreen;
pub mod scanout;
pub mod shot;
pub mod swapchain;
pub mod texture;
pub mod trial;

use crate::abi::Rect;
use ash::{khr, vk};
use std::ffi::{CStr, c_void};
use std::io::Cursor;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicUsize, Ordering};

macro_rules! include_spv {
    ($name:literal) => {
        include_bytes!(concat!(env!("OUT_DIR"), "/", $name, ".spv"))
    };
}

/// the format of all the targets and textures.
pub const FORMAT: vk::Format = vk::Format::B8G8R8A8_UNORM;

pub type Result<T> = std::result::Result<T, String>;

/// turns `VkResult` into text along with the call it came from.
pub(crate) fn err(what: &'static str) -> impl Fn(vk::Result) -> String {
    move |e| format!("{what}: {e}")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GpuKind {
    Hasvk,
    Llvmpipe,
}

impl GpuKind {
    fn driver_id(self) -> vk::DriverId {
        match self {
            GpuKind::Hasvk => vk::DriverId::INTEL_OPEN_SOURCE_MESA,
            GpuKind::Llvmpipe => vk::DriverId::MESA_LLVMPIPE,
        }
    }
}

/// the push constant block in `quad.vert`.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct Push {
    /// Piksel: x, y, en, boy.
    pub dst: [f32; 4],
    /// Doku: x, y, en, boy (0..1).
    pub src: [f32; 4],
    pub color: [f32; 4],
    pub target: [f32; 2],
    pub pad: [f32; 2],
}

/// `Draw::pipe` values.
pub const PIPE_SOLID: u32 = 0;
pub const PIPE_TEXTURE: u32 = 1;
/// a two-plane YUV image.
pub const PIPE_YUV: u32 = 2;
/// a texture, but pixels are smoothed when scaled.
pub const PIPE_SMOOTH: u32 = 3;
/// downscaled texture: four samples per pixel.
pub const PIPE_SHRINK: u32 = 4;

/// a single rectangle.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct Draw {
    pub view: vk::ImageView,
    pub push: Push,
    pub pipe: u32,
}

impl Draw {
    /// the pixels it touches, rounded outward.
    pub fn bounds(&self) -> Rect {
        let [x, y, w, h] = self.push.dst;
        Rect {
            x1: x.floor() as i32,
            y1: y.floor() as i32,
            x2: (x + w).ceil() as i32,
            y2: (y + h).ceil() as i32,
        }
    }
}

/// the area copied from the staging buffer to the texture.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Upload {
    pub staging: vk::Buffer,
    pub image: vk::Image,
    pub region: vk::BufferImageCopy2<'static>,
    /// the image was never written yet.
    pub first_use: u32,
}

/// the functions `record.s` calls.
#[repr(C)]
pub struct VkFns {
    pub begin: vk::PFN_vkBeginCommandBuffer,
    pub end: vk::PFN_vkEndCommandBuffer,
    pub barrier: vk::PFN_vkCmdPipelineBarrier2,
    pub copy: vk::PFN_vkCmdCopyBufferToImage2,
    pub begin_rendering: vk::PFN_vkCmdBeginRendering,
    pub end_rendering: vk::PFN_vkCmdEndRendering,
    pub set_viewport: vk::PFN_vkCmdSetViewport,
    pub set_scissor: vk::PFN_vkCmdSetScissor,
    pub bind_pipeline: vk::PFN_vkCmdBindPipeline,
    pub push_descriptor: vk::PFN_vkCmdPushDescriptorSetKHR,
    pub push_constants: vk::PFN_vkCmdPushConstants,
    pub draw: vk::PFN_vkCmdDraw,
}

/// `zp_record_frame` girdisi.
#[repr(C)]
pub struct FrameCtx {
    pub fns: *const VkFns,
    pub cmd: vk::CommandBuffer,
    pub image: vk::Image,
    pub view: vk::ImageView,
    pub width: u32,
    pub height: u32,
    pub final_layout: vk::ImageLayout,
    /// only this area is drawn.
    pub scissor: Rect,
    /// 1: the old content outside the area is kept; 0: the whole target starts with `clear`.
    pub load: u32,
    pub clear: [f32; 4],
    /// chosen with `Draw::pipe`.
    pub pipes: [vk::Pipeline; 5],
    pub layouts: [vk::PipelineLayout; 5],
    /// images of other processes: taken at the start of the frame, given back at the end.
    pub foreign: *const vk::Image,
    pub n_foreign: u32,
    pub queue_family: u32,
    pub foreign_family: u32,
    pub uploads: *const Upload,
    pub draws: *const Draw,
    pub n_uploads: u32,
    pub n_draws: u32,
}

/// the call that will report a device loss in a test.
#[derive(Clone, Copy, Debug, PartialEq)]
#[repr(u8)]
pub enum Fault {
    Submit = 1,
    Present,
    Acquire,
}

/// what is done in one frame.
#[derive(Clone, Copy)]
pub struct Pass<'a> {
    pub uploads: &'a [Upload],
    /// the clients' images, each one once.
    pub foreign: &'a [vk::Image],
    /// bottom to top.
    pub draws: &'a [Draw],
    pub clear: [f32; 4],
    /// area that may differ from the target's previous content; `None`: all of it.
    pub damage: Option<Rect>,
}

/// the damage accumulated in each of the targets written in turn.
#[derive(Default)]
pub struct DamageRing(Vec<Option<Rect>>);

impl DamageRing {
    /// `n` targets whose content is uncertain.
    pub fn new(n: usize) -> DamageRing {
        DamageRing(vec![None; n])
    }

    /// adds the new frame's damage to all targets.
    pub fn add(&mut self, damage: Rect) {
        for r in self.0.iter_mut().flatten() {
            unsafe { crate::asm::zp_rect_union(r, r, &damage) };
        }
    }

    /// the area to be drawn on target `i`; the target is now up to date.
    pub fn take(&mut self, i: usize) -> Option<Rect> {
        self.0[i].replace(Rect::default())
    }
}

/// the image that is a draw target.
#[derive(Clone, Copy)]
pub struct Target {
    pub image: vk::Image,
    pub view: vk::ImageView,
    pub extent: vk::Extent2D,
    /// the layout the image is left in when the frame ends.
    pub final_layout: vk::ImageLayout,
}

pub struct Gpu {
    pub entry: ash::Entry,
    pub instance: ash::Instance,
    pub physical: vk::PhysicalDevice,
    pub device: ash::Device,
    pub queue: vk::Queue,
    pub queue_family: u32,
    pub name: String,
    /// the driver's version.
    pub driver: String,
    /// the largest edge of an image.
    pub max_size: u32,
    memory: vk::PhysicalDeviceMemoryProperties,
    fns: VkFns,
    sampler: vk::Sampler,
    yuv_sampler: vk::Sampler,
    smooth_sampler: vk::Sampler,
    ycbcr: vk::SamplerYcbcrConversion,
    set_layouts: [vk::DescriptorSetLayout; 3],
    pipe_layout: vk::PipelineLayout,
    yuv_layout: vk::PipelineLayout,
    smooth_layout: vk::PipelineLayout,
    pipes: [vk::Pipeline; 5],
    /// the queue family representing users outside the driver.
    pub foreign_family: u32,
    render_node: Option<u64>,
    lost: AtomicBool,
    fault: AtomicU8,
    debug: Option<(ash::ext::debug_utils::Instance, vk::DebugUtilsMessengerEXT)>,
    /// validation layer counter; kept in the box because it holds the callback address.
    errors: Box<AtomicUsize>,
}

const VALIDATION: &CStr = c"VK_LAYER_KHRONOS_validation";

unsafe extern "system" fn on_message(
    severity: vk::DebugUtilsMessageSeverityFlagsEXT,
    _: vk::DebugUtilsMessageTypeFlagsEXT,
    data: *const vk::DebugUtilsMessengerCallbackDataEXT<'_>,
    user: *mut c_void,
) -> vk::Bool32 {
    unsafe {
        let text = (*data).message_as_c_str().unwrap_or(c"").to_string_lossy();
        eprintln!("vulkan {severity:?}: {text}");
        (*user.cast::<AtomicUsize>()).fetch_add(1, Ordering::Relaxed);
    }
    vk::FALSE
}

/// opens the library. never closed again: the driver's threads may still be there.
fn open_driver(path: &Path) -> Result<vk::PFN_vkGetInstanceProcAddrLUNARG> {
    let name = std::ffi::CString::new(path.as_os_str().as_encoded_bytes());
    let name = name.map_err(|e| e.to_string())?;
    unsafe {
        let library = libc::dlopen(name.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL);
        if library.is_null() {
            let why = CStr::from_ptr(libc::dlerror()).to_string_lossy();
            return Err(why.into_owned());
        }
        let entry = libc::dlsym(library, c"vk_icdGetInstanceProcAddr".as_ptr());
        if entry.is_null() {
            return Err(format!("{}: not a Vulkan driver", path.display()));
        }
        Ok(std::mem::transmute::<
            *mut c_void,
            vk::PFN_vkGetInstanceProcAddrLUNARG,
        >(entry))
    }
}

impl Gpu {
    /// `validate` is requested but the layer isn't installed: returns an error.
    pub fn new(kind: GpuKind, instance_exts: &[&CStr], validate: bool) -> Result<Arc<Gpu>> {
        unsafe { Self::create(kind, instance_exts, validate, None) }
    }

    /// `driver`: this library instead of the system's driver.
    pub fn with_driver(
        kind: GpuKind,
        instance_exts: &[&CStr],
        validate: bool,
        driver: Option<&Path>,
    ) -> Result<Arc<Gpu>> {
        let entry = driver.map(open_driver).transpose()?;
        unsafe { Self::create(kind, instance_exts, validate, entry) }
    }

    unsafe fn create(
        kind: GpuKind,
        instance_exts: &[&CStr],
        validate: bool,
        driver: Option<vk::PFN_vkGetInstanceProcAddrLUNARG>,
    ) -> Result<Arc<Gpu>> {
        unsafe {
            let entry = ash::Entry::load().map_err(|e| format!("libvulkan: {e}"))?;
            let app = vk::ApplicationInfo::default()
                .application_name(c"zeppelin")
                .api_version(vk::API_VERSION_1_3);
            let mut exts: Vec<_> = instance_exts.iter().map(|e| e.as_ptr()).collect();
            let mut layers = Vec::new();
            if validate {
                exts.push(ash::ext::debug_utils::NAME.as_ptr());
                layers.push(VALIDATION.as_ptr());
            }
            let given = [vk::DirectDriverLoadingInfoLUNARG {
                pfn_get_instance_proc_addr: driver.flatten(),
                ..Default::default()
            }];
            let mut list = vk::DirectDriverLoadingListLUNARG::default()
                .mode(vk::DirectDriverLoadingModeLUNARG::EXCLUSIVE)
                .drivers(&given);
            if driver.is_some() {
                exts.push(ash::lunarg::direct_driver_loading::NAME.as_ptr());
            }
            let mut info = vk::InstanceCreateInfo::default()
                .application_info(&app)
                .enabled_extension_names(&exts)
                .enabled_layer_names(&layers);
            if driver.is_some() {
                info = info.push_next(&mut list);
            }
            let instance = entry
                .create_instance(&info, None)
                .map_err(err("vkCreateInstance"))?;

            let errors = Box::new(AtomicUsize::new(0));
            let debug = if validate {
                use vk::DebugUtilsMessageSeverityFlagsEXT as Severity;
                let info = vk::DebugUtilsMessengerCreateInfoEXT::default()
                    .message_severity(Severity::ERROR | Severity::WARNING)
                    .message_type(vk::DebugUtilsMessageTypeFlagsEXT::VALIDATION)
                    .pfn_user_callback(Some(on_message))
                    .user_data(&raw const *errors as *mut c_void);
                let ext = ash::ext::debug_utils::Instance::new(&entry, &instance);
                let messenger = ext
                    .create_debug_utils_messenger(&info, None)
                    .map_err(err("vkCreateDebugUtilsMessengerEXT"))?;
                Some((ext, messenger))
            } else {
                None
            };

            let mut found = None;
            for p in instance
                .enumerate_physical_devices()
                .map_err(err("vkEnumeratePhysicalDevices"))?
            {
                let mut driver = vk::PhysicalDeviceDriverProperties::default();
                let mut props = vk::PhysicalDeviceProperties2::default().push_next(&mut driver);
                instance.get_physical_device_properties2(p, &mut props);
                let name = props.properties.device_name_as_c_str().unwrap_or(c"?");
                let name = name.to_string_lossy().into_owned();
                let max_size = props.properties.limits.max_image_dimension2_d;
                if driver.driver_id == kind.driver_id() {
                    let version = driver.driver_info_as_c_str().unwrap_or(c"?");
                    let version = version.to_string_lossy().into_owned();
                    found = Some((p, name, version, max_size));
                    break;
                }
            }
            let (physical, name, version, max_size) =
                found.ok_or_else(|| format!("{kind:?} driver not found"))?;
            let queue_family = instance
                .get_physical_device_queue_family_properties(physical)
                .iter()
                .position(|q| q.queue_flags.contains(vk::QueueFlags::GRAPHICS))
                .ok_or("no graphics queue")? as u32;

            let mut dev_exts = vec![
                khr::push_descriptor::NAME.as_ptr(),
                khr::external_semaphore_fd::NAME.as_ptr(),
                khr::external_memory_fd::NAME.as_ptr(),
                ash::ext::external_memory_dma_buf::NAME.as_ptr(),
                ash::ext::image_drm_format_modifier::NAME.as_ptr(),
            ];
            let available = instance
                .enumerate_device_extension_properties(physical)
                .map_err(err("vkEnumerateDeviceExtensionProperties"))?;
            let has = |name: &CStr| {
                available
                    .iter()
                    .any(|e| e.extension_name_as_c_str() == Ok(name))
            };
            let foreign_family = if has(ash::ext::queue_family_foreign::NAME) {
                dev_exts.push(ash::ext::queue_family_foreign::NAME.as_ptr());
                vk::QUEUE_FAMILY_FOREIGN_EXT
            } else {
                vk::QUEUE_FAMILY_EXTERNAL
            };
            let render_node = has(ash::ext::physical_device_drm::NAME)
                .then(|| {
                    let mut drm = vk::PhysicalDeviceDrmPropertiesEXT::default();
                    let mut p = vk::PhysicalDeviceProperties2::default().push_next(&mut drm);
                    instance.get_physical_device_properties2(physical, &mut p);
                    (drm.has_render != 0)
                        .then(|| libc::makedev(drm.render_major as u32, drm.render_minor as u32))
                })
                .flatten();
            if instance_exts.contains(&khr::surface::NAME) {
                dev_exts.push(khr::swapchain::NAME.as_ptr());
            }
            let queues = [vk::DeviceQueueCreateInfo::default()
                .queue_family_index(queue_family)
                .queue_priorities(&[1.0])];
            let mut f11 =
                vk::PhysicalDeviceVulkan11Features::default().sampler_ycbcr_conversion(true);
            let mut f12 = vk::PhysicalDeviceVulkan12Features::default().timeline_semaphore(true);
            let mut f13 = vk::PhysicalDeviceVulkan13Features::default()
                .dynamic_rendering(true)
                .synchronization2(true);
            let info = vk::DeviceCreateInfo::default()
                .queue_create_infos(&queues)
                .enabled_extension_names(&dev_exts)
                .push_next(&mut f11)
                .push_next(&mut f12)
                .push_next(&mut f13);
            let device = instance
                .create_device(physical, &info, None)
                .map_err(err("vkCreateDevice"))?;
            let queue = device.get_device_queue(queue_family, 0);
            let memory = instance.get_physical_device_memory_properties(physical);

            let (v10, v13) = (device.fp_v1_0(), device.fp_v1_3());
            let fns = VkFns {
                begin: v10.begin_command_buffer,
                end: v10.end_command_buffer,
                barrier: v13.cmd_pipeline_barrier2,
                copy: v13.cmd_copy_buffer_to_image2,
                begin_rendering: v13.cmd_begin_rendering,
                end_rendering: v13.cmd_end_rendering,
                set_viewport: v10.cmd_set_viewport,
                set_scissor: v10.cmd_set_scissor,
                bind_pipeline: v10.cmd_bind_pipeline,
                push_descriptor: khr::push_descriptor::Device::new(&instance, &device)
                    .fp()
                    .cmd_push_descriptor_set_khr,
                push_constants: v10.cmd_push_constants,
                draw: v10.cmd_draw,
            };

            let info = vk::SamplerCreateInfo::default()
                .address_mode_u(vk::SamplerAddressMode::CLAMP_TO_EDGE)
                .address_mode_v(vk::SamplerAddressMode::CLAMP_TO_EDGE);
            let sampler = device
                .create_sampler(&info, None)
                .map_err(err("vkCreateSampler"))?;
            let (ycbcr, yuv_sampler) = yuv_sampler(&instance, physical, &device)?;
            let (set, pipe_layout) = layout(&device, sampler)?;
            let (yuv_set, yuv_layout) = layout(&device, yuv_sampler)?;
            let info = info
                .mag_filter(vk::Filter::LINEAR)
                .min_filter(vk::Filter::LINEAR);
            let smooth_sampler = device
                .create_sampler(&info, None)
                .map_err(err("vkCreateSampler"))?;
            let (smooth_set, smooth_layout) = layout(&device, smooth_sampler)?;
            // the YUV conversion is done by the sampler; the shader is the same.
            let pipes = [
                pipeline(&device, pipe_layout, include_spv!("solid.frag"))?,
                pipeline(&device, pipe_layout, include_spv!("quad.frag"))?,
                pipeline(&device, yuv_layout, include_spv!("quad.frag"))?,
                pipeline(&device, smooth_layout, include_spv!("quad.frag"))?,
                pipeline(&device, smooth_layout, include_spv!("shrink.frag"))?,
            ];

            Ok(Arc::new(Gpu {
                entry,
                instance,
                physical,
                device,
                queue,
                queue_family,
                name,
                driver: version,
                max_size,
                memory,
                fns,
                sampler,
                yuv_sampler,
                smooth_sampler,
                ycbcr,
                set_layouts: [set, yuv_set, smooth_set],
                pipe_layout,
                yuv_layout,
                smooth_layout,
                pipes,
                foreign_family,
                render_node,
                lost: AtomicBool::new(false),
                fault: AtomicU8::new(0),
                debug,
                errors,
            }))
        }
    }

    /// the warnings and errors the validation layer has reported so far.
    pub fn validation_errors(&self) -> usize {
        self.errors.load(Ordering::Relaxed)
    }

    /// the device was lost: it accepts no work; a new `Gpu` is needed.
    pub fn is_lost(&self) -> bool {
        self.lost.load(Ordering::Relaxed)
    }

    /// for tests: this call's next use ends with a device loss.
    pub fn simulate_loss(&self, at: Fault) {
        self.fault.store(at as u8, Ordering::Relaxed);
    }

    /// notes a device loss. every `VkResult` on the frame path must pass through here; otherwise
    /// the loss is taken for an ordinary error and ends the session.
    pub(crate) fn note<T>(
        &self,
        r: std::result::Result<T, vk::Result>,
    ) -> std::result::Result<T, vk::Result> {
        if matches!(r, Err(vk::Result::ERROR_DEVICE_LOST)) {
            self.lost.store(true, Ordering::Relaxed);
        }
        r
    }

    /// makes the `call`, or fakes a loss if asked to.
    pub(crate) fn call<T>(
        &self,
        site: Fault,
        call: impl FnOnce() -> std::result::Result<T, vk::Result>,
    ) -> std::result::Result<T, vk::Result> {
        let faulty = self.fault.load(Ordering::Relaxed) == site as u8;
        self.note(if faulty {
            Err(vk::Result::ERROR_DEVICE_LOST)
        } else {
            call()
        })
    }

    /// hands the work to the queue. only one thread should use the queue.
    pub fn submit(&self, info: &vk::SubmitInfo2) -> Result<()> {
        self.submit_all(&[*info])
    }

    /// `submit`, for several jobs that run in order.
    pub fn submit_all(&self, all: &[vk::SubmitInfo2]) -> Result<()> {
        self.call(Fault::Submit, || unsafe {
            self.device
                .queue_submit2(self.queue, all, vk::Fence::null())
        })
        .map_err(err("vkQueueSubmit2"))
    }

    pub(crate) fn ycbcr_conversion(&self) -> vk::SamplerYcbcrConversion {
        self.ycbcr
    }

    /// the `dev_t` value of the render node: the first node the software driver allocates client buffers on.
    pub fn render_node(&self) -> Option<u64> {
        use std::os::unix::fs::MetadataExt;
        let first = || {
            std::fs::metadata("/dev/dri/renderD128")
                .ok()
                .map(|m| m.rdev())
        };
        self.render_node.or_else(first)
    }

    /// records the frame into `cmd`, including the start and end.
    pub fn record(&self, cmd: vk::CommandBuffer, target: Target, pass: &Pass) -> Result<()> {
        let vk::Extent2D { width, height } = target.extent;
        let whole = Rect {
            x1: 0,
            y1: 0,
            x2: width as i32,
            y2: height as i32,
        };
        let mut scissor = whole;
        let mut visible = Vec::new();
        let mut draws = pass.draws;
        if let Some(damage) = pass.damage {
            let any = unsafe { crate::asm::zp_rect_intersect(&mut scissor, &damage, &whole) };
            if any == 0 {
                // an implicit window's upload alone is not valid; redrawing a single pixel as it is is harmless.
                scissor = Rect {
                    x1: 0,
                    y1: 0,
                    x2: 1,
                    y2: 1,
                };
            }
            // over protected content the area starts over with the background color.
            visible.push(Draw {
                view: vk::ImageView::null(),
                push: Push {
                    dst: [0.0, 0.0, width as f32, height as f32],
                    src: [0.0; 4],
                    color: pass.clear,
                    target: [width as f32, height as f32],
                    pad: [0.0; 2],
                },
                pipe: PIPE_SOLID,
            });
            visible.extend(pass.draws.iter().filter(|d| {
                let mut r = Rect::default();
                unsafe { crate::asm::zp_rect_intersect(&mut r, &d.bounds(), &scissor) != 0 }
            }));
            draws = &visible;
        }
        let ctx = FrameCtx {
            fns: &self.fns,
            cmd,
            image: target.image,
            view: target.view,
            width,
            height,
            final_layout: target.final_layout,
            scissor,
            load: pass.damage.is_some() as u32,
            clear: pass.clear,
            pipes: self.pipes,
            layouts: [
                self.pipe_layout,
                self.pipe_layout,
                self.yuv_layout,
                self.smooth_layout,
                self.smooth_layout,
            ],
            foreign: pass.foreign.as_ptr(),
            n_foreign: pass.foreign.len() as u32,
            queue_family: self.queue_family,
            foreign_family: self.foreign_family,
            uploads: pass.uploads.as_ptr(),
            draws: draws.as_ptr(),
            n_uploads: pass.uploads.len() as u32,
            n_draws: draws.len() as u32,
        };
        let result = unsafe { crate::asm::zp_record_frame(&ctx) };
        vk::Result::from_raw(result)
            .result()
            .map_err(err("zp_record_frame"))
    }

    /// allocates memory with the wanted flags.
    pub fn allocate(
        &self,
        req: vk::MemoryRequirements,
        flags: vk::MemoryPropertyFlags,
    ) -> Result<vk::DeviceMemory> {
        let types = &self.memory.memory_types[..self.memory.memory_type_count as usize];
        let index = (0..types.len())
            .find(|&i| {
                req.memory_type_bits & 1 << i != 0 && types[i].property_flags.contains(flags)
            })
            .ok_or_else(|| format!("no suitable memory type: {flags:?}"))?;
        let info = vk::MemoryAllocateInfo::default()
            .allocation_size(req.size)
            .memory_type_index(index as u32);
        unsafe { self.device.allocate_memory(&info, None) }.map_err(err("vkAllocateMemory"))
    }

    pub fn command_buffers(&self, n: u32) -> Result<(vk::CommandPool, Vec<vk::CommandBuffer>)> {
        let info = vk::CommandPoolCreateInfo::default()
            .flags(vk::CommandPoolCreateFlags::RESET_COMMAND_BUFFER)
            .queue_family_index(self.queue_family);
        let pool = unsafe { self.device.create_command_pool(&info, None) }
            .map_err(err("vkCreateCommandPool"))?;
        let info = vk::CommandBufferAllocateInfo::default()
            .command_pool(pool)
            .command_buffer_count(n);
        let cmds = unsafe { self.device.allocate_command_buffers(&info) }
            .map_err(err("vkAllocateCommandBuffers"))?;
        Ok((pool, cmds))
    }

    pub fn timeline(&self) -> Result<vk::Semaphore> {
        let mut kind =
            vk::SemaphoreTypeCreateInfo::default().semaphore_type(vk::SemaphoreType::TIMELINE);
        let info = vk::SemaphoreCreateInfo::default().push_next(&mut kind);
        unsafe { self.device.create_semaphore(&info, None) }.map_err(err("vkCreateSemaphore"))
    }

    /// `true` if the timeline reached `value`; `false` if the time ran out. running out is not an error:
    /// the kernel resets a locked GPU, and then a device loss is reported.
    pub fn wait_timeline(
        &self,
        semaphore: vk::Semaphore,
        value: u64,
        timeout_ns: u64,
    ) -> Result<bool> {
        let (semaphores, values) = ([semaphore], [value]);
        let info = vk::SemaphoreWaitInfo::default()
            .semaphores(&semaphores)
            .values(&values);
        let result = unsafe { self.device.wait_semaphores(&info, timeout_ns) };
        match self.note(result) {
            Ok(()) => Ok(true),
            Err(vk::Result::TIMEOUT) => Ok(false),
            Err(e) => Err(err("vkWaitSemaphores")(e)),
        }
    }
}

impl Drop for Gpu {
    fn drop(&mut self) {
        unsafe {
            let d = &self.device;
            let _ = d.device_wait_idle();
            for p in self.pipes {
                d.destroy_pipeline(p, None);
            }
            d.destroy_pipeline_layout(self.pipe_layout, None);
            d.destroy_pipeline_layout(self.yuv_layout, None);
            d.destroy_pipeline_layout(self.smooth_layout, None);
            for l in self.set_layouts {
                d.destroy_descriptor_set_layout(l, None);
            }
            d.destroy_sampler(self.sampler, None);
            d.destroy_sampler(self.yuv_sampler, None);
            d.destroy_sampler(self.smooth_sampler, None);
            d.destroy_sampler_ycbcr_conversion(self.ycbcr, None);
            d.destroy_device(None);
            if let Some((ext, messenger)) = &self.debug {
                ext.destroy_debug_utils_messenger(*messenger, None);
            }
            self.instance.destroy_instance(None);
        }
    }
}

unsafe fn shader(device: &ash::Device, spv: &[u8]) -> Result<vk::ShaderModule> {
    let code = ash::util::read_spv(&mut Cursor::new(spv)).map_err(|e| e.to_string())?;
    let info = vk::ShaderModuleCreateInfo::default().code(&code);
    unsafe { device.create_shader_module(&info, None) }.map_err(err("vkCreateShaderModule"))
}

/// BT.709 for NV12, limited range.
unsafe fn yuv_sampler(
    instance: &ash::Instance,
    physical: vk::PhysicalDevice,
    device: &ash::Device,
) -> Result<(vk::SamplerYcbcrConversion, vk::Sampler)> {
    let format = vk::Format::G8_B8R8_2PLANE_420_UNORM;
    unsafe {
        let features = instance
            .get_physical_device_format_properties(physical, format)
            .optimal_tiling_features;
        let linear = vk::FormatFeatureFlags::SAMPLED_IMAGE_YCBCR_CONVERSION_LINEAR_FILTER;
        let filter = if features.contains(linear) {
            vk::Filter::LINEAR
        } else {
            vk::Filter::NEAREST
        };
        // in H.264 the color samples sit at the same place as the brightness horizontally and in the middle vertically.
        let cosited = vk::FormatFeatureFlags::COSITED_CHROMA_SAMPLES;
        let x = if features.contains(cosited) {
            vk::ChromaLocation::COSITED_EVEN
        } else {
            vk::ChromaLocation::MIDPOINT
        };
        let y = if features.contains(vk::FormatFeatureFlags::MIDPOINT_CHROMA_SAMPLES) {
            vk::ChromaLocation::MIDPOINT
        } else {
            vk::ChromaLocation::COSITED_EVEN
        };
        let info = vk::SamplerYcbcrConversionCreateInfo::default()
            .format(format)
            .ycbcr_model(vk::SamplerYcbcrModelConversion::YCBCR_709)
            .ycbcr_range(vk::SamplerYcbcrRange::ITU_NARROW)
            .x_chroma_offset(x)
            .y_chroma_offset(y)
            .chroma_filter(filter);
        let conversion = device
            .create_sampler_ycbcr_conversion(&info, None)
            .map_err(err("vkCreateSamplerYcbcrConversion"))?;
        let mut link = vk::SamplerYcbcrConversionInfo::default().conversion(conversion);
        let info = vk::SamplerCreateInfo::default()
            .mag_filter(filter)
            .min_filter(filter)
            .address_mode_u(vk::SamplerAddressMode::CLAMP_TO_EDGE)
            .address_mode_v(vk::SamplerAddressMode::CLAMP_TO_EDGE)
            .address_mode_w(vk::SamplerAddressMode::CLAMP_TO_EDGE)
            .push_next(&mut link);
        let sampler = device
            .create_sampler(&info, None)
            .map_err(err("vkCreateSampler"))?;
        Ok((conversion, sampler))
    }
}

/// one texture with a fixed sampler and a push constant block.
unsafe fn layout(
    device: &ash::Device,
    sampler: vk::Sampler,
) -> Result<(vk::DescriptorSetLayout, vk::PipelineLayout)> {
    unsafe {
        let samplers = [sampler];
        let bindings = [vk::DescriptorSetLayoutBinding::default()
            .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
            .descriptor_count(1)
            .stage_flags(vk::ShaderStageFlags::FRAGMENT)
            .immutable_samplers(&samplers)];
        let info = vk::DescriptorSetLayoutCreateInfo::default()
            .flags(vk::DescriptorSetLayoutCreateFlags::PUSH_DESCRIPTOR_KHR)
            .bindings(&bindings);
        let set = device
            .create_descriptor_set_layout(&info, None)
            .map_err(err("vkCreateDescriptorSetLayout"))?;
        let sets = [set];
        let ranges = [vk::PushConstantRange {
            stage_flags: vk::ShaderStageFlags::VERTEX | vk::ShaderStageFlags::FRAGMENT,
            offset: 0,
            size: size_of::<Push>() as u32,
        }];
        let info = vk::PipelineLayoutCreateInfo::default()
            .set_layouts(&sets)
            .push_constant_ranges(&ranges);
        let layout = device
            .create_pipeline_layout(&info, None)
            .map_err(err("vkCreatePipelineLayout"))?;
        Ok((set, layout))
    }
}

/// quad pipeline with premultiplied alpha blending and no corner input.
unsafe fn pipeline(
    device: &ash::Device,
    layout: vk::PipelineLayout,
    frag: &[u8],
) -> Result<vk::Pipeline> {
    unsafe {
        let vert = shader(device, include_spv!("quad.vert"))?;
        let frag = shader(device, frag)?;
        let stage = |stage, module| {
            vk::PipelineShaderStageCreateInfo::default()
                .stage(stage)
                .module(module)
                .name(c"main")
        };
        let stages = [
            stage(vk::ShaderStageFlags::VERTEX, vert),
            stage(vk::ShaderStageFlags::FRAGMENT, frag),
        ];
        let vertex = vk::PipelineVertexInputStateCreateInfo::default();
        let assembly = vk::PipelineInputAssemblyStateCreateInfo::default()
            .topology(vk::PrimitiveTopology::TRIANGLE_STRIP);
        let viewport = vk::PipelineViewportStateCreateInfo::default()
            .viewport_count(1)
            .scissor_count(1);
        let raster = vk::PipelineRasterizationStateCreateInfo::default().line_width(1.0);
        let samples = vk::PipelineMultisampleStateCreateInfo::default()
            .rasterization_samples(vk::SampleCountFlags::TYPE_1);
        let blend = [vk::PipelineColorBlendAttachmentState::default()
            .blend_enable(true)
            .src_color_blend_factor(vk::BlendFactor::ONE)
            .dst_color_blend_factor(vk::BlendFactor::ONE_MINUS_SRC_ALPHA)
            .src_alpha_blend_factor(vk::BlendFactor::ONE)
            .dst_alpha_blend_factor(vk::BlendFactor::ONE_MINUS_SRC_ALPHA)
            .color_write_mask(vk::ColorComponentFlags::RGBA)];
        let blend = vk::PipelineColorBlendStateCreateInfo::default().attachments(&blend);
        let dynamic = [vk::DynamicState::VIEWPORT, vk::DynamicState::SCISSOR];
        let dynamic = vk::PipelineDynamicStateCreateInfo::default().dynamic_states(&dynamic);
        let formats = [FORMAT];
        let mut rendering =
            vk::PipelineRenderingCreateInfo::default().color_attachment_formats(&formats);
        let info = vk::GraphicsPipelineCreateInfo::default()
            .stages(&stages)
            .vertex_input_state(&vertex)
            .input_assembly_state(&assembly)
            .viewport_state(&viewport)
            .rasterization_state(&raster)
            .multisample_state(&samples)
            .color_blend_state(&blend)
            .dynamic_state(&dynamic)
            .layout(layout)
            .push_next(&mut rendering);
        let made = device.create_graphics_pipelines(vk::PipelineCache::null(), &[info], None);
        device.destroy_shader_module(vert, None);
        device.destroy_shader_module(frag, None);
        Ok(made.map_err(|(_, e)| err("vkCreateGraphicsPipelines")(e))?[0])
    }
}
