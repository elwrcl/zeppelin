//! turning screens on and off: `zwlr_output_power_manager_v1`, the niri socket and first input.
//! only what is requested is kept here; the backend turns the light off.

use crate::abi::*;
use crate::asm::*;
use crate::input::HostInput;
use crate::proto::*;
use crate::screens::OutputId;
use crate::server::{Server, add_object, event, server_of};

#[derive(Default)]
pub struct Power {
    /// the backend can turn a screen off.
    pub supported: bool,
    dark: Vec<OutputId>,
    /// `zwlr_output_power_v1` nesneleri.
    objects: Vec<(*mut Client, u32, OutputId)>,
}

impl Power {
    pub fn is_dark(&self, id: OutputId) -> bool {
        self.dark.contains(&id)
    }

    pub(crate) fn forget_client(&mut self, c: *mut Client) {
        self.objects.retain(|o| o.0 != c);
    }

    unsafe fn tell(&self, &(c, id, output): &(*mut Client, u32, OutputId)) {
        let on = !self.is_dark(output) as u32;
        unsafe { event(c, id, ev::zwlr_output_power_v1::MODE, &[on.into()]) };
    }
}

impl Server {
    fn outputs_now(&self) -> Vec<OutputId> {
        let all = self.shell.iter().flat_map(|s| s.outputs());
        all.map(|s| s.id).collect()
    }

    /// turns all screens on or off.
    pub fn set_power(&mut self, on: bool) {
        for id in self.outputs_now() {
            self.set_output_power(id, on);
        }
    }

    pub fn set_output_power(&mut self, id: OutputId, on: bool) {
        let p = &mut self.power;
        if !p.supported || p.is_dark(id) != on {
            return;
        }
        match on {
            true => p.dark.retain(|d| *d != id),
            false => p.dark.push(id),
        }
        for o in p.objects.iter().filter(|o| o.2 == id) {
            unsafe { p.tell(o) };
        }
        self.settle_lock(); // a dimming screen shows nothing
        self.core.dirty = 1;
    }

    /// connected screens changed.
    pub(crate) fn power_outputs(&mut self) {
        let now = self.outputs_now();
        self.power.dark.retain(|d| now.contains(d));
        self.power.objects.retain(|&(c, id, output)| {
            let alive = now.contains(&output);
            if !alive {
                unsafe { event(c, id, ev::zwlr_output_power_v1::FAILED, &[]) };
            }
            alive
        });
    }

    /// the first press or motion that arrives while all screens are off only wakes them: `true`
    /// means it is given to nobody.
    pub(crate) fn wakes(&mut self, input: &HostInput) -> bool {
        let all = self.outputs_now();
        if all.is_empty() || !all.iter().all(|&id| self.power.is_dark(id)) {
            return false;
        }
        let acts = matches!(
            input,
            HostInput::Key(_, true, _)
                | HostInput::Button(_, true, _)
                | HostInput::Travel(_)
                | HostInput::Place(..)
                | HostInput::Scroll(..)
        );
        if acts {
            self.set_power(true);
        }
        acts
    }
}

pub(crate) unsafe extern "C" fn get_power(c: *mut Client, _: u32, args: *const Arg) -> i32 {
    unsafe {
        let new_id = (*args).v as u32;
        if let Err(e) = add_object(c, new_id, &ZWLR_OUTPUT_POWER_V1, 1, 0) {
            return e;
        }
        let server = server_of(c);
        let output = server.output_named_by(&*args.add(1));
        let Some(output) = output.filter(|_| server.power.supported) else {
            event(c, new_id, ev::zwlr_output_power_v1::FAILED, &[]);
            return 0;
        };
        let o = (c, new_id, output);
        server.power.tell(&o);
        server.power.objects.push(o);
    }
    0
}

pub(crate) unsafe extern "C" fn set_mode(c: *mut Client, id: u32, args: *const Arg) -> i32 {
    const INVALID_MODE: u32 = 1;
    unsafe {
        let mode = (*args).v as u32;
        if mode > 1 {
            return zp_post_error(c, id, INVALID_MODE, c"unknown mode".as_ptr());
        }
        let server = server_of(c);
        let mine = |o: &&(*mut Client, u32, OutputId)| (o.0, o.1) == (c, id);
        if let Some(output) = server.power.objects.iter().find(mine).map(|o| o.2) {
            server.set_output_power(output, mode == 1);
        }
    }
    0
}

pub(crate) unsafe extern "C" fn destroy(c: *mut Client, id: u32, _: *const Arg) -> i32 {
    let objects = unsafe { &mut server_of(c).power.objects };
    objects.retain(|o| (o.0, o.1) != (c, id));
    0
}
