"""Let Alacritty (winit) start on nxagent, which has XInput 1 only.

winit refuses to run without XInput 2. This local X11 relay between the terminal and nxagent answers the
XI2 requests itself and passes everything else through: XIQueryVersion says 2.3, XIQueryDevice lists a
master pointer and keyboard, XIQueryPointer says nothing is pressed, and XISelectEvents does nothing,
except that a window asking for focus events gets one XI_FocusIn (winit ignores keys until then).
Keys then arrive as core KeyPress events. XI2 pointer events never do: no mouse.

Each replaced request becomes exactly one request (GetInputFocus where a reply is due, else
NoOperation), so sequence numbers stay right.
"""

import socket
import struct
import threading

_NOOP = struct.pack("<BBH", 127, 0, 1)
_GET_FOCUS = struct.pack("<BBH", 43, 0, 1)


def _reply(seq, body8=b"", extra=b""):
    head = struct.pack("<BBHI", 1, 0, seq, len(extra) // 4) + body8
    return head + b"\0" * (32 - len(head)) + extra


def _devices():
    out = b""
    for dev, use, attach, name in ((2, 1, 3, b"core pointer"), (3, 2, 2, b"core keyboard")):
        out += struct.pack("<HHHHHBx", dev, use, attach, 0, len(name), 1) + name + b"\0" * (-len(name) % 4)
    return out


def _focus_window(request):
    """The window of an XISelectEvents request that asks for focus events, or None."""
    window, count = struct.unpack_from("<IH", request, 4)
    at = 12
    for _ in range(count):
        length = struct.unpack_from("<H", request, at + 2)[0]
        mask = int.from_bytes(request[at + 4:at + 4 + 4 * length], "little")
        if mask & (1 << 9):
            return window
        at += 4 + 4 * length
    return None


def _focus_in(opcode, seq, window):
    head = struct.pack("<BBHIHHIHBBIII", 35, opcode, seq, 10, 9, 3, 1, 3, 0, 3, 0, window, 0)
    tail = bytearray(40)
    tail[16], tail[17] = 1, 1                     # same screen, has focus
    return head + bytes(tail)


class _Connection(object):
    def __init__(self, client, server):
        self.client, self.server = client, server
        self.xi = None                            # XInputExtension's major opcode
        self.seq = 0
        self.queries = set()                      # sequence numbers of QueryExtension(XInputExtension)
        self.fake = {}                            # sequence number -> the reply to hand back
        self.lock = threading.Lock()
        self.unknown = []

    def requests(self):
        buf, setup = b"", True
        while True:
            data = self.client.recv(65536)
            if not data:
                break
            buf += data
            out = []
            while True:
                if setup:
                    if len(buf) < 12:
                        break
                    assert buf[0:1] == b"l"
                    n, d = struct.unpack_from("<HH", buf, 6)
                    size = 12 + (n + 3) // 4 * 4 + (d + 3) // 4 * 4
                else:
                    if len(buf) < 4:
                        break
                    size = 4 * struct.unpack_from("<H", buf, 2)[0]
                    if size == 0:                 # BIG-REQUESTS
                        if len(buf) < 8:
                            break
                        size = 4 * struct.unpack_from("<I", buf, 4)[0]
                if len(buf) < size:
                    break
                request, buf = buf[:size], buf[size:]
                if setup:
                    setup = False
                else:
                    request = self._rewrite(request)
                out.append(request)
            if out:
                self.server.sendall(b"".join(out))
        self.server.shutdown(socket.SHUT_WR)

    def _rewrite(self, request):
        self.seq = (self.seq + 1) & 0xffff
        opcode, minor = request[0], request[1]
        with self.lock:
            if opcode == 98 and request[8:8 + struct.unpack_from("<H", request, 4)[0]] == b"XInputExtension":
                self.queries.add(self.seq)
            if opcode != self.xi:
                return request
            if minor == 47:                       # XIQueryVersion
                self.fake[self.seq] = _reply(self.seq, struct.pack("<HH", 2, 3))
            elif minor == 48:                     # XIQueryDevice
                self.fake[self.seq] = _reply(self.seq, struct.pack("<H", 2), _devices())
            elif minor == 40:                     # XIQueryPointer: at 0,0, nothing pressed
                body = bytearray(48)
                body[24] = 1                      # same screen
                self.fake[self.seq] = _reply(self.seq, bytes(body[:24]), bytes(body[24:]))
            elif minor == 46:                     # XISelectEvents
                window = _focus_window(request)
                if window is None:
                    return _NOOP
                # winit drops keys until it has seen XI_FocusIn: send one in this request's place
                self.fake[self.seq] = _focus_in(self.xi, self.seq, window)
            else:
                self.unknown.append(minor)
                return request
            return _GET_FOCUS

    def replies(self):
        buf, setup = b"", True
        while True:
            data = self.server.recv(65536)
            if not data:
                break
            buf += data
            out = []
            while True:
                if len(buf) < 8:
                    break
                if setup:
                    size = 8 + 4 * struct.unpack_from("<H", buf, 6)[0]
                else:
                    size = 32
                    if buf[0] == 1 or buf[0] & 0x7f == 35:          # reply, generic event
                        size += 4 * struct.unpack_from("<I", buf, 4)[0]
                if len(buf) < size:
                    break
                packet, buf = buf[:size], buf[size:]
                if setup:
                    setup = False
                elif packet[0] in (0, 1):
                    seq = struct.unpack_from("<H", packet, 2)[0]
                    with self.lock:
                        if seq in self.queries and packet[0] == 1:
                            self.queries.discard(seq)
                            self.xi = packet[9] if packet[8] else None
                        packet = self.fake.pop(seq, packet)
                out.append(packet)
            if out:
                self.client.sendall(b"".join(out))
        self.client.shutdown(socket.SHUT_WR)


class Shim(object):
    """.display is "localhost:N"; connections go to the Unix socket of display `upstream`."""

    def __init__(self, upstream):
        self.path = "/tmp/.X11-unix/X%s" % upstream.rsplit(":", 1)[1]
        for n in range(200, 260):
            self.listener = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
            try:
                self.listener.bind(("127.0.0.1", 6000 + n))
                break
            except OSError:
                self.listener.close()
        else:
            raise RuntimeError("no free port for the XI2 shim")
        self.listener.listen(16)
        self.display = "localhost:%d" % n
        self.connections = []
        threading.Thread(target=self._accept, daemon=True).start()

    def _accept(self):
        while True:
            try:
                client, _ = self.listener.accept()
            except OSError:
                return
            server = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
            server.connect(self.path)
            client.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
            conn = _Connection(client, server)
            self.connections.append(conn)
            for run in (conn.requests, conn.replies):
                threading.Thread(target=self._guard, args=(run,), daemon=True).start()

    @staticmethod
    def _guard(run):
        try:
            run()
        except OSError:
            pass

    def unknown(self):
        return sorted({m for c in self.connections for m in c.unknown})

    def close(self):
        self.listener.close()
        for c in self.connections:
            c.client.close()
            c.server.close()
