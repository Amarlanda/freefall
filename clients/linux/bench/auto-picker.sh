#!/bin/sh
# Stand-in xdph share picker used only while bench.sh runs: selects the window
# whose class is in $BENCH_PICK_FILE (written by bench.sh), allows a restore
# token, and logs what it saw. Never shows anything on screen.
STATE="${XDG_STATE_HOME:-$HOME/.local/state}/freefall-bench"
LOG="$STATE/picker.log"
WANT="$(cat "$STATE/pick-class")"
echo "$(date -u +%FT%TZ) picker called, want class $WANT" >> "$LOG"
id=$(printf '%s' "$XDPH_WINDOW_SHARING_LIST" | CLS="$WANT" python3 -I -c '
import os,sys,re
for e in sys.stdin.read().split("[HA>]"):
    m=re.match(r"\s*(\d+)\[HC>\](.*?)\[HT>\]",e)
    if m and m.group(2)==os.environ["CLS"]: print(m.group(1)); break')
if [ -z "$id" ]; then echo "no $WANT window" >> "$LOG"; echo "[XDPH_PICKER_ERROR]no $WANT window"; exit 1; fi
echo "selected window:$id" >> "$LOG"
echo "[SELECTION]r/window:$id"
