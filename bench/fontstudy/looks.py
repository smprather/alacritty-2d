"""Untimed: what each configuration looks like. Cell sizes, ink and edges per cell, a check that the
right face is in use (common.session does that for every terminal), and the comparison sheet."""

import json
import os
import time

import numpy as np
from PIL import Image, ImageDraw, ImageFont

from fontstudy import common, fonts, transports
from xtrp import workloads, xlat
from xtrp.display import XServer

SHEET_GRID = (64, 8)
ESC = "\x1b["
SAMPLE = (
    "\x1b[?25l"
    "\ue7c5 \x1b[1mnvim\x1b[0m  \ue61e src/grid.c  \ue0a0 main   \uf07b build  \uf120  \uf00c 2  \uf00d 0\r\n"
    " 12 \x1b[35mstatic int\x1b[0m wrap(Grid *g, \x1b[35mint\x1b[0m cols) {  \x1b[3;36m// il1|I O0o rnm cl d\x1b[0m\r\n"
    " 13   \x1b[33mif\x1b[0m (g->len[\x1b[31m0\x1b[0m] >= cols && !g->wrap) \x1b[33mreturn\x1b[0m -1;  {}[] ~^'\"`\r\n"
    " 14   printf(\x1b[32m\"%s: %5.2f%%\\n\"\x1b[0m, name, 100.0 * rate);  8B 5S 6G 2Z\r\n"
    "\x1b[34msrc/net/ring28.c:3241:1:\x1b[0m \x1b[1;35mwarning:\x1b[0m unused 'tmp' [-Wunused]\r\n"
    "\x1b[38;5;244mdim comment text, grey on black: the quick brown fox 0123456789\x1b[0m\r\n"
    "\u250c\u2500\u252c\u2500\u2510 \u2502 \u251c\u2524 \u2514\u2534\u2518  \x1b[7m reverse video \x1b[0m  \x1b[1;37mBOLD Bold bold\x1b[0m  \x1b[3mitalic fj\x1b[0m\r\n"
    "\x1b[30;42m[0] 0:nvim* 1:bash-  \ue0b0 \uf1d3 gjpqy_ \u00c5\u00c9 @#&                12:34 \x1b[0m")


def _sample_command(ctx):
    path = os.path.join(ctx.workdir, "sample")
    with open(path, "wb") as f:
        f.write(SAMPLE.encode("utf-8"))
    return ["sh", "-c", 'cat "$1"; exec sleep 600', "sh", path]


def _shot(display, window, ctx_dir):
    path = os.path.join(ctx_dir, "shot.ppm")
    xlat.shot(display, window, path)
    return Image.open(path).convert("RGB")


def density(image, cells):
    """Per cell of the scene: pixels of ink (luma-weighted coverage), pixels that differ from their left
    neighbour (what a run-length or zlib coder pays for), and the number of colours on the screen."""
    rgb = np.asarray(image).astype(np.int32)
    luma = (299 * rgb[..., 0] + 587 * rgb[..., 1] + 114 * rgb[..., 2]) // 1000
    packed = (rgb[..., 0] << 16) | (rgb[..., 1] << 8) | rgb[..., 2]
    return {"ink_px_per_cell": float(luma.sum()) / 255.0 / cells,
            "edges_per_cell": float((packed[:, 1:] != packed[:, :-1]).sum()) / cells,
            "colours": int(len(np.unique(packed)))}


def look(out, configs, log):
    """Write <out>/looks.json and the shots; return the data."""
    shots = os.path.join(out, "shots")
    os.makedirs(shots, exist_ok=True)
    data = {}
    grid = common.GRID
    with XServer("xvfb", *common.SCREEN["grid"]) as xs:
        transport = transports.Vnc(*common.SCREEN["grid"])
        transport.display = transport.term_display = xs.display
        for name in configs:
            common.set_grid()
            wl = workloads.WORKLOADS["tmux-layout-switch"]
            with common.session(transport, name, wl.command, "grid") as s:
                time.sleep(1.0)
                image = _shot(xs.display, s.watch, s.ctx.workdir)
                image.save(os.path.join(shots, name + ".scene.png"))
                entry = dict(cell=list(s.cell), fonts=s.mapped, window_px=s.geometry["window_px"],
                             pixel_grid=[common.SCREEN["pixels"][0] // s.cell[0],
                                         common.SCREEN["pixels"][1] // s.cell[1]])
                entry.update(density(image, workloads.SCENE_W * workloads.SCENE_H))
            common.GRID = SHEET_GRID
            try:
                with common.session(transport, name, _sample_command, "grid") as s:
                    time.sleep(0.5)
                    _shot(xs.display, s.watch, s.ctx.workdir).save(os.path.join(shots, name + ".sample.png"))
                    entry["fallback"] = [f for f in s.mapped
                                         if not f.startswith(("terminus", fonts.FAMILIES[fonts.config(name).family][2]))]
            finally:
                common.GRID = grid
            data[name] = entry
            log("looks: %s cell %dx%d %s" % (name, s.cell[0], s.cell[1], entry["fallback"] or ""))
    with open(os.path.join(out, "looks.json"), "w") as f:
        json.dump(data, f, indent=1, sort_keys=True)
    return data


def sheet(out, data, path):
    """One labelled picture: the sample in every family, and in every antialias mode of the baseline,
    at 1:1, with a 4x detail of the latter."""
    label_font = ImageFont.truetype(os.path.join(fonts.font_dir(), "DejaVuSansMNerdFontMono-Bold.ttf"), 14)
    title_font = label_font.font_variant(size=18)

    def panel(name, title):
        image = Image.open(os.path.join(out, "shots", name + ".sample.png"))
        cw, ch = data[name]["cell"]
        text = "%s   (%dx%d cells)" % (title, cw, ch)
        canvas = Image.new("RGB", (image.width, image.height + 22), (40, 40, 40))
        ImageDraw.Draw(canvas).text((4, 2), text, fill=(255, 220, 120), font=label_font)
        canvas.paste(image, (0, 22))
        return canvas

    groups = [("Families at 12 pt, 96 dpi, grayscale antialiasing, slight hinting",
               [panel(f, fonts.FAMILIES[f][0] + ("  [current]" if f == fonts.BASELINE else ""))
                for f in fonts.FAMILIES]),
              ("Antialiasing and hinting: CaskaydiaCove 12",
               [panel(n, fonts.config(n).mode) for n in
                ["cascadia"] + fonts.mode_configs(("cascadia",))])]
    gap, margin = 10, 12
    column = max(p.width for _, panels in groups for p in panels)
    details = []
    for name in ["cascadia"] + fonts.mode_configs(("cascadia",)) + ["terminus"]:
        image = Image.open(os.path.join(out, "shots", name + ".sample.png"))
        cw, ch = data[name]["cell"]
        crop = image.crop((cw * 40, ch * 2, cw * 55, ch * 4)).resize((cw * 15 * 4, ch * 2 * 4), Image.NEAREST)
        canvas = Image.new("RGB", (crop.width, crop.height + 22), (40, 40, 40))
        ImageDraw.Draw(canvas).text((4, 2), "4x  " + name, fill=(255, 220, 120), font=label_font)
        canvas.paste(crop, (0, 22))
        details.append(canvas)
    groups.append(("Detail, 4x", details))

    height = margin
    for _, panels in groups:
        height += 30 + sum(max(p.height for p in panels[i:i + 2]) + gap for i in range(0, len(panels), 2))
    full = Image.new("RGB", (2 * column + 3 * margin, height), (90, 90, 90))
    draw = ImageDraw.Draw(full)
    y = margin
    for title, panels in groups:
        draw.text((margin, y), title, fill=(255, 255, 255), font=title_font)
        y += 30
        for i in range(0, len(panels), 2):
            row = panels[i:i + 2]
            for j, p in enumerate(row):
                full.paste(p, (margin + j * (column + margin), y))
            y += max(p.height for p in row) + gap
    full.save(path)
