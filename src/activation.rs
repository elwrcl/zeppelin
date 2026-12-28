//! `xdg_activation_v1`: a program hands focus to another window. only the program the user
//! just used can do this.

use crate::abi::*;
use crate::asm::*;
use crate::proto::*;
use crate::server::{Server, add_object, event, server_of};
use crate::tree;
use std::ffi::{CStr, CString, c_char};
use std::time::{Duration, Instant};

const LIFETIME: Duration = Duration::from_secs(10);
/// stop a client from filling memory with tokens.
const MAX_TOKENS: usize = 64;

/// usable tokens.
#[derive(Default)]
pub struct Activation {
    tokens: Vec<(String, Instant)>,
}

fn random() -> Option<String> {
    let mut bytes = [0u8; 16];
    let n = unsafe { libc::getrandom(bytes.as_mut_ptr().cast(), bytes.len(), 0) };
    let text = || bytes.iter().map(|b| format!("{b:02x}")).collect();
    (n == bytes.len() as isize).then(text)
}

impl Activation {
    /// a token usable once.
    pub fn issue(&mut self) -> Option<String> {
        self.issue_at(Instant::now())
    }

    /// tests pass the time from outside so they can create old tokens.
    pub fn issue_at(&mut self, now: Instant) -> Option<String> {
        let token = random()?;
        self.tokens.retain(|t| t.1.elapsed() < LIFETIME);
        if self.tokens.len() == MAX_TOKENS {
            self.tokens.remove(0);
        }
        self.tokens.push((token.clone(), now));
        Some(token)
    }

    /// was the token valid? it never passes again.
    fn redeem(&mut self, token: &str) -> bool {
        self.tokens.retain(|t| t.1.elapsed() < LIFETIME);
        let at = self.tokens.iter().position(|t| t.0 == token);
        at.map(|i| self.tokens.remove(i)).is_some()
    }
}

/// `xdg_activation_token_v1` nesnesinin verisi.
#[derive(Default)]
struct Request {
    serial: Option<u32>,
    committed: bool,
}

pub(crate) unsafe extern "C" fn get_token(c: *mut Client, _: u32, args: *const Arg) -> i32 {
    unsafe {
        let data = Box::into_raw(Box::<Request>::default()) as u64;
        match add_object(c, (*args).v as u32, &XDG_ACTIVATION_TOKEN_V1, 1, data) {
            Ok(()) => 0,
            Err(e) => {
                free_token(data);
                e
            }
        }
    }
}

pub(crate) unsafe fn free_token(data: u64) {
    drop(unsafe { Box::from_raw(data as *mut Request) });
}

pub(crate) unsafe extern "C" fn token_destroy(c: *mut Client, id: u32, _: *const Arg) -> i32 {
    unsafe { free_token((*zp_object_get(c, id)).data) };
    0
}

unsafe fn request<'a>(c: *mut Client, id: u32) -> Result<&'a mut Request, i32> {
    const ALREADY_USED: u32 = 0;
    unsafe {
        let r = &mut *((*zp_object_get(c, id)).data as *mut Request);
        if r.committed {
            let msg = c"token is already committed".as_ptr();
            return Err(zp_post_error(c, id, ALREADY_USED, msg));
        }
        Ok(r)
    }
}

pub(crate) unsafe extern "C" fn set_serial(c: *mut Client, id: u32, args: *const Arg) -> i32 {
    match unsafe { request(c, id) } {
        Ok(r) => {
            r.serial = Some(unsafe { (*args).v as u32 });
            0
        }
        Err(e) => e,
    }
}

/// app name and surface: the decision looks only at the serial.
pub(crate) unsafe extern "C" fn set_hint(c: *mut Client, id: u32, _: *const Arg) -> i32 {
    unsafe { request(c, id) }.map_or_else(|e| e, |_| 0)
}

pub(crate) unsafe extern "C" fn commit(c: *mut Client, id: u32, _: *const Arg) -> i32 {
    unsafe {
        let r = match request(c, id) {
            Ok(r) => r,
            Err(e) => return e,
        };
        r.committed = true;
        let server = server_of(c);
        let seat = server.seat.as_ref();
        let earned = r
            .serial
            .is_some_and(|serial| seat.is_some_and(|s| s.touched_with(c, serial)));
        // a client that doesn't deserve it still gets a token, but it's useless.
        let token = if earned {
            server.activation.issue()
        } else {
            random()
        };
        let token = CString::new(token.unwrap_or_default()).expect("hex has no NUL");
        let ev = ev::xdg_activation_token_v1::DONE;
        event(c, id, ev, &[token.as_c_str().into()]);
    }
    0
}

pub(crate) unsafe extern "C" fn activate(c: *mut Client, _: u32, args: *const Arg) -> i32 {
    unsafe {
        let args = &*args.cast::<[Arg; 2]>();
        let token = CStr::from_ptr(args[0].v as *const c_char).to_string_lossy();
        let surface = tree::root_of(args[1].len as *mut Surface);
        let server: &mut Server = server_of(c);
        if server.activation.redeem(&token) {
            server.with_shell(|shell, _| shell.activate(surface));
            server.with_seat(|seat, server| {
                seat.follow_focus(server);
                seat.refresh(server);
            });
            server.core.dirty = 1;
        }
    }
    0
}
