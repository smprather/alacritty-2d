"""Matrix runner: presets, one measured run per (RunKey, iteration), schema-1 records.

One X server + WM (+ RFB client, + X11 proxy) is set up per group of runs
sharing (display_kind, wm, vnc_encoding, rtt_ms) and reused; every run gets a
fresh terminal. Workload-phase metrics (damage, CPU, VNC and X11 traffic) are
counted only after startup has settled; throughput payloads wait on a go file
until then. startup_ms and startup_x11_replies cover the launch. Cleanup is an ExitStack per group and per run, and SIGTERM is
turned into KeyboardInterrupt, so every resource stops on any exit path.
"""

import collections
import contextlib
import json
import os
import shutil
import signal
import subprocess
import sys
import tempfile
import threading
import time

from xtrp import platform, workloads, xlat
from xtrp.display import WM_NAMES, WindowManager, XServer
from xtrp.metrics import DamageWatch, proc_cpu_s, proc_rss_mb
from xtrp.model import SCHEMA, RunKey, load_builds, write_record
from xtrp.rfb import RfbClient
from xtrp.terminal import FONTS, Terminal
from xtrp.x11proxy import X11Proxy

MIB = 1 << 20
# many panes, layout changes and border drags: what the bake-off leads with
PANE_WORKLOADS = ["tmux-5pane-type", "tmux-5pane-load", "tmux-5pane-scroll", "tmux-layout-switch",
                  "tmux-zoom", "tmux-border-drag"]
ALL_WORKLOADS = [w for w in workloads.WORKLOADS if w not in PANE_WORKLOADS]
# the older workloads the bake-off keeps, so that three builds still take about 20 minutes
BAKEOFF_WORKLOADS = PANE_WORKLOADS + ["shell-echo", "nvim-type", "nvim-scroll", "bulk-ascii", "sgr-color",
                                      "unicode", "tmux-bulk-split"]
LATENCY_SAMPLES = 40
E2E_SAMPLES = 20
KEY_INTERVAL_MS = 120
KEYSYMS = (0x61, 0xff08)            # a, BackSpace
LOAD_WARMUP_S = 0.5                 # background output runs this long before latency probes start
QUIET_MS = 300
SETTLE_CAP_S = 10.0
DRAIN_CAP_S = 10.0

PRESETS = collections.OrderedDict((
    ("smoke", [dict(displays=["xvfb"], wms=["none"], sizes=["small"], fonts=["dejavu"],
                    workloads=["shell-echo", "bulk-ascii"], iterations=1, n_bytes=5 * MIB)]),
    ("quick", [dict(displays=["xvnc"], vnc_encodings=["tight"], wms=["mutter"], sizes=["large"],
                    fonts=["caskaydia"], workloads=ALL_WORKLOADS, iterations=3)]),
    ("full", [dict(displays=["xvfb", "xvnc", "xvnc+x11remote"], rtts=[0.25], vnc_encodings=["tight", "zrle"],
                   wms=list(WM_NAMES), sizes=["large"], fonts=["caskaydia"], workloads=ALL_WORKLOADS,
                   iterations=7),
              dict(displays=["xvnc"], vnc_encodings=["tight"], wms=["mutter"], sizes=["small", "large"],
                   fonts=["caskaydia", "dejavu"], workloads=ALL_WORKLOADS, iterations=5)]),
    ("rtt-sweep", [dict(displays=["xvnc+x11remote"], vnc_encodings=["tight"], rtts=[0, 0.25, 2, 20],
                        wms=["mutter"], sizes=["large"], fonts=["caskaydia"],
                        workloads=["shell-echo", "nvim-type", "nvim-scroll", "bulk-ascii"], iterations=5)]),
    # Between different terminals (bench/ALACRITTY.md): no WM needed, and DejaVu, whose cells are
    # matched. xvnc+x11remote runs through the VNC server too.
    ("compare", [dict(displays=["xvnc", "xvnc+x11remote"], rtts=[0.25], vnc_encodings=["tight"], wms=["none"],
                      sizes=["large"], fonts=["dejavu"], workloads=ALL_WORKLOADS, iterations=2)]),
    # bench/bakeoff (bench/BAKEOFF.md): compare's displays; the many-pane workloads first, then the most
    # telling of the older ones, with less bulk output, so that three builds take about 20 minutes.
    ("bakeoff", [dict(displays=["xvnc", "xvnc+x11remote"], rtts=[0.25], vnc_encodings=["tight"], wms=["none"],
                      sizes=["large"], fonts=["dejavu"], workloads=BAKEOFF_WORKLOADS, iterations=2,
                      n_bytes=20 * MIB)]),
    # Every workload once through the proxy and the VNC server: does the machinery work, not how fast.
    ("bakeoff-smoke", [dict(displays=["xvnc+x11remote"], rtts=[0.25], vnc_encodings=["tight"], wms=["none"],
                            sizes=["large"], fonts=["dejavu"], workloads=BAKEOFF_WORKLOADS, iterations=1,
                            n_bytes=2 * MIB)]),
))


def missing_fonts(names):
    """The families among FONTS[name] for `names` that fontconfig would substitute. Each terminal
    picks its own substitute, so numbers from different terminals then do not compare."""
    out = []
    for name in sorted(set(names)):
        family = FONTS[name].rsplit(" ", 1)[0]
        try:
            r = subprocess.run(["fc-match", "-f", "%{family}", family], env=platform.plain_env(),
                               stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, universal_newlines=True,
                               timeout=30)
        except (OSError, subprocess.TimeoutExpired):
            continue
        if r.returncode == 0 and family not in r.stdout.split(","):
            out.append(family)
    return out


def expand(preset, builds, iterations=None, wms=None):
    """[(RunKey, iteration, n_bytes)] for a preset name or a list of preset blocks.

    Within a block runs are iteration-major; inside an iteration every workload
    configuration runs once per build, back to back, and the build order flips
    on odd iterations (A B, B A, ...), so drift within a session cannot favour
    one build; with more than one build the iteration count is rounded up to
    even so each build goes first equally often. A key already produced by an
    earlier block is not repeated.
    """
    blocks = PRESETS[preset] if isinstance(preset, str) else preset
    if wms:
        blocks = [dict(b, wms=list(wms)) for b in blocks]
    seen, runs = set(), []
    for block in blocks:
        configs = []
        for disp in block["displays"]:
            encodings = [None] if disp == "xvfb" else block.get("vnc_encodings", ["tight"])
            rtts = block.get("rtts", [0.25]) if disp == "xvnc+x11remote" else [None]
            for enc in encodings:
                for rtt in rtts:
                    for wm in block["wms"]:
                        for size in block["sizes"]:
                            for font in block["fonts"]:
                                for wl in block["workloads"]:
                                    configs.append((disp, wm, rtt, enc, size, font, wl))
        block_keys = set()
        n_iter = iterations or block["iterations"]
        if len(builds) > 1 and n_iter % 2:
            n_iter += 1          # balanced A-B / B-A order needs an even count
        for it in range(n_iter):
            order = list(builds) if it % 2 == 0 else list(reversed(builds))
            for disp, wm, rtt, enc, size, font, wl in configs:
                for build in order:
                    k = RunKey(build, disp, wm, rtt, enc, size, font, "default", wl)
                    if k in seen:
                        continue
                    block_keys.add(k)
                    runs.append((k, it, block.get("n_bytes")))
        seen |= block_keys
    return runs


def _short_exc(e):
    text = "%s: %s" % (type(e).__name__, e)
    return text if len(text) <= 2000 else text[:2000] + "..."


def _park_pointer(display):
    subprocess.run([platform.tool("xdotool") or "xdotool", "mousemove", "0", "0"],
                   env=platform.helper_env(display), stdout=subprocess.DEVNULL, stderr=subprocess.PIPE,
                   check=True, timeout=10)


def _read_status(path):
    try:
        with open(path) as f:
            return [json.loads(line) for line in f if line.strip().endswith("}")]
    except OSError:
        return []


class _Context(object):
    """Per-preset constants that go into every record."""

    def __init__(self, total):
        self.total = total
        self.done = 0
        self.platform = {"tag": platform.platform_tag(), "packages": platform.packages()}

    def tick(self, key, iteration):
        self.done += 1
        sys.stderr.write("run %d/%d %s %s %s rtt=%s enc=%s %s %s %s it=%d\n" % (
            self.done, self.total, key.build, key.display_kind, key.wm, key.rtt_ms, key.vnc_encoding,
            key.size, key.font, key.workload, iteration))
        sys.stderr.flush()

    def record(self, key, iteration, metrics, flags, xlat_info, geometry=None, terminal=None):
        return {"schema": SCHEMA, "key": dict(key._asdict()), "iteration": iteration,
                "platform": self.platform, "host": {"xlat_info": xlat_info}, "terminal": terminal,
                "geometry": geometry, "metrics": metrics, "flags": flags}


def _region_px(region, geometry):
    """A (col, row, cols, rows) cell rectangle as window pixels, from the run's geometry."""
    if region is None:
        return None
    (w, h), (cols, rows) = geometry["window_px"], geometry["cells"]
    cw, ch = w / float(cols), h / float(rows)
    c0, r0, nc, nr = region
    x, y = int(c0 * cw), int(r0 * ch)
    return x, y, min(w - x, int(nc * cw) + 2), min(h - y, int(nr * ch) + 2)


def _latency_samples(xs, term, region, require_focus, samples=None, interval_ms=None):
    """xlat.latency on the terminal. With `require_focus` (live runs on a real desktop) nothing is
    typed unless the terminal has keyboard focus; one refusal gets a second focus attempt."""
    for attempt in (1, 2):
        try:
            return xlat.latency(xs.display, term.window, samples or LATENCY_SAMPLES,
                                interval_ms or KEY_INTERVAL_MS, detail=True,
                                region=region, verify_pixels=region is not None, require_focus=require_focus)
        except xlat.NotFocusedError:
            if attempt == 2:
                raise
            xlat.focus(xs.display, term.window)
            time.sleep(0.5)


def _measure_latency(term, xs, rfb, metrics, wl, geometry, require_focus=False):
    region = _region_px(wl.region, geometry)
    samples = _latency_samples(xs, term, region, require_focus, wl.samples, wl.interval_ms)
    metrics["latency_ms"] = [s["ms"] for s in samples]
    if wl.complete:
        metrics["complete_ms"] = [s["done_ms"] for s in samples]
    if region is None:                # pixel-checked samples need no multi-paint caveat
        metrics["latency_multi_paint"] = sum(1 for s in samples if s["paints"] > 1)
    if rfb is not None and wl.e2e:
        e2e = []
        for i in range(E2E_SAMPLES):
            t0 = time.monotonic()
            e2e.append(rfb.key_roundtrip_ms(KEYSYMS[i % 2]))
            time.sleep(max(0.0, t0 + KEY_INTERVAL_MS / 1000.0 - time.monotonic()))
        metrics["e2e_latency_ms"] = e2e


def _tmux(ctx, *args):
    env = dict(platform.plain_env(), TMUX_TMPDIR=ctx.workdir)
    r = subprocess.run(workloads.tmux_argv(ctx.tmux_socket, *args), env=env, stdout=subprocess.PIPE,
                       stderr=subprocess.PIPE, universal_newlines=True, check=True, timeout=10)
    return r.stdout.strip()


def _tmux_query(ctx, fmt):
    return int(_tmux(ctx, "display-message", "-p", "-t", "%0", fmt))


def zoom_panes(ctx):
    """{"narrow": pane id, "large": pane id} of the zoom scene."""
    panes = [line.split() for line in
             _tmux(ctx, "list-panes", "-F", "#{pane_id} #{pane_width} #{pane_height}").splitlines()]
    return {"narrow": min(panes, key=lambda p: int(p[1]))[0],
            "large": max(panes, key=lambda p: int(p[1]) * int(p[2]))[0]}


def zoom_toggles(display, window, ctx, require_focus=False, blocks=None, cycles=None, before=None,
                 after=None, **latency_kw):
    """Zoom and unzoom panes with real prefix z keys and yield one dict per toggle: "action" ("zoom"
    or "unzoom"), "pane" ("narrow" or "large"), the xlat sample, and "winch_ms" / "drawn_ms", when the
    program in the pane got SIGWINCH and began to redraw. `before()` and `after()` run either side of
    each toggle's time window; `after`'s result is under "after".

    Fails unless tmux's window_zoomed_flag flipped, the program redrew at the pane's new width, the
    last paint came after that redraw began, and it came ZOOM_MARGIN_MS before the window ended."""
    panes = zoom_panes(ctx)
    interval = workloads.ZOOM_INTERVAL_MS
    for name in blocks or workloads.ZOOM_BLOCKS:
        _tmux(ctx, "select-pane", "-t", panes[name])
        time.sleep(0.5)                                  # the border colours
        for i in range(2 * (cycles or workloads.ZOOM_CYCLES)):
            action = "unzoom" if i % 2 else "zoom"
            zoomed = _tmux_query(ctx, "#{window_zoomed_flag}")
            if zoomed != i % 2:
                raise RuntimeError("%s %s pane: window_zoomed_flag was %d beforehand" % (action, name, zoomed))
            seen = len(_read_status(ctx.status_path))
            if before is not None:
                before()
            sample = xlat.latency(display, window, 1, interval, detail=True, require_focus=require_focus,
                                  key=workloads.ZOOM_KEY, prefix=workloads.ZOOM_PREFIX, **latency_kw)[0]
            result = after() if after is not None else None
            if _tmux_query(ctx, "#{window_zoomed_flag}") != 1 - zoomed:
                raise RuntimeError("%s %s pane: prefix z did not toggle window_zoomed_flag" % (action, name))
            if sample["ms"] is None:
                raise RuntimeError("%s %s pane: nothing was painted" % (action, name))
            width = int(_tmux(ctx, "display-message", "-p", "-t", panes[name], "#{pane_width}"))
            paints = [e for e in _read_status(ctx.status_path)[seen:] if e["event"] == "paint"]
            if not paints or paints[-1]["cols"] != width:
                raise RuntimeError("%s %s pane: its program had not redrawn at %d columns: %r"
                                   % (action, name, width, paints))
            winch_ms = (paints[0]["winch_t"] - sample["inject_s"]) * 1000.0
            drawn_ms = (paints[-1]["t"] - sample["inject_s"]) * 1000.0
            if sample["done_ms"] < drawn_ms:
                raise RuntimeError("%s %s pane: the last paint (%.1f ms) came before the program redrew "
                                   "(%.1f ms)" % (action, name, sample["done_ms"], drawn_ms))
            if sample["done_ms"] > interval - workloads.ZOOM_MARGIN_MS:
                raise RuntimeError("%s %s pane: still painting after %.0f ms" % (action, name, sample["done_ms"]))
            yield dict(sample, action=action, pane=name, winch_ms=winch_ms, drawn_ms=drawn_ms, after=result)


def _measure_zoom(term, xs, rfb, proxy, ctx, metrics, require_focus=False):
    """Zoom and unzoom, each measured by itself: times, and the CPU and bytes of its own window."""
    def counters():
        out = {"term_cpu_ms": proc_cpu_s(term.pid) * 1000.0}
        xcpu = _cpu_s(xs.pid)
        if xcpu is not None:
            out["xserver_cpu_ms"] = xcpu * 1000.0
        if rfb is not None:
            out["vnc_bytes"] = rfb.stats()["bytes"]
        if proxy is not None:
            st = proxy.stats()
            out["x11_bytes"] = st["c2s_bytes"] + st["s2c_bytes"]
        return out

    start = [None]

    def before():
        start[0] = counters()

    def after():
        end = counters()
        return {k: end[k] - v for k, v in start[0].items() if k in end}

    for t in zoom_toggles(xs.display, term.window, ctx, require_focus=require_focus, before=before,
                          after=after):
        values = dict(t["after"], latency_ms=t["ms"], complete_ms=t["done_ms"], winch_ms=t["winch_ms"])
        for name, value in values.items():
            metrics.setdefault("%s_%s" % (t["action"], name), []).append(value)
        # the two panes differ a lot, so a median over both can sit between them
        metrics.setdefault("%s_%s_complete_ms" % (t["action"], t["pane"]), []).append(t["done_ms"])


def _measure_drag(term, xs, ctx, metrics, geometry):
    """Drag the border right of the top left tmux pane to and fro, checking that the pane followed."""
    (width_px, height_px), (cols, rows) = geometry["window_px"], geometry["cells"]
    cell_w, cell_h = width_px // cols, height_px // rows
    pad_x, pad_y = (width_px - cols * cell_w) // 2, (height_px - rows * cell_h) // 2
    lags, paints = [], []
    for i in range(workloads.DRAGS):
        direction = -1 if i % 2 == 0 else 1
        before = _tmux_query(ctx, "#{pane_width}")
        x = pad_x + before * cell_w + cell_w // 2        # the border is the column after the pane
        y = pad_y + 5 * cell_h + cell_h // 2
        r = xlat.drag(xs.display, term.window, x, y, direction * cell_w, workloads.DRAG_CELLS,
                      workloads.DRAG_STEP_MS)
        after = _tmux_query(ctx, "#{pane_width}")
        if after != before + direction * workloads.DRAG_CELLS:
            raise RuntimeError("drag %d moved the border from %d to %d columns, wanted %+d"
                               % (i, before, after, direction * workloads.DRAG_CELLS))
        lags.append(r["lag_ms"])
        paints.append(r["paints"])
    metrics["drag_lag_ms"] = lags
    metrics["drag_paints"] = paints


def _measure_throughput(term, dw, ctx, wl, metrics, flags):
    deadline = time.monotonic() + wl.timeout_s
    start = end = None
    while time.monotonic() < deadline:
        for ev in _read_status(ctx.status_path):
            if ev["event"] == "start" and start is None:
                start = ev
            elif ev["event"] == "end":
                end = ev
        if end is not None:
            break
        time.sleep(0.02)
    if start is None or end is None:
        raise RuntimeError("%s: no %s event within %d s" % (wl.name, "start" if start is None else "end",
                                                           wl.timeout_s))
    if not dw.wait_quiet(QUIET_MS, DRAIN_CAP_S):
        flags["drain_timeout"] = True
    last = dw.last_event_t
    elapsed = end["t"] - start["t"]
    drain = max(0.0, (last if last is not None else end["t"]) - end["t"])
    metrics["elapsed_s"] = elapsed
    metrics["drain_s"] = drain
    metrics["total_s"] = elapsed + drain
    if end.get("bytes"):
        metrics["throughput_mb_s"] = end["bytes"] / 1e6 / max(elapsed + drain, 1e-9)
    if end.get("frames") is not None:
        metrics["frames"] = end["frames"]


def _cpu_s(pid):
    """proc_cpu_s(pid), or None when there is no pid (a remote X server) or it cannot be read."""
    if not pid:
        return None
    try:
        return proc_cpu_s(pid)
    except OSError:
        return None


def run_one(key, iteration, n_bytes, registry, xs, xlat_info, rfb, proxy, rc, live=False, observe=None):
    """One measured run; always returns a record (errors go to flags.errors).

    `live`: on a user's real desktop. Keys are typed only while the terminal has focus, the
    pointer is left alone, and `xs.pid` may be None (X server on another host). `observe(term)` is
    called once the terminal is up."""
    metrics = {}
    flags = {"drain_timeout": False, "errors": []}
    geometry = terminal = None
    wl = workloads.WORKLOADS[key.workload]
    try:
        with contextlib.ExitStack() as stack:
            workdir = tempfile.mkdtemp(prefix="xtrp-run-")
            stack.callback(shutil.rmtree, workdir, True)
            ctx = workloads.WorkloadCtx(os.path.join(workdir, "status.jsonl"), workdir,
                                        sync=(key.variant == "sync"), n_bytes=n_bytes)
            stack.callback(workloads.cleanup, ctx)
            build = registry[key.build]
            if not live:
                _park_pointer(xs.display)
            if rfb is not None:
                rfb.reset_stats()
            x11_launch = proxy.stats() if proxy is not None else None
            term = Terminal(build, proxy.display if proxy is not None else xs.display, key.size, key.font,
                            wl.command(ctx), workdir, xlat_display=xs.display)
            stack.callback(term.stop)
            term.start()
            metrics["startup_ms"] = term.startup_ms
            terminal = term.info()
            if observe is not None:
                observe(term)
            if proxy is not None:
                metrics["startup_x11_replies"] = proxy.stats()["replies"] - x11_launch["replies"]
            dw = DamageWatch(xs.display, term.window)
            stack.callback(dw.stop)
            dw.start()
            xlat.focus(xs.display, term.window)
            # Let startup (and nvim/tmux's first screen) finish painting; throughput payloads are
            # parked on the go file meanwhile. Workload-phase metrics start from here.
            if not dw.wait_quiet(QUIET_MS, SETTLE_CAP_S):
                flags["drain_timeout"] = True
            g, cells = xlat.geometry(xs.display, term.window), term.cells()
            geometry = {"window_px": [g["width"], g["height"]], "position": [g["x"], g["y"]],
                        "cells": list(cells) if cells else None}
            if wl.load:                   # background output first; the probes run under it
                open(ctx.go_path, "w").close()
                time.sleep(LOAD_WARMUP_S)
            if rfb is not None:
                rfb.reset_stats()
            x11_0 = proxy.stats() if proxy is not None else None
            # Terminal and X server CPU share one window: from the start of the workload phase until
            # its damage has drained, so work a build moves into the drain is still counted.
            tcpu0, xcpu0 = proc_cpu_s(term.pid), _cpu_s(xs.pid)
            dw.reset()
            if wl.kind == "latency":
                _measure_latency(term, xs, rfb, metrics, wl, geometry, require_focus=live)
            elif wl.kind == "zoom":
                _measure_zoom(term, xs, rfb, proxy, ctx, metrics, require_focus=live)
            elif wl.kind == "drag":
                _measure_drag(term, xs, ctx, metrics, geometry)
            else:
                open(ctx.go_path, "w").close()
                _measure_throughput(term, dw, ctx, wl, metrics, flags)
            dmg = dw.stop()
            metrics["damage_events"] = dmg["events"]
            metrics["damage_area_px"] = dmg["area_px"]
            metrics["term_cpu_s"] = proc_cpu_s(term.pid) - tcpu0
            rss = proc_rss_mb(term.pid)
            if rss is not None:
                metrics["rss_mb"] = rss
            xcpu1 = _cpu_s(xs.pid)
            if xcpu0 is not None and xcpu1 is not None:
                metrics["xserver_cpu_s"] = xcpu1 - xcpu0
            if rfb is not None:
                st = rfb.stats()
                metrics.update(vnc_bytes=st["bytes"], vnc_updates=st["updates"],
                               vnc_rects=sum(st["rects"].values()), vnc_copyrect_area=st["copyrect_area"])
            if proxy is not None:
                x11_1 = proxy.stats()
                for m in ("c2s_bytes", "s2c_bytes", "replies", "image_bytes"):
                    metrics["x11_" + m] = x11_1[m] - x11_0[m]
                metrics["x11_requests"] = sum(x11_1["requests"].values()) - sum(x11_0["requests"].values())
    except Exception as e:  # noqa: BLE001 - one broken run must not stop the matrix
        flags["errors"].append(_short_exc(e))
    return rc.record(key, iteration, metrics, flags, xlat_info, geometry, terminal)


def _run_group(gkey, runs, registry, out_dir, rc):
    display_kind, wm, encoding, rtt = gkey
    written = 0
    with contextlib.ExitStack() as stack:
        try:
            xs = stack.enter_context(XServer("xvfb" if display_kind == "xvfb" else "xvnc"))
            stack.enter_context(WindowManager(wm, xs.display))
            _park_pointer(xs.display)
            info = xlat.info(xs.display)
            rfb = proxy = None
            if display_kind != "xvfb":
                rfb = RfbClient("127.0.0.1", xs.rfb_port, [encoding, "copyrect"])
                stack.callback(rfb.close)
                rfb.connect()
                rfb.start()
            if display_kind == "xvnc+x11remote":
                proxy = stack.enter_context(X11Proxy(xs.display, rtt_ms=rtt))
        except Exception as e:  # noqa: BLE001 - recorded on every run of the group
            err = "group setup failed (%s/%s): %s" % (display_kind, wm, _short_exc(e))
            for key, it, _ in runs:
                rc.tick(key, it)
                write_record(out_dir, rc.record(key, it, {}, {"drain_timeout": False, "errors": [err]}, None))
                written += 1
            return written
        for key, it, n_bytes in runs:
            rc.tick(key, it)
            write_record(out_dir, run_one(key, it, n_bytes, registry, xs, info, rfb, proxy, rc))
            written += 1
    return written


def _interrupt(signum, frame):
    raise KeyboardInterrupt("signal %d" % signum)


def run_preset(preset, builds, out_dir, iterations=None, builds_path=None, wms=None):
    """Run every (key, iteration) of `preset` (a name or a list of blocks); return records written.
    `wms` replaces every block's window-manager list (e.g. marco-comp on the host)."""
    registry = load_builds(builds_path)
    absent = [b for b in builds if registry[b].optional and not os.access(registry[b].exec_path, os.X_OK)]
    for name in absent:
        sys.stderr.write("skipped build %s: no binary at %s\n" % (name, registry[name].exec_path))
    builds = [b for b in builds if b not in absent]
    if not builds:
        return 0
    runs = expand(preset, builds, iterations, wms)
    if platform.platform_tag() == "host":
        missing = sorted({k.wm for k, _, _ in runs if not WindowManager.available(k.wm)})
        for wm in missing:
            sys.stderr.write("skipped wm %s: not installed\n" % wm)
        runs = [r for r in runs if r[0].wm not in missing]
    for family in missing_fonts(r[0].font for r in runs):
        sys.stderr.write("warning: font %r is not installed; each terminal draws with its own substitute\n"
                         % family)
    groups = collections.OrderedDict()
    for run in runs:
        k = run[0]
        groups.setdefault((k.display_kind, k.wm, k.vnc_encoding, k.rtt_ms), []).append(run)
    rc = _Context(len(runs))
    main = threading.current_thread() is threading.main_thread()
    previous = signal.signal(signal.SIGTERM, _interrupt) if main else None
    written = 0
    try:
        for gkey, gruns in groups.items():
            written += _run_group(gkey, gruns, registry, out_dir, rc)
    finally:
        if main:
            signal.signal(signal.SIGTERM, previous)
    return written
