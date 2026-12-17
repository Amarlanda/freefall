#!/usr/bin/env python3
"""Build a review video for one browser-bench.sh run: the recorded browser on
the left, a metrics column on the right whose entries appear at the moment
they happened, and an OpenTelemetry-style trace waterfall at the bottom.

    render-metrics.py RUN_DIR

Reads RUN_DIR/run.json, browser.mp4, session/*.jsonl (the brain's telemetry,
with wall-clock times) and ollama.log (journalctl -o short-unix). Writes
RUN_DIR/review.mp4 and RUN_DIR/trace.otlp.json (the same spans as OTLP JSON).
Fails loudly when an input is missing.
"""

from __future__ import annotations

import glob
import json
import os
import re
import secrets
import subprocess
import sys
import tempfile
from dataclasses import dataclass, field

from PIL import Image, ImageDraw, ImageFont

PANEL_W, H = 720, 1080
FPS = 10
FONT = "/usr/share/fonts/TTF/JetBrainsMonoNerdFont-Regular.ttf"
FONT_B = "/usr/share/fonts/TTF/JetBrainsMonoNerdFont-Bold.ttf"
BG, FG, DIM, GRID = (18, 20, 26), (226, 230, 238), (128, 136, 150), (44, 48, 58)
C_MODEL, C_PREFILL, C_DECODE, C_CMD, C_APP, C_OK, C_BAD, C_TASK = (
    (122, 162, 247),
    (224, 175, 104),
    (158, 206, 106),
    (187, 154, 247),
    (125, 207, 255),
    (115, 218, 140),
    (247, 118, 142),
    (169, 177, 214),
)


@dataclass
class Item:
    wall: float
    lines: list[tuple[str, tuple[int, int, int]]]


@dataclass
class Span:
    name: str
    start: float
    end: float
    color: tuple[int, int, int]
    depth: int
    parent: str | None = None
    attrs: dict = field(default_factory=dict)
    id: str = field(default_factory=lambda: secrets.token_hex(8))


def fail(msg: str) -> None:
    print(f"render-metrics: {msg}", file=sys.stderr)
    sys.exit(1)


def load(run: str):
    for name in ("run.json", "browser.mp4", "ollama.log"):
        if not os.path.exists(os.path.join(run, name)):
            fail(f"missing {name} in {run}")
    meta = json.load(open(os.path.join(run, "run.json")))
    files = glob.glob(os.path.join(run, "session", "*.jsonl"))
    if len(files) != 1:
        fail(f"expected one session log, found {len(files)}")
    events = [json.loads(line) for line in open(files[0])]
    if not events or "wall" not in events[0]:
        fail("session log has no wall-clock times (brain older than the telemetry change)")
    return meta, events, open(os.path.join(run, "ollama.log")).read().splitlines()


def ollama_calls(lines: list[str]) -> list[dict]:
    """One dict per /v1/chat/completions call, with wall times."""
    calls, cur = [], {}
    for line in lines:
        m = re.match(r"(\d+\.\d+) ", line)
        if not m:
            continue
        ts = float(m.group(1))
        if (c := re.search(r"cached n_tokens = (\d+), memory", line)):
            cur["cached"] = int(c.group(1))
        elif (p := re.search(r"prompt eval time =\s+([\d.]+) ms /\s+(\d+) tokens.*?([\d.]+) tokens per second", line)):
            cur.update(prefill_ms=float(p.group(1)), prefill_tok=int(p.group(2)), prefill_rate=float(p.group(3)))
        elif (e := re.search(r"\s eval time =\s+([\d.]+) ms /\s+(\d+) tokens.*?([\d.]+) tokens per second", line)):
            cur.update(decode_ms=float(e.group(1)), decode_tok=int(e.group(2)), decode_rate=float(e.group(3)))
        elif 'POST     "/v1/chat/completions"' in line:
            d = re.search(r"\|\s+([\d.]+)(µs|ms|s)\s+\|", line)
            dur = float(d.group(1)) * {"µs": 1e-6, "ms": 1e-3, "s": 1.0}[d.group(2)] if d else 0.0
            cur.update(end=ts, total_s=dur)
            calls.append(cur)
            cur = {}
    return calls


def build(meta, events, calls):
    zero = next(e for e in events if e["type"] == "task_start")
    wall0 = zero["wall"] - zero["t"]  # session clock -> wall clock

    def at(t: float | None) -> float | None:
        return None if t is None else wall0 + t

    items: list[Item] = []
    spans: list[Span] = []
    task_end = next((e["wall"] for e in events if e["type"] == "run_done"), events[-1]["wall"])
    task = Span("task", zero["wall"], task_end, C_TASK, 0, attrs={"freefall.task": meta["task"]})
    spans.append(task)
    items.append(Item(zero["wall"], [("▶ task started (background mode, element-only)", FG)]))

    turns = {e["turn"]: e for e in events if e["type"] == "turn"}
    dones = {e["turn"]: e for e in events if e["type"] == "turn_done"}
    for n, tr in sorted(turns.items()):
        start = tr["wall"]
        done = dones.get(n)
        end = done["wall"] if done else task_end
        img = "no" if "No screenshot this turn" in tr.get("context", "") else "yes"
        ts = Span(f"turn {n}", start, end, C_MODEL, 1, parent=task.id, attrs={"elements": tr.get("elements"), "image": img})
        spans.append(ts)
        items.append(Item(start, [(f"turn {n} → model", C_MODEL), (f"  {tr.get('elements')} elements listed · screenshot: {img}", DIM)]))
        call = next((c for c in calls if start - 0.5 <= c.get("end", 0) - c.get("total_s", 0) <= end + 0.5), None)
        if call and "prefill_ms" in call:
            c_end = call["end"]
            d_start = c_end - call.get("decode_ms", 0) / 1000
            p_start = d_start - call["prefill_ms"] / 1000
            spans.append(Span("prefill", p_start, d_start, C_PREFILL, 2, parent=ts.id, attrs={"tokens": call["prefill_tok"], "cached": call.get("cached", 0)}))
            spans.append(Span("decode", d_start, c_end, C_DECODE, 2, parent=ts.id, attrs={"tokens": call.get("decode_tok", 0)}))
            items.append(Item(d_start, [
                (f"  prefill {call['prefill_tok']} tok (+{call.get('cached', 0)} cached)", C_PREFILL),
                (f"    {call['prefill_ms']:.0f} ms · {call['prefill_rate']:.0f} tok/s", C_PREFILL),
            ]))
            if done and done.get("ttft_ms"):
                items.append(Item(start + done["ttft_ms"] / 1000, [(f"  first token  +{done['ttft_ms']:.0f} ms", FG)]))
            items.append(Item(c_end, [
                (f"  decode {call.get('decode_tok', 0)} tok · {call.get('decode_ms', 0):.0f} ms · {call.get('decode_rate', 0):.1f} tok/s", C_DECODE),
                (f"  call total {call['total_s'] * 1000:.0f} ms", DIM),
            ]))
        elif done and done.get("ttft_ms"):
            items.append(Item(start + done["ttft_ms"] / 1000, [(f"  first token  +{done['ttft_ms']:.0f} ms", FG)]))
        if done:
            text = [ln for ln in done.get("text", "").splitlines() if ln.strip()][:6]
            items.append(Item(end, [(f"  turn {n} reply complete ({len(text)} lines):", DIM)] + [(f"    {ln[:52]}", FG) for ln in text]))

    for e in events:
        if e["type"] == "rejected":
            items.append(Item(e["wall"], [(f"  ✖ rejected {e.get('raw', '')[:34]}", C_BAD), (f"    {e.get('reason', '')[:56]}", DIM)]))
        if e["type"] != "timing":
            continue
        line_done, disp, resp = at(e.get("line_done_t")), at(e.get("dispatched_t")), at(e.get("app_response_t"))
        err = (e.get("extra") or {}).get("error")
        cmd = e["command"][:44]
        turn_span = next((s for s in spans if s.name == f"turn {e['turn']}"), task)
        if disp and line_done:
            spans.append(Span(f"cmd {cmd}", line_done, disp, C_CMD, 2, parent=turn_span.id, attrs={"error": err or ""}))
        if resp and disp:
            spans.append(Span("app response", disp, resp, C_APP, 3, parent=turn_span.id))
        clocks = e.get("clocks") or {}
        lines = [(f"  ⚡ {cmd}", C_BAD if err else C_CMD)]
        if err:
            lines.append((f"    error: {err[:52]}", C_BAD))
        if clocks:
            # Freefall's clocks: frame age, wait for the first token, the line
            # being written, the safety check, posting it, the app's reaction,
            # the next frame that shows it, and the whole command.
            short = {"observation": "frame", "transport": "1st-tok", "line": "write", "inference": "safety",
                     "dispatch": "post", "app_response": "app", "total": "total"}
            parts = [f"{short.get(k, k[:5])} {v:.0f}" for k, v in clocks.items() if isinstance(v, (int, float)) and k in short]
            lines.append(("    ms: " + " · ".join(parts), DIM))
        if disp:
            items.append(Item(disp, lines))
        if resp and disp:
            items.append(Item(resp, [(f"    app responded +{(resp - disp) * 1000:.0f} ms", C_APP)]))
    rd = next((e for e in events if e["type"] == "run_done"), None)
    if rd:
        items.append(Item(rd["wall"], [(f"■ planner done: {str(rd.get('summary') or rd.get('status'))[:44]}", FG)]))
    items.sort(key=lambda i: i.wall)
    return items, spans, calls


def otlp(spans: list[Span], meta: dict) -> dict:
    trace = secrets.token_hex(16)

    def attr(k, v):
        if isinstance(v, bool):
            return {"key": k, "value": {"boolValue": v}}
        if isinstance(v, int):
            return {"key": k, "value": {"intValue": str(v)}}
        return {"key": k, "value": {"stringValue": str(v)}}

    return {"resourceSpans": [{
        "resource": {"attributes": [attr("service.name", "freefall"), attr("freefall.provider", meta["provider"]), attr("freefall.result", meta["result"])]},
        "scopeSpans": [{"scope": {"name": "freefall.bench"}, "spans": [{
            "traceId": trace, "spanId": s.id, **({"parentSpanId": s.parent} if s.parent else {}),
            "name": s.name, "kind": 1,
            "startTimeUnixNano": str(int(s.start * 1e9)), "endTimeUnixNano": str(int(s.end * 1e9)),
            "attributes": [attr(k, v) for k, v in s.attrs.items() if v is not None],
        } for s in spans]}],
    }]}


def wrap(text: str, width: int) -> list[str]:
    words, out, cur = text.split(), [], ""
    for w in words:
        if len(cur) + len(w) + 1 > width:
            out.append(cur)
            cur = w
        else:
            cur = f"{cur} {w}".strip()
    return out + ([cur] if cur else [])


def frame(now, meta, items, spans, calls, t0, t_end, fonts) -> Image.Image:
    f, fb, fbig, fs = fonts
    im = Image.new("RGB", (PANEL_W, H), BG)
    d = ImageDraw.Draw(im)
    d.line([(0, 0), (0, H)], fill=GRID, width=2)
    d.text((20, 14), "FREEFALL · LIVE METRICS", font=fb, fill=FG)
    d.text((20, 40), meta["provider"].replace("ollama:", "local · "), font=f, fill=C_MODEL)
    for i, ln in enumerate(wrap("task: " + meta["task"], 58)[:2]):
        d.text((20, 62 + i * 20), ln, font=fs, fill=DIM)
    el = max(0.0, now - t0)
    d.text((20, 104), f"t+{el:6.2f} s", font=fbig, fill=FG)
    seen = [c for c in calls if c.get("end", 0) <= now and "prefill_tok" in c]
    tin = sum(c["prefill_tok"] for c in seen)
    cached = sum(c.get("cached", 0) for c in seen)
    tout = sum(c.get("decode_tok", 0) for c in seen)
    pre = sum(c["prefill_tok"] for c in seen) / max(1e-9, sum(c["prefill_ms"] for c in seen) / 1000) if seen else 0
    dec = sum(c.get("decode_tok", 0) for c in seen) / max(1e-9, sum(c.get("decode_ms", 0) for c in seen) / 1000) if seen else 0
    stats = [("calls", f"{len(seen)}"), ("prompt tok", f"{tin}"), ("cached", f"{cached}"), ("out tok", f"{tout}"), ("prefill", f"{pre:.0f}/s"), ("decode", f"{dec:.1f}/s")]
    for i, (k, v) in enumerate(stats):
        x = 300 + (i % 3) * 140
        y = 102 + (i // 3) * 30
        d.text((x, y), k, font=fs, fill=DIM)
        d.text((x, y + 13), v, font=f, fill=FG)
    d.line([(16, 168), (PANEL_W - 16, 168)], fill=GRID)

    # Feed: newest at the bottom; older lines scroll off the top.
    feed_top, feed_bottom, lh = 178, 730, 19
    lines = [ln for it in items if it.wall <= now for ln in it.lines]
    fresh = {id(it) for it in items if now - 0.6 <= it.wall <= now}
    flash = [ln for it in items if id(it) in fresh for ln in it.lines]
    visible = lines[-((feed_bottom - feed_top) // lh):]
    for i, (txt, col) in enumerate(visible):
        y = feed_top + i * lh
        if (txt, col) in flash:
            d.rectangle([12, y - 1, PANEL_W - 12, y + lh - 2], fill=(34, 38, 52))
        d.text((20, y), txt, font=f, fill=col)

    # Trace waterfall (OpenTelemetry-style), drawn up to `now`.
    top = 748
    d.line([(16, top - 8), (PANEL_W - 16, top - 8)], fill=GRID)
    d.text((20, top), "TRACE (OTel spans)", font=fb, fill=FG)
    x0, x1 = 150, PANEL_W - 24
    span_total = max(0.5, t_end - t0)

    def X(w):
        return x0 + (min(max(w, t0), t_end) - t0) / span_total * (x1 - x0)

    for k in range(0, int(span_total) + 1, max(1, int(span_total // 6) or 1)):
        xx = X(t0 + k)
        d.line([(xx, top + 24), (xx, H - 34)], fill=GRID)
        d.text((xx - 6, H - 30), f"{k}s", font=fs, fill=DIM)
    started = [s for s in spans if s.start <= now]
    rows = started[:1] + started[1:][-11:]  # the task, then the newest spans
    for i, s in enumerate(rows):
        y = top + 30 + i * 23
        d.text((20 + 8 * s.depth, y), s.name[:15], font=fs, fill=DIM)
        end = min(s.end, now)
        if end > s.start:
            d.rectangle([X(s.start), y + 2, max(X(s.start) + 2, X(end)), y + 15], fill=s.color)
        dur = (end - s.start) * 1000
        d.text((min(X(end) + 4, PANEL_W - 70), y), f"{dur:.0f}ms", font=fs, fill=DIM)
    d.line([(X(now), top + 24), (X(now), H - 34)], fill=(220, 90, 90))

    if now >= t_end:
        ok = meta["result"] == "pass"
        d.rectangle([12, 690, PANEL_W - 12, 734], fill=(24, 60, 36) if ok else (70, 26, 34))
        d.text((24, 700), f"{'PASS' if ok else 'FAIL'} · {t_end - t0:.1f} s · {meta['final_title'][:34]}", font=fb, fill=C_OK if ok else C_BAD)
    return im


def main() -> int:
    if len(sys.argv) != 2:
        fail("usage: render-metrics.py RUN_DIR")
    run = sys.argv[1]
    meta, events, olog = load(run)
    calls = ollama_calls(olog)
    items, spans, calls = build(meta, events, calls)
    json.dump(otlp(spans, meta), open(os.path.join(run, "trace.otlp.json"), "w"), indent=1)
    dur = float(subprocess.run(
        ["ffprobe", "-v", "error", "-show_entries", "format=duration", "-of", "csv=p=0", os.path.join(run, "browser.mp4")],
        check=True, capture_output=True, text=True).stdout.strip())
    v0, t0, t_end = meta["video_t0"], meta["task_t0"], meta["task_t1"]
    fonts = (ImageFont.truetype(FONT, 14), ImageFont.truetype(FONT_B, 16), ImageFont.truetype(FONT_B, 34), ImageFont.truetype(FONT, 12))
    with tempfile.TemporaryDirectory() as tmp:
        for i in range(int(dur * FPS) + 1):
            frame(v0 + i / FPS, meta, items, spans, calls, t0, t_end, fonts).save(os.path.join(tmp, f"{i:05d}.png"))
        out = os.path.join(run, "review.mp4")
        subprocess.run([
            "ffmpeg", "-v", "error", "-y", "-i", os.path.join(run, "browser.mp4"),
            "-framerate", str(FPS), "-i", os.path.join(tmp, "%05d.png"),
            "-filter_complex", "[0:v]fps=30,scale=1920:1080,setsar=1[b];[1:v]fps=30,setsar=1[p];[b][p]hstack=inputs=2,format=yuv420p[v]",
            "-map", "[v]", "-c:v", "libx264", "-crf", "20", "-preset", "veryfast", "-shortest", out,
        ], check=True)
    print(out)
    return 0


if __name__ == "__main__":
    sys.exit(main())
