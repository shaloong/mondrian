"""System WebKitGTK offscreen worker. Run by the editor with Python isolated mode."""
import json
import os
import struct
import sys
import gi

gi.require_foreign("cairo")
gi.require_version("Gdk", "3.0")
gi.require_version("Gtk", "3.0")
gi.require_version("WebKit2", "4.1")
from gi.repository import Gdk, GLib, Gtk, WebKit2

# WebKit's public memory-pressure settings apply to its sandboxed Web and
# networking processes. Their periodic kill thresholds are soft limits;
# reserve headroom for raster snapshots and avoid pressure on ordinary panels.
pressure = WebKit2.MemoryPressureSettings.new()
pressure.set_memory_limit(768)
pressure.set_poll_interval(1.0)
pressure.set_kill_threshold(1.0)
WebKit2.WebsiteDataManager.set_memory_pressure_settings(pressure)
context = WebKit2.WebContext(
    website_data_manager=WebKit2.WebsiteDataManager.new_ephemeral(),
    memory_pressure_settings=pressure)
context.set_cache_model(WebKit2.CacheModel.DOCUMENT_VIEWER)
context.set_sandbox_enabled(True)
if not context.get_sandbox_enabled() or not context.is_ephemeral():
    raise RuntimeError("WebKit sandbox unavailable")
window = Gtk.OffscreenWindow()
view = WebKit2.WebView.new_with_context(context)
view.get_settings().set_hardware_acceleration_policy(WebKit2.HardwareAccelerationPolicy.NEVER)
window.add(view)
phase = "waiting"
initial_bridge = None
initial_guest = None
bridge_world = "mondrian.host"
# A registered user-script world has document lifetime. Evaluating code in
# an otherwise unregistered named world can create transient globals.
view.get_user_content_manager().add_script(WebKit2.UserScript.new_for_world(
    "void 0", WebKit2.UserContentInjectedFrames.TOP_FRAME,
    WebKit2.UserScriptInjectionTime.START, bridge_world, None, None))


def deny(_view, request):
    request.deny()
    return True


def navigation(_view, decision, kind):
    global phase
    if kind == WebKit2.PolicyDecisionType.RESPONSE:
        return False
    if (kind == WebKit2.PolicyDecisionType.NAVIGATION_ACTION and phase == "loading"
            and decision.get_navigation_action().get_request().get_uri() == "about:blank"):
        phase = "active"
        decision.use()
    else:
        decision.ignore()
    return True


# A dead page cannot service a click or repaint. Let the host retire the
# complete session even when the GTK wrapper itself is still responsive.
view.connect("web-process-terminated", lambda _view, _reason: Gtk.main_quit())
view.connect("permission-request", deny)
view.connect("decide-policy", navigation)


def reply(data, layout=b""):
    sys.stdout.buffer.write(b"MWP3" + struct.pack("<II", len(data), len(layout)))
    sys.stdout.buffer.write(layout)
    sys.stdout.buffer.write(data)
    sys.stdout.buffer.flush()
    GLib.io_add_watch(sys.stdin, GLib.IO_IN | GLib.IO_HUP, read_request)


def captured(page, result, layout):
    try:
        surface = page.get_snapshot_finish(result)
    except GLib.Error:
        Gtk.main_quit()
        return
    w, h = extent
    if (surface.get_width(), surface.get_height()) != (w, h):
        Gtk.main_quit()
        return
    pixbuf = Gdk.pixbuf_get_from_surface(surface, 0, 0, w, h)
    if not pixbuf.get_has_alpha():
        pixbuf = pixbuf.add_alpha(False, 0, 0, 0)
    if pixbuf.get_rowstride() != w * 4:
        Gtk.main_quit()
        return
    reply(pixbuf.get_pixels(), layout)


def snapshot(page, result, _):
    # Read the page after layout, not the last GTK window composite. A
    # compositor frame can lag behind a command's new enabled state.
    layout = evaluated(page, result)
    if layout is not None:
        page.get_snapshot(WebKit2.SnapshotRegion.VISIBLE, WebKit2.SnapshotOptions.NONE,
                          None, captured, layout)


def evaluated(page, result):
    try:
        return page.evaluate_javascript_finish(result).to_string().encode("utf-8")
    except GLib.Error:
        # A GObject callback exception otherwise leaves the process alive
        # with no reply, retaining the slot until the host deadline.
        Gtk.main_quit()
        return None


def clicked(page, result, _):
    command = evaluated(page, result)
    if command is not None:
        reply(command)


def probed(page, result, force):
    try:
        dirty = page.evaluate_javascript_finish(result).to_boolean()
    except GLib.Error:
        Gtk.main_quit()
        return
    if force or dirty:
        present(page, "")
    else:
        reply(b"")


def read_request(_fd, _condition):
    global extent, phase, initial_bridge, initial_guest
    line = sys.stdin.buffer.readline()
    if not line:
        Gtk.main_quit()
        return False
    command = json.loads(line)
    if (("document" in command) != (phase == "waiting")
            or ("bridge" in command) != (phase == "waiting")
            or ("guest" in command and (phase != "waiting" or not isinstance(command["guest"], str)))):
        Gtk.main_quit()
        return False
    if "probe" in command:
        view.evaluate_javascript("window.takeDirty()", -1, bridge_world, None, None, probed, command["probe"])
    elif "size" in command:
        extent = command["size"]
        view.set_size_request(*extent)
        window.set_default_size(*extent)
        window.resize(*extent)
        window.show_all()
        window.check_resize()
        if "document" in command:
            initial_bridge = command["bridge"]
            initial_guest = command.get("guest")
            phase = "loading"
            view.load_html(command["document"], None)
        else:
            present(view, "window.refresh(" + json.dumps(command["update"]) + ");")
    else:
        if "guest_input" in command:
            script = "window.guestInput(" + json.dumps(command["guest_input"]) + ")"
        else:
            script = "window.activate(" + json.dumps(command["click"]) + ")"
        view.evaluate_javascript(script, -1, bridge_world, None, None, clicked, None)
    return False


def present(page, update):
    script = update + "JSON.stringify(window.panelButtons())"
    page.evaluate_javascript(script, -1, bridge_world, None, None, snapshot, None)


def guest_ready(page, result, _):
    if evaluated(page, result) is not None:
        present(page, "")


def bridge_ready(page, result, guest):
    if evaluated(page, result) is not None:
        page.evaluate_javascript(guest + "\n;void 0", -1, None, None, None, guest_ready, None)


def loaded(page, event):
    global phase, initial_bridge, initial_guest
    if event == WebKit2.LoadEvent.FINISHED:
        if initial_bridge is None:
            Gtk.main_quit()
            return
        phase = "active"
        bridge, initial_bridge = initial_bridge, None
        guest, initial_guest = initial_guest, None
        if guest is None:
            present(page, bridge + ";")
        else:
            page.evaluate_javascript(bridge + "\n;void 0", -1, bridge_world, None, None, bridge_ready, guest)


def install_filter(store, result, _):
    # No document is read until WebKit has compiled and attached the policy.
    try:
        rules = store.save_finish(result)
        view.get_user_content_manager().add_filter(rules)
    except Exception:
        Gtk.main_quit()
        return
    sys.stdout.buffer.write(b"MXP2\x06web-ui")
    sys.stdout.buffer.flush()
    GLib.io_add_watch(sys.stdin, GLib.IO_IN | GLib.IO_HUP, read_request)


view.connect("load-changed", loaded)
# The supervisor owns this fresh profile until the process has exited.
filters = WebKit2.UserContentFilterStore.new(os.getcwd())
block = b'[{"trigger":{"url-filter":".*"},"action":{"type":"block"}}]'
filters.save("BlockResources", GLib.Bytes.new(block), None, install_filter, None)
Gtk.main()
window.destroy()
