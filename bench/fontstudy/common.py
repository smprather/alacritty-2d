"""Starting the pinned terminal with one font configuration, on either transport, for any stage.

Two grid modes:
  grid    every font gets the same 190x56 cells (tmux window 190x55), on a 2560x1440 screen, so the
          text is identical and only the glyphs differ;
  pixels  every font gets the same maximised 1920x1080 window, and tmux fills whatever grid fits:
          what a user sees. Smaller cells show more text.
"""

import contextlib
import os
import shutil
import tempfile
import time

from fontstudy import fonts
from xtrp import platform, terminal, workloads, xlat
from xtrp.metrics import DamageWatch
from xtrp.model import Build

BINARY = os.environ.get("XTRP_ALACRITTY", "/home/claude/work/bake-build/alacritty-font")
GRID = (190, 56)
SCREEN = {"grid": (2560, 1440), "pixels": (1920, 1080)}
BUILD = Build(name="alacritty-cpu", exec_path=BINARY, env={"LIBGL_ALWAYS_SOFTWARE": "1",
                                                           "WINIT_X11_SCALE_FACTOR": "1"},
              optional=False, kind="alacritty", config='[debug]\nrenderer = "cpu"\n',
              reject_log=("Using OpenGL",))

_DEFAULT_SCENE = (workloads.SCENE_W, workloads.SCENE_H, workloads.custom_layout.__defaults__)


def set_grid(cols=None, rows=None):
    """The tmux window of the scenes: the harness's 190x55, or one that fills a cols x rows terminal."""
    if cols is None:
        workloads.SCENE_W, workloads.SCENE_H, workloads.custom_layout.__defaults__ = _DEFAULT_SCENE
    else:
        workloads.SCENE_W, workloads.SCENE_H = cols, rows - 1          # the status line
        workloads.custom_layout.__defaults__ = (cols, rows - 1)


def _nvim_lines(ctx):
    """nvim with syntax colours; `a` and BackSpace scroll the view one line down and up."""
    return ["env", "LANG=C.UTF-8", workloads._nvim(), "-u", workloads.NVIM_INIT, "-i", "NONE", "-n",
            workloads._source_file(ctx, "scroll.c", 400), "-c", "nnoremap a <C-e>",
            "-c", "nnoremap <BS> <C-y>"]


workloads.WORKLOADS["nvim-lines"] = workloads.Workload("nvim-lines", "latency", _nvim_lines, 60, e2e=False,
                                                       samples=30, interval_ms=200, complete=True)
workloads.ZOOM_CYCLES = 2


@contextlib.contextmanager
def session(transport, cfg, command_of, mode, settle=True):
    """A terminal drawing with `cfg` on `transport`, running command_of(ctx). Yields an object with
    term, ctx, watch (the window on transport.display), geometry, cells, mapped and damage."""
    cfg = fonts.config(cfg) if isinstance(cfg, str) else cfg
    terminal.FONTS[cfg.name] = "%s %d" % (fonts.FAMILIES[cfg.family][0], cfg.pt)
    terminal._ALACRITTY_OFFSET[cfg.name] = (0, 0)
    size = "small" if mode == "grid" else "large"
    terminal.SIZES["small"] = "%dx%d" % GRID if mode == "grid" else "120x40"

    class Session(object):
        pass

    s = Session()
    with contextlib.ExitStack() as stack:
        workdir = tempfile.mkdtemp(prefix="xtrp-font-")
        stack.callback(shutil.rmtree, workdir, True)
        s.ctx = workloads.WorkloadCtx(os.path.join(workdir, "status.jsonl"), workdir)
        stack.callback(workloads.cleanup, s.ctx)
        s.term = terminal.Terminal(BUILD, transport.term_display, size, cfg.name, command_of(s.ctx), workdir,
                                   env={"FONTCONFIG_FILE": fonts.conf_path(cfg.mode)})
        stack.callback(s.term.stop)
        s.term.start()
        s.watch = transport.window(s.term.window)
        s.damage = DamageWatch(transport.display, s.watch)
        stack.callback(s.damage.stop)
        s.damage.start()
        xlat.focus(transport.term_display, s.term.window)
        if s.watch != s.term.window:
            xlat.focus(transport.display, s.watch)
        if settle:
            s.damage.wait_quiet(500, 15.0)
        g = xlat.geometry(transport.term_display, s.term.window)
        cols, rows = s.term.cells()
        if mode == "grid" and (cols, rows) != GRID:
            raise RuntimeError("%s: grid is %dx%d, wanted %dx%d" % ((cfg.name, cols, rows) + GRID))
        if g["x"] or g["y"]:
            raise RuntimeError("the terminal's window is at %d,%d, not 0,0" % (g["x"], g["y"]))
        s.geometry = {"window_px": [g["width"], g["height"]], "cells": [cols, rows]}
        s.cell = (g["width"] // cols, g["height"] // rows)
        s.mapped = fonts.check_mapped(cfg, s.term.pid)
        yield s


def busy_fraction(seconds=3.0):
    from xtrp import bakeoff
    return bakeoff.machine_load(seconds)["busy"]


FLAG = "/tmp/BENCH_RUNNING"


@contextlib.contextmanager
def timed(log):
    """Hold the flag other agents watch, after waiting up to 5 minutes for the CPUs to be idle."""
    open(FLAG, "w").close()
    try:
        deadline = time.monotonic() + 300
        busy = busy_fraction()
        while busy > 0.10 and time.monotonic() < deadline:
            time.sleep(5)
            busy = busy_fraction()
        log("flag up; %.0f%% of CPUs busy before timing" % (100 * busy))
        yield busy
    finally:
        with contextlib.suppress(OSError):
            os.unlink(FLAG)
        log("flag down")
