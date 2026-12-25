"""The bake-off: which builds run, how the summary marks a best value, and bench/build-bakeoff's
parts that need no compiler."""

import importlib.machinery
import importlib.util
import json
import os
import shutil
import tempfile
import unittest
from unittest import mock

from xtrp import bakeoff, runner
from xtrp.metrics import proc_rss_mb
from xtrp.model import Build, load_builds

BENCH = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))


def _load_script(name, path):
    loader = importlib.machinery.SourceFileLoader(name, path)
    module = importlib.util.module_from_spec(importlib.util.spec_from_loader(name, loader))
    loader.exec_module(module)
    return module


build_bakeoff = _load_script("build_bakeoff", os.path.join(BENCH, "build-bakeoff"))
ROW = {r.metric + "/" + r.stat: r for r in bakeoff.ROWS}


def rec(build, metrics, workload="shell-echo", kind="xfce4-terminal", errors=(), cells=(191, 56)):
    key = {"build": build, "display_kind": "xvnc", "wm": "none", "rtt_ms": None, "vnc_encoding": "tight",
           "size": "large", "font": "dejavu", "variant": "default", "workload": workload}
    return {"key": key, "metrics": metrics, "flags": {"errors": list(errors), "drain_timeout": False},
            "terminal": {"kind": kind, "version": build + " 1.0", "sha1": "ab" * 20},
            "geometry": {"cells": list(cells), "window_px": [1920, 1080]}}


class TempTest(unittest.TestCase):

    def setUp(self):
        self.tmp = tempfile.mkdtemp(prefix="xtrp-test-")
        self.addCleanup(shutil.rmtree, self.tmp, True)

    def path(self, *parts):
        return os.path.join(self.tmp, *parts)

    def write(self, name, text):
        os.makedirs(os.path.dirname(self.path(name)), exist_ok=True)
        with open(self.path(name), "w") as f:
            f.write(text)
        return self.path(name)


class BuildsTest(TempTest):

    def test_vte_builds_live_under_bake_build_unless_the_environment_says_otherwise(self):
        with mock.patch.dict(os.environ, {"XTRP_VTE084": "", "XTRP_VTE084OPT": "/opt/o"}):
            builds = load_builds()
        self.assertEqual(builds["xfce-vte084"].exec_path,
                         "/home/claude/work/bake-build/vte084/bin/xfce4-terminal")
        self.assertEqual(builds["xfce-vte084-opt"].exec_path, "/opt/o/bin/xfce4-terminal")
        self.assertTrue(builds["xfce-vte084"].optional)
        self.assertFalse(builds["baseline"].optional)

    def test_only_builds_with_a_binary_are_available(self):
        exe = self.write("there", "#!/bin/sh\n")
        os.chmod(exe, 0o755)
        registry = {"a": Build("a", exe, {}), "b": Build("b", self.path("gone"), {}),
                    "c": Build("c", self.write("data", ""), {})}
        present, missing = bakeoff.available(registry, ["a", "b", "c"])
        self.assertEqual(present, ["a"])
        self.assertEqual([name for name, _ in missing], ["b", "c"])

    def test_a_missing_optional_build_is_skipped_not_run(self):
        builds = self.write("builds.json", json.dumps({"o": {"exec": "/nonexistent/x", "env": {},
                                                             "optional": True}}))
        with mock.patch("sys.stderr") as err:
            self.assertEqual(runner.run_preset("smoke", ["o"], self.path("out"), builds_path=builds), 0)
        self.assertIn("skipped build o", "".join(c[0][0] for c in err.write.call_args_list))

    def test_presets_cover_every_workload_and_both_displays_an_even_number_of_times(self):
        runs = runner.expand("bakeoff", ["a", "b", "c", "d"])
        self.assertEqual(len(runs), 13 * 2 * 2 * 4)
        self.assertEqual([k.workload for k, _, _ in runs[:24:4]], runner.PANE_WORKLOADS)
        self.assertEqual(runner.PANE_WORKLOADS.index("tmux-zoom"),
                         runner.PANE_WORKLOADS.index("tmux-layout-switch") + 1)
        self.assertEqual({k.display_kind for k, _, _ in runs}, {"xvnc", "xvnc+x11remote"})
        self.assertEqual([k.build for k, _, _ in runs[:4]], ["a", "b", "c", "d"])
        second = [k.build for k, it, _ in runs if it == 1][:4]
        self.assertEqual(second, ["d", "c", "b", "a"])
        self.assertEqual(len(runner.expand("bakeoff-smoke", ["a"])), 13)

    def test_resident_memory_of_a_process(self):
        self.assertGreater(proc_rss_mb(os.getpid()), 1)
        self.assertIsNone(proc_rss_mb(2 ** 30))


class BestTest(unittest.TestCase):

    def cell(self, **values):
        return {name: bakeoff.summarize(v) for name, v in values.items()}

    def test_best_must_beat_the_next_by_more_than_the_noise(self):
        self.assertEqual(bakeoff.best_build(self.cell(a=[10, 10], b=[12, 12]), -1), "a")
        self.assertEqual(bakeoff.best_build(self.cell(a=[10, 10], b=[12, 12]), 1), "b")
        self.assertIsNone(bakeoff.best_build(self.cell(a=[10, 10], b=[10.4, 10.4]), -1))   # under 5%
        self.assertIsNone(bakeoff.best_build(self.cell(a=[8, 12], b=[12, 12]), -1))       # spread
        self.assertIsNone(bakeoff.best_build(self.cell(a=[1, 1]), -1))
        self.assertIsNone(bakeoff.best_build(self.cell(a=[1, 1], b=[9, 9]), 0))

    def test_rows_that_count_toolkit_structure_mark_only_between_builds_of_one_terminal(self):
        row = ROW["x11_requests/median"]
        self.assertEqual(bakeoff.sign_for(row, "shell-echo", {"xfce4-terminal"}, False), -1)
        self.assertEqual(bakeoff.sign_for(row, "shell-echo", {"xfce4-terminal", "alacritty"}, False), 0)

    def test_latency_between_terminals_needs_single_paints(self):
        row, two = ROW["latency_ms/median"], {"xfce4-terminal", "alacritty"}
        self.assertEqual(bakeoff.sign_for(row, "shell-echo", two, False), -1)
        self.assertEqual(bakeoff.sign_for(row, "shell-echo", two, True), 0)
        self.assertEqual(bakeoff.sign_for(row, "tmux-type-load", two, True), -1)           # pixel-checked
        self.assertEqual(bakeoff.sign_for(row, "shell-echo", {"xfce4-terminal"}, True), -1)

    def test_damage_area_is_never_marked_for_bulk_output(self):
        row = ROW["damage_area_px/median"]
        self.assertEqual(bakeoff.sign_for(row, "bulk-ascii", {"xfce4-terminal"}, False), 0)
        self.assertEqual(bakeoff.sign_for(row, "shell-echo", {"xfce4-terminal"}, False), -1)


class SummaryTest(unittest.TestCase):

    def records(self):
        out = []
        for build, kind, ms, cols in (("xfce-vte084", "xfce4-terminal", 20.0, 191),
                                      ("alacritty-cpu", "alacritty", 5.0, 192)):
            for _ in range(2):
                out.append(rec(build, {"latency_ms": [ms] * 9 + [ms * 3], "latency_multi_paint": 0,
                                       "x11_c2s_bytes": 1000, "x11_s2c_bytes": 24, "x11_requests": int(ms)},
                               kind=kind, cells=(cols, 56)))
        out.append(rec("alacritty-cpu", {}, workload="bulk-ascii", kind="alacritty", errors=["boom"]))
        out.append(rec("xfce-vte084", {"throughput_mb_s": 3.0, "frames": 300}, workload="fullscreen-redraw"))
        return out

    def test_a_column_per_build_with_the_best_in_bold(self):
        text = bakeoff.render_summary(self.records(), ["xfce-vte084", "alacritty-cpu"], {
            "preset": "bakeoff", "warnings": ["busy"], "skipped": [["xfce-vte084-opt", "/x"]],
            "load_before": {"busy": 0.5, "cpus": 2, "loadavg": [2.0, 1.0, 1.0]},
            "builds": {"xfce-vte084": {"commit": "abc123"}}})
        lines = text.splitlines()
        self.assertIn("> **WARNING: busy**", lines)
        self.assertIn("Skipped `xfce-vte084-opt`: no binary at `/x`.", lines)
        self.assertIn("| workload | xfce-vte084 | alacritty-cpu |", lines)
        self.assertIn("| shell-echo | 20 | **5** |", lines)                  # median
        self.assertIn("| shell-echo | 24 | **6** |", lines)                    # p90
        self.assertIn("| shell-echo | 1,024 | 1,024 |", lines)                # c2s + s2c, a tie
        self.assertIn("| shell-echo | 20 | 5 |", lines)                       # requests: never marked here
        self.assertIn("| cells (large) | 191x56 | 192x56 |", lines)
        self.assertIn("| source commit | abc123 | - |", lines)
        self.assertIn("boom", text)
        self.assertNotIn("### Throughput", text)       # only the paced workload had a figure
        self.assertIn("| fullscreen-redraw | 300 | - |", lines)

    def test_the_many_pane_rows_lead_each_display(self):
        records = [rec(b, {"drag_lag_ms": [v] * 6, "term_cpu_s": 1.0}, workload="tmux-border-drag")
                   for b, v in (("a", 100.0), ("b", 300.0))]
        text = bakeoff.render_summary(records, ["a", "b"], {"preset": "bakeoff"})
        head = text[text.index("### Many panes"):text.index("### Border drag")]
        self.assertIn("| tmux-border-drag: Border drag lag, median (ms) | **100** | 300 |", head)

    def test_workloads_are_listed_in_the_presets_order(self):
        records = [rec("a", {"term_cpu_s": 1.0}, workload=w)
                   for w in ("bulk-ascii", "tmux-border-drag", "shell-echo", "tmux-5pane-type")]
        text = bakeoff.render_summary(records, ["a"], {"preset": "bakeoff"})
        table = text[text.index("### Terminal CPU"):]
        found = [ln.split()[1] for ln in table.splitlines() if ln.startswith(("| tmux", "| shell", "| bulk"))]
        self.assertEqual(found, ["tmux-5pane-type", "tmux-border-drag", "shell-echo", "bulk-ascii"])

    def test_busy_is_cpu_use_not_the_load_average_left_from_before(self):
        quiet = {"busy": 0.02, "loadavg": [2.5, 0.2, 0.2], "cpus": 2}
        self.assertFalse(bakeoff.is_busy(quiet))
        self.assertTrue(bakeoff.is_busy(dict(quiet, busy=0.4)))

    def test_zoom_and_unzoom_are_reported_apart(self):
        metrics = {"term_cpu_s": 9.0, "xserver_cpu_s": 9.0, "vnc_bytes": 999}
        for action, base in (("zoom", 10.0), ("unzoom", 50.0)):
            for i, name in enumerate(("latency_ms", "complete_ms", "term_cpu_ms", "xserver_cpu_ms",
                                      "vnc_bytes", "x11_bytes")):
                metrics["%s_%s" % (action, name)] = [base + i] * 9 + [base * 3]
        text = bakeoff.render_summary([rec("a", metrics, workload="tmux-zoom")], ["a"], {"preset": "bakeoff"})
        head = text[text.index("### Many panes"):text.index("### ZOOM first damage")]
        for line in ("ZOOM first damage, median (ms) | 10 |", "ZOOM screen complete, median (ms) | 11 |",
                     "UNZOOM screen complete, median (ms) | 51 |", "UNZOOM terminal CPU per toggle, median (ms) | 52 |",
                     "ZOOM X server CPU per toggle, median (ms) | 13 |", "UNZOOM VNC bytes per toggle, median | 54 |",
                     "ZOOM X11 bytes per toggle, median | 15 |"):
            self.assertIn("| tmux-zoom: " + line, head)
        self.assertIn("ZOOM first damage, p90 (ms) |", head)
        self.assertNotIn("### Terminal CPU (s)", text)          # the two added up
        self.assertNotIn("### VNC bytes\n", text)


class OptionsTest(TempTest):

    def run_main(self, *argv):
        with mock.patch.object(bakeoff, "available", lambda registry, names: (list(names), [])), \
                mock.patch.object(bakeoff, "machine_load", lambda: {"busy": 0.0, "loadavg": [0, 0, 0], "cpus": 2}), \
                mock.patch.object(runner, "run_preset") as run, mock.patch.object(bakeoff, "_say"):
            bakeoff.main(list(argv) + ["--out", self.path("out")])
        return run.call_args

    def test_workload_and_build_narrow_a_run(self):
        args, _ = self.run_main("--workload", "tmux-zoom", "--workload", "tmux-bulk-split",
                                "--build", "alacritty-cpu")
        preset, builds = args[0], args[1]
        self.assertEqual(builds, ["alacritty-cpu"])
        self.assertEqual({k.workload for k, _, _ in runner.expand(preset, builds)},
                         {"tmux-zoom", "tmux-bulk-split"})
        self.assertEqual({k.display_kind for k, _, _ in runner.expand(preset, builds)},
                         {"xvnc", "xvnc+x11remote"})

    def test_without_them_the_preset_and_the_usual_builds(self):
        args, _ = self.run_main()
        self.assertEqual(args[:2], ("bakeoff", list(bakeoff.BUILDS)))

    def test_unknown_names_are_refused(self):
        for option in ("--workload", "--build"):
            with mock.patch("sys.stderr"), self.assertRaises(SystemExit):
                self.run_main(option, "nope")


class BuildScriptTest(TempTest):

    def test_pins_and_sources_of_the_three_subprojects(self):
        repo = os.path.dirname(BENCH)
        with open(os.path.join(repo, "SHA256SUMS")) as f:
            pins = build_bakeoff.read_pins(f.read())
        with open(os.path.join(repo, "build", "sources.txt")) as f:
            urls = build_bakeoff.read_sources(f.read())
        for name in build_bakeoff.WRAPS:
            self.assertEqual(len(pins[name]), 64)
            self.assertTrue(urls[name].startswith("https://github.com/"))

    def test_gcc_14_unless_a_compiler_was_chosen(self):
        have = lambda name: "/usr/bin/" + name
        self.assertEqual(build_bakeoff.compiler_env({}, have)["CXX"], "g++-14")
        self.assertEqual(build_bakeoff.compiler_env({"CXX": "clang++"}, have), {"CXX": "clang++"})
        self.assertEqual(build_bakeoff.compiler_env({}, lambda name: None), {})

    def test_only_its_own_earlier_build_is_removed(self):
        prefix = build_bakeoff.prepare_prefix(self.tmp, "a")
        self.write("a/old", "x")
        self.assertEqual(build_bakeoff.prepare_prefix(self.tmp, "a"), prefix)
        self.assertEqual(os.listdir(prefix), [build_bakeoff.MARKER])
        self.write("mine/file", "x")
        with self.assertRaises(build_bakeoff.BuildError):
            build_bakeoff.prepare_prefix(self.tmp, "mine")
        self.assertTrue(os.path.exists(self.path("mine", "file")))
        for name in ("", "..", "a/b"):
            with self.assertRaises(build_bakeoff.BuildError):
                build_bakeoff.prepare_prefix(self.tmp, name)

    def test_the_copy_leaves_out_git_and_unpacked_subprojects(self):
        for name in ("s/meson.build", "s/.git/HEAD", "s/_build/o", "s/subprojects/fmt-1/x",
                     "s/subprojects/packagefiles/y", "s/subprojects/fmt.wrap"):
            self.write(name, "x")
        build_bakeoff.copy_vte(self.path("s"), self.path("d"))
        found = sorted(os.path.relpath(os.path.join(d, n), self.path("d"))
                       for d, _, names in os.walk(self.path("d")) for n in names)
        self.assertEqual(found, ["meson.build", "subprojects/fmt.wrap", "subprojects/packagefiles/y"])

    def test_a_directory_without_meson_build_is_refused(self):
        with self.assertRaises(build_bakeoff.BuildError):
            build_bakeoff.build(self.tmp, "n", self.path("root"), 1)


if __name__ == "__main__":
    unittest.main()
