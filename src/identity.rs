//! which program the connecting process is.
//!
//! a malicious program running as the same user can fake this; a real separation needs a sandbox.

use std::ffi::OsString;
use std::os::unix::ffi::OsStringExt;
use std::path::{Path, PathBuf};

const STORE: &str = "/nix/store/";

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Identity {
    /// version-independent name; empty if unknown.
    pub program: String,
    /// path shown to the user.
    pub exe: PathBuf,
    pub pid: i32,
    /// the process start time: a process that gets the same pid later is a different one.
    pub started: u64,
    /// zeppelin itself started it.
    pub trusted: bool,
}

impl Identity {
    pub fn of(pid: i32) -> Identity {
        let proc = PathBuf::from(format!("/proc/{pid}"));
        let exe = std::fs::read_link(proc.join("exe")).unwrap_or_default();
        let cwd = std::fs::read_link(proc.join("cwd")).unwrap_or_default();
        let args = std::fs::read(proc.join("cmdline")).unwrap_or_default();
        let args: Vec<OsString> = args
            .split(|&b| b == 0)
            .map(|a| OsString::from_vec(a.to_vec()))
            .collect();
        Identity {
            program: name_of(&exe, &args, &cwd),
            started: started(pid),
            exe,
            pid,
            trusted: false,
        }
    }

    /// is the process still the same process?
    pub fn is_alive(&self) -> bool {
        self.started != 0 && started(self.pid) == self.started
    }

    /// short name: the last part of the path or the script.
    pub fn short(&self) -> &str {
        let last = self.program.rsplit(['/', ' ']).next().unwrap_or("");
        let exe = self.exe.file_name().and_then(|n| n.to_str());
        match last {
            "" => exe.unwrap_or("unknown"),
            name => name,
        }
    }
}

/// field 22 of `/proc/PID/stat`; 0 if the process is gone.
fn started(pid: i32) -> u64 {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap_or_default();
    // the name may contain spaces and parentheses: what comes after the last `)` is counted.
    let rest = stat.rsplit_once(')').map_or("", |r| r.1);
    let field = rest.split_ascii_whitespace().nth(19);
    field.and_then(|f| f.parse().ok()).unwrap_or(0)
}

/// `grim-1.5.0` -> `grim`: what comes after the first dash followed by a digit is the version.
fn without_version(name: &str) -> &str {
    let at = name
        .match_indices('-')
        .find(|(i, _)| name[i + 1..].starts_with(|c: char| c.is_ascii_digit()));
    at.map_or(name, |(i, _)| &name[..i])
}

/// reduces a store path to `package/file`; other paths stay as they are.
fn shorten(path: &str) -> String {
    let inside = path.strip_prefix(STORE).and_then(|r| r.split_once('/'));
    let Some((package, rest)) = inside else {
        return path.into();
    };
    let package = package.split_once('-').map_or(package, |p| p.1);
    let file = rest.rsplit('/').next().unwrap_or(rest);
    // `makeWrapper` keeps the real file as `.name-wrapped`.
    let plain = file
        .strip_prefix('.')
        .and_then(|f| f.trim_end_matches('_').strip_suffix("-wrapped"));
    format!("{}/{}", without_version(package), plain.unwrap_or(file))
}

/// programs that only run other programs, and are not an identity on their own.
fn is_interpreter(file: &str) -> bool {
    let exact = ["electron", "node", "bash", "sh", "zsh", "java", "perl"];
    exact.contains(&file) || file.starts_with("python") || file.starts_with("wine")
}

/// the script run from the arguments: the first existing file named. option values like `-W ignore`
/// are skipped this way.
fn script(args: &[OsString], cwd: &Path) -> Option<PathBuf> {
    let named = args.iter().skip(1).filter(|a| {
        let bytes = a.as_encoded_bytes();
        !bytes.is_empty() && !bytes.starts_with(b"-")
    });
    let mut files = named.map(|a| cwd.join(a)).filter(|p| p.is_file());
    // `./x` and `../b/x` reduce to one name.
    files.next().and_then(|p| p.canonicalize().ok())
}

/// the program name that doesn't change on update; empty if we don't know what it runs.
pub fn name_of(exe: &Path, args: &[OsString], cwd: &Path) -> String {
    let Some(path) = exe.to_str().filter(|p| p.starts_with('/')) else {
        return String::new();
    };
    // the kernel adds this for the program's path while it runs after an update.
    let name = shorten(path.strip_suffix(" (deleted)").unwrap_or(path));
    if !is_interpreter(name.rsplit('/').next().unwrap_or("")) {
        return name;
    }
    // permission given to the interpreter itself would cover all scripts.
    match script(args, cwd) {
        Some(file) => format!("{name} {}", shorten(&file.to_string_lossy())),
        None => String::new(),
    }
}
