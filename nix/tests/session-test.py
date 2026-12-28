import re

USER = "XDG_RUNTIME_DIR=/run/user/1000 DBUS_SESSION_BUS_ADDRESS=unix:path=/run/user/1000/bus"


def user(cmd):
    return f"su alice -c '{USER} {cmd}'"


def journal():
    return machine.execute("journalctl -t zeppelin -t zeppelin-session -t systemd _UID=1000 -o cat --no-pager | tail -50")[1]


def login(first=False):
    """Ly ekraninda girer. Ilkinde imlec kullanici satirindadir, sonra parolada."""
    machine.wait_until_tty_matches("1", "password")
    machine.send_key("ctrl-alt-f1")
    machine.sleep(1)
    for _ in range(4):
        if "alice" in machine.get_tty_text("1"):
            break
        machine.send_key("left")
        machine.sleep(1)
    print(machine.get_tty_text("1"))
    if first:
        machine.send_key("tab")
    machine.send_chars("foobar\n")


def running():
    try:
        machine.wait_until_succeeds(user("systemctl --user is-active zeppelin.service"), timeout=30)
        machine.wait_until_succeeds("pgrep -x foot", timeout=20)
    except Exception:
        print(machine.get_tty_text("1"))
        print(journal())
        raise


def back_at_ly():
    machine.wait_until_fails("pidof zeppelin", timeout=15)
    machine.wait_until_tty_matches("1", "password", timeout=30)
    assert "tty1" in machine.succeed("cat /sys/class/tty/tty0/active")


def programs_gone():
    machine.wait_until_fails("pgrep -f '[s]leep 4242'", timeout=10)
    machine.wait_until_fails("pgrep -x foot", timeout=10)


def quit_action():
    machine.succeed(
        "su alice -c \"python3 -c \\\"import socket;s=socket.socket(socket.AF_UNIX);"
        "s.connect('/run/user/1000/zeppelin-1.ipc.sock');"
        "s.sendall(b'{\\\\\\\"Action\\\\\\\":{\\\\\\\"Quit\\\\\\\":{\\\\\\\"skip_confirmation\\\\\\\":true}}}\\\\n');s.recv(99)\\\"\""
    )


machine.wait_for_unit("screens.service")

with subtest("ly_starts_zeppelin"):
    login(first=True)
    running()
    # software drawing is slow: wait for the first frame.
    machine.wait_until_succeeds(
        "mkdir -p /tmp/grab; test $(zp-grab /run/zp-card /tmp/grab | grep -c 1024x768) = 2", timeout=20
    )
    env = machine.succeed("cat /tmp/env")
    for want in ["WAYLAND_DISPLAY=zeppelin-1", "XDG_CURRENT_DESKTOP=zeppelin", "NIRI_SOCKET=/run/user/1000/"]:
        assert want in env, env
    assert "NOTIFY_SOCKET" not in env
    shared = machine.succeed(user("systemctl --user show-environment"))
    for want in ["WAYLAND_DISPLAY=zeppelin-1", "XDG_CURRENT_DESKTOP=zeppelin", "NIRI_SOCKET=", "DISPLAY=:"]:
        assert want in shared, shared
    machine.succeed(user("systemctl --user is-active graphical-session.target"))
    # must not overwrite the unit package nixos generated, only add to it.
    unit = machine.succeed(user("systemctl --user show zeppelin.service"))
    for want in ["Type=notify", "NotifyAccess=main", "WatchdogUSec=20s", "Slice=session.slice"]:
        assert want in unit.splitlines(), unit
    # realtime, but no kill limit; the programs it starts are normal.
    pid = machine.succeed("pidof zeppelin").strip()
    policies = machine.succeed(f"for t in /proc/{pid}/task/*; do chrt -p $(basename $t); done")
    assert policies.count("SCHED_RR") == 2, policies
    limits = machine.succeed(f"cat /proc/{pid}/limits")
    assert re.search(r"realtime timeout +100000 +unlimited", limits), limits
    assert "SCHED_OTHER" in machine.succeed("chrt -p $(pgrep -of 'foot sleep 1000')")
    # for noctalia's brightness: the `ddcutil` on PATH is ours.
    path = re.search(r"^PATH=(.*)$", env, re.M).group(1)
    assert "Virtual-3" in machine.succeed(user(f"PATH={path} ddcutil --noconfig detect"))
    # noctalia launches programs this way.
    machine.succeed(user("systemd-run --user --quiet foot sleep 777"))
    machine.wait_until_succeeds("pgrep -f '[f]oot sleep 777'", timeout=10)

with subtest("portal_works_in_the_session"):
    machine.succeed(user(
        "busctl --user --timeout=25 call org.freedesktop.portal.Desktop /org/freedesktop/portal/desktop "
        "org.freedesktop.DBus.Properties Get ss org.freedesktop.portal.ScreenCast AvailableSourceTypes"
    ))
    machine.succeed("pgrep -f [x]dg-desktop-portal-wlr")
    # sharing must open our picker: the portal reads our config from /etc/xdg.
    portal = machine.succeed("tr '\\0' '\\n' < /proc/$(pgrep -f [x]dg-desktop-portal-wlr | head -1)/cmdline | head -1").strip()
    name = machine.succeed("tr '\\0' '\\n' < /proc/$(pgrep -f [x]dg-desktop-portal-wlr | head -1)/environ | grep ^XDG_CURRENT_DESKTOP=").strip()
    out = machine.succeed(user(f"{name} timeout 3 {portal} --replace --loglevel=TRACE") + " 2>&1 || true")
    assert "chooser_cmd: zeppelin pick" in out, out

with subtest("second_session_is_refused"):
    code, out = machine.execute(user("zeppelin-session --login") + " 2>&1")
    assert code == 1 and "already running" in out, out
    machine.succeed("pidof zeppelin")

def corners():
    """Taranan goruntulerin sol alt kosesi."""
    out = machine.succeed("rm -rf /tmp/grab; mkdir -p /tmp/grab; zp-grab /run/zp-card /tmp/grab")
    shots = {}
    for name, size in re.findall(r"^(\S+) (\d+x\d+)$", out, re.M):
        machine.copy_from_machine(f"/tmp/grab/{name}.ppm", "")
        w, h = map(int, size.split("x"))
        data = (machine.out_dir / f"{name}.ppm").read_bytes()[-w * h * 3 :]
        at = ((h - 5) * w + 5) * 3
        shots[name] = data[at : at + 3].hex()
    print(shots)
    return shots


def lock():
    machine.send_key("meta_l-l")
    try:
        machine.wait_until_succeeds("pgrep -f '[s]waylock -c'", timeout=10)
    except Exception:
        print(machine.execute("ps -eo pid,comm,args | grep -v '\\['")[1])
        print(journal())
        raise
    machine.sleep(3)
    assert set(corners().values()) == {"336699"}, journal()


with subtest("password_unlocks_the_screen"):
    lock()
    machine.send_chars("yanlis\n")
    machine.sleep(5)
    assert set(corners().values()) == {"336699"}
    machine.send_chars("foobar\n")
    machine.wait_until_fails("pgrep -f '[s]waylock -c'", timeout=15)
    machine.sleep(2)
    assert "336699" not in corners().values()

with subtest("dead_locker_is_rescued_from_another_terminal"):
    lock()
    machine.succeed("pkill -KILL -f '[s]waylock -c'")
    machine.sleep(2)
    # a program dying does not make windows invisible: both screens are the same empty background.
    dead = corners()
    assert len(set(dead.values())) == 1 and "336699" not in dead.values(), dead
    code, out = machine.execute(user("zeppelin unlock") + " 2>&1")
    assert code != 0 and "another terminal" in out, out
    machine.send_key("ctrl-alt-f2")
    machine.wait_until_succeeds("grep -x tty2 /sys/class/tty/tty0/active", timeout=10)
    machine.succeed(user("zeppelin unlock"))
    machine.send_key("ctrl-alt-f1")
    machine.wait_until_succeeds("grep -x tty1 /sys/class/tty/tty0/active", timeout=10)
    machine.sleep(3)
    # opened: the shortcut can lock again.
    lock()
    machine.send_chars("foobar\n")
    machine.wait_until_fails("pgrep -f '[s]waylock -c'", timeout=15)

with subtest("logout_returns_to_ly"):
    quit_action()
    back_at_ly()
    programs_gone()
    machine.wait_until_fails(user("systemctl --user is-active graphical-session.target"), timeout=10)
    machine.wait_until_fails(user("systemctl --user show-environment") + " | grep WAYLAND_DISPLAY", timeout=10)

with subtest("crash_returns_to_ly"):
    login()
    running()
    machine.succeed("pkill -KILL -x zeppelin")
    back_at_ly()

with subtest("frozen_session_returns_to_ly"):
    machine.sleep(2)
    login()
    running()
    machine.sleep(25)  # bekciyle calisan oturum kapanmaz
    machine.succeed("pidof zeppelin")
    machine.succeed("pkill -STOP -x zeppelin")
    machine.wait_until_fails("pidof zeppelin", timeout=40)
    back_at_ly()

with subtest("programs_die_with_the_session"):
    programs_gone()
    login()  # can log in again after a crash too
    running()
