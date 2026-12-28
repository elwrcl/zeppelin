//! config file.

use std::fs;
use std::path::PathBuf;
use zeppelin::config::{
    Action, Anchored, Config, ConfigFile, Mods, Opening, Struts, Trigger, Width, opening,
};

const NIRI: &str = include_str!("data/niri-config.kdl");

fn dir(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("zp-config-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&d);
    fs::create_dir_all(&d).unwrap();
    d
}

#[test]
fn users_niri_config_parses() {
    let (c, warnings) = Config::parse(NIRI).unwrap();
    assert_eq!(c.layout.gaps, 5.0);
    assert_eq!(
        c.layout.struts,
        Struts {
            left: -5.0,
            right: -5.0,
            top: -5.0,
            bottom: -5.0
        }
    );
    assert_eq!(c.layout.default_width, Width::Proportion(1.0));
    assert_eq!(c.layout.presets.len(), 3);
    assert_eq!(
        (
            c.input.layout.as_str(),
            c.input.repeat_delay,
            c.input.repeat_rate
        ),
        ("tr", 250, 35)
    );
    assert_eq!(c.input.focus_follows_mouse, Some(0.0));
    assert_eq!((c.slowdown, c.prefer_no_csd), (0.8, true));
    assert_eq!((c.cursor.theme.as_str(), c.cursor.size), ("default", 24));
    assert!(c.binds.len() > 60, "{}", c.binds.len());
    assert_eq!(c.startup[1], ["valw", "backdrop"]);
    assert!(
        c.environment
            .contains(&("TERMINAL".into(), Some("ghostty".into())))
    );
    for w in &warnings {
        assert!(w.contains("not supported yet"), "{w}");
    }
    // the same warning is written only once.
    let mut unique = warnings.clone();
    unique.dedup();
    assert_eq!(unique, warnings);

    let find = |t: Trigger, mods: Mods| {
        c.binds
            .iter()
            .find(|b| b.trigger == t && b.mods == mods)
            .unwrap()
    };
    let main = Mods {
        main: true,
        ..Default::default()
    };
    let b = find(Trigger::Key("Return".into()), main);
    assert_eq!(
        (&b.action, b.repeat),
        (&Action::Spawn(vec!["ghostty".into()]), true)
    );
    let b = find(Trigger::WheelDown, main);
    assert_eq!(
        (&b.action, b.cooldown_ms),
        (&Action::FocusWorkspaceDown, 150)
    );
    let b = find(Trigger::Key("0".into()), main);
    assert_eq!(b.action, Action::FocusWorkspace(10));
    let b = find(
        Trigger::Key("Z".into()),
        Mods {
            alt: true,
            ..Default::default()
        },
    );
    assert!(!b.repeat);
    let b = find(Trigger::Key("Tab".into()), main);
    assert_eq!(b.action, Action::ToggleOverview);
    let b = find(
        Trigger::Key("L".into()),
        Mods {
            main: true,
            shift: true,
            ..Default::default()
        },
    );
    assert_eq!(b.action, Action::SpawnSh("noctalia msg lock".into()));
}

#[test]
fn default_matches_users_settings() {
    let (niri, _) = Config::parse(NIRI).unwrap();
    let d = Config::default();
    assert_eq!(
        (&d.layout, &d.input, d.slowdown),
        (&niri.layout, &niri.input, niri.slowdown)
    );
    assert!(d.prefer_no_csd);
    assert!(d.binds.iter().any(|b| b.action == Action::FocusColumnLeft));
    assert!(d.binds.iter().any(|b| b.action == Action::Quit));
}

#[test]
fn unknown_and_wrong_values_are_warnings() {
    let text = "layout {\n gaps 8\n sparkle true\n}\nteleport\nbinds {\n Mod+Q { close-window; }\n\
                Mod+X { explode; }\n Foo+Y { close-window; }\n Mod+Z { focus-workspace \"iki\"; }\n}";
    let (c, w) = Config::parse(text).unwrap();
    assert_eq!((c.layout.gaps, c.binds.len()), (8.0, 1));
    assert_eq!(w.len(), 5, "{w:#?}");
    // unset defaults stay.
    assert_eq!(
        c.layout.default_width,
        Config::default().layout.default_width
    );
}

#[test]
fn out_of_range_numbers_are_refused() {
    for bad in [
        "layout { gaps -3; }",
        "layout { gaps 99999999; }",
        "animations { slowdown -1; }",
        "layout { default-column-width { proportion 0; }; }",
        "input { keyboard { repeat-rate -5; }; }",
    ] {
        let (c, w) = Config::parse(bad).unwrap();
        let d = Config::default();
        assert_eq!(
            (c.layout, c.slowdown, c.input),
            (d.layout, d.slowdown, d.input),
            "{bad}"
        );
        assert_eq!(w.len(), 1, "{bad}: {w:?}");
    }
}

#[test]
fn syntax_error_is_reported() {
    let e = Config::parse("layout {\n gaps 5\n").unwrap_err();
    assert!(!e.is_empty());
}

#[test]
fn reload_follows_the_file() {
    let d = dir("reload");
    let path = d.join("config.kdl");
    fs::write(&path, "layout { gaps 5; }").unwrap();
    let mut f = ConfigFile::watch(&path).unwrap();
    assert_eq!(f.current().unwrap().unwrap().0.layout.gaps, 5.0);
    assert!(f.reload().is_none(), "no change");

    // a file still being written is not read.
    let mut half = fs::OpenOptions::new()
        .write(true)
        .truncate(true)
        .open(&path)
        .unwrap();
    std::io::Write::write_all(&mut half, b"layout {").unwrap();
    assert!(f.reload().is_none());
    std::io::Write::write_all(&mut half, b" gaps 7; }").unwrap();
    drop(half);
    assert_eq!(f.reload().unwrap().unwrap().0.layout.gaps, 7.0);

    fs::write(&path, "layout {").unwrap();
    assert!(f.reload().unwrap().is_err());
    fs::remove_file(&path).unwrap();
    assert!(f.reload().is_none(), "a deleted file does not break the settings");
}

#[test]
fn half_written_file_waits_even_if_a_neighbour_changes() {
    let d = dir("half");
    let path = d.join("config.kdl");
    fs::write(&path, "layout { gaps 5; }").unwrap();
    let mut f = ConfigFile::watch(&path).unwrap();
    f.current().unwrap().unwrap();
    // the editor creates the empty file first, then fills it.
    fs::remove_file(&path).unwrap();
    let mut half = fs::File::create(&path).unwrap();
    std::io::Write::write_all(&mut half, b"layout {\n}\n").unwrap();
    assert!(f.reload().is_none(), "the write did not finish");
    fs::write(d.join("baska.kdl"), "x").unwrap();
    assert!(f.reload().is_none(), "neighboring file");
    std::io::Write::write_all(&mut half, b"layout { gaps 9; }").unwrap();
    drop(half);
    assert_eq!(f.reload().unwrap().unwrap().0.layout.gaps, 9.0);
    // if a link is replaced by a new one, it is read at once.
    let real = d.join("real");
    fs::write(&real, "layout { gaps 3; }").unwrap();
    f.reload();
    fs::remove_file(&path).unwrap();
    std::os::unix::fs::symlink(&real, &path).unwrap();
    assert_eq!(f.reload().unwrap().unwrap().0.layout.gaps, 3.0);
}

/// home-manager changes not the file but the place it points to.
#[test]
fn symlink_swap_triggers_reload() {
    let d = dir("symlink");
    let path = d.join("config.kdl");
    fs::write(d.join("eski"), "layout { gaps 1; }").unwrap();
    fs::write(d.join("yeni"), "layout { gaps 2; }").unwrap();
    std::os::unix::fs::symlink(d.join("eski"), &path).unwrap();
    let mut f = ConfigFile::watch(&path).unwrap();
    f.current().unwrap().unwrap();
    std::os::unix::fs::symlink(d.join("yeni"), d.join("gecici")).unwrap();
    fs::rename(d.join("gecici"), &path).unwrap();
    assert_eq!(f.reload().unwrap().unwrap().0.layout.gaps, 2.0);
}

#[test]
fn missing_file_and_directory_are_fine() {
    let d = dir("missing");
    let mut f = ConfigFile::watch(&d.join("yok/config.kdl")).unwrap();
    assert!(f.current().is_none());
    assert!(f.reload().is_none());
}

#[test]
fn layer_rules_are_read() {
    let (c, w) = Config::parse(NIRI).unwrap();
    assert!(!w.iter().any(|w| w.contains("layer-rule")), "{w:?}");
    assert_eq!(c.layer_rules.len(), 2);
    let behind = |n: &str| {
        c.layer_rules
            .iter()
            .any(|r| r.within_backdrop && r.matches(n))
    };
    assert!(behind("noctalia-backdrop-ZEPPELIN-1") && behind("valw-backdrop"));
    assert!(!behind("noctalia-wallpaper") && !behind("valw-backdrop-2"));
    let (_, w) = Config::parse("layer-rule { match namespace=\"a\"; opacity 0.5; }").unwrap();
    assert_eq!(w, ["layer-rule: opacity is not supported yet"]);
}

#[test]
fn bad_regex_is_a_warning() {
    let text = "layer-rule { match namespace=\"(\"; place-within-backdrop true; }";
    let (c, w) = Config::parse(text).unwrap();
    assert_eq!((c.layer_rules.len(), w.len()), (0, 1));
    assert!(w[0].starts_with("layer-rule: bad pattern"), "{w:?}");
}

#[test]
fn window_rules_are_read() {
    let (c, w) = Config::parse(NIRI).unwrap();
    assert!(!w.iter().any(|w| w.contains("window-rule")), "{w:?}");
    let of = |app: &str, title: &str| opening(&c.window_rules, app, title);
    assert_eq!(of("ghostty", "~"), Opening::default());
    assert_eq!(of("firefox", "Open File - x").floating, Some(true));
    assert_eq!(of("", "Picture-in-Picture").floating, Some(true));
    let volume = of("org.pulseaudio.pavucontrol", "Volume Control");
    assert_eq!(volume.width, Some(Some(Width::Fixed(800.0))));
    assert_eq!(volume.floating, Some(true));
    // the next rule overrides the earlier one, but only in the property it names.
    assert_eq!(of("steam", "Friends List").floating, Some(true));
    assert_eq!(of("steam", "Steam").floating, Some(false));
    let toast = Opening {
        floating: Some(true),
        focused: Some(false),
        width: None,
        position: Some(Anchored {
            x: 0.0,
            y: 0.0,
            to: (1, 1),
        }),
    };
    assert_eq!(of("steam", "notificationtoasts_7_desktop"), toast);
}

#[test]
fn window_rule_matching() {
    let floats = |rule: &str, app: &str, title: &str| {
        let text = format!("window-rule {{ {rule}; open-floating true; }}");
        let (c, w) = Config::parse(&text).unwrap();
        assert_eq!(w, [""; 0], "{rule}");
        opening(&c.window_rules, app, title).floating == Some(true)
    };
    // all of the items in a line, or any of the lines.
    let both = r#"match app-id="^a$" title="b""#;
    assert!(floats(both, "a", "abc"));
    assert!(!floats(both, "a", "x") && !floats(both, "x", "b"));
    let any = r#"match app-id="^a$"; match title="b""#;
    assert!(floats(any, "a", "x") && floats(any, "x", "b") && !floats(any, "x", "x"));
    let but = r#"match app-id="a"; exclude title="b"; exclude title="c""#;
    assert!(floats(but, "a", "x") && !floats(but, "a", "b") && !floats(but, "a", "c"));
    // if there is no match line, all of them.
    let rest = r#"exclude app-id="a" title="b""#;
    assert!(floats(rest, "x", "x") && floats(rest, "a", "x") && !floats(rest, "a", "b"));
}

#[test]
fn window_rule_values() {
    let read = |text: &str| {
        let (c, w) = Config::parse(&format!("window-rule {{ {text}; }}")).unwrap();
        (opening(&c.window_rules, "", ""), w)
    };
    let width = |text: &str| read(&format!("default-column-width {text}"));
    let half = Some(Some(Width::Proportion(0.5)));
    assert_eq!(width("{ proportion 0.5; }").0.width, half);
    assert_eq!(width("{}").0.width, Some(None));
    let place = |text: &str| {
        let (o, w) = read(&format!("default-floating-position {text}"));
        assert_eq!(w, [""; 0], "{text}");
        o.position.unwrap()
    };
    assert_eq!(
        place("x=10 y=-2.5"),
        Anchored {
            x: 10.0,
            y: -2.5,
            to: (-1, -1)
        }
    );
    for (name, to) in [
        ("top-left", (-1, -1)),
        ("top", (0, -1)),
        ("top-right", (1, -1)),
        ("left", (-1, 0)),
        ("right", (1, 0)),
        ("bottom-left", (-1, 1)),
        ("bottom", (0, 1)),
        ("bottom-right", (1, 1)),
    ] {
        assert_eq!(place(&format!("x=1 y=2 relative-to=\"{name}\"")).to, to);
    }
}

#[test]
fn wrong_window_rules_are_warnings() {
    for (text, rules, warning) in [
        (
            "opacity 0.5",
            1,
            "window-rule: opacity is not supported yet",
        ),
        // a condition not understood would be ignored, so the rule would match every window.
        (
            "match is-active=true",
            0,
            "window-rule: is-active is not supported yet",
        ),
        ("match title=\"(\"", 0, "window-rule: bad pattern"),
        ("exclude app-id=\"(\"", 0, "window-rule: bad pattern"),
        ("match title=5", 0, "bad value: match title=5"),
        ("open-floating \"no\"", 1, "bad value: open-floating"),
        (
            "default-column-width { proportion 0; }",
            1,
            "bad value: default-column-width",
        ),
        (
            "default-floating-position x=1",
            1,
            "bad value: default-floating-position",
        ),
        (
            "default-floating-position x=1 y=1 relative-to=\"middle\"",
            1,
            "bad value: default-floating-position",
        ),
    ] {
        let (c, w) = Config::parse(&format!("window-rule {{ {text}; }}")).unwrap();
        assert_eq!((c.window_rules.len(), w.len()), (rules, 1), "{text}: {w:?}");
        assert!(w[0].starts_with(warning), "{text}: {w:?}");
        assert_eq!(opening(&c.window_rules, "", ""), Opening::default());
    }
}

/// all the shortcuts the user has a counterpart for are also in the defaults.
#[test]
fn users_config_has_no_unknown_binds() {
    let (niri, w) = Config::parse(NIRI).unwrap();
    assert!(!w.iter().any(|w| w.contains("unknown")), "{w:?}");
    let ours = include_str!("../src/default-config.kdl");
    let (ours, w) = Config::parse(ours).unwrap();
    assert!(!w.iter().any(|w| w.contains("unknown")), "{w:?}");
    let known = |b: &&zeppelin::config::Bind| !matches!(b.action, Action::Unsupported(_));
    for b in niri.binds.iter().filter(known) {
        assert!(ours.binds.contains(b), "{b:?}");
    }
    // `valw backdrop` is visible only in the overview; it was taking 9% from a heavy app.
    let mut startup = niri.startup.clone();
    startup.retain(|c| c[..] != ["valw", "backdrop"]);
    assert_eq!(ours.startup, startup);
    assert_eq!(ours.layer_rules, niri.layer_rules);
    assert_eq!(ours.window_rules, niri.window_rules);
}

#[test]
fn outputs_are_read() {
    let text = r#"
output "HDMI-A-1" { mode "1920x1080@59.94"; position x=-277 y=-1080; transform "normal"; }
output "LVDS-1" { off; scale 1; }
output "DP-1" { mode "0x5"; position x=1; scale 2; }
binds {
    Mod+U { focus-monitor-up; }
    Mod+I { move-column-to-monitor-down; }
}
"#;
    let (c, warnings) = Config::parse(text).unwrap();
    let [hdmi, lvds, dp] = &c.outputs[..] else {
        panic!("{:?}", c.outputs)
    };
    let mode = hdmi.mode.unwrap();
    assert_eq!((mode.width, mode.height, mode.mhz), (1920, 1080, 59_940));
    assert_eq!((hdmi.position, hdmi.off), (Some((-277, -1080)), false));
    assert!(lvds.off && lvds.position.is_none());
    assert_eq!((dp.mode, dp.position), (None, None));
    assert_eq!(warnings.len(), 3, "{warnings:?}");
    use zeppelin::screens::Side;
    let actions: Vec<_> = c.binds.iter().map(|b| &b.action).collect();
    assert_eq!(
        actions,
        [
            &Action::FocusMonitor(Side::Up),
            &Action::MoveToMonitor(Side::Down)
        ]
    );
}

/// a setting niri doesn't know: on even if not written.
#[test]
fn edge_resistance_is_built_in() {
    let read = |text: &str| {
        let (c, warnings) = Config::parse(text).unwrap();
        (c.input.edge_resistance, warnings.len())
    };
    assert_eq!(read("input { focus-follows-mouse; }"), (50.0, 0));
    assert_eq!(read("input { edge-resistance 0; }"), (0.0, 0));
    assert_eq!(read("input { edge-resistance 120; }"), (120.0, 0));
    assert_eq!(read("input { edge-resistance -5; }"), (50.0, 1));
}
