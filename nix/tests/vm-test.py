# virtual-1 is the vm's own card; ours are virtual-2 and virtual-3.
import json
import re

WAY = "XDG_RUNTIME_DIR=/run/user/1000 WAYLAND_DISPLAY=zeppelin-1"


def user(cmd):
    return f"su alice -c '{WAY} {cmd}'"


def journal():
    return machine.execute("journalctl -t zeppelin -o cat --no-pager | tail -60")[1]


def start():
    machine.systemctl("start zeppelin.service")
    try:
        machine.wait_for_file("/run/user/1000/zeppelin-1", timeout=30)
        machine.sleep(2)
    except Exception:
        print(journal())
        raise


def grab():
    """Taranan goruntuler: baglayici -> (en, boy, pikseller)."""
    out = machine.succeed("rm -rf /tmp/grab; mkdir -p /tmp/grab; zp-grab /run/zp-card /tmp/grab")
    print(out)
    shots = {}
    for name, size in re.findall(r"^(\S+) (\d+x\d+)$", out, re.M):
        machine.copy_from_machine(f"/tmp/grab/{name}.ppm", "")
        data = (machine.out_dir / f"{name}.ppm").read_bytes()
        w, h = map(int, size.split("x"))
        shots[name] = (w, h, data[-w * h * 3 :])
    return shots


def pixel(shot, x, y):
    w, _, data = shot
    at = (y * w + x) * 3
    return data[at : at + 3].hex()


def foot(color, script):
    machine.succeed(
        user(f"setsid foot -o colors-dark.background={color} sh -c \"{script}\" >/tmp/foot 2>&1 &")
    )
    machine.sleep(3)


machine.wait_for_unit("multi-user.target")
machine.wait_for_unit("screens.service")

with subtest("both_outputs_show_the_right_picture"):
    start()
    print(journal())
    machine.send_key("meta_l-down")
    foot("336699", "sleep 1000")
    machine.send_key("meta_l-up")
    foot("993311", "sleep 1000")
    shots = grab()
    print(journal())
    sizes = {k: v[:2] for k, v in shots.items()}
    assert sizes == {"Virtual-2": (1024, 768), "Virtual-3": (800, 600)}, sizes
    assert pixel(shots["Virtual-2"], 90, 700) == "336699", pixel(shots["Virtual-2"], 90, 700)
    assert pixel(shots["Virtual-3"], 90, 500) == "993311", pixel(shots["Virtual-3"], 90, 500)

COLORS = {"Virtual-2": "336699", "Virtual-3": "993311"}


def colors():
    shots = grab()
    return {k: pixel(v, 90, v[1] - 70) for k, v in shots.items()}


def vt(n):
    machine.wait_until_succeeds(f"grep -qx tty{n} /sys/class/tty/tty0/active", timeout=10)


def reader(name):
    """Etkin ekranda, yazilan satiri dosyaya koyan pencere."""
    machine.succeed(f"printf 'IFS= read -r x\\nprintf %%s \"$x\" > /tmp/{name}\\nsleep 1000\\n' > /tmp/{name}.sh")
    foot("222222", f"sh /tmp/{name}.sh")


def typed(name):
    machine.wait_for_file(f"/tmp/{name}", timeout=10)
    return machine.succeed(f"cat /tmp/{name}")


with subtest("idle_costs_nothing"):
    pid = machine.succeed("pidof zeppelin").strip()
    ticks = f"awk '{{print $14+$15}}' /proc/{pid}/stat"
    before = int(machine.succeed(ticks))
    machine.sleep(5)
    used = int(machine.succeed(ticks)) - before
    print(f"idle: {used} ticks in 5 s")
    assert used <= 10, used

with subtest("typing_reaches_the_terminal"):
    reader("typed")
    for k in ["i", "semicolon", "bracket_left", "shift-a", "ret"]:
        machine.send_key(k)
    assert typed("typed") == "ışğA", typed("typed")
    machine.send_key("meta_l-q")
    machine.sleep(1)

with subtest("vt_switch_and_back"):
    open_files = "ls /proc/$(pidof zeppelin)/fd | wc -l"
    files = int(machine.succeed(open_files))
    for _ in range(3):
        machine.send_key("ctrl-alt-f2")
        vt(2)
        machine.sleep(1)
        machine.send_key("ctrl-alt-f7")
        vt(7)
        machine.sleep(1)
        assert colors() == COLORS, colors()
    now = int(machine.succeed(open_files))
    assert now <= files + 1, f"{files} -> {now}"
    reader("after")
    for k in ["o", "k", "ret"]:
        machine.send_key(k)
    assert typed("after") == "ok", typed("after")
    machine.send_key("meta_l-q")
    machine.sleep(1)

with subtest("key_held_across_vt_switch"):
    reader("held")
    machine.send_monitor_command("sendkey h 4000")
    machine.succeed("chvt 2")
    machine.sleep(2)
    machine.succeed("chvt 7")
    vt(7)
    machine.sleep(4)
    for k in ["b", "ret"]:
        machine.send_key(k)
    got = typed("held")
    print("held:", got)
    assert re.fullmatch("h{0,30}b", got), got
    machine.send_key("meta_l-q")
    machine.sleep(1)

with subtest("emergency_exit_frees_the_terminal"):
    machine.send_key("ctrl-alt-backspace")
    machine.wait_until_succeeds("! pidof zeppelin", timeout=10)
    assert "failed" not in machine.execute("systemctl is-failed zeppelin")[1], journal()
    machine.succeed("chvt 2")
    vt(2)

with subtest("sigkill_leaves_a_working_console"):
    start()
    foot("336699", "sleep 1000")
    machine.succeed("pkill -KILL -x zeppelin")
    machine.sleep(2)
    machine.succeed("chvt 3")
    vt(3)
    machine.wait_until_tty_matches("3", "login:")
    machine.send_chars("root\n")
    machine.wait_until_tty_matches("3", "machine")
    machine.send_chars("echo alive > /tmp/alive\n")
    machine.wait_for_file("/tmp/alive", timeout=10)
    machine.succeed("systemctl reset-failed zeppelin; systemctl stop zeppelin")
    start()  # yeniden acilabilir
    assert set(grab()) == set(COLORS)

VKMS = "/sys/kernel/config/vkms/zp/connectors"


def plug(i, on):
    machine.succeed(f"echo {1 if on else 2} > {VKMS}/k{i}/status")
    machine.sleep(2)


def ipc(request):
    out = machine.succeed(
        "su alice -c \"NIRI_SOCKET=/run/user/1000/zeppelin-1.ipc.sock python3 /tmp/ipc.py '%s'\"" % request.replace('"', '\\"')
    )
    return json.loads(out)["Ok"]


def lit():
    """Isigi yanan ekranlar."""
    out = machine.succeed("rm -rf /tmp/grab; mkdir -p /tmp/grab; zp-grab /run/zp-card /tmp/grab")
    return set(re.findall(r"^(\S+) \d+x\d+$", out, re.M))


machine.succeed(
    "printf '%s\\n' 'import os,socket,sys' 's=socket.socket(socket.AF_UNIX)' "
    "'s.connect(os.environ[\"NIRI_SOCKET\"])' 's.sendall(sys.argv[1].encode()+b\"\\n\")' "
    "'print(s.makefile().readline())' > /tmp/ipc.py"
)

with subtest("unplug_and_replug"):
    machine.send_key("meta_l-down")
    foot("336699", "sleep 1000")
    machine.send_key("meta_l-up")
    foot("993311", "sleep 1000")
    assert colors() == COLORS, colors()
    opened = machine.succeed("journalctl -t zeppelin -o cat | grep -c 'Virtual-2: 1024x768'")
    plug(2, False)
    assert set(ipc('"Outputs"')["Outputs"]) == {"Virtual-2"}
    assert len(ipc('"Windows"')["Windows"]) == 2
    assert colors() == {"Virtual-2": "336699"}, colors()
    plug(2, True)
    assert colors() == COLORS, colors()
    # an unchanged screen was not reopened.
    again = machine.succeed("journalctl -t zeppelin -o cat | grep -c 'Virtual-2: 1024x768'")
    assert opened == again, (opened, again)

with subtest("last_output_gone_and_back"):
    plug(2, False)
    plug(1, False)
    assert ipc('"Outputs"')["Outputs"] == {}
    assert len(ipc('"Windows"')["Windows"]) == 2
    plug(1, True)
    plug(2, True)
    assert colors() == COLORS, colors()

# while columns swap, no client draws: the animation is driven by us.
with subtest("animation_runs_without_clients"):
    machine.send_key("meta_l-down")
    foot("118822", "sleep 1000")
    assert ipc('{"Action":{"MoveColumnLeft":{}}}') == "Handled"
    machine.sleep(2)
    assert colors()["Virtual-2"] == "118822", colors()
    ipc('{"Action":{"CloseWindow":{"id":null}}}')
    machine.sleep(2)
    assert colors() == COLORS, colors()

with subtest("map_and_trail_on_an_idle_desktop"):

    def count(shot, color):
        w, h, data = shot
        want = bytes.fromhex(color)
        return sum(data[(y * w + x) * 3 :][:3] == want for y in range(0, h, 4) for x in range(0, w, 4))

    here = next(k for k, v in ipc('"Outputs"')["Outputs"].items() if ipc('"FocusedOutput"')["FocusedOutput"]["name"] == k)
    there = ({"Virtual-2", "Virtual-3"} - {here}).pop()
    assert ipc('{"Action":{"ToggleOverview":{}}}') == "Handled"
    machine.sleep(3)
    assert ipc('"OverviewState"')["OverviewState"]["is_open"]
    shots = grab()
    seen = {c: count(shots[here], c) for c in COLORS.values()}
    assert min(seen.values()) > 100, seen
    assert pixel(shots[there], 90, shots[there][1] - 70) == COLORS[there]
    ticks = "awk '{print $14+$15}' /proc/$(pidof zeppelin)/stat"
    before = int(machine.succeed(ticks))
    machine.sleep(5)
    used = int(machine.succeed(ticks)) - before
    print(f"map: {used} ticks in 5 s")
    machine.send_key("esc")
    machine.sleep(3)
    assert not ipc('"OverviewState"')["OverviewState"]["is_open"]
    assert colors() == COLORS, colors()
    assert used <= 25, used
    first = ipc('"FocusedWindow"')["FocusedWindow"]["id"]
    # qemu waits this long after each press and release: tab 1.5, alt's release 4.5 s.
    machine.send_monitor_command("sendkey alt-tab 1500")
    machine.sleep(1)
    assert not ipc('"OverviewState"')["OverviewState"]["is_open"], "yalniz Alt izi acmaz"
    machine.sleep(1.5)
    assert ipc('"OverviewState"')["OverviewState"]["is_open"]
    machine.sleep(4)
    assert not ipc('"OverviewState"')["OverviewState"]["is_open"]
    second = ipc('"FocusedWindow"')["FocusedWindow"]["id"]
    assert first != second
    machine.send_key("alt-tab")
    machine.sleep(2)
    assert ipc('"FocusedWindow"')["FocusedWindow"]["id"] == first
    assert colors() == COLORS, colors()

with subtest("cursor_plane_and_drawn_cursor"):

    def cursor():
        """Imlec katmaninin yeri; katman kapaliysa None."""
        out = machine.succeed("mkdir -p /tmp/grab; zp-grab /run/zp-card /tmp/grab")
        found = re.search(r"^Virtual-2 cursor (-?\d+) (-?\d+) (\d+)$", out, re.M)
        return found and tuple(map(int, found.groups()))

    # the mouse given to the kernel; reads commands from the pipe.
    machine.succeed("modprobe uinput; mkfifo /tmp/mouse")
    machine.succeed(
        "cat > /tmp/mouse.py <<'END'\n"
        "import fcntl, struct, time\n"
        "f = open('/dev/uinput', 'wb', buffering=0)\n"
        "for request, value in [(0x40045564, 1), (0x40045564, 2), (0x40045565, 0x110), (0x40045566, 0), (0x40045566, 1)]:\n"
        "    fcntl.ioctl(f, request, value)\n"
        "f.write(struct.pack('80sHHHHi', b'zp mouse', 3, 1, 1, 1, 0) + bytes(4 * 64 * 4))\n"
        "fcntl.ioctl(f, 0x5501)\n"
        "event = lambda t, c, v: f.write(struct.pack('qqHHi', 0, 0, t, c, v))\n"
        "while True:\n"
        "    for line in open('/tmp/mouse'):\n"
        "        dx, dy, n = map(int, line.split())\n"
        "        for _ in range(n):\n"
        "            event(2, 0, dx); event(2, 1, dy); event(0, 0, 0)\n"
        "            time.sleep(0.01)\n"
        "END"
    )
    machine.succeed("python3 /tmp/mouse.py >/tmp/mouse.log 2>&1 &")
    machine.sleep(3)

    def push(dx, dy, n=1):
        machine.succeed(f"echo {dx} {dy} {n} > /tmp/mouse")
        machine.sleep(1 + n * 0.01)

    push(-100, 100, 40)  # alttaki ekranin sol alt kosesi
    at = cursor()
    assert at and at[2] == 64 and at[0] < 5 and at[1] > 740, at
    before = grab()["Virtual-2"]
    push(100, -100)
    now = cursor()
    assert now[0] > at[0] + 20 and now[1] < at[1] - 20, (at, now)
    moved = grab()["Virtual-2"]
    assert before[2] != moved[2], "imlec resimde"
    # moving to the upper screen takes the layer out; it is drawn to the frame there.
    empty = grab()["Virtual-3"]
    push(0, -100, 12)
    assert cursor()[:2] == (-64, -64), cursor()
    assert grab()["Virtual-3"][2] != empty[2], "obur ekranda cizilmedi"
    push(0, 100, 12)
    assert cursor()[1] > 0 and grab()["Virtual-3"][2] == empty[2], "obur ekranda izi kaldi"
    # comes back when the terminal changes and the light turns off and on.
    machine.send_key("ctrl-alt-f2")
    vt(2)
    machine.sleep(1)
    machine.send_key("ctrl-alt-f7")
    vt(7)
    machine.sleep(2)
    assert cursor(), "terminalden donunce imlec yok"
    ipc('{"Action":{"PowerOffMonitors":{}}}')
    machine.sleep(1)
    push(10, 0)
    machine.sleep(1)
    push(10, 0)
    assert cursor() and colors() == COLORS, (cursor(), colors())
    assert "no hardware cursor" not in journal(), journal()

with subtest("output_off_and_on"):
    out = ipc('{"Output":{"output":"Virtual-3","action":"Off"}}')
    assert out == {"OutputConfigChanged": "Applied"}, out
    machine.sleep(2)
    assert colors() == {"Virtual-2": "336699"}, colors()
    ipc('{"Output":{"output":"Virtual-3","action":"On"}}')
    machine.sleep(2)
    assert colors() == COLORS, colors()

with subtest("resolution_changes_and_comes_back"):
    def mode(what):
        out = ipc('{"Output":{"output":"Virtual-2","action":{"Mode":{"mode":%s}}}}' % what)
        assert out == {"OutputConfigChanged": "Applied"}, out
        machine.sleep(3)

    mode('{"Specific":{"width":800,"height":600,"refresh":null}}')
    shots = grab()
    assert shots["Virtual-2"][:2] == (800, 600), {k: v[:2] for k, v in shots.items()}
    assert colors() == COLORS, colors()
    mode('"Automatic"')
    assert grab()["Virtual-2"][:2] == (1024, 768)
    assert colors() == COLORS, colors()

with subtest("power_off_and_wake"):
    ipc('{"Action":{"PowerOffMonitors":{}}}')
    machine.sleep(1)
    assert lit() == set(), lit()
    machine.send_key("a")
    machine.sleep(1)
    assert colors() == COLORS, colors()

# a real sleep can't be tested here: virtio-fs refuses to suspend. the timer that reports the wake
# also wakes on a clock jump; then it must not return idle.
with subtest("clock_jump_is_harmless"):
    pid = machine.succeed("pidof zeppelin").strip()
    ticks = f"awk '{{print $14+$15}}' /proc/{pid}/stat"
    machine.succeed("date -s '+1 hour'")
    machine.sleep(1)
    before = int(machine.succeed(ticks))
    machine.sleep(4)
    used = int(machine.succeed(ticks)) - before
    assert used <= 10, used
    assert colors() == COLORS, colors()
    reader("woken")
    for k in ["o", "k", "ret"]:
        machine.send_key(k)
    assert typed("woken") == "ok", typed("woken")

def whites():
    out = machine.succeed("mkdir -p /tmp/grab; zp-grab /run/zp-card /tmp/grab")
    return {n: tuple(map(int, v.split())) for n, v in re.findall(r"^(\S+) white (.+)$", out, re.M)}


with subtest("gamma_reaches_the_display_and_comes_back"):
    assert whites() == {}, whites()
    machine.succeed(user("setsid gammastep -m wayland -P -O 3000 >/tmp/gamma 2>&1 &"))
    machine.sleep(3)  # the desktop stands still: the table must not wait for a new frame
    now = whites()
    assert len(now) == 2 and all(r > 60000 and b < 40000 for r, _, b in now.values()), (now, machine.succeed("cat /tmp/gamma"))
    machine.send_key("ctrl-alt-f2")
    machine.sleep(2)
    machine.send_key("ctrl-alt-f7")
    machine.sleep(3)
    assert whites() == now, whites()
    machine.succeed("pkill -KILL gammastep")
    machine.sleep(2)
    assert whites() == {}, whites()

with subtest("debug_panel_updates_on_an_idle_desktop"):
    machine.send_key("meta_l-f12")
    machine.sleep(2)
    # panel on screen: the text in the top right is light-colored against the background.
    shots = grab()
    lit = lambda s: sum(s[2][(y * s[0] + x) * 3 + 1] > 150 for y in range(20, 120) for x in range(s[0] - 560, s[0] - 20))
    assert max(map(lit, shots.values())) > 300, {k: lit(v) for k, v in shots.items()}
    machine.send_key("meta_l-f12")
    machine.sleep(2)
    assert max(map(lit, grab().values())) < 300

with subtest("brightness_dims_one_output"):
    way = "su alice -c 'XDG_RUNTIME_DIR=/run/user/1000 zeppelin %s'"
    print(machine.succeed(way % "brightness"))
    bus = re.search(r"i2c-(\d+)\n +DRM_connector: +Virtual-3", machine.succeed(way % "ddcutil detect")).group(1)
    machine.succeed(way % f"ddcutil --bus {bus} --noverify setvcp 10 50")
    machine.sleep(2)
    now = whites()
    assert list(now) == ["Virtual-3"] and 47000 < now["Virtual-3"][0] < 49000, now
    assert "current value =    50" in machine.succeed(way % f"ddcutil --bus {bus} getvcp 10")
    machine.succeed(way % "brightness Virtual-3 +50")
    machine.sleep(2)
    assert whites() == {}, whites()

with subtest("driver_is_changed_under_the_windows"):
    way = "su alice -c 'XDG_RUNTIME_DIR=/run/user/1000 zeppelin %s 2>&1'"
    pid = machine.succeed("pidof zeppelin").strip()
    windows = ipc('"Windows"')["Windows"]
    before = colors()
    print(machine.succeed(way % "driver"))
    machine.sleep(3)
    assert colors() == before, (before, colors())
    icd = machine.succeed("ls /run/opengl-driver/share/vulkan/icd.d/lvp_icd*.json").strip()
    said = machine.succeed(way % f"driver {icd}")
    assert "switched to llvmpipe" in said, said
    machine.sleep(3)
    assert colors() == before, (before, colors())
    # a broken file never touches the session.
    code, said = machine.execute(way % "driver /etc/hostname")
    assert code != 0 and "not accepted" in said, said
    assert machine.succeed("pidof zeppelin").strip() == pid
    assert [w["id"] for w in ipc('"Windows"')["Windows"]] == [w["id"] for w in windows]
    reader("swapped")
    for k in ["o", "k", "ret"]:
        machine.send_key(k)
    assert typed("swapped") == "ok", typed("swapped")
    machine.send_key("meta_l-q")
    machine.sleep(1)
    print(journal())

with subtest("both_outputs_run_together_under_load"):
    # software drawing is slow, so the gpu always counts as busy: frames are drawn first and together.
    before = colors()
    busy = "setsid foot sh -c \"while :; do date; done\" >/dev/null 2>&1 &"
    machine.send_key("meta_l-down")
    machine.succeed(user(busy))
    machine.sleep(2)
    machine.send_key("meta_l-up")
    machine.succeed(user(busy))
    machine.sleep(8)
    machine.succeed("pidof zeppelin")
    machine.succeed("pkill -f 'while :; do [d]ate'")
    machine.sleep(3)
    assert colors() == before, (before, colors())
    assert "a flip got lost" not in journal(), journal()
