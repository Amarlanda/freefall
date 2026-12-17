#!/usr/bin/env bash
# Run one Freefall DRIVE task live on the user's real desktop (they asked to
# watch): a throwaway Chromium opens (a normal tiled window) on WORKSPACE, Freefall
# captures it through the portal (bench picker by window address, so no
# picker dialog) and drives the real pointer and keyboard. The screen is
# recorded for render-metrics.py. The browser is left open at the end so the
# result can be seen; the bench picker is always restored.
#
#   live-drive.sh LABEL URL TASK [WORKSPACE]
set -euo pipefail
LABEL="$1"; URL="$2"; TASK="$3"; WSP="${4:-9}"
HERE="$(cd "$(dirname "$0")" && pwd)"
[[ "$LABEL" =~ ^[A-Za-z0-9._-]+$ ]] || { echo "bad label" >&2; exit 2; }
STATE="${XDG_STATE_HOME:-$HOME/.local/state}/freefall-bench"
RUN="$STATE/runs/$(date -u +%Y%m%dT%H%M%SZ)-$LABEL"
PROFILE="$RUN/chrome-profile"
XDPH="$HOME/.config/hypr/xdph.conf"; USER_XDPH="$STATE/xdph.conf.user"
mkdir -p "$RUN"
log() { echo "$(date -u +%FT%TZ) $*" | tee -a "$RUN/bench.log" >&2; }
die() { log "FAIL: $*"; exit 1; }
trap '[[ $- == *e* ]] && log "FAIL: command failed at line $LINENO: $BASH_COMMAND"' ERR
pyjson() { python3 -I -c "$1"; }

if grep -q "custom_picker_binary = $HERE/auto-picker.sh" "$XDPH"; then
  [ -f "$USER_XDPH" ] || die "xdph.conf points at the bench picker and no saved user copy exists"
  cp "$USER_XDPH" "$XDPH"
fi
cp "$XDPH" "$USER_XDPH"
REC_PID=""
cleanup() {
  set +e
  [ -n "$REC_PID" ] && kill -INT "$REC_PID" 2>/dev/null && wait "$REC_PID"
  cp "$USER_XDPH" "$XDPH"
  systemctl --user restart xdg-desktop-portal-hyprland xdg-desktop-portal
  log "cleanup done (picker restored; the test browser stays open on workspace $WSP)"
}
trap cleanup EXIT

sed "s|custom_picker_binary = .*|custom_picker_binary = $HERE/auto-picker.sh|" "$USER_XDPH" > "$XDPH"
systemctl --user restart xdg-desktop-portal-hyprland xdg-desktop-portal
log "live run $LABEL on workspace $WSP: $URL"
hyprctl dispatch "hl.dsp.exec_cmd(\"/usr/local/bin/chromium --user-data-dir=$PROFILE --no-first-run --no-default-browser-check --disable-sync --force-renderer-accessibility --new-window $URL\", { workspace = \"$WSP\" })" >/dev/null
ADDR=""; BPID=""
for _ in $(seq 100); do
  read -r ADDR BPID < <(hyprctl clients -j | PIDS="$(pgrep -f -- "--user-data-dir=$PROFILE" | paste -sd, -)" pyjson '
import json, os, sys
pids = {int(p) for p in os.environ["PIDS"].split(",") if p}
for c in json.load(sys.stdin):
    if c["pid"] in pids:
        print(c["address"], c["pid"]); break') || true
  [ -n "$ADDR" ] && break
  sleep 0.2
done
[ -n "$ADDR" ] || die "the browser window did not appear"
hyprctl dispatch "hl.dsp.focus({ workspace = \"$WSP\" })" >/dev/null || true
sleep 4
echo "address:$ADDR" > "$STATE/pick-target"
OUT="$(hyprctl monitors -j | pyjson 'import sys,json;print(next(m["name"] for m in json.load(sys.stdin) if m["focused"]))')"
wf-recorder -o "$OUT" -f "$RUN/browser.mp4" -y > "$RUN/wf-recorder.log" 2>&1 &
REC_PID=$!
sleep 0.5
kill -0 "$REC_PID" || die "wf-recorder did not start"
VIDEO_T0="$(date +%s.%N)"; SINCE="$(date '+%Y-%m-%d %H:%M:%S')"
T0="$(date +%s.%N)"
set +e
FREEFALL_LOG_SESSIONS=1 FREEFALL_RUNS_DIR="$RUN/session" FREEFALL_INPUT_OUTPUT="$OUT" \
  FREEFALL_DRIVE_ELEMENTS="${FREEFALL_DRIVE_ELEMENTS:-150}" FREEFALL_MAX_TURNS="${FREEFALL_MAX_TURNS:-30}" \
  timeout 900 "$HOME/.local/bin/freefall-start" --mode drive --drive-consent --private "pid:$BPID" \
  --text "$TASK" --seconds 840 > "$RUN/client.log" 2>&1
RC=$?
set -e
T1="$(date +%s.%N)"
sleep 1
kill -INT "$REC_PID"; wait "$REC_PID" || true; REC_PID=""
journalctl --user -u ollama-freefall --since "$SINCE" --no-pager -o short-unix > "$RUN/ollama.log"
echo "$BPID" > "$RUN/browser.pid"
TITLE="$(hyprctl clients -j | A="$ADDR" pyjson 'import sys,json,os;print(next((c["title"] for c in json.load(sys.stdin) if c["address"]==os.environ["A"]),""))')"
RUN="$RUN" TASK="$TASK" TITLE="$TITLE" pyjson "
import json, os
json.dump({'video_t0': $VIDEO_T0, 'task_t0': $T0, 'task_t1': $T1, 'label': '$LABEL', 'provider': os.environ.get('FREEFALL_PROVIDER') or 'ollama:qwen3-vl:8b-instruct',
           'task': os.environ['TASK'], 'url': '$URL', 'result': 'see grid check', 'rc': $RC, 'mode': 'drive',
           'final_title': os.environ['TITLE']}, open(os.environ['RUN'] + '/run.json', 'w'), indent=1)"
log "finished rc=$RC in $(python3 -I -c "print(round($T1-$T0,1))") s"
echo "$RUN"
