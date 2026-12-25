"""The "alacritty" build kind: registry, pinned config, log checks, and a real window.

The tests that need Alacritty use the binary of the "alacritty-gl" build ($XTRP_ALACRITTY) and skip
when it is not there."""

import json
import os
import shutil
import tempfile
import unittest
from unittest import mock

from tests.xenv import need_tool, pid_alive
from xtrp import live, report, runner
from xtrp.display import XServer
from xtrp.model import Build, load_builds
from xtrp.terminal import KINDS, Terminal, TerminalStartError, render_alacritty


class RegistryTest(unittest.TestCase):

    def test_the_binary_comes_from_the_environment_or_the_default(self):
        with mock.patch.dict(os.environ, {"XTRP_ALACRITTY": "/opt/x/alacritty"}):
            builds = load_builds()
        self.assertEqual(builds["alacritty-gl"].exec_path, "/opt/x/alacritty")
        self.assertEqual(builds["alacritty-cpu"].exec_path, "/opt/x/alacritty")
        with mock.patch.dict(os.environ, {"XTRP_ALACRITTY": ""}):
            self.assertTrue(load_builds()["alacritty-gl"].exec_path.endswith("/target/release/alacritty"))

    def test_kinds_and_extra_config(self):
        builds = load_builds()
        self.assertEqual(builds["baseline"].kind, "xfce4-terminal")
        self.assertEqual(builds["xfce-ubuntu"].kind, "xfce4-terminal")
        self.assertEqual((builds["alacritty-gl"].kind, builds["alacritty-gl"].config), ("alacritty", ""))
        self.assertIn('renderer = "cpu"', builds["alacritty-cpu"].config)

    def test_unknown_kind_and_misplaced_config_are_refused(self):
        with self.assertRaises(ValueError):
            Build("x", "/bin/x", {}, "konsole")
        with self.assertRaises(ValueError):
            Build("x", "/bin/x", {}, config="[debug]\n")


class ConfigTest(unittest.TestCase):

    def test_pinned_values_match_the_terminalrc(self):
        text = render_alacritty("dejavu", "small")
        for line in ('dimensions = { columns = 120, lines = 40 }', 'startup_mode = "Windowed"',
                     'normal = { family = "DejaVu Sans Mono" }', 'size = 12', 'history = 1000',
                     'TERM = "xterm-256color"', 'blue = "#3f3afe"', 'foreground = "#ffffff"'):
            self.assertIn(line, text.splitlines())
        self.assertNotIn("@", text)
        self.assertIn('startup_mode = "Maximized"', render_alacritty("caskaydia", "large"))

    def test_a_config_alacritty_could_not_use_fails_the_run(self):
        build = load_builds()["alacritty-cpu"]
        term = mock.Mock(build=build)
        check = KINDS["alacritty"].check_log
        self.assertIsNone(check(term, "[INFO ] Running on X11\n"))
        for line in ("[ERROR] Config error: renderer: unknown variant `cpu`", "[WARN ] Unused config key: a",
                     "[INFO ] Using OpenGL 3.3 renderer"):
            self.assertIn(line, check(term, line + "\n"))

    def test_live_runs_know_an_alacritty_by_name(self):
        self.assertEqual(live.kind_of("/a/b/alacritty"), "alacritty")
        self.assertEqual(live.kind_of("/usr/bin/xfce4-terminal"), "xfce4-terminal")
        self.assertEqual(live.make_label("T1", "alacritty 0.18.0-dev (abc)", None, "h"), "T1 alacritty-0.18.0 h")

    def test_report_names_both_terminals(self):
        a = [{"terminal": {"kind": "alacritty", "version": "alacritty 1"}, "geometry": {"cells": [120, 40]}}]
        x = [{"terminal": {"kind": "xfce4-terminal", "version": "xfce4-terminal 1", "vte": "0.76.0"}}]
        self.assertEqual(report.describe("base", a), "base terminal: alacritty 1 (120x40 cells)")
        self.assertEqual(report.describe("cand", x), "cand terminal: xfce4-terminal 1, VTE 0.76.0")
        self.assertIn("Different terminals", report.kind_note(a, x))
        self.assertIsNone(report.kind_note(a, a))
        self.assertIsNone(report.kind_note([{}], a))


class MissingFontTest(unittest.TestCase):

    def test_a_substituted_font_is_reported(self):
        need_tool("fc-match")
        with mock.patch.dict(runner.FONTS, {"none": "No Such Family Xtrp 12"}):
            self.assertEqual(runner.missing_fonts(["none", "none"]), ["No Such Family Xtrp"])


class AlacrittyTerminalTest(unittest.TestCase):

    def setUp(self):
        need_tool("Xvfb")
        need_tool("dbus-run-session")
        self.build = load_builds()["alacritty-gl"]
        if not os.access(self.build.exec_path, os.X_OK):
            self.skipTest("no Alacritty at $XTRP_ALACRITTY")
        self.tmp = tempfile.mkdtemp(prefix="xtrp-test-")
        self.addCleanup(shutil.rmtree, self.tmp, True)
        self.xs = XServer("xvfb").start()
        self.addCleanup(self.xs.stop)

    def _terminal(self, size="small", build=None):
        return Terminal(build or self.build, self.xs.display, size, "dejavu", ["sleep", "60"], self.tmp)

    def test_small_is_120x40_large_fills_the_screen_and_stop_is_clean(self):
        for size in ("small", "large"):
            with self.subTest(size=size):
                with self._terminal(size) as t:
                    g = t.geometry(settle_s=3.0)
                    cols, rows = t.cells()
                    info = t.info()
                    pid, children = t.pid, t.descendants()
                    with open("/proc/%d/environ" % pid, "rb") as f:
                        environ = f.read().decode("utf-8", "replace")
                if size == "small":
                    self.assertEqual((cols, rows), (120, 40))
                    self.assertEqual((g["width"], g["height"]), (1200, 760))
                else:
                    self.assertGreaterEqual(g["width"], 1800, g)
                    self.assertGreater(cols, 150)
                self.assertEqual(info["kind"], "alacritty")
                self.assertTrue(info["version"].startswith("alacritty "), info)
                self.assertNotIn("WAYLAND_DISPLAY=", environ)
                self.assertIn("HOME=" + self.tmp, environ)
                self.assertFalse(pid_alive(pid))
                for child, _ in children:
                    self.assertFalse(pid_alive(child), child)

    def test_large_grid_follows_the_window_every_time(self):
        for i in range(8):
            with self.subTest(i=i), self._terminal("large") as t:
                self.assertEqual(t.cells(), (192, 56))

    def test_a_rejected_config_stops_the_terminal_and_says_why(self):
        bad = Build("bad", self.build.exec_path, self.build.env, "alacritty", config="[debug]\nnot_a_key = 1\n")
        t = self._terminal(build=bad)
        with self.assertRaises(TerminalStartError) as cm:
            t.start()
        self.assertIn("Unused config key", str(cm.exception))


if __name__ == "__main__":
    unittest.main()
