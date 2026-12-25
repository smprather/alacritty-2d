"""The candidate fonts, a private fontconfig directory for them, and the font/antialias configurations.

Nothing is installed: the faces are unpacked into a private directory and each antialias mode has its own
FONTCONFIG_FILE that names only that directory.
"""

import collections
import glob
import io
import os
import subprocess
import zipfile

PAYLOAD = os.environ.get("XTRP_FONT_PAYLOAD", "/home/claude/smprather/engineering-loadout/payload/fonts")
CACHE = os.environ.get("XTRP_FONT_CACHE", "/home/claude/work/font-study-cache")
TERMINUS_PACKAGE = "fonts-terminus-otb"

# key -> (family, zip name, file stem of the faces)
FAMILIES = collections.OrderedDict((
    ("cascadia", ("CaskaydiaCove Nerd Font Mono", "CascadiaCode", "CaskaydiaCoveNerdFontMono")),
    ("dejavu", ("DejaVuSansM Nerd Font Mono", "DejaVuSansMono", "DejaVuSansMNerdFontMono")),
    ("envy", ("EnvyCodeR Nerd Font Mono", "EnvyCodeR", "EnvyCodeRNerdFontMono")),
    ("fira", ("FiraCode Nerd Font Mono", "FiraCode", "FiraCodeNerdFontMono")),
    ("hack", ("Hack Nerd Font Mono", "Hack", "HackNerdFontMono")),
    ("inconsolata", ("Inconsolata Nerd Font Mono", "Inconsolata", "InconsolataNerdFontMono")),
    ("jetbrains", ("JetBrainsMono Nerd Font Mono", "JetBrainsMono", "JetBrainsMonoNerdFontMono")),
    ("meslo", ("MesloLGS Nerd Font Mono", "Meslo", "MesloLGSNerdFontMono")),
    ("roboto", ("RobotoMono Nerd Font Mono", "RobotoMono", "RobotoMonoNerdFontMono")),
    ("sourcecode", ("SauceCodePro Nerd Font Mono", "SourceCodePro", "SauceCodeProNerdFontMono")),
    ("ubuntu", ("UbuntuMono Nerd Font Mono", "UbuntuMono", "UbuntuMonoNerdFontMono")),
    ("terminus", ("Terminus", None, "terminus")),
))
BASELINE = "cascadia"
FALLBACK = "DejaVuSansM Nerd Font Mono"          # for what a font lacks (Terminus has no icons)

# mode -> (antialias, rgba, hintstyle). gray-slight is what an unconfigured RHEL 8 gives.
MODES = collections.OrderedDict((
    ("gray-slight", (True, "none", "hintslight")),
    ("gray-full", (True, "none", "hintfull")),
    ("rgb-slight", (True, "rgb", "hintslight")),
    ("rgb-full", (True, "rgb", "hintfull")),
    ("none-slight", (False, "none", "hintslight")),
    ("none-full", (False, "none", "hintfull")),
))
AA_FAMILIES = ("cascadia", "dejavu", "jetbrains")
SIZES_PT = (10, 11, 14)                           # 12 is the baseline itself

Config = collections.namedtuple("Config", "name family pt mode")


def config(name):
    """"family[~twin][@pt][+mode]" -> Config."""
    base, _, mode = name.partition("+")
    base, _, pt = base.partition("@")
    family = base.partition("~")[0]
    return Config(name, family, int(pt or 12), mode or "gray-slight")


def family_configs():
    names = list(FAMILIES)
    names.insert(1, BASELINE + "~twin")           # the A/A test: the baseline under a second name
    return names


def mode_configs(families=AA_FAMILIES):
    return ["%s+%s" % (f, m) for f in families for m in list(MODES)[1:]]


def size_configs():
    return ["%s@%d" % (BASELINE, pt) for pt in SIZES_PT]


def font_dir():
    return os.path.join(CACHE, "fonts")


def prepare():
    """Unpack the faces (Regular, Bold, Italic) and Terminus into the private directory."""
    out = font_dir()
    os.makedirs(out, exist_ok=True)
    for key, (_, archive, stem) in FAMILIES.items():
        if archive is None or glob.glob(os.path.join(out, stem + "-Regular.*")):
            continue
        base = os.path.join(PAYLOAD, archive + ".zip")
        parts = [base] if os.path.isfile(base) else sorted(glob.glob(base + ".part-*"))
        data = b""
        for part in parts:
            with open(part, "rb") as f:
                data += f.read()
        with zipfile.ZipFile(io.BytesIO(data)) as z:
            wanted = {"%s-%s.ttf" % (stem, face) for face in ("Regular", "Bold", "Italic")}
            for member in z.namelist():
                if member in wanted:              # exact names only: no paths out of the directory
                    with open(os.path.join(out, member), "wb") as f:
                        f.write(z.read(member))
    if not os.path.isfile(os.path.join(out, "terminus-normal.otb")):
        deb = os.path.join(CACHE, "deb")
        os.makedirs(deb, exist_ok=True)
        if not glob.glob(os.path.join(deb, "*.deb")):
            subprocess.check_call(["apt-get", "download", TERMINUS_PACKAGE], cwd=deb)
        subprocess.check_call(["dpkg-deb", "-x", glob.glob(os.path.join(deb, "*.deb"))[0],
                               os.path.join(deb, "x")])
        for face in ("normal", "bold", "oblique"):
            src = os.path.join(deb, "x", "usr/share/fonts/opentype/terminus", "terminus-%s.otb" % face)
            with open(src, "rb") as f, open(os.path.join(out, "terminus-%s.otb" % face), "wb") as g:
                g.write(f.read())
    for mode in MODES:
        _write_conf(mode)


def conf_path(mode):
    return os.path.join(CACHE, "fonts-%s.conf" % mode)


def _write_conf(mode):
    antialias, rgba, hintstyle = MODES[mode]
    text = """<?xml version="1.0"?>
<!DOCTYPE fontconfig SYSTEM "fonts.dtd">
<fontconfig>
  <dir>%s</dir>
  <cachedir>%s</cachedir>
  <match target="pattern">
    <edit name="family" mode="append_last"><string>%s</string></edit>
  </match>
  <match target="font">
    <edit name="antialias" mode="assign"><bool>%s</bool></edit>
    <edit name="hinting" mode="assign"><bool>true</bool></edit>
    <edit name="hintstyle" mode="assign"><const>%s</const></edit>
    <edit name="rgba" mode="assign"><const>%s</const></edit>
    <edit name="lcdfilter" mode="assign"><const>lcddefault</const></edit>
    <edit name="embeddedbitmap" mode="assign"><bool>true</bool></edit>
  </match>
</fontconfig>
""" % (font_dir(), os.path.join(CACHE, "fc-cache"), FALLBACK, "true" if antialias else "false", hintstyle, rgba)
    with open(conf_path(mode), "w") as f:
        f.write(text)


def expected_file(cfg):
    stem = FAMILIES[cfg.family][2]
    return "terminus-normal.otb" if cfg.family == "terminus" else stem + "-Regular.ttf"


def mapped_fonts(pid):
    """The font files process `pid` has mapped."""
    out = set()
    with open("/proc/%d/maps" % pid) as f:
        for line in f:
            path = line.split(None, 5)[5].strip() if len(line.split(None, 5)) > 5 else ""
            if path.lower().endswith((".ttf", ".otf", ".otb", ".pcf", ".pcf.gz")):
                out.add(path)
    return sorted(out)


def check_mapped(cfg, pid):
    """Fail unless the terminal really draws with the face asked for. Returns the mapped basenames."""
    paths = mapped_fonts(pid)
    want = os.path.join(font_dir(), expected_file(cfg))
    outside = [p for p in paths if not p.startswith(font_dir() + os.sep)]
    if want not in paths or outside:
        raise RuntimeError("%s: wanted %s, the terminal has mapped %s" % (cfg.name, want, paths))
    return [os.path.basename(p) for p in paths]
