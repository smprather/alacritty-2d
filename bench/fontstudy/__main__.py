"""bench/font-study [stage ...] [--out DIR]: how much do fonts matter to this terminal over a remote
desktop? Stages, in order (all by default):

  looks    cell sizes, ink per cell, the font really in use, the comparison sheet   (not timed, 2 min)
  timed    latency, CPU and bytes on TigerVNC and on nxagent/nxproxy               (about 75 min)
  checked  CPU and time again where they matter most, with others' CPU use watched  (about 13 min)
  nxbytes  NX bytes, each configuration from a fresh session; not timed           (about 8 min)
  video    bytes, encoder CPU and text quality of an H.264 / VP8 desktop stream    (about 15 min)
  report   <out>/tables.md from whatever has been measured

A stage run again on the same --out directory keeps the runs it already has.
"""

import argparse
import json
import os
import sys
import time

from fontstudy import common, fonts, looks, report, run, video

STAGES = ("looks", "timed", "checked", "nxbytes", "video", "report")
_REPO = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))


def log(line):
    sys.stderr.write(time.strftime("%H:%M:%S ") + line + "\n")
    sys.stderr.flush()


def main():
    parser = argparse.ArgumentParser(prog="bench/font-study", description=__doc__,
                                     formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("stage", nargs="*", help=" ".join(STAGES))
    parser.add_argument("--out", help="output directory (default results/raw/<date>-fonts)")
    args = parser.parse_args()
    stages = args.stage or list(STAGES)
    if set(stages) - set(STAGES):
        parser.error("stages are %s" % ", ".join(STAGES))
    out = args.out or os.path.join(_REPO, "results", "raw", time.strftime("%Y%m%d-fonts"))
    os.makedirs(out, exist_ok=True)
    fonts.prepare()
    if "looks" in stages:
        configs = fonts.family_configs() + fonts.mode_configs() + fonts.size_configs()
        looks.sheet(out, looks.look(out, configs, log), os.path.join(out, "sheet.png"))
    if "timed" in stages:
        with open(os.path.join(out, "looks.json")) as f:
            grids = {name: v["pixel_grid"] for name, v in json.load(f).items()}
        spent = run.run(run.plan(), os.path.join(out, "runs"), grids, log)
        log("timed stage: %.1f minutes with the flag up" % (spent / 60))
    if "checked" in stages:
        spent = run.run(run.checked_plan(), os.path.join(out, "checked"), {}, log)
        log("checked stage: %.1f minutes with the flag up" % (spent / 60))
    if "nxbytes" in stages:
        run.nx_bytes(os.path.join(out, "nxbytes"), log)
    if "video" in stages:
        video.study(out, log)
    if "report" in stages:
        report.write(out)


if __name__ == "__main__":
    main()
