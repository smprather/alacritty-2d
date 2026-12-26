"""Launch a terminal build (xfce4-terminal, gnome-terminal or Alacritty) on a test display with pinned settings.

Alacritty gets conf/alacritty.toml.in, filled from the same values, and starts with --config-file.

xfce4-terminal settings are written twice from bench/conf/terminalrc.in: as terminalrc
(read by 1.0.4) and as an xfconf channel file (read by 1.1+, e.g. the
host's 1.2.0). The terminal runs under its own dbus-run-session so xfconfd
starts against the per-run HOME and nothing reaches a desktop session bus;
where dbus-run-session is missing (some EL8 desktops, farm nodes) it gets a
dead bus address instead, so GLib never autolaunches a daemon.
"""

import fcntl
import hashlib
import itertools
import os
import re
import select
import signal
import struct
import subprocess
import termios
import time
from xml.sax.saxutils import quoteattr

from xtrp import platform, xlat
from xtrp.display import exited, spawn, stop_group

# The spec's two window sizes: 120x40, and 1920x1080 maximised. "large" is asked of the WM with
# --maximize; with no WM the window is moved and sized to the whole screen once it maps.
SIZES = {"small": "120x40", "large": "maximised"}
_SIZE_ARGS = {"small": ["--geometry", "120x40"], "large": ["--maximize"]}
FONTS = {"caskaydia": "CaskaydiaCove Nerd Font Mono 12", "dejavu": "DejaVu Sans Mono 12"}

# conf/ sits next to the xtrp package both in the repo (bench/) and in the live bundle.
_BENCH = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
RC_TEMPLATE = os.path.join(_BENCH, "conf", "terminalrc.in")
ALACRITTY_TEMPLATE = os.path.join(_BENCH, "conf", "alacritty.toml.in")
# Pixels added to Alacritty's cell so it matches VTE's at 96 dpi. Alacritty rounds the font's
# advance down, VTE rounds up: DejaVu Sans Mono 12 is 9x19 there and 10x19 in VTE.
# Caskaydia is unmeasured.
_ALACRITTY_OFFSET = {"dejavu": (1, 0), "caskaydia": (0, 0)}
_ANSI = ("black", "red", "green", "yellow", "blue", "magenta", "cyan", "white")
# A config Alacritty cannot use is only logged, and it carries on with defaults: fail instead.
_ALACRITTY_BAD_CONFIG = ("Config error", "Unused config key", "Unable to load config", "Unable to import config")
_ALACRITTY_LOG = {"renderer": re.compile(r"Running on (?!X11|Wayland)(.+)"),
                  "text_renderer": re.compile(r"Using (.*renderer)")}
_counter = itertools.count(1)


class TerminalStartError(RuntimeError):
    pass


# Lines a terminal's private D-Bus session logs on every start; never the reason it failed.
_BUS_NOISE = re.compile(r"dbus-daemon\[\d+\]: \[session [^\]]*\] (Activating|Successfully activated)")
_ESCAPES = re.compile(r"\x1b(?:\[[0-9;?]*[ -/]*[@-~]|\][^\x07\x1b]*(?:\x07|\x1b\\)|.)")


def command_output(argv, env, seconds=3.0):
    """What `argv` prints on a terminal (a pty, TERM=xterm-256color) within `seconds`, as plain text.
    For start failures: a command that dies at once (e.g. tmux refusing to start) prints its reason
    into a window that never mapped. Stops the command's process group when the time is up."""
    master, slave = os.openpty()
    try:
        proc = subprocess.Popen(argv, env=dict(env, TERM="xterm-256color"), stdin=slave, stdout=slave,
                                stderr=slave, start_new_session=True)
    except OSError as e:
        os.close(master)
        return "cannot run %s: %s" % (argv[0], e)
    finally:
        os.close(slave)
    out = b""
    deadline = time.monotonic() + seconds
    try:
        while True:
            left = deadline - time.monotonic()
            if left <= 0 or not select.select([master], [], [], left)[0]:
                break
            try:
                chunk = os.read(master, 4096)
            except OSError:                 # EIO: the command and everything it started has exited
                break
            if not chunk:
                break
            out += chunk
    finally:
        stop_group(proc, grace_s=1.0)
        os.close(master)
    text = _ESCAPES.sub("", out.decode("utf-8", "replace")).replace("\r", "")
    return " | ".join(line.strip() for line in text.splitlines() if line.strip())[-400:]


def _kebab(key):
    return re.sub(r"(?<!^)([A-Z])", r"-\1", key).lower()


def _xfconf_value(value):
    if value in ("TRUE", "FALSE"):
        return "bool", value.lower()
    if value.isdigit():
        return "uint", value
    return "string", value


def render_settings(font, extra=None):
    """(terminalrc text, xfconf channel XML text) for FONTS[font], plus `extra` ({terminalrc key: value})."""
    with open(RC_TEMPLATE) as f:
        rc = f.read().replace("@FONT@", FONTS[font])
    rc = rc.rstrip("\n") + "\n" + "".join("%s=%s\n" % kv for kv in sorted((extra or {}).items()))
    props = []
    for line in rc.splitlines():
        line = line.strip()
        if not line or line.startswith(("[", "#")) or "=" not in line:
            continue
        key, value = line.split("=", 1)
        kind, xvalue = _xfconf_value(value)
        props.append('  <property name=%s type="%s" value=%s/>' % (quoteattr(_kebab(key)), kind, quoteattr(xvalue)))
    xml = ('<?xml version="1.0" encoding="UTF-8"?>\n\n<channel name="xfce4-terminal" version="1.0">\n'
           + "\n".join(props) + "\n</channel>\n")
    return rc, xml


def _rc_values():
    with open(RC_TEMPLATE) as f:
        return dict(line.strip().split("=", 1) for line in f if "=" in line)


def _hex(colour):
    """"#rrggbb" from terminalrc's "rgb(r,g,b)" or "#rrggbb"."""
    m = re.match(r"rgb\((\d+),(\d+),(\d+)\)$", colour)
    return "#%02x%02x%02x" % tuple(int(n) for n in m.groups()) if m else colour


def render_alacritty(font, size):
    """The pinned Alacritty TOML for FONTS[font] and SIZES[size]."""
    rc = _rc_values()
    family, points = FONTS[font].rsplit(" ", 1)
    palette = [_hex(c) for c in rc["ColorPalette"].split(";")]
    columns, lines = SIZES["small"].split("x")
    values = {"COLUMNS": columns, "LINES": lines, "SIZE": points, "FAMILY": family,
              "STARTUP_MODE": "Maximized" if size == "large" else "Windowed",
              "OFFSET_X": _ALACRITTY_OFFSET[font][0], "OFFSET_Y": _ALACRITTY_OFFSET[font][1],
              "HISTORY": rc["ScrollingLines"], "FOREGROUND": _hex(rc["ColorForeground"]),
              "BACKGROUND": _hex(rc["ColorBackground"])}
    for name, start in (("NORMAL", 0), ("BRIGHT", 8)):
        values[name] = "\n".join('%s = "%s"' % kv for kv in zip(_ANSI, palette[start:start + 8]))
    with open(ALACRITTY_TEMPLATE) as f:
        text = f.read()
    return re.sub(r"@([A-Z_]+)@", lambda m: str(values[m.group(1)]), text)


_identities = {}


def _identity(path):
    """sha1 of the binary at `path`: tells one rebuild from the next when the version does not."""
    try:
        st = os.stat(path)
        key = (path, st.st_mtime, st.st_size)
        if key not in _identities:
            digest = hashlib.sha1()
            with open(path, "rb") as f:
                for chunk in iter(lambda: f.read(1 << 20), b""):
                    digest.update(chunk)
            _identities[key] = digest.hexdigest()
    except OSError:
        return None
    return _identities[key]


def version(path, env):
    """The first line `path --version` prints, or None."""
    try:
        r = subprocess.run([path, "--version"], env=env, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
                           universal_newlines=True, timeout=10)
    except (OSError, subprocess.TimeoutExpired):
        return None
    lines = r.stdout.strip().splitlines()
    return lines[0] if lines else None


class _Xfce(object):
    comm = "xfce4-termina"                   # /proc comm is cut to 15 bytes

    @staticmethod
    def startup_args(title):
        """Arguments after the executable to open a window titled `title` running what follows."""
        return ["--disable-server", "--title", title, "-x"]

    def prepare(self, term):
        """Write the settings; return (argv after the executable, without the command; extra env)."""
        rc, xml = render_settings(term.font, term.settings)
        cfg = os.path.join(term.workdir, "home", ".config", "xfce4")
        for sub, name, text in (("terminal", "terminalrc", rc),
                                (os.path.join("xfconf", "xfce-perchannel-xml"), "xfce4-terminal.xml", xml)):
            os.makedirs(os.path.join(cfg, sub), exist_ok=True)
            with open(os.path.join(cfg, sub, name), "w") as f:
                f.write(text)
        return (["--disable-server"] + _SIZE_ARGS[term.size]
                + ["--title", term.title, "--hide-menubar", "--hide-toolbar", "-x"]), {}

    def await_filled(self, term):
        return None

    def check_log(self, term, log):
        return None

    def details(self, term, log):
        from xtrp import live           # live imports the runner, which imports this module
        libs = live.lib_versions(term.pid)
        return {"vte": libs.get("vte"), "gtk": libs.get("gtk")}


class _Alacritty(object):
    comm = "alacritty"

    @staticmethod
    def startup_args(title):
        return ["--title", title, "-e"]

    def prepare(self, term):
        if term.settings:
            raise ValueError("settings are terminalrc keys; give an Alacritty build \"config\" instead")
        cfg = os.path.join(term.workdir, "home", ".config", "alacritty")
        os.makedirs(cfg, exist_ok=True)
        files = [("pinned.toml", render_alacritty(term.font, term.size))]
        if term.build.config:
            files.append(("build.toml", term.build.config))
        # Imports rather than appended text: a later file overrides an earlier one, table by table.
        imports = ", ".join('"%s"' % os.path.join(cfg, name) for name, _ in files)
        main = "[general]\nimport = [%s]\nlive_config_reload = false\nipc_socket = false\n" % imports
        for name, text in files + [("alacritty.toml", main)]:
            with open(os.path.join(cfg, name), "w") as f:
                f.write(text)
        # TMPDIR: Alacritty puts its own log file there, and leaves it behind when signalled.
        return (["--config-file", os.path.join(cfg, "alacritty.toml"), "-v", "--class", "xtrp-alacritty",
                 "--title", term.title, "-e"]), {"TMPDIR": term.workdir}

    def await_filled(self, term, timeout_s=5.0):
        """Alacritty can lose a resize that arrives while it is starting: the window fills the screen
        and the grid stays 120x40. Resize again until the pty has grown; fail if it never does."""
        start = tuple(int(n) for n in SIZES["small"].split("x"))
        xdotool = platform.tool("xdotool") or "xdotool"
        deadline = time.monotonic() + timeout_s
        cells, since = None, time.monotonic()
        while time.monotonic() < deadline:
            cells = term.cells()
            if cells and cells[0] > start[0] and cells[1] > start[1]:
                return
            if time.monotonic() - since > 0.3:
                # A resize to the size the window already has tells it nothing: shrink, then fill.
                g = xlat.geometry(term.xlat_display, term.window)
                subprocess.run([xdotool, "windowsize", str(term.window), str(g["root_width"] - 1),
                                str(g["root_height"] - 1)], env=platform.helper_env(term.xlat_display),
                               stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, timeout=10)
                time.sleep(0.05)
                xlat.fill_screen(term.xlat_display, term.window)
                since = time.monotonic()
            time.sleep(0.02)
        term._fail("the terminal's grid did not follow its window: %s cells" % (cells,), term._log_path)

    def check_log(self, term, log):
        """Why this run would not measure what the build says it does, or None."""
        for bad in _ALACRITTY_BAD_CONFIG + term.build.reject_log:
            for line in log.splitlines():
                if bad in line:
                    return "build %s: Alacritty logged: %s" % (term.build.name, line.strip()[-300:])
        return None

    def details(self, term, log):
        found = {key: rx.search(log) for key, rx in _ALACRITTY_LOG.items()}
        return {key: m.group(1).strip() if m else None for key, m in found.items()}


class _Gnome(object):
    """gnome-terminal: a client that asks its server, started by the run's private D-Bus session, for a
    window. The server draws, so it is the process measured. Settings go in a GSettings key file."""

    # Cut to 15 bytes. The client is "gnome-terminal", without the dash.
    comm = "gnome-terminal-"
    PROFILE = "b1dcc9dd-5262-4d8d-a863-c897e6d979b9"

    @staticmethod
    def startup_args(title):
        return ["--wait", "--title", title, "--"]

    def prepare(self, term):
        if term.settings:
            raise ValueError("settings are terminalrc keys")
        rc = _rc_values()
        columns, lines = SIZES["small"].split("x")
        root, profiles = "org/gnome/terminal/legacy", "org/gnome/terminal/legacy/profiles:"
        groups = {
            root: {"default-show-menubar": "false", "headerbar": "false", "confirm-close": "false",
                   "schema-version": "uint32 3"},
            profiles: {"default": "'%s'" % self.PROFILE, "list": "['%s']" % self.PROFILE},
            "%s/:%s" % (profiles, self.PROFILE): {
                "use-system-font": "false", "font": "'%s'" % FONTS[term.font],
                "use-theme-colors": "false", "foreground-color": "'%s'" % _hex(rc["ColorForeground"]),
                "background-color": "'%s'" % _hex(rc["ColorBackground"]),
                "palette": "[%s]" % ", ".join("'%s'" % _hex(c) for c in rc["ColorPalette"].split(";")),
                "bold-is-bright": "false", "bold-color-same-as-fg": "true", "audible-bell": "false",
                "cursor-blink-mode": "'off'", "cursor-shape": "'block'", "scrollbar-policy": "'never'",
                "scrollback-unlimited": "false", "scrollback-lines": rc["ScrollingLines"],
                "default-size-columns": columns, "default-size-rows": lines}}
        cfg = os.path.join(term.workdir, "home", ".config", "glib-2.0", "settings")
        os.makedirs(cfg, exist_ok=True)
        with open(os.path.join(cfg, "keyfile"), "w") as f:
            for name, keys in groups.items():
                f.write("[%s]\n%s\n" % (name, "".join("%s=%s\n" % kv for kv in keys.items())))
        return (["--wait"] + _SIZE_ARGS[term.size] + ["--title", term.title, "--"],
                {"GSETTINGS_BACKEND": "keyfile"})

    def await_filled(self, term):
        return None

    def check_log(self, term, log):
        return None

    def details(self, term, log):
        from xtrp import live
        libs = live.lib_versions(term.pid)
        return {"vte": libs.get("vte"), "gtk": libs.get("gtk")}


KINDS = {"xfce4-terminal": _Xfce(), "alacritty": _Alacritty(), "gnome-terminal": _Gnome()}


def proc_stat(pid):
    """(ppid, starttime, comm) from /proc/<pid>/stat, or None if gone."""
    try:
        with open("/proc/%d/stat" % pid) as f:
            data = f.read()
    except OSError:
        return None
    comm = data[data.index("(") + 1:data.rindex(")")]
    fields = data[data.rindex(")") + 2:].split()
    return int(fields[1]), int(fields[19]), comm


def descendants(pid):
    """[(pid, starttime)] of every live descendant of `pid`."""
    children = {}
    for name in os.listdir("/proc"):
        if name.isdigit():
            st = proc_stat(int(name))
            if st:
                children.setdefault(st[0], []).append((int(name), st[1]))
    out, todo = [], [pid]
    while todo:
        for child in children.get(todo.pop(), []):
            out.append(child)
            todo.append(child[0])
    return out


def _with_home(home):
    """[(pid, None)] of processes whose HOME is `home`: a D-Bus service's parent is not the bus."""
    want, out = b"HOME=" + os.fsencode(home), []
    for name in os.listdir("/proc"):
        if name.isdigit():
            try:
                with open("/proc/%s/environ" % name, "rb") as f:
                    if want in f.read().split(b"\0"):
                        out.append((int(name), None))
            except OSError:
                pass
    return out


def _signal_if_same(pid, starttime, sig):
    st = proc_stat(pid)
    if st and st[1] == starttime:
        try:
            os.kill(pid, sig)
        except ProcessLookupError:
            pass
        return True
    return False


class Terminal(object):
    """One terminal window of `build` on `display`. Context manager."""

    def __init__(self, build, display, size, font, command, workdir, env=None, xlat_display=None, settings=None):
        """`xlat_display` is where the window is looked for (default `display`); the runner passes
        the real server when the terminal itself connects through the X11 proxy. `settings` adds
        terminalrc keys to the pinned set (see render_settings; xfce4-terminal only)."""
        if size not in SIZES:
            raise ValueError("unknown size %r" % size)
        if font not in FONTS:
            raise ValueError("unknown font %r" % font)
        self.build, self.display, self.size, self.font = build, display, size, font
        self.command, self.workdir, self.env = list(command), workdir, dict(env or {})
        self.settings = dict(settings or {})
        self.xlat_display = xlat_display or display
        self.window = self.pid = self.startup_ms = self.title = None
        self._proc = None
        self._env = {}

    def _find_pid(self, timeout_s=2.0):
        deadline = time.monotonic() + timeout_s
        while time.monotonic() < deadline:
            # The launched process itself when started directly (no dbus-run-session), else a child.
            started = [(self._proc.pid, None)] + descendants(self._proc.pid)
            if self.build.kind == "gnome-terminal":
                started += _with_home(os.path.join(self.workdir, "home"))
            for pid, _ in started:
                st = proc_stat(pid)
                if st and st[2].startswith(KINDS[self.build.kind].comm):
                    return pid
            time.sleep(0.02)
        return None

    def start(self, timeout_s=15):
        self.title = "xtrp-%d-%d" % (os.getpid(), next(_counter))
        args, extra = KINDS[self.build.kind].prepare(self)
        extra.update(self.build.env)
        extra.update(self.env)
        env = platform.child_env(self.display, self.workdir, extra)
        self._env = env
        bus = platform.tool("dbus-run-session")
        if bus:
            prefix = [bus, "--"]
        else:
            prefix = []
            env["DBUS_SESSION_BUS_ADDRESS"] = "disabled:"
        argv = prefix + [self.build.exec_path] + args + self.command
        log_path = self._log_path = os.path.join(self.workdir, "%s.log" % self.title)
        t0 = time.monotonic()
        self._proc = spawn(argv, env, log_path)
        try:
            return self._await_window(t0, timeout_s, log_path)
        except BaseException:              # Ctrl-C or an xlat failure: never leave it on the display
            self.stop()
            raise

    def _await_window(self, t0, timeout_s, log_path):
        deadline = t0 + timeout_s
        while True:
            left_ms = int((deadline - time.monotonic()) * 1000)
            if left_ms <= 0:
                self._fail("no window titled %s within %d s" % (self.title, timeout_s), log_path)
            try:
                self.window, t_win = xlat.wait_window(self.xlat_display, self.title, timeout_ms=min(2000, left_ms))
                break
            except xlat.WindowTimeout:
                if exited(self._proc):
                    self._fail("terminal exited before mapping its window", log_path, probe=True)
        self.startup_ms = (t_win - t0) * 1000.0
        self.pid = self._find_pid()
        if self.pid is None:
            self._fail("window mapped but no %s process found" % self.build.kind, log_path)
        why = KINDS[self.build.kind].check_log(self, self._log())
        if why:
            self._fail(why, log_path)
        if self.size == "large" and xlat.info(self.xlat_display)["wm_name"] is None:
            xlat.fill_screen(self.xlat_display, self.window)
            KINDS[self.build.kind].await_filled(self)
        return self

    def _log(self):
        try:
            with open(self._log_path, "rb") as f:
                return _ESCAPES.sub("", f.read().decode("utf-8", "replace"))
        except OSError:
            return ""

    def info(self):
        """What is running, for the run record: kind, version, binary sha1, and per kind the VTE and
        GTK libraries or the GL renderer. Call while the terminal is up."""
        out = {"kind": self.build.kind, "version": version(self.build.exec_path, self._env),
               "sha1": _identity(self.build.exec_path)}
        out.update(KINDS[self.build.kind].details(self, self._log()))
        return out

    def _fail(self, why, log_path, probe=False):
        """Raise TerminalStartError: `why`, then (with `probe`) what the command prints when run on its
        own, then the terminal's log without D-Bus chatter. Errors are cut short downstream, so the
        most telling text comes first."""
        try:
            with open(log_path, "rb") as f:
                tail = f.read()[-1500:].decode("utf-8", "replace")
        except OSError:
            tail = ""
        tail = "\n".join(line for line in tail.splitlines() if line.strip() and not _BUS_NOISE.search(line))
        self.stop()
        said = command_output(self.command, self._env) if probe else ""
        parts = [why] + (["the command alone printed: " + said] if said else []) + ([tail] if tail else [])
        raise TerminalStartError("\n".join(parts))

    def geometry(self, settle_s=0.0):
        """xlat.geometry of the window, once it has stopped changing for 0.3 s (or `settle_s` passed)."""
        deadline = time.monotonic() + settle_s
        last, since = xlat.geometry(self.xlat_display, self.window), time.monotonic()
        while time.monotonic() < deadline and time.monotonic() - since < 0.3:
            time.sleep(0.05)
            g = xlat.geometry(self.xlat_display, self.window)
            if g != last:
                last, since = g, time.monotonic()
        return last

    def cells(self):
        """(cols, rows) of the terminal's pty, read from the first child attached to one; None if none."""
        for pid, _ in self.descendants():
            try:
                tty_path = os.readlink("/proc/%d/fd/0" % pid)
            except OSError:
                continue
            if not tty_path.startswith("/dev/pts/"):
                continue
            try:
                fd = os.open(tty_path, os.O_RDONLY | os.O_NOCTTY)
            except OSError:
                continue
            try:
                rows, cols = struct.unpack("HHHH", fcntl.ioctl(fd, termios.TIOCGWINSZ, b"\0" * 8))[:2]
            finally:
                os.close(fd)
            return cols, rows
        return None

    def descendants(self):
        """[(pid, starttime)] of the terminal's live child processes (shell, workload)."""
        return descendants(self.pid) if self.pid else []

    def stop(self):
        if self._proc is None:
            return
        kids = self.descendants()
        stat = proc_stat(self.pid) if self.pid else None
        stop_group(self._proc)
        self._proc = None
        # Only the leader (dbus-run-session) was waited for. A terminal SIGKILLed with its group can
        # take a moment to go, and the next run must not share the CPU or the screen with it.
        gone_by = time.monotonic() + 5.0
        while stat and time.monotonic() < gone_by and (proc_stat(self.pid) or (0, None))[1] == stat[1] \
                and _zombie_free(self.pid):
            time.sleep(0.01)
        # The terminal's children run in their own session (pty); SIGHUP normally ends them.
        # Backstop: signal any that survive, matched by start time so a recycled pid is never hit.
        deadline = time.monotonic() + 2.0
        pending = [k for k in kids if _signal_if_same(k[0], k[1], signal.SIGTERM)]
        while pending and time.monotonic() < deadline:
            time.sleep(0.02)
            pending = [k for k in pending if (proc_stat(k[0]) or (0, None))[1] == k[1]
                       and _zombie_free(k[0])]
        for pid, starttime in pending:
            _signal_if_same(pid, starttime, signal.SIGKILL)

    def __enter__(self):
        return self.start()

    def __exit__(self, *exc):
        self.stop()
        return False


def _zombie_free(pid):
    """True while `pid` is alive and not a zombie."""
    try:
        with open("/proc/%d/stat" % pid) as f:
            return f.read().rsplit(")", 1)[1].split()[0] != "Z"
    except (OSError, IndexError):
        return False
