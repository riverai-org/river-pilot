#!/usr/bin/env python3
"""Write the Finder layout of River Pilot's disk image.

Usage: layout.py FOLDER

FOLDER is the folder `hdiutil create -srcfolder` turns into the image. It must
already hold `River Pilot.app`, the link to /Applications (named ` `) and
`.background/background.png`. This writes `FOLDER/.DS_Store`, which tells
Finder how to show the mounted volume: the window's size, no toolbar, sidebar,
path or status bar, 128-point icons at fixed places and the background
picture.

It uses the standard library alone, so the release job installs nothing. A
`.DS_Store` is a buddy-allocated file holding one B-tree of records
(`Bud1`/`DSDB`); with a handful of records the tree is one leaf node. The
background is named by an alias that carries the volume name and the path on
it, and no file or volume IDs: Finder finds it by that path on whichever copy
of the volume is mounted.
"""

import plistlib
import struct
import sys
from pathlib import Path

VOLUME = "River Pilot"
APP = "River Pilot.app"
APPLICATIONS = " "
BACKGROUND = ".background/background.png"

# The window's content is the background's size, in points
# (scripts/dmg/background.svg).
WIDTH, HEIGHT = 640, 400
# Finder's window bounds include its title bar, which has no toolbar under it.
TITLE_BAR = 28
# Where the window opens on screen; Finder counts from the bottom left and
# keeps the window on screen.
LEFT, BOTTOM = 200, 400
# Icon centres, in points from the content's top left; the arrow in the
# background runs between them.
ICON_SIZE = 128
APP_AT = (176, 196)
APPLICATIONS_AT = (464, 196)


def alias(volume, path):
    """A version 2 alias record for `path` (from the volume's root) on `volume`."""
    parts = path.split("/")
    name = parts[-1]
    parent = parts[-2] if len(parts) > 1 else volume
    fixed = struct.pack(
        ">h28pI2shI64pII4s4shhI2s10s",
        0,  # a file
        volume.encode("mac_roman"),
        0,  # volume creation date: unknown, so matched by name
        b"H+",
        5,  # an ejectable disk
        0,  # parent folder ID: unknown, so found by path
        name.encode("mac_roman"),
        0,  # file ID: unknown, so found by path
        0,  # file creation date
        b"\0\0\0\0",
        b"\0\0\0\0",
        -1,
        -1,
        0,
        b"\0\0",
        b"\0" * 10,
    )

    def tag(number, data):
        padding = b"\0" if len(data) % 2 else b""
        return struct.pack(">hh", number, len(data)) + data + padding

    def unicode(text):
        return struct.pack(">h", len(text)) + text.encode("utf-16-be")

    extras = b"".join(
        (
            tag(0, parent.encode("mac_roman")),
            tag(2, ":".join([volume] + parts).encode("mac_roman")),
            tag(14, unicode(name)),
            tag(15, unicode(volume)),
            tag(18, ("/" + path).encode("utf-8")),
            tag(19, ("/Volumes/" + volume).encode("utf-8")),
            struct.pack(">hh", -1, 0),
        )
    )
    body = fixed + extras
    return b"\0\0\0\0" + struct.pack(">hh", 8 + len(body), 2) + body


def blob(data):
    return b"blob" + struct.pack(">I", len(data)) + data


def record(name, code, value):
    return (
        struct.pack(">I", len(name))
        + name.encode("utf-16-be")
        + code.encode("ascii")
        + value
    )


def records():
    window = {
        "ContainerShowSidebar": False,
        "PreviewPaneVisibility": False,
        "ShowPathbar": False,
        "ShowSidebar": False,
        "ShowStatusBar": False,
        "ShowTabView": False,
        "ShowToolbar": False,
        "SidebarWidth": 0,
        "WindowBounds": "{{%d, %d}, {%d, %d}}" % (LEFT, BOTTOM, WIDTH, HEIGHT + TITLE_BAR),
    }
    view = {
        "arrangeBy": "none",
        # The background's label-row blue (#4560a0), behind anything the
        # picture does not cover.
        "backgroundColorBlue": 0xA0 / 255,
        "backgroundColorGreen": 0x60 / 255,
        "backgroundColorRed": 0x45 / 255,
        "backgroundImageAlias": alias(VOLUME, BACKGROUND),
        "backgroundType": 2,
        "gridOffsetX": 0.0,
        "gridOffsetY": 0.0,
        "gridSpacing": 100.0,
        "iconSize": float(ICON_SIZE),
        "labelOnBottom": True,
        "scrollPositionX": 0.0,
        "scrollPositionY": 0.0,
        "showIconPreview": False,
        "showItemInfo": False,
        "textSize": 13.0,
        "viewOptionsVersion": 1,
    }

    def place(at):
        return blob(struct.pack(">IIII", at[0], at[1], 0xFFFFFFFF, 0xFFFF0000))

    entries = [
        (".", "bwsp", blob(plistlib.dumps(window, fmt=plistlib.FMT_BINARY, sort_keys=True))),
        (".", "icvl", b"type" + b"icnv"),
        (".", "icvp", blob(plistlib.dumps(view, fmt=plistlib.FMT_BINARY, sort_keys=True))),
        (".", "vSrn", b"long" + struct.pack(">I", 1)),
        (APPLICATIONS, "Iloc", place(APPLICATIONS_AT)),
        (APP, "Iloc", place(APP_AT)),
    ]
    # Finder looks records up by binary search: by name without case, then code.
    entries.sort(key=lambda entry: (entry[0].lower(), entry[1]))
    return [record(*entry) for entry in entries]


def ds_store():
    # Addresses count from the byte after the 4-byte prefix; the low 5 bits of
    # a block's address are log2 of its size, and a block is aligned to it.
    header_at, header_width = 0x20, 5  # the DSDB header
    allocator_at, allocator_width = 0x800, 11
    node_at, node_width = 0x1000, 12
    size = 0x2000

    rows = records()
    node = struct.pack(">II", 0, len(rows)) + b"".join(rows)
    if len(node) > 1 << node_width:
        raise SystemExit("layout records do not fit in one node")
    header = struct.pack(">IIIII", 2, 0, len(rows), 1, 0x1000)

    addresses = [
        allocator_at | allocator_width,
        header_at | header_width,
        node_at | node_width,
    ]
    allocator = struct.pack(">II", len(addresses), 0)
    allocator += b"".join(struct.pack(">I", a) for a in addresses)
    allocator += b"\0" * 4 * (256 - len(addresses))
    allocator += struct.pack(">IB4sI", 1, 4, b"DSDB", 1)
    # The free lists, by width: what is left of the first 8 KiB beside the
    # blocks above, and every larger buddy up to the 2 GiB address space.
    free = {width: [1 << width] for width in (6, 7, 8, 9, 10)}
    free.update({width: [1 << width] for width in range(13, 31)})
    for width in range(32):
        offsets = free.get(width, [])
        allocator += struct.pack(">I", len(offsets))
        allocator += b"".join(struct.pack(">I", o) for o in offsets)
    if len(allocator) > 1 << allocator_width:
        raise SystemExit("allocator does not fit in its block")

    data = bytearray(size)
    data[0:0x20] = b"Bud1" + struct.pack(
        ">III16s",
        allocator_at,
        1 << allocator_width,
        allocator_at,
        b"\0\0\x10\x0c\0\0\0\x87\0\0\x20\x0b\0\0\0\0",
    )
    data[header_at : header_at + len(header)] = header
    data[allocator_at : allocator_at + len(allocator)] = allocator
    data[node_at : node_at + len(node)] = node
    return struct.pack(">I", 1) + bytes(data)


def main():
    if len(sys.argv) != 2:
        raise SystemExit("Usage: layout.py FOLDER")
    folder = Path(sys.argv[1])
    for entry in (APP, APPLICATIONS, BACKGROUND):
        if not (folder / entry).exists() and not (folder / entry).is_symlink():
            raise SystemExit(f"{folder / entry} is missing")
    (folder / ".DS_Store").write_bytes(ds_store())


if __name__ == "__main__":
    main()
