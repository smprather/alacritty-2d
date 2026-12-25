"""<out>/tables.md from the measured runs: everything relative to the current font in the same
conditions, with the noise beside it."""

import collections
import glob
import json
import math
import os

import numpy as np

from fontstudy import fonts, run

BASE = fonts.BASELINE
TWIN = BASE + "~twin"
CORE = {"vnc": ("tmux-5pane-type", "tmux-5pane-scroll", "tmux-layout-switch", "nvim-lines"),
        "nx": ("tmux-5pane-type", "tmux-5pane-scroll", "tmux-layout-switch")}
# nvim-lines is not run for the other antialias modes and sizes: those compare on these two
PAIR = ("tmux-5pane-scroll", "tmux-layout-switch")
NX_LABEL = run.label(run.NX)
MEASURES = ("bytes", "cpu", "time")
MIN_NOISE = 0.05


def _median(values):
    values = [v for v in values if v is not None]
    return float(np.median(values)) if values else None


def _stats(record):
    """One run as {name: number}."""
    m = record["metrics"]
    out = {"bytes": m["bytes"], "cpu": 1000.0 * (m["term_cpu_s"] + m["server_cpu_s"]),
           "term_cpu": 1000.0 * m["term_cpu_s"], "server_cpu": 1000.0 * m["server_cpu_s"],
           "rate": m["bytes"] / m["duration_s"]}
    if "client_cpu_s" in m:
        out["client_cpu"] = 1000.0 * m["client_cpu_s"]
    for name in ("latency_ms", "complete_ms"):
        if name in m:
            out[name] = _median(m[name])
    if "zoom_complete_ms" in m:
        for name in ("zoom_complete_ms", "unzoom_complete_ms", "zoom_bytes", "unzoom_bytes"):
            out[name] = _median(m[name])
    else:
        out["time"] = out.get("complete_ms") or out.get("latency_ms")
    return out


def load(out, sub="runs"):
    """{(mode, transport label, config, workload): [stats of each repetition]} and the failures."""
    data, errors = collections.defaultdict(list), []
    for path in sorted(glob.glob(os.path.join(out, sub, "*.json"))):
        with open(path) as f:
            r = json.load(f)
        j = r["job"]
        if r["error"]:
            errors.append("%s %s %s %s: %s" % (j["mode"], j["transport"], j["cfg"], j["workload"], r["error"][:200]))
            continue
        data[j["mode"], run.label(j["transport"]), j["cfg"], j["workload"]].append(_stats(r))
    return data, errors


def nx_fresh(out):
    """{config: {workload: bytes}} from the fresh-session NX pass."""
    result = {}
    for path in glob.glob(os.path.join(out, "nxbytes", "*.json")):
        with open(path) as f:
            result[os.path.basename(path)[:-5]] = json.load(f)
    return result


def nx_bytes_index(fresh, cfg, base=BASE):
    if cfg not in fresh or base not in fresh:
        return None
    logs = [math.log(fresh[cfg][w] / float(fresh[base][w])) for w in fresh[base]]
    return math.exp(sum(logs) / len(logs))


def mean(data, key, name):
    values = [s[name] for s in data.get(key, ()) if s.get(name) is not None]
    return sum(values) / len(values) if values else None


def index(data, mode, transport, cfg, measure, workloads, base=BASE):
    """Geometric mean over `workloads` of cfg's figure over the baseline's, or None."""
    logs = []
    for w in workloads:
        a, b = mean(data, (mode, transport, cfg, w), measure), mean(data, (mode, transport, base, w), measure)
        if not a or not b:
            return None
        logs.append(math.log(a / b))
    return math.exp(sum(logs) / len(logs))


def noise(data, transport, measure, workloads, mode="grid"):
    """How far two measurements of the same thing differ: the A/A index, and the typical and large
    (90th percentile) difference between the two repetitions of a configuration's index."""
    twin = index(data, mode, transport, TWIN, measure, workloads)
    configs = sorted({k[2] for k in data if k[0] == mode and k[1] == transport})
    spread = []
    for cfg in configs:
        ratios = []
        for w in workloads:
            reps = [s.get(measure) for s in data.get((mode, transport, cfg, w), ())]
            if len(reps) == 2 and all(reps):
                ratios.append(math.log(reps[0] / reps[1]))
        if len(ratios) == len(workloads):
            spread.append(abs(math.exp(sum(ratios) / len(ratios)) - 1))
    typical = float(np.median(spread)) if spread else None
    large = float(np.percentile(spread, 90)) if spread else None
    aa = None if twin is None else abs(twin - 1)
    limit = max([MIN_NOISE] + [v for v in (aa, large) if v is not None])
    return {"aa": aa, "typical": typical, "p90": large, "limit": limit}


def cell(value, limit=None):
    """A ratio to the baseline; "~" means the same within noise."""
    if value is None:
        return "-"
    if limit is not None and abs(value - 1) <= limit:
        return "~%.2f" % value
    return "%.2f" % value


def table(header, rows):
    return ["| " + " | ".join(header) + " |", "|" + "---|" * len(header)] + [
        "| " + " | ".join(str(c) for c in row) + " |" for row in rows] + [""]


def video_index(video, mode, cfg, encoder, field="bytes_per_update"):
    a, b = video.get("%s-%s" % (mode, cfg)), video.get("%s-%s" % (mode, BASE))
    if not a or not b:
        return None
    logs = [math.log(a[k][field] / b[k][field]) for k in a if k.endswith("/" + encoder)]
    return math.exp(sum(logs) / len(logs))


def video_mean(video, mode, cfg, encoder, field):
    entry = video.get("%s-%s" % (mode, cfg))
    if not entry:
        return None
    return float(np.mean([v[field] for k, v in entry.items() if k.endswith("/" + encoder)]))


def _fmt(value, pattern="%.3g"):
    return "-" if value is None else pattern % value


def write(out):
    data, errors = load(out)
    with open(os.path.join(out, "looks.json")) as f:
        looks = json.load(f)
    try:
        with open(os.path.join(out, "video.json")) as f:
            video = json.load(f)
    except OSError:
        video = {}
    lines = []
    checked, more = load(out, "checked")
    errors += more
    fresh = nx_fresh(out)

    limits = {(t, m): noise(data, t_label, m, CORE[t]) for t, t_label in (("vnc", "vnc"), ("nx", NX_LABEL))
              for m in MEASURES}
    lines += ["## Noise", ""]
    lines += table(["transport", "figure", "A/A (same font, two names)", "rep to rep, typical", "rep to rep, 90th pct",
                    "called the same within"],
                   [[t, m] + [_fmt(None if v is None else 100 * v, "%.1f%%") for v in
                             (limits[t, m]["aa"], limits[t, m]["typical"], limits[t, m]["p90"], limits[t, m]["limit"])]
                    for t in ("vnc", "nx") for m in MEASURES])
    aa_nx = abs((nx_bytes_index(fresh, TWIN) or 1.0) - 1)
    nx_limit = max(0.10, aa_nx)
    lines += ["NX bytes depend on what the session's caches hold, so the NX byte columns below come from a fresh "
              "session per configuration instead (A/A %.1f%%, one run each; called the same within %.0f%%)."
              % (100 * aa_nx, 100 * nx_limit), ""]
    checked_limits = {}
    if checked:
        checked_limits = {m: noise(checked, "vnc", m, PAIR) for m in MEASURES}
        lines += ["The `checked` runs (TigerVNC, scrolling and layout switches, others' CPU use watched):", ""]
        lines += table(["figure", "A/A", "rep to rep, typical", "rep to rep, 90th pct", "called the same within"],
                       [[m] + [_fmt(None if v is None else 100 * v, "%.1f%%") for v in
                               (checked_limits[m]["aa"], checked_limits[m]["typical"], checked_limits[m]["p90"],
                                checked_limits[m]["limit"])] for m in MEASURES])

    def three(transport, mode, cfg, workloads):
        label = "vnc" if transport == "vnc" else NX_LABEL
        out = [cell(index(data, mode, label, cfg, m, workloads), limits[transport, m]["limit"]) for m in MEASURES]
        if transport == "nx":
            out[0] = cell(nx_bytes_index(fresh, cfg), nx_limit)
        return out

    def vid(mode, cfg):
        return [cell(video_index(video, mode, cfg, e), MIN_NOISE) for e in ("x264-superfast", "vp8")] + [
            cell(video_index(video, mode, cfg, "x264-superfast", "cpu_ms_per_frame"), 0.15)]

    lines += ["## Families at 12 pt: the same cells (identical text, 190x55 tmux)", "",
              "Relative to %s; below 1 is cheaper; `~` is within noise. time: key to screen complete." % BASE, ""]
    rows = []
    for name in fonts.FAMILIES:
        lk = looks[name]
        rows.append([name, "%dx%d" % tuple(lk["cell"]), "%.1f" % lk["ink_px_per_cell"],
                     "%.1f" % lk["edges_per_cell"]] + three("vnc", "grid", name, CORE["vnc"])
                    + three("nx", "grid", name, CORE["nx"]) + vid("grid", name))
    header = ["family", "cell px", "ink px/cell", "edges/cell", "VNC bytes", "VNC CPU", "VNC time", "NX bytes",
              "NX CPU", "NX time", "H.264 bytes", "VP8 bytes", "H.264 CPU"]
    lines += table(header, rows)
    if checked:
        lines += ["## CPU and time, checked runs (TigerVNC, scrolling and layout switches, same cells)", ""]
        lines += table(["config", "terminal + X server CPU", "time to screen complete"],
                       [[c, cell(index(checked, "grid", "vnc", c, "cpu", PAIR), checked_limits["cpu"]["limit"]),
                         cell(index(checked, "grid", "vnc", c, "time", PAIR), checked_limits["time"]["limit"])]
                        for c in fonts.family_configs() + fonts.mode_configs((BASE,))])

    lines += ["## Families at 12 pt: the same window (maximised, 1920x1080)", "",
              "tmux fills the grid that fits, so a font with small cells shows, and sends, more text.", ""]
    rows = []
    for name in list(fonts.FAMILIES) + [TWIN]:
        lk = looks[name]
        cols, rws = lk["pixel_grid"]
        rows.append([name, "%dx%d" % (cols, rws), cell(cols * rws / float(np.prod(looks[BASE]["pixel_grid"])))]
                    + [cell(index(data, "pixels", "vnc", name, m, PAIR)) for m in MEASURES]
                    + (vid("pixels", name) if name != TWIN else ["-"] * 3))
    lines += table(["family", "grid", "cells shown", "VNC bytes", "VNC CPU", "VNC time", "H.264 bytes", "VP8 bytes",
                    "H.264 CPU"], rows)
    lines += ["One run each here: the A/A row (%s) is the only noise estimate." % TWIN, ""]

    lines += ["## Antialiasing and hinting", "",
              "Each family against its own gray-slight; same cells; scrolling and layout switches.", ""]
    rows = []
    for family in fonts.AA_FAMILIES:
        for mode in fonts.MODES:
            name = family if mode == "gray-slight" else "%s+%s" % (family, mode)
            row = [family, mode, "%.1f" % looks[name]["edges_per_cell"], looks[name]["colours"]]
            row += [cell(index(data, "grid", "vnc", name, m, PAIR, family), limits["vnc", m]["limit"])
                    for m in MEASURES]
            row += [cell(nx_bytes_index(fresh, name, family), nx_limit) if family == BASE else "-"]
            row += [cell(index(data, "grid", NX_LABEL, name, m, PAIR, family), limits["nx", m]["limit"])
                    for m in MEASURES[1:]]
            if family == BASE:
                row += [cell(video_index(video, "grid", name, e), MIN_NOISE) for e in ("x264-superfast", "vp8")]
                for encoder in ("x264-superfast", "vp8"):
                    row.append("%s / %s / %s" % (
                        _fmt(video_mean(video, "grid", name, encoder, "psnr_text"), "%.1f"),
                        _fmt(video_mean(video, "grid", name, encoder, "chroma_error"), "%.1f"),
                        _fmt(video_mean(video, "grid", name, encoder, "ssim_text"), "%.3f")))
            else:
                row += ["-"] * 4
            rows.append(row)
    lines += table(["family", "mode", "edges/cell", "colours", "VNC bytes", "VNC CPU", "VNC time", "NX bytes", "NX CPU",
                    "NX time", "H.264 bytes", "VP8 bytes", "H.264 PSNR dB / colour err / SSIM",
                    "VP8 PSNR / colour err / SSIM"], rows)

    lines += ["## Size (%s)" % BASE, "", "Against 12 pt; scrolling and layout switches.", ""]
    rows = []
    for name in ["%s@10" % BASE, "%s@11" % BASE, BASE, "%s@14" % BASE]:
        lk = looks[name]
        rows.append([fonts.config(name).pt, "%dx%d" % tuple(lk["cell"]), "%dx%d" % tuple(lk["pixel_grid"])]
                    + [cell(index(data, "grid", "vnc", name, m, PAIR), limits["vnc", m]["limit"]) for m in MEASURES]
                    + [cell(index(data, "pixels", "vnc", name, m, PAIR)) for m in MEASURES]
                    + [cell(video_index(video, "grid", name, "x264-superfast"), MIN_NOISE),
                       cell(video_index(video, "pixels", name, "x264-superfast"), MIN_NOISE)])
    lines += table(["pt", "cell px", "grid in the window", "same cells: bytes", "CPU", "time", "same window: bytes",
                    "CPU", "time", "H.264 bytes, same cells", "same window"], rows)

    lines += ["## What the current font costs (absolute, %s, same cells)" % BASE, "",
              "Latency: key to first changed pixels; complete: to the last paint. CPU and bytes are a whole run.", ""]
    rows = []
    for (mode, transport, cfg, w), reps in sorted(data.items()):
        if mode != "grid" or cfg != BASE:
            continue
        get = lambda name: mean(data, (mode, transport, cfg, w), name)  # noqa: E731
        rows.append([transport, w, _fmt(get("latency_ms"), "%.1f"),
                     _fmt(get("complete_ms"), "%.1f") if w != "tmux-zoom" else "%.0f zoom, %.0f unzoom" % (
                         get("zoom_complete_ms"), get("unzoom_complete_ms")),
                     "%.0f" % get("term_cpu"), "%.0f" % get("server_cpu"), _fmt(get("client_cpu"), "%.0f"),
                     "{:,.0f}".format(get("bytes") / 1000.0)])
    lines += table(["transport", "workload", "latency ms", "complete ms", "terminal CPU ms", "X server CPU ms",
                    "client CPU ms", "kB sent"], rows)

    lines += ["## Flood and zoom (some configurations, TigerVNC, ratios to %s)" % BASE, ""]
    rows = []
    for cfg in [TWIN, "dejavu", "ubuntu", "terminus", "cascadia+rgb-slight", "cascadia+none-full"]:
        def r(w, name, cfg=cfg):
            return cell(index(data, "grid", "vnc", cfg, name, (w,)))
        rows.append([cfg, r("tmux-5pane-load", "latency_ms"), r("tmux-5pane-load", "rate"), r("tmux-5pane-load", "cpu"),
                     r("tmux-zoom", "zoom_complete_ms"), r("tmux-zoom", "unzoom_complete_ms"),
                     r("tmux-zoom", "unzoom_bytes"), r("tmux-zoom", "cpu")])
    lines += table(["config", "flood: latency", "bytes/s", "CPU", "zoom complete", "unzoom complete", "unzoom bytes",
                    "zoom CPU"], rows)

    lines += ["## NX link and pack settings (25 ms RTT)", "",
              "kB per run and ms to screen complete, scrolling / layout switches.", ""]
    rows = []
    for transport in (run.NX,) + run.NX_VARIANTS:
        label = run.label(transport)
        for cfg in (BASE, "dejavu", BASE + "+none-full"):
            values = [mean(data, ("grid", label, cfg, w), n) for w in PAIR for n in ("bytes", "time")]
            if all(v is not None for v in values):
                rows.append(["%s, %s" % transport[1:3], cfg, "%.1f / %.1f" % (values[0] / 1000, values[2] / 1000),
                             "%.0f / %.0f" % (values[1], values[3])])
    lines += table(["link, pack", "config", "kB", "complete ms"], rows)

    if video:
        lines += ["## Video stream, per encoder (%s, same cells)" % BASE, ""]
        rows = []
        for scene in ("scroll", "layout", "typing"):
            for encoder in ("x264-superfast", "x264-ultrafast", "vp8"):
                v = video["grid-" + BASE]["%s/%s" % (scene, encoder)]
                rows.append([scene, encoder, "%.1f" % (v["bytes_per_update"] / 1000),
                             "%.1f" % (v["key_frame_bytes"] / 1000), "%.0f" % v["cpu_ms_per_frame"],
                             "%.1f" % v["psnr_text"], "%.3f" % v["ssim_text"]])
        lines += table(["scene", "encoder", "kB per update", "key frame kB", "encode CPU ms/frame", "PSNR dB", "SSIM"],
                       rows)

    xs = [(looks[c]["edges_per_cell"], index(data, "grid", "vnc", c, "bytes", PAIR, BASE)) for c in looks
          if "@" not in c and c != TWIN]
    xs = [(a, b) for a, b in xs if b]
    if len(xs) > 2:
        r = np.corrcoef(np.array(xs).T)[0, 1]
        lines += ["Across %d configurations, VNC bytes and edges per cell correlate with r = %.2f." % (len(xs), r), ""]
    lines += ["## Failed runs", ""] + (errors or ["none"]) + [""]
    with open(os.path.join(out, "tables.md"), "w") as f:
        f.write("\n".join(lines))
