//! priority. where permission can't be obtained, the tests write that and pass.

use std::time::{Duration, Instant};
use zeppelin::rt;

fn policy(pid: i32) -> i32 {
    unsafe { libc::sched_getscheduler(pid) }
}

fn nice() -> i32 {
    unsafe { libc::getpriority(libc::PRIO_PROCESS, 0) }
}

fn is_realtime() -> bool {
    policy(0) & !libc::SCHED_RESET_ON_FORK == libc::SCHED_RR
}

fn raise() -> bool {
    match rt::raise_current_thread() {
        Ok(()) => true,
        Err(e) => {
            println!("skipped: {e}");
            // if there's no permission the excuse must be this, not a missing implementation.
            assert!(e.contains("priority"), "{e}");
            false
        }
    }
}

#[test]
fn raised_thread_goes_first() {
    if raise() {
        assert!(is_realtime() || nice() == -11, "nice {}", nice());
    }
}

#[test]
fn runaway_thread_is_demoted_not_killed() {
    if raise() {
        let start = Instant::now();
        while start.elapsed() < Duration::from_millis(400) {
            std::hint::black_box(0);
        }
        assert_eq!(policy(0) & !libc::SCHED_RESET_ON_FORK, libc::SCHED_OTHER);
    }
}

#[test]
fn runaway_in_another_thread_demotes_that_thread() {
    if raise() {
        let other = std::thread::spawn(|| {
            rt::raise_current_thread().unwrap();
            let start = Instant::now();
            while start.elapsed() < Duration::from_millis(400) {
                std::hint::black_box(0);
            }
            policy(0) & !libc::SCHED_RESET_ON_FORK
        });
        assert_eq!(other.join().unwrap(), libc::SCHED_OTHER);
    }
}

#[test]
fn children_are_not_realtime() {
    if raise() {
        let mut child = std::process::Command::new("sleep")
            .arg("5")
            .spawn()
            .unwrap();
        let p = policy(child.id() as i32);
        child.kill().unwrap();
        child.wait().unwrap();
        assert_eq!(p, libc::SCHED_OTHER);
    }
}

/// when the main loop collects the children it ends, the raise must still be protected.
#[test]
fn a_reaper_does_not_break_the_guard() {
    std::thread::spawn(|| {
        loop {
            unsafe { libc::waitpid(-1, std::ptr::null_mut(), libc::WNOHANG) };
        }
    });
    if raise() {
        let start = Instant::now();
        while start.elapsed() < Duration::from_millis(400) {
            std::hint::black_box(0);
        }
        assert_eq!(policy(0) & !libc::SCHED_RESET_ON_FORK, libc::SCHED_OTHER);
    } else {
        assert_eq!(
            policy(0) & !libc::SCHED_RESET_ON_FORK,
            libc::SCHED_OTHER,
            "unprotected RT"
        );
    }
}

#[test]
fn slots_are_freed_when_threads_end() {
    if raise() {
        for _ in 0..9 {
            // to avoid bothering rtkit, the slot is only taken and released.
            std::thread::spawn(|| assert!(rt::reserve_slot()))
                .join()
                .unwrap();
        }
    }
}

/// a long job in the kernel (memory allocation, giving work to the GPU) can't be cut by the soft limit's signal;
/// with a hard limit the kernel would kill the process, and the session would end.
#[test]
fn long_kernel_work_is_not_fatal() {
    // a separate process: no other thread should take the signal.
    let child = unsafe { libc::fork() };
    if child == 0 {
        if raise() {
            let len = 1 << 30;
            unsafe {
                let prot = libc::PROT_READ | libc::PROT_WRITE;
                let flags = libc::MAP_PRIVATE | libc::MAP_ANONYMOUS;
                let at = libc::mmap(std::ptr::null_mut(), len, prot, flags, -1, 0);
                libc::madvise(at, len, libc::MADV_NOHUGEPAGE);
                libc::madvise(at, len, libc::MADV_POPULATE_WRITE);
            }
        }
        unsafe { libc::_exit(0) };
    }
    let mut status = 0;
    unsafe { libc::waitpid(child, &mut status, 0) };
    assert_eq!(status, 0, "sinyal {}", libc::WTERMSIG(status));
}
