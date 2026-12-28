//! object table and message decode/encode tests.

use crate::abi::*;
use crate::asm::*;
use crate::proto::*;
use crate::reference::{self, Val};
use proptest::collection::vec;
use proptest::prelude::*;
use std::ffi::CString;

unsafe extern "C" fn no_events(_: *mut Source, _: u32) {}

fn client() -> Box<Client> {
    let fd = unsafe { libc::dup(2) };
    Client::new(fd, std::ptr::null_mut(), no_events).unwrap()
}

fn add(c: &mut Client, id: u32) -> bool {
    unsafe { !zp_object_add(c, id, &WL_SURFACE, 4, 77).is_null() }
}

/// messages in `out_buf`: (object, opcode, body).
fn out_messages(c: &Client) -> Vec<(u32, u32, Vec<u32>)> {
    let words =
        unsafe { std::slice::from_raw_parts(c.out_buf.cast::<u32>(), c.out_len as usize / 4) };
    let (mut at, mut out) = (0, Vec::new());
    while at < words.len() {
        let n = (words[at + 1] >> 16) as usize / 4;
        let body = words[at + 2..at + n].to_vec();
        out.push((words[at], words[at + 1] & 0xffff, body));
        at += n;
    }
    out
}

fn to_val(t: char, a: &Arg) -> Val {
    match t {
        'i' | 'f' => {
            assert_eq!(a.v as i64, a.v as i32 as i64, "sign must be extended");
            Val::Int(a.v as i32)
        }
        'u' => Val::Uint(a.v.try_into().unwrap()),
        'n' => Val::NewId(a.v.try_into().unwrap()),
        'h' => Val::Fd(a.v as i32),
        _ if a.v == 0 => Val::Null,
        'o' | 'O' => Val::Object(a.v.try_into().unwrap()),
        _ => {
            let s = unsafe { std::slice::from_raw_parts(a.v as *const u8, a.len as usize) };
            Val::Bytes(s.to_vec())
        }
    }
}

fn decode_with(
    c: &mut Client,
    sig: &str,
    body: &[u32],
    types: &[*const IfaceDesc; 20],
) -> Result<Vec<Val>, i32> {
    let csig = CString::new(sig).unwrap();
    let desc = MsgDesc {
        handler: None,
        sig: csig.as_ptr().cast(),
        types: types.as_ptr(),
        since: 1,
        destructor: 0,
    };
    let mut args = [Arg { v: 9, len: 9 }; 20];
    let len = body.len() as u32 * 4;
    match unsafe { zp_wire_decode(c, body.as_ptr().cast(), len, &desc, args.as_mut_ptr()) } {
        0 => Ok(sig.chars().zip(&args).map(|(t, a)| to_val(t, a)).collect()),
        err => Err(err),
    }
}

fn decode(sig: &str, body: &[u32]) -> Result<Vec<Val>, i32> {
    decode_with(&mut client(), sig, body, &[std::ptr::null(); 20])
}

fn word(s: &[u8; 4]) -> u32 {
    u32::from_ne_bytes(*s)
}

#[test]
fn ids_must_be_dense() {
    let c = &mut *client(); // kimlik 1 = wl_display
    assert!(add(c, 2));
    assert!(!add(c, 4));
    assert!(!add(c, 2));
    assert!(!add(c, 0));
    assert!(add(c, 3));
}

#[test]
fn table_has_an_upper_limit() {
    let c = &mut *client();
    for id in 2..65536 {
        assert!(add(c, id));
    }
    assert!(!add(c, 65536));
    assert!(unsafe { zp_object_get(c, 65536) }.is_null());
    assert!(unsafe { zp_object_get(c, u32::MAX) }.is_null());
}

#[test]
fn get_returns_what_was_added() {
    let c = &mut *client();
    add(c, 2);
    let o = unsafe { &*zp_object_get(c, 2) };
    assert!(std::ptr::eq(o.iface, &WL_SURFACE));
    assert_eq!((o.data, o.version), (77, 4));
    assert!(unsafe { zp_object_get(c, 3) }.is_null());
}

#[test]
fn removed_id_is_reusable_and_announced() {
    let c = &mut *client();
    add(c, 2);
    unsafe { zp_object_remove(c, 2) };
    assert_eq!(out_messages(c), [(1, 1, vec![2])]);
    assert!(unsafe { zp_object_get(c, 2) }.is_null());
    assert!(add(c, 2));
}

#[test]
fn string_must_be_terminated_and_inside_message() {
    let abc = Val::Bytes(b"abc\0".to_vec());
    assert_eq!(decode("s", &[4, word(b"abc\0")]), Ok(vec![abc]));
    assert_eq!(decode("s", &[4, word(b"abcd")]), Err(2));
    assert_eq!(decode("s", &[0xffff_fff0, 0]), Err(2));
    assert_eq!(decode("s", &[0xffff_ffff, 0]), Err(2));
    assert_eq!(decode("s", &[0]), Err(2));
    assert_eq!(decode("S", &[0]), Ok(vec![Val::Null]));
}

#[test]
fn trailing_bytes_are_an_error() {
    assert_eq!(decode("u", &[1, 2]), Err(2));
}

#[test]
fn object_arg_checks_type() {
    let c = &mut *client();
    add(c, 2); // wl_surface
    let mut types = [std::ptr::null(); 20];
    types[0] = &raw const WL_BUFFER;
    assert_eq!(decode_with(c, "o", &[2], &types), Err(1));
    types[0] = &raw const WL_SURFACE;
    assert_eq!(decode_with(c, "o", &[2], &types), Ok(vec![Val::Object(2)]));
}

#[test]
fn missing_fd_is_an_error() {
    assert_eq!(decode("h", &[]), Err(2));
}

#[test]
fn fds_are_taken_in_order_and_only_on_success() {
    let c = &mut *client();
    c.fds_in[..3].copy_from_slice(&[100, 101, 102]);
    c.fds_in_len = 3;
    let types = [std::ptr::null(); 20];
    assert_eq!(decode_with(c, "hu", &[], &types), Err(2));
    assert_eq!(c.fds_in_len, 3);
    let two = Ok(vec![Val::Fd(100), Val::Fd(101)]);
    assert_eq!(decode_with(c, "hh", &[], &types), two);
    assert_eq!((c.fds_in_len, c.fds_in[0]), (1, 102));
    c.fds_in_len = 0; // fake fds must not be closed
}

#[test]
fn post_error_reports_and_kills() {
    let c = &mut *client();
    assert_eq!(unsafe { zp_post_error(c, 7, 3, c"no".as_ptr()) }, -1);
    assert_eq!(out_messages(c), [(1, 0, vec![7, 3, 3, word(b"no\0\0")])]);
    assert_eq!((c.state, c.error_code), (1, 3));
    // nothing more is written to the dead client.
    assert_eq!(unsafe { zp_post_error(c, 8, 1, c"no".as_ptr()) }, -1);
    assert_eq!((out_messages(c).len(), c.error_code), (1, 3));
}

#[test]
fn full_out_buffer_kills_client() {
    let c = &mut *client();
    let arg = Arg { v: 5, len: 0 };
    let sent = (0..10_000)
        .take_while(|_| unsafe { zp_event(c, 1, 1, c"u".as_ptr(), &arg) } == 0)
        .count();
    assert_eq!(sent, 65536 / 12);
    assert_eq!((c.state, c.out_len), (1, 65536 / 12 * 12));
}

fn any_sig() -> impl Strategy<Value = String> {
    "[iufsSahoOn]{0,12}"
}

fn any_word() -> impl Strategy<Value = u32> {
    prop_oneof![4 => 0..13u32, 2 => Just(word(b"abc\0")), 1 => any::<u32>()]
}

fn any_message() -> impl Strategy<Value = (String, Vec<Val>)> {
    let one = prop_oneof![
        any::<i32>().prop_map(|v| ('i', Val::Int(v))),
        any::<i32>().prop_map(|v| ('f', Val::Int(v))),
        any::<u32>().prop_map(|v| ('u', Val::Uint(v))),
        any::<u32>().prop_map(|v| ('n', Val::NewId(v))),
        (1..3u32).prop_map(|v| ('o', Val::Object(v))),
        Just(('O', Val::Null)),
        Just(('S', Val::Null)),
        (0..100i32).prop_map(|v| ('h', Val::Fd(v))),
        vec(any::<u8>(), 1..40).prop_map(|v| ('a', Val::Bytes(v))),
        vec(any::<u8>(), 0..40).prop_map(|mut v| {
            v.push(0);
            ('s', Val::Bytes(v))
        }),
    ];
    vec(one, 0..12).prop_map(|v| v.into_iter().unzip())
}

fn to_arg(v: &Val) -> Arg {
    let (v, len) = match v {
        Val::Int(v) | Val::Fd(v) => (*v as u64, 0),
        Val::Uint(v) | Val::Object(v) | Val::NewId(v) => (*v as u64, 0),
        Val::Bytes(b) => (b.as_ptr() as u64, b.len() as u64),
        Val::Null => (0, 0),
    };
    Arg { v, len }
}

proptest! {
    #[test]
    fn decode_matches_reference(sig in any_sig(), body in vec(any_word(), 0..32)) {
        let c = &mut *client();
        add(c, 2);
        let fds = [100, 101, 102];
        c.fds_in[..3].copy_from_slice(&fds);
        c.fds_in_len = 3;
        let got = decode_with(c, &sig, &body, &[std::ptr::null(); 20]);
        c.fds_in_len = 0;
        prop_assert_eq!(got, reference::decode(&sig, &body, |id| id == 1 || id == 2, &fds));
    }

    #[test]
    fn event_roundtrips((sig, vals) in any_message()) {
        let c = &mut *client();
        let args: Vec<Arg> = vals.iter().map(to_arg).collect();
        let csig = CString::new(sig.clone()).unwrap();
        prop_assert_eq!(unsafe { zp_event(c, 5, 6, csig.as_ptr(), args.as_ptr()) }, 0);
        let msgs = out_messages(c);
        prop_assert_eq!((msgs.len(), msgs[0].0, msgs[0].1), (1, 5, 6));
        let fds = c.fds_out[..c.fds_out_len as usize].to_vec();
        c.fds_out_len = 0;
        prop_assert_eq!(reference::decode(&sig, &msgs[0].2, |_| true, &fds), Ok(vals));
    }
}

#[test]
fn server_ids_live_in_their_own_range() {
    let c = &mut *client();
    let first = unsafe { crate::server::add_server_object(c, &WL_BUFFER, 1, 5) }.unwrap();
    assert_eq!(first, 0xff00_0000);
    let second = unsafe { crate::server::add_server_object(c, &WL_BUFFER, 1, 6) }.unwrap();
    assert_eq!(second, 0xff00_0001);
    assert_eq!(unsafe { (*zp_object_get(c, second)).data }, 6);
    let mut types = [std::ptr::null(); 20];
    types[0] = &raw const WL_BUFFER;
    assert_eq!(
        decode_with(c, "o", &[second], &types),
        Ok(vec![Val::Object(second)])
    );
    assert_eq!(decode_with(c, "o", &[0xff00_0002], &types), Err(1));
    assert_eq!(decode_with(c, "o", &[0xff01_0000], &types), Err(1));
    // the client cannot open objects by itself in this range.
    assert!(!add(c, 0xff00_0002));
    // the freed id is reused; no delete_id is sent.
    unsafe { zp_object_remove(c, first) };
    assert_eq!(out_messages(c), []);
    assert!(unsafe { zp_object_get(c, first) }.is_null());
    let again = unsafe { crate::server::add_server_object(c, &WL_BUFFER, 1, 7) }.unwrap();
    assert_eq!(again, first);
}
