"""The bake-off: every build that exists, interleaved in one run, summarised in one markdown table per
metric with a column per build. bench/bakeoff is the command; bench/BAKEOFF.md says what compares.

The best value of a row is bold only when it beats the next build by more than the noise (NOISE_PCT,
or either build's run-to-run spread) and the metric compares like with like between those terminals.
"""

import argparse
import collections
import contextlib
import json
import os
import shutil
import subprocess
import sys
import tempfile
import time

from xtrp import platform, report, runner, workloads, xlat
from xtrp.display import XServer
from xtrp.metrics import summarize
from xtrp.model import RunKey, load_builds, load_records
from xtrp.terminal import Terminal

_REPO = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
BUILDS = ("xfce-vte084", "xfce-vte084-opt", "alacritty-cpu")
GL_BUILD = "alacritty-gl"
NOISE_PCT = 5.0
BUSY_LIMIT = 0.10               # fraction of all CPUs other processes may use before a warning
ECHO_WORKLOADS = ("tmux-5pane-type", "tmux-5pane-scroll", "tmux-layout-switch", "tmux-zoom", "shell-echo",
                  "nvim-type")
# tmux-zoom reports zoom and unzoom apart; the run's totals would add the two together
ZOOM_MIXED = ("term_cpu_s", "xserver_cpu_s", "vnc_bytes", "vnc_copyrect_area", "damage_area_px", "x11_bytes",
              "x11_requests", "x11_replies")
ECHO_SAMPLES = 40

# (title, metric, statistic of a run's samples, sign (+1 more is better, -1 less, 0 never marked),
#  comparable between different terminals, note)
Row = collections.namedtuple("Row", "title metric stat sign cross note")


def _zoom_rows(action):
    name, m = action.upper(), action + "_"
    first = "the first paint is tmux's, before the program in the pane has redrawn; not marked between terminals"
    return (
        Row(name + " first damage, median (ms)", m + "latency_ms", "median", -1, False, first),
        Row(name + " first damage, p90 (ms)", m + "latency_ms", "p90", -1, False, ""),
        Row(name + " screen complete, median (ms)", m + "complete_ms", "median", -1, True,
            "prefix z to the last paint, the program's redraw after SIGWINCH included"),
        Row(name + " screen complete, p90 (ms)", m + "complete_ms", "p90", -1, True, ""),
        Row(name + " screen complete, the narrow pane, median (ms)", m + "narrow_complete_ms", "median", -1, True,
            ""),
        Row(name + " screen complete, the large pane, median (ms)", m + "large_complete_ms", "median", -1, True,
            ""),
        Row(name + " to the program's SIGWINCH, median (ms)", m + "winch_ms", "median", 0, True,
            "key through terminal and tmux to the program: the part no paint can precede; never marked"),
        Row(name + " terminal CPU per toggle, median (ms)", m + "term_cpu_ms", "median", -1, True, ""),
        Row(name + " X server CPU per toggle, median (ms)", m + "xserver_cpu_ms", "median", -1, True, ""),
        Row(name + " VNC bytes per toggle, median", m + "vnc_bytes", "median", -1, True, ""),
        Row(name + " X11 bytes per toggle, median", m + "x11_bytes", "median", -1, True, ""))


ROWS = (
    Row("Latency, median (ms): key to first damage", "latency_ms", "median", -1, True, ""),
    Row("Latency, p90 (ms)", "latency_ms", "p90", -1, True, ""),
    Row("Screen complete, median (ms): key to last paint", "complete_ms", "median", -1, True,
        "a page scroll, or a whole tmux layout switch"),
    Row("Screen complete, p90 (ms)", "complete_ms", "p90", -1, True, ""),
) + _zoom_rows("zoom") + _zoom_rows("unzoom") + (
    Row("Border drag lag, median (ms): last mouse move to last paint", "drag_lag_ms", "median", -1, True,
        "a 20-cell drag of a tmux pane border at 60 moves a second"),
    Row("Frames shown during a border drag (of 20 moves)", "drag_paints", "median", 0, True,
        "separate paints; never marked"),
    Row("End-to-end latency, median (ms): key to first VNC update", "e2e_latency_ms", "median", -1, True, ""),
    Row("Throughput (MB/s)", "throughput_mb_s", "median", 1, True, ""),
    Row("Time to finish, output plus drain (s)", "total_s", "median", -1, True,
        "fullscreen-redraw runs for a fixed time, so only its drain can differ"),
    Row("Redraw frames written", "frames", "median", 1, True, ""),
    Row("Terminal CPU (s)", "term_cpu_s", "median", -1, True, ""),
    Row("X server CPU (s)", "xserver_cpu_s", "median", -1, True, ""),
    Row("VNC bytes", "vnc_bytes", "median", -1, True, ""),
    Row("VNC CopyRect area (px)", "vnc_copyrect_area", "median", 0, True,
        "how much was scrolled by copying; a means, not a goal, so never marked"),
    Row("Damage area (px)", "damage_area_px", "median", -1, False,
        "what each toolkit declares, not what changed; never marked for bulk output"),
    Row("X11 bytes, both directions", "x11_bytes", "median", -1, True, ""),
    Row("X11 requests", "x11_requests", "median", -1, False, "counts how each toolkit splits its work"),
    Row("X11 replies (round trips)", "x11_replies", "median", -1, False, "see the note on requests"),
    Row("Start-up time to a mapped window (ms)", "startup_ms", "median", -1, False,
        "a mapped window, not the first text"),
    Row("Resident memory at the end of the run (MiB)", "rss_mb", "median", -1, True, ""),
    Row("Keys followed by a second paint (of 40)", "latency_multi_paint", "median", 0, False,
        "above 0, that cell's latency may time only part of the update"),
)


def available(registry, names):
    """(names whose binary can be run, [(name, path)] of the others)."""
    present, missing = [], []
    for name in names:
        path = registry[name].exec_path
        if os.path.isfile(path) and os.access(path, os.X_OK):
            present.append(name)
        else:
            missing.append((name, path))
    return present, missing


def _busy_fraction(seconds=3.0):
    def read():
        with open("/proc/stat") as f:
            values = [int(v) for v in f.readline().split()[1:]]
        return sum(values[:8]), values[3] + values[4]          # total; idle + iowait
    total0, idle0 = read()
    time.sleep(seconds)
    total1, idle1 = read()
    return 1.0 - (idle1 - idle0) / float(max(1, total1 - total0))


def machine_load(seconds=3.0):
    return {"busy": _busy_fraction(seconds), "loadavg": list(os.getloadavg()), "cpus": os.cpu_count()}


def is_busy(load):
    """CPU use measured just now. The load average is shown but not judged: it still counts work that
    has ended."""
    return load["busy"] > BUSY_LIMIT


def _load_text(load):
    return "%.0f%% of %s CPUs busy, load average %.2f %.2f %.2f" % (
        (100 * load["busy"], load["cpus"]) + tuple(load["loadavg"]))


def _git(path, *args):
    try:
        r = subprocess.run(["git", "-C", path] + list(args), stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
                           universal_newlines=True, timeout=30)
    except (OSError, subprocess.TimeoutExpired):
        return None
    return r.stdout.strip() if r.returncode == 0 else None


def commit_of(path):
    """"<short commit>" (with "+changes" for a modified checkout) of the checkout holding `path`."""
    commit = _git(path, "rev-parse", "--short=12", "HEAD")
    if commit is None:
        return None
    changed = _git(path, "status", "--porcelain", "--untracked-files=no")
    return commit + ("+changes" if changed else "")


def provenance(build):
    """What is known about where a build's binary came from."""
    out = {"exec": build.exec_path, "built": None, "commit": None, "source": None}
    try:
        out["built"] = time.strftime("%Y-%m-%d %H:%M", time.localtime(os.path.getmtime(build.exec_path)))
    except OSError:
        return out
    info_path = os.path.join(os.path.dirname(os.path.dirname(build.exec_path)), "bake-info.json")
    if os.path.isfile(info_path):                   # written by bench/build-bakeoff
        with open(info_path) as f:
            info = json.load(f)
        git = info.get("vte_git") or {}
        out["source"] = info.get("vte_source")
        out["commit"] = git.get("commit") and git["commit"][:12] + ("+changes" if git.get("dirty") else "")
        out["compiler"] = info.get("cxx")
    elif build.kind == "alacritty":
        directory = os.path.dirname(os.path.realpath(build.exec_path))
        out["source"] = _git(directory, "rev-parse", "--show-toplevel")
        out["commit"] = commit_of(directory)
    return out


# --------------------------------------------------------------------------- summary


def _value(metrics, row):
    if row.metric == "x11_bytes":
        parts = [metrics.get("x11_c2s_bytes"), metrics.get("x11_s2c_bytes")]
        return None if None in parts else sum(parts)
    value = metrics.get(row.metric)
    if isinstance(value, list):
        return summarize(value)[row.stat]
    return value


def collect(records, row):
    """{(display, rtt, workload): {build: summarize() over the runs}} for one row of ROWS."""
    values = collections.OrderedDict()
    for r in records:
        if r["flags"].get("errors"):
            continue
        k = r["key"]
        if row.metric == "throughput_mb_s" and k["workload"] == "fullscreen-redraw":
            continue                          # output is paced at 60 frames a second
        if k["workload"] == "tmux-zoom" and row.metric in ZOOM_MIXED:
            continue
        value = _value(r["metrics"], row)
        if value is None:
            continue
        cell = values.setdefault((k["display_kind"], k["rtt_ms"], k["workload"]), {})
        cell.setdefault(k["build"], []).append(value)
    return collections.OrderedDict((key, {b: summarize(v) for b, v in cell.items()})
                                   for key, cell in values.items())


def best_build(cell, sign):
    """The build that beats every other by more than the noise, or None."""
    if sign == 0 or len(cell) < 2:
        return None
    order = sorted(cell, key=lambda b: -sign * cell[b]["median"])
    first, second = cell[order[0]], cell[order[1]]
    gap = abs(first["median"] - second["median"])
    noise = max(NOISE_PCT / 100.0 * abs(second["median"]), first["p90"] - first["p10"],
                second["p90"] - second["p10"])
    return order[0] if gap > noise else None


def sign_for(row, workload, kinds, multi_paint):
    """row.sign, or 0 where the row's builds do not compare on it."""
    if len(kinds) > 1:
        if not row.cross:
            return 0
        # a damage-timed latency is only the same event in both when each key painted once
        if row.metric == "latency_ms" and workload != "tmux-type-load" and multi_paint:
            return 0
    if row.metric == "damage_area_px" and report.direction(row.metric, workload) == 0:
        return 0
    return row.sign


def _number(v):
    if abs(v) >= 1000:
        return "{:,.0f}".format(v)
    return "%.3g" % v


def _failures(records, builds):
    lines = []
    for build in builds:
        bad = [r for r in records if r["key"]["build"] == build and r["flags"].get("errors")]
        for r in bad:
            lines.append("- **%s failed** %s %s: %s" % (build, r["key"]["display_kind"], r["key"]["workload"],
                                                     r["flags"]["errors"][0].replace("\n", " ")[:300]))
        drains = sum(1 for r in records if r["key"]["build"] == build and r["flags"].get("drain_timeout"))
        if drains:
            lines.append("- %s: %d runs hit the drain time limit" % (build, drains))
    return lines


def _terminal_lines(records, builds, meta):
    lines = ["| | " + " | ".join(builds) + " |", "|---|" + "---|" * len(builds)]
    facts = collections.OrderedDict((n, []) for n in ("version", "VTE", "GTK", "renderer", "source commit",
                                                      "built", "binary sha1", "cells (large)",
                                                      "cells (small)", "window px (large)"))
    for build in builds:
        mine = [r for r in records if r["key"]["build"] == build and r.get("terminal") and not r["flags"].get("errors")]
        term = mine[0]["terminal"] if mine else {}
        info = (meta.get("builds") or {}).get(build, {})

        def seen(field, size):
            found = sorted({"x".join(str(n) for n in r["geometry"][field]) for r in mine
                            if r["key"]["size"] == size and r.get("geometry") and r["geometry"].get(field)})
            return ", ".join(found)
        for name, value in (("version", term.get("version")), ("VTE", term.get("vte")), ("GTK", term.get("gtk")),
                            ("renderer", " / ".join(p for p in (term.get("renderer"), term.get("text_renderer")) if p)),
                            ("source commit", info.get("commit")), ("built", info.get("built")),
                            ("binary sha1", (term.get("sha1") or "")[:12]), ("cells (large)", seen("cells", "large")),
                            ("cells (small)", seen("cells", "small")),
                            ("window px (large)", seen("window_px", "large"))):
            facts[name].append(value or "-")
    for name, values in facts.items():
        if any(v != "-" for v in values):
            lines.append("| %s | %s |" % (name, " | ".join(values)))
    return lines


def _cells(row, key, cell, builds, kinds, multi):
    painted_twice = any(s["median"] for s in multi.get(key, {}).values())
    best = best_build(cell, sign_for(row, key[2], {kinds.get(b) for b in cell}, painted_twice))
    out = []
    for b in builds:
        text = _number(cell[b]["median"]) if b in cell else "-"
        out.append("**%s**" % text if b == best else text)
    return " | ".join(out)


# The rows that matter most for daily use, gathered at the top of each display setup.
HEADLINE_METRICS = (("tmux-5pane-type", "latency_ms"), ("tmux-5pane-load", "latency_ms"),
                    ("tmux-5pane-load", "term_cpu_s"), ("tmux-5pane-load", "x11_bytes"),
                    ("tmux-5pane-load", "vnc_bytes"), ("tmux-5pane-scroll", "complete_ms"),
                    ("tmux-5pane-scroll", "term_cpu_s"), ("tmux-layout-switch", "complete_ms"),
                    ("tmux-layout-switch", "term_cpu_s"), ("tmux-layout-switch", "x11_bytes"),
                    ("tmux-layout-switch", "vnc_bytes")) + tuple(
    ("tmux-zoom", "%s_%s" % (action, metric), stat) for action in ("zoom", "unzoom")
    for metric, stat in (("latency_ms", "median"), ("latency_ms", "p90"), ("complete_ms", "median"),
                         ("complete_ms", "p90"), ("term_cpu_ms", "median"), ("xserver_cpu_ms", "median"),
                         ("vnc_bytes", "median"), ("x11_bytes", "median"))) + (
                    ("tmux-border-drag", "drag_lag_ms"), ("tmux-border-drag", "term_cpu_s"),
                    ("tmux-border-drag", "x11_bytes"), ("tmux-border-drag", "vnc_bytes"))


def _headline(data, display, rtt, builds, kinds, multi):
    lines = []
    for workload, metric, *stat in HEADLINE_METRICS:
        row, table = next((row, table) for row, table in data
                          if row.metric == metric and row.stat == (stat[0] if stat else "median"))
        cell = table.get((display, rtt, workload))
        if cell:
            lines.append("| %s: %s | %s |" % (workload, row.title.split(":")[0], _cells(
                row, (display, rtt, workload), cell, builds, kinds, multi)))
    if not lines:
        return []
    return (["### Many panes: the headline", "", "| | " + " | ".join(builds) + " |",
             "|---|" + "---:|" * len(builds)] + lines + [""])


def _order(record):
    """Records come in file-name order: put them in the preset's, the many-pane workloads first."""
    key, names = record["key"], runner.BAKEOFF_WORKLOADS
    workload = key["workload"]
    return (key["display_kind"], names.index(workload) if workload in names else len(names), workload)


def render_summary(records, builds, meta):
    records = sorted(records, key=_order)
    kinds = {}
    for r in records:
        if r.get("terminal"):
            kinds[r["key"]["build"]] = r["terminal"]["kind"]
    lines = ["# Bake-off", ""]
    for warning in meta.get("warnings", []):
        lines.append("> **WARNING: %s**" % warning)
    if meta.get("warnings"):
        lines.append("")
    lines += ["Preset `%s`, %d records, harness commit %s, %s." % (
        meta.get("preset"), len(records), meta.get("harness_commit"), meta.get("started")), ""]
    for label in ("load_before", "load_after"):
        if meta.get(label):
            lines.append("Machine %s the run: %s." % (label.split("_")[1], _load_text(meta[label])))
    for name, path in meta.get("skipped", []):
        lines.append("Skipped `%s`: no binary at `%s`." % (name, path))
    lines += [""] + _terminal_lines(records, builds, meta) + [""]
    lines += ["**Bold** is the best of a row, marked only when it beats the next build by more than %g%% and "
              "more than either build's run-to-run spread, and only where the terminals compare "
              "(bench/BAKEOFF.md)." % NOISE_PCT, ""]
    failures = _failures(records, builds)
    if failures:
        lines += ["## Failures", ""] + failures + [""]

    data = [(row, collect(records, row)) for row in ROWS]
    multi = collect(records, ROWS[-1])
    displays = []
    for r in records:
        d = (r["key"]["display_kind"], r["key"]["rtt_ms"])
        if d not in displays:
            displays.append(d)
    for display, rtt in displays:
        lines += ["## %s%s" % (display, "" if rtt is None else " (rtt %s ms)" % rtt), ""]
        lines += _headline(data, display, rtt, builds, kinds, multi)
        for row, table in data:
            mine = [(key[2], cell) for key, cell in table.items() if key[:2] == (display, rtt)]
            if not mine:
                continue
            lines += ["### %s" % row.title, ""]
            if row.note:
                lines += [row.note[0].upper() + row.note[1:] + ".", ""]
            lines += ["| workload | " + " | ".join(builds) + " |", "|---|" + "---:|" * len(builds)]
            for workload, cell in mine:
                lines.append("| %s | %s |" % (workload, _cells(row, (display, rtt, workload), cell, builds,
                                                              kinds, multi)))
            lines.append("")
    return "\n".join(lines)


# --------------------------------------------------------------------------- echo check


def _check_zoom(xs, term, ctx, area, progress):
    """check_echo for tmux-zoom: also, is the screen at the end of each toggle's window the final one?
    It must stay as it is for 0.7 s more, and be the same every time the same pane is in the same state
    (the split view from before the first zoom included), the zoomed view differing from it."""
    path = os.path.join(ctx.workdir, "shot.ppm")

    def shot():
        xlat.shot(xs.display, term.window, path)
        with open(path, "rb") as f:
            return f.read()

    panes = runner.zoom_panes(ctx)
    states, counts, overshoot = {}, collections.Counter(), []
    for name in ("narrow", "large"):
        runner._tmux(ctx, "select-pane", "-t", panes[name])
        time.sleep(1.0)
        states[name, "unzoom"] = shot()
        for t in runner.zoom_toggles(xs.display, term.window, ctx, blocks=[name], after=shot, region=area,
                                     verify_pixels=True, verify_last=True):
            time.sleep(0.7)
            wrong = shot() != t["after"] or states.setdefault((name, t["action"]), t["after"]) != t["after"]
            wrong = wrong or states[name, "unzoom"] == states.get((name, "zoom"))
            counts.update(keys=1, seen=1, unchanged_first=1 if t["unchanged"] else 0,
                          later_paints=1 if t["paints"] > 1 else 0, wrong_final=1 if wrong else 0)
            overshoot.append(t["done_ms"] - t["changed_ms"])
    progress("tmux-zoom: screen complete came %.1f ms (median; worst %.1f) after the last pixel change"
             % (summarize(overshoot)["median"], max(overshoot)))
    return {k: counts[k] for k in ("keys", "seen", "unchanged_first", "later_paints", "wrong_final")}


def check_echo(registry, builds, progress=lambda line: None, names=ECHO_WORKLOADS):
    """Does latency_ms time a visible change in each build? For each typing workload, pixel-check the
    whole window after every damage: [(build, workload, {...counts})]. Not a timing run."""
    out = []
    block_size = "large"
    with XServer("xvfb") as xs:
        for name in builds:
            for wl_name in names:
                wl = workloads.WORKLOADS[wl_name]
                with contextlib.ExitStack() as stack:
                    workdir = tempfile.mkdtemp(prefix="xtrp-echo-")
                    stack.callback(shutil.rmtree, workdir, True)
                    ctx = workloads.WorkloadCtx(os.path.join(workdir, "status.jsonl"), workdir)
                    stack.callback(workloads.cleanup, ctx)
                    term = Terminal(registry[name], xs.display, block_size, "dejavu", wl.command(ctx), workdir)
                    stack.callback(term.stop)
                    term.start()
                    xlat.focus(xs.display, term.window)
                    time.sleep(3.0)
                    if wl.load:                       # the logs tick during the check, as in a run
                        open(ctx.go_path, "w").close()
                    g, term_cells = xlat.geometry(xs.display, term.window), term.cells()
                    # with output ticking elsewhere, only the typing pane's own area says anything
                    area = (0, 0, g["width"], g["height"])
                    if wl.region:
                        cols, rows = term_cells
                        area = runner._region_px(wl.region, {"window_px": [g["width"], g["height"]],
                                                             "cells": [cols, rows]})
                    if wl.kind == "zoom":
                        counts = _check_zoom(xs, term, ctx, area, progress)
                        out.append((name, wl_name, counts))
                        progress("%s %s: %s" % (name, wl_name, counts))
                        continue
                    samples = xlat.latency(xs.display, term.window, ECHO_SAMPLES, 300, detail=True,
                                           region=area, verify_pixels=True)
                seen = [s for s in samples if s["ms"] is not None]
                counts = {"keys": len(samples), "seen": len(seen),
                          "unchanged_first": sum(1 for s in seen if s["unchanged"]),
                          "later_paints": sum(1 for s in seen if s["paints"] > 1)}
                out.append((name, wl_name, counts))
                progress("%s %s: %s" % (name, wl_name, counts))
    return out


# --------------------------------------------------------------------------- command


def _say(line):
    sys.stderr.write(line + "\n")
    sys.stderr.flush()


def main(argv=None):
    parser = argparse.ArgumentParser(prog="bench/bakeoff", description=__doc__.split("\n")[0])
    parser.add_argument("preset", nargs="?", default="bakeoff", help="bakeoff (default) or bakeoff-smoke")
    parser.add_argument("--gl", action="store_true", help="also run alacritty-gl")
    parser.add_argument("--out", help="output directory (default results/raw/<time>-bakeoff)")
    parser.add_argument("--iterations", type=int, help="runs per configuration (rounded up to even)")
    parser.add_argument("--builds", help="alternative builds.json")
    parser.add_argument("--build", action="append", help="run this build instead of the usual ones (repeatable)")
    parser.add_argument("--workload", action="append",
                        help="run only this workload, with the preset's displays (repeatable)")
    parser.add_argument("--report", metavar="DIR", help="only rewrite the summary of an earlier run")
    parser.add_argument("--check-echo", action="store_true",
                        help="instead of measuring, check that latency times a visible change")
    args = parser.parse_args(argv)
    # The terminals inherit LANG; without one, tmux would draw its borders and text without UTF-8.
    if not os.environ.get("LANG", "").upper().endswith(("UTF-8", "UTF8")):
        os.environ["LANG"] = "C.UTF-8"
    if args.preset not in runner.PRESETS:
        parser.error("unknown preset %s" % args.preset)

    if args.report:
        with open(os.path.join(args.report, "bakeoff-meta")) as f:
            meta = json.load(f)
        return _write_summary(args.report, meta)

    registry = load_builds(args.builds)
    for kind, given, known in (("build", args.build, registry), ("workload", args.workload, workloads.WORKLOADS)):
        for name in given or ():
            if name not in known:
                parser.error("unknown %s %s (there are: %s)" % (kind, name, ", ".join(known)))
    names = list(collections.OrderedDict.fromkeys((args.build or list(BUILDS)) + ([GL_BUILD] if args.gl else [])))
    builds, missing = available(registry, names)
    for name, path in missing:
        _say("skipped %s: no binary at %s" % (name, path))
    if not builds:
        _say("nothing to run; build one first: bench/build-bakeoff vte vte084")
        return 2
    if args.check_echo:
        echo = [w for w in ECHO_WORKLOADS if not args.workload or w in args.workload]
        if not echo:
            parser.error("--check-echo covers only %s" % ", ".join(ECHO_WORKLOADS))
        print("| build | workload | keys | seen | first damage changed nothing | second paint | "
              "wrong final screen |")
        print("|---|---|---:|---:|---:|---:|---:|")
        for name, wl, c in check_echo(registry, builds, _say, echo):
            print("| %s | %s | %d | %d | %d | %d | %s |" % (name, wl, c["keys"], c["seen"], c["unchanged_first"],
                                                         c["later_paints"], c.get("wrong_final", "-")))
        return 0

    out = args.out or os.path.join(_REPO, "results", "raw", time.strftime("%Y%m%d-%H%M%S") + "-bakeoff")
    if os.path.isdir(out) and os.listdir(out):
        _say("%s is not empty" % out)
        return 2
    os.makedirs(out, exist_ok=True)
    meta = {"preset": args.preset, "builds_run": builds, "skipped": missing, "warnings": [],
            "started": time.strftime("%Y-%m-%d %H:%M"), "harness_commit": commit_of(_REPO),
            "builds": {b: provenance(registry[b]) for b in builds}, "load_before": machine_load(),
            "host": platform.platform_tag()}
    if is_busy(meta["load_before"]):
        meta["warnings"].append("the machine was busy before the run (%s): timings and CPU are not to be trusted"
                                % _load_text(meta["load_before"]))
        _say("warning: " + meta["warnings"][-1])
    began = time.monotonic()
    preset = args.preset
    if args.workload:
        chosen = list(collections.OrderedDict.fromkeys(args.workload))
        preset = [dict(block, workloads=chosen) for block in runner.PRESETS[args.preset]]
        meta["workloads"] = chosen
    runner.run_preset(preset, builds, out, iterations=args.iterations, builds_path=args.builds)
    meta["duration_s"] = time.monotonic() - began
    meta["load_after"] = machine_load()
    if is_busy(meta["load_after"]):
        meta["warnings"].append("other processes were using the CPU right after the run (%s)"
                                % _load_text(meta["load_after"]))
        _say("warning: " + meta["warnings"][-1])
    with open(os.path.join(out, "bakeoff-meta"), "w") as f:
        json.dump(meta, f, indent=1, sort_keys=True)
    _say("the run took %.1f minutes" % (meta["duration_s"] / 60.0))
    return _write_summary(out, meta)


def _write_summary(out, meta):
    records = load_records(out) if os.path.isdir(out) else []
    if not records:
        _say("no records in %s" % out)
        return 2
    path = os.path.join(out, "bakeoff.md")
    with open(path, "wb") as f:
        f.write((render_summary(records, meta["builds_run"], meta) + "\n").encode("utf-8"))
    print(path)
    return 1 if any(r["flags"].get("errors") for r in records) else 0


if __name__ == "__main__":
    sys.exit(main())
