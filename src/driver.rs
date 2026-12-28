//! `zeppelin driver [FILE]`: changes the vulkan driver without closing the session and windows.
//!
//! `FILE` is a `.so` or an ICD `.json` pointing at one; if not given, the system's currently installed
//! driver. it is tested in a separate process first; if it fails, the session is never touched.

use crate::vk::{GpuKind, trial};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const USAGE: &str = "usage: zeppelin driver [FILE.so|FILE.json]";
/// the core resets a locked job in a few seconds.
const PATIENCE: Duration = Duration::from_secs(20);

/// the library the given file shows.
fn library(file: &Path) -> Result<PathBuf, String> {
    let fail = |e: std::io::Error| format!("{}: {e}", file.display());
    let file = file.canonicalize().map_err(fail)?;
    if file.extension().is_none_or(|e| e != "json") {
        return Ok(file);
    }
    let text = std::fs::read_to_string(&file).map_err(fail)?;
    let json: Value =
        serde_json::from_str(&text).map_err(|e| format!("{}: {e}", file.display()))?;
    let named = json["ICD"]["library_path"].as_str();
    let named = named.ok_or_else(|| format!("{}: names no library", file.display()))?;
    let beside = file.parent().unwrap_or(Path::new("/")).join(named);
    beside.canonicalize().map_err(|e| format!("{named}: {e}"))
}

/// a newly built file may be at the same path as the old one and recognized by the loaded library path:
/// every file not in the store gets its own separately named copy.
fn keep(library: &Path) -> Result<PathBuf, String> {
    if library.starts_with("/nix/store") {
        return Ok(library.into());
    }
    let dir = std::env::var_os("XDG_RUNTIME_DIR").ok_or("XDG_RUNTIME_DIR is not set")?;
    let dir = PathBuf::from(dir).join("zeppelin-drivers");
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let copy = dir.join(format!("{}.so", std::process::id()));
    std::fs::copy(library, &copy).map_err(|e| format!("{}: {e}", copy.display()))?;
    Ok(copy)
}

fn kind(name: &str) -> GpuKind {
    match name {
        "llvmpipe" => GpuKind::Llvmpipe,
        _ => GpuKind::Hasvk,
    }
}

/// runs the test in a separate process; returns the driver's name.
fn try_out(kind: &str, library: Option<&Path>) -> Result<String, String> {
    let me = std::env::current_exe().map_err(|e| e.to_string())?;
    let mut run = Command::new(me);
    run.args(["driver", "--trial", kind]).args(library);
    let child = run.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn();
    let mut child = child.map_err(|e| e.to_string())?;
    let begin = Instant::now();
    while child.try_wait().map_err(|e| e.to_string())?.is_none() {
        if begin.elapsed() > PATIENCE {
            let _ = child.kill();
            let _ = child.wait();
            return Err("the driver hangs, nothing was changed".into());
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let out = child.wait_with_output().map_err(|e| e.to_string())?;
    if out.status.success() {
        return Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned());
    }
    let said = String::from_utf8_lossy(&out.stderr);
    let why = said
        .lines()
        .last()
        .unwrap_or("")
        .trim_start_matches("zeppelin: ");
    let why = match out.status.code() {
        Some(_) => why.to_owned(),
        None => format!("it crashes ({})", out.status),
    };
    Err(format!("the driver was not accepted: {why}"))
}

pub fn command(args: &[String]) -> Result<String, String> {
    match args {
        [flag, name, rest @ ..] if flag == "--trial" => {
            trial::run(kind(name), rest.first().map(Path::new))
        }
        [] | [_] => {
            let library = match args.first() {
                Some(f) => Some(keep(&library(Path::new(f))?)?),
                None => None,
            };
            let kind = crate::picker::ask(&"GpuKind".into())?;
            let name = try_out(kind.as_str().unwrap_or(""), library.as_deref())?;
            crate::picker::ask(&json!({ "Driver": library }))?;
            Ok(format!("switched to {name}\n"))
        }
        _ => Err(USAGE.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn library_is_found_through_the_manifest() {
        let dir = std::env::temp_dir().join(format!("zp-driver-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let so = dir.join("libdriver.so");
        std::fs::write(&so, "x").unwrap();
        let so = so.canonicalize().unwrap();
        let icd = dir.join("icd.json");
        for path in ["./libdriver.so", so.to_str().unwrap()] {
            let text = json!({ "ICD": { "library_path": path } }).to_string();
            std::fs::write(&icd, text).unwrap();
            assert_eq!(library(&icd), Ok(so.clone()));
        }
        assert_eq!(library(&so), Ok(so));
        std::fs::write(&icd, "{}").unwrap();
        assert!(library(&icd).is_err() && library(&dir.join("yok.so")).is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
