#!/usr/bin/env python3
"""Compare the CPU renderer's partial repaints with full repaints.

Two instances of Alacritty, each on its own Xvfb, get the same input. One has
ALACRITTY_CPU_FULL_REPAINT=1. After every step the windows must be identical.
What got moved, painted and presented is summed from the trace log.

    cpu-scroll-check.py path/to/alacritty [--opacity N] [--only PREFIX] [--no-compare]

Needs Xvfb, xdotool, xwd, less, nvim and tmux.
"""

import argparse
import os
import re
import shutil
import subprocess
import sys
import tempfile
import time

CONFIG = """
[window]
dimensions = { columns = 80, lines = 24 }
padding = { x = 3, y = 5 }
opacity = %s
[debug]
renderer = "cpu"
"""


# Every step is a list of xdotool commands, so both sides get the same input.
def line(text):
    return [["type", "--delay", "2", text], ["key", "Return"]]


def keys(*names, delay=150):
    return [["key", "--delay", str(delay), *names]]


def prefix(*names):
    return keys("ctrl+b", *names)


STEPS = [
    ("seq 1 200, slowly", line("clear; for i in $(seq 1 200); do echo $i; sleep 0.03; done"), 8),
    ("bulk output", line("seq 1 20000"), 2),
    ("attributes and glyphs", line("cat glyphs"), 1),
    ("move them up", line("seq 1 7"), 1),
    ("scroll region", line("printf '\\e[5;15r\\e[15;1H'; for i in a b c d; do echo $i; "
                           "sleep .1; done; printf '\\e[r\\e[20;1H'"), 1.5),
    ("reverse index", line("printf '\\e[H\\eM\\eM\\eMtop\\e[22;1H'"), 1),
    ("fill", line("cat glyphs; seq 1 40; cat glyphs"), 1),
    ("wheel up", [["click", "--repeat", "4", "--delay", "100", "4"]], 1),
    ("wheel down", [["click", "--repeat", "2", "--delay", "100", "5"]], 1),
    ("vi mode", keys("ctrl+shift+space", *["k"] * 30), 1),
    ("vi mode selection", keys("v", *["k"] * 4), 1),
    ("vi mode off", keys("v", "ctrl+shift+space"), 1),
    ("search", keys("ctrl+shift+f", "3", "Return"), 1),
    ("search off", keys("Escape"), 1),
    ("beam cursor", line("printf '\\e[6 q'; seq 1 9"), 1),
    ("block cursor", line("printf '\\e[2 q'; clear"), 1),
    ("less", line("less file"), 1),
    ("less, a line down ten times", keys(*["j"] * 10), 1),
    ("less, a line up five times", keys(*["k"] * 5), 1),
    ("less off", keys("q"), 1),
    ("nvim", line("nvim -u NONE -i NONE file"), 2),
    ("nvim, Ctrl-E ten times", keys(*["ctrl+e"] * 10), 1),
    ("nvim, Ctrl-Y five times", keys(*["ctrl+y"] * 5), 1),
    ("nvim off", line(":q!"), 1),
    ("tmux", line("tmux -L $SOCKET -f tmux.conf new"), 2),
    ("tmux with status line", line("for i in $(seq 1 60); do echo $i; sleep 0.05; done"), 5),
    ("tmux split side by side", [*prefix("percent"), *line("clear; cat glyphs")], 2),
    ("tmux side flood", line("for i in $(seq 1 100); do echo $i word; sleep .03; done"), 6),
    ("tmux side wide glyphs",
     line("for i in $(seq 1 15); do cat glyphs; sleep .1; done"), 4),
    ("tmux both flood", [
        *line("for i in $(seq 1 90); do echo right $i; sleep .04; done"), *prefix("Left"),
        *line("for i in $(seq 1 70); do echo left $((i * 7)); sleep .05; done")], 7),
    ("tmux type under flood", [
        *line("for i in $(seq 1 150); do echo flood $i; sleep .03; done"), *prefix("Right"),
        ["type", "--delay", "60", "the quick brown fox jumps over the lazy dog"]], 7),
    ("tmux pane switch", [*keys("ctrl+u"), *prefix("Left"), *prefix("Right"), *prefix("Left")], 2),
    ("tmux copy mode", [*line("clear; seq 1 80"), *prefix("bracketleft"),
                        *keys(*["ctrl+Up"] * 12)], 2),
    ("tmux copy mode off", keys("q"), 1),
    ("tmux stacked", [["type", "exit"], ["key", "Return"], *prefix("quotedbl"),
                      *line("clear; seq 1 3")], 2),
    ("tmux stacked flood", line("for i in $(seq 1 100); do echo $i word; sleep .03; done"), 6),
    ("tmux off", line("tmux kill-server"), 1),
]

GLYPHS = (
    "\x1b[1mbold\x1b[0m \x1b[3mitalic gjy\x1b[0m \x1b[4:3mundercurl\x1b[0m "
    "\x1b[4:4mdotted\x1b[0m \x1b[4:5mdashed\x1b[0m \x1b[9mstruck\x1b[0m\n"
    "\x1b[41;33m red background \x1b[0m \u6f22\u5b57 e\u0301 \U0001f600 \u00c5\u00c9_|\n"
    "\u250c\u2500\u252c\u2500\u2510 \u2591\u2592\u2593 \U0001fb95\U0001fb96\U0001fb98\n"
)


class Side:
    def __init__(self, root, name, binary, opacity, env):
        self.dir = os.path.join(root, name)
        os.mkdir(self.dir)
        read, write = os.pipe()
        self.xvfb = subprocess.Popen(
            ["Xvfb", "-displayfd", str(write), "-screen", "0", "1280x800x24", "-nolisten", "tcp"],
            pass_fds=[write], stderr=subprocess.DEVNULL)
        os.close(write)
        with os.fdopen(read) as pipe:
            display = ":" + pipe.readline().strip()

        self.socket = f"scroll-check-{os.getpid()}-{name}"
        files = {
            "config.toml": CONFIG % opacity,
            "glyphs": GLYPHS,
            "file": "".join(f"{i:4} {'word ' * (i % 9)}\n" for i in range(1, 200)),
            # A status line without the time, which would differ between the sides.
            "tmux.conf": "set -g status-right ''\nset -g status-left 'S '\n"
                         "set -g automatic-rename off\n"
                         # Without the position and time, which can differ too.
                         "bind-key [ copy-mode -H\n",
        }
        for file, text in files.items():
            with open(os.path.join(self.dir, file), "w") as out:
                out.write(text)

        self.env = dict(os.environ, DISPLAY=display, HOME=self.dir, SOCKET=self.socket,
                        SHELL="/bin/bash", LESSHISTFILE="-", PS1="$ ", LANG="C.UTF-8", **env)
        self.env.pop("WAYLAND_DISPLAY", None)
        self.env.pop("TMUX", None)
        self.log = os.path.join(self.dir, "log")
        with open(self.log, "w") as log:
            self.term = subprocess.Popen(
                [binary, "-vvv", "--config-file", "config.toml", "--working-directory", self.dir,
                 "-e", "bash", "--norc", "--noprofile"],
                cwd=self.dir, env=self.env, stdout=log, stderr=log)

        search = ["search", "--sync", "--onlyvisible", "--pid", str(self.term.pid)]
        self.window = self.run("xdotool", *search).split()[0].decode()
        # There is no window manager to focus it.
        self.run("xdotool", "windowfocus", "--sync", self.window)
        self.run("xdotool", "mousemove", "300", "200")

    def run(self, *command):
        return subprocess.run(command, env=self.env, check=True, capture_output=True,
                              timeout=60).stdout

    def pixels(self):
        return self.run("xwd", "-silent", "-id", self.window)

    def close(self):
        subprocess.run(["tmux", "-L", self.socket, "kill-server"], env=self.env,
                       capture_output=True)
        for process in (self.term, self.xvfb):
            process.terminate()
            process.wait()


def counts(side, offset):
    """Sum the frame counts logged since `offset`."""
    with open(side.log, "rb") as log:
        log.seek(offset)
        text = log.read().decode(errors="replace")
        offset = log.tell()
    frames = re.findall(r"cpu frame: (.*)", text)
    total = {}
    for frame in frames:
        for name, value in re.findall(r"(\w+) (\d+)", frame):
            total[name] = total.get(name, 0) + int(value)
    return len(frames), total, offset


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("binary")
    parser.add_argument("--reference", help="binary for the full repaints, if not the same one")
    parser.add_argument("--opacity", default="1.0")
    parser.add_argument("--only", help="skip other steps than those starting with this")
    parser.add_argument("--no-compare", action="store_true", help="only count")
    args = parser.parse_args()

    binary = os.path.abspath(args.binary)
    steps = [s for s in STEPS if not args.only or s[0].startswith(args.only)]
    root = tempfile.mkdtemp(prefix="scroll-check-")
    sides = []
    failed = []
    try:
        sides.append(Side(root, "partial", binary, args.opacity, {}))
        if not args.no_compare:
            full = {"ALACRITTY_CPU_FULL_REPAINT": "1"}
            reference = os.path.abspath(args.reference) if args.reference else binary
            sides.append(Side(root, "full", reference, args.opacity, full))
        time.sleep(2)
        offset = 0
        for name, commands, wait in steps:
            for command in commands:
                # Started together, so timed output stays in step.
                running = [subprocess.Popen(["xdotool", *command], env=s.env) for s in sides]
                for process in running:
                    process.wait()
                time.sleep(0.15)
            time.sleep(wait)
            shots = [side.pixels() for side in sides]
            if len(set(shots)) > 1:
                time.sleep(3)
                shots = [side.pixels() for side in sides]
            same = len(set(shots)) == 1
            if not same:
                failed.append(name)
                for side, shot in zip(sides, shots):
                    with open(os.path.join(side.dir, f"{len(failed)}.xwd"), "wb") as out:
                        out.write(shot)

            frames, total, offset = counts(sides[0], offset)
            summary = " ".join(f"{key} {value}" for key, value in total.items())
            result = "" if args.no_compare else "same " if same else "DIFFERENT "
            print(f"{name:30} {result}frames {frames} {summary}", flush=True)
    finally:
        for side in sides:
            side.close()

    if failed:
        print(f"FAILED: {', '.join(failed)}; screenshots and logs are in {root}")
        return 1
    shutil.rmtree(root)
    if not args.no_compare:
        print("All steps identical.")
    return 0


if __name__ == "__main__":
    sys.exit(main())
