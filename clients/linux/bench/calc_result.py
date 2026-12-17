#!/usr/bin/env python3
"""Print every text value GNOME Calculator exposes over AT-SPI, one per line.

Used by bench.sh to check a run's result without looking at the screen.
Exits 1 loudly if no Calculator application is on the accessibility bus.
"""
import sys

import gi

gi.require_version("Atspi", "2.0")
from gi.repository import Atspi  # noqa: E402


def texts(node, out, depth=0):
    if node is None or depth > 40:
        return
    name = node.get_name() or ""
    if name:
        out.append(name)
    try:
        t = node.get_text_iface()
        if t is not None:
            s = Atspi.Text.get_text(t, 0, Atspi.Text.get_character_count(t))
            if s:
                out.append(s)
    except Exception as err:  # noqa: BLE001 - report, do not hide
        print(f"warning: text read failed: {err}", file=sys.stderr)
    for i in range(node.get_child_count()):
        texts(node.get_child_at_index(i), out, depth + 1)


def main() -> int:
    desktop = Atspi.get_desktop(0)
    apps = [desktop.get_child_at_index(i) for i in range(desktop.get_child_count())]
    calc = [a for a in apps if a is not None and "calculator" in (a.get_name() or "").lower()]
    if not calc:
        print("error: no Calculator on the AT-SPI bus", file=sys.stderr)
        return 1
    out: list[str] = []
    texts(calc[0], out)
    print("\n".join(out))
    return 0


if __name__ == "__main__":
    sys.exit(main())
