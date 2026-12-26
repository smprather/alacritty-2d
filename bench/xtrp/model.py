"""Data model: terminal builds, run keys, and schema-1 run records."""

import collections
import glob
import hashlib
import json
import os
import re

_REPO = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
DEFAULT_BUILDS = os.path.join(_REPO, "bench", "builds.json")


KINDS = ("xfce4-terminal", "alacritty", "gnome-terminal")
_VAR_RE = re.compile(r"\$\{([A-Za-z_][A-Za-z0-9_]*):-([^}]*)\}")


class Build(object):
    """A terminal build under test: its executable, extra environment and kind (which terminal it
    is). `config` is extra configuration text and `reject_log` strings that must not appear in the
    terminal's log at startup; both are for kind "alacritty" only."""

    def __init__(self, name, exec_path, env, kind="xfce4-terminal", config="", reject_log=(),
                 optional=False):
        if kind not in KINDS:
            raise ValueError("build %s: unknown kind %r (want one of %s)" % (name, kind, ", ".join(KINDS)))
        if kind != "alacritty" and (config or reject_log):
            raise ValueError("build %s: config and reject_log are for kind alacritty" % name)
        self.name = name
        self.exec_path = exec_path
        self.env = dict(env)
        self.kind = kind
        self.config = config
        self.reject_log = tuple(reject_log)
        self.optional = optional          # left out of a run, with a message, when its binary is missing

    def __repr__(self):
        return "Build(%r, %r, %r)" % (self.name, self.exec_path, self.env)


def load_builds(path=None):
    """{name: Build} from bench/builds.json (or `path`). In "exec", ${VAR:-default} is replaced by
    the environment variable VAR, or by the default when VAR is unset or empty."""
    with open(path or DEFAULT_BUILDS) as f:
        raw = json.load(f)
    return {name: Build(name, _VAR_RE.sub(lambda v: os.environ.get(v.group(1)) or v.group(2), spec["exec"]),
                        spec.get("env", {}), spec.get("kind", "xfce4-terminal"), spec.get("config", ""),
                        spec.get("reject_log", ()), spec.get("optional", False)) for name, spec in raw.items()}


RunKey = collections.namedtuple("RunKey", "build display_kind wm rtt_ms vnc_encoding size font variant workload")
SCHEMA = 1


def key_id(key):
    """sha1 of the canonical JSON of a RunKey dict."""
    return hashlib.sha1(json.dumps(dict(key), sort_keys=True).encode()).hexdigest()


def write_record(out_dir, rec):
    """Write `rec` to <out_dir>/<sha1(key)>-<iteration>.json (atomically); return the path."""
    os.makedirs(out_dir, exist_ok=True)
    path = os.path.join(out_dir, "%s-%d.json" % (key_id(rec["key"]), rec["iteration"]))
    tmp = path + ".tmp"
    with open(tmp, "w") as f:
        json.dump(rec, f, indent=1, sort_keys=True)
    os.rename(tmp, path)
    return path


def load_records(directory):
    """Every run record in `directory`, in file-name order."""
    out = []
    for path in sorted(glob.glob(os.path.join(directory, "*.json"))):
        with open(path) as f:
            out.append(json.load(f))
    return out
