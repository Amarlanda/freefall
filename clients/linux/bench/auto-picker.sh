#!/bin/sh
# Stand-in xdph share picker used only while a bench runs: selects the window
# named in $STATE/pick-target ("class:<app id>" or "address:0x<hyprland
# address>"), allows a restore token, and logs what it saw. Never shows
# anything on screen.
STATE="${XDG_STATE_HOME:-$HOME/.local/state}/freefall-bench"
LOG="$STATE/picker.log"
WANT="$(cat "$STATE/pick-target")"
echo "$(date -u +%FT%TZ) picker called, want $WANT" >> "$LOG"
# XDPH_WINDOW_SHARING_LIST: <id>[HC>]<class>[HT>]<title>[HE>]<address as decimal>[HA>]...
id=$(printf '%s' "$XDPH_WINDOW_SHARING_LIST" | WANT="$WANT" python3 -I -c '
import os, re, sys
kind, _, value = os.environ["WANT"].partition(":")
for e in sys.stdin.read().split("[HA>]"):
    m = re.match(r"\s*(\d+)\[HC>\](.*?)\[HT>\](.*?)\[HE>\](\d+)", e, re.S)
    if not m:
        continue
    if (kind == "class" and m.group(2) == value) or (kind == "address" and int(m.group(4)) == int(value, 16)):
        print(m.group(1))
        break')
if [ -z "$id" ]; then echo "no window matches $WANT" >> "$LOG"; echo "[XDPH_PICKER_ERROR]no window matches $WANT"; exit 1; fi
echo "selected window:$id" >> "$LOG"
echo "[SELECTION]r/window:$id"
