"""lina#828 diagnostic only, never merged: prints from a raw suite log and a process sample only the kinds of WebKit
process ends, GPU process starts and exits, and the chat layout test's frame times, each in seconds from the start of
the suite. No path, URL, value of the environment, process id or other text of the raw log is printed."""

import json
import re
import sys
from datetime import datetime

start = float(sys.argv[1])
raw, sample = sys.argv[2], sys.argv[3]
KINDS = {"GPU", "Web", "Network"}
REASONS = {"Unresponsive", "Crash", "IdleExit", "ExceededMemoryLimit", "ExceededCPULimit", "Unknown", "Normal"}
events = []


def rel(epoch):
    return f"+{epoch - start:.3f}s"


def iso(line):
    m = re.match(r"(\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d\.\d+)Z ", line)
    return datetime.fromisoformat(m[1] + "+00:00").timestamp() if m else None


counts = []
pending, kind_of, first_webkit = None, {}, None
for line in open(raw, errors="replace"):
    t = iso(line)
    if "<launching>" in line and t:
        low = line.lower()
        pending = "webkit" if "webkit" in low else "chromium" if "chrom" in low else "other"
        events.append((t, f"BROWSER {pending} launching"))
    m = re.search(r"<launched> pid=(\d+)", line)
    if m:
        kind_of[m[1]] = pending
    m = re.search(r"\[pid=(\d+)\].*<process did exit", line)
    if m and t:
        events.append((t, f"BROWSER {kind_of.get(m[1], 'other')} exited"))
    m = re.match(r"\[(\d+)/(\d+)\] \[([a-z-]+)\]", line)
    if m and m[3] == "layout-webkit" and first_webkit is None:
        first_webkit = f"ORDER first layout-webkit test is {m[1]} of {m[2]}, after {int(m[1]) - 1} tests"
    m = re.search(r"\b(GPU|Web|Network)ProcessProxy::didBecomeUnresponsive", line)
    if m and m[1] in KINDS and t:
        events.append((t, f"PROC kind={m[1]} event=unresponsive"))
    m = re.search(r"\b(gpu|web|network)ProcessExited: reason=(\w+)", line, re.I)
    if m and t:
        kind = m[1].capitalize() if m[1].lower() != "gpu" else "GPU"
        reason = m[2] if m[2] in REASONS else "other"
        events.append((t, f"PROC kind={kind} event=exited reason={reason}"))
    m = re.search(r"DIAG828 (pass|FAIL|LATE|SHOT) (layout-\w+ \d+ (?:dark|light) (?:open|closed)) (\{.*\})", line)
    if m:
        try:
            d = json.loads(m[3])
        except ValueError:
            continue
        at = d.pop("at", None)
        keep = {k: d[k] for k in ("now", "scroll", "jump", "raf", "rafCount", "lastRafBefore") if k in d}
        events.append((at / 1000 if at else start, f"TEST {m[1]} {m[2]} {json.dumps(keep)}"))
    m = re.search(r"TL828 (layout-\w+ \d+ (?:dark|light) (?:open|closed)) (\{.*\})", line)
    if m:
        try:
            d = json.loads(m[2])
        except ValueError:
            continue
        num = lambda v: int(v) if isinstance(v, (int, float)) else None
        marks = {k: num(d.get("marks", {}).get(k)) for k in ("open", "opened", "shot", "shotDone", "jumpSeen")}
        pg = {k: num(d.get("page", {}).get(k)) for k in ("origin", "dcl", "load", "fcp", "firstFrame", "frames")}
        gaps = [[num(a), num(b)] for a, b in d.get("gaps", [])[:12]]
        keep = {"marks": marks, "page": pg, "scrollSent": num(d.get("scrollSent")), "scrollEvent": num(d.get("scrollEvent")), "gaps": gaps}
        events.append((num(d.get("bodyEpoch")) / 1000 if num(d.get("bodyEpoch")) else start, f"TIMELINE {m[1]} ms from the test body {json.dumps(keep)}"))
    m = re.search(r"STYLE828 (layout-\w+ \d+ (?:dark|light) (?:open|closed)) (default|off) (\{.*\})", line)
    if m:
        try:
            d = json.loads(m[3])
        except ValueError:
            continue
        kinds = [k for k in d.get("kinds", []) if k in ("glass", "sidebar", "bottombar", "other")]
        shown = d.get("sample", "") if re.fullmatch(r"[a-z0-9().% ,-]{0,60}", str(d.get("sample", ""))) else "unreadable"
        keep = {"filtered": int(d.get("filtered", -1)), "kinds": kinds, "glassDrawn": int(d.get("glassDrawn", -1)), "sample": shown}
        events.append((t or start, f"STYLE {m[1]} blur={m[2]} {json.dumps(keep)}"))
    m = re.search(r"MINPAGE (\d+) (\{.*\})", line)
    if m:
        try:
            d = json.loads(m[2])
        except ValueError:
            continue
        at = d.pop("at", None)
        keep = {k: d[k] for k in ("arrived", "scroll", "raf", "rafCount", "lastRafBefore") if k in d}
        page_kind = "first page of the browser" if m[1] == "1" else "later page"
        events.append((at / 1000 if at else start, f"MIN page {m[1]} ({page_kind}) {json.dumps(keep)}"))
    m = re.match(r"\s+(\d+) (passed|failed|flaky|skipped)\b", line)
    if m:
        counts.append(f"{m[1]} {m[2]}")

prev, born = set(), {}
for line in open(sample):
    parts = line.split()
    if not parts:
        continue
    t, now = int(parts[0]) / 1000, set(parts[1:])
    for p in now - prev:
        born[p] = t
        events.append((t, "GPUPROC started"))
    for p in prev - now:
        life = t - born.get(p, start)
        events.append((t, f"GPUPROC gone after {life:.1f}s"))
    prev = now

for t, e in sorted(events):
    print(f"{rel(t)} {e}")
print(first_webkit or "ORDER no layout-webkit test seen")
print("SUMMARY " + ", ".join(counts))
print(f"SUMMARY GPU processes seen: {sum(1 for _, e in events if e == 'GPUPROC started')}")
