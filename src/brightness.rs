//! software dimming for screens whose brightness the computer can't change (TVs): the screen's color
//! table is scaled. `zeppelin ddcutil` speaks `ddcutil`'s language; since Noctalia drives external screens
//! with it, the built-in brightness bar and keys work on the TV too.

use crate::gamma::Entry;
use crate::screens::{OutputId, Screen};
use crate::server::Server;
use serde_json::{Value, json};
use std::path::PathBuf;

/// anything less makes the screen unreadable.
const LEAST: u8 = 5;

#[derive(Default)]
pub struct Brightness {
    /// screen name and percent; a screen that doesn't write is at full brightness.
    levels: Vec<(String, u8)>,
    /// file where it is kept between sessions; if missing, nothing is kept.
    pub file: Option<PathBuf>,
}

pub fn default_path() -> Option<PathBuf> {
    Some(crate::permit::default_path()?.with_file_name("brightness.json"))
}

impl Brightness {
    pub fn open(file: PathBuf) -> Brightness {
        let text = std::fs::read_to_string(&file).unwrap_or_default();
        let saved: Value = serde_json::from_str(&text).unwrap_or_default();
        let level = |(name, v): (&String, &Value)| {
            Some((name.clone(), (v.as_u64()?.min(100) as u8).max(LEAST)))
        };
        let all = saved.as_object().into_iter().flatten();
        Brightness {
            levels: all.filter_map(level).collect(),
            file: Some(file),
        }
    }

    pub fn get(&self, name: &str) -> u8 {
        let mine = self.levels.iter().find(|l| l.0 == name);
        mine.map_or(100, |l| l.1)
    }

    fn set(&mut self, name: &str, level: u8) {
        self.levels.retain(|l| l.0 != name);
        if level < 100 {
            self.levels.push((name.into(), level));
        }
        let Some(file) = &self.file else {
            return;
        };
        let all: serde_json::Map<_, _> = (self.levels.iter())
            .map(|l| (l.0.clone(), l.1.into()))
            .collect();
        // if it can't be saved, it only lasts for this session.
        let _ = file.parent().map(std::fs::create_dir_all);
        let _ = std::fs::write(file, Value::from(all).to_string());
    }
}

/// the table at the `level` percent. the percent is the light; the table holds the gamma value.
fn dim(table: Option<&[Entry]>, size: u32, level: u8) -> Vec<Entry> {
    let factor = (level as f64 / 100.0).powf(1.0 / 2.2);
    let scale = |v: u16| (v as f64 * factor).round() as u16;
    let straight = |i: u32| {
        let v = (i as u64 * 65535 / (size.max(2) - 1) as u64) as u16;
        [v, v, v, 0]
    };
    let from = |i| table.map_or_else(|| straight(i), |t| t[i as usize]);
    (0..size).map(|i| from(i).map(scale)).collect()
}

/// a screen whose own light is set from the computer is not our job.
fn is_internal(name: &str) -> bool {
    ["LVDS", "eDP", "DSI"].iter().any(|p| name.starts_with(p))
}

impl Server {
    fn screens_dimmed(&self) -> impl Iterator<Item = &Screen> {
        let all = self.shell.iter().flat_map(|s| s.outputs());
        all.filter(|s| !is_internal(&s.info.name) && self.gamma.size(s.id).is_some())
    }

    /// the color table to install on the screen: what the program asked for, scaled by brightness.
    pub fn colour_table(&self, id: OutputId) -> Option<Vec<Entry>> {
        let table = self.gamma.table(id);
        let name = self.shell.as_ref()?.screen(id)?.info.name.as_str();
        let level = if is_internal(name) {
            100
        } else {
            self.brightness.get(name)
        };
        match (level, self.gamma.size(id)) {
            (100, _) | (_, None) => table.map(<[_]>::to_vec),
            (level, Some(size)) => Some(dim(table, size, level)),
        }
    }

    /// screens that can be dimmed, and their percents.
    pub(crate) fn brightness_list(&self) -> Value {
        let one = |s: &Screen| json!({ "output": s.info.name, "percent": self.brightness.get(&s.info.name) });
        self.screens_dimmed().map(one).collect()
    }

    pub fn set_brightness(&mut self, name: &str, percent: u8) -> Result<u8, String> {
        if !self.screens_dimmed().any(|s| s.info.name == name) {
            return Err(format!("the brightness of {name} cannot be set here"));
        }
        let level = percent.clamp(LEAST, 100);
        if level != self.brightness.get(name) {
            self.brightness.set(name, level);
            self.gamma.version += 1;
            self.core.dirty = 1;
        }
        Ok(level)
    }
}

// ---- komutlar ----

fn list() -> Result<Vec<(String, u8)>, String> {
    let reply = crate::picker::ask(&json!("BrightnessList"))?;
    let one = |o: &Value| {
        Some((
            o["output"].as_str()?.to_owned(),
            o["percent"].as_u64()? as u8,
        ))
    };
    let all = reply.as_array().into_iter().flatten();
    Ok(all.filter_map(one).collect())
}

fn put(name: &str, percent: u8) -> Result<(), String> {
    let request = json!({ "Brightness": { "output": name, "percent": percent } });
    crate::picker::ask(&request).map(|_| ())
}

/// `zeppelin brightness [OUTPUT N|+N|-N]`
pub fn command(args: &[String]) -> Result<String, String> {
    let all = list()?;
    match args {
        [] => Ok(all.iter().map(|(n, p)| format!("{n} {p}\n")).collect()),
        [name, value] => {
            let now = all.iter().find(|o| o.0 == *name);
            let now = now.ok_or(format!("no such output: {name}"))?.1 as i32;
            let n: i32 = value.parse().map_err(|_| format!("bad value: {value}"))?;
            let to = if value.starts_with(['+', '-']) {
                now + n
            } else {
                n
            };
            put(name, to.clamp(0, 100) as u8).map(|()| String::new())
        }
        _ => Err("usage: zeppelin brightness [OUTPUT N|+N|-N]".into()),
    }
}

/// a made-up but always the same I2C number.
fn bus(name: &str) -> u32 {
    100 + name.bytes().fold(0u32, |h, b| (h * 31 + b as u32) % 900)
}

/// the part of `ddcutil` that Noctalia uses: `detect`, `getvcp 10`, `setvcp 10 N`.
fn answer(
    args: &[String],
    all: &[(String, u8)],
    mut put: impl FnMut(&str, u8) -> Result<(), String>,
) -> Result<String, String> {
    let after = |word: &str, n: usize| {
        let at = args.iter().position(|a| a == word)?;
        args.get(at + n).map(String::as_str)
    };
    if args.iter().any(|a| a == "detect") {
        if all.is_empty() {
            return Ok("No displays found\n".into());
        }
        let one = |(i, (name, _)): (usize, &(String, u8))| {
            let (n, bus) = (i + 1, bus(name));
            format!(
                "Display {n}\n   I2C bus:  /dev/i2c-{bus}\n   DRM_connector:  {name}\n   Monitor:  {name}\n\n"
            )
        };
        return Ok(all.iter().enumerate().map(one).collect());
    }
    let wanted: Option<u32> = after("--bus", 1).and_then(|b| b.parse().ok());
    let (name, level) = (all.iter())
        .find(|o| Some(bus(&o.0)) == wanted)
        .ok_or("Display not found")?;
    if after("getvcp", 1) == Some("10") {
        return Ok(format!(
            "VCP code 0x10 (Brightness): current value = {level:5}, max value =   100\n"
        ));
    }
    match (after("setvcp", 1), after("setvcp", 2).map(str::parse::<u8>)) {
        (Some("10"), Some(Ok(n))) => put(name, n).map(|()| String::new()),
        _ => Err("only detect, getvcp 10 and setvcp 10 N are supported".into()),
    }
}

/// `zeppelin ddcutil ...`
pub fn ddcutil(args: &[String]) -> Result<String, String> {
    // if zeppelin is not running (niri session) there is no screen to drive either.
    answer(args, &list().unwrap_or_default(), put)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(line: &str) -> Vec<String> {
        line.split(' ').map(str::to_owned).collect()
    }

    #[test]
    fn noctalia_can_read_and_set_through_ddcutil() {
        let all = [("HDMI-A-1".to_owned(), 80)];
        let refuse = |_: &str, _: u8| -> Result<(), String> { panic!("must not write") };
        let seen = answer(&args("--noconfig detect"), &all, refuse).unwrap();
        let lines: Vec<_> = seen.lines().map(str::trim).collect();
        assert!(lines[0].starts_with("Display 1"));
        let bus = lines[1].strip_prefix("I2C bus:  /dev/i2c-").unwrap();
        assert_eq!(lines[2], "DRM_connector:  HDMI-A-1");
        let base = format!("--noconfig --enable-dynamic-sleep --sleep-multiplier 0.1 --bus {bus}");
        let got = answer(&args(&format!("{base} getvcp 10")), &all, refuse).unwrap();
        assert!(
            got.contains("current value =    80, max value =   100"),
            "{got}"
        );
        let mut set = Vec::new();
        let line = format!("{base} --noverify setvcp 10 35");
        answer(&args(&line), &all, |n, p| {
            set.push((n.to_owned(), p));
            Ok(())
        })
        .unwrap();
        assert_eq!(set, [("HDMI-A-1".to_owned(), 35)]);
        assert!(answer(&args("--bus 7 getvcp 10"), &all, refuse).is_err());
        assert_eq!(
            answer(&args("detect"), &[], refuse).unwrap(),
            "No displays found\n"
        );
    }

    #[test]
    fn dimming_scales_light_not_code_values() {
        let half = dim(None, 256, 50);
        assert_eq!((half.len(), half[0]), (256, [0; 4]));
        let light = (half[255][0] as f64 / 65535.0).powf(2.2);
        assert!((light - 0.5).abs() < 0.001, "{light}");
        // night light ratios stay intact.
        let warm = [[0, 0, 0, 0], [60000, 40000, 20000, 0]];
        let [r, g, b, _] = dim(Some(&warm), 2, 30)[1];
        assert!(
            (r as f64 / g as f64 - 1.5).abs() < 0.001 && (g as f64 / b as f64 - 2.0).abs() < 0.001
        );
    }

    #[test]
    fn levels_survive_a_restart() {
        let dir = std::env::temp_dir().join(format!("zp-bright-{}", std::process::id()));
        let file = dir.join("brightness.json");
        let mut b = Brightness::open(file.clone());
        assert_eq!(b.get("HDMI-A-1"), 100);
        b.set("HDMI-A-1", 40);
        assert_eq!(Brightness::open(file.clone()).get("HDMI-A-1"), 40);
        std::fs::write(&file, r#"{"HDMI-A-1": 0, "B": "x"}"#).unwrap();
        assert_eq!(Brightness::open(file).get("HDMI-A-1"), LEAST);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
