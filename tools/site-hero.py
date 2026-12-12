#!/usr/bin/env python3
"""Write the website hero's recorder strip from a real `gpuviewer demo` recording.

The strip on docs/index.html is never drawn by hand: this reads the demo's history db
(simulated GPUs, the app's real narration engine), takes 15 minutes of GPU0 at 10 s
detail plus every event GPU0 narrated in them, and writes them between the
`hero-data` markers in docs/index.html, together with the static (no-JavaScript)
read-back of the moment the playhead opens on.

    XDG_DATA_HOME=/tmp/gpv-demo gpuviewer demo --seed-only
    python3 tools/site-hero.py /tmp/gpv-demo/gpuviewer/history-demo.db

stdlib only. The window starts at the first 10 s bucket of the demo's busiest stretch
(the most distinct event kinds); the demo's clock is fixed, so a re-run reproduces it.
"""
import datetime
import html
import json
import pathlib
import re
import sqlite3
import sys

DEVICE = "mock:0000:01:00.0"
SPAN_S = 15 * 60
OPENS_AT_S = 670  # where the playhead starts: just after the "likely full in ~5 min" line
STORY_WINDOW_S = 90  # the read-back shows what was narrated in the 90 s before the playhead


def main(db_path: str) -> None:
    c = sqlite3.connect(f"file:{db_path}?mode=ro", uri=True)
    lo, hi = c.execute(
        "select min(bucket_ms), max(bucket_ms) from samples_10s where device_id=?", (DEVICE,)
    ).fetchone()
    best = None
    for start in range(lo, hi - SPAN_S * 1000, 5 * 60_000):
        kinds = {
            k
            for (k,) in c.execute(
                "select kind from events where device_id=? and ts_ms between ? and ?",
                (DEVICE, start, start + SPAN_S * 1000),
            )
        }
        if best is None or len(kinds) > best[0]:
            best = (len(kinds), start)
    start = best[1]
    end = start + SPAN_S * 1000
    total = c.execute("select mem_total_bytes from devices where device_id=?", (DEVICE,)).fetchone()[0]
    samples = [
        [
            (b - start) // 1000,
            None if u is None else round(u, 1),
            None if m is None else round(100 * m / total, 1),
            None if t is None else round(t),
            None if p is None else round(p / 1000),
            clk,
        ]
        for b, u, m, t, p, clk in c.execute(
            "select bucket_ms, util_avg, mem_avg, temp_avg_c, power_avg_mw, sm_clock_min "
            "from samples_10s where device_id=? and bucket_ms between ? and ? order by bucket_ms",
            (DEVICE, start, end),
        )
    ]
    events = [
        [(ts - start) // 1000, kind, conf, title, evidence or ""]
        for ts, kind, conf, title, evidence in c.execute(
            "select ts_ms, kind, confidence, title, evidence from events "
            "where device_id=? and ts_ms between ? and ? order by ts_ms",
            (DEVICE, start, end),
        )
    ]
    data = {"t0": start, "span": SPAN_S * 1000, "opens": OPENS_AT_S, "s": samples, "e": events}

    clock = lambda s: datetime.datetime.fromtimestamp(start / 1000 + s, datetime.UTC).strftime("%H:%M:%S")
    near = min(samples, key=lambda r: abs(r[0] - OPENS_AT_S))
    fmt = lambda v, u: "—" if v is None else f"{v}{u}"
    vals = (
        f"<span>util {fmt(None if near[1] is None else round(near[1]), '%')}</span>"
        f"<span>VRAM {fmt(near[2], '%')}</span>"
        f"<span>{fmt(near[3], '°C')} · {fmt(near[4], ' W')}</span>"
        f"<span>clock {fmt(near[5], ' MHz')}</span>"
    )
    recent = [e for e in events if e[0] <= OPENS_AT_S and OPENS_AT_S - e[0] <= STORY_WINDOW_S][::-1][:3]
    story = "".join(
        f'<div class="story-line"><span class="tag {e[2]}">{e[2].upper()}</span><div>'
        f'<span>{html.escape(e[3])}</span><span class="ev">{html.escape(e[4])}</span></div></div>'
        for e in recent
    )

    site = pathlib.Path(__file__).resolve().parent.parent / "docs" / "index.html"
    page = site.read_text()
    blob = "window.HERO=" + json.dumps(data, separators=(",", ":"), ensure_ascii=False) + ";"
    page, n = re.subn(r"(/\* hero-data:begin \*/\n).*?(\n/\* hero-data:end \*/)", lambda m: m.group(1) + blob + m.group(2), page, flags=re.S)
    assert n == 1, "hero-data markers not found"
    for elem, content in (("r-when", clock(OPENS_AT_S)), ("r-vals", vals), ("r-story", story)):
        page, n = re.subn(rf'(id="{elem}">).*?(</div>\n)', lambda m: m.group(1) + content + m.group(2), page, count=1, flags=re.S)
        assert n == 1, f"#{elem} not found"
    site.write_text(page)
    print(f"wrote {len(samples)} samples and {len(events)} events from {clock(0)} UTC into {site}")


if __name__ == "__main__":
    if len(sys.argv) != 2:
        sys.exit(__doc__)
    main(sys.argv[1])
