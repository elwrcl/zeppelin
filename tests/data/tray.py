"""fake tray icon: tray.py NAME. it also has a submenu.

writes the number of the chosen item to $ZP_ROOM/tray."""
import asyncio, os, sys
from dbus_next import Variant as V, PropertyAccess
from dbus_next.aio import MessageBus
from dbus_next.service import ServiceInterface, method, dbus_property, signal

RO = PropertyAccess.READ


class Item(ServiceInterface):
    def __init__(self, name):
        super().__init__("org.kde.StatusNotifierItem")
        self.label = name

    @dbus_property(RO)
    def Id(self) -> "s": return self.label
    @dbus_property(RO)
    def Title(self) -> "s": return self.label
    @dbus_property(RO)
    def Category(self) -> "s": return "ApplicationStatus"
    @dbus_property(RO)
    def Status(self) -> "s": return "Active"
    @dbus_property(RO)
    def IconName(self) -> "s": return ""
    @dbus_property(RO)
    def IconPixmap(self) -> "a(iiay)": return [[22, 22, b"\xff\xff\x40\x40" * 484]]
    @dbus_property(RO)
    def Menu(self) -> "o": return "/Menu"
    @dbus_property(RO)
    def ItemIsMenu(self) -> "b": return False
    @method()
    def Activate(self, x: "i", y: "i"): pass


ITEMS = {0: ("", [1, 2, 3]), 1: ("Birinci", []), 2: ("Alt", [4]), 3: ("Quit", []), 4: ("Icteki", [])}


def props(i):
    label, kids = ITEMS[i]
    p = {"label": V("s", label), "enabled": V("b", True), "visible": V("b", True)}
    if kids:
        p["children-display"] = V("s", "submenu")
    return p


def tree(i, depth):
    kids = [] if depth == 0 else [V("(ia{sv}av)", tree(k, depth - 1)) for k in ITEMS[i][1]]
    return [i, props(i), kids]


class Menu(ServiceInterface):
    def __init__(self):
        super().__init__("com.canonical.dbusmenu")

    @dbus_property(RO)
    def Version(self) -> "u": return 3
    @dbus_property(RO)
    def Status(self) -> "s": return "normal"
    @method()
    def GetLayout(self, parent: "i", depth: "i", names: "as") -> "u(ia{sv}av)":
        return [1, tree(parent, depth)]
    @method()
    def GetGroupProperties(self, ids: "ai", names: "as") -> "a(ia{sv})":
        return [[i, props(i)] for i in (ids or ITEMS)]
    @method()
    def AboutToShow(self, i: "i") -> "b": return False
    @method()
    def Event(self, i: "i", kind: "s", data: "v", time: "u"):
        with open(os.environ["ZP_ROOM"] + "/tray", "a") as f:
            f.write(f"{kind} {i}\n")


async def main():
    bus = await MessageBus().connect()
    bus.export("/StatusNotifierItem", Item(sys.argv[1]))
    bus.export("/Menu", Menu())
    at = "org.kde.StatusNotifierWatcher", "/StatusNotifierWatcher"
    watcher = bus.get_proxy_object(*at, await bus.introspect(*at)).get_interface(at[0])
    await watcher.call_register_status_notifier_item(bus.unique_name)
    await bus.wait_for_disconnect()


asyncio.run(main())
