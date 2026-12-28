//! tables generated from the protocol xml files by `build.rs`.

use crate::abi::{IfaceDesc, MsgDesc};

/// array of interface pointers; wrapped so it can live in a `static`.
#[repr(transparent)]
pub struct Types<const N: usize>([*const IfaceDesc; N]);
unsafe impl<const N: usize> Sync for Types<N> {}

include!(concat!(env!("OUT_DIR"), "/proto.rs"));

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::CStr;

    fn request(i: &IfaceDesc, op: u32) -> &MsgDesc {
        assert!(op < i.n_requests);
        unsafe { &*i.requests.add(op as usize) }
    }

    fn sig(i: &IfaceDesc, op: u32) -> &str {
        let s = unsafe { CStr::from_ptr(request(i, op).sig.cast()) };
        s.to_str().unwrap()
    }

    fn arg_type(i: &IfaceDesc, op: u32, arg: usize) -> &str {
        let t = unsafe { &**request(i, op).types.add(arg) };
        unsafe { CStr::from_ptr(t.name) }.to_str().unwrap()
    }

    #[test]
    fn bind_signature_is_expanded() {
        assert_eq!(sig(&WL_REGISTRY, 0), "usun");
    }

    #[test]
    fn attach_takes_nullable_buffer() {
        assert_eq!(sig(&WL_SURFACE, 1), "Oii");
        assert_eq!(arg_type(&WL_SURFACE, 1, 0), "wl_buffer");
    }

    #[test]
    fn create_pool_has_fd() {
        assert_eq!(sig(&WL_SHM, 0), "nhi");
        assert_eq!(arg_type(&WL_SHM, 0, 0), "wl_shm_pool");
    }

    #[test]
    fn destroy_is_destructor() {
        assert_eq!(request(&WL_SURFACE, 0).destructor, 1);
        assert_eq!(request(&WL_SURFACE, 1).destructor, 0);
    }

    #[test]
    fn since_is_recorded() {
        assert_eq!(request(&WL_SURFACE, 0).since, 1);
        assert_eq!(request(&WL_SURFACE, 9).since, 4); // damage_buffer
    }

    #[test]
    fn toplevel_configure_event() {
        assert_eq!(ev::xdg_toplevel::CONFIGURE, (0, c"iia"));
    }
}
