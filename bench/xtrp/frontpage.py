"""The README's comparison: Alacritty on software OpenGL, alacritty-2d and gnome-terminal over TigerVNC
and over NX, with everything that can be made equal made equal.

Same font, size, grayscale antialiasing and hinting (one fontconfig file for all), same 10x19 cells, same
191x56 grid in a 1920x1080 window, colours, scrollback, tmux scenes and keys; no blinking, scroll bar or
menu. The builds of one workload run back to back, and their order rotates between repetitions.
The binaries are $XTRP_BUILDS/alacritty-base (alacritty-2d), alacritty-stock (upstream at the fork's base
commit) and alacritty-stock-xi1 (the same with the fork's third_party/winit patched in, for NX).
Every run starts a new terminal; each transport's server stays up. `check` compares the pictures first.
"""

import argparse
import contextlib
import json
import os
import shutil
import sys
import tempfile
import time

from fontstudy import transports
from fontstudy.common import Foreign, wait_foreign_idle
from xtrp import runner, shots, terminal, workloads, xlat
from xtrp.metrics import DamageWatch, proc_cpu_s
from xtrp.model import Build

WORK = os.environ.get("XTRP_BUILDS", "/home/claude/work/bake-build")
_ENV = {"LIBGL_ALWAYS_SOFTWARE": "1", "WINIT_X11_SCALE_FACTOR": "1"}
# VTE pads its grid by a pixel; the same padding gives Alacritty the same 191x56 cells. With slight
# hinting the font's own advance is 10 pixels, so the cell needs none of the harness's usual correction.
_PAD = "[window]\npadding = { x = 1, y = 1 }\n[font]\noffset = { x = 0, y = 0 }\n"
BUILDS = {
    "alacritty": Build("alacritty", WORK + "/alacritty-stock", _ENV, "alacritty", _PAD),
    "alacritty-2d": Build("alacritty-2d", os.environ.get("XTRP_2D", WORK + "/alacritty-release"), _ENV, "alacritty",
                          _PAD + '[debug]\nrenderer = "cpu"\n', ("Using OpenGL",)),
    "gnome-terminal": Build("gnome-terminal", next(p for p in ("/usr/bin/gnome-terminal.real", "/usr/bin/gnome-terminal")
                                                     if os.path.exists(p)), {}, "gnome-terminal"),
}
# Unmodified Alacritty exits at start on this NX server, which lacks XInput 2. The same source with
# alacritty-2d's winit, whose only addition is a fallback for that, does start.
NX_BUILDS = dict(BUILDS, alacritty=Build("alacritty", WORK + "/alacritty-stock-xi1", _ENV, "alacritty", _PAD))
GRID, CELL = (191, 56), (10, 19)
TRANSPORTS = {"vnc": ("vnc",), "nx": ("nx", "adsl", "16m-jpeg-9", 25.0, False)}
WORKLOADS = {"vnc": ["tmux-5pane-type", "tmux-5pane-load", "tmux-5pane-scroll", "tmux-layout-switch",
                     "tmux-window-switch", "tmux-zoom",
                     "tmux-border-drag", "nvim-scroll", "bulk-ascii", "tmux-bulk-split"]}
WORKLOADS["nx"] = WORKLOADS["vnc"]
BULK_BYTES = 60 << 20
# Slower than the harness's usual keys: each terminal must have finished with one before the next comes,
# or a late paint for an earlier key would pass for a quick answer. {workload: (keys, ms between them)}
PACE = {"tmux-5pane-type": (24, 500), "tmux-5pane-load": (24, 800), "tmux-5pane-scroll": (24, 800),
        "tmux-layout-switch": (18, 800), "tmux-window-switch": (18, 800)}
ZOOM_INTERVAL_MS, ZOOM_CYCLES = 1500, 2
FONTS_CONF = """<?xml version="1.0"?>
<!DOCTYPE fontconfig SYSTEM "fonts.dtd">
<fontconfig>
  <include>/etc/fonts/fonts.conf</include>
  <match target="font">
    <edit name="antialias" mode="assign"><bool>true</bool></edit>
    <edit name="hinting" mode="assign"><bool>true</bool></edit>
    <edit name="hintstyle" mode="assign"><const>hintslight</const></edit>
    <edit name="autohint" mode="assign"><bool>false</bool></edit>
    <edit name="rgba" mode="assign"><const>none</const></edit>
  </match>
</fontconfig>
"""


class _View(object):
    def __init__(self, **kw):
        self.__dict__.update(kw)


class _Bytes(object):
    def __init__(self, transport):
        self.transport = transport

    def stats(self):
        return {"bytes": self.transport.bytes()}


@contextlib.contextmanager
def session(transport, build, command_of, env=None):
    s = _View()
    with contextlib.ExitStack() as stack:
        workdir = tempfile.mkdtemp(prefix="xtrp-front-")
        stack.callback(shutil.rmtree, workdir, True)
        conf = os.path.join(workdir, "fonts.conf")
        with open(conf, "w") as f:
            f.write(FONTS_CONF)
        s.ctx = workloads.WorkloadCtx(os.path.join(workdir, "status.jsonl"), workdir, n_bytes=BULK_BYTES)
        stack.callback(workloads.cleanup, s.ctx)
        s.term = terminal.Terminal(build, transport.term_display, "large", "dejavu", command_of(s.ctx), workdir,
                                   env=dict({"FONTCONFIG_FILE": conf}, **(env or {})))
        stack.callback(s.term.stop)
        s.term.start()
        s.watch = transport.window(s.term.window)
        s.damage = DamageWatch(transport.display, s.watch)
        stack.callback(s.damage.stop)
        s.damage.start()
        xlat.focus(transport.term_display, s.term.window)
        if s.watch != s.term.window:
            xlat.focus(transport.display, s.watch)
        s.damage.wait_quiet(500, 15.0)
        g, cells = xlat.geometry(transport.term_display, s.term.window), tuple(s.term.cells())
        if cells != GRID or (g["x"], g["y"], g["width"], g["height"]) != (0, 0, 1920, 1080):
            raise RuntimeError("%s: %s cells, window %s" % (build.name, cells, g))
        s.geometry = {"window_px": [g["width"], g["height"]], "cells": list(cells)}
        yield s


def measure(kind, transport, build, workload):
    wl = workloads.WORKLOADS[workload]
    if workload in PACE:
        wl = wl._replace(samples=PACE[workload][0], interval_ms=PACE[workload][1])
    workloads.ZOOM_INTERVAL_MS, workloads.ZOOM_CYCLES = ZOOM_INTERVAL_MS, ZOOM_CYCLES
    record = {"transport": kind, "build": build.name, "workload": workload, "metrics": {}, "flags": {}, "error": None}
    m = record["metrics"]
    try:
        with session(transport, build, wl.command) as s:
            record["terminal"] = s.term.info()
            m["startup_ms"] = s.term.startup_ms
            xs = _View(display=transport.display, pid=transport.pid)
            view = _View(window=s.watch, pid=s.term.pid)
            if wl.load:
                open(s.ctx.go_path, "w").close()
                time.sleep(runner.LOAD_WARMUP_S)
            s.damage.reset()
            b0, t0 = transport.bytes(), time.monotonic()
            tcpu, xcpu = proc_cpu_s(s.term.pid), proc_cpu_s(transport.pid)
            if wl.kind == "zoom":
                runner._measure_zoom(view, xs, _Bytes(transport), None, s.ctx, m)
            elif wl.kind == "drag":
                runner._measure_drag(view, xs, s.ctx, m, s.geometry)
            elif wl.kind == "latency":
                runner._measure_latency(view, xs, None, m, wl, s.geometry)
            else:
                open(s.ctx.go_path, "w").close()
                runner._measure_throughput(view, s.damage, s.ctx, wl, m, record["flags"])
            s.damage.wait_quiet(runner.QUIET_MS, 5.0)
            m["duration_s"] = time.monotonic() - t0
            m["bytes"] = transport.bytes() - b0
            m["term_cpu_s"] = proc_cpu_s(s.term.pid) - tcpu
            m["server_cpu_s"] = proc_cpu_s(transport.pid) - xcpu
            m["rss_mb"] = runner.proc_rss_mb(s.term.pid)
            if wl.kind == "latency":
                m["missed"] = sum(1 for v in m["latency_ms"] if v is None)
    except Exception as e:  # noqa: BLE001 - recorded; one broken run must not stop the rest
        record["error"] = "%s: %s" % (type(e).__name__, str(e)[:1500])
    return record


def _log(text):
    sys.stderr.write(text + "\n")
    sys.stderr.flush()


def run(out, kinds, names, reps, only):
    os.makedirs(out, exist_ok=True)
    for kind in kinds:
        builds = NX_BUILDS if kind == "nx" else BUILDS
        for rep in range(reps):
            transport = None
            try:
                for workload in WORKLOADS[kind]:
                    if only and workload not in only:
                        continue
                    for name in names[rep % len(names):] + names[:rep % len(names)]:
                        path = os.path.join(out, "%s-%s-%s-%d.json" % (kind, workload, name, rep))
                        if os.path.exists(path):
                            continue
                        if transport is None:
                            transport = transports.make(TRANSPORTS[kind], 1920, 1080).__enter__()
                        wait_foreign_idle()
                        t0, probe = time.monotonic(), Foreign()
                        record = measure(kind, transport, builds[name], workload)
                        record.update(rep=rep, foreign=probe.fraction(), wall_s=time.monotonic() - t0)
                        with open(path + ".tmp", "w") as f:
                            json.dump(record, f)
                        os.rename(path + ".tmp", path)
                        _log("%s %s %s it=%d %.1fs foreign %.0f%% %s" % (
                            kind, workload, name, rep, record["wall_s"], 100 * record["foreign"], record["error"] or ""))
                        if record["error"]:
                            transport.__exit__(None, None, None)
                            transport = None
            finally:
                if transport:
                    transport.__exit__(None, None, None)


SAMPLE = ("printf '\\033[2J\\033[H'; echo 'The quick brown fox jumps over the lazy dog 0123456789 {}[]();'; "
          "printf '\\033[1mbold\\033[0m \\033[3mitalic\\033[0m \\033[31mred\\033[0m \\033[42mgreen\\033[0m "
          "\\033[38;2;255;128;0mtruecolour\\033[0m\\n'; ls --color=never /usr/bin | head -2000 | column -c 180; "
          "printf '\\033[?25l'; sleep 3600")


def check(out, kinds, names):
    """Screenshots of the same text in each terminal, for comparing what they draw."""
    os.makedirs(out, exist_ok=True)
    for kind in kinds:
        for name in names:
            with transports.make(TRANSPORTS[kind], 1920, 1080) as transport:
                build = (NX_BUILDS if kind == "nx" else BUILDS)[name]
                with session(transport, build, lambda ctx: ["bash", "--norc", "--noprofile", "-c", SAMPLE]) as s:
                    ppm = os.path.join(out, "shot.ppm")
                    xlat.shot(transport.display, s.watch, ppm)
                    shots.ppm_to_png(ppm, os.path.join(out, "%s-%s.png" % (kind, name)))
                    os.unlink(ppm)
                    _log("%s %s %s" % (kind, name, json.dumps(s.term.info())))


def main(argv=None):
    parser = argparse.ArgumentParser(prog="bench/frontpage", description=__doc__.split("\n")[0])
    parser.add_argument("action", choices=("check", "run"))
    parser.add_argument("--out", required=True)
    parser.add_argument("--reps", type=int, default=3)
    parser.add_argument("--transport", action="append", choices=tuple(TRANSPORTS))
    parser.add_argument("--build", action="append", choices=tuple(BUILDS))
    parser.add_argument("--workload", action="append")
    args = parser.parse_args(argv)
    if not os.environ.get("LANG", "").upper().endswith(("UTF-8", "UTF8")):
        os.environ["LANG"] = "C.UTF-8"
    kinds, names = args.transport or list(TRANSPORTS), args.build or list(BUILDS)
    if args.action == "check":
        return check(args.out, kinds, names)
    return run(args.out, kinds, names, args.reps, args.workload)
