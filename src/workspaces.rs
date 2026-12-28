//! `ext_workspace_manager_v1`: the list of workspaces and switching between them. each screen
//! is a group.

use crate::abi::*;
use crate::asm::*;
use crate::output::Outputs;
use crate::proto::*;
use crate::screens::OutputId;
use crate::server::{add_server_object, event, server_of};
use crate::view::{SpaceInfo, View};
use std::ffi::CString;

use ev::ext_workspace_group_handle_v1 as group;
use ev::ext_workspace_handle_v1 as handle;
use ev::ext_workspace_manager_v1 as manager;

struct Handle {
    /// 0 if the client destroyed it.
    id: u32,
    sent: SpaceInfo,
}

struct Group {
    output: OutputId,
    /// 0 if the client destroyed it.
    id: u32,
}

struct Manager {
    client: *mut Client,
    id: u32,
    groups: Vec<Group>,
    handles: Vec<Handle>,
    /// the switch waiting for `commit`.
    wanted: Option<u64>,
}

#[derive(Default)]
pub struct Workspaces {
    managers: Vec<Manager>,
}

impl Manager {
    fn send(&self, id: u32, ev: (u16, &std::ffi::CStr), args: &[Arg]) {
        if id != 0 {
            unsafe { event(self.client, id, ev, args) };
        }
    }

    fn describe(&self, id: u32, s: &SpaceInfo, old: Option<&SpaceInfo>) {
        const ACTIVE: u32 = 1;
        if old.is_none_or(|o| o.index != s.index) {
            let name = CString::new(s.index.to_string()).expect("digits");
            self.send(id, handle::NAME, &[name.as_c_str().into()]);
            let at = [s.index as u32];
            let bytes = Arg {
                v: at.as_ptr() as u64,
                len: 4,
            };
            self.send(id, handle::COORDINATES, &[bytes]);
        }
        if old.is_none_or(|o| o.active != s.active) {
            let state = if s.active { ACTIVE } else { 0 };
            self.send(id, handle::STATE, &[state.into()]);
        }
    }

    fn group_of(&self, s: &SpaceInfo) -> u32 {
        let on = |g: &&Group| s.output.as_ref().is_some_and(|o| o.0 == g.output);
        self.groups.iter().find(on).map_or(0, |g| g.id)
    }

    /// the new screen's group; bound if the client has an object for that screen.
    fn add_group(&mut self, output: OutputId, outputs: &Outputs) {
        let iface = &EXT_WORKSPACE_GROUP_HANDLE_V1;
        let Some(id) = (unsafe { add_server_object(self.client, iface, 1, 0) }) else {
            return;
        };
        self.send(self.id, manager::WORKSPACE_GROUP, &[id.into()]);
        self.send(id, group::CAPABILITIES, &[0u32.into()]);
        for output in outputs.of(self.client, output) {
            self.send(id, group::OUTPUT_ENTER, &[output.into()]);
        }
        self.groups.push(Group { output, id });
    }

    fn introduce(&mut self, s: &SpaceInfo) {
        const CAN_ACTIVATE: u32 = 1;
        let iface = &EXT_WORKSPACE_HANDLE_V1;
        let Some(id) = (unsafe { add_server_object(self.client, iface, 1, s.id) }) else {
            return;
        };
        self.send(self.id, manager::WORKSPACE, &[id.into()]);
        self.describe(id, s, None);
        self.send(id, handle::CAPABILITIES, &[CAN_ACTIVATE.into()]);
        self.send(self.group_of(s), group::WORKSPACE_ENTER, &[id.into()]);
        self.handles.push(Handle {
            id,
            sent: s.clone(),
        });
    }

    fn update(&mut self, view: &View, outputs: &Outputs) {
        let find = |id: u64| view.spaces.iter().find(|s| s.id == id);
        let mut changed = false;
        for (output, _) in &view.outputs {
            if !self.groups.iter().any(|g| g.output == *output) {
                self.add_group(*output, outputs);
                changed = true;
            }
        }
        let (alive, gone): (Vec<_>, Vec<_>) = std::mem::take(&mut self.handles)
            .into_iter()
            .partition(|h| find(h.sent.id).is_some());
        self.handles = alive;
        for h in gone.iter().filter(|h| h.id != 0) {
            self.send(
                self.group_of(&h.sent),
                group::WORKSPACE_LEAVE,
                &[h.id.into()],
            );
            self.send(h.id, handle::REMOVED, &[]);
            changed = true;
        }
        for i in 0..self.handles.len() {
            let h = &self.handles[i];
            let s = find(h.sent.id).expect("still there");
            if (s.index, s.active) != (h.sent.index, h.sent.active) {
                self.describe(h.id, s, Some(&h.sent));
                changed = true;
            }
            if s.output != h.sent.output && h.id != 0 {
                self.send(
                    self.group_of(&h.sent),
                    group::WORKSPACE_LEAVE,
                    &[h.id.into()],
                );
                self.send(self.group_of(s), group::WORKSPACE_ENTER, &[h.id.into()]);
                changed = true;
            }
            self.handles[i].sent = s.clone();
        }
        for s in &view.spaces {
            if !self.handles.iter().any(|h| h.sent.id == s.id) {
                self.introduce(s);
                changed = true;
            }
        }
        let alive = |g: &Group| view.outputs.iter().any(|o| o.0 == g.output);
        let (alive, gone): (Vec<_>, Vec<_>) = std::mem::take(&mut self.groups)
            .into_iter()
            .partition(alive);
        self.groups = alive;
        for g in gone {
            self.send(g.id, group::REMOVED, &[]);
            changed = true;
        }
        if changed {
            self.send(self.id, manager::DONE, &[]);
        }
    }
}

impl Workspaces {
    pub(crate) fn is_idle(&self) -> bool {
        self.managers.is_empty()
    }

    pub(crate) fn forget_client(&mut self, c: *mut Client) {
        self.managers.retain(|m| m.client != c);
    }

    pub(crate) fn update(&mut self, view: &View, outputs: &Outputs) {
        for m in &mut self.managers {
            m.update(view, outputs);
        }
    }

    /// the client bound the screen after the manager.
    pub(crate) fn output_bound(&self, c: *mut Client, output: u32, on: OutputId) {
        for m in self.managers.iter().filter(|m| m.client == c) {
            for g in m.groups.iter().filter(|g| g.output == on) {
                m.send(g.id, group::OUTPUT_ENTER, &[output.into()]);
                m.send(m.id, manager::DONE, &[]);
            }
        }
    }
}

pub(crate) unsafe fn bind(c: *mut Client, id: u32) {
    let server = unsafe { server_of(c) };
    let view = server.published();
    let mut m = Manager {
        client: c,
        id,
        groups: Vec::new(),
        handles: Vec::new(),
        wanted: None,
    };
    m.update(&view, &server.outputs);
    server.workspaces_out.managers.push(m);
}

unsafe fn managers<'a>(c: *mut Client) -> &'a mut Vec<Manager> {
    unsafe { &mut server_of(c).workspaces_out.managers }
}

pub(crate) unsafe extern "C" fn commit(c: *mut Client, id: u32, _: *const Arg) -> i32 {
    unsafe {
        let mine = |m: &&mut Manager| (m.client, m.id) == (c, id);
        let wanted = managers(c)
            .iter_mut()
            .find(mine)
            .and_then(|m| m.wanted.take());
        if let Some(number) = wanted {
            server_of(c).show_space(number);
        }
    }
    0
}

pub(crate) unsafe extern "C" fn stop(c: *mut Client, id: u32, _: *const Arg) -> i32 {
    unsafe {
        managers(c).retain(|m| (m.client, m.id) != (c, id));
        event(c, id, manager::FINISHED, &[]);
        zp_object_remove(c, id);
    }
    0
}

pub(crate) unsafe extern "C" fn activate(c: *mut Client, id: u32, _: *const Arg) -> i32 {
    unsafe {
        let space = (*zp_object_get(c, id)).data;
        let owns = |m: &&mut Manager| m.client == c && m.handles.iter().any(|h| h.id == id);
        if let Some(m) = managers(c).iter_mut().find(owns) {
            m.wanted = Some(space);
        }
    }
    0
}

pub(crate) unsafe extern "C" fn group_destroy(c: *mut Client, id: u32, _: *const Arg) -> i32 {
    for m in unsafe { managers(c) }.iter_mut().filter(|m| m.client == c) {
        for g in m.groups.iter_mut().filter(|g| g.id == id) {
            g.id = 0;
        }
    }
    0
}

pub(crate) unsafe extern "C" fn handle_destroy(c: *mut Client, id: u32, _: *const Arg) -> i32 {
    for m in unsafe { managers(c) }.iter_mut().filter(|m| m.client == c) {
        for h in m.handles.iter_mut().filter(|h| h.id == id) {
            h.id = 0;
        }
    }
    0
}
