//! priority: so that work doesn't wait in line when the cpu is full.
//!
//! with permission it's realtime; a thread running 100 ms without a break goes back to normal priority,
//! so a stuck loop can't lock the whole system. without permission, a higher `nice` from rtkit.
//! rtkit gives realtime only with its hard 200 ms limit, and a single call inside the kernel that runs
//! that long (gpu work submission, memory allocation) kills the process, and with it the session.

use std::cell::Cell;
use std::io;
use std::process::{Command, Stdio};
use std::sync::Once;
use std::sync::atomic::{AtomicI32, Ordering::Relaxed};

const PRIORITY: i32 = 1;
const NICE: i32 = -11;
const SOFT_US: u64 = 100_000;

/// raised threads; kept at a fixed place so the signal handler can read it.
static RAISED: [AtomicI32; 8] = [const { AtomicI32::new(0) }; 8];

fn set_policy(tid: i32, policy: i32, priority: i32) -> io::Result<()> {
    let param = libc::sched_param {
        sched_priority: priority,
    };
    match unsafe { libc::sched_setscheduler(tid, policy, &param) } {
        0 => Ok(()),
        _ => Err(io::Error::last_os_error()),
    }
}

/// whichever thread the signal lands on, brings them all down.
extern "C" fn on_overrun(_: libc::c_int) {
    for slot in &RAISED {
        let tid = slot.swap(0, Relaxed);
        if tid != 0 {
            let param = libc::sched_param { sched_priority: 0 };
            let policy = libc::SCHED_OTHER | libc::SCHED_RESET_ON_FORK;
            unsafe { libc::sched_setscheduler(tid, policy, &param) };
        }
    }
    let text = b"zeppelin: a realtime thread ran too long, continuing at normal priority\n";
    unsafe { libc::write(2, text.as_ptr().cast(), text.len()) };
}

fn install_guard() -> Result<(), String> {
    static INSTALL: Once = Once::new();
    INSTALL.call_once(|| unsafe {
        let handler: extern "C" fn(libc::c_int) = on_overrun;
        let mut sa: libc::sigaction = std::mem::zeroed();
        sa.sa_sigaction = handler as usize;
        sa.sa_flags = libc::SA_RESTART;
        libc::sigaction(libc::SIGXCPU, &sa, std::ptr::null_mut());
    });
    let mut limit = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    unsafe { libc::getrlimit(libc::RLIMIT_RTTIME, &mut limit) };
    limit.rlim_cur = SOFT_US.min(limit.rlim_max);
    match unsafe { libc::setrlimit(libc::RLIMIT_RTTIME, &limit) } {
        0 => Ok(()),
        _ => Err(format!(
            "cannot limit realtime use: {}",
            io::Error::last_os_error()
        )),
    }
}

/// when a thread ends it empties its slot: its number may belong to another process later.
struct Slot(Cell<bool>);

impl Drop for Slot {
    fn drop(&mut self) {
        if self.0.get() {
            free_slot();
        }
    }
}

thread_local! {
    static SLOT: Slot = const { Slot(Cell::new(false)) };
}

fn free_slot() {
    let tid = unsafe { libc::gettid() };
    for s in &RAISED {
        let _ = s.compare_exchange(tid, 0, Relaxed, Relaxed);
    }
}

/// protects this thread; `false`: no room.
pub fn reserve_slot() -> bool {
    let tid = unsafe { libc::gettid() };
    let taken = RAISED
        .iter()
        .any(|s| s.compare_exchange(0, tid, Relaxed, Relaxed).is_ok());
    SLOT.with(|s| s.0.set(taken));
    taken
}

/// raises the calling thread. the started programs and new threads don't inherit the
/// priority.
pub fn raise_current_thread() -> Result<(), String> {
    let tid = unsafe { libc::gettid() };
    let direct = install_guard().and_then(|()| {
        if !reserve_slot() {
            return Err("too many realtime threads".into());
        }
        let policy = libc::SCHED_RR | libc::SCHED_RESET_ON_FORK;
        set_policy(tid, policy, PRIORITY).map_err(|e| {
            free_slot();
            e.to_string()
        })
    });
    direct.or_else(|e| rtkit(tid).map_err(|r| format!("no priority: {e}; rtkit: {r}")))
}

fn rtkit(tid: i32) -> Result<(), String> {
    const NAME: &str = "org.freedesktop.RealtimeKit1";
    let out = Command::new("busctl")
        .args([
            "--system",
            "--timeout=2",
            "call",
            NAME,
            "/org/freedesktop/RealtimeKit1",
            NAME,
        ])
        .args(["MakeThreadHighPriorityWithPID", "tti", "--"])
        .args([
            std::process::id().to_string(),
            tid.to_string(),
            NICE.to_string(),
        ])
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("busctl: {e}"))?;
    if out.status.success() {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).trim().to_owned())
    }
}
