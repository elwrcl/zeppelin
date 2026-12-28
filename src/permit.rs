//! Hassas istekler: hangi programa ne zaman izin var?

use crate::identity::Identity;
use serde_json::{Value, json};
use std::fs;
use std::io::{self, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cap {
    /// capturing a screen or a window.
    Capture,
    /// reading the clipboard without focus.
    ClipboardRead,
    /// opening surfaces over the windows.
    Layer,
}

impl Cap {
    pub const ALL: [Cap; 3] = [Cap::Capture, Cap::ClipboardRead, Cap::Layer];

    fn name(self) -> &'static str {
        match self {
            Cap::Capture => "capture",
            Cap::ClipboardRead => "clipboard-read",
            Cap::Layer => "layer",
        }
    }

    fn from(name: &str) -> Option<Cap> {
        Cap::ALL.into_iter().find(|c| c.name() == name)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Decision {
    Allow,
    Deny,
    Ask,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Answer {
    /// denial for this process only.
    Deny,
    /// permission for this process only.
    Once,
    Always,
    Never,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Rule {
    pub program: String,
    pub cap: Cap,
    pub allow: bool,
}

/// the file's last read state: (change time, ns, size, inode).
type Stamp = (i64, i64, u64, u64);

pub struct Permits {
    path: PathBuf,
    stamp: Option<Stamp>,
    rules: Vec<Rule>,
    /// decisions valid while that process lives.
    once: Vec<(Identity, Cap, bool)>,
}

/// `$XDG_STATE_HOME/zeppelin/permissions.json`
pub fn default_path() -> Option<PathBuf> {
    let home = || Some(PathBuf::from(std::env::var_os("HOME")?).join(".local/state"));
    let base = std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .or_else(home)?;
    Some(base.join("zeppelin/permissions.json"))
}

fn parse(text: &str) -> Option<Vec<Rule>> {
    let v: Value = serde_json::from_str(text).ok()?;
    let rules = v.get("rules")?.as_array()?.iter().map(|r| {
        Some(Rule {
            program: r.get("program")?.as_str()?.into(),
            cap: Cap::from(r.get("cap")?.as_str()?)?,
            allow: r.get("allow")?.as_bool()?,
        })
    });
    rules.collect()
}

fn stamp(path: &Path) -> Option<Stamp> {
    let m = fs::metadata(path).ok()?;
    Some((m.mtime(), m.mtime_nsec(), m.len(), m.ino()))
}

impl Permits {
    pub fn open(path: &Path) -> Permits {
        let mut p = Permits {
            path: path.into(),
            stamp: None,
            rules: Vec::new(),
            once: Vec::new(),
        };
        p.reload();
        p
    }

    pub fn rules(&self) -> &[Rule] {
        &self.rules
    }

    /// if the file changed, reads it again: a manual edit takes effect at once.
    fn reload(&mut self) {
        let now = stamp(&self.path);
        if now == self.stamp {
            return;
        }
        self.stamp = now;
        self.rules.clear();
        let Ok(text) = fs::read_to_string(&self.path) else {
            return;
        };
        match parse(&text) {
            Some(rules) => self.rules = rules,
            None => {
                let aside = self.path.with_extension("json.bak");
                let kept = fs::copy(&self.path, &aside).is_ok();
                let where_ = if kept { " (copied to .bak)" } else { "" };
                eprintln!("zeppelin: {} is not valid{where_}", self.path.display());
            }
        }
    }

    pub fn decide(&mut self, who: &Identity, cap: Cap) -> Decision {
        if who.trusted {
            return Decision::Allow;
        }
        self.reload();
        let same = |i: &Identity| (i.pid, i.started) == (who.pid, who.started) && who.started != 0;
        let once = self.once.iter().find(|(i, c, _)| same(i) && *c == cap);
        let rule = self
            .rules
            .iter()
            .find(|r| !who.program.is_empty() && r.program == who.program && r.cap == cap);
        match once.map(|o| o.2).or(rule.map(|r| r.allow)) {
            Some(true) => Decision::Allow,
            Some(false) => Decision::Deny,
            None => Decision::Ask,
        }
    }

    pub fn answer(&mut self, who: &Identity, cap: Cap, answer: Answer) {
        let allow = matches!(answer, Answer::Once | Answer::Always);
        let old = |i: &Identity, c: Cap| (i.pid, c) == (who.pid, cap);
        self.once.retain(|(i, c, _)| i.is_alive() && !old(i, *c));
        // a program with no known name can't be remembered.
        if matches!(answer, Answer::Deny | Answer::Once) || who.program.is_empty() {
            self.once.push((who.clone(), cap, allow));
            return;
        }
        self.reload();
        let program = &who.program;
        self.rules.retain(|r| (&r.program, r.cap) != (program, cap));
        self.rules.push(Rule {
            program: program.clone(),
            cap,
            allow,
        });
        if !self.save_or_warn() {
            self.once.push((who.clone(), cap, allow)); // at least for this process
        }
    }

    /// removes all of the program's rules; returns how many there were.
    pub fn forget(&mut self, program: &str) -> usize {
        self.reload();
        let before = self.rules.len();
        self.rules.retain(|r| r.program != program);
        let gone = before - self.rules.len();
        if gone > 0 {
            self.save_or_warn();
        }
        gone
    }

    fn save_or_warn(&mut self) -> bool {
        let saved = self.save();
        if let Err(e) = &saved {
            eprintln!("zeppelin: cannot save permissions: {e}");
        }
        self.stamp = stamp(&self.path);
        saved.is_ok()
    }

    fn save(&self) -> io::Result<()> {
        let rules = self
            .rules
            .iter()
            .map(|r| json!({ "program": r.program, "cap": r.cap.name(), "allow": r.allow }));
        let all = json!({ "version": 1, "rules": rules.collect::<Vec<_>>() });
        if let Some(dir) = self.path.parent() {
            fs::create_dir_all(dir)?;
        }
        let new = self.path.with_extension("json.new");
        let _ = fs::remove_file(&new);
        let mut options = fs::OpenOptions::new();
        let mut file = options
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&new)?;
        writeln!(file, "{all:#}")?;
        file.sync_all()?;
        fs::rename(&new, &self.path)
    }
}

/// `zeppelin permissions [forget PROGRAM]`
pub fn command(args: &[String]) -> Result<String, String> {
    let path = default_path().ok_or("HOME is not set")?;
    let mut permits = Permits::open(&path);
    match args {
        [] if permits.rules.is_empty() => Ok("no saved permissions\n".into()),
        [] => {
            let line = |r: &Rule| {
                let verdict = if r.allow { "always" } else { "never" };
                format!("{verdict:<7} {:<15} {}\n", r.cap.name(), r.program)
            };
            Ok(permits.rules.iter().map(line).collect())
        }
        [verb, program] if verb == "forget" => match permits.forget(program) {
            0 => Err(format!("nothing saved for {program}")),
            n => Ok(format!("forgot {n} permission(s) of {program}\n")),
        },
        _ => Err("usage: zeppelin permissions [forget PROGRAM]".into()),
    }
}
