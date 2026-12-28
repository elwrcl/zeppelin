//! tests that really open windows on the outer compositor. run by hand:
//! `cargo nextest run --test live --run-ignored all`

use std::os::unix::process::ExitStatusExt;
use std::process::{Child, Command, Stdio};
use std::time::Duration;

fn start(gpu: &str, command: &[&str]) -> Child {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_zeppelin"));
    cmd.args(["--gpu", gpu, "--"])
        .args(command)
        .stderr(Stdio::null());
    let child = cmd.spawn().unwrap();
    std::thread::sleep(Duration::from_secs(3));
    child
}

/// the threads the driver opens must not catch the signal and kill the process without cleanup.
#[test]
#[ignore = "opens a window"]
fn sigterm_exits_cleanly() {
    for gpu in ["hasvk", "llvmpipe"] {
        let mut z = start(gpu, &[]);
        unsafe { libc::kill(z.id() as i32, libc::SIGTERM) };
        let status = z.wait().unwrap();
        assert_eq!((status.code(), status.signal()), (Some(0), None), "{gpu}");
    }
}

#[test]
#[ignore = "opens a window"]
fn finished_commands_are_reaped() {
    for gpu in ["hasvk", "llvmpipe"] {
        let mut z = start(gpu, &["sleep", "1"]);
        let path = format!("/proc/{0}/task/{0}/children", z.id());
        let children = std::fs::read_to_string(path).unwrap();
        unsafe { libc::kill(z.id() as i32, libc::SIGTERM) };
        z.wait().unwrap();
        assert_eq!(children, "", "{gpu}");
    }
}

/// clients live between losses; on the third the socket is removed and it exits.
#[test]
#[ignore = "opens a window"]
fn gpu_loss_is_survived_then_given_up() {
    let args = [
        "--validate",
        "--fault-lose",
        "60",
        "--",
        env!("CARGO_BIN_EXE_zp-client"),
    ];
    let child = Command::new(env!("CARGO_BIN_EXE_zeppelin"))
        .args(args)
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let out = child.wait_with_output().unwrap();
    let err = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "{err}");
    assert_eq!(
        err.matches("GPU device lost, rebuilding").count(),
        2,
        "{err}"
    );
    assert!(err.contains("the GPU keeps failing"), "{err}");
    assert!(!err.contains("vulkan "), "validation error: {err}");
    let socket = err
        .split("WAYLAND_DISPLAY=")
        .nth(1)
        .unwrap()
        .lines()
        .next()
        .unwrap();
    let dir = std::env::var("XDG_RUNTIME_DIR").unwrap();
    assert!(!std::path::Path::new(&dir).join(socket).exists());
}
