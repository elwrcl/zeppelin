//! drawing to images that will be scanned out to the screen. one frame is in flight.

use super::shot::{Shooter, Shot};
use super::*;

/// the longest single wait; the shutdown is checked in between.
const WAIT_NS: u64 = 100_000_000;

pub struct Scanout {
    gpu: Arc<Gpu>,
    screen: Shooter,
    captures: Shooter,
    timeline: vk::Semaphore,
    value: u64,
}

impl Scanout {
    pub fn new(gpu: &Arc<Gpu>) -> Result<Scanout> {
        Ok(Scanout {
            gpu: gpu.clone(),
            screen: Shooter::new(gpu)?,
            captures: Shooter::new(gpu)?,
            timeline: gpu.timeline()?,
            value: 0,
        })
    }

    /// sends the screens' frames, then the captures. captures are a separate job: they don't delay the frame on
    /// screen. the previous submission must be finished.
    pub fn submit(&mut self, frames: &[Shot], captures: &[Shot]) -> Result<()> {
        let info =
            |&c: &vk::CommandBuffer| vk::CommandBufferSubmitInfo::default().command_buffer(c);
        let first = self.screen.record(frames)?;
        let first: Vec<_> = first.iter().map(info).collect();
        let second = self.captures.record(captures)?;
        let second: Vec<_> = second.iter().map(info).collect();
        let signal = |value| {
            [vk::SemaphoreSubmitInfo::default()
                .semaphore(self.timeline)
                .value(value)
                .stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS)]
        };
        let ends = [signal(self.value + 1), signal(self.value + 2)];
        self.value += 2;
        self.gpu.submit_all(&[
            vk::SubmitInfo2::default()
                .command_buffer_infos(&first)
                .signal_semaphore_infos(&ends[0]),
            vk::SubmitInfo2::default()
                .command_buffer_infos(&second)
                .signal_semaphore_infos(&ends[1]),
        ])
    }

    /// `true` if the screens' frames finished on the gpu. waits a short while.
    pub fn frame_done(&self) -> Result<bool> {
        self.gpu
            .wait_timeline(self.timeline, self.value - 1, WAIT_NS)
    }

    /// Yakalamalar da bittiyse `true`.
    pub fn all_done(&self) -> Result<bool> {
        self.gpu.wait_timeline(self.timeline, self.value, WAIT_NS)
    }
}

impl Drop for Scanout {
    fn drop(&mut self) {
        unsafe {
            let _ = self.gpu.device.device_wait_idle();
            self.gpu.device.destroy_semaphore(self.timeline, None);
        }
    }
}
