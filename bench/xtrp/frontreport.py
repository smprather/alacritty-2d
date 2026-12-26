"""The README's chart (SVG, light and dark) and tables from the records of bench/frontpage."""

import argparse
import collections
import glob
import json
import os
import statistics
import sys
from xml.sax.saxutils import escape

BUILDS = ("alacritty", "alacritty-2d", "gnome-terminal")
NAMES = {"alacritty": "Alacritty, software OpenGL", "alacritty-2d": "alacritty-2d", "gnome-terminal": "gnome-terminal"}
PANELS = (("nx", "Over NX", "open-source nxagent, the closest stand-in for NoMachine; 25 ms network round trip included"),
          ("vnc", "Over TigerVNC", "same machine, no network delay"))
# (label, workload, metric, in the chart)
WAITS = (
    ("Type a key, logs ticking in two panes", "tmux-5pane-type", "latency_ms", False),
    ("Type a key while another pane floods", "tmux-5pane-load", "latency_ms", True),
    ("Scroll one line in less", "tmux-5pane-scroll", "latency_ms", True),
    ("Switch the tmux layout", "tmux-layout-switch", "complete_ms", True),
    ("Switch to another tmux window", "tmux-window-switch", "complete_ms", True),
    ("Zoom a pane", "tmux-zoom", "zoom_complete_ms", True),
    ("Unzoom it", "tmux-zoom", "unzoom_complete_ms", False),
    ("Drag a pane border: how far it trails", "tmux-border-drag", "drag_lag_ms", True),
)
NOISE = 0.05
THEMES = {
    "light": dict(surface="#ffffff", ink="#191919", soft="#666666", grid="#dcdcdc",
                  bars={"alacritty": "#f47230", "alacritty-2d": "#257de0", "gnome-terminal": "#00b894"}),
    "dark": dict(surface="#191919", ink="#efefef", soft="#9c9c9c", grid="#383838",
                 bars={"alacritty": "#e76624", "alacritty-2d": "#338ced", "gnome-terminal": "#00a888"}),
}


def load(directory):
    out = collections.defaultdict(list)
    errors = []
    for path in sorted(glob.glob(os.path.join(directory, "*.json"))):
        with open(path) as f:
            r = json.load(f)
        if r["error"]:
            errors.append((r["transport"], r["workload"], r["build"], r["error"].splitlines()[0][:200]))
        else:
            out[r["transport"], r["workload"], r["build"]].append(r["metrics"])
    return out, errors


def value(metrics, name):
    """One run's figure: the median of its samples, or a rate."""
    if name == "term_core":
        return 100 * metrics["term_cpu_s"] / metrics["duration_s"]
    if name == "server_core":
        return 100 * metrics["server_cpu_s"] / metrics["duration_s"]
    if name == "kb_s":
        return metrics["bytes"] / 1e3 / metrics["duration_s"]
    if name == "kb_key":
        return metrics["bytes"] / 1e3 / len(metrics["latency_ms"])
    v = metrics.get(name)
    if isinstance(v, list):
        v = [x for x in v if x is not None]
        return statistics.median(v) if v else None
    return v


def cell(data, transport, workload, build, name):
    """(median, lowest, highest) over the runs, or None."""
    v = [x for x in (value(m, name) for m in data.get((transport, workload, build), [])) if x is not None]
    return (statistics.median(v), min(v), max(v)) if v else None


def number(v):
    return "{:,.0f}".format(v) if v >= 100 else "%.0f" % v if v >= 10 else "%.1f" % v if v >= 1 else "%.2f" % v


def best(cells, sign=-1):
    """The build ahead of every other by more than 5% whose runs do not overlap any other's, or None."""
    have = {b: c for b, c in cells.items() if c}
    if len(have) < 2:
        return None
    order = sorted(have, key=lambda b: -sign * have[b][0])
    first = have[order[0]]
    for other in order[1:]:
        c = have[other]
        apart = first[2] < c[1] if sign < 0 else first[1] > c[2]
        if not apart or abs(first[0] - c[0]) <= NOISE * c[0]:
            return None
    return order[0]


def table(data, transport, rows):
    lines = ["| | " + " | ".join(NAMES[b] for b in BUILDS) + " |", "|---|" + "---:|" * len(BUILDS)]
    for label, workload, name, sign in rows:
        cells = {b: cell(data, transport, workload, b, name) for b in BUILDS}
        winner = best(cells, sign)
        text = [("**%s**" if b == winner else "%s") % number(c[0]) if c else "-" for b, c in cells.items()]
        lines.append("| %s | %s |" % (label, " | ".join(text)))
    return "\n".join(lines)


WAIT_ROWS = tuple((label + " (ms)", w, m, -1) for label, w, m, _ in WAITS)
COST_ROWS = (
    ("Terminal CPU while a pane floods (% of a core)", "tmux-5pane-load", "term_core", -1),
    ("Display server CPU while a pane floods (% of a core)", "tmux-5pane-load", "server_core", -1),
    ("Data sent while a pane floods (kB/s)", "tmux-5pane-load", "kb_s", -1),
    ("Data sent per layout switch (kB)", "tmux-layout-switch", "kb_key", -1),
    ("`cat` a 60 MB file (MB/s, more is better)", "bulk-ascii", "throughput_mb_s", 1),
    ("The same in one half of tmux (MB/s, more is better)", "tmux-bulk-split", "throughput_mb_s", 1),
    ("2,000 scroll steps in nvim (s)", "nvim-scroll", "total_s", -1),
    ("Window on screen after start (ms)", "tmux-5pane-type", "startup_ms", -1),
    ("Memory (MB)", "tmux-5pane-load", "rss_mb", -1),
)


def _scale(top):
    for step in (5, 10, 20, 25, 50, 100, 200, 250, 500, 1000):
        if top / step <= 5:
            return step, step * int(-(-top // step))
    raise ValueError(top)


def svg(data, theme):
    t = THEMES[theme]
    width, left, right = 600, 12, 52
    bar, gap, head, between = 13, 2, 21, 13
    plot = width - left - right
    y, out = 26, []

    def text(x, y, s, size=14, fill="ink", weight=400, anchor="start"):
        out.append('<text x="%.1f" y="%.1f" font-size="%d" font-weight="%d" fill="%s" text-anchor="%s">%s</text>'
                   % (x, y, size, weight, t[fill], anchor, escape(s)))

    text(left, y, "Time from key to screen in a five or six pane tmux", 18, weight=600)
    y += 21
    text(left, y, "Milliseconds, median; shorter is better. No GPU. Same font, cells and antialiasing.", 13, "soft")
    y += 24
    x = left
    for b in ("alacritty", "gnome-terminal", "alacritty-2d"):
        out.append('<rect x="%d" y="%d" width="12" height="12" rx="3" fill="%s"/>' % (x, y - 11, t["bars"][b]))
        text(x + 18, y, NAMES[b], 14)
        x += 18 + 7.4 * len(NAMES[b]) + 22
    y += 14
    for transport, title, note in PANELS:
        y += 22
        text(left, y, title, 16, weight=600)
        y += 18
        text(left, y, note, 12, "soft")
        y += 12
        rows = [(label, {b: cell(data, transport, w, b, m) for b in BUILDS}) for label, w, m, shown in WAITS if shown]
        step, top = _scale(max(c[0] for _, cells in rows for c in cells.values() if c))
        y0 = y
        y1 = y + len(rows) * (head + 3 * bar + 2 * gap + between) - between + 4
        for tick in range(0, top + 1, step):
            gx = left + plot * tick / top
            out.append('<line x1="%.1f" x2="%.1f" y1="%d" y2="%d" stroke="%s" stroke-width="1"/>' % (gx, gx, y0, y1, t["grid"]))
            text(gx, y1 + 15, "{:,}".format(tick), 12, "soft", anchor="middle" if tick else "start")
        for label, cells in rows:
            out.append('<rect x="%d" y="%d" width="%.0f" height="17" fill="%s"/>' % (left + 1, y + 3, 7.1 * len(label) + 6, t["surface"]))
            text(left + 4, y + 16, label, 14)
            y += head
            for b in ("alacritty", "gnome-terminal", "alacritty-2d"):
                c = cells[b]
                w = max(2.0, plot * c[0] / top)
                r = min(4.0, w / 2)
                out.append('<path d="M%d %dh%.1fa%.1f %.1f 0 0 1 %.1f %.1fv%.1fa%.1f %.1f 0 0 1 -%.1f %.1fh-%.1fz" fill="%s"/>'
                           % (left, y, w - r, r, r, r, r, bar - 2 * r, r, r, r, r, w - r, t["bars"][b]))
                label_x = left + w + 5
                out.append('<rect x="%.1f" y="%d" width="%d" height="%d" fill="%s"/>'
                           % (label_x - 2, y, 7 * len(number(c[0])) + 5, bar, t["surface"]))
                text(label_x, y + bar - 2, number(c[0]), 12, weight=600 if b == "alacritty-2d" else 400)
                y += bar + gap
            y += between - gap
        y = y1 + 24
    height = y + 2
    return ('<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 %d %d" width="%d" height="%d" role="img" '
            'aria-label="Bar chart: time from key to screen for three terminals; the numbers are in the table below it" '
            'font-family="system-ui, -apple-system, Segoe UI, Helvetica, Arial, sans-serif">\n'
            '<rect width="100%%" height="100%%" rx="6" fill="%s"/>\n%s\n</svg>\n'
            % (width, height, width, height, t["surface"], "\n".join(out)))


def main(argv=None):
    parser = argparse.ArgumentParser(prog="bench/frontpage-report", description=__doc__)
    parser.add_argument("records")
    parser.add_argument("--out", required=True, help="directory for terminals-light.svg, terminals-dark.svg, tables.md")
    args = parser.parse_args(argv)
    data, errors = load(args.records)
    os.makedirs(args.out, exist_ok=True)
    for theme in THEMES:
        with open(os.path.join(args.out, "terminals-%s.svg" % theme), "w") as f:
            f.write(svg(data, theme))
    lines = []
    for transport, title, note in PANELS:
        lines += ["### %s" % title, "", note[0].upper() + note[1:] + ".", "", table(data, transport, WAIT_ROWS + COST_ROWS), ""]
        lines += ["<details><summary>Lowest and highest of the runs</summary>", ""]
        lines += ["| | " + " | ".join(NAMES[b] for b in BUILDS) + " |", "|---|" + "---:|" * len(BUILDS)]
        for label, w, m, _ in WAIT_ROWS + COST_ROWS:
            cells = [cell(data, transport, w, b, m) for b in BUILDS]
            lines.append("| %s | %s |" % (label, " | ".join("%s to %s" % (number(c[1]), number(c[2])) if c else "-" for c in cells)))
        lines += ["", "</details>", ""]
    counts = sorted({len(v) for v in data.values()})
    lines += ["Runs per figure: %s. Failed runs: %d." % (", ".join(map(str, counts)), len(errors))]
    lines += ["- %s %s %s: %s" % e for e in errors]
    missed = {k: sum(m.get("missed") or 0 for m in v) for k, v in data.items()}
    lines += ["- %s %s %s: %d keys without a visible answer" % (k + (n,)) for k, n in sorted(missed.items()) if n]
    with open(os.path.join(args.out, "tables.md"), "w") as f:
        f.write("\n".join(lines) + "\n")
    print("\n".join(lines))
    return 0


if __name__ == "__main__":
    sys.exit(main())
