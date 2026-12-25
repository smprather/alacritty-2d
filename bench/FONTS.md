# The font study

How much do the font family, antialiasing, hinting and size matter to the terminal over a remote
desktop? Results: `results/summary/2026-12-25-fonts.md` and `.png`.

    bench/font-study                          # everything; about two hours, most of it the timed runs
    bench/font-study looks report --out DIR   # or some stages; see bench/fontstudy/__main__.py

Raw output goes to `results/raw/<date>-fonts/` (not committed): `runs/*.json`, `looks.json`,
`video.json`, `shots/`, `video/`, `sheet.png` and `tables.md`. Run again with the same `--out` to
keep what is already measured.

Needs, on the Ubuntu host: nxagent and nxproxy (nx-libs), Xvnc, Xvfb, xauth, ffmpeg with libx264 and
libvpx, tmux, nvim, numpy, Pillow, the Alacritty binary (`$XTRP_ALACRITTY`) and the Nerd Font zips
(`$XTRP_FONT_PAYLOAD`). Faces are unpacked into `$XTRP_FONT_CACHE`; nothing is installed. Terminus
comes from `apt-get download fonts-terminus-otb`, unpacked there too.

## Fairness and noise

- **Same cells** (`grid`): 190x56 cells whatever the font, on a 2560x1440 screen, so tmux sends the
  same text and only glyphs and cell pixels differ. **Same window** (`pixels`): a maximised 1920x1080
  window, tmux filling the grid that fits.
- Antialiasing is set only by a private `FONTCONFIG_FILE`. This terminal does not read `Xft.*` X
  resources or XSETTINGS for it: it takes Pango's default font map with no font options.
- Every run checks `/proc/<pid>/maps` for the face asked for, and fails on a font from elsewhere.
- The baseline runs a second time under another name (`cascadia~twin`). With the difference between
  the two repetitions it sets the noise, per transport and figure; `~` marks ratios within it.
- `/tmp/BENCH_RUNNING` exists while runs are timed, in slices of 4 minutes with gaps, after waiting
  for the CPUs to be idle.

## The NoMachine stand-ins

Neither is NoMachine.

- **X11 vector mode:** `nxagent` (the terminal's X server) and `nxproxy` drawing into an Xvfb, from
  nx-libs 3.5.99, the open-source descendant of NX 3. A relay between them counts bytes and adds a
  25 ms round trip; it does not limit bandwidth (`link=` only tells NX what to assume). Keys enter at
  the Xvfb and damage is watched there.
- winit needs XInput 2, which this nxagent lacks: **Alacritty does not start on it**.
  `fontstudy/xi2shim.py` answers the few XI2 requests (and reports focus) so that it does. Its CPU is
  in the study's own process and in no figure. There is no pointer input.
- **NoMachine 4+ video:** each settled screen of a deterministic replay, encoded as the next frame of
  a stream with libx264 (superfast and ultrafast, zerolatency, crf 25, 4:2:0) and libvpx (VP8
  realtime, crf 25). It has no lossless refinement of a still picture, no hardware encoder and none of
  NoMachine's rate control.
