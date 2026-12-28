//! environment of programs started inside zeppelin.

use std::ffi::OsString;
use zeppelin::server::Session;
use zeppelin::session::child_env;

#[test]
fn child_env_hides_outer_compositor() {
    let outer = [
        "UMBRIEL_SOCKET",
        "LABWC_PID",
        "NIRI_SOCKET",
        "HYPRLAND_INSTANCE_SIGNATURE",
        "SWAYSOCK",
        "MANGO_INSTANCE_SIGNATURE",
        "WAYLAND_SOCKET",
        "WAYLAND_DISPLAY",
        "XDG_CURRENT_DESKTOP",
        "DISPLAY",
        "HOME",
    ];
    let vars = outer.map(|k| (OsString::from(k), OsString::from("dis")));
    let session = Session {
        socket: "zeppelin-1".into(),
        ..Session::default()
    };
    let env = child_env(vars.into_iter(), &session, &[]);
    let env: Vec<_> = env
        .iter()
        .map(|(k, v)| (k.to_str().unwrap(), v.to_str().unwrap()))
        .collect();
    assert_eq!(
        env,
        [
            ("HOME", "dis"),
            ("WAYLAND_DISPLAY", "zeppelin-1"),
            ("XDG_CURRENT_DESKTOP", "zeppelin"),
            ("XDG_SESSION_DESKTOP", "zeppelin"),
            ("XDG_SESSION_TYPE", "wayland"),
        ]
    );
}
