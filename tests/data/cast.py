"""asks the portal for screen sharing; writes the incoming frames to $ZP_ROOM/kareler.rgb.

writes the steps to $ZP_ROOM/cast. usage: cast.py FRAME_COUNT"""
import asyncio, os, sys
from dbus_next import Variant as V, MessageType
from dbus_next.aio import MessageBus

# some names in the portal's own definition are rejected by dbus-next.
XML = """<node><interface name="org.freedesktop.portal.ScreenCast">
<method name="CreateSession"><arg type="a{sv}" direction="in"/><arg type="o" direction="out"/></method>
<method name="SelectSources"><arg type="o" direction="in"/><arg type="a{sv}" direction="in"/>
<arg type="o" direction="out"/></method>
<method name="Start"><arg type="o" direction="in"/><arg type="s" direction="in"/>
<arg type="a{sv}" direction="in"/><arg type="o" direction="out"/></method>
<method name="OpenPipeWireRemote"><arg type="o" direction="in"/><arg type="a{sv}" direction="in"/>
<arg type="h" direction="out"/></method>
</interface></node>"""
ROOM = os.environ["ZP_ROOM"]
AT = "org.freedesktop.portal.Desktop", "/org/freedesktop/portal/desktop"


def note(*words):
    with open(ROOM + "/cast", "a") as f:
        print(*words, file=f, flush=True)


async def main():
    bus = await MessageBus(negotiate_unix_fd=True).connect()
    waiting = {}

    def on_message(m):
        if m.message_type == MessageType.SIGNAL and m.member == "Response" and m.path in waiting:
            waiting[m.path].set_result(m.body)

    bus.add_message_handler(on_message)
    dbus = bus.get_proxy_object("org.freedesktop.DBus", "/org/freedesktop/DBus",
                                await bus.introspect("org.freedesktop.DBus", "/org/freedesktop/DBus"))
    await dbus.get_interface("org.freedesktop.DBus").call_add_match(
        "type='signal',interface='org.freedesktop.portal.Request'")
    cast = bus.get_proxy_object(*AT, XML)
    cast = cast.get_interface("org.freedesktop.portal.ScreenCast")
    me = bus.unique_name[1:].replace(".", "_")
    n = 0

    async def ask(call, *args, **options):
        nonlocal n
        n += 1
        path = f"/org/freedesktop/portal/desktop/request/{me}/t{n}"
        waiting[path] = asyncio.get_running_loop().create_future()
        await call(*args, {"handle_token": V("s", f"t{n}"), **options})
        code, results = await waiting[path]
        return code, {k: v.value for k, v in results.items()}

    code, r = await ask(cast.call_create_session, session_handle_token=V("s", "oturum"))
    session = r["session_handle"]
    note("oturum", code)
    code, _ = await ask(cast.call_select_sources, session, types=V("u", 3), cursor_mode=V("u", 2))
    note("kaynak", code)
    if code:
        return
    code, r = await ask(cast.call_start, session, "")
    note("basla", code)
    node = r["streams"][0][0]
    note("dugum", node)
    fd = await cast.call_open_pipe_wire_remote(session, {})
    note("gst", await receive(fd, node))


async def receive(fd, node):
    line = [
        "gst-launch-1.0", "-v", "pipewiresrc", f"fd={fd}", f"path={node}", f"num-buffers={sys.argv[1]}",
        # the stream's clock advances only as frames arrive; a receiver watching it stalls.
        "do-timestamp=true", "provide-clock=false", "use-bufferpool=false", "!", "videoconvert", "!", "video/x-raw,format=RGB", "!",
        "filesink", "sync=false", "async=false", f"location={ROOM}/kareler.rgb",
    ]
    env = {**os.environ, "GST_PLUGIN_SYSTEM_PATH_1_0": os.environ["ZP_GST_PLUGINS"]}
    with open(ROOM + "/gst", "a") as log:
        gst = await asyncio.create_subprocess_exec(*line, env=env, pass_fds=[fd], stdout=log, stderr=log)
        return await gst.wait()

asyncio.run(main())
