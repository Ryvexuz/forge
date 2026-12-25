#!/usr/bin/env python3
"""Reads and uses the `windows` example the way a Linux screen reader does.

    python3 tests/screen_reader.py <path to the windows example>

Needs dbus-run-session, at-spi2-core and Python's gi with Atspi 2.0. It runs on
its own message bus and its own runtime folder, so the desktop's screen reader
settings are not touched, and on SDL's driver without a screen.
"""
import os
import subprocess
import sys
import tempfile
import time

LIMIT = 20.0


def outside(program):
    with tempfile.TemporaryDirectory(prefix="studio-ui-at-spi-") as runtime:
        os.chmod(runtime, 0o700)
        env = {k: v for k, v in os.environ.items()
               if k not in ("DISPLAY", "WAYLAND_DISPLAY", "DBUS_SESSION_BUS_ADDRESS",
                            "AT_SPI_BUS_ADDRESS", "NO_AT_BRIDGE")}
        env.update(XDG_RUNTIME_DIR=runtime, SDL_VIDEO_DRIVER="dummy",
                   GSETTINGS_BACKEND="memory")
        return subprocess.call(
            ["dbus-run-session", "--", sys.executable, __file__, "--inside", program],
            env=env, timeout=90)


def wait_for(what, look):
    end = time.monotonic() + LIMIT
    while time.monotonic() < end:
        found = look()
        if found:
            return found
        time.sleep(0.1)
    raise SystemExit(f"FAIL: waited {LIMIT:.0f} s for {what}")


def inside(program):
    import gi
    gi.require_version("Atspi", "2.0")
    from gi.repository import Atspi, Gio, GLib

    bus = Gio.bus_get_sync(Gio.BusType.SESSION)
    bus.call_sync("org.a11y.Bus", "/org/a11y/bus", "org.freedesktop.DBus.Properties", "Set",
                  GLib.Variant("(ssv)", ("org.a11y.Status", "IsEnabled",
                                         GLib.Variant("b", True))),
                  None, Gio.DBusCallFlags.NONE, 5000)
    app = subprocess.Popen([program, "60"])
    try:
        Atspi.init()

        def children(node):
            node.clear_cache()
            return [c for c in (node.get_child_at_index(i)
                                for i in range(node.get_child_count())) if c]

        def nodes():
            out, todo = [], children(Atspi.get_desktop(0))
            while todo:
                node = todo.pop(0)
                try:
                    out.append((node.get_role_name(), node.get_name(), node))
                    todo = children(node) + todo
                except GLib.Error:
                    pass  # It went away between two questions.
            return out

        def find(role, name):
            return next((n for r, m, n in nodes() if r == role and m == name), None)

        def press(role, name):
            node = wait_for(f"{role} {name!r}", lambda: find(role, name))
            action = node.get_action_iface()
            assert action and action.get_n_actions() > 0, f"{name} cannot be pressed"
            assert action.do_action(0), f"pressing {name} failed"

        wait_for("the window", lambda: find("frame", "Studio windows"))
        wait_for("the button", lambda: find("button", "Press") or find("push button", "Press"))
        for role, name, _ in nodes():
            print(f"  {role}: {name}")
        button = "button" if find("button", "Press") else "push button"

        press(button, "Press")
        wait_for("the count", lambda: any("Pressed 1 times" in m for _, m, _ in nodes()))
        print("ok: a button can be pressed")

        box = find("check box", "Switched on")
        assert box.get_state_set().contains(Atspi.StateType.CHECKED), "the box is ticked"
        press("check box", "Switched on")
        wait_for("the box to be clear", lambda: not (
            find("check box", "Switched on").get_state_set()
            .contains(Atspi.StateType.CHECKED)))
        print("ok: a check box tells its state and can be changed")

        field = find("entry", "Name") or find("text", "Name")
        assert field, "the text field is there"
        text = field.get_text_iface()
        got = Atspi.Text.get_text(text, 0, Atspi.Text.get_character_count(text))
        assert got == "Lamp", f"the text is {got!r}"
        print("ok: a text field tells its text")

        press("toggle button", "Details")
        wait_for("the second window", lambda: find("frame", "Details"))
        print("ok: a second window appears")
        press("toggle button", "Details")
        wait_for("the second window to go", lambda: not find("frame", "Details"))
        print("ok: and goes away")
    finally:
        app.terminate()
        app.wait()
    return 0


if __name__ == "__main__":
    if sys.argv[1:2] == ["--inside"]:
        sys.exit(inside(sys.argv[2]))
    if len(sys.argv) != 2:
        sys.exit(__doc__)
    sys.exit(outside(os.path.abspath(sys.argv[1])))
