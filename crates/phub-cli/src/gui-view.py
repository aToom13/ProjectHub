import socket
import sys

import gi

gi.require_version("Gtk", "3.0")
gi.require_version("GtkVnc", "2.0")
from gi.repository import Gtk, GtkVnc

if not Gtk.init_check()[0]:
    sys.exit("ProjectHub preview needs a Wayland or X11 display")

window = Gtk.Window(title=f"ProjectHub · {sys.argv[2]}")
window.set_default_size(960, 540)
display = GtkVnc.Display()
display.set_read_only(True)
display.set_shared_flag(True)
display.set_scaling(True)
if hasattr(display, "set_clipboard_sync"):
    display.set_clipboard_sync(GtkVnc.DisplayClipboardSync.NONE)
window.add(display)
closing = False
disconnected = False


def on_destroy(_window):
    global closing
    closing = True
    Gtk.main_quit()


window.connect("destroy", on_destroy)


def initialized(_display):
    window.show_all()


def connection_lost(_display):
    global disconnected
    if not closing:
        disconnected = True
        Gtk.main_quit()


display.connect("vnc-initialized", initialized)
display.connect("vnc-disconnected", connection_lost)
with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as connection:
    connection.connect(sys.argv[1])
    if not display.open_fd(connection.detach()):
        sys.exit("Could not open the ProjectHub preview socket")
    Gtk.main()
if disconnected:
    sys.exit(2)
