#!/usr/bin/env bash
# Time one Freefall background-mode task in a web browser on Hyprland without
# touching the user's screen or browser: a throwaway Chromium profile on a
# temporary headless monitor, recorded with wf-recorder, success read from the
# window title. render-metrics.py then builds the video with a metrics column.
#
#   browser-bench.sh LABEL PROVIDER [URL] [TASK] [EXPECT_IN_TITLE]
#
# Results: $STATE/results.tsv and $STATE/runs/<stamp>-<label>/ (logs, png, mp4).
set -euo pipefail
LABEL="$1"; PROVIDER="$2"
URL="${3:-https://en.wikipedia.org/wiki/Main_Page}"
TASK="${4:-Search Wikipedia for Alan Turing and open his article}"
EXPECT="${5:-Alan Turing}"
WIDTH="${FREEFALL_MAX_FRAME_WIDTH:-512}"; INTERVAL="${FREEFALL_FRAME_INTERVAL_MS:-250}"
HERE="$(cd "$(dirname "$0")" && pwd)"
# The label becomes part of paths and of a compositor command line.
[[ "$LABEL" =~ ^[A-Za-z0-9._-]+$ ]] || { echo "bad label ${LABEL@Q}: use letters, digits, . _ -" >&2; exit 2; }
STATE="${XDG_STATE_HOME:-$HOME/.local/state}/freefall-bench"
STAMP="$(date -u +%Y%m%dT%H%M%SZ)"
RUN="$STATE/runs/$STAMP-$LABEL"
PROFILE="$RUN/chrome-profile"
XDPH="$HOME/.config/hypr/xdph.conf"
USER_XDPH="$STATE/xdph.conf.user"
OUTPUT=FFBROWSER
mkdir -p "$RUN"
log() { echo "$(date -u +%FT%TZ) $*" | tee -a "$RUN/bench.log" >&2; }
die() { log "FAIL: $*"; exit 1; }
trap '[[ $- == *e* ]] && log "FAIL: command failed at line $LINENO: $BASH_COMMAND"' ERR

[ -n "${HYPRLAND_INSTANCE_SIGNATURE:-}" ] || die "not in a Hyprland session"
if grep -q "custom_picker_binary = $HERE/auto-picker.sh" "$XDPH"; then
  [ -f "$USER_XDPH" ] || die "xdph.conf points at the bench picker and no saved user copy exists"
  log "WARNING: an earlier run was killed before cleanup; restoring the user's xdph.conf"
  cp "$USER_XDPH" "$XDPH"
fi
cp "$XDPH" "$USER_XDPH"
if (exec 3<>/dev/tcp/127.0.0.1/8775) 2>/dev/null; then die "something already listens on 8775; stop it so this run starts its own brain"; fi
USER_WS="$(hyprctl activeworkspace -j | python3 -I -c 'import sys,json;print(json.load(sys.stdin)["name"])')"

browser_pids() { pgrep -f -- "--user-data-dir=$PROFILE" || true; }
REC_PID=""
cleanup() {
  set +e
  [ -n "$REC_PID" ] && kill -INT "$REC_PID" 2>/dev/null
  for p in $(browser_pids); do kill "$p"; done
  sleep 0.5
  for p in $(browser_pids); do kill -9 "$p"; done
  hyprctl output remove "$OUTPUT" >/dev/null
  cp "$USER_XDPH" "$XDPH"
  systemctl --user restart xdg-desktop-portal-hyprland xdg-desktop-portal
  rm -rf "$PROFILE"
  local now; now="$(hyprctl activeworkspace -j | python3 -I -c 'import sys,json;print(json.load(sys.stdin)["name"])')"
  [ "$now" = "$USER_WS" ] || log "WARNING: user workspace changed $USER_WS -> $now"
  log "cleanup done (test browser closed, profile removed, picker restored, $OUTPUT removed)"
}
trap cleanup EXIT

log "run $LABEL provider=$PROVIDER url=$URL width=$WIDTH interval=${INTERVAL}ms"
sed "s|custom_picker_binary = .*|custom_picker_binary = $HERE/auto-picker.sh|" "$USER_XDPH" > "$XDPH"
systemctl --user restart xdg-desktop-portal-hyprland xdg-desktop-portal
hyprctl output create headless "$OUTPUT" >/dev/null
sleep 1
WS="$(hyprctl monitors -j | python3 -I -c "import sys,json;print([m['activeWorkspace']['name'] for m in json.load(sys.stdin) if m['name']=='$OUTPUT'][0])")"
hyprctl dispatch "hl.dsp.exec_cmd(\"/usr/local/bin/chromium --user-data-dir=$PROFILE --no-first-run --no-default-browser-check --disable-sync --force-renderer-accessibility --new-window $URL\", { workspace = \"$WS silent\" })" >/dev/null

# The test window: the client on that workspace whose process is our profile's browser.
ADDR=""; PID=""
for _ in $(seq 100); do
  read -r ADDR PID < <(hyprctl clients -j | PIDS="$(browser_pids | paste -sd, -)" WS="$WS" python3 -I -c '
import json, os, sys
pids = {int(p) for p in os.environ["PIDS"].split(",") if p}
for c in json.load(sys.stdin):
    if c["pid"] in pids and c["workspace"]["name"] == os.environ["WS"]:
        print(c["address"], c["pid"]); break') || true
  [ -n "$ADDR" ] && break
  sleep 0.2
done
[ -n "$ADDR" ] || die "the test browser window did not appear on workspace $WS"
title() { hyprctl clients -j | A="$ADDR" python3 -I -c 'import sys,json,os;print(next((c["title"] for c in json.load(sys.stdin) if c["address"]==os.environ["A"]),""))'; }
for _ in $(seq 100); do [ -n "$(title)" ] && break; sleep 0.2; done
[ -n "$(title)" ] || die "the test page never got a title"
sleep 3  # let the page finish loading before the task starts
log "test browser pid=$PID window=$ADDR title=$(title)"
echo "address:$ADDR" > "$STATE/pick-target"
grim -o "$OUTPUT" "$RUN/before.png"

wf-recorder -o "$OUTPUT" -f "$RUN/browser.mp4" -y > "$RUN/wf-recorder.log" 2>&1 &
REC_PID=$!
sleep 0.5
kill -0 "$REC_PID" || die "wf-recorder did not start (see $RUN/wf-recorder.log)"
VIDEO_T0="$(date +%s.%N)"   # the first recorded frame is within ~0.5 s of this
SINCE="$(date '+%Y-%m-%d %H:%M:%S')"
sleep 1
T0="$(date +%s.%N)"
set +e
FREEFALL_LOG_SESSIONS=1 FREEFALL_RUNS_DIR="$RUN/session" FREEFALL_PROVIDER="$PROVIDER" \
  FREEFALL_MAX_FRAME_WIDTH="$WIDTH" FREEFALL_FRAME_INTERVAL_MS="$INTERVAL" \
  timeout 300 "$HOME/.local/bin/freefall-start" --mode background --private "pid:$PID" \
  --text "$TASK" --seconds 240 > "$RUN/client.log" 2>&1
RC=$?
set -e
T1="$(date +%s.%N)"
TASK_S=$(python3 -I -c "print(round($T1-$T0,1))")
# A page load can finish just after the planner says done.
OK=FAIL
for _ in $(seq 25); do title | grep -qF "$EXPECT" && { OK=pass; break; }; sleep 0.2; done
FINAL_TITLE="$(title)"
sleep 1
grim -o "$OUTPUT" "$RUN/after.png"
kill -INT "$REC_PID"; wait "$REC_PID" || true; REC_PID=""
[ -s "$RUN/browser.mp4" ] || die "the recording is empty (see $RUN/wf-recorder.log)"
journalctl --user -u ollama-freefall --since "$SINCE" --no-pager -o short-unix > "$RUN/ollama.log"
python3 -I -c "import json;json.dump({'video_t0':$VIDEO_T0,'task_t0':$T0,'task_t1':$T1,'label':'$LABEL','provider':'$PROVIDER','task':'''$TASK''','url':'$URL','result':'$OK','rc':$RC,'final_title':'''$FINAL_TITLE'''},open('$RUN/run.json','w'),indent=1)"
STEPS=$(grep -c '^c_[0-9]* ok=' "$RUN/client.log" || true)
log "result=$OK rc=$RC task=${TASK_S}s steps=$STEPS title=$FINAL_TITLE"
[ -f "$STATE/results.tsv" ] || printf 'stamp\tlabel\tprovider\twidth\tresult\trc\ttask_s\tsteps\tmodel_calls\tcall_times\n' > "$STATE/results.tsv"
printf '%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\n' "$STAMP" "$LABEL" "$PROVIDER" "$WIDTH" "$OK" "$RC" "$TASK_S" "$STEPS" "-" "browser" >> "$STATE/results.tsv"
echo "$RUN"
