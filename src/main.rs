use std::ffi::OsString;
use std::path::PathBuf;
use std::process::ExitCode;
use zeppelin::backend;
use zeppelin::binds::{MainMod, notify};
use zeppelin::config::{Config, ConfigFile};
use zeppelin::pacing::Pacing;
use zeppelin::permit;
use zeppelin::picker;
use zeppelin::server::Server;
use zeppelin::session::{self, Options};
use zeppelin::vk::GpuKind;

const USAGE: &str = "usage: zeppelin [--backend nested|tty] [--card PATH] [--gpu hasvk|llvmpipe] [--validate] [--stats] [--no-rt] [--startup] [--session] [--pacing auto|on|off] [--fault-lose N] [--config FILE] [--mod alt|super] [-- COMMAND ARG...]\n       zeppelin permissions [forget PROGRAM]\n       zeppelin pick\n       zeppelin unlock\n       zeppelin debug [--text [SECONDS]]\n       zeppelin driver [FILE.so|FILE.json]\n       zeppelin brightness [OUTPUT N|+N|-N]";

/// `$XDG_CONFIG_HOME/zeppelin/config.kdl`
fn default_path() -> Option<PathBuf> {
    let home = || Some(PathBuf::from(std::env::var_os("HOME")?).join(".config"));
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(home)?;
    Some(base.join("zeppelin/config.kdl"))
}

fn parse(mut args: impl Iterator<Item = OsString>) -> Result<Options, String> {
    let mut path = None;
    let mut asked = None;
    let mut options = Options {
        backend: backend::Kind::Tty,
        card: None,
        gpu: GpuKind::Hasvk,
        validate: false,
        stats: false,
        realtime: true,
        startup: false,
        session: false,
        pacing: Pacing::Auto,
        config: Config::default(),
        file: None,
        main: None,
        lose_every: None,
        command: Vec::new(),
    };
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("--backend") => {
                asked = Some(
                    args.next()
                        .and_then(|v| v.into_string().ok())
                        .ok_or(USAGE)?,
                );
            }
            Some("--card") => options.card = args.next().map(PathBuf::from),
            Some("--gpu") => {
                options.gpu = match args.next().as_deref().and_then(|v| v.to_str()) {
                    Some("hasvk") => GpuKind::Hasvk,
                    Some("llvmpipe") => GpuKind::Llvmpipe,
                    _ => return Err(USAGE.into()),
                }
            }
            Some("--validate") => options.validate = true,
            Some("--stats") => options.stats = true,
            Some("--startup") => options.startup = true,
            Some("--session") => options.session = true,
            Some("--no-rt") => options.realtime = false,
            Some("--fault-lose") => {
                let n = args.next().and_then(|v| v.to_str()?.parse().ok());
                options.lose_every = Some(n.filter(|&n| n > 0).ok_or(USAGE)?);
            }
            Some("--config") => path = args.next().map(PathBuf::from),
            Some("--mod") => {
                options.main = match args.next().as_deref().and_then(|v| v.to_str()) {
                    Some("alt") => Some(MainMod::Alt),
                    Some("super") => Some(MainMod::Super),
                    _ => return Err(USAGE.into()),
                }
            }
            Some("--pacing") => {
                options.pacing = match args.next().as_deref().and_then(|v| v.to_str()) {
                    Some("auto") => Pacing::Auto,
                    Some("on") => Pacing::On,
                    Some("off") => Pacing::Off,
                    _ => return Err(USAGE.into()),
                }
            }
            Some("--") => {
                options.command = args.collect();
                break;
            }
            _ => return Err(USAGE.into()),
        }
    }
    let outer = |k| std::env::var_os(k).filter(|v| !v.is_empty());
    let outer = outer("WAYLAND_DISPLAY").or_else(|| outer("WAYLAND_SOCKET"));
    options.backend = backend::choose(asked.as_deref(), outer.as_deref())?;
    let path = path.or_else(default_path);
    options.file = path.and_then(|p| ConfigFile::watch(&p).ok());
    match options.file.as_mut().and_then(ConfigFile::current) {
        Some(Ok((config, warnings))) => {
            options.config = config;
            for w in warnings {
                eprintln!("zeppelin: config: {w}");
            }
        }
        // a broken config does not stop the session: it opens with the defaults.
        Some(Err(e)) => notify(&format!("config not loaded: {e}")),
        None => {}
    }
    Ok(options)
}

fn run() -> Result<(), String> {
    let mut args = std::env::args().skip(1);
    let output = match args.next().as_deref() {
        Some("permissions") => Some(permit::command(&args.collect::<Vec<_>>())?),
        Some("pick") => Some(picker::command()?),
        Some("unlock") => Some(picker::unlock_command()?),
        Some("debug") => Some(zeppelin::debug::command(&args.collect::<Vec<_>>())?),
        Some("driver") => Some(zeppelin::driver::command(&args.collect::<Vec<_>>())?),
        Some("brightness") => Some(zeppelin::brightness::command(&args.collect::<Vec<_>>())?),
        Some("ddcutil") => Some(zeppelin::brightness::ddcutil(&args.collect::<Vec<_>>())?),
        _ => None,
    };
    if let Some(text) = output {
        print!("{text}");
        return Ok(());
    }
    zeppelin::cpu::check()?;
    let options = parse(std::env::args_os().skip(1))?;
    let mut server = Server::new().map_err(|e| format!("epoll: {e}"))?;
    server.listen(None).map_err(|e| format!("socket: {e}"))?;
    eprintln!("zeppelin: WAYLAND_DISPLAY={}", server.socket_name());
    session::run(&mut server, options)
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("zeppelin: {e}");
            ExitCode::FAILURE
        }
    }
}
