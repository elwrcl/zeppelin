//! presentation to the window on the outer compositor. one frame is in flight.

use super::shot::{Shooter, Shot};
use super::texture::COLOR_RANGE;
use super::*;

/// how many invalid swapchains in a row are accepted.
const MAX_RETRIES: u32 = 5;

/// the longest single wait; the shutdown is checked in between.
const WAIT_NS: u64 = 100_000_000;

pub struct Swapchain {
    gpu: Arc<Gpu>,
    surface_fns: khr::surface::Instance,
    fns: khr::swapchain::Device,
    surface: vk::SurfaceKHR,
    handle: vk::SwapchainKHR,
    extent: vk::Extent2D,
    images: Vec<Image>,
    damage: DamageRing,
    acquired: vk::Semaphore,
    pool: vk::CommandPool,
    cmd: vk::CommandBuffer,
    shooter: Shooter,
    timeline: vk::Semaphore,
    frame: u64,
    /// no longer fits the surface; renewed before the next frame.
    stale: bool,
    failed_presents: u32,
}

struct Image {
    image: vk::Image,
    view: vk::ImageView,
    /// signaled when the drawing ends; the presentation waits for it.
    drawn: vk::Semaphore,
}

impl Swapchain {
    /// `surface`'i sahiplenir.
    pub fn new(gpu: &Arc<Gpu>, surface: vk::SurfaceKHR) -> Result<Swapchain> {
        let (pool, cmds) = gpu.command_buffers(1)?;
        let semaphore = unsafe { gpu.device.create_semaphore(&Default::default(), None) };
        Ok(Swapchain {
            gpu: gpu.clone(),
            surface_fns: khr::surface::Instance::new(&gpu.entry, &gpu.instance),
            fns: khr::swapchain::Device::new(&gpu.instance, &gpu.device),
            surface,
            handle: vk::SwapchainKHR::null(),
            extent: vk::Extent2D::default(),
            images: Vec::new(),
            damage: DamageRing::default(),
            acquired: semaphore.map_err(err("vkCreateSemaphore"))?,
            pool,
            cmd: cmds[0],
            shooter: Shooter::new(gpu)?,
            timeline: gpu.timeline()?,
            frame: 0,
            stale: true,
            failed_presents: 0,
        })
    }

    /// waits for the previous frame and gets the image to draw on; `None` if no empty image is there yet.
    /// when it returns the GPU is idle.
    pub fn acquire(&mut self, width: u32, height: u32) -> Result<Option<u32>> {
        if !self.wait_done()? {
            return Ok(None);
        }
        for _ in 0..MAX_RETRIES {
            if self.stale || (self.extent.width, self.extent.height) != (width, height) {
                self.recreate(width, height)?;
            }
            let got = self.gpu.call(Fault::Acquire, || unsafe {
                self.fns
                    .acquire_next_image(self.handle, WAIT_NS, self.acquired, vk::Fence::null())
            });
            match got {
                Ok((index, suboptimal)) => {
                    self.stale = suboptimal;
                    return Ok(Some(index));
                }
                Err(vk::Result::NOT_READY | vk::Result::TIMEOUT) => return Ok(None),
                // no event to wait for; renew at once and try again.
                Err(vk::Result::ERROR_OUT_OF_DATE_KHR) => self.stale = true,
                Err(e) => return Err(err("vkAcquireNextImageKHR")(e)),
            }
        }
        Err("swapchain keeps going out of date".into())
    }

    /// `true` if the last frame sent has finished. waits a short while.
    pub fn wait_done(&self) -> Result<bool> {
        self.gpu.wait_timeline(self.timeline, self.frame, WAIT_NS)
    }

    /// draws the image `acquire` gave and presents it. `false` if it couldn't be presented. captures
    /// are a separate job after the presentation: they don't delay the frame on screen.
    pub fn draw(&mut self, index: u32, pass: &Pass, shots: &[Shot]) -> Result<bool> {
        // the other images missed this frame; they complete when their turn comes.
        if let Some(d) = pass.damage {
            self.damage.add(d);
        }
        let damage = self.damage.take(index as usize);
        let pass = &Pass { damage, ..*pass };
        let image = &self.images[index as usize];
        let target = Target {
            image: image.image,
            view: image.view,
            extent: self.extent,
            final_layout: vk::ImageLayout::PRESENT_SRC_KHR,
        };
        self.gpu.record(self.cmd, target, pass)?;
        self.frame += 1;
        let info =
            |&c: &vk::CommandBuffer| vk::CommandBufferSubmitInfo::default().command_buffer(c);
        let cmds = [info(&self.cmd)];
        let shots: Vec<_> = self.shooter.record(shots)?.iter().map(info).collect();
        let wait = [vk::SemaphoreSubmitInfo::default()
            .semaphore(self.acquired)
            .stage_mask(vk::PipelineStageFlags2::COLOR_ATTACHMENT_OUTPUT)];
        let signal = [vk::SemaphoreSubmitInfo::default()
            .semaphore(image.drawn)
            .stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS)];
        let end = [vk::SemaphoreSubmitInfo::default()
            .semaphore(self.timeline)
            .value(self.frame)
            .stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS)];
        let submit = [
            vk::SubmitInfo2::default()
                .command_buffer_infos(&cmds)
                .wait_semaphore_infos(&wait)
                .signal_semaphore_infos(&signal),
            vk::SubmitInfo2::default()
                .command_buffer_infos(&shots)
                .signal_semaphore_infos(&end),
        ];
        let (chains, indices, drawn) = ([self.handle], [index], [image.drawn]);
        let present = vk::PresentInfoKHR::default()
            .swapchains(&chains)
            .image_indices(&indices)
            .wait_semaphores(&drawn);
        self.gpu.submit_all(&submit)?;
        let presented = self.gpu.call(Fault::Present, || unsafe {
            self.fns.queue_present(self.gpu.queue, &present)
        });
        match presented {
            Ok(suboptimal) => {
                self.stale |= suboptimal;
                self.failed_presents = 0;
                Ok(true)
            }
            Err(vk::Result::ERROR_OUT_OF_DATE_KHR) => {
                self.stale = true;
                self.failed_presents += 1;
                if self.failed_presents == MAX_RETRIES {
                    return Err("presentation keeps failing".into());
                }
                Ok(false)
            }
            Err(e) => Err(err("vkQueuePresentKHR")(e)),
        }
    }

    fn recreate(&mut self, width: u32, height: u32) -> Result<()> {
        let (gpu, surface) = (self.gpu.clone(), self.surface);
        unsafe {
            let caps = self
                .surface_fns
                .get_physical_device_surface_capabilities(gpu.physical, surface)
                .map_err(err("surface capabilities"))?;
            let formats = self
                .surface_fns
                .get_physical_device_surface_formats(gpu.physical, surface)
                .map_err(err("surface formats"))?;
            let format = formats
                .iter()
                .find(|f| f.format == FORMAT)
                .ok_or("surface does not support B8G8R8A8_UNORM")?;
            let modes = self
                .surface_fns
                .get_physical_device_surface_present_modes(gpu.physical, surface)
                .map_err(err("present modes"))?;
            let mode = match modes.contains(&vk::PresentModeKHR::MAILBOX) {
                true => vk::PresentModeKHR::MAILBOX,
                false => vk::PresentModeKHR::FIFO,
            };
            let max = if caps.max_image_count == 0 {
                u32::MAX
            } else {
                caps.max_image_count
            };
            let extent = vk::Extent2D {
                width: width.clamp(caps.min_image_extent.width, caps.max_image_extent.width),
                height: height.clamp(caps.min_image_extent.height, caps.max_image_extent.height),
            };
            let info = vk::SwapchainCreateInfoKHR::default()
                .surface(surface)
                .min_image_count(caps.min_image_count.max(3).min(max))
                .image_format(format.format)
                .image_color_space(format.color_space)
                .image_extent(extent)
                .image_array_layers(1)
                .image_usage(vk::ImageUsageFlags::COLOR_ATTACHMENT)
                .pre_transform(caps.current_transform)
                .composite_alpha(vk::CompositeAlphaFlagsKHR::OPAQUE)
                .present_mode(mode)
                // a partial draw relies on the old content; the covered pixels must be kept too.
                .clipped(false)
                .old_swapchain(self.handle);
            let new = gpu
                .note(self.fns.create_swapchain(&info, None))
                .map_err(err("vkCreateSwapchainKHR"))?;
            self.destroy_images();
            self.fns.destroy_swapchain(self.handle, None);
            self.handle = new;
            // the requested size is stored: even if it was cropped, it isn't renewed every frame.
            self.extent = vk::Extent2D { width, height };
            if (extent.width, extent.height) != (width, height) {
                return Err(format!("unsupported window size {width}x{height}"));
            }
            self.stale = false;
            let d = &gpu.device;
            for image in self
                .fns
                .get_swapchain_images(new)
                .map_err(err("vkGetSwapchainImages"))?
            {
                let info = vk::ImageViewCreateInfo::default()
                    .image(image)
                    .view_type(vk::ImageViewType::TYPE_2D)
                    .format(FORMAT)
                    .subresource_range(COLOR_RANGE);
                self.images.push(Image {
                    image,
                    view: d
                        .create_image_view(&info, None)
                        .map_err(err("vkCreateImageView"))?,
                    drawn: d
                        .create_semaphore(&Default::default(), None)
                        .map_err(err("vkCreateSemaphore"))?,
                });
            }
            self.damage = DamageRing::new(self.images.len());
        }
        Ok(())
    }

    /// waits until the presentation queue is empty too, then deletes the resources per image.
    unsafe fn destroy_images(&mut self) {
        let d = &self.gpu.device;
        unsafe {
            let _ = d.device_wait_idle();
            for i in self.images.drain(..) {
                d.destroy_image_view(i.view, None);
                d.destroy_semaphore(i.drawn, None);
            }
        }
    }
}

impl Drop for Swapchain {
    fn drop(&mut self) {
        unsafe {
            self.destroy_images();
            let d = &self.gpu.device;
            self.fns.destroy_swapchain(self.handle, None);
            self.surface_fns.destroy_surface(self.surface, None);
            d.destroy_semaphore(self.acquired, None);
            d.destroy_semaphore(self.timeline, None);
            d.destroy_command_pool(self.pool, None);
        }
    }
}
