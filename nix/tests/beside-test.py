import re
import time

VKMS = "/sys/kernel/config/vkms/zp/connectors"
MINUTES = "30"
ACTIVE = "cat /sys/class/tty/tty0/active"


LIMITS = ""


def start(*args, wait=True):
    machine.succeed(
        f"systemd-run {LIMITS}"
        "--unit=zp --collect -p User=alice -p PAMName=login -p TTYPath=/dev/tty8 "
        "-p TTYReset=yes -p TTYVHangup=yes -p StandardInput=tty-fail "
        "-p StandardOutput=append:/tmp/zp.log -p StandardError=append:/tmp/zp.log "
        '-p ExecStartPre="+/run/current-system/sw/bin/chvt 8" '
        '-p ExecStopPost="+/run/current-system/sw/bin/chvt 1" '
        "-E PATH=/run/current-system/sw/bin -- "
        "/run/current-system/sw/bin/zeppelin --backend tty --card /run/zp-card --config /etc/zeppelin.kdl "
        + (" ".join(args) or "--gpu llvmpipe")
    )
    if wait:
        machine.wait_for_file("/run/user/1000/zeppelin-1", timeout=30)
        machine.sleep(6)


def output():
    return machine.execute("tail -20 /tmp/zp.log")[1]


def shown():
    out = machine.succeed("rm -rf /tmp/grab; mkdir -p /tmp/grab; zp-grab /run/zp-card /tmp/grab")
    found = {}
    for name, w, h in re.findall(r"^(\S+) (\d+)x(\d+)$", out, re.M):
        machine.copy_from_machine(f"/tmp/grab/{name}.ppm", "")
        data = (machine.out_dir / f"{name}.ppm").read_bytes()[-int(w) * int(h) * 3 :]
        at = ((int(h) - 70) * int(w) + int(w) - 90) * 3
        found[name] = data[at : at + 3].hex()
    return found


machine.wait_for_unit("multi-user.target")
machine.wait_for_unit("screens.service")
machine.succeed("chvt 1")

with subtest("runs_beside_kmscon"):
    start()
    try:
        assert "tty8" in machine.succeed(ACTIVE), machine.succeed(ACTIVE)
        assert "336699" in shown().values(), shown()
        for _ in range(3):
            machine.send_key("ctrl-alt-f1")
            machine.wait_until_succeeds(f"{ACTIVE} | grep -qx tty1", timeout=10)
            machine.sleep(2)
            machine.send_key("ctrl-alt-f8")
            machine.wait_until_succeeds(f"{ACTIVE} | grep -qx tty8", timeout=10)
            machine.sleep(2)
            assert "336699" in shown().values(), shown()
    except Exception:
        print(output())
        raise

with subtest("exit_returns_to_the_first_terminal"):
    machine.send_key("ctrl-alt-backspace")
    machine.wait_until_fails("pidof zeppelin", timeout=10)
    machine.wait_until_succeeds(f"{ACTIVE} | grep -qx tty1", timeout=10)

with subtest("a_frozen_zeppelin_is_closed_by_the_time_limit"):
    machine.succeed("rm -f /tmp/zp.log")
    LIMITS = "-p RuntimeMaxSec=25 -p TimeoutStopSec=4 "
    start()
    machine.succeed("pkill -STOP -x zeppelin")
    machine.wait_until_fails("systemctl is-active zp", timeout=50)
    machine.wait_until_succeeds(f"{ACTIVE} | grep -qx tty1", timeout=10)
    LIMITS = ""

with subtest("gpu_error_at_start_is_clear_and_harmless"):
    machine.succeed("rm -f /tmp/zp.log")
    start("--gpu hasvk", wait=False)  # this machine has none
    machine.wait_until_fails("systemctl is-active zp", timeout=20)
    print(output())
    assert "driver not found" in output(), output()
    machine.wait_until_succeeds(f"{ACTIVE} | grep -qx tty1", timeout=10)
    machine.succeed("rm -f /tmp/zp.log")
    machine.succeed("mv /run/zp-card /run/zp-card.x")
    start(wait=False)
    machine.wait_until_fails("systemctl is-active zp", timeout=20)
    assert "/run/zp-card: No such file" in output(), output()
    machine.succeed("mv /run/zp-card.x /run/zp-card")

with subtest("gpu_loss_keeps_the_picture"):
    machine.succeed("rm -f /tmp/zp.log")
    start("--gpu llvmpipe --fault-lose 150")
    # a stopped desktop draws no frames. the first loss stops it: three losses in a row end the session on purpose.
    machine.succeed(
        "su alice -c 'XDG_RUNTIME_DIR=/run/user/1000 WAYLAND_DISPLAY=zeppelin-1 "
        "setsid foot sh -c \"while :; do date; done\" >/dev/null 2>&1 &'"
    )
    machine.wait_until_succeeds("grep -q 'GPU device lost' /tmp/zp.log", timeout=30)
    machine.succeed("pkill -f 'while :; do [d]ate'")
    machine.sleep(3)
    assert "GPU device lost" in output(), output()
    assert "336699" in shown().values(), (shown(), output())
    machine.succeed("systemctl stop zp")
    machine.wait_until_fails("pidof zeppelin", timeout=15)

with subtest("starts_without_any_output"):
    machine.succeed("rm -f /tmp/zp.log")  # onceki adimin bilerek kaybettigi GPU sayilmasin
    for i in (1, 2):
        machine.succeed(f"echo 2 > {VKMS}/k{i}/status")
    start()
    machine.succeed("pidof zeppelin")
    assert shown() == {}, shown()
    for i in (1, 2):
        machine.succeed(f"echo 1 > {VKMS}/k{i}/status")
    machine.sleep(4)
    # foot refuses to open without a screen itself; it must open now.
    machine.succeed(
        "su alice -c 'XDG_RUNTIME_DIR=/run/user/1000 WAYLAND_DISPLAY=zeppelin-1 "
        "setsid foot -o colors-dark.background=336699 sleep 9999 >/tmp/foot 2>&1 &'"
    )
    machine.sleep(4)
    now = shown()
    assert len(now) == 2 and "336699" in now.values(), (now, output())

with subtest("half_an_hour_of_work"):
    pid = machine.succeed("pidof zeppelin").strip()
    way = "XDG_RUNTIME_DIR=/run/user/1000 WAYLAND_DISPLAY=zeppelin-1"
    rss = lambda: int(machine.succeed(f"awk '/VmRSS/{{print $2}}' /proc/{pid}/status"))
    fds = lambda: int(machine.succeed(f"ls /proc/{pid}/fd | wc -l"))
    begin, first = time.time(), None
    rounds = 0
    while time.time() - begin < float(MINUTES) * 60:
        # open and close windows, switch terminal, pull and plug the cable.
        machine.execute(f"su alice -c '{way} timeout 6 foot sh -c \"while :; do date; done\"'", timeout=20)
        if rounds % 5 == 1:
            machine.succeed("chvt 1; sleep 1; chvt 8")
        if rounds % 7 == 2:
            machine.succeed(f"echo 2 > {VKMS}/k2/status; sleep 1; echo 1 > {VKMS}/k2/status")
        rounds += 1
        if rounds == 20:
            first = (rss(), fds())
    machine.sleep(3)
    last = (rss(), fds())
    print("rounds", rounds, "first", first, "last", last)
    assert machine.succeed("pidof zeppelin").strip() == pid
    assert first is None or last[0] < first[0] * 1.3 + 20000 and last[1] <= first[1] + 5, (first, last)
    assert "336699" in shown().values(), shown()
    assert "lost" not in output(), output()
