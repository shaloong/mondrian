"""System WebKitGTK offscreen worker. Run by the editor with Python isolated mode."""
import json
import struct
import sys
import gi

gi.require_version("Gtk", "3.0")
gi.require_version("WebKit2", "4.1")
from gi.repository import GLib, Gtk, WebKit2

context = WebKit2.WebContext.new_ephemeral()
context.set_sandbox_enabled(True)
if not context.get_sandbox_enabled() or not context.is_ephemeral():
    raise RuntimeError("WebKit sandbox unavailable")
window = Gtk.OffscreenWindow()
view = WebKit2.WebView.new_with_context(context)
view.get_settings().set_hardware_acceleration_policy(WebKit2.HardwareAccelerationPolicy.NEVER)
window.add(view)


def deny(_view, request):
    request.deny()
    return True


def navigation(_view, decision, kind):
    if kind in (WebKit2.PolicyDecisionType.NEW_WINDOW_ACTION,
                WebKit2.PolicyDecisionType.NAVIGATION_ACTION):
        if decision.get_navigation_action().get_request().get_uri() != "about:blank":
            decision.ignore()
            return True
    return False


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


def snapshot(page, result, _):
    layout = page.evaluate_javascript_finish(result).to_string().encode("utf-8")
    pixbuf = window.get_pixbuf()
    w, h = extent
    if not pixbuf.get_has_alpha():
        pixbuf = pixbuf.add_alpha(False, 0, 0, 0)
    if [pixbuf.get_width(), pixbuf.get_height()] != extent or pixbuf.get_rowstride() != w * 4:
        raise RuntimeError(f"unexpected bitmap extent: {pixbuf.get_width()} {pixbuf.get_height()} {pixbuf.get_rowstride()}")
    reply(pixbuf.get_pixels(), layout)


def title(page, _property):
    if (page.get_title() or "").startswith("ready-"):
        page.evaluate_javascript("JSON.stringify(window.panelButtons())", -1, None, None, None, snapshot, None)


def clicked(page, result, _):
    reply(page.evaluate_javascript_finish(result).to_string().encode("utf-8"))


def read_request(_fd, _condition):
    global extent
    line = sys.stdin.buffer.readline()
    if not line:
        Gtk.main_quit()
        return False
    command = json.loads(line)
    if "size" in command:
        extent = command["size"]
        view.set_size_request(*extent)
        window.set_default_size(*extent)
        window.resize(*extent)
        window.show_all()
        if "document" in command:
            view.load_html(command["document"], None)
        else:
            present(view, "window.refresh(" + json.dumps(command["update"]) + ");")
    else:
        script = "window.activate(" + json.dumps(command["click"]) + ")"
        view.evaluate_javascript(script, -1, None, None, None, clicked, None)
    return False


def present(page, update):
    # A changing title notifies GTK once for each new composited frame.
    script = update + """window.afterPaint().then(() => {
        window.serial = (window.serial || 0) + 1;
        document.title = "ready-" + window.serial;
    }); void 0"""
    page.evaluate_javascript(script, -1, None, None, None, None, None)


def loaded(page, event):
    if event == WebKit2.LoadEvent.FINISHED:
        present(page, "")


view.connect("load-changed", loaded)
view.connect("notify::title", title)
GLib.io_add_watch(sys.stdin, GLib.IO_IN | GLib.IO_HUP, read_request)
Gtk.main()
window.destroy()
