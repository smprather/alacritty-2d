"""The timed runs: latency, CPU and bytes of each workload for each font configuration and transport."""

import collections
import json
import os
import time

from fontstudy import common, fonts, transports
from xtrp import platform, runner, workloads, xlat
from xtrp.metrics import proc_cpu_s

SLICE_S = 90                 # the flag comes down this often, so that others on the machine progress
GAP_S = 150
ATTEMPTS = 3                 # of one run, while other processes disturb it

VNC = ("vnc",)
NX = ("nx", "adsl", "16m-jpeg-9", 25.0)
NX_VARIANTS = tuple(("nx", link, pack, 25.0) for link, pack in (
    ("lan", "16m-jpeg-9"), ("adsl", "nopack"), ("adsl", "16m-png-9"), ("adsl", "adaptive")))

Job = collections.namedtuple("Job", "mode transport cfg workload rep")


def label(transport):
    return "-".join(str(p) for p in transport[:3])


def plan(reps=2):
    """Every job, in run order: repetitions outermost, then mode and transport, then workload, with the
    configurations back to back and their order reversed on odd repetitions."""
    families = fonts.family_configs()
    others = fonts.mode_configs() + fonts.size_configs()
    nx_set = families + fonts.mode_configs(("cascadia",))
    some = ["cascadia", "cascadia~twin", "dejavu", "ubuntu", "terminus", "cascadia+rgb-slight",
            "cascadia+none-full"]
    blocks = [
        ("grid", VNC, families, ["tmux-5pane-type", "tmux-5pane-scroll", "tmux-layout-switch", "nvim-lines"], reps),
        ("grid", VNC, some, ["tmux-5pane-load", "tmux-zoom"], reps),
        ("grid", VNC, others, ["tmux-5pane-scroll", "tmux-layout-switch"], reps),
        ("grid", NX, nx_set, ["tmux-5pane-type", "tmux-5pane-scroll", "tmux-layout-switch"], reps),
        ("pixels", VNC, [f for f in families if f != "cascadia~twin"] + ["cascadia~twin"] + fonts.size_configs(),
         ["tmux-5pane-scroll", "tmux-layout-switch"], 1),
    ] + [("grid", t, ["cascadia", "dejavu", "cascadia+none-full"],
          ["tmux-5pane-scroll", "tmux-layout-switch"], 1) for t in NX_VARIANTS]
    jobs = []
    for rep in range(reps):
        for mode, transport, cfgs, loads, n in blocks:
            if rep >= n:
                continue
            for workload in loads:
                order = cfgs if rep % 2 == 0 else list(reversed(cfgs))
                jobs += [Job(mode, transport, c, workload, rep) for c in order]
    return jobs


def checked_plan(reps=2):
    """The figures that depend on an undisturbed machine, for the configurations that matter most."""
    cfgs = fonts.family_configs() + fonts.mode_configs((fonts.BASELINE,))
    jobs = []
    for rep in range(reps):
        for workload in ("tmux-5pane-scroll", "tmux-layout-switch"):
            jobs += [Job("grid", VNC, c, workload, rep) for c in (cfgs if rep % 2 == 0 else list(reversed(cfgs)))]
    return jobs


def nx_bytes(out, log):
    """NX bytes depend on what the session's caches already hold, so: a fresh NX session for every
    configuration, the same workloads in the same order. Not timed; waits while others time."""
    os.makedirs(out, exist_ok=True)
    cfgs = fonts.family_configs() + fonts.mode_configs((fonts.BASELINE,))
    for cfg in cfgs:
        path = os.path.join(out, cfg + ".json")
        if os.path.exists(path):
            continue
        while os.path.exists(common.FLAG):
            time.sleep(5)
        result = {}
        with transports.make(NX, *common.SCREEN["grid"]) as transport:
            for workload in ("tmux-5pane-type", "tmux-5pane-scroll", "tmux-layout-switch"):
                record = measure(Job("grid", NX, cfg, workload, 0), transport, {})
                if record["error"]:
                    raise RuntimeError("%s %s: %s" % (cfg, workload, record["error"]))
                result[workload] = record["metrics"]["bytes"]
        with open(path, "w") as f:
            json.dump(result, f)
        log("nx bytes %s %s" % (cfg, result))


class _Wire(object):
    """The byte counter in the shape the harness's measurements read."""

    def __init__(self, transport):
        self.transport = transport

    def stats(self):
        return {"bytes": self.transport.bytes()}


class _View(object):
    def __init__(self, **kw):
        self.__dict__.update(kw)


def _scene_grid(job, grids):
    if job.mode == "grid":
        common.set_grid()
    else:
        common.set_grid(*grids[job.cfg])


def measure(job, transport, grids):
    """One run; returns a record. Errors are recorded, not raised."""
    wl = workloads.WORKLOADS[job.workload]
    record = {"job": dict(job._asdict()), "metrics": {}, "error": None}
    m = record["metrics"]
    try:
        _scene_grid(job, grids)
        with common.session(transport, job.cfg, wl.command, job.mode, settle=False) as s:
            s.damage.wait_quiet(500, 15.0)
            record.update(geometry=s.geometry, cell=s.cell, fonts=s.mapped)
            view = _View(window=s.watch, pid=s.term.pid)
            xs = _View(display=transport.display, pid=transport.pid)
            if wl.load:
                open(s.ctx.go_path, "w").close()
                time.sleep(runner.LOAD_WARMUP_S)
            s.damage.reset()
            wire = _Wire(transport)
            b0, t0 = transport.bytes(), time.monotonic()
            tcpu, xcpu = proc_cpu_s(s.term.pid), proc_cpu_s(transport.pid)
            ccpu = transport.client_cpu_s()
            if wl.kind == "zoom":
                runner._measure_zoom(view, xs, wire, None, s.ctx, m)
                for action in ("zoom", "unzoom"):
                    m[action + "_bytes"] = m.pop(action + "_vnc_bytes")
            else:
                runner._measure_latency(view, xs, None, m, wl, s.geometry)
            s.damage.wait_quiet(runner.QUIET_MS, 1.0)
            m["duration_s"] = time.monotonic() - t0
            m["bytes"] = transport.bytes() - b0
            m["term_cpu_s"] = proc_cpu_s(s.term.pid) - tcpu
            m["server_cpu_s"] = proc_cpu_s(transport.pid) - xcpu
            if transport.name == "nx":
                m["client_cpu_s"] = transport.client_cpu_s() - ccpu
            if wl.kind != "zoom":
                m["events"] = len(m["latency_ms"])
                m["missed"] = sum(1 for v in m["latency_ms"] if v is None)
    except Exception as e:  # noqa: BLE001 - one broken run must not stop the study
        record["error"] = "%s: %s" % (type(e).__name__, str(e)[:1500])
    return record


def run(jobs, out, grids, log):
    """Run `jobs` in slices, holding the flag only while timing. Done jobs are skipped."""
    os.makedirs(out, exist_ok=True)

    def path(job):
        return os.path.join(out, "%s-%s-%s-%s-%d.json" % (job.mode, label(job.transport), job.cfg, job.workload,
                                                          job.rep))

    def done(job):
        try:
            with open(path(job)) as f:
                return json.load(f)["error"] is None
        except (OSError, ValueError):
            return False

    todo = [j for j in jobs if not done(j)]
    log("%d of %d runs to do" % (len(todo), len(jobs)))
    current, transport, spent = None, None, 0.0
    try:
        while todo:
            with common.timed(log) as busy:
                began = time.monotonic()
                while todo and time.monotonic() - began < SLICE_S:
                    job = todo.pop(0)
                    key = (job.transport, common.SCREEN[job.mode])
                    if key != current:
                        if transport:
                            transport.__exit__(None, None, None)
                        transport, current = None, None
                        transport = transports.make(job.transport, *key[1]).__enter__()
                        current = key
                    for attempt in range(1, ATTEMPTS + 1):
                        before = common.wait_foreign_idle()
                        t0, probe = time.monotonic(), common.Foreign()
                        record = measure(job, transport, grids)
                        record.update(foreign_before=before, foreign=probe.fraction(), attempt=attempt,
                                      wall_s=time.monotonic() - t0)
                        if record["foreign"] <= common.FOREIGN_LIMIT:
                            break
                        log("others used %.0f%% of the CPUs during this run" % (100 * record["foreign"]))
                    with open(path(job), "w") as f:
                        json.dump(record, f)
                    log("%s %s %s %s it=%d %.1fs foreign %.0f%% %s" % (
                        job.mode, label(job.transport), job.cfg, job.workload, job.rep, record["wall_s"],
                        100 * record["foreign"], record["error"] or ""))
                    if record["error"] and transport:          # a fresh server after a failure
                        transport.__exit__(None, None, None)
                        transport, current = None, None
                spent += time.monotonic() - began
                log("timed %.1f min so far, %d runs left" % (spent / 60, len(todo)))
            if todo:
                time.sleep(GAP_S)
    finally:
        if transport:
            transport.__exit__(None, None, None)
    return spent
