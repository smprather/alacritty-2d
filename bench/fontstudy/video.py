"""A stand-in for NoMachine 4 and later, which mostly stream the desktop as video.

Capture is a replay, apart from any timing: a key is sent, the screen is left to settle and is read
once, so every font gets the same sequence of screen states whatever the machine is doing. The states
are then encoded as consecutive frames of a 30 fps stream (an unchanged screen sends nothing). The
first frame is a key frame and is reported apart; "per update" is the mean of the others.
"""

import json
import os
import resource
import subprocess
import tempfile
import time

import numpy as np
from PIL import Image

from fontstudy import common, fonts, run, transports
from xtrp import workloads, xlat
from xtrp.display import XServer

# scene -> (workload, keys sent)
SCENES = (("scroll", "nvim-lines", 20), ("layout", "tmux-layout-switch", 12), ("typing", "shell-echo", 20))
ENCODERS = (
    ("x264-superfast", ["-c:v", "libx264", "-preset", "superfast", "-tune", "zerolatency", "-crf", "25",
                        "-x264-params", "keyint=infinite", "-f", "h264"]),
    ("x264-ultrafast", ["-c:v", "libx264", "-preset", "ultrafast", "-tune", "zerolatency", "-crf", "25",
                        "-x264-params", "keyint=infinite", "-f", "h264"]),
    ("vp8", ["-c:v", "libvpx", "-deadline", "realtime", "-cpu-used", "8", "-crf", "25", "-b:v", "8M",
             "-lag-in-frames", "0", "-auto-alt-ref", "0", "-g", "100000", "-f", "ivf"]),
)


def jobs():
    """[(mode, config)]: the same cells for every configuration, and the same window for the
    families and sizes."""
    families = list(fonts.FAMILIES)
    return ([("grid", c) for c in families + fonts.mode_configs(("cascadia",)) + fonts.size_configs()]
            + [("pixels", c) for c in families + fonts.size_configs()])


def capture(out, grids, log):
    base = os.path.join(out, "video")
    for mode, name in jobs():
        directory = os.path.join(base, "%s-%s" % (mode, name))
        if os.path.isfile(os.path.join(directory, "done")):
            continue
        os.makedirs(directory, exist_ok=True)
        with XServer("xvfb", *common.SCREEN[mode]) as xs:
            transport = transports.Vnc(*common.SCREEN[mode])
            transport.display = transport.term_display = xs.display
            for scene, workload, keys in SCENES:
                while os.path.exists(common.FLAG):      # others are timing
                    time.sleep(5)
                if mode == "grid":
                    common.set_grid()
                else:
                    common.set_grid(*grids[name])
                wl = workloads.WORKLOADS[workload]
                with common.session(transport, name, wl.command, mode) as s:
                    ppm = os.path.join(s.ctx.workdir, "shot.ppm")
                    for i in range(keys + 1):
                        if i:
                            xlat.latency(xs.display, s.watch, 1, 250, key="a")
                        xlat.shot(xs.display, s.watch, ppm)
                        Image.open(ppm).save(os.path.join(directory, "%s-%03d.png" % (scene, i)),
                                             compress_level=1)
        open(os.path.join(directory, "done"), "w").close()
        log("captured %s %s" % (mode, name))


def _cpu_children():
    r = resource.getrusage(resource.RUSAGE_CHILDREN)
    return r.ru_utime + r.ru_stime


def _ffmpeg(args, data=None):
    return subprocess.run(["ffmpeg", "-hide_banner", "-loglevel", "error", "-y"] + args, input=data,
                          stdout=subprocess.PIPE, check=True, timeout=300).stdout


def _raw_input(width, height, path="-"):
    return ["-f", "rawvideo", "-pix_fmt", "rgb24", "-s", "%dx%d" % (width, height), "-r", "30", "-i", path]


def _quality(original, decoded):
    """Over the text (pixels of the original that are not near black): PSNR of RGB, and the mean error
    of the colour differences R-G and B-G, which is where coloured fringes and 4:2:0 show."""
    a, b = original.astype(np.int16), decoded.astype(np.int16)
    ink = a.max(axis=2) > 24
    diff = (a - b)[ink].astype(np.float64)
    chroma = np.abs(np.stack([diff[:, 0] - diff[:, 1], diff[:, 2] - diff[:, 1]]))
    return 10 * np.log10(255.0 ** 2 / max(float((diff ** 2).mean()), 1e-9)), float(chroma.mean())


def _ssim(original, decoded):
    """Mean SSIM of luma over the 8x8 blocks that hold text."""
    weights = np.array([0.299, 0.587, 0.114], np.float32)
    h, w = original.shape[0] // 8 * 8, original.shape[1] // 8 * 8

    def blocks(image):
        return (image[:h, :w].astype(np.float32) @ weights).reshape(h // 8, 8, w // 8, 8).swapaxes(1, 2)

    x, y = blocks(original), blocks(decoded)
    mx, my = x.mean((2, 3)), y.mean((2, 3))
    vx, vy = x.var((2, 3)), y.var((2, 3))
    cov = (x * y).mean((2, 3)) - mx * my
    c1, c2 = 6.5025, 58.5225
    s = ((2 * mx * my + c1) * (2 * cov + c2)) / ((mx ** 2 + my ** 2 + c1) * (vx + vy + c2))
    return float(s[x.max((2, 3)) > 24].mean())


def encode_one(directory, scene, keys, args, work):
    frames = [np.asarray(Image.open(os.path.join(directory, "%s-%03d.png" % (scene, i))).convert("RGB"))
              for i in range(keys + 1)]
    height, width = frames[0].shape[:2]
    raw = os.path.join(work, "in.rgb")
    with open(raw, "wb") as f:
        for frame in frames:
            f.write(frame.tobytes())
    stream = os.path.join(work, "out.bin")
    before = _cpu_children()
    _ffmpeg(_raw_input(width, height, raw) + ["-pix_fmt", "yuv420p", "-threads", "1"] + args + [stream])
    cpu = _cpu_children() - before
    probe = subprocess.run(["ffprobe", "-v", "error", "-show_entries", "packet=size", "-of", "csv=p=0", stream],
                           stdout=subprocess.PIPE, check=True, universal_newlines=True, timeout=120).stdout
    sizes = [int(v.split(",")[0]) for v in probe.split()]
    pixels = _ffmpeg(["-i", stream, "-f", "rawvideo", "-pix_fmt", "rgb24", "-"])
    decoded = np.frombuffer(pixels, np.uint8).reshape(-1, height, width, 3)
    if len(decoded) != len(frames) or len(sizes) != len(frames):
        raise RuntimeError("%s %s: %d frames in, %d packets, %d out" % (directory, scene, len(frames), len(sizes),
                                                                       len(decoded)))
    picked = range(1, len(frames), 3)
    quality = [_quality(frames[i], decoded[i]) for i in picked]
    return {"key_frame_bytes": sizes[0], "bytes_per_update": float(np.mean(sizes[1:])),
            "cpu_ms_per_frame": 1000.0 * cpu / len(frames),
            "psnr_text": float(np.mean([q[0] for q in quality])),
            "chroma_error": float(np.mean([q[1] for q in quality])),
            "ssim_text": float(np.mean([_ssim(frames[i], decoded[i]) for i in picked]))}, decoded


def encode(out, log):
    path = os.path.join(out, "video.json")
    try:
        with open(path) as f:
            results = json.load(f)
    except OSError:
        results = {}
    base = os.path.join(out, "video")
    crops = []
    todo = [j for j in jobs() if "%s-%s" % j not in results]
    while todo:
        with common.timed(log):
            began = time.monotonic()
            while time.monotonic() - began < run.SLICE_S:
                if not todo:
                    break
                mode, name = todo.pop(0)
                directory = os.path.join(base, "%s-%s" % (mode, name))
                entry = {}
                with tempfile.TemporaryDirectory(prefix="xtrp-video-") as work:
                    for scene, _, keys in SCENES:
                        for encoder, args in ENCODERS:
                            entry["%s/%s" % (scene, encoder)], decoded = encode_one(directory, scene, keys,
                                                                                   args, work)
                            if scene == "scroll" and mode == "grid" and name.startswith("cascadia") \
                                    and encoder != "x264-ultrafast":
                                crops.append((name, encoder, decoded[5][19:19 * 4, 36:36 + 200].copy()))
                results["%s-%s" % (mode, name)] = entry
                with open(path, "w") as f:
                    json.dump(results, f, indent=1, sort_keys=True)
                log("encoded %s %s" % (mode, name))
        if todo:
            time.sleep(run.GAP_S)
    if crops:                       # decoded text, 4x, to judge readability by eye
        h, w = crops[0][2].shape[:2]
        sheet = Image.new("RGB", (w * 4 * 2, (h * 4 + 4) * ((len(crops) + 1) // 2)), (90, 90, 90))
        for i, (_, _, crop) in enumerate(crops):
            sheet.paste(Image.fromarray(crop).resize((w * 4, h * 4), Image.NEAREST),
                        (w * 4 * (i % 2), (h * 4 + 4) * (i // 2)))
        sheet.save(os.path.join(base, "crops.png"))
        log("crops.png rows: " + ", ".join("%s %s" % c[:2] for c in crops))


def study(out, log):
    with open(os.path.join(out, "looks.json")) as f:
        grids = {name: v["pixel_grid"] for name, v in json.load(f).items()}
    capture(out, grids, log)
    encode(out, log)
