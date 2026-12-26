"""Where the terminal draws and how its picture gets to the user.

Vnc: TigerVNC's Xvnc with the harness's RFB client pulling Tight updates.

Nx: a stand-in for NoMachine's X11 vector mode. nxagent (nx-libs, the open-source descendant of NX 3)
is the terminal's X server; it sends through its NX transport to an nxproxy that draws into an Xvfb,
the "user's screen". A relay between the two counts the compressed bytes and delays them. Keys are
injected into the Xvfb and damage is watched there, so latency covers the whole round trip.
"""

import os
import queue
import shutil
import socket
import subprocess
import tempfile
import threading
import time

from fontstudy import xi2shim
from xtrp import platform, xlat
from xtrp.display import XServer, _tail, pick_display, spawn, stop_group
from xtrp.metrics import proc_cpu_s
from xtrp.rfb import RfbClient


class Vnc(object):
    name = "vnc"

    def __init__(self, width, height):
        self.width, self.height = width, height

    def __enter__(self):
        self.xs = XServer("xvnc", self.width, self.height)
        self.xs.start()
        try:
            self.rfb = RfbClient("127.0.0.1", self.xs.rfb_port, ["tight", "copyrect"])
            self.rfb.connect()
            self.rfb.start()
        except BaseException:
            self.xs.stop()
            raise
        self.display = self.term_display = self.xs.display
        self.pid = self.xs.pid
        return self

    def __exit__(self, *exc):
        self.rfb.close()
        self.xs.stop()
        return False

    def window(self, term_window):
        return term_window

    def bytes(self):
        return self.rfb.stats()["bytes"]

    def client_cpu_s(self):
        return 0.0


class Relay(object):
    """A TCP relay for one connection that counts bytes each way and delays them by half the RTT."""

    def __init__(self, target_port, rtt_ms):
        self.target_port, self.delay = target_port, rtt_ms / 2000.0
        self.count = [0, 0]                       # from the agent's side, to the agent's side
        self._listener = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
        self._listener.bind(("127.0.0.1", 0))
        self._listener.listen(1)
        self.port = self._listener.getsockname()[1]
        self._socks = []
        threading.Thread(target=self._accept, daemon=True).start()

    def _accept(self):
        try:
            client, _ = self._listener.accept()
        except OSError:
            return
        upstream = socket.create_connection(("127.0.0.1", self.target_port))
        self._socks = [client, upstream]
        for s in self._socks:
            s.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
        for src, dst, i in ((upstream, client, 0), (client, upstream, 1)):
            pipe = queue.Queue()
            threading.Thread(target=self._read, args=(src, pipe, i), daemon=True).start()
            threading.Thread(target=self._write, args=(dst, pipe), daemon=True).start()

    def _read(self, src, pipe, i):
        while True:
            try:
                data = src.recv(65536)
            except OSError:
                data = b""
            self.count[i] += len(data)
            pipe.put((time.monotonic() + self.delay, data))
            if not data:
                return

    def _write(self, dst, pipe):
        while True:
            due, data = pipe.get()
            wait = due - time.monotonic()
            if wait > 0:
                time.sleep(wait)
            try:
                if not data:
                    dst.shutdown(socket.SHUT_WR)
                    return
                dst.sendall(data)
            except OSError:
                return

    def close(self):
        for s in [self._listener] + self._socks:
            s.close()


class Nx(object):
    """link: modem/isdn/adsl/wan/lan; pack: an NX pack method such as adaptive, 16m-jpeg-9, 16m-png."""

    name = "nx"

    def __init__(self, width, height, link="lan", pack="16m-jpeg-9", rtt_ms=25.0, shim=True):
        self.width, self.height = width, height
        self.link, self.pack, self.rtt_ms, self.use_shim = link, pack, rtt_ms, shim

    def __enter__(self):
        self.dir = tempfile.mkdtemp(prefix="xtrp-nx-")
        self.procs = []
        self.relay = self.shim = None
        try:
            self._start()
        except BaseException:
            self.__exit__()
            raise
        return self

    def _start(self):
        self.client = XServer("xvfb", self.width, self.height)
        self.client.start()
        n = pick_display()
        cookie = "".join("%02x" % b for b in os.urandom(16))
        agent_auth, client_auth = os.path.join(self.dir, "agent.auth"), os.path.join(self.dir, "client.auth")
        for path, names in ((agent_auth, [":%d" % n, "%s/unix:%d" % (socket.gethostname(), n)]),
                            (client_auth, [self.client.display])):
            open(path, "w").close()
            for name in names:
                subprocess.run(["xauth", "-f", path, "add", name, ".", cookie], check=True,
                               stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        probe = socket.socket()
        probe.bind(("127.0.0.1", 0))
        port = probe.getsockname()[1]
        probe.close()
        options = os.path.join(self.dir, "options")
        with open(options, "w") as f:
            f.write("nx/nx,link=%s,pack=%s,cookie=%s,listen=%d,cache=8M,images=32M:%d\n"
                    % (self.link, self.pack, cookie, port, n))
        home = dict(HOME=self.dir)
        env = dict(platform.child_env(":%d" % n, self.dir), XAUTHORITY=agent_auth, **home)
        env["DISPLAY"] = "nx/nx,options=%s:%d" % (options, n)
        self.agent_log = os.path.join(self.dir, "agent.log")
        self.agent = spawn(["nxagent", "-ac", "-geometry", "%dx%d+0+0" % (self.width, self.height),
                            "-nolisten", "tcp", ":%d" % n], env, self.agent_log)
        self.procs.append(self.agent)
        self._await(lambda: "Waiting for connection" in _tail(self.agent_log, 20000), "nxagent to listen")
        self.relay = Relay(port, self.rtt_ms)
        env = dict(platform.child_env(self.client.display, self.dir), XAUTHORITY=client_auth, **home)
        self.proxy_log = os.path.join(self.dir, "proxy.log")
        self.proxy = spawn(["nxproxy", "-S", "nx/nx,cookie=%s,connect=127.0.0.1,port=%d:%d"
                            % (cookie, self.relay.port, n)], env, self.proxy_log)
        self.procs.append(self.proxy)
        self._await(lambda: "Session started" in _tail(self.agent_log, 20000), "the NX session")
        self.term_display = ":%d" % n
        self.display = self.client.display
        self.pid = self.agent.pid
        self.nx_window, _ = xlat.wait_window(self.display, "NX Agent", timeout_ms=15000)
        self._await(self._agent_up, "nxagent's display")
        if self.use_shim:
            self.shim = xi2shim.Shim(self.term_display)
            self.term_display = self.shim.display

    def _agent_up(self):
        try:
            xlat.info(self.term_display)
            return True
        except xlat.XlatError:
            return False

    def _await(self, ready, what, timeout_s=30.0):
        deadline = time.monotonic() + timeout_s
        while not ready():
            if time.monotonic() > deadline:
                raise RuntimeError("timed out waiting for %s:\n%s" % (what, _tail(self.agent_log)))
            time.sleep(0.1)

    def __exit__(self, *exc):
        for proc in reversed(self.procs):
            stop_group(proc)
        if self.shim:
            self.shim.close()
        if self.relay:
            self.relay.close()
        if getattr(self, "client", None):
            self.client.stop()
        shutil.rmtree(self.dir, ignore_errors=True)
        return False

    def window(self, term_window):
        return self.nx_window

    def bytes(self):
        return sum(self.relay.count)

    def client_cpu_s(self):
        """nxproxy and the Xvfb: the user's machine, not the host."""
        return proc_cpu_s(self.proxy.pid) + proc_cpu_s(self.client.pid)


def make(spec, width, height):
    """spec: ("vnc",) or ("nx", link, pack, rtt_ms)."""
    if spec[0] == "vnc":
        return Vnc(width, height)
    return Nx(width, height, *spec[1:])
