#!/usr/bin/env bash
# Time one Freefall background-mode task on Hyprland without touching the
# user's screen: a fresh GNOME Calculator on a temporary headless monitor,
# the task "12 x 7", result read back over AT-SPI, screenshot saved.
#
#   bench.sh LABEL PROVIDER [MAX_FRAME_WIDTH] [FRAME_INTERVAL_MS]
#   e.g. bench.sh q3vl2b-768 ollama:qwen3-vl:2b-instruct 768
#
# Results: $STATE/results.tsv and $STATE/runs/<stamp>-<label>/ (log, png).
set -euo pipefail
LABEL="$1"; PROVIDER="$2"; WIDTH="${3:-1920}"; INTERVAL="${4:-1000}"
HERE="$(cd "$(dirname "$0")" && pwd)"
# The label becomes part of paths and of a compositor command line.
[[ "$LABEL" =~ ^[A-Za-z0-9._-]+$ ]] || { echo "bad label ${LABEL@Q}: use letters, digits, . _ -" >&2; exit 2; }
STATE="${XDG_STATE_HOME:-$HOME/.local/state}/freefall-bench"
STAMP="$(date -u +%Y%m%dT%H%M%SZ)"
RUN="$STATE/runs/$STAMP-$LABEL"
XDPH="$HOME/.config/hypr/xdph.conf"
OUTPUT=FFBENCH
TASK="${BENCH_TASK:-In the calculator, calculate 12 times 7 and show the result}"
EXPECT="${BENCH_EXPECT:-84}"
mkdir -p "$RUN"
log() { echo "$(date -u +%FT%TZ) $*" | tee -a "$RUN/bench.log" >&2; }
die() { log "FAIL: $*"; exit 1; }
# Any other failing command ends the run loudly, with its line.
trap '[[ $- == *e* ]] && log "FAIL: command failed at line $LINENO: $BASH_COMMAND"' ERR

[ -n "${HYPRLAND_INSTANCE_SIGNATURE:-}" ] || die "not in a Hyprland session"
# The user's own xdph.conf, saved the first time; a run killed outright (no
# trap) leaves the bench picker in place, so put the user's file back, loudly.
USER_XDPH="$STATE/xdph.conf.user"
if grep -q "custom_picker_binary = $HERE/auto-picker.sh" "$XDPH"; then
  [ -f "$USER_XDPH" ] || die "xdph.conf points at the bench picker and no saved user copy exists"
  log "WARNING: an earlier run was killed before cleanup; restoring the user's xdph.conf"
  cp "$USER_XDPH" "$XDPH"
  systemctl --user restart xdg-desktop-portal-hyprland xdg-desktop-portal
  pkill -f '^gnome-calculator' || true
  hyprctl output remove "$OUTPUT" >/dev/null 2>&1 || true
fi
cp "$XDPH" "$USER_XDPH"
if (exec 3<>/dev/tcp/127.0.0.1/8775) 2>/dev/null; then die "something already listens on 8775; stop it so this run starts its own brain"; fi
USER_WS="$(hyprctl activeworkspace -j | python3 -c 'import sys,json;print(json.load(sys.stdin)["name"])')"

cleanup() {
  set +e
  pkill -f '^gnome-calculator' 
  hyprctl output remove "$OUTPUT" >/dev/null
  cp "$USER_XDPH" "$XDPH"
  systemctl --user restart xdg-desktop-portal-hyprland xdg-desktop-portal
  local now; now="$(hyprctl activeworkspace -j | python3 -c 'import sys,json;print(json.load(sys.stdin)["name"])')"
  [ "$now" = "$USER_WS" ] || log "WARNING: user workspace changed $USER_WS -> $now"
  log "cleanup done (picker restored, $OUTPUT removed)"
}
trap cleanup EXIT

log "run $LABEL provider=$PROVIDER width=$WIDTH interval=${INTERVAL}ms"
echo "class:org.gnome.Calculator" > "$STATE/pick-target"
sed "s|custom_picker_binary = .*|custom_picker_binary = $HERE/auto-picker.sh|" "$USER_XDPH" > "$XDPH"
systemctl --user restart xdg-desktop-portal-hyprland xdg-desktop-portal
pgrep -f '^gnome-calculator' >/dev/null && die "a Calculator is already running"
hyprctl output create headless "$OUTPUT" >/dev/null
sleep 1
WS="$(hyprctl monitors -j | python3 -c "import sys,json;print([m['activeWorkspace']['name'] for m in json.load(sys.stdin) if m['name']=='$OUTPUT'][0])")"
hyprctl dispatch "hl.dsp.exec_cmd(\"gnome-calculator\", { workspace = \"$WS silent\" })" >/dev/null
for _ in $(seq 50); do python3 "$HERE/calc_result.py" >/dev/null 2>&1 && break; sleep 0.2; done
python3 "$HERE/calc_result.py" >/dev/null || die "Calculator did not appear on the accessibility bus"
sleep 1
grim -o "$OUTPUT" "$RUN/before.png"

case "$PROVIDER" in
  ollama:*)
    MODEL="${PROVIDER#ollama:}"
    t0=$(date +%s.%N)
    curl -sf localhost:11435/api/generate -d "{\"model\":\"$MODEL\",\"prompt\":\"\",\"keep_alive\":\"30m\"}" >/dev/null || die "could not load $MODEL"
    log "model loaded in $(python3 -c "print(round($(date +%s.%N)-$t0,1))") s (excluded from task time)"
    ;;
esac

REC_PID=""
if [ "${BENCH_RECORD:-0}" = 1 ]; then
  # Video of the headless output only (never the user's screen).
  wf-recorder -o "$OUTPUT" -f "$RUN/run.mp4" -y > "$RUN/wf-recorder.log" 2>&1 &
  REC_PID=$!
  sleep 0.5
  kill -0 "$REC_PID" || die "wf-recorder did not start (see $RUN/wf-recorder.log)"
fi
SINCE="$(date '+%Y-%m-%d %H:%M:%S')"
t0=$(date +%s.%N)
set +e
FREEFALL_LOG_SESSIONS=1 FREEFALL_RUNS_DIR="$RUN/session" FREEFALL_PROVIDER="$PROVIDER" FREEFALL_MAX_FRAME_WIDTH="$WIDTH" FREEFALL_FRAME_INTERVAL_MS="$INTERVAL" \
  timeout 300 "$HOME/.local/bin/freefall-start" --mode background --private gnome-calculator \
  --text "$TASK" --seconds 240 > "$RUN/client.log" 2>&1
RC=$?
set -e
TASK_S=$(python3 -c "print(round($(date +%s.%N)-$t0,1))")
sleep 0.5
grim -o "$OUTPUT" "$RUN/after.png"
if [ -n "$REC_PID" ]; then
  kill -INT "$REC_PID"
  wait "$REC_PID" || true  # wf-recorder exits non-zero on SIGINT; the file is checked next
  [ -s "$RUN/run.mp4" ] || die "the recording is empty (see $RUN/wf-recorder.log)"
fi
python3 "$HERE/calc_result.py" > "$RUN/calc.txt" || die "could not read the Calculator result"
if grep -qx "$EXPECT" "$RUN/calc.txt"; then OK=pass; else OK=FAIL; fi
STEPS=$(grep -c '^c_[0-9]* ok=' "$RUN/client.log" || true)
# Planner calls served by the local Ollama (none for a cloud provider).
OLLAMA_LOG="$(journalctl --user -u ollama-freefall --since "$SINCE" --no-pager)"
CALL_LINES="$(printf '%s\n' "$OLLAMA_LOG" | awk '/POST +"\/v1\/chat\/completions"/')"
CALLS=$(printf '%s' "$CALL_LINES" | awk 'NF' | wc -l)
CALL_S=$(printf '%s' "$CALL_LINES" | sed -E 's/.*\| +([0-9.]+(ms|s|m[0-9.]+s)) +\|.*/\1/' | paste -sd, -)
# The planner's own time to first token per turn (any provider), from the session log.
TTFT=$(python3 -I -c 'import json,sys,glob
v=[round(json.loads(l)["ttft_ms"]) for f in glob.glob(sys.argv[1]+"/*.jsonl") for l in open(f) if "\"turn_done\"" in l and json.loads(l).get("ttft_ms")]
print(",".join(f"{x}ms" for x in v))' "$RUN/session")
log "result=$OK rc=$RC task=${TASK_S}s steps=$STEPS model_calls=$CALLS call_times=$CALL_S ttft=$TTFT"
[ -f "$STATE/results.tsv" ] || printf 'stamp\tlabel\tprovider\twidth\tresult\trc\ttask_s\tsteps\tmodel_calls\tcall_times\n' > "$STATE/results.tsv"
printf '%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\n' "$STAMP" "$LABEL" "$PROVIDER" "$WIDTH" "$OK" "$RC" "$TASK_S" "$STEPS" "$CALLS" "$CALL_S" >> "$STATE/results.tsv"
