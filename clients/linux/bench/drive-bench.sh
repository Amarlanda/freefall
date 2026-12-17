#!/usr/bin/env bash
# Time one Freefall DRIVE-mode task (real pointer and keyboard) without ever
# touching the user's session: a nested Hyprland (its own seat, pointer and
# keyboard focus) fills a temporary headless monitor of the user's Hyprland;
# a throwaway Chromium runs inside it; Freefall captures the nested window
# through the portal and drives the nested compositor's virtual pointer and
# keyboard (FREEFALL_INPUT_WAYLAND_DISPLAY). Recorded with wf-recorder;
# render-metrics.py builds the review video.
#
#   drive-bench.sh LABEL PROVIDER [URL] [TASK] [EXPECT_IN_TITLE]
#
# Results: $STATE/results.tsv and $STATE/runs/<stamp>-<label>/.
set -euo pipefail
LABEL="$1"; PROVIDER="$2"
URL="${3:-https://duckduckgo.com/}"
TASK="${4:-Search DuckDuckGo for Alan Turing and open his Wikipedia article}"
EXPECT="${5:-Alan Turing - Wikipedia}"
WIDTH="${FREEFALL_MAX_FRAME_WIDTH:-1024}"; INTERVAL="${FREEFALL_FRAME_INTERVAL_MS:-250}"
HERE="$(cd "$(dirname "$0")" && pwd)"
[[ "$LABEL" =~ ^[A-Za-z0-9._-]+$ ]] || { echo "bad label ${LABEL@Q}: use letters, digits, . _ -" >&2; exit 2; }
STATE="${XDG_STATE_HOME:-$HOME/.local/state}/freefall-bench"
STAMP="$(date -u +%Y%m%dT%H%M%SZ)"
RUN="$STATE/runs/$STAMP-$LABEL"
PROFILE="$RUN/chrome-profile"
XDPH="$HOME/.config/hypr/xdph.conf"
USER_XDPH="$STATE/xdph.conf.user"
OUTPUT=FFDRIVE
mkdir -p "$RUN"
log() { echo "$(date -u +%FT%TZ) $*" | tee -a "$RUN/bench.log" >&2; }
die() { log "FAIL: $*"; exit 1; }
trap '[[ $- == *e* ]] && log "FAIL: command failed at line $LINENO: $BASH_COMMAND"' ERR
pyjson() { python3 -I -c "$1"; }

[ -n "${HYPRLAND_INSTANCE_SIGNATURE:-}" ] || die "not in a Hyprland session"
MAIN_SIG="$HYPRLAND_INSTANCE_SIGNATURE"
if grep -q "custom_picker_binary = $HERE/auto-picker.sh" "$XDPH"; then
  [ -f "$USER_XDPH" ] || die "xdph.conf points at the bench picker and no saved user copy exists"
  log "WARNING: an earlier run was killed before cleanup; restoring the user's xdph.conf"
  cp "$USER_XDPH" "$XDPH"
fi
cp "$XDPH" "$USER_XDPH"
if (exec 3<>/dev/tcp/127.0.0.1/8775) 2>/dev/null; then die "something already listens on 8775; stop it so this run starts its own brain"; fi
ws_now() { hyprctl -i "$MAIN_SIG" activeworkspace -j 2>/dev/null | pyjson 'import sys,json;print(json.load(sys.stdin)["name"])' || hyprctl activeworkspace -j | pyjson 'import sys,json;print(json.load(sys.stdin)["name"])'; }
USER_WS="$(hyprctl activeworkspace -j | pyjson 'import sys,json;print(json.load(sys.stdin)["name"])')"

browser_pids() { pgrep -f -- "--user-data-dir=$PROFILE" || true; }
NEST_PID=""; REC_PID=""
cleanup() {
  set +e
  [ -n "$REC_PID" ] && kill -INT "$REC_PID" 2>/dev/null
  for p in $(browser_pids); do kill "$p"; done
  sleep 0.5
  for p in $(browser_pids); do kill -9 "$p"; done
  [ -n "$NEST_PID" ] && kill "$NEST_PID" 2>/dev/null
  sleep 0.5
  [ -n "$NEST_PID" ] && kill -0 "$NEST_PID" 2>/dev/null && kill -9 "$NEST_PID"
  hyprctl output remove "$OUTPUT" >/dev/null
  cp "$USER_XDPH" "$XDPH"
  systemctl --user restart xdg-desktop-portal-hyprland xdg-desktop-portal
  rm -rf "$PROFILE"
  local now; now="$(hyprctl activeworkspace -j | pyjson 'import sys,json;print(json.load(sys.stdin)["name"])')"
  [ "$now" = "$USER_WS" ] || log "WARNING: user workspace changed $USER_WS -> $now"
  log "cleanup done (test browser and nested desktop closed, profile removed, picker restored, $OUTPUT removed)"
}
trap cleanup EXIT

log "run $LABEL provider=$PROVIDER url=$URL width=$WIDTH interval=${INTERVAL}ms (drive mode, nested desktop)"
sed "s|custom_picker_binary = .*|custom_picker_binary = $HERE/auto-picker.sh|" "$USER_XDPH" > "$XDPH"
systemctl --user restart xdg-desktop-portal-hyprland xdg-desktop-portal
hyprctl output create headless "$OUTPUT" >/dev/null
# Scale 1, so the nested desktop is a real 1920x1080 (a headless output
# inherits the laptop's 2x scale otherwise, giving sites a 960x540 viewport).
hyprctl eval "hl.monitor({ output = \"$OUTPUT\", mode = \"1920x1080\", position = \"auto\", scale = \"1\" })" >/dev/null
sleep 1
WS="$(hyprctl monitors -j | pyjson "import sys,json;print([m['activeWorkspace']['name'] for m in json.load(sys.stdin) if m['name']=='$OUTPUT'][0])")"

# --- the nested desktop
BEFORE="$(ls "$XDG_RUNTIME_DIR" | grep -E '^wayland-[0-9]+$' | sort || true)"
SIGS_BEFORE="$(ls "$XDG_RUNTIME_DIR/hypr" | sort)"
hyprctl dispatch "hl.dsp.exec_cmd(\"Hyprland -c $HERE/nested-hyprland.lua\", { workspace = \"$WS silent\" })" >/dev/null
NEST=""; NEST_SIG=""
for _ in $(seq 75); do
  NEST="$(comm -13 <(echo "$BEFORE") <(ls "$XDG_RUNTIME_DIR" | grep -E '^wayland-[0-9]+$' | sort) | head -1)"
  NEST_SIG="$(comm -13 <(echo "$SIGS_BEFORE") <(ls "$XDG_RUNTIME_DIR/hypr" | sort) | head -1)"
  [ -n "$NEST" ] && [ -n "$NEST_SIG" ] && break
  sleep 0.2
done
[ -n "$NEST" ] && [ -n "$NEST_SIG" ] || die "the nested desktop did not start"
read -r NEST_ADDR NEST_PID < <(hyprctl clients -j | WS="$WS" pyjson '
import json, os, sys
for c in json.load(sys.stdin):
    if c["workspace"]["name"] == os.environ["WS"]:
        print(c["address"], c["pid"]); break')
[ -n "$NEST_ADDR" ] || die "the nested desktop window did not appear on workspace $WS"
hyprctl dispatch "hl.dsp.window.fullscreen({ mode = \"fullscreen\", window = \"address:$NEST_ADDR\" })" >/dev/null
sleep 1
log "nested desktop socket=$NEST instance=$NEST_SIG window=$NEST_ADDR pid=$NEST_PID"

# --- the test browser inside it
WAYLAND_DISPLAY="$NEST" HYPRLAND_INSTANCE_SIGNATURE="$NEST_SIG" setsid /usr/local/bin/chromium \
  --user-data-dir="$PROFILE" --no-first-run --no-default-browser-check --disable-sync \
  --force-renderer-accessibility --start-maximized --new-window "$URL" > "$RUN/chromium.log" 2>&1 &
title() { hyprctl -i "$NEST_SIG" clients -j | pyjson 'import sys,json;print(next((c["title"] for c in json.load(sys.stdin) if c["class"].startswith("chromium")),""))'; }
for _ in $(seq 100); do [ -n "$(title)" ] && break; sleep 0.2; done
[ -n "$(title)" ] || die "the test browser did not open in the nested desktop"
sleep 3
BPID="$(browser_pids | head -1)"
log "test browser pid=$BPID title=$(title)"
echo "address:$NEST_ADDR" > "$STATE/pick-target"
grim -o "$OUTPUT" "$RUN/before.png"

wf-recorder -o "$OUTPUT" -f "$RUN/browser.mp4" -y > "$RUN/wf-recorder.log" 2>&1 &
REC_PID=$!
sleep 0.5
kill -0 "$REC_PID" || die "wf-recorder did not start (see $RUN/wf-recorder.log)"
VIDEO_T0="$(date +%s.%N)"
SINCE="$(date '+%Y-%m-%d %H:%M:%S')"
sleep 1
T0="$(date +%s.%N)"
set +e
FREEFALL_LOG_SESSIONS=1 FREEFALL_RUNS_DIR="$RUN/session" FREEFALL_PROVIDER="$PROVIDER" FREEFALL_DRIVE_ALLOWED=true \
  FREEFALL_MAX_FRAME_WIDTH="$WIDTH" FREEFALL_FRAME_INTERVAL_MS="$INTERVAL" FREEFALL_INPUT_WAYLAND_DISPLAY="$NEST" \
  timeout 300 "$HOME/.local/bin/freefall-start" --mode drive --drive-consent --confirm "${BENCH_CONFIRM:-approve}" --private "pid:$BPID" \
  --text "$TASK" --seconds 240 > "$RUN/client.log" 2>&1
RC=$?
set -e
T1="$(date +%s.%N)"
TASK_S=$(python3 -I -c "print(round($T1-$T0,1))")
OK=FAIL
for _ in $(seq 25); do title | grep -qF "$EXPECT" && { OK=pass; break; }; sleep 0.2; done
FINAL_TITLE="$(title)"
sleep 1
grim -o "$OUTPUT" "$RUN/after.png"
kill -INT "$REC_PID"; wait "$REC_PID" || true; REC_PID=""
[ -s "$RUN/browser.mp4" ] || die "the recording is empty (see $RUN/wf-recorder.log)"
journalctl --user -u ollama-freefall --since "$SINCE" --no-pager -o short-unix > "$RUN/ollama.log"
RUN="$RUN" TASK="$TASK" FINAL_TITLE="$FINAL_TITLE" pyjson "
import json, os
json.dump({'video_t0': $VIDEO_T0, 'task_t0': $T0, 'task_t1': $T1, 'label': '$LABEL', 'provider': '$PROVIDER',
           'task': os.environ['TASK'], 'url': '$URL', 'result': '$OK', 'rc': $RC, 'mode': 'drive',
           'final_title': os.environ['FINAL_TITLE']}, open(os.environ['RUN'] + '/run.json', 'w'), indent=1)"
STEPS=$(grep -c '^c_[0-9]* ok=' "$RUN/client.log" || true)
log "result=$OK rc=$RC task=${TASK_S}s steps=$STEPS title=$FINAL_TITLE"
[ -f "$STATE/results.tsv" ] || printf 'stamp\tlabel\tprovider\twidth\tresult\trc\ttask_s\tsteps\tmodel_calls\tcall_times\n' > "$STATE/results.tsv"
printf '%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\n' "$STAMP" "$LABEL" "$PROVIDER" "$WIDTH" "$OK" "$RC" "$TASK_S" "$STEPS" "-" "drive" >> "$STATE/results.tsv"
echo "$RUN"
