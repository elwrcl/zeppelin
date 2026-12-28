//! program identity and permission record.

mod common;

use common::*;
use std::ffi::OsString;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use zeppelin::binds::start_program;
use zeppelin::identity::{Identity, name_of};
use zeppelin::permit::{Answer, Cap, Decision, Permits};
use zeppelin::server::Server;

const HASH: &str = "/nix/store/m1xbzv7x2n17sdycmplvyf66gxwpm0nv-";

fn name(exe: &str, args: &[&str]) -> String {
    let args: Vec<_> = args.iter().map(OsString::from).collect();
    name_of(Path::new(exe), &args, Path::new("/"))
}

#[test]
fn store_paths_lose_hash_and_version() {
    let n = |p: &str| name(&format!("{HASH}{p}"), &["x"]);
    assert_eq!(n("grim-1.5.0/bin/grim"), "grim/grim");
    assert_eq!(
        n("xdg-desktop-portal-wlr-0.9.0/libexec/xdg-desktop-portal-wlr"),
        "xdg-desktop-portal-wlr/xdg-desktop-portal-wlr"
    );
    assert_eq!(n("home-manager-path/bin/x"), "home-manager-path/x");
    assert_eq!(n("grim-1.5.0/bin/grim (deleted)"), "grim/grim");
}

#[test]
fn wrapped_programs_keep_their_name() {
    let n = |p: &str| name(&format!("{HASH}{p}"), &[]);
    assert_eq!(n("valw-0.1.0/bin/.valw-wrapped"), "valw/valw");
    assert_eq!(
        n("noctalia-5.8.0/bin/.noctalia-wrapped_"),
        "noctalia/noctalia"
    );
}

#[test]
fn interpreters_name_their_script() {
    // an existing store file: the cargo in the environment this test runs in.
    let path = std::env::var("PATH").unwrap();
    let mut dirs = path.split(':').filter(|d| d.starts_with("/nix/store/"));
    let cargo = dirs.find_map(|d| Path::new(d).join("cargo").canonicalize().ok());
    let cargo = cargo.expect("cargo store'da");
    let electron = format!("{HASH}electron-39.2.0/libexec/electron/electron");
    let got = name(&electron, &["electron", "--flag", cargo.to_str().unwrap()]);
    assert_eq!(got, "electron/electron cargo/cargo");
}

#[test]
fn program_outside_the_store_is_its_path() {
    assert_eq!(name("/home/x/grim", &[]), "/home/x/grim");
    assert_eq!(name("", &["grim"]), "");
}

struct Dir(PathBuf);

impl Dir {
    fn new(name: &str) -> Dir {
        let dir = std::env::temp_dir().join(format!("zp-permit-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        Dir(dir)
    }

    fn file(&self) -> PathBuf {
        self.0.join("zeppelin/permissions.json")
    }

    fn open(&self) -> Permits {
        Permits::open(&self.file())
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// a living process: the test itself, with the given name.
fn me(program: &str) -> Identity {
    Identity {
        program: program.into(),
        ..Identity::of(std::process::id() as i32)
    }
}

#[test]
fn unknown_program_is_never_remembered() {
    let d = Dir::new("bilinmeyen");
    let mut p = d.open();
    let who = me("");
    assert_eq!(p.decide(&who, Cap::Capture), Decision::Ask);
    p.answer(&who, Cap::Capture, Answer::Always);
    assert_eq!(
        p.decide(&who, Cap::Capture),
        Decision::Allow,
        "for this process"
    );
    assert!(p.rules().is_empty());
    assert_eq!(d.open().decide(&who, Cap::Capture), Decision::Ask);
}

#[test]
fn once_ends_with_the_process() {
    let d = Dir::new("once");
    let mut p = d.open();
    let who = me("a/a");
    p.answer(&who, Cap::Capture, Answer::Once);
    assert_eq!(p.decide(&who, Cap::Capture), Decision::Allow);
    assert_eq!(p.decide(&who, Cap::Layer), Decision::Ask, "another permission");
    let reused = Identity {
        started: who.started + 1,
        ..who.clone()
    };
    assert_eq!(p.decide(&reused, Cap::Capture), Decision::Ask);
    p.answer(&who, Cap::Capture, Answer::Deny);
    assert_eq!(
        p.decide(&who, Cap::Capture),
        Decision::Deny,
        "the last one is valid"
    );
    assert!(!d.file().exists());
}

#[test]
fn always_survives_a_restart() {
    let d = Dir::new("always");
    let mut p = d.open();
    p.answer(&me("a/a"), Cap::Capture, Answer::Always);
    p.answer(&me("b/b"), Cap::Capture, Answer::Always);
    p.answer(&me("b/b"), Cap::Capture, Answer::Never);
    let mut p = d.open();
    assert_eq!(p.decide(&me("a/a"), Cap::Capture), Decision::Allow);
    assert_eq!(p.decide(&me("b/b"), Cap::Capture), Decision::Deny);
    assert_eq!(p.decide(&me("a/a"), Cap::Layer), Decision::Ask);
    assert_eq!(p.rules().len(), 2);
    let mode = std::fs::metadata(d.file()).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
}

#[test]
fn hand_edit_is_seen() {
    let d = Dir::new("elle");
    let mut p = d.open();
    p.answer(&me("a/a"), Cap::Capture, Answer::Never);
    let text = std::fs::read_to_string(d.file()).unwrap();
    std::fs::write(d.file(), text.replace("a/a", "bbb/bbb")).unwrap();
    assert_eq!(p.decide(&me("bbb/bbb"), Cap::Capture), Decision::Deny);
    std::fs::remove_file(d.file()).unwrap();
    assert_eq!(p.decide(&me("bbb/bbb"), Cap::Capture), Decision::Ask);
}

#[test]
fn broken_file_is_kept_aside() {
    let d = Dir::new("bozuk");
    std::fs::create_dir_all(d.file().parent().unwrap()).unwrap();
    std::fs::write(d.file(), "{ bozuk").unwrap();
    let mut p = d.open();
    assert_eq!(p.decide(&me("a/a"), Cap::Capture), Decision::Ask);
    p.answer(&me("a/a"), Cap::Capture, Answer::Always);
    let aside = d.file().with_extension("json.bak");
    assert_eq!(std::fs::read_to_string(aside).unwrap(), "{ bozuk");
    assert_eq!(d.open().rules().len(), 1);
}

#[test]
fn forget_removes_the_rule() {
    let d = Dir::new("unut");
    let mut p = d.open();
    p.answer(&me("a/a"), Cap::Capture, Answer::Always);
    p.answer(&me("a/a"), Cap::Layer, Answer::Never);
    p.answer(&me("b/b"), Cap::Layer, Answer::Never);
    assert_eq!((p.forget("a/a"), p.forget("a/a")), (2, 0));
    assert_eq!(d.open().rules().len(), 1);
}

/// runs `line`, returns the identity of the first client that connects.
fn first_client(ours: bool, line: &str) -> Identity {
    let mut s = Server::new().unwrap();
    s.listen(None).unwrap();
    let argv: Vec<OsString> = ["sh", "-c", line].map(Into::into).into();
    let pid = start_program(&argv, &s.session(), &[]).unwrap().unwrap();
    if ours {
        s.trust_child(pid);
    }
    let end = Instant::now() + Duration::from_secs(5);
    while s.client_count() == 0 && Instant::now() < end {
        s.turn(20).unwrap();
    }
    let who = s.identity(s.core.clients).clone();
    unsafe { libc::kill(-pid, libc::SIGKILL) };
    settle(&mut s);
    who
}

#[test]
fn started_program_is_trusted() {
    let who = first_client(true, "exec weston-simple-shm");
    assert!(who.trusted, "{who:?}");
    assert_eq!(who.short(), "weston-simple-shm");
    let who = first_client(false, "exec weston-simple-shm");
    assert!(!who.trusted, "we did not start it");
}

#[test]
fn its_child_is_not() {
    let who = first_client(true, "weston-simple-shm & wait");
    assert!(!who.trusted, "{who:?}");
}

/// a program started from the socket is our child, but the user didn't start it.
#[test]
fn program_started_over_the_socket_is_not_trusted() {
    use std::io::Write;
    let dir = Dir::new("soket");
    std::fs::create_dir_all(&dir.0).unwrap();
    let mut s = Server::new().unwrap();
    s.listen(Some(&dir.0.join("s"))).unwrap();
    s.open_ipc().unwrap();
    s.binds = Some(zeppelin::binds::Binds::new(&mut s).unwrap());
    let mut c = std::os::unix::net::UnixStream::connect(s.session().ipc.unwrap()).unwrap();
    let env = format!("WAYLAND_DISPLAY={}", dir.0.join("s").display());
    let line = format!(
        "{{\"Action\":{{\"Spawn\":{{\"command\":[\"env\",\"{env}\",\"weston-simple-shm\"]}}}}}}\n"
    );
    c.write_all(line.as_bytes()).unwrap();
    let end = Instant::now() + Duration::from_secs(5);
    while s.client_count() == 0 && Instant::now() < end {
        s.turn(20).unwrap();
    }
    let who = s.identity(s.core.clients).clone();
    assert_eq!(s.children, [who.pid], "the process we collect again");
    unsafe { libc::kill(-who.pid, libc::SIGKILL) };
    settle(&mut s);
    assert!(!who.trusted, "{who:?}");
}

/// the script itself is recognized: a name with no known place doesn't exist either.
#[test]
fn scripts_are_known_by_their_full_path() {
    let dir = Dir::new("betik");
    let work = |n: &str| {
        let d = dir.0.join(n);
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("main.py"), "").unwrap();
        d
    };
    let (a, b) = (work("a"), work("b"));
    let exe = format!("{HASH}python3-3.13.9/bin/python3.13");
    let name = |cwd: &Path, args: &[&str]| {
        let args: Vec<_> = args.iter().map(OsString::from).collect();
        name_of(Path::new(&exe), &args, cwd)
    };
    let of = |d: &Path| format!("python3/python3.13 {}/main.py", d.display());
    assert_eq!(name(&a, &["python3", "main.py"]), of(&a));
    assert_eq!(name(&b, &["python3", "./main.py"]), of(&b));
    assert_eq!(name(&a, &["python3", "../b/main.py"]), of(&b));
    assert_eq!(name(&a, &["python3", "-W", "ignore", "main.py"]), of(&a));
    for unknown in [
        &["python3"][..],
        &["python3", "-c", "print()"],
        &["python3", "yok.py"],
    ] {
        assert_eq!(name(&a, unknown), "", "{unknown:?}");
    }
}
